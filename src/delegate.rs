use crate::{
    Value,
    acp::{Agent, Failure},
    json,
    progress::Progress,
    records::{self, fingerprint, now, unresolved},
    registry::Agents,
    storage,
};
use futures_util::future::join_all;
use std::{io, path::Path, time::Duration};
use tokio::{sync::watch, time::Instant};
use uuid::Uuid;

pub struct Turn<'a> {
    pub row: &'a mut Value,
    pub old: Option<&'a Value>,
    pub history: bool,
    path: &'a Path,
    start: Instant,
    state: Progress,
}
impl<'a> Turn<'a> {
    pub fn new(
        row: &'a mut Value,
        old: Option<&'a Value>,
        history: bool,
        path: &'a Path,
        profile: &Value,
    ) -> Self {
        let seconds = |key: &str| profile[key].as_f64().unwrap_or_default();
        Self {
            row,
            path,
            old,
            history,
            start: Instant::now(),
            state: Progress::new(seconds("idle"), seconds("total")),
        }
    }
    fn elapsed(&self) -> f64 {
        self.start.elapsed().as_secs_f64()
    }
    pub fn deadline(&self) -> Result<(Instant, &'static str), Failure> {
        let (limit, reason) = self.state.limit();
        if self.elapsed() >= limit {
            return Err(Failure::Expired(reason));
        }
        Ok((
            self.start + Duration::from_secs_f64(limit.min(1e12)),
            reason,
        ))
    }
    pub fn persist(&mut self, sent: bool) -> Result<(), Failure> {
        if self.history {
            return Ok(());
        }
        self.row["time"] = json!(now());
        if let Some(old) = self.old
            && !sent
        {
            // A failed retry must not displace the last unresolved work, even
            // when the running record was saved just before a failed write.
            if unresolved(old).is_some() {
                records::save(self.path, old)
            } else {
                let mut original = old.clone();
                original["attempt"] = self.row.clone();
                records::save(self.path, &original)
            }
        } else {
            records::save(self.path, self.row)
        }
        .map_err(|_| Failure::Storage)
    }
    fn advance(&mut self, change: Option<Value>, sent: bool) -> Result<(), Failure> {
        if let Some(mut event) = change {
            event["time"] = json!(now());
            self.row["progress"] = event;
            self.persist(sent)?;
        }
        Ok(())
    }
    pub fn observe_permission(&mut self, id: &Value, sent: bool) -> Result<(), Failure> {
        let change = self.state.permission(self.elapsed(), id);
        self.advance(change, sent)
    }
    pub fn observe_update(&mut self, event: &Value) -> Result<(), Failure> {
        let change = self.state.update(self.elapsed(), event);
        self.advance(change, true)
    }
    fn finish(&mut self, sent: bool, result: &Value) -> Result<(), Failure> {
        for key in ["status", "reason", "stopped"] {
            if let Some(value) = result.get(key) {
                self.row[key] = value.clone()
            }
        }
        self.persist(sent)?;
        for key in ["answer", "messages", "work_status"] {
            if let Some(value) = result.get(key) {
                self.row[key] = value.clone()
            }
        }
        Ok(())
    }
}
fn interruption(reason: &str, stopped: bool) -> Value {
    json!({"reason":reason,"stopped":stopped,"status":if stopped{"cancelled"}else{"unknown"}})
}
async fn run(
    t: &mut Turn<'_>,
    entry: &Value,
    profile: &Value,
    job: &Value,
    mut cancel: watch::Receiver<bool>,
) -> Result<(), Failure> {
    if t.old.is_none() {
        t.row["status"] = json!("running")
    }
    t.persist(false)?;
    let Ok(mut agent) = Agent::launch(profile, t.row["cwd"].as_str().unwrap_or_default()) else {
        return t.finish(false, &json!({"status":"launch_failed"}));
    };
    let outcome = tokio::select! {
        biased;
        _=cancel.wait_for(|v|*v)=>Err(Failure::Expired("disconnected")),
        result=agent.exchange(t,entry,job)=>result,
    };
    let result = match outcome {
        Ok(value) => value,
        Err(Failure::Expired(reason)) => interruption(reason, agent.cancel().await),
        Err(Failure::MessageLimit) if agent.sent => {
            interruption("message_limit", agent.cancel().await)
        }
        Err(Failure::MessageLimit) => json!({"status":"load_failed","reason":"message_limit"}),
        Err(Failure::Lost) => json!({"status":"unknown"}),
        Err(Failure::Storage) if agent.sent => interruption("storage_error", agent.cancel().await),
        Err(Failure::Storage) => json!({"status":"storage_error"}),
        Err(Failure::Unsupported) => json!({"status":"load_unsupported"}),
        Err(Failure::Session) => {
            json!({"status":if t.old.is_some(){"load_failed"}else{"session_failed"}})
        }
        Err(Failure::Rejected) => json!({"status":"agent_error"}),
    };
    let saved = t.finish(agent.sent, &result);
    agent.close().await;
    if saved.is_err() && agent.sent && result["status"] == "unknown" {
        // The durable running record will recover as unknown, too.
        t.row["reason"] = json!("storage_error");
        return Ok(());
    }
    saved
}
fn blocked(
    old: &Value,
    row: &Value,
    job: &Value,
    history: bool,
    entry: &Value,
    profile: &Value,
) -> Option<&'static str> {
    if !old["session"].as_str().is_some_and(|s| !s.is_empty()) {
        return Some("session_missing");
    }
    if old["agent"] != row["agent"] {
        return Some("agent_changed");
    }
    if old["history"] != row["history"] {
        return Some("history_changed");
    }
    if job.get("profile").is_none()
        && old["fingerprint"] != row["fingerprint"]
        && old["fingerprint"] != records::legacy_fingerprint(profile, entry)
    {
        return Some("profile_changed");
    }
    if !history && job.get("model").unwrap_or(&old["model"]) != &row["model"] {
        return Some("model_changed");
    }
    if !history && unresolved(old).is_some() && job["continue_unknown"] != true {
        return Some("unknown");
    }
    None
}
async fn execute(
    row: &mut Value,
    agents: &Agents,
    job: &Value,
    history: bool,
    cancel: watch::Receiver<bool>,
) -> io::Result<()> {
    let path = records::path(row["id"].as_str().unwrap_or_default())?;
    let _claim = storage::claim(&path, job.get("id").is_none())?;
    let old = if job.get("id").is_some() {
        let mut old = records::read(&path)?;
        if old["cwd"] != row["cwd"] {
            row["status"] = json!("wrong_workdir");
            return Ok(());
        }
        records::recover(&path, &mut old)?;
        row["name"] = old["name"].clone();
        if job.get("name").is_some_and(|v| v != &row["name"]) {
            row["status"] = json!("name_changed");
            return Ok(());
        }
        Some(old)
    } else {
        if job.get("model").is_some() || job.get("continue_unknown").is_some() {
            row["status"] = json!("invalid_arguments");
            return Ok(());
        }
        None
    };
    let selected = job
        .get("profile")
        .or_else(|| old.as_ref()?.get("profile"))
        .and_then(Value::as_str);
    let entry = row["name"].as_str().and_then(|n| agents.get(n));
    let Some((entry, selected, profile)) = entry
        .zip(selected)
        .and_then(|(e, s)| Some((e, s, e["profiles"].get(s)?)))
    else {
        row["status"] = json!("not_registered");
        return Ok(());
    };
    let mut candidate = row.clone();
    candidate["agent"] = entry["agent"].clone();
    candidate["history"] = profile["history"].clone();
    candidate["model"] = entry["model"].clone();
    candidate["fingerprint"] = json!(fingerprint(profile, entry));
    candidate["profile"] = json!(selected);
    if let Some(previous) = &old
        && let Some(status) = blocked(previous, &candidate, job, history, entry, profile)
    {
        row["status"] = json!(status);
        row["progress"] = unresolved(previous).unwrap_or(previous)["progress"].clone();
        return Ok(());
    }
    *row = candidate;
    let mut turn = Turn::new(row, old.as_ref(), history, &path, profile);
    run(&mut turn, entry, profile, job, cancel)
        .await
        .map_err(|_| io::Error::other("Cannot save consultation"))
}
fn id() -> String {
    Uuid::new_v4().simple().to_string()
}
pub async fn delegate(
    agents: &Agents,
    args: &Value,
    history: bool,
    cancel: &watch::Receiver<bool>,
) -> anyhow::Result<Value> {
    let jobs = if history {
        std::slice::from_ref(args)
    } else {
        args["jobs"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
    };
    let requested = Path::new(args["cwd"].as_str().unwrap_or_default());
    let cwd = (history || requested.is_absolute())
        .then(|| crate::directory(requested).ok())
        .flatten();
    let subject = args["subject"].as_str().unwrap_or_default();
    let shared = subject.len() + cwd.as_ref().map_or(0, |path| path.as_os_str().len());
    if shared.saturating_mul(jobs.len()) > 4 << 20 {
        return Ok(json!({"error":"invalid_arguments"}));
    }
    let batch = id();
    if let Some(path) = &cwd {
        records::recover_and_prune(path)?;
    }
    let mut results=join_all(jobs.iter().map(|job|async{
        let Some(path)=&cwd else{return json!({"status":"invalid_workdir"})};
        let key=job.get("id").cloned().unwrap_or_else(||json!(id()));
        let mut row=json!({"id":key,"name":job["name"],"subject":subject,"batch":batch,"cwd":path,"status":"starting"});
        if let Err(error)=execute(&mut row,agents,job,history,cancel.clone()).await{
            row["status"]=json!(match error.kind(){
                io::ErrorKind::WouldBlock=>"busy",
                io::ErrorKind::NotFound=>"not_found",
                _=>"storage_error"
            });
        }
        row
    })).await;
    Ok(if history {
        results.remove(0)
    } else {
        Value::Array(results)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{future::poll_fn, pin::pin, task::Poll};
    use tokio::time::advance;

    #[tokio::test(start_paused = true)]
    async fn only_due_jobs_cancel_while_the_other_answer_survives() {
        // Prevent automatic time jumps while the external fixture is doing I/O.
        let (guard, release) = tokio::sync::oneshot::channel::<()>();
        let blocker = tokio::task::spawn_blocking(move || release.blocking_recv());
        let dir = tempfile::tempdir_in(".").unwrap();
        let cwd = dir.path().canonicalize().unwrap();
        let peer = Path::new("peer.py").canonicalize().unwrap();
        let (_send, rx) = watch::channel(false);
        let worker = |name: &'static str, idle: f64, total: f64, flag: &'static str| {
            let profile = json!({"command":"python3","args":["-B",peer,name,flag]});
            let mut row = json!({"cwd":cwd,"status":"starting"});
            let path = cwd.join(format!("{name}.json"));
            let receiver = rx.clone();
            async move {
                let mut turn = Turn {
                    row: &mut row,
                    old: None,
                    history: false,
                    path: &path,
                    start: Instant::now(),
                    state: Progress::new(idle, total),
                };
                let result = run(
                    &mut turn,
                    &json!({"model":"m"}),
                    &profile,
                    &json!({"prompt":"task"}),
                    receiver,
                )
                .await;
                assert!(result.is_ok());
                row
            }
        };
        let mut batch = pin!(async {
            tokio::join!(
                worker("a", 10., 30., "wait"),
                worker("b", 20., 12., "wait"),
                worker("c", 30., 40., "normal")
            )
        });
        let saved =
            |name: &str| records::read(&cwd.join(format!("{name}.json"))).unwrap_or_default();
        poll_fn(|cx| {
            assert!(batch.as_mut().poll(cx).is_pending());
            if saved("a")["progress"]["kind"] == "message"
                && saved("b")["progress"]["kind"] == "message"
                && saved("c")["status"] == "answered"
            {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
        advance(Duration::from_millis(10001)).await;
        poll_fn(|cx| {
            assert!(batch.as_mut().poll(cx).is_pending());
            if saved("a")["reason"] == "idle" {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
        assert_eq!(saved("b")["status"], "running");
        advance(Duration::from_secs(2)).await;
        let ready = poll_fn(|cx| {
            let result = batch.as_mut().poll(cx);
            if result.is_ready() || saved("b")["status"] != "running" {
                Poll::Ready(result)
            } else {
                Poll::Pending
            }
        })
        .await;
        guard.send(()).unwrap();
        let _ = blocker.await;
        let (a, b, c) = match ready {
            Poll::Ready(rows) => rows,
            Poll::Pending => batch.await,
        };
        assert_eq!(a["status"], "cancelled");
        assert_eq!(b["reason"], "total");
        assert_eq!(b["stopped"], true);
        assert_eq!(c["answer"], "c");
        assert!(!cwd.join("cancel-c").exists());
    }
    #[tokio::test(start_paused = true)]
    async fn a_load_permission_extends_idle_but_never_total() {
        let dir = tempfile::tempdir_in(".").unwrap();
        let path = dir.path().join("saved.json");
        let old = json!({"session":"original","status":"answered"});
        let mut row = json!({"status":"starting"});
        let mut turn = Turn {
            row: &mut row,
            old: Some(&old),
            history: false,
            path: &path,
            start: Instant::now(),
            state: Progress::new(10., 14.),
        };
        advance(Duration::from_secs(5)).await;
        assert!(turn.observe_permission(&json!("request"), false).is_ok());
        let original = records::read(&path).unwrap();
        assert_eq!(original["attempt"]["progress"]["kind"], "permission");
        assert_eq!(original["session"], "original");
        advance(Duration::from_secs(6)).await;
        assert!(turn.deadline().is_ok());
        advance(Duration::from_secs(3)).await;
        assert!(matches!(turn.deadline(), Err(Failure::Expired("total"))));
    }
    #[tokio::test(start_paused = true)]
    async fn history_timeout_preserves_unknown_work() {
        let dir = tempfile::tempdir_in(".").unwrap();
        let path = dir.path().join("saved.json");
        let old = json!({"session":"original","status":"unknown"});
        records::save(&path, &old).unwrap();
        let mut row = json!({"status":"starting","cwd":dir.path()});
        let mut turn = Turn {
            row: &mut row,
            old: Some(&old),
            history: true,
            path: &path,
            start: Instant::now(),
            state: Progress::new(10., 20.),
        };
        let profile = json!({"command":"python3","args":["-B",Path::new("peer.py").canonicalize().unwrap(),"a","stall-load"]});
        let (_tx, rx) = watch::channel(false);
        advance(Duration::from_secs(10)).await;
        assert!(
            run(&mut turn, &json!({}), &profile, &json!({}), rx)
                .await
                .is_ok()
        );
        assert_eq!(row["reason"], "idle");
        assert_eq!(row["stopped"], false);
        assert_eq!(records::read(&path).unwrap(), old);
        assert!(!dir.path().join("cancel-a").exists());
    }
    #[test]
    fn late_stop_confirms_cancellation_not_success() {
        for reason in ["idle", "total"] {
            let row = interruption(reason, true);
            assert_eq!(
                row,
                json!({"status":"cancelled","stopped":true,"reason":reason})
            );
        }
    }
}
