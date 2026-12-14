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
    fn notify(&mut self, t: &Thread) {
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
            json!({"event":"resume","control":token,"thread":t.id,
            "to":t.parties[t.turn.next],"to_message":t.turn.target,"waiting":waiting,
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
                t.reason = "resumed";
                t.originals = None;
                t.record();
                if let Some(p) = t.continuation.take() {
                    self.send(p.caller, t.status(), &p.request);
                    let peer = t.parties[t.turn.next].clone();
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
                t.reason = "resume_undelivered";
                self.resume_error(&mut t);
                self.notify(&t);
            }
            _ => self.close(&mut t, "resume_unknown"),
        }
        self.store_thread(t);
    }
    fn resume_error(&mut self, t: &mut Thread) {
        if let Some(p) = t.continuation.take() {
            let mut result = t.status();
            result["error"] = json!(t.reason);
            self.send(p.caller, result, &p.request);
            for (id, request) in p.early {
                self.send(id, error(t.reason), &request);
            }
        }
    }
    pub(super) fn operation(&mut self, id: usize, me: &str, r: &Value, verified: Option<usize>) {
        let args = &r["params"];
        let method = string(r, "method");
        if method == "send_message" {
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
                id: key,
                subject: subject.into(),
                parties: [me.into(), to.into()],
                turn: Turn::default(),
                archive: None,
                pending: None,
                last: String::new(),
                delivery: "pending",
                reason: "",
            };
            self.offer(id, r, t, "proposal");
            return;
        }
        let key = string(args, "thread");
        let Some(side) = self
            .threads
            .get(key)
            .or_else(|| self.closed.get(key))
            .and_then(|t| t.parties.iter().position(|p| p == me))
        else {
            self.send(id, error("invalid_thread"), r);
            return;
        };
        let Some(mut t) = self.threads.remove(key).or_else(|| self.closed.remove(key)) else {
            return;
        };
        if t.archive.as_ref().is_some_and(Archive::removed) {
            t.archive = None;
        }
        match method {
            "thread_status" => self.send(id, t.status(), r),
            "thread_control" if args["action"] == "close" && t.turn.state != State::Closed => {
                self.close(&mut t, "closed_by_user");
                self.send(id, t.status(), r);
            }
            "thread_control"
                if args["action"] == "resume"
                    && t.pending.is_none()
                    && t.continuation.is_none()
                    && t.originals.as_ref().is_none_or(|views| {
                        t.parties.iter().zip(views).all(|(key, original)| {
                            self.peers.get(key).is_some_and(|p| {
                                p.views.iter().any(|(proof, view)| {
                                    matches!(view, View::Connected(_)) && original.contains(proof)
                                })
                            })
                        })
                    })
                    && t.parties
                        .iter()
                        .all(|k| self.peers.get(k).and_then(Peer::screen).is_some())
                    && !self.peers[&t.parties[t.turn.next]].undo
                    && t.turn.can_resume() =>
            {
                let next = &t.parties[t.turn.next];
                let peer = &self.peers[next];
                if peer.public["product"] == "opencode" && verified.is_none() {
                    self.challenge(id, next, r, Some(t.turn.pause_generation));
                } else if let Some(screen) = verified.or_else(|| peer.screen())
                    && self.clients.get(&screen).is_some_and(|c| c.peer == *next)
                {
                    self.start_resume(&mut t, screen, id, r);
                } else {
                    self.send(id, error("unavailable"), r);
                }
            }
            "reply" => {
                let kind = string(args, "kind");
                let target = string(args, "to_message");
                if let Some(resume) = &mut t.continuation {
                    if t.turn.next == side && t.turn.target == target && resume.early.len() < 32 {
                        resume.early.push((id, r.clone()));
                    } else {
                        self.send(id, error("out_of_turn"), r);
                    }
                } else if let Some(pending) = &mut t.pending {
                    if pending.started
                        && pending.event["to"] == me
                        && t.last == target
                        && pending.early.len() < 32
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
    fn views(&self, peer: &str) -> Vec<usize> {
        self.peers
            .get(peer)
            .into_iter()
            .flat_map(Peer::screens)
            .collect()
    }
    fn offer(&mut self, id: usize, r: &Value, mut t: Thread, kind: &str) {
        let side = t.turn.next;
        let to = &t.parties[1 - side];
        let Some(screen) = self.peers.get(to).and_then(Peer::screen) else {
            self.send(id, error("unavailable"), r);
            self.threads.insert(t.id.clone(), t);
            return;
        };
        let undo = self.peers[to].undo;
        t.last = new_id();
        t.delivery = "pending";
        t.reason = "";
        let mut event = json!({"event":"deliver","thread":t.id,"message":t.last,"from":t.parties[side],"to":to,
            "sender":self.peers[&t.parties[side]].public,"subject":t.subject,"kind":kind,"text":r["params"]["text"]});
        if kind == "proposal" {
            t.archive = Archive::create(
                &event,
                t.parties.each_ref().map(|id| &self.peers[id].public),
            )
            .ok();
        } else if let Some(a) = &mut t.archive
            && a.append(&event).is_err()
        {
            t.archive = None;
        }
        self.send(
            id,
            json!({"status":"accepted","thread":t.id,"message":t.last,"recorded":t.recorded()}),
            r,
        );
        for view in t
            .parties
            .iter()
            .flat_map(|peer| self.views(peer))
            .collect::<Vec<_>>()
        {
            if view == id || view == screen {
                continue;
            }
            self.send(
                view,
                json!({"event":"tracking","thread":t.id}),
                &Value::Null,
            );
        }
        event["recorded"] = json!(t.recorded());
        let offer = json!({"event":"offer","thread":t.id,"message":t.last,"to":to});
        t.pending = Some(Pending {
            since: Instant::now(),
            screen,
            started: false,
            event,
            early: vec![],
        });
        if undo {
            self.close(&mut t, "undo")
        } else {
            self.send(screen, offer, &Value::Null)
        }
        self.store_thread(t);
    }
    pub(super) fn confirm(&mut self, id: usize, r: &Value) {
        let args = &r["params"];
        let message = string(args, "message");
        let key = self.awaiting.get(message).filter(|key| {
            self.threads.get(*key).is_some_and(|thread| {
                thread.last == message && thread.pending.as_ref().is_some_and(|p| p.screen == id)
            })
        });
        let Some(mut t) = key.and_then(|key| self.threads.remove(key)) else {
            self.send(id, error("stale_delivery"), r);
            return;
        };
        let Some(mut p) = t.pending.take() else {
            return;
        };
        let mut early = vec![];
        match string(r, "method") {
            "prepare" if !p.started => {
                self.send(
                    id,
                    json!({"event":"prepare","message":t.last,"thread":t.id,"to":p.event["to"]}),
                    &Value::Null,
                );
                t.pending = Some(p);
            }
            "ready" if !p.started => {
                if self
                    .peers
                    .get(string(&p.event, "to"))
                    .is_none_or(|peer| peer.undo)
                {
                    t.pending = Some(p);
                    self.close(&mut t, "undo")
                } else {
                    p.started = true;
                    let mut event = p.event.take();
                    p.event = json!({"kind":event["kind"],"to":event["to"]});
                    self.send(id, event.take(), &Value::Null);
                    t.pending = Some(p);
                }
            }
            "delivered" if p.started => {
                t.delivery = "delivered";
                t.turn.delivered(string(&p.event, "kind"), &t.last);
                t.reason = match t.turn.state {
                    State::Closed => "conclusion",
                    State::Paused => "reply_limit",
                    State::Open | State::Waiting => "",
                };
                t.record();
                self.send(id, t.status(), r);
                if !t.reason.is_empty() {
                    self.notify(&t);
                }
                early = p.early;
            }
            "reject" | "unknown" => {
                let unknown = r["method"] == "unknown" && p.started;
                p.started = unknown;
                t.pending = Some(p);
                self.close(
                    &mut t,
                    if unknown {
                        "unconfirmed"
                    } else if args["reason"] == "undo" {
                        "undo"
                    } else if args["reason"] == "verification_failed" || r["method"] == "unknown" {
                        "verification_failed"
                    } else {
                        "rejected"
                    },
                );
            }
            _ => {
                t.pending = Some(p);
                self.send(id, error("invalid_delivery"), r)
            }
        }
        self.store_thread(t);
        for (caller, request) in early {
            self.input(caller, &request)
        }
    }
    pub(super) fn close(&mut self, t: &mut Thread, reason: &'static str) {
        if let Some(p) = t.pending.take() {
            t.delivery = if p.started { "unknown" } else { "undelivered" };
            for (id, r) in p.early {
                self.send(id, error("closed"), &r);
            }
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
    pub(super) fn depart(&mut self, me: &str, id: usize, last: bool, cause: Departure) {
        let keys: Vec<_> = self
            .threads
            .iter()
            .filter_map(|(k, t)| {
                (t.turn.state != State::Closed
                    && t.parties.iter().any(|p| p == me)
                    && (last
                        || t.turn.disconnected
                        || t.continuation.as_ref().is_some_and(|p| p.screen == id)
                        || t.pending.as_ref().is_some_and(|p| p.screen == id)))
                .then_some(k.clone())
            })
            .collect();
        for key in keys {
            let Some(mut t) = self.threads.remove(&key) else {
                continue;
            };
            let lost_original = t.originals.as_ref().is_some_and(|views| {
                t.parties.iter().zip(views).any(|(key, original)| {
                    self.peers
                        .get(key)
                        .is_none_or(|p| !p.views.keys().any(|proof| original.contains(proof)))
                })
            });
            if !last
                && let Some(p) = &mut t.pending
                && !p.started
                && p.screen == id
                && let Some(other) = self.peers.get(me).and_then(Peer::screen)
            {
                p.screen = other;
                self.send(
                    other,
                    json!({"event":"offer","thread":t.id,"message":t.last,"to":me}),
                    &Value::Null,
                );
            } else if lost_original
                || (last && cause != Departure::Disconnect)
                || t.pending.is_some()
                || t.continuation
                    .as_ref()
                    .is_some_and(|p| last || p.screen == id)
            {
                self.close(
                    &mut t,
                    if cause == Departure::Leave {
                        "left"
                    } else {
                        "disconnected"
                    },
                );
            } else if last {
                t.originals.get_or_insert_with(|| {
                    // Earlier disconnects still have their own unexpired proofs.
                    t.parties
                        .each_ref()
                        .map(|key| self.peers[key].views.keys().cloned().collect())
                });
                t.turn.disconnect();
                t.reason = "disconnected";
                t.record();
                self.notify(&t);
            }
            self.store_thread(t);
        }
        if !self.peers.contains_key(me) {
            self.closed
                .retain(|_, t| t.parties.iter().any(|peer| self.peers.contains_key(peer)));
        }
    }
}
