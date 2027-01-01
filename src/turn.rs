use crate::{
    Value, json,
    progress::Progress,
    records::{self, now, unresolved},
};
use std::time::Duration;
use tokio::time::Instant;

enum RecordTarget {
    Attempt,
    Consultation,
}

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
    pub recorder: Option<crate::activity::Recorder>,
    pub row: &'a mut Value,
    pub old: Option<&'a Value>,
    pub history: bool,
    path: &'a records::RecordPath,
    start: Instant,
    state: Progress,
}
impl<'a> Turn<'a> {
    pub fn new(
        row: &'a mut Value,
        old: Option<&'a Value>,
        history: bool,
        path: &'a records::RecordPath,
        profile: &Value,
    ) -> Self {
        let seconds = |key: &str| profile[key].as_f64().unwrap_or_default();
        Self {
            recorder: None,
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
    pub fn begin(&mut self) -> Result<(), Failure> {
        if self.old.is_none() {
            self.row["status"] = json!("running");
        }
        self.persist(RecordTarget::Attempt)
    }

    pub fn save_before_delivery(&mut self, session: &str) -> Result<(), Failure> {
        self.row["session"] = json!(session);
        self.row["status"] = json!("running");
        self.persist(RecordTarget::Consultation)
    }

    fn save_progress_or_result(&mut self, sent: bool) -> Result<(), Failure> {
        self.persist(if sent {
            RecordTarget::Consultation
        } else {
            RecordTarget::Attempt
        })
    }

    fn persist(&mut self, target: RecordTarget) -> Result<(), Failure> {
        if self.history {
            return Ok(());
        }
        self.row["time"] = json!(now());
        let path = self.path.checked().map_err(|_| Failure::Storage)?;
        if let (Some(old), RecordTarget::Attempt) = (self.old, target) {
            // A failed retry must not displace the last unresolved work, even
            // when the running record was saved just before a failed write.
            if unresolved(old).is_some() {
                records::save(path, old)
            } else {
                let mut original = old.clone();
                original["attempt"] = self.row.clone();
                records::save(path, &original)
            }
        } else {
            records::save(path, self.row)
        }
        .map_err(|_| Failure::Storage)
    }
    fn advance(&mut self, change: Option<Value>, sent: bool) -> Result<(), Failure> {
        if let Some(mut event) = change {
            event["time"] = json!(now());
            self.row["progress"] = event;
            self.save_progress_or_result(sent)?;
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
        self.save_progress_or_result(sent)?;
        for key in ["answer", "last_message_start", "messages", "work_status"] {
            if let Some(value) = result.get_mut(key) {
                self.row[key] = value.take()
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_delivery_restores_unresolved_work_even_after_saving_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let path = records::RecordPath::fixture(&dir.path().join("record.json"));
        let old = json!({"status":"unknown","session":"s","progress":{"kind":"tool"}});
        let mut row = json!({"status":"starting"});
        let mut turn = Turn::new(&mut row, Some(&old), false, &path, &json!({}));
        assert!(turn.save_before_delivery("s").is_ok());
        assert_eq!(records::read(&path).unwrap()["status"], "running");
        assert!(
            turn.finish(false, json!({"status":"unknown","reason":"disconnected"}))
                .is_ok()
        );
        assert_eq!(records::read(&path).unwrap(), old);
    }

    #[test]
    fn successful_answer_is_returned_but_not_saved() {
        let dir = tempfile::tempdir().unwrap();
        let path = records::RecordPath::fixture(&dir.path().join("record.json"));
        let mut row = json!({});
        let mut turn = Turn::new(&mut row, None, false, &path, &json!({}));
        assert!(
            turn.finish(
                true,
                json!({"status":"answered","answer":"private","last_message_start":2})
            )
            .is_ok()
        );
        assert_eq!(row["answer"], "private");
        assert_eq!(row["last_message_start"], 2);
        let saved = records::read(&path).unwrap();
        assert!(saved.get("last_message_start").is_none());
        assert_eq!(saved["status"], "answered");
        assert!(saved.get("answer").is_none());
    }
}
