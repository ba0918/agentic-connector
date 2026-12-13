use crate::{Value, delegate::Turn, json};
use nix::{
    sys::signal::{Signal, kill},
    unistd::Pid,
};
use std::{io, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    time::{timeout, timeout_at},
};

pub enum Failure {
    Rejected,
    Unsupported,
    Session,
    Lost,
    Expired(&'static str),
    MessageLimit,
    Storage,
}
type Result<T> = std::result::Result<T, Failure>;

fn matches_session(params: &Value, session: Option<&str>) -> bool {
    session.is_some_and(|s| !s.is_empty() && params["sessionId"] == s)
}
fn permission(params: &Value, session: Option<&str>, allow: bool) -> Value {
    let allow = allow
        && matches_session(params, session)
        && params["toolCall"]["toolCallId"]
            .as_str()
            .is_some_and(|s| !s.is_empty());
    if let Some(options) = params["options"]
        .as_array()
        .filter(|a| a.iter().all(Value::is_object))
    {
        let mut counts = std::collections::HashMap::new();
        for option in options {
            if let Some(id) = option["optionId"].as_str() {
                *counts.entry(id).or_insert(0usize) += 1;
            }
        }
        for kind in ["allow_once", "reject_once"] {
            if kind == "allow_once" && !allow {
                continue;
            }
            for choice in options {
                if choice["kind"] == kind
                    && let Some(id) = choice["optionId"].as_str()
                    && !id.is_empty()
                    && counts.get(id) == Some(&1)
                {
                    return json!({"outcome":"selected","optionId":id});
                }
            }
        }
    }
    json!({"outcome":"cancelled"})
}

#[derive(Default)]
struct Selection {
    option: Option<String>,
    models: Vec<Value>,
}
impl Selection {
    fn apply(&mut self, info: &Value) {
        let options = info["configOptions"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut reports = vec![];
        for o in options {
            if o["category"] == "model" || o["id"] == "model" {
                self.option = o["id"].as_str().map(str::to_owned);
                if !o["currentValue"].is_null() && o["currentValue"] != "" {
                    reports.push(o["currentValue"].clone())
                }
            }
        }
        let current = &info["models"]["currentModelId"];
        // Antigravity reports the same choice as a model plus level and as a single ID.
        let levels: Vec<_> = options
            .iter()
            .filter(|o| o["id"] == "thought_level")
            .map(|o| &o["currentValue"])
            .collect();
        if current == "gemini-4-neon-high"
            && levels.len() == 1
            && levels[0] == "high"
            && options
                .iter()
                .any(|o| o["id"] == "model" && o["currentValue"] == "gemini-4-neon")
            && reports.iter().all(|m| m == "gemini-4-neon")
        {
            self.models = vec![json!("gemini-4-neon"), current.clone()];
            return;
        }
        if !current.is_null() && current != "" {
            reports.push(current.clone())
        }
        if let Some(first) = reports.first() {
            self.models = if reports.iter().all(|v| v == first) {
                vec![first.clone()]
            } else {
                vec![Value::Null]
            };
        }
    }
    fn check(&self, model: &Value) -> &'static str {
        if self.models.is_empty() {
            "unverified"
        } else if self.models.contains(model) {
            "matched"
        } else {
            "mismatch"
        }
    }
}

pub struct Agent {
    child: Child,
    input: ChildStdin,
    lines: BufReader<ChildStdout>,
    partial: Vec<u8>,
    seq: u64,
    session: Option<String>,
    allow: bool,
    selection: Selection,
    messages: Vec<Value>,
    answer: String,
    chunks: usize,
    message_bytes: usize,
    pub sent: bool,
    stopped: bool,
}
fn confirmed(result: &Value) -> bool {
    matches!(
        result["stopReason"].as_str(),
        Some("cancelled" | "end_turn" | "max_tokens" | "max_turn_requests" | "refusal")
    )
}
impl Agent {
    pub fn launch(profile: &Value, cwd: &str) -> io::Result<Self> {
        let mut child = Command::new(profile["command"].as_str().unwrap_or_default())
            .args(
                profile["args"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str),
            )
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let input = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("Missing agent stdin"))?;
        let output = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("Missing agent stdout"))?;
        Ok(Self {
            child,
            input,
            lines: BufReader::new(output),
            partial: vec![],
            seq: 0,
            session: None,
            allow: profile["permission"] == "allow",
            selection: Selection::default(),
            messages: vec![],
            answer: String::new(),
            chunks: 0,
            message_bytes: 0,
            sent: false,
            stopped: false,
        })
    }
    async fn write(&mut self, mut packet: Value) -> Result<()> {
        packet["jsonrpc"] = json!("2.0");
        self.input
            .write_all(format!("{packet}\n").as_bytes())
            .await
            .map_err(|_| Failure::Lost)
    }
    async fn read(&mut self) -> Result<Value> {
        tokio::task::yield_now().await;
        // Cancellation can interrupt a read; retain the prefix for the stop handshake.
        let remaining = (crate::MAX_LINE + 1).saturating_sub(self.partial.len());
        (&mut self.lines)
            .take(remaining as u64)
            .read_until(b'\n', &mut self.partial)
            .await
            .map_err(|_| Failure::Lost)?;
        if self.partial.len() > crate::MAX_LINE && !self.partial.ends_with(b"\n") {
            return Err(Failure::Lost);
        }
        let packet = std::str::from_utf8(&self.partial)
            .ok()
            .and_then(crate::json_input::strict_json)
            .ok_or(Failure::Lost);
        self.partial.clear();
        packet
    }
    fn incoming(&mut self, p: &Value, turn: Option<&mut Turn<'_>>) -> Result<Option<Value>> {
        let params = &p["params"];
        let scoped = matches_session(params, self.session.as_deref());
        if p["method"] == "session/request_permission" {
            if scoped && let Some(t) = turn {
                t.observe_permission(&p["id"], self.sent)?
            }
            let choice = permission(params, self.session.as_deref(), self.allow);
            return Ok(Some(json!({"id":p["id"],"result":{"outcome":choice}})));
        }
        if p.get("id").is_some() {
            return Ok(Some(
                json!({"id":p["id"],"error":{"code":-32601,"message":"Unsupported"}}),
            ));
        }
        if scoped && p["method"] == "session/update" {
            let update = &params["update"];
            let collect = turn.as_ref().is_some_and(|t| t.history || self.sent);
            if self.sent
                && let Some(t) = turn
            {
                t.observe_update(update)?
            }
            match update["sessionUpdate"].as_str() {
                Some(kind @ ("agent_message_chunk" | "user_message_chunk"))
                    if collect && update["content"]["type"] == "text" =>
                {
                    let text = update["content"]["text"].as_str().ok_or(Failure::Lost)?;
                    self.message_bytes += text.len();
                    self.chunks += 1;
                    if self.message_bytes > 4 << 20 || self.chunks > 16_384 {
                        return Err(Failure::MessageLimit);
                    }
                    let agent = kind == "agent_message_chunk";
                    if self.sent {
                        if agent {
                            self.answer.push_str(text);
                        }
                    } else {
                        let role = if agent { "agent" } else { "user" };
                        self.messages.push(json!({"role":role,"text":text}));
                    }
                }
                Some("config_option_update") => self.selection.apply(update),
                _ => (),
            }
        }
        Ok(None)
    }
    async fn rpc(&mut self, turn: &mut Turn<'_>, method: &str, params: Value) -> Result<Value> {
        self.seq += 1;
        let packet = json!({"jsonrpc":"2.0","id":self.seq,"method":method,"params":params});
        let payload = format!("{packet}\n");
        let (deadline, reason) = turn.deadline()?;
        timeout_at(deadline, self.input.write_all(payload.as_bytes()))
            .await
            .map_err(|_| Failure::Expired(reason))?
            .map_err(|_| Failure::Lost)?;
        if method == "session/prompt" {
            self.sent = true
        }
        loop {
            let (deadline, reason) = turn.deadline()?;
            let packet = timeout_at(deadline, self.read())
                .await
                .map_err(|_| Failure::Expired(reason))??;
            if packet.get("method").is_some() {
                if let Some(reply) = self.incoming(&packet, Some(turn))? {
                    let (deadline, reason) = turn.deadline()?;
                    timeout_at(deadline, self.write(reply))
                        .await
                        .map_err(|_| Failure::Expired(reason))??;
                }
            } else if packet["id"] == self.seq {
                if packet.get("error").is_some() {
                    return Err(Failure::Rejected);
                }
                return packet.get("result").cloned().ok_or(Failure::Lost);
            }
        }
    }
    async fn open(&mut self, t: &mut Turn<'_>) -> Result<()> {
        let info = self
            .rpc(
                t,
                "initialize",
                json!({"protocolVersion":1,"clientCapabilities":{}}),
            )
            .await?;
        if info["protocolVersion"] != 1 {
            return Err(Failure::Rejected);
        }
        let cwd = t.row["cwd"].clone();
        let opened = if let Some(old) = t.old {
            if info["agentCapabilities"]["loadSession"] != true {
                return Err(Failure::Unsupported);
            }
            self.session = old["session"].as_str().map(str::to_owned);
            let opened = self
                .rpc(
                    t,
                    "session/load",
                    json!({"cwd":cwd,"sessionId":self.session,"mcpServers":[]}),
                )
                .await
                .map_err(session_error)?;
            if !opened.is_object()
                || opened
                    .get("sessionId")
                    .is_some_and(|id| id != &old["session"])
            {
                return Err(Failure::Session);
            }
            opened
        } else {
            let opened = self
                .rpc(t, "session/new", json!({"cwd":cwd,"mcpServers":[]}))
                .await
                .map_err(session_error)?;
            self.session = opened["sessionId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            if self.session.is_none() {
                return Err(Failure::Session);
            }
            opened
        };
        self.selection.apply(&opened);
        Ok(())
    }
    async fn switch(&mut self, t: &mut Turn<'_>, model: &Value) -> Result<()> {
        self.selection.models.clear();
        let result = if let Some(option) = &self.selection.option {
            self.rpc(
                t,
                "session/set_config_option",
                json!({"sessionId":self.session,"configId":option,"value":model}),
            )
            .await?
        } else {
            self.rpc(
                t,
                "session/set_model",
                json!({"sessionId":self.session,"modelId":model}),
            )
            .await?
        };
        self.selection.apply(&result);
        Ok(())
    }
    pub async fn exchange(
        &mut self,
        t: &mut Turn<'_>,
        entry: &Value,
        job: &Value,
    ) -> Result<Value> {
        self.open(t).await?;
        if t.history
            && let Some(old) = t.old
        {
            let status = if crate::records::unresolved(old).is_some() {
                json!("unknown")
            } else {
                old["status"].clone()
            };
            return Ok(json!({"status":"loaded","messages":self.messages,"work_status":status}));
        }
        let model = &entry["model"];
        let mut require = false;
        if t.old.is_some_and(|old| old["model"] != *model) {
            require = self.selection.check(model) == "mismatch";
            match self.switch(t, model).await {
                Err(Failure::Rejected) => return Ok(json!({"status":"model_switch_failed"})),
                other => other?,
            }
        }
        let check = self.selection.check(model);
        t.row["model_check"] = json!(check);
        if check == "mismatch"
            || check == "unverified" && (require || entry["allow_unverified"] != true)
        {
            return Ok(json!({"status":format!("model_{check}")}));
        }
        t.row["session"] = json!(self.session);
        t.row["status"] = json!("running");
        t.persist(true)?;
        let result = self
            .rpc(
                t,
                "session/prompt",
                json!({"sessionId":self.session,"prompt":[{"type":"text","text":job["prompt"]}]}),
            )
            .await?;
        self.finish_prompt(t, &result)
    }
    fn finish_prompt(&mut self, t: &Turn<'_>, result: &Value) -> Result<Value> {
        self.stopped = confirmed(result);
        t.deadline()?;
        Ok(match result["stopReason"].as_str().ok_or(Failure::Lost)? {
            "cancelled" => json!({"status":"cancelled"}),
            "end_turn" if self.answer.is_empty() => json!({"status":"no_answer"}),
            "end_turn" => json!({"status":"answered","answer":self.answer}),
            reason if self.stopped => json!({"status":"incomplete","reason":reason}),
            _ => return Err(Failure::Lost),
        })
    }
    async fn request_stop(&mut self) -> Result<bool> {
        self.write(json!({"method":"session/cancel","params":{"sessionId":self.session}}))
            .await?;
        loop {
            let p = self.read().await?;
            if p.get("method").is_some() {
                if let Some(reply) = self.incoming(&p, None)? {
                    self.write(reply).await?
                }
            } else if p["id"] == self.seq {
                return Ok(confirmed(&p["result"]));
            }
        }
    }
    pub async fn cancel(&mut self) -> bool {
        self.stopped
            || self.sent
                && matches!(
                    timeout(Duration::from_secs(1), self.request_stop()).await,
                    Ok(Ok(true))
                )
    }
    pub async fn close(&mut self) {
        if let Some(id) = self.child.id() {
            let _ = kill(Pid::from_raw(id as i32), Signal::SIGTERM);
        }
        let _ = self.input.shutdown().await;
        if timeout(Duration::from_millis(500), self.child.wait())
            .await
            .is_err()
        {
            let _ = self.child.start_kill();
        }
    }
}

