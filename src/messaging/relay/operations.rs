use super::*;

enum Reply {
    Offer(Kind),
    Queued,
}

impl Thread {
    fn accept_reply(
        &mut self,
        caller: usize,
        side: usize,
        request: &Value,
    ) -> Result<Reply, &'static str> {
        let args = &request["params"];
        let kind = Kind::reply(string(args, "kind")).ok_or("invalid_arguments")?;
        let target = string(args, "to_message");
        let (queue, expected, rejection) = if let Some(resume) = &mut self.continuation {
            (
                &mut resume.early,
                (self.turn.next, self.turn.target.as_str()),
                "out_of_turn",
            )
        } else if let Some(pending) = &mut self.pending {
            if pending.unsent.is_some() {
                return Err("delivery_pending");
            }
            let expected = self
                .turn
                .reply_target_after(pending.kind, &self.record.last);
            (&mut pending.early, expected, "delivery_pending")
        } else {
            return self
                .turn
                .accepts(side, target, kind)
                .then_some(Reply::Offer(kind))
                .ok_or("out_of_turn");
        };
        if expected != (side, target) || queue.len() >= MAX_EARLY_REPLIES {
            return Err(rejection);
        }
        queue.push((caller, request.clone()));
        Ok(Reply::Queued)
    }
}

impl Hub {
    pub(super) fn settle(&mut self, thread: Thread, early: Vec<(usize, Value)>) {
        if early.is_empty() {
            return self.store_thread(thread);
        }
        let closed = thread.turn.state == State::Closed;
        let peer = thread.record.parties[thread.turn.next].clone();
        self.store_thread(thread);
        for (caller, request) in early {
            if closed || self.clients.get(&caller).is_some_and(|c| c.peer == peer) {
                self.input(caller, &request);
            } else {
                self.send(caller, error("not_joined"), &request);
            }
        }
    }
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
            "reply" => match t.accept_reply(id, side, r) {
                Ok(Reply::Offer(kind)) => return self.offer(id, r, t, kind),
                Ok(Reply::Queued) => (),
                Err(reason) => self.send(id, error(reason), r),
            },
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
        let key = self.input_id(id, r, "thread");
        if self.threads.contains_key(&key) || self.closed.contains_key(&key) {
            return self.send(id, error("duplicate_thread"), r);
        }
        let subject = string(args, "subject");
        let t = Thread {
            continuation: None,
            originals: None,
            subject: subject.into(),
            turn: Turn::default(),
            pending: None,
            record: ThreadRecord {
                receipts: Default::default(),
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
