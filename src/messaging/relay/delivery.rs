use super::*;

impl Hub {
    pub(super) fn offer(&mut self, id: usize, r: &Value, mut t: Thread, kind: Kind) {
        let side = t.turn.next;
        let to = &t.record.parties[1 - side];
        let Some(screen) = self.peers.get(to).and_then(Peer::screen) else {
            self.send(id, error("unavailable"), r);
            self.threads.insert(t.record.id.clone(), t);
            return;
        };
        let undo = self.peers[to].undo;
        let message = self.input_id(id, r, "message");
        if self.awaiting.contains_key(&message)
            || message == t.record.last
            || message == t.turn.target
        {
            self.send(id, error("duplicate_message"), r);
            if kind != Kind::Proposal {
                self.store_thread(t);
            }
            return;
        }
        t.record.last = message;
        t.record.delivery = "pending";
        t.record.reason = "";
        let mut event = json!({"event":"deliver","thread":t.record.id,"message":t.record.last,"from":t.record.parties[side],"to":to,
            "sender":self.peers[&t.record.parties[side]].public,"subject":t.subject,"kind":kind.name(),"text":r["params"]["text"]});
        if self.routes.is_none() && kind == Kind::Proposal {
            t.record.archive = Archive::create(
                &event,
                t.record.parties.each_ref().map(|id| &self.peers[id].public),
            )
            .ok();
        } else if let Some(a) = &mut t.record.archive
            && a.append(&event).is_err()
        {
            t.record.archive = None;
        }
        self.send(
            id,
            json!({"status":"accepted","thread":t.record.id,"message":t.record.last,"recorded":t.record.recorded()}),
            r,
        );
        for view in t
            .record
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
                json!({"event":"tracking","thread":t.record.id}),
                &Value::Null,
            );
        }
        event["recorded"] = json!(t.record.recorded());
        let offer = json!({"event":"offer","thread":t.record.id,"message":t.record.last,"to":to});
        t.pending = Some(Pending {
            since: Instant::now(),
            screen,
            kind,
            unsent: Some(event),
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
                thread.record.last == message
                    && thread.pending.as_ref().is_some_and(|p| {
                        let to = &thread.record.parties[1 - thread.turn.next];
                        let accepted = r["method"] == "delivered" && p.unsent.is_none();
                        self.can_confirm(id, p.screen, to, accepted)
                    })
            })
        });
        let Some(mut t) = key.and_then(|key| self.threads.remove(key)) else {
            self.send(id, error("stale_delivery"), r);
            return;
        };
        let Some(mut p) = t.pending.take() else {
            return;
        };
        let to = &t.record.parties[1 - t.turn.next];
        let mut early = vec![];
        match string(r, "method") {
            "prepare" if p.unsent.is_some() => {
                self.send(
                    id,
                    json!({"event":"prepare","message":t.record.last,"thread":t.record.id,"to":to}),
                    &Value::Null,
                );
                t.pending = Some(p);
            }
            "ready" if p.unsent.is_some() => {
                if self.peers.get(to).is_none_or(|peer| peer.undo) {
                    t.pending = Some(p);
                    self.close(&mut t, "undo")
                } else if let Some(event) = p.unsent.take() {
                    self.send(id, event, &Value::Null);
                    t.pending = Some(p);
                }
            }
            "delivered" if p.unsent.is_none() => {
                if self.routes.is_some() {
                    t.record.receipts[t.turn.next] = Some(t.record.last.clone());
                }
                t.record.delivery = "delivered";
                t.turn.delivered(p.kind, &t.record.last);
                t.record.reason = match t.turn.state {
                    State::Closed => "conclusion",
                    State::Paused => "reply_limit",
                    State::Open | State::Waiting => "",
                };
                t.persist();
                self.send(id, t.status(), r);
                if !t.record.reason.is_empty() {
                    self.notify(&t);
                }
                early = p.early;
            }
            "reject" | "unknown" => {
                let unknown = r["method"] == "unknown" && p.unsent.is_none();
                t.record.delivery = if unknown { "unknown" } else { "undelivered" };
                self.reject_early(p);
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
        self.settle(t, early);
    }
}
