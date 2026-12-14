use super::*;

impl Hub {
    pub(super) fn store_thread(&mut self, mut t: Thread) {
        if t.pending.is_some() || t.continuation.is_some() {
            if !self.awaiting.contains_key(&t.last) {
                self.awaiting.insert(t.last.clone(), t.id.clone());
            }
        } else {
            self.awaiting.remove(&t.last);
        }
        if t.turn.state == State::Closed {
            t.subject = String::new();
            t.originals = None;
            t.turn.target = String::new();
            self.closed.insert(t.id.clone(), t);
        } else {
            self.threads.insert(t.id.clone(), t);
        }
    }
    pub(super) fn notify(&mut self, t: &Thread) {
        let mut data = t.status();
        data["event"] = json!("notice");
        if matches!(t.turn.label(), "paused" | "disconnected") {
            data["instruction"] =
                json!("Wait for your user's thread_control resume before replying.");
        }
        if matches!(t.reason, "resume_unknown" | "resume_undelivered") {
            data["resume_delivery"] = json!(if t.reason == "resume_unknown" {
                "unknown"
            } else {
                "undelivered"
            });
        }
        for peer in &t.parties {
            for id in self.views(peer) {
                self.send(id, data.clone(), &Value::Null)
            }
        }
    }
    pub(super) fn reject_early(&mut self, pending: Pending) {
        for (id, request) in pending.early {
            self.send(id, error("closed"), &request);
        }
    }
    pub(super) fn close(&mut self, t: &mut Thread, reason: &'static str) {
        if let Some(p) = t.pending.take() {
            t.delivery = if p.unsent.is_some() {
                "undelivered"
            } else {
                "unknown"
            };
            self.reject_early(p);
        }
        t.turn.state = State::Closed;
        t.reason = if t.continuation.is_some() {
            "resume_unknown"
        } else {
            reason
        };
        self.resume_error(t);
        t.record();
        self.notify(t);
    }
}
