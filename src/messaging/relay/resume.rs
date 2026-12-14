use super::*;

impl Hub {
    pub(super) fn can_resume(&self, t: &Thread) -> bool {
        t.pending.is_none()
            && t.continuation.is_none()
            && t.originals.as_ref().is_none_or(|views| {
                t.record.parties.iter().zip(views).all(|(key, original)| {
                    self.peers.get(key).is_some_and(|p| {
                        p.views.iter().any(|(proof, view)| {
                            matches!(view, View::Connected(_)) && original.contains(proof)
                        })
                    })
                })
            })
            && t.record
                .parties
                .iter()
                .all(|k| self.peers.get(k).and_then(Peer::screen).is_some())
            && !self.peers[&t.record.parties[t.turn.next]].undo
            && t.turn.can_resume()
    }
    pub(super) fn request_resume(
        &mut self,
        t: &mut Thread,
        id: usize,
        r: &Value,
        verified: Option<usize>,
    ) {
        let next = &t.record.parties[t.turn.next];
        let peer = &self.peers[next];
        if peer.public["product"] == "opencode" && verified.is_none() {
            self.challenge(id, next, r, Some(t.turn.pause_generation));
        } else if let Some(screen) = verified.or_else(|| peer.screen())
            && self.clients.get(&screen).is_some_and(|c| c.peer == *next)
        {
            self.start_resume(t, screen, id, r);
        } else {
            self.send(id, error("unavailable"), r);
        }
    }
    fn start_resume(&mut self, t: &mut Thread, screen: usize, caller: usize, request: &Value) {
        let token = new_id();
        let waiting = t.turn.state == State::Waiting;
        let instruction = if waiting {
            "Keep waiting for your user's decision. Do not send another waiting message."
        } else {
            "Continue the discussion on your turn. Use to_message as the reply target."
        };
        self.send(
            screen,
            json!({"event":"resume","control":token,"thread":t.record.id,
            "to":t.record.parties[t.turn.next],"to_message":t.turn.target,"waiting":waiting,
            "instruction":instruction}),
            &Value::Null,
        );
        t.continuation = Some(Continuation {
            early: Vec::new(),
            token,
            screen,
            caller,
            request: request.clone(),
            since: Instant::now(),
        });
    }
    pub(super) fn continued(&mut self, id: usize, args: &Value) {
        let key = string(args, "thread");
        if !self
            .threads
            .get(key)
            .and_then(|t| t.continuation.as_ref())
            .is_some_and(|p| p.screen == id && p.token == args["control"])
        {
            return;
        }
        let Some(mut t) = self.threads.remove(key) else {
            return;
        };
        match string(args, "status") {
            "delivered" => {
                t.turn.resume();
                t.record.reason = "resumed";
                t.originals = None;
                t.persist();
                if let Some(p) = t.continuation.take() {
                    self.send(p.caller, t.status(), &p.request);
                    let peer = t.record.parties[t.turn.next].clone();
                    self.store_thread(t);
                    for (caller, request) in p.early {
                        if self.clients.get(&caller).is_some_and(|c| c.peer == peer) {
                            self.input(caller, &request);
                        } else {
                            self.send(caller, error("not_joined"), &request);
                        }
                    }
                    return;
                }
            }
            "reject" => {
                t.record.reason = "resume_undelivered";
                self.resume_error(&mut t);
                self.notify(&t);
            }
            _ => self.close(&mut t, "resume_unknown"),
        }
        self.store_thread(t);
    }
    pub(super) fn resume_error(&mut self, t: &mut Thread) {
        if let Some(p) = t.continuation.take() {
            let mut result = t.status();
            result["error"] = json!(t.record.reason);
            self.send(p.caller, result, &p.request);
            for (id, request) in p.early {
                self.send(id, error(t.record.reason), &request);
            }
        }
    }
}
