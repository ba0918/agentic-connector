use super::*;

impl Hub {
    pub(super) fn register_view(&mut self, id: usize, product: Product, request: &Value) {
        let params = &request["params"];
        let result = match config::authenticate(product, params) {
            Err(_) => error("disabled"),
            Ok(false) => error("invalid_screen"),
            Ok(true) if request["method"] == "withdraw" => {
                self.withdraw(product.name(), params);
                json!({"ok":true})
            }
            Ok(true) => {
                let result = self.join(id, params);
                if params["caller"] == true
                    && let Some(peer) = result["id"].as_str()
                {
                    return self.challenge(id, peer, request, None);
                }
                result
            }
        };
        self.send(id, result, request);
    }
    pub(super) fn views(&self, peer: &str) -> Vec<usize> {
        self.peers
            .get(peer)
            .into_iter()
            .flat_map(Peer::screens)
            .collect()
    }
    pub(super) fn join(&mut self, id: usize, args: &Value) -> Value {
        if ["service", "session", "cwd", "binding"]
            .iter()
            .any(|k| string(args, k).is_empty())
            || !std::path::Path::new(string(args, "cwd")).is_absolute()
        {
            return error("invalid_screen");
        }
        let Some(c) = self.clients.get(&id) else {
            return error("disconnected");
        };
        let Some(product) = c.product else {
            return error("not_joined");
        };
        let key = json!([
            product.name(),
            args["service"],
            args["session"],
            args["cwd"]
        ]);
        let proof = string(args, "proof");
        let mut existing = self
            .peers
            .iter()
            .find(|(_, p)| p.key == key)
            .map(|(k, _)| k.clone());
        if args["caller"] == true && product == Product::Opencode {
            let Some(peer) = existing.filter(|k| self.peers[k].screen().is_some()) else {
                return error("not_joined");
            };
            return json!({"id":peer});
        }
        if proof.is_empty() {
            return error("invalid_screen");
        }
        if let Some(old) = &existing
            && self.peers[old].screen().is_none()
            && !self.peers[old].views.contains_key(proof)
        {
            self.peers.remove(old);
            self.depart(old, usize::MAX, true, Departure::Invalidated);
            existing = None;
        }
        let Some(c) = self.clients.get_mut(&id) else {
            return error("disconnected");
        };
        let returning = existing
            .as_ref()
            .is_some_and(|key| self.peers[key].screen().is_none());
        let peer = existing.unwrap_or_else(new_id);
        let p = self.peers.entry(peer.clone()).or_insert_with(|| Peer {
            key,
            public: json!({"id":peer,"product":product.name(),"cwd":args["cwd"],"title":args["title"]}),
            views: HashMap::new(),
            undo: false,
        });
        if matches!(p.views.get(proof), Some(View::Connected(_))) {
            return error("duplicate_screen");
        }
        p.views.insert(proof.into(), View::Connected(id));
        p.public["title"] = args["title"].clone();
        p.undo = args["undo"] == true;
        c.peer = peer.clone();
        c.proof = proof.into();
        let mut threads = vec![];
        let mut disconnected = vec![];
        for t in self
            .threads
            .values()
            .filter(|t| t.record.parties.contains(&peer))
        {
            threads.push(&t.record.id);
            if t.turn.disconnected {
                disconnected.push(&t.record.id);
            }
        }
        for (key, was_disconnected) in self.endpoint.tracked(&peer) {
            threads.push(key);
            if returning || was_disconnected {
                disconnected.push(key);
            }
        }
        json!({"id":peer,"threads":threads,"disconnected":disconnected})
    }
    fn withdraw(&mut self, product: &str, args: &Value) {
        let key = json!([product, args["service"], args["session"], args["cwd"]]);
        let proof = string(args, "proof");
        let Some((peer, p)) = self.peers.iter_mut().find(|(_, p)| p.key == key) else {
            return;
        };
        let Some(screen) = p.views.get(proof) else {
            return;
        };
        if let View::Connected(id) = screen {
            let id = *id;
            self.leave(id, true);
            return;
        }
        let peer = peer.clone();
        p.views.remove(proof);
        let last = p.views.is_empty();
        if last {
            self.peers.remove(&peer);
        }
        self.depart(&peer, usize::MAX, last, Departure::Leave);
    }
    pub(super) fn leave(&mut self, id: usize, explicit: bool) {
        self.detach_calls(id);
        self.challenges.retain(|_, check| check.caller != id);
        let outstanding: Vec<_> = self
            .challenges
            .iter()
            .filter_map(|(k, c)| c.screens.contains(&id).then_some(k.clone()))
            .collect();
        for key in outstanding {
            self.verified(id, &key, false);
        }
        let Some(c) = self.clients.get_mut(&id) else {
            return;
        };
        let me = std::mem::take(&mut c.peer);
        if c.caller {
            c.caller = false;
            return;
        }
        let Some(p) = self.peers.get_mut(&me) else {
            return;
        };
        if explicit {
            p.views.remove(&c.proof);
        } else {
            p.views.insert(
                std::mem::take(&mut c.proof),
                View::Disconnected(Instant::now()),
            );
        }
        let last = p.screen().is_none();
        // A different screen may still return with its original proof.
        let cause = if p.views.is_empty() {
            self.peers.remove(&me);
            Departure::Leave
        } else if explicit && !last {
            Departure::Leave
        } else {
            Departure::Disconnect
        };
        self.depart(&me, id, last, cause);
    }
}
