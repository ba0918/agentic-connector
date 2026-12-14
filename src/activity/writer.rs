use super::{Store, open_discussion, persist, reserve};
use crate::{
    Value, json,
    records::{self, now},
    storage::archive::identity,
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    os::unix::fs::DirBuilderExt,
    path::Path,
    sync::{Arc, Mutex, mpsc},
};
use tokio::task::{self, JoinHandle};
use uuid::Uuid;
#[derive(Default)]
struct Pending {
    prompt: Option<(f64, String)>,
    start: Option<f64>,
    latest: f64,
    text: String,
    gap: bool,
    end: Option<bool>,
}

impl Pending {
    fn chunk(&mut self, time: f64, text: &str) {
        self.start.get_or_insert(time);
        self.latest = time;
        self.text.push_str(text);
    }
}

// The batch and ACP transcript already bound the number of jobs and bytes.
// Coalesce in place, with a single wakeup and no disk I/O under this mutex.
type Backlog = Arc<Mutex<BTreeMap<usize, Pending>>>;

pub struct Recorder {
    index: usize,
    ended: bool,
    tx: mpsc::SyncSender<()>,
    backlog: Backlog,
}
impl Recorder {
    fn send(&self, update: impl FnOnce(&mut Pending, f64)) {
        if let Ok(mut jobs) = self.backlog.lock() {
            let job = jobs.entry(self.index).or_default();
            job.latest = now();
            update(job, job.latest);
        }
        let _ = self.tx.try_send(());
    }
    pub fn sent(&self, text: &str) {
        self.send(|job, time| job.prompt = Some((time, text.into())))
    }
    pub fn chunk(&self, text: &str) {
        self.send(|job, time| {
            if !job.gap {
                job.chunk(time, text)
            }
        })
    }
    pub fn gap(&self) {
        self.send(|job, _| job.gap = true)
    }
    pub fn end(&mut self, answered: bool) {
        self.ended = true;
        self.send(|job, _| job.end = Some(answered))
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        if !self.ended {
            self.end(false);
        }
    }
}

struct Writer {
    identity: (u64, u64),
    id: String,
    meta: Value,
}
impl Writer {
    fn update(&mut self, pending: BTreeMap<usize, Pending>) -> Result<()> {
        let mut store = Store::open()?;
        let dir = store.root.join(&self.id);
        ensure!(
            self.identity == identity(&File::open(&dir)?)?,
            "Archive changed"
        );
        for (index, change) in pending {
            let job = &mut self.meta["jobs"][index];
            if let Some((time, prompt)) = change.prompt {
                job["sent"] = json!(time);
                job["request_bytes"] = json!(prompt.len());
                job["status"] = json!("receiving");
                if store
                    .append(&dir.join(format!("{index}.request")), &prompt)
                    .is_err()
                {
                    job["request_missing"] = json!(true);
                }
            }
            if let Some(time) = change.start
                && job["status"] != "missing"
            {
                let text = change.text;
                let answer = dir.join(format!("{index}.answer"));
                if job["start"].is_null() {
                    job["start"] = json!(time)
                }
                if store.append(&answer, &text).is_err() {
                    job["status"] = json!("missing");
                } else {
                    job["answer_bytes"] =
                        json!(job["answer_bytes"].as_u64().unwrap_or(0) + text.len() as u64);
                }
            }
            if change.gap {
                job["status"] = json!("missing");
            }
            if let Some(done) = change.end
                && job["status"] != "missing"
            {
                job["status"] = json!(if job["sent"].is_null() {
                    "unsent"
                } else if done {
                    "answered"
                } else {
                    "interrupted"
                });
            }
            job["updated"] = json!(change.latest);
        }
        persist(&mut store, &dir, &self.meta)
    }

    fn record(mut self, rx: mpsc::Receiver<()>, backlog: &Backlog) -> bool {
        for () in rx {
            let pending = match backlog.lock() {
                Ok(mut jobs) => std::mem::take(&mut *jobs),
                Err(_) => return false,
            };
            // Never resume writing after a gap: a later End must not convert
            // the saved prefix into a complete answer.
            if !pending.is_empty() && self.update(pending).is_err() {
                return false;
            }
        }
        true
    }
}

