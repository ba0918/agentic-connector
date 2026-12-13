mod store;
pub mod terminal;
use crate::{
    Value, json,
    records::{self, now},
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
};
pub use store::Store;
pub(crate) use store::check_recovery_directory;
use tokio::task::{self, JoinHandle};
use uuid::Uuid;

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

fn load(dir: &Path) -> Result<Value> {
    Ok(records::read(&dir.join("meta"))?)
}

fn persist(store: &mut Store, dir: &Path, meta: &Value) -> Result<()> {
    let mut data = serde_json::to_vec(meta)?;
    // Reserve status and timestamp space before delivery. Even at the limit
    // the last update can mark a missing tail without discarding its prefix.
    let size = meta["reserved"].as_u64().context("Invalid archive")? as usize;
    ensure!(data.len() <= size, "Archive metadata full");
    data.resize(size, b' ');
    store.replace(&dir.join("meta"), &data)
}

fn reserve(meta: &mut Value, jobs: usize) -> Result<()> {
    meta["reserved"] = json!(serde_json::to_vec(meta)?.len() + 512 * jobs + 64);
    Ok(())
}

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
            self.identity == store::identity(&File::open(&dir)?)?,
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

fn open_discussion(store: &Store, id: &str, cwd: &str) -> Result<Option<(PathBuf, Value)>> {
    let Some(entry) = store.find(id) else {
        return Ok(None);
    };
    let meta = load(&entry.dir)?;
    Ok(
        (!entry.running && meta["cwd"] == cwd && meta["conclusion"] == "pending")
            .then(|| (entry.dir.clone(), meta)),
    )
}

