use super::*;

pub(super) fn notice(mut data: Value) -> Value {
    data["event"] = json!("notice");
    if matches!(string(&data, "state"), "paused" | "disconnected") {
        data["instruction"] = json!("Wait for your user's thread_control resume before replying.");
    }
    data
}

impl Hub {
    pub(super) fn store_thread(&mut self, t: Thread) {
        if self.routes.is_some() {
            self.publish_status(&t);
        }
        if t.pending.is_some() || t.continuation.is_some() {
            if !self.awaiting.contains_key(&t.record.last) {
                self.awaiting
                    .insert(t.record.last.clone(), t.record.id.clone());
            }
        } else {
            self.awaiting.remove(&t.record.last);
        }
        if t.turn.state == State::Closed {
            self.closed.insert(t.record.id.clone(), t.record);
        } else {
            self.threads.insert(t.record.id.clone(), t);
        }
    }
    pub(super) fn notify(&mut self, t: &Thread) {
        let mut data = notice(t.status());
        if matches!(t.record.reason, "resume_unknown" | "resume_undelivered") {
            data["resume_delivery"] = json!(if t.record.reason == "resume_unknown" {
                "unknown"
            } else {
                "undelivered"
            });
        }
        for peer in &t.record.parties {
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
            t.record.delivery = if p.unsent.is_some() {
                "undelivered"
            } else {
                "unknown"
            };
            self.reject_early(p);
        }
        t.turn.state = State::Closed;
        t.record.reason = if t.continuation.is_some() {
            "resume_unknown"
        } else {
            reason
        };
        self.resume_error(t);
        t.persist();
        self.notify(t);
    }
}
