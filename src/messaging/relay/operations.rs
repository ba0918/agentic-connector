use super::*;

impl Hub {
    pub(super) fn operation(&mut self, id: usize, me: &str, r: &Value, verified: Option<usize>) {
        let args = &r["params"];
        let method = string(r, "method");
        if method == "send_message" {
            self.start_discussion(id, me, r);
            return;
        }
        let key = string(args, "thread");
        if let Some(record) = self.closed.get_mut(key) {
            let result = if !record.parties.iter().any(|p| p == me) {
                error("invalid_thread")
            } else if method == "thread_status" {
                record.check_archive();
                record.status("closed", None)
            } else if method == "reply" {
                error("out_of_turn")
            } else {
                error("invalid_control")
            };
            return self.send(id, result, r);
        }
        let Some(side) = self
            .threads
            .get(key)
            .and_then(|t| t.record.parties.iter().position(|p| p == me))
        else {
            self.send(id, error("invalid_thread"), r);
            return;
        };
        let Some(mut t) = self.threads.remove(key) else {
            return;
        };
        match method {
            "thread_status" => {
                t.record.check_archive();
                self.send(id, t.status(), r);
            }
            "thread_control" if args["action"] == "close" => {
                self.close(&mut t, "closed_by_user");
                self.send(id, t.status(), r);
            }
            "thread_control" if args["action"] == "resume" && self.can_resume(&t) => {
                t.record.check_archive();
                self.request_resume(&mut t, id, r, verified);
            }
            "reply" => {
                let Some(kind) = Kind::reply(string(args, "kind")) else {
                    self.store_thread(t);
                    return self.send(id, error("invalid_arguments"), r);
                };
                let target = string(args, "to_message");
                if let Some(resume) = &mut t.continuation {
                    if t.turn.next == side
                        && t.turn.target == target
                        && resume.early.len() < MAX_EARLY_REPLIES
                    {
                        resume.early.push((id, r.clone()));
                    } else {
                        self.send(id, error("out_of_turn"), r);
                    }
                } else if let Some(pending) = &mut t.pending {
                    let expected = t.turn.reply_target_after(pending.kind, &t.record.last);
                    if pending.unsent.is_none()
                        && expected == (side, target)
                        && pending.early.len() < MAX_EARLY_REPLIES
                    {
                        pending.early.push((id, r.clone()))
                    } else {
                        self.send(id, error("delivery_pending"), r)
                    }
                } else if t.turn.accepts(side, target, kind) {
                    self.offer(id, r, t, kind);
                    return;
                } else {
                    self.send(id, error("out_of_turn"), r)
                }
            }
            _ => self.send(id, error("invalid_control"), r),
        }
        self.store_thread(t);
    }
    fn start_discussion(&mut self, id: usize, me: &str, r: &Value) {
        let args = &r["params"];
        let to = string(args, "to");
        let Some(_) = self
            .peers
            .get(to)
            .filter(|p| to != me && p.screen().is_some())
        else {
            self.send(id, error("unavailable"), r);
            return;
        };
        let key = new_id();
        let subject = string(args, "subject");
        let t = Thread {
            continuation: None,
            originals: None,
            subject: subject.into(),
            turn: Turn::default(),
            pending: None,
            record: ThreadRecord {
                id: key,
                parties: [me.into(), to.into()],
                archive: None,
                last: String::new(),
                delivery: "pending",
                reason: "",
            },
        };
        self.offer(id, r, t, Kind::Proposal);
    }
}