pub fn begin(cwd: &Path, args: &Value) -> Result<Option<Batch>> {
    let mut store = Store::writing()?;
    let discussion = args["discussion"].as_str();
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
            fs::DirBuilder::new().mode(0o700).create(&dir)?;
            (
                dir,
                json!({"id":id,"subject":args["subject"],"cwd":cwd,"round":0,
                "conclusion":discussion.map(|_|"pending"),"jobs":[]}),
            )
        }
    };
    let lease = File::open(&dir)?;
    lease.try_lock()?;
    let round = meta["round"].as_u64().context("Invalid archive")? + 1;
    meta["round"] = json!(round);
    let jobs = meta["jobs"].as_array_mut().context("Invalid archive")?;
    let first = jobs.len();
    for job in args["jobs"].as_array().context("No jobs")? {
        let name = job["id"]
            .as_str()
            .and_then(|id| records::read(&records::path(id, false).ok()?).ok())
            .filter(|r| r["cwd"].as_str() == cwd.to_str())
            .and_then(|mut r| r.get_mut("name").map(Value::take))
            .unwrap_or_else(|| job["name"].clone());
        jobs.push(json!({"name":name,"round":round,"status":"starting","updated":now()}));
    }
    let count = jobs.len() - first;
    reserve(&mut meta, count)?;
    if let Err(e) = persist(&mut store, &dir, &meta) {
        if first == 0 {
            let _ = fs::remove_dir_all(&dir);
        }
        return Err(e);
    }
    let id = meta["id"].as_str().context("Invalid archive")?.to_owned();
    let (tx, rx) = mpsc::sync_channel(1);
    let backlog = Backlog::default();
    let writer = Writer {
        identity: store::identity(&lease)?,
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

pub fn call(tool: &str, args: &Value) -> Result<Value> {
    let mut store = Store::open()?;
    let cwd = args["cwd"].as_str().unwrap_or_default();
    let id = args["id"].as_str().unwrap_or_default();
    if tool == "conclude" {
        let Some((dir, mut meta)) = open_discussion(&store, id, cwd)? else {
            return Ok(json!({"error":"invalid_discussion"}));
        };
        meta["conclusion"] = json!("recorded");
        meta["text"] = args["text"].clone();
        meta["time"] = json!(now());
        reserve(&mut meta, 0)?;
        persist(&mut store, &dir, &meta)?;
        return Ok(json!({"status":"recorded"}));
    }
    let store = store.into_view()?;
    let mut result = json!({});
    if tool == "activity" {
        let Some(entry) = store.find(id) else {
            return Ok(json!({"error":"not_found"}));
        };
        let (entry, meta) = store.snapshot(entry)?;
        if meta["cwd"] != cwd {
            return Ok(json!({"error":"not_found"}));
        }
        result["conclusion"] = meta["conclusion"].clone();
        return message_page(&entry, &meta, args, result);
    }
    // Last-update order is for the terminal. A conclusion or a new chunk
    // must never move a location or ID across the MCP continuation key.
    let cursor = args["cursor"].as_str().unwrap_or_default();
    let mut items = BTreeMap::new();
    for entry in store.local() {
        let (entry, meta) = store.snapshot(entry)?;
        let location = meta["cwd"].as_str().context("Missing location")?;
        if cwd.is_empty() && location > cursor {
            items.insert(location.to_owned(), json!(location));
        } else if location == cwd && entry.id() > cursor {
            items.insert(entry.id().to_owned(), summary(&entry, &meta)?);
        }
    }
    let mut page = vec![];
    let mut bytes = 0;
    let mut last = None;
    result["next_cursor"] = Value::Null;
    for (key, item) in items {
        bytes += serde_json::to_vec(&item)?.len();
        if bytes > 64 << 10 && !page.is_empty() {
            result["next_cursor"] = json!(last);
            break;
        }
        last = Some(key);
        page.push(item)
    }
    result[if cwd.is_empty() { "locations" } else { "items" }] = Value::Array(page);
    Ok(result)
}

fn summary(entry: &store::Entry, meta: &Value) -> Result<Value> {
    let mut names = vec![];
    for job in meta["jobs"].as_array().context("Invalid jobs")? {
        if !names.contains(&job["name"]) {
            names.push(job["name"].clone());
        }
    }
    let status = if entry.running {
        "running"
    } else if meta["conclusion"] == "pending" {
        "pending"
    } else {
        "finished"
    };
    Ok(
        json!({"id":entry.id(),"cwd":meta["cwd"],"subject":meta["subject"],"time":entry.updated,
        "participants":names,"status":status,"round":(!meta["conclusion"].is_null()).then_some(&meta["round"])}),
    )
}

fn messages(entry: &store::Entry, meta: &Value) -> Result<Vec<Value>> {
    let mut items = vec![];
    for (index, job) in meta["jobs"]
        .as_array()
        .context("Invalid jobs")?
        .iter()
        .enumerate()
    {
        let current = entry.running && job["round"] == meta["round"];
        let sent = !job["sent"].is_null();
        let time = if sent { &job["sent"] } else { &job["updated"] };
        let uncertain = !sent && !current && job["status"] == "starting";
        let status = if uncertain {
            "missing"
        } else if !sent {
            if current && job["status"] == "starting" {
                "starting"
            } else {
                "unsent"
            }
        } else if job["request_missing"] == true {
            "missing"
        } else {
            "sent"
        };
        let request = json!({"index":index*2,"kind":"request","round":job["round"],"time":time,
            "updated":time,"from":"main","to":job["name"],"status":status});
        items.push(request);
        if !sent && !uncertain {
            continue;
        }
        let mut status = job["status"].as_str().context("Invalid status")?;
        // A released lease without a final update proves a recording gap,
        // not that the peer stopped before finishing its answer.
        if uncertain || (!current && status == "receiving") {
            status = "missing";
        }
        let answer = json!({"index":index*2+1,"kind":"answer","round":job["round"],
            "time":job.get("start").unwrap_or(time),"updated":job["updated"],"from":job["name"],"to":"main","status":status});
        items.push(answer);
    }
    if meta["conclusion"] == "recorded" {
        items.push(json!({"index":meta["jobs"].as_array().context("Invalid jobs")?.len()*2,"round":meta["round"],"time":meta["time"],"updated":meta["time"],
            "kind":"conclusion","from":"main","to":"all","status":"recorded","text":meta["text"]}));
    }
    Ok(items)
}

fn body_path(entry: &store::Entry, item: &Value) -> Result<(PathBuf, usize)> {
    let index = item["index"].as_u64().context("Invalid message")? as usize / 2;
    let kind = item["kind"].as_str().context("Invalid message")?;
    Ok((entry.dir.join(format!("{index}.{kind}")), index))
}

fn read_part(
    entry: &store::Entry,
    meta: &Value,
    item: &mut Value,
    offset: usize,
    limit: usize,
) -> Result<Option<usize>> {
    if item["kind"] == "conclusion" {
        let text = meta["text"].as_str().context("Invalid conclusion")?;
        let end = text.floor_char_boundary(offset.saturating_add(limit));
        item["text"] = json!(text.get(offset..end).context("Invalid cursor")?);
        return Ok((end < text.len()).then_some(end));
    }
    if !matches!(item["status"].as_str(), Some("sent" | "answered")) {
        return Ok(None);
    }
    let (path, index) = body_path(entry, item)?;
    let key = if item["kind"] == "request" {
        "request_bytes"
    } else {
        "answer_bytes"
    };
    let expected = meta["jobs"][index][key]
        .as_u64()
        .context("Missing length")?;
    let mut file = File::open(path)?;
    ensure!(
        file.metadata()?.len() == expected && offset as u64 <= expected,
        "Missing text"
    );
    file.seek(SeekFrom::Start(offset as u64))?;
    let mut bytes = vec![0; limit.min(expected as usize - offset)];
    file.read_exact(&mut bytes)?;
    let text = match std::str::from_utf8(&bytes) {
        Ok(s) => s,
        Err(e) if e.error_len().is_none() && offset + bytes.len() < expected as usize => {
            std::str::from_utf8(&bytes[..e.valid_up_to()])?
        }
        Err(e) => return Err(e.into()),
    };
    let end = offset + text.len();
    item["text"] = json!(text);
    Ok((end < expected as usize).then_some(end))
}

fn message_page(
    entry: &store::Entry,
    meta: &Value,
    args: &Value,
    mut result: Value,
) -> Result<Value> {
    let (start, offset) = args["cursor"]
        .as_str()
        .unwrap_or("0:0")
        .split_once(':')
        .context("Invalid cursor")?;
    let start = start.parse::<usize>()?;
    let mut offset = offset.parse::<usize>()?;
    let mut page = Vec::new();
    let mut remaining = 32 << 10;
    result["next_cursor"] = Value::Null;
    for mut item in messages(entry, meta)? {
        let pos = item["index"].as_u64().context("Missing message index")? as usize;
        if pos < start {
            continue;
        }
        if pos != start {
            offset = 0
        }
        if remaining < 4 {
            result["next_cursor"] = json!(format!("{pos}:0"));
            break;
        }
        let next = read_part(entry, meta, &mut item, offset, remaining).unwrap_or_else(|_| {
            item["status"] = json!("missing");
            None
        });
        remaining = remaining.saturating_sub(serde_json::to_vec(&item)?.len());
        page.push(item);
        if let Some(byte) = next {
            result["next_cursor"] = json!(format!("{pos}:{byte}"));
            break;
        }
        offset = 0;
    }
    result["items"] = Value::Array(page);
    Ok(result)
}
