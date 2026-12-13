use crate::{
    Value, json,
    progress::Progress,
    records::{self, now, unresolved},
};
use std::{path::Path, time::Duration};
use tokio::time::Instant;
pub enum Failure {
    Rejected,
    Unsupported,
    Session,
    Lost,
    Expired(&'static str),
    MessageLimit,
    Storage,
}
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
    pub fn finish(&mut self, sent: bool, mut result: Value) -> Result<(), Failure> {
        for key in ["status", "reason", "stopped"] {
            if let Some(value) = result.get_mut(key) {
                self.row[key] = value.take()
            }
        }
        // The remaining payload is for the caller only, never the recovery file.
        self.persist(sent)?;
        for key in ["answer", "messages", "work_status"] {
            if let Some(value) = result.get_mut(key) {
                self.row[key] = value.take()
            }
        }
        Ok(())
    }
}
