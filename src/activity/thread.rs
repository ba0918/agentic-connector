use super::{Store, load, persist, reserve};
use crate::{Value, json, records::now};
use anyhow::{Context, Result};
use std::{
    fs::{self, File},
    os::unix::fs::DirBuilderExt,
};

pub fn details(meta: &Value) -> Value {
    json!({"thread":meta["thread"],"status":meta["state"],"subject":meta["subject"],
        "cwd":meta["cwd"],"peer_cwd":meta["peer_cwd"],"participants":meta["participants"],"mains":meta["mains"]})
}

pub struct Archive {
    id: String,
    lease: Option<File>,
}
impl Archive {
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn create(thread: &str, subject: &str, mains: [&Value; 2]) -> Result<Self> {
        let mut store = Store::writing()?;
        let id = uuid::Uuid::new_v4().simple().to_string();
        let dir = store.root.join(&id);
        let mut meta = json!({"thread":thread,"id":id,"state":"open","subject":subject,
            "mains":mains,"participants":[mains[0]["product"],mains[1]["product"]],
            "cwd":mains[0]["cwd"],"peer_cwd":mains[1]["cwd"],"jobs":[]});
        reserve(&mut meta, 1)?;
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        if let Err(e) = persist(&mut store, &dir, &meta) {
            let _ = fs::remove_dir(&dir);
            return Err(e);
        }
        Ok(Self { id, lease: None })
    }
    pub fn append(&mut self, event: &Value) -> Result<()> {
        let mut store = Store::writing()?;
        let dir = store.find(&self.id).context("Archive removed")?.dir.clone();
        let lease = File::open(&dir)?;
        lease.try_lock()?;
        let mut meta = load(&dir)?;
        let jobs = meta["jobs"].as_array_mut().context("Missing messages")?;
        let index = jobs.len();
        let text = event["text"].as_str().context("Missing text")?;
        let time = now();
        jobs.push(json!({"index":index,"time":time,"updated":time,"message":event["message"],
            "from":event["from"],"to":event["to"],"kind":event["kind"],"status":"pending","bytes":text.len()}));
        reserve(&mut meta, 1)?;
        persist(&mut store, &dir, &meta)?;
        if let Err(e) = store.append(&dir.join(format!("{index}.message")), text) {
            meta["jobs"][index]["status"] = json!("missing");
            persist(&mut store, &dir, &meta)?;
            return Err(e);
        }
        self.lease = Some(lease);
        Ok(())
    }
    pub fn update(&mut self, state: &str, delivery: &str) -> Result<()> {
        let mut store = Store::writing()?;
        let dir = store.find(&self.id).context("Archive removed")?.dir.clone();
        let mut meta = load(&dir)?;
        meta["state"] = json!(state);
        if let Some(last) = meta["jobs"].as_array_mut().and_then(|j| j.last_mut()) {
            last["status"] = json!(delivery);
            last["updated"] = json!(now());
        }
        persist(&mut store, &dir, &meta)?;
        self.lease = None;
        Ok(())
    }
    pub fn exists(&self) -> bool {
        Store::open().is_ok_and(|s| s.find(&self.id).is_some())
    }
}
