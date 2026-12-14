use super::*;

impl Hub {
    pub(super) fn challenge(
        &mut self,
        caller: usize,
        peer: &str,
        request: &Value,
        pause_generation: Option<u64>,
    ) {
        let challenge = new_id();
        let screens: HashSet<_> = self.peers[peer].screens().collect();
        let resume = pause_generation.is_some();
        for screen in &screens {
            self.send(
                *screen,
                json!({"event":"verify","challenge":challenge,"to":peer,"resume":resume}),
                &Value::Null,
            );
        }
        self.challenges.insert(
            challenge,
            Challenge {
                caller,
                pause_generation,
                peer: peer.to_owned(),
                screens,
                request: request.clone(),
                since: Instant::now(),
            },
        );
    }
    pub(super) fn verified(&mut self, id: usize, key: &str, active: bool) {
        let Some(check) = self.challenges.get_mut(key) else {
            return;
        };
        if !check.screens.remove(&id) {
            return;
        }
        let valid = active && self.clients.get(&id).is_some_and(|c| c.peer == check.peer);
        if !valid && !check.screens.is_empty() {
            return;
        }
        let Some(check) = self.challenges.remove(key) else {
            return;
        };
        if let Some(generation) = check.pause_generation {
            let thread = string(&check.request["params"], "thread");
            if valid
                && self
                    .threads
                    .get(thread)
                    .is_some_and(|t| t.turn.pause_generation == generation)
                && let Some(c) = self.clients.get(&check.caller)
            {
                let me = c.peer.clone();
                self.operation(check.caller, &me, &check.request, Some(id));
            } else {
                self.send(check.caller, error("unavailable"), &check.request);
            }
        } else if valid && let Some(c) = self.clients.get_mut(&check.caller) {
            c.peer = check.peer.clone();
            c.caller = true;
            self.send(check.caller, json!({"id":check.peer}), &check.request);
        } else {
            self.send(check.caller, error("not_joined"), &check.request);
        }
    }
}
