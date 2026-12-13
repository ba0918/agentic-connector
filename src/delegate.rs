use crate::{
    Value,
    acp::Agent,
    json,
    records::{self, fingerprint, unresolved},
    registry::Agents,
    storage,
    turn::{Failure, Turn},
};
use futures_util::future::join_all;
use std::{io, path::Path};
use tokio::sync::watch;
use uuid::Uuid;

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
    t.begin()?;
    let Ok(mut agent) = Agent::launch(profile, t.row["cwd"].as_str().unwrap_or_default()) else {
        return t.finish(false, json!({"status":"launch_failed"}));
    };
    let outcome = tokio::select! {
        biased;
        _=cancel.wait_for(|v|*v)=>Err(Failure::Expired("disconnected")),
        result=agent.exchange(t,entry,job)=>result,
    };
    let result = match outcome {
        Ok(value) => value,
        Err(Failure::Expired(reason)) => {
            interruption(reason, agent.cancel(t.recorder.as_ref()).await)
        }
        Err(Failure::MessageLimit) if agent.sent => {
            interruption("message_limit", agent.cancel(t.recorder.as_ref()).await)
        }
        Err(Failure::MessageLimit) => json!({"status":"load_failed","reason":"message_limit"}),
        Err(Failure::Lost) => json!({"status":"unknown"}),
        Err(Failure::Storage) if agent.sent => {
            interruption("storage_error", agent.cancel(t.recorder.as_ref()).await)
        }
        Err(Failure::Storage) => json!({"status":"storage_error"}),
        Err(Failure::Unsupported) => json!({"status":"load_unsupported"}),
        Err(Failure::Session) => {
            json!({"status":if t.old.is_some(){"load_failed"}else{"session_failed"}})
        }
        Err(Failure::Rejected) => json!({"status":"agent_error"}),
    };
    if let Some(recorder) = &mut t.recorder {
        recorder.end(result["status"] == "answered");
    }
    let saved = t.finish(agent.sent, result);
    agent.close().await;
    if saved.is_err() && agent.sent && t.row["status"] == "unknown" {
        // The durable running record will recover as unknown, too.
        t.row["reason"] = json!("storage_error");
        return Ok(());
    }
    saved
}
struct Launch<'a> {
    entry: &'a Value,
    profile: &'a Value,
    profile_name: &'a str,
    fingerprint: String,
}

impl<'a> Launch<'a> {
    fn resolve(
        agents: &'a Agents,
        row: &Value,
        job: &'a Value,
        old: Option<&'a Value>,
    ) -> Option<Self> {
        let entry = agents.get(row["name"].as_str()?)?;
        let name = job
            .get("profile")
            .or_else(|| old?.get("profile"))?
            .as_str()?;
        let profile = entry["profiles"].get(name)?;
        Some(Self {
            entry,
            profile,
            profile_name: name,
            fingerprint: fingerprint(profile, entry),
        })
    }

