use super::*;

impl Hub {
    pub(super) fn depart(&mut self, me: &str, id: usize, last: bool, cause: Departure) {
        if self.routes.is_none() && self.endpoint.online() && last && cause == Departure::Disconnect
        {
            self.endpoint.interrupted.insert(me.into());
        }
        let keys: Vec<_> = self
            .threads
            .iter()
            .filter_map(|(k, t)| {
                (t.record.parties.iter().any(|p| p == me)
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
                t.record.parties.iter().zip(views).any(|(key, original)| {
                    self.peers
                        .get(key)
                        .is_none_or(|p| !p.views.keys().any(|proof| original.contains(proof)))
                })
            });
            if !last
                && !lost_original
                && self.confirms_together(me)
                && let Some(other) = self.peers.get(me).and_then(Peer::screen)
                && t.hand_over(id, other)
            {
                // Another screen can still report the acceptance.
            } else if !last
                && let Some(p) = &mut t.pending
                && p.unsent.is_some()
                && p.screen == id
                && let Some(other) = self.peers.get(me).and_then(Peer::screen)
            {
                p.screen = other;
                self.send(
                    other,
                    json!({"event":"offer","thread":t.record.id,"message":t.record.last,"to":me}),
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
                    t.record
                        .parties
                        .each_ref()
                        .map(|key| self.peers[key].views.keys().cloned().collect())
                });
                t.turn.disconnect();
                t.record.reason = "disconnected";
                t.persist();
                self.notify(&t);
            }
            self.store_thread(t);
        }
        if !self.peers.contains_key(me) {
            self.endpoint.retire(me);
            self.closed
                .retain(|_, t| t.parties.iter().any(|peer| self.peers.contains_key(peer)));
        }
    }
}