pub struct Batch {
    // Archive failure does not stop the jobs. Keep their exclusion from
    // pruning and new rounds until both delegation and recording finish.
    _lease: File,
    id: String,
    round: Option<u64>,
    first: usize,
    tx: mpsc::SyncSender<()>,
    backlog: Backlog,
    task: JoinHandle<bool>,
}
impl Batch {
    pub fn job(&self, index: usize) -> Recorder {
        Recorder {
            index: self.first + index,
            ended: false,
            tx: self.tx.clone(),
            backlog: self.backlog.clone(),
        }
    }
    pub async fn finish(self, results: &mut [Value]) {
        drop(self.tx);
        let saved = self.task.await.unwrap_or(false);
        for row in results {
            row["activity_id"] = json!(self.id);
            if let Some(round) = self.round {
                row["round"] = json!(round)
            }
            if !saved {
                row["activity"] = json!("missing");
            }
        }
    }
}

struct Participant {
    consultation: Option<String>,
    name: Value,
}

impl Participant {
    fn resolve(self, cwd: &Path) -> Value {
        self.consultation
            .as_deref()
            .and_then(|id| records::read(&records::path(id, false).ok()?).ok())
            .filter(|r| r["cwd"].as_str() == cwd.to_str())
            .and_then(|mut r| r.get_mut("name").map(Value::take))
            .unwrap_or(self.name)
    }
}

// Only delivery can publish prompt text. The blocking setup task needs identities alone.
pub async fn begin(cwd: std::path::PathBuf, args: &Value, jobs: &[Value]) -> Result<Option<Batch>> {
    let participants = jobs
        .iter()
        .map(|job| Participant {
            consultation: job["id"].as_str().map(str::to_owned),
            name: job["name"].clone(),
        })
        .collect();
    let discussion = args["discussion"].as_str().map(str::to_owned);
    let subject = args["subject"].clone();
    task::spawn_blocking(move || start_round(&cwd, discussion.as_deref(), &subject, participants))
        .await?
}

fn start_round(
    cwd: &Path,
    discussion: Option<&str>,
    subject: &Value,
    participants: Vec<Participant>,
) -> Result<Option<Batch>> {
    let mut store = Store::writing()?;
    let (dir, mut meta) = match discussion {
        Some(id) if id != "new" => {
            let Some(existing) = open_discussion(&store, id, cwd.to_str().context("Invalid cwd")?)?
            else {
                return Ok(None);
            };
            existing
        }
        _ => {
            let id = Uuid::new_v4().simple().to_string();
            let dir = store.root.join(&id);
            (
                dir,
                json!({"id":id,"subject":subject,"cwd":cwd,"round":0,
                "conclusion":discussion.map(|_|"pending"),"jobs":[]}),
            )
        }
    };
    let round = meta["round"].as_u64().context("Invalid archive")? + 1;
    meta["round"] = json!(round);
    let jobs = meta["jobs"].as_array_mut().context("Invalid archive")?;
    let first = jobs.len();
    for participant in participants {
        let name = participant.resolve(cwd);
        jobs.push(json!({"name":name,"round":round,"status":"starting","updated":now()}));
    }
    let count = jobs.len() - first;
    reserve(&mut meta, count)?;
    let fresh = discussion.is_none_or(|id| id == "new");
    if fresh {
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
    }
    let mut start = || -> Result<_> {
        let lease = File::open(&dir)?;
        lease.try_lock()?;
        let identity = identity(&lease)?;
        persist(&mut store, &dir, &meta)?;
        Ok((lease, identity))
    };
    let (lease, identity) = start().inspect_err(|_| {
        if fresh {
            let _ = fs::remove_dir(&dir);
        }
    })?;
    let id = meta["id"].as_str().context("Invalid archive")?.to_owned();
    let (tx, rx) = mpsc::sync_channel(1);
    let backlog = Backlog::default();
    let writer = Writer {
        identity,
        id: id.clone(),
        meta,
    };
    Ok(Some(Batch {
        _lease: lease,
        id,
        round: discussion.map(|_| round),
        first,
        tx,
        backlog: backlog.clone(),
        task: task::spawn_blocking(move || writer.record(rx, &backlog)),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_fragments_keep_the_first_and_latest_times_and_exact_text() {
        let mut pending = Pending::default();
        pending.chunk(1., "先頭");
        pending.chunk(2., "中間");
        pending.chunk(3., "末尾");
        assert_eq!(pending.start, Some(1.));
        assert_eq!(pending.latest, 3.);
        assert_eq!(pending.text, "先頭中間末尾");
    }
}