    fn resume_blocker(&self, old: &Value, job: &Value, history: bool) -> Option<&'static str> {
        if !old["session"].as_str().is_some_and(|s| !s.is_empty()) {
            return Some("session_missing");
        }
        if old["agent"] != self.entry["agent"] {
            return Some("agent_changed");
        }
        if old["history"] != self.profile["history"] {
            return Some("history_changed");
        }
        if job.get("profile").is_none()
            && old["fingerprint"] != self.fingerprint
            && old["fingerprint"] != records::legacy_fingerprint(self.profile, self.entry)
        {
            return Some("profile_changed");
        }
        if !history && job.get("model").unwrap_or(&old["model"]) != &self.entry["model"] {
            return Some("model_changed");
        }
        if !history && unresolved(old).is_some() && job["continue_unknown"] != true {
            return Some("unknown");
        }
        None
    }

    fn record(self, row: &mut Value) {
        row["agent"] = self.entry["agent"].clone();
        row["history"] = self.profile["history"].clone();
        row["model"] = self.entry["model"].clone();
        row["fingerprint"] = Value::String(self.fingerprint);
        row["profile"] = json!(self.profile_name);
    }
}
async fn execute(
    row: &mut Value,
    agents: &Agents,
    job: &Value,
    history: bool,
    recorder: Option<crate::activity::Recorder>,
    cancel: watch::Receiver<bool>,
) -> io::Result<()> {
    let fresh = job.get("id").is_none();
    let path = records::path(row["id"].as_str().unwrap_or_default(), fresh)?;
    let _claim = storage::claim(path.checked()?, fresh)?;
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
    let Some(launch) = Launch::resolve(agents, row, job, old.as_ref()) else {
        row["status"] = json!("not_registered");
        return Ok(());
    };
    if let Some(previous) = &old
        && let Some(status) = launch.resume_blocker(previous, job, history)
    {
        row["status"] = json!(status);
        row["progress"] = unresolved(previous).unwrap_or(previous)["progress"].clone();
        return Ok(());
    }
    let (entry, profile) = (launch.entry, launch.profile);
    launch.record(row);
    let mut turn = Turn::new(row, old.as_ref(), history, &path, profile);
    turn.recorder = recorder;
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
    let archive = if !history && let Some(path) = cwd.clone() {
        let input = args.clone();
        match tokio::task::spawn_blocking(move || crate::activity::begin(&path, &input)).await {
            Ok(Ok(None)) => return Ok(json!({"error":"invalid_discussion"})),
            Ok(Ok(batch)) => batch,
            _ => None,
        }
    } else {
        None
    };
    let recording = archive.as_ref();
    let cwd = &cwd;
    let batch = &batch;
    let mut results = join_all(jobs.iter().enumerate().map(|(index, job)| async move {
        let Some(path) = cwd else {
            return json!({"status":"invalid_workdir"});
        };
        let mut row = json!({
            "id": job.get("id").cloned().unwrap_or_else(||json!(id())),
            "name": job["name"], "subject": subject, "batch": batch,
            "cwd": path, "status": "starting"
        });
        if let Err(error) = execute(
            &mut row,
            agents,
            job,
            history,
            recording.map(|b| b.job(index)),
            cancel.clone(),
        )
        .await
        {
            row["status"] = json!(match error.kind() {
                io::ErrorKind::WouldBlock => "busy",
                io::ErrorKind::NotFound => "not_found",
                _ => "storage_error",
            });
        }
        row
    }))
    .await;
    if let Some(batch) = archive {
        batch.finish(&mut results).await
    } else if !history {
        for row in &mut results {
            row["activity"] = json!("unavailable");
        }
    }
    Ok(if history {
        results.remove(0)
    } else {
        Value::Array(results)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{future::poll_fn, pin::pin, task::Poll, time::Duration};
    use tokio::time::advance;

    #[tokio::test(start_paused = true)]
    async fn only_due_jobs_cancel_while_the_other_answer_survives() {
        // Prevent automatic time jumps while the external fixture is doing I/O.
        let (guard, release) = tokio::sync::oneshot::channel::<()>();
        let blocker = tokio::task::spawn_blocking(move || release.blocking_recv());
        let dir = tempfile::tempdir_in(".").unwrap();
        let cwd = dir.path().canonicalize().unwrap();
        let peer = Path::new("tests/peer.py").canonicalize().unwrap();
        let (_send, rx) = watch::channel(false);
        let worker = |name: &'static str, idle: f64, total: f64, flag: &'static str| {
            let profile = json!({"command":"python3","args":["-B",peer,name,flag]});
            let mut row = json!({"cwd":cwd,"status":"starting"});
            let path = records::RecordPath::fixture(&cwd.join(format!("{name}.json")));
            let receiver = rx.clone();
            async move {
                let mut turn = Turn::new(
                    &mut row,
                    None,
                    false,
                    &path,
                    &json!({"idle":idle,"total":total}),
                );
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
        assert_eq!(a["reason"], "idle");
        assert_eq!(a["stopped"], true);
        assert_eq!(b["status"], "cancelled");
        assert_eq!(b["reason"], "total");
        assert_eq!(b["stopped"], true);
        assert!(a.get("answer").is_none() && b.get("answer").is_none());
        assert_eq!(c["answer"], "c");
        assert!(!cwd.join("cancel-c").exists());
    }
    #[tokio::test(start_paused = true)]
    async fn a_load_permission_extends_idle_but_never_total() {
        let dir = tempfile::tempdir_in(".").unwrap();
        let path = records::RecordPath::fixture(&dir.path().join("saved.json"));
        let old = json!({"session":"original","status":"answered"});
        let mut row = json!({"status":"starting"});
        let mut turn = Turn::new(
            &mut row,
            Some(&old),
            false,
            &path,
            &json!({"idle":10.,"total":14.}),
        );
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
    async fn history_expired_before_initialization_preserves_unknown_work() {
        let dir = tempfile::tempdir_in(".").unwrap();
        let path = records::RecordPath::fixture(&dir.path().join("saved.json"));
        let old = json!({"session":"original","status":"unknown"});
        records::save(&path, &old).unwrap();
        let mut row = json!({"status":"starting","cwd":dir.path()});
        let mut expired = {
            let limits = json!({"idle":10.,"total":20.});
            let turn = Turn::new(&mut row, Some(&old), true, &path, &limits);
            advance(Duration::from_secs(10)).await;
            turn
        };
        let profile = json!({"command":"python3","args":["-B",Path::new("tests/peer.py").canonicalize().unwrap(),"a","stall-load"]});
        let (_tx, rx) = watch::channel(false);
        assert!(
            run(&mut expired, &json!({}), &profile, &json!({}), rx)
                .await
                .is_ok()
        );
        assert_eq!(row["reason"], "idle");
        assert_eq!(row["stopped"], false);
        assert_eq!(records::read(&path).unwrap(), old);
        assert!(!dir.path().join("cancel-a").exists());
    }
}
