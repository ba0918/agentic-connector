mod pages;
mod store;
pub mod terminal;
pub(crate) mod thread;
mod writer;
use crate::{Value, json, records};
use anyhow::{Context, Result, ensure};
pub use pages::call;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};
pub use store::Store;
pub use writer::{Recorder, begin};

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

fn summary(entry: &store::Entry, meta: &Value) -> Result<Value> {
    if meta["thread"].is_string() {
        let mut row = thread::details(meta);
        row["id"] = json!(entry.id());
        row["time"] = json!(entry.updated);
        return Ok(row);
    }
    let mut seen = HashSet::new();
    let mut names = vec![];
    for job in meta["jobs"].as_array().context("Invalid jobs")? {
        if seen.insert(&job["name"]) {
            names.push(&job["name"]);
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

fn messages<'a>(
    entry: &store::Entry,
    meta: &'a Value,
    start: usize,
) -> Result<Box<dyn Iterator<Item = Value> + 'a>> {
    let jobs = meta["jobs"].as_array().context("Invalid jobs")?;
    if meta["thread"].is_string() {
        return Ok(Box::new(jobs.iter().skip(start).cloned()));
    }
    let running = entry.running;
    // Validate the entire record even if the requested page ends before a damaged job.
    for job in jobs {
        if !job["sent"].is_null() {
            job["status"].as_str().context("Invalid status")?;
        }
    }
    let pairs = jobs
        .iter()
        .enumerate()
        .skip(start / 2)
        .flat_map(move |(index, job)| {
            job_messages(index, job, running && job["round"] == meta["round"])
        });
    let conclusion = (meta["conclusion"] == "recorded").then(|| {
        json!({
            "index": jobs.len() * 2, "round": meta["round"],
            "time": meta["time"], "updated": meta["time"],
            "kind": "conclusion", "from": "main", "to": "all", "status": "recorded"
        })
    });
    Ok(Box::new(pairs.chain(conclusion)))
}

fn job_messages(index: usize, job: &Value, current: bool) -> impl Iterator<Item = Value> + use<> {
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
    let request = json!({
        "index": index * 2, "kind": "request", "round": job["round"],
        "time": time, "updated": time, "from": "main", "to": job["name"], "status": status
    });

    let answer = (sent || uncertain).then(|| {
        let mut status = job["status"].as_str().unwrap_or("missing");
        // A released lease without a final update proves a recording gap,
        // not that the peer stopped before finishing its answer.
        if uncertain || (!current && status == "receiving") {
            status = "missing";
        }
        json!({
            "index": index * 2 + 1, "kind": "answer", "round": job["round"],
            "time": job.get("start").unwrap_or(time), "updated": job["updated"],
            "from": job["name"], "to": "main", "status": status
        })
    });
    std::iter::once(request).chain(answer)
}

fn body_file<'a>(
    entry: &store::Entry,
    meta: &'a Value,
    item: &Value,
) -> Result<(PathBuf, &'a Value)> {
    let index = item["index"].as_u64().context("Invalid message")? as usize;
    if meta["thread"].is_string() {
        return Ok((
            entry.dir.join(format!("{index}.message")),
            &meta["jobs"][index]["bytes"],
        ));
    }
    let index = index / 2;
    let kind = item["kind"].as_str().context("Invalid message")?;

    let key = if kind == "request" {
        "request_bytes"
    } else {
        "answer_bytes"
    };
    Ok((
        entry.dir.join(format!("{index}.{kind}")),
        &meta["jobs"][index][key],
    ))
}