fn session_error(error: Failure) -> Failure {
    if matches!(error, Failure::Rejected) {
        Failure::Session
    } else {
        error
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(start_paused = true)]
    async fn expiry_after_session_save_blocks_delivery_and_late_end_only_confirms_stop() {
        for (idle, total, expected) in [(10, 20, "idle"), (20, 10, "total")] {
            let dir = tempfile::tempdir_in(".").unwrap();
            let file = dir.path().join("record.json");
            let profile = json!({"command":"python3","args":["-B",std::path::Path::new("peer.py").canonicalize().unwrap(),"a"],"idle":idle,"total":total});
            let mut agent = Agent::launch(&profile, dir.path().to_str().unwrap()).unwrap();
            agent.session = Some("session-a".into());
            let mut row = json!({"session":"session-a","status":"running"});
            let mut turn = Turn::new(&mut row, None, false, &file, &profile);
            assert!(turn.persist(true).is_ok());
            tokio::time::advance(Duration::from_secs(10)).await;
            let sent = agent
                .rpc(
                    &mut turn,
                    "session/prompt",
                    json!({"sessionId":"session-a","prompt":[{"type":"text","text":"late"}]}),
                )
                .await;
            assert!(matches!(sent,Err(Failure::Expired(reason)) if reason==expected));
            assert!(!agent.sent);
            assert!(!dir.path().join("session-a").exists());
            let late = agent.finish_prompt(&turn, &json!({"stopReason":"end_turn"}));
            assert!(matches!(late,Err(Failure::Expired(reason)) if reason==expected));
            assert!(agent.cancel().await);
            agent.close().await;
        }
    }
    #[test]
    fn duplicate_permission_ids_are_ambiguous_even_across_kinds() {
        let params = json!({"sessionId":"s","toolCall":{"toolCallId":"t"},"options":[
            {"kind":"allow_once","optionId":"shared"},
            {"kind":"allow_always","optionId":"shared"},
            {"kind":"reject_once","optionId":"no"}
        ]});
        assert_eq!(
            permission(&params, Some("s"), true),
            json!({"outcome":"selected","optionId":"no"})
        );
    }
    #[test]
    fn malformed_tool_ids_never_authorize() {
        for id in [json!(1), json!(["tool"])] {
            let request = json!({"sessionId":"s","toolCall":{"toolCallId":id},"options":[{"optionId":"yes","kind":"allow_once"}]});
            assert_eq!(
                permission(&request, Some("s"), true),
                json!({"outcome":"cancelled"})
            );
        }
    }
}
