mod permission;
mod selection;
mod transcript;
mod transport;

use crate::{
    Value, json,
    turn::{Failure, Turn},
};
use permission::{matches_session, permission};
use selection::Selection;
use std::{io, time::Duration};
use tokio::time::{timeout, timeout_at};
use transcript::Transcript;
use transport::Transport;

type Result<T> = std::result::Result<T, Failure>;

enum Phase<'a, 'b> {
    Active(&'a mut Turn<'b>),
    Stopping(Option<&'a crate::activity::Recorder>),
}

pub struct Agent {
    transport: Transport,
    seq: u64,
    session: Option<String>,
    allow: bool,
    selection: Selection,
    transcript: Transcript,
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
        Ok(Self {
            transport: Transport::launch(profile, cwd)?,
            seq: 0,
            session: None,
            allow: profile["permission"] == "allow",
            selection: Selection::default(),
            transcript: Transcript::default(),
            sent: false,
            stopped: false,
        })
    }
    fn incoming(&mut self, p: &Value, phase: Phase<'_, '_>) -> Result<Option<Value>> {
        let params = &p["params"];
        let scoped = matches_session(params, self.session.as_deref());
        if p["method"] == "session/request_permission" {
            let allow = self.allow && matches!(phase, Phase::Active(_));
            if scoped && let Phase::Active(t) = phase {
                t.observe_permission(&p["id"], self.sent)?
            }
            let choice = permission(params, self.session.as_deref(), allow);
            return Ok(Some(json!({"id":p["id"],"result":{"outcome":choice}})));
        }
        if p.get("id").is_some() {
            return Ok(Some(
                json!({"id":p["id"],"error":{"code":-32601,"message":"Unsupported"}}),
            ));
        }
        if scoped && p["method"] == "session/update" {
            self.session_update(&params["update"], phase)?;
        }
        Ok(None)
    }

    fn session_update(&mut self, update: &Value, phase: Phase<'_, '_>) -> Result<()> {
        if self.sent {
            let recorder = match &phase {
                Phase::Active(turn) => turn.recorder.as_ref(),
                Phase::Stopping(recorder) => *recorder,
            };
            let collected = self.transcript.collect(update, false);
            if update["sessionUpdate"] == "agent_message_chunk"
                && update["content"]["type"] == "text"
                && let Some(recorder) = recorder
            {
                match update["content"]["text"].as_str() {
                    Some(text) if collected.is_ok() => recorder.chunk(text),
                    _ => recorder.gap(),
                }
            }
            // During cancellation only the original stop acknowledgement
            // matters. Neither progress nor a transcript limit may abort it.
            if let Phase::Active(turn) = phase {
                turn.observe_update(update)?;
                collected?;
            }
        } else if matches!(phase, Phase::Active(turn) if turn.history) {
            self.transcript.collect(update, true)?;
        }
        if update["sessionUpdate"] == "config_option_update" {
            self.selection.apply(update);
        }
        Ok(())
    }

    async fn send_request(&mut self, turn: &Turn<'_>, method: &str, params: Value) -> Result<()> {
        self.seq += 1;
        let mut packet = json!({"jsonrpc":"2.0","id":self.seq,"method":method});
        packet["params"] = params;
        let payload = format!("{packet}\n");
        let (deadline, reason) = turn.deadline()?;
        timeout_at(deadline, self.transport.send(&payload))
            .await
            .map_err(|_| Failure::Expired(reason))??;
        if method == "session/prompt" {
            self.sent = true;
            if let Some(recorder) = &turn.recorder
                && let Some(text) = packet["params"]["prompt"][0]["text"].as_str()
            {
                recorder.sent(text)
            }
        }
        Ok(())
    }

    async fn rpc(&mut self, turn: &mut Turn<'_>, method: &str, params: Value) -> Result<Value> {
        self.send_request(turn, method, params).await?;
        loop {
            let (deadline, reason) = turn.deadline()?;
            let mut packet = timeout_at(deadline, self.transport.read())
                .await
                .map_err(|_| Failure::Expired(reason))??;
            if packet.get("method").is_some() {
                if let Some(reply) = self.incoming(&packet, Phase::Active(turn))? {
                    let (deadline, reason) = turn.deadline()?;
                    timeout_at(deadline, self.transport.write(reply))
                        .await
                        .map_err(|_| Failure::Expired(reason))??;
                }
            } else if packet["id"] == self.seq {
                if packet.get("error").is_some() {
                    return Err(Failure::Rejected);
                }
                return packet
                    .get_mut("result")
                    .map(Value::take)
                    .ok_or(Failure::Lost);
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
        self.selection.opened(&opened, &t.row["model"]);
        Ok(())
    }
    async fn switch(&mut self, t: &mut Turn<'_>, model: &Value) -> Result<()> {
        self.selection.begin_switch(model);
        let result = if let Some(option) = self.selection.switch_option() {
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
            let mut loaded = json!({"status":"loaded","work_status":status});
            loaded["messages"] = self.transcript.take_history();
            return Ok(loaded);
        }
        let model = &entry["model"];
        let initial_mismatch = self.selection.check(model) == "mismatch";
        let select_new = t.old.is_none() && initial_mismatch && self.selection.can_select();
        if select_new || t.old.is_some_and(|old| old["model"] != *model) {
            match self.switch(t, model).await {
                Err(Failure::Rejected) => return Ok(json!({"status":"model_switch_failed"})),
                other => other?,
            }
        }
        let check = self.selection.check(model);
        t.row["model_check"] = json!(check);
        if check == "mismatch"
            || check == "unverified" && (initial_mismatch || entry["allow_unverified"] != true)
        {
            return Ok(json!({"status":format!("model_{check}")}));
        }
        t.save_before_delivery(self.session.as_deref().ok_or(Failure::Session)?)?;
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
            "end_turn" => self.transcript.finish_answer(),
            reason if self.stopped => json!({"status":"incomplete","reason":reason}),
            _ => return Err(Failure::Lost),
        })
    }
    async fn request_stop(&mut self, recorder: Option<&crate::activity::Recorder>) -> Result<bool> {
        self.transport
            .write(json!({"method":"session/cancel","params":{"sessionId":self.session}}))
            .await?;
        loop {
            let p = self.transport.read().await?;
            if p.get("method").is_some() {
                if let Some(reply) = self.incoming(&p, Phase::Stopping(recorder))? {
                    self.transport.write(reply).await?
                }
            } else if p["id"] == self.seq {
                return Ok(p.get("error").is_none() && confirmed(&p["result"]));
            }
        }
    }
    pub async fn cancel(&mut self, recorder: Option<&crate::activity::Recorder>) -> bool {
        self.stopped
            || self.sent
                && matches!(
                    timeout(Duration::from_secs(1), self.request_stop(recorder)).await,
                    Ok(Ok(true))
                )
    }
    pub async fn close(&mut self) {
        self.transport.close().await;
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
            let file = crate::records::RecordPath::fixture(&dir.path().join("record.json"));
            let profile = json!({"command":"python3","args":["-B",std::path::Path::new("tests/peer.py").canonicalize().unwrap(),"a"],"idle":idle,"total":total});
            let mut agent = Agent::launch(&profile, dir.path().to_str().unwrap()).unwrap();
            agent.session = Some("session-a".into());
            let mut row = json!({"session":"session-a","status":"running"});
            let mut turn = Turn::new(&mut row, None, false, &file, &profile);
            assert!(turn.save_before_delivery("session-a").is_ok());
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
            assert!(agent.cancel(None).await);
            agent.close().await;
        }
    }
}
