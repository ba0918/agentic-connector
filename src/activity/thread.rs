use super::{Store, load, persist, reserve};
use crate::{Value, json, records::now};
use anyhow::{Context, Result};
use std::{
    fs::{self, File},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::Path,
};

pub(super) fn live(dir: &Path) -> Result<bool> {
    let path = dir.join("owner");
    if !path.try_exists()? {
        return Ok(false);
    }
    match File::open(path)?.try_lock() {
        Ok(()) => Ok(false),
        Err(fs::TryLockError::WouldBlock) => Ok(true),
        Err(fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

pub fn details(meta: &Value) -> Value {
    json!({"thread":meta["thread"],"status":meta["state"],"subject":meta["subject"],
        "cwd":meta["cwd"],"peer_cwd":meta.get("remote_cwd").unwrap_or(&meta["peer_cwd"]),"participants":meta["participants"],"mains":meta["mains"]})
}

pub struct Archive {
    id: String,
    lease: Option<File>,
    owner: Option<File>,
    complete: bool,
}
impl Archive {
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn create(event: &Value, mains: [&Value; 2]) -> Result<Self> {
        let mut store = Store::writing()?;
        let id = uuid::Uuid::new_v4().simple().to_string();
        let dir = store.root.join(&id);
        let mut meta = json!({"thread":event["thread"],"id":id,"state":"open","subject":event["subject"],
            "mains":mains,"participants":[mains[0]["product"],mains[1]["product"]],
            "cwd":mains[0]["cwd"],"peer_cwd":mains[1]["cwd"],"jobs":[]});
        // Only peer_cwd participates in local location lookup and pruning.
        if mains[1]["machine"].is_string() {
            meta["remote_cwd"] = meta["peer_cwd"].take();
        }
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        // The directory lock protects delivery from pruning. A separate lock
        // detects relay loss without pinning idle threads against retention.
        let start = || -> Result<Self> {
            let owner = File::options()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(dir.join("owner"))?;
            owner.try_lock()?;
            let mut archive = Self {
                id,
                lease: None,
                owner: Some(owner),
                complete: true,
            };
            archive.write(&mut store, &dir, &mut meta, event)?;
            Ok(archive)
        };
        start().inspect_err(|_| {
            let _ = fs::remove_file(dir.join("owner"));
            let _ = fs::remove_file(dir.join("0.message"));
            let _ = fs::remove_file(dir.join("meta"));
            let _ = fs::remove_dir(&dir);
        })
    }
    pub fn append(&mut self, event: &Value) -> Result<()> {
        let mut store = Store::writing()?;
        let dir = store.find(&self.id).context("Archive removed")?.dir.clone();
        let mut meta = load(&dir)?;
        self.write(&mut store, &dir, &mut meta, event)
    }
    fn write(
        &mut self,
        store: &mut Store,
        dir: &Path,
        meta: &mut Value,
        event: &Value,
    ) -> Result<()> {
        let lease = File::open(dir)?;
        lease.try_lock()?;
        let previous = meta["reserved"].clone();
        let jobs = meta["jobs"].as_array_mut().context("Missing messages")?;
        let index = jobs.len();
        let text = event["text"].as_str().context("Missing text")?;
        let time = now();
        jobs.push(json!({"index":index,"time":time,"updated":time,"message":event["message"],
            "from":event["from"],"to":event["to"],"kind":event["kind"],"status":"pending","bytes":text.len()}));
        reserve(meta, 1)?;
        if let Err(e) = persist(store, dir, meta) {
            if index == 0 {
                return Err(e);
            }
            meta["reserved"] = previous;
            meta["jobs"][index]["status"] = json!("missing");
            persist(store, dir, meta)?;
            self.complete = false;
        } else if store
            .append(&dir.join(format!("{index}.message")), text)
            .is_err()
        {
            meta["jobs"][index]["status"] = json!("missing");
            persist(store, dir, meta)?;
            self.complete = false;
        }
        self.lease = Some(lease);
        Ok(())
    }
    pub fn update(&mut self, state: &str, delivery: &str) -> Result<()> {
        self.update_message(state, delivery, None)
    }
    pub fn update_message(
        &mut self,
        state: &str,
        delivery: &str,
        message: Option<&str>,
    ) -> Result<()> {
        let mut store = Store::writing()?;
        let dir = store.find(&self.id).context("Archive removed")?.dir.clone();
        let mut meta = load(&dir)?;
        if state != "closed" && self.owner.is_none() {
            let owner = File::open(dir.join("owner"))?;
            owner.try_lock()?;
            self.owner = Some(owner);
        }
        meta["state"] = json!(state);
        if let Some(last) = meta["jobs"].as_array_mut().and_then(|j| j.last_mut())
            && message.is_none_or(|id| last["message"] == id)
        {
            if last["status"] == "missing" {
                last["delivery"] = json!(delivery);
            } else {
                last["status"] = json!(delivery);
            }
            last["updated"] = json!(now());
        }
        persist(&mut store, &dir, &meta)?;
        self.lease = None;
        if state == "closed" {
            self.owner = None;
        }
        Ok(())
    }
    pub fn removed(&self) -> bool {
        Store::open().is_ok_and(|s| s.find(&self.id).is_none())
    }
    pub fn complete(&self) -> bool {
        self.complete
    }
}
