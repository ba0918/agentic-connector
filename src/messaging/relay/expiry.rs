use super::*;

pub(super) const VERIFY_TIMEOUT: Duration = Duration::from_secs(5);

impl Hub {
    pub fn expire(&mut self) {
        self.expire_at(Instant::now());
    }
    pub(super) fn expire_at(&mut self, now: Instant) {
        let expired: Vec<_> = self
            .challenges
            .iter()
            .filter_map(|(k, c)| {
                (now.duration_since(c.since) >= VERIFY_TIMEOUT).then_some(k.clone())
            })
            .collect();
        for key in expired {
            if let Some(c) = self.challenges.remove(&key) {
                let reason = if c.pause_generation.is_some() {
                    "unavailable"
                } else {
                    "not_joined"
                };
                self.send(c.caller, error(reason), &c.request);
            }
        }
        let mut changed = vec![];
        for (key, p) in &mut self.peers {
            let before = p.views.len();
            p.views.retain(|_, view| match view {
                View::Connected(_) => true,
                View::Disconnected(since) => now.duration_since(*since) < Duration::from_secs(300),
            });
            if p.views.len() != before {
                changed.push((key.clone(), p.views.is_empty()));
            }
        }
        for (key, last) in changed {
            if last {
                self.peers.remove(&key);
            }
            self.depart(&key, usize::MAX, last, Departure::Invalidated);
        }
        let unconfirmed: Vec<_> = self
            .awaiting
            .values()
            .filter_map(|k| {
                let t = self.threads.get(k)?;
                (t.pending
                    .as_ref()
                    .is_some_and(|p| now.duration_since(p.since) >= Duration::from_secs(300))
                    || t.continuation
                        .as_ref()
                        .is_some_and(|p| now.duration_since(p.since) >= Duration::from_secs(300)))
                .then_some(k.clone())
            })
            .collect();
        for key in unconfirmed {
            if let Some(mut t) = self.threads.remove(&key) {
                self.close(&mut t, "unconfirmed");
                self.store_thread(t);
            }
        }
    }
}
