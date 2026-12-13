mod launch;
use crate::{
    Value,
    acp::Agent,
    json,
    records::{self, unresolved},
    registry::Agents,
    storage,
    turn::{Failure, Turn},
};
use futures_util::future::join_all;
use launch::Launch;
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
    let old = if !fresh {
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
fn new_id() -> String {
    Uuid::new_v4().simple().to_string()
}

struct Batch<'a> {
    id: String,
    subject: &'a str,
    cwd: &'a Path,
    agents: &'a Agents,
    cancel: &'a watch::Receiver<bool>,
    history: bool,
}

impl Batch<'_> {
    async fn run_job(&self, job: &Value, recorder: Option<crate::activity::Recorder>) -> Value {
        let mut row = json!({
            "id": job.get("id").cloned().unwrap_or_else(||json!(new_id())),
            "name": job["name"], "subject": self.subject, "batch": self.id,
            "cwd": self.cwd, "status": "starting"
        });
        if let Err(error) = execute(
            &mut row,
            self.agents,
            job,
            self.history,
            recorder,
            self.cancel.clone(),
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
    }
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
    let Some(cwd) = cwd else {
        return Ok(if history {
            json!({"status":"invalid_workdir"})
        } else {
            Value::Array(vec![
                json!({"status":"invalid_workdir","activity":"unavailable"});
                jobs.len()
            ])
        });
    };
    let batch = Batch {
        id: new_id(),
        subject,
        cwd: &cwd,
        agents,
        cancel,
        history,
    };
    records::recover_and_prune(&cwd)?;
    if history {
        return Ok(batch.run_job(args, None).await);
    }
    let archive = match crate::activity::begin(cwd.clone(), args, jobs).await {
        Ok(None) => return Ok(json!({"error":"invalid_discussion"})),
        Ok(batch) => batch,
        Err(_) => None,
    };
    let mut results = join_all(
        jobs.iter()
            .enumerate()
            .map(|(index, job)| batch.run_job(job, archive.as_ref().map(|a| a.job(index)))),
    )
    .await;
    if let Some(batch) = archive {
        batch.finish(&mut results).await
    } else {
        for row in &mut results {
            row["activity"] = json!("unavailable");
        }
    }
    Ok(Value::Array(results))
}

#[cfg(test)]
mod tests;
