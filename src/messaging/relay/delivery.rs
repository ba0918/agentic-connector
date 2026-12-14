use super::*;

impl Hub {
    pub(super) fn offer(&mut self, id: usize, r: &Value, mut t: Thread, kind: &str) {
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
}
