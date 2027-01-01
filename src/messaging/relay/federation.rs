use super::*;
use anyhow::{Context, Result, ensure};

// Only the authenticated registration contributes the namespace. A node can
// describe its own screens but cannot create a client for another registration.
pub(in crate::messaging) struct Router {
    hub: Hub,
    next: usize,
    epoch: String,
    links: HashMap<String, Link>,
}

struct Link {
    id: String,
    socket: Option<std::net::TcpStream>,
}

impl Default for Router {
    fn default() -> Self {
        Self {
            hub: Hub {
                routes: Some(HashMap::new()),
                ..Hub::default()
            },
            next: 0,
            epoch: new_id(),
            links: HashMap::new(),
        }
    }
}

fn owns(reg: &str, id: &str) -> bool {
    id.split_once(':').is_some_and(|(prefix, _)| prefix == reg)
}

struct Publication<'a> {
    key: String,
    public: Value,
    product: Product,
    views: &'a serde_json::Map<String, Value>,
    undo: bool,
}

impl Router {
    #[cfg(test)]
    pub(in crate::messaging) fn open(&mut self, reg: &str) -> Result<&str> {
        self.open_link(reg, None)?;
        Ok(&self.epoch)
    }

    pub(in crate::messaging) fn open_link(
        &mut self,
        reg: &str,
        socket: Option<std::net::TcpStream>,
    ) -> Result<(&str, String)> {
        let routes = self.hub.routes.as_mut().context("Missing router")?;
        ensure!(!routes.contains_key(reg));
        routes.insert(reg.to_owned(), Vec::new());
        let id = new_id();
        self.links.insert(
            reg.into(),
            Link {
                id: id.clone(),
                socket,
            },
        );
        Ok((&self.epoch, id))
    }

    pub(in crate::messaging) fn link(&self, reg: &str) -> Option<&str> {
        self.links.get(reg).map(|link| link.id.as_str())
    }

    // A cancelled worker can return after this registration has reconnected.
    pub(in crate::messaging) fn finish_link(&mut self, reg: &str, link: &str, permanent: bool) {
        if self.link(reg) == Some(link) {
            self.disconnect(reg, permanent);
        }
    }

    pub(in crate::messaging) fn disconnect(&mut self, reg: &str, permanent: bool) {
        if let Some(link) = self.links.remove(reg)
            && let Some(socket) = link.socket
        {
            let _ = socket.shutdown(std::net::Shutdown::Both);
        }
        if let Some(routes) = &mut self.hub.routes {
            routes.remove(reg);
        }
        let keys: Vec<_> = self
            .hub
            .peers
            .keys()
            .filter(|k| owns(reg, k))
            .cloned()
            .collect();
        for key in keys {
            let mut lost = vec![];
            if let Some(p) = self.hub.peers.get_mut(&key) {
                for view in p.views.values_mut() {
                    if let View::Connected(id) = view {
                        lost.push(*id);
                        *view = View::Disconnected(Instant::now());
                    }
                }
            }
            if permanent {
                self.hub.peers.remove(&key);
                self.hub.depart(&key, usize::MAX, true, Departure::Leave);
            } else if !lost.is_empty() {
                self.hub
                    .depart(&key, usize::MAX, true, Departure::Disconnect);
            }
            for id in lost {
                self.hub.clients.remove(&id);
            }
        }
    }

    pub(in crate::messaging) fn maintain(&mut self, registrations: &HashSet<String>) {
        self.hub.expire();
        let stale: HashSet<_> = self
            .hub
            .peers
            .keys()
            .filter_map(|k| k.split_once(':'))
            .map(|(id, _)| id)
            .chain(self.links.keys().map(String::as_str))
            .filter(|id| !registrations.contains(*id))
            .map(str::to_owned)
            .collect();
        for reg in stale {
            self.disconnect(&reg, true);
        }
    }

    fn screen(&mut self, reg: &str, key: &str, screen: u64, product: Product) -> usize {
        self.next += 1;
        self.hub.clients.insert(
            self.next,
            Client {
                out: Output::Network {
                    registration: reg.into(),
                    screen,
                },
                product: Some(product),
                disabled: false,
                peer: key.into(),
                proof: String::new(),
                caller: false,
            },
        );
        self.next
    }

    fn validate<'a>(
        &self,
        reg: &str,
        name: &str,
        snapshot: &'a Value,
    ) -> Result<Vec<Publication<'a>>> {
        let mut ids = HashSet::new();
        let mut screens = HashSet::new();
        let mut publications = vec![];
        for item in snapshot.as_array().context("Missing peers")? {
            let local = string(item, "id");
            ensure!(uuid::Uuid::parse_str(local).is_ok() && ids.insert(local));
            let key = format!("{reg}:{local}");
            let views = item["views"].as_object().context("Missing views")?;
            for screen in views.values().filter(|s| !s.is_null()) {
                ensure!(screens.insert(screen.as_u64().context("Invalid screen")?));
            }
            let public = if item["hidden"] == true {
                let Some(previous) = self.hub.peers.get(&key) else {
                    continue;
                };
                previous.public.clone()
            } else {
                ensure!(item["cwd"].as_str().is_some_and(|s| s.starts_with('/')));
                json!({"id":key,"machine":name,"product":item["product"],"title":item["title"],"cwd":item["cwd"]})
            };
            let product =
                Product::from_str(string(&public, "product"), false).map_err(anyhow::Error::msg)?;
            if let Some(p) = self.hub.peers.get(&key) {
                ensure!(
                    p.public["product"] == public["product"] && p.public["cwd"] == public["cwd"]
                );
            }
            publications.push(Publication {
                key,
                public,
                product,
                views,
                undo: item["undo"] == true || item["hidden"] == true,
            });
        }
        Ok(publications)
    }

    fn sync(&mut self, reg: &str, publications: Vec<Publication<'_>>) {
        let mut removed: HashSet<_> = self
            .hub
            .peers
            .keys()
            .filter(|k| owns(reg, k))
            .cloned()
            .collect();
        for Publication {
            key,
            public,
            product,
            views: published,
            undo,
        } in publications
        {
            removed.remove(&key);
            let mut old = self.hub.peers.remove(&key);
            let mut views = HashMap::new();
            for (proof, screen) in published {
                let before = old.as_ref().and_then(|p| p.views.get(proof));
                let view = if let Some(screen) = screen.as_u64() {
                    if let Some(View::Connected(id)) = before
                        && matches!(self.hub.clients.get(id).map(|c|&c.out),Some(Output::Network{screen:s,..}) if *s==screen)
                    {
                        View::Connected(*id)
                    } else {
                        View::Connected(self.screen(reg, &key, screen, product))
                    }
                } else if let Some(View::Disconnected(time)) = before {
                    View::Disconnected(*time)
                } else {
                    View::Disconnected(Instant::now())
                };
                views.insert(proof.clone(), view);
            }
            let peer = Peer {
                key: Value::Null,
                public,
                views,
                undo,
            };
            let last = peer.screen().is_none();
            let lost: Vec<_> = old
                .iter()
                .flat_map(Peer::screens)
                .filter(|id| !peer.screens().any(|s| s == *id))
                .collect();
            let invalid = old
                .take()
                .is_some_and(|p| p.views.keys().any(|k| !peer.views.contains_key(k)));
            self.hub.peers.insert(key.clone(), peer);
            if invalid && lost.is_empty() {
                self.hub
                    .depart(&key, usize::MAX, false, Departure::Invalidated);
            }
            for id in lost {
                self.hub.depart(&key, id, last, Departure::Disconnect);
                self.hub.clients.remove(&id);
            }
        }
        for key in removed {
            if let Some(p) = self.hub.peers.remove(&key) {
                self.hub.depart(&key, usize::MAX, true, Departure::Leave);
                for id in p.screens() {
                    self.hub.clients.remove(&id);
                }
            }
        }
    }

    fn validate_command(command: &Value) -> Result<u64> {
        let r = &command["request"];
        let method = string(r, "method");
        let control = matches!(
            method,
            "send_message" | "thread_status" | "thread_control" | "reply"
        );
        ensure!(
            control
                || matches!(
                    method,
                    "verified"
                        | "continued"
                        | "ready"
                        | "prepare"
                        | "reject"
                        | "unknown"
                        | "delivered"
                )
        );
        command["screen"].as_u64().context("Missing screen")
    }

    fn command(&mut self, reg: &str, command: &Value, screen: u64) {
        let key = format!("{reg}:{}", string(command, "peer"));
        let r = &command["request"];
        let method = string(r, "method");
        let params = &r["params"];
        let id = self.hub.views(&key).into_iter().find(
            |id| matches!(&self.hub.clients[id].out,Output::Network{screen:s,..} if *s==screen),
        );
        if let Some(id) = id {
            if method == "send_message" && owns(reg, string(params, "to")) {
                self.hub.send(id, error("unavailable"), r);
            } else {
                self.hub.input(id, r);
            }
        } else if let Some(queue) = self.hub.routes.as_mut().and_then(|r| r.get_mut(reg)) {
            queue.push(json!({"data":{"tag":r["tag"],"error":"unavailable"}}));
        }
    }

    pub(in crate::messaging) fn exchange(
        &mut self,
        reg: &str,
        name: &str,
        packet: &Value,
    ) -> Result<Value> {
        ensure!(self.link(reg).is_some());
        let mut batch = if let Some(peers) = packet.get("peers") {
            let commands = packet["commands"]
                .as_array()
                .context("Missing commands")?
                .iter()
                .map(|cmd| Ok((cmd, Self::validate_command(cmd)?)))
                .collect::<Result<Vec<_>>>()?;
            Some((self.validate(reg, name, peers)?, commands))
        } else {
            ensure!(packet["recover"].is_array());
            None
        };
        self.hub.expire();
        if let Some((peers, commands)) = &mut batch
            && commands
                .iter()
                .any(|(cmd, _)| product_decision(&cmd["request"]))
        {
            // A departing screen can still settle the input it received
            // through its previous authenticated view.
            let interrupted: HashSet<_> = packet["interrupted"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let continuing: HashSet<_> = peers
                .iter()
                .flat_map(|p| p.views.values().filter_map(Value::as_u64))
                .collect();
            commands.retain(|&(cmd, screen)| {
                if !product_decision(&cmd["request"]) {
                    return true;
                }
                if continuing.contains(&screen) && !interrupted.contains(string(cmd, "peer")) {
                    return true;
                }
                self.command(reg, cmd, screen);
                false
            });
        }
        // Apply offline closes before any original screen can become resumable.
        for key in packet["closed"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if self
                .hub
                .threads
                .get(key)
                .is_some_and(|t| t.record.parties.iter().any(|p| owns(reg, p)))
                && let Some(mut t) = self.hub.threads.remove(key)
            {
                self.hub.close(&mut t, "closed_by_user");
                self.hub.store_thread(t);
            }
        }
        for local in packet["interrupted"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            let key = format!("{reg}:{local}");
            if self.hub.peers.contains_key(&key) {
                self.hub
                    .depart(&key, usize::MAX, true, Departure::Disconnect);
            }
        }
        if let Some((peers, commands)) = batch {
            self.sync(reg, peers);
            for (cmd, screen) in commands {
                self.command(reg, cmd, screen);
            }
        }
        let peers: Vec<_> = self
            .hub
            .peers
            .iter()
            .filter(|(k, p)| !owns(reg, k) && !p.undo && p.screen().is_some())
            .map(|(_, p)| &p.public)
            .collect();
        let queue = self
            .hub
            .routes
            .as_mut()
            .and_then(|r| r.get_mut(reg))
            .context("Disconnected")?;
        let mut events = std::mem::take(queue);
        for key in packet["recover"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if let Some(t) = self.hub.threads.get(key)
                && let Some(side) = t.record.parties.iter().position(|p| owns(reg, p))
            {
                events.push(json!({"sync":t.status(),"receipt":t.record.receipts[side]}));
            } else if let Some(t) = self.hub.closed.get(key)
                && let Some(side) = t.parties.iter().position(|p| owns(reg, p))
            {
                events.push(json!({"sync":t.status("closed",None),"receipt":t.receipts[side]}));
            } else {
                events.push(json!({"lost":key}));
            }
        }
        Ok(json!({"peers":peers,"events":events}))
    }
}

impl Hub {
    pub(super) fn publish_status(&mut self, t: &Thread) {
        for (side, party) in t.record.parties.iter().enumerate() {
            if let Some((reg, _)) = party.split_once(':')
                && let Some(queue) = self.routes.as_mut().and_then(|r| r.get_mut(reg))
            {
                queue.push(json!({"sync":t.status(),"receipt":t.record.receipts[side]}));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(id: &str, proof: &str) -> Value {
        json!({"peers":[{"id":id,"product":"dsh","title":"same","cwd":"/work","views":{(proof):1}}],"commands":[]})
    }

    #[test]
    fn cancelled_worker_cannot_disconnect_replacement() -> Result<()> {
        let mut router = Router::default();
        let (_, old) = router.open_link("a", None)?;
        router.maintain(&HashSet::new());
        let (_, current) = router.open_link("a", None)?;
        router.finish_link("a", &old, true);
        assert_eq!(router.link("a"), Some(current.as_str()));
        router.exchange("a", "desk", &snapshot(&new_id(), "view"))?;
        Ok(())
    }

    #[test]
    fn invalid_snapshot_preserves_registered_screens_and_other_routes() -> Result<()> {
        let mut router = Router::default();
        for reg in ["a", "b", "c"] {
            router.open(reg)?;
        }
        let mut a = snapshot(&new_id(), "one");
        let b = snapshot(&new_id(), "two");
        let sender = new_id();
        let mut c = snapshot(&sender, "three");
        router.exchange("a", "a", &a)?;
        router.exchange("b", "b", &b)?;
        let before = router.exchange("c", "c", &c)?;
        let mut invalid = a["peers"][0].clone();
        invalid["views"] = Value::Null;
        a = snapshot(&new_id(), "new");
        a["peers"][0]["views"]["new"] = json!(2);
        a["peers"].as_array_mut().unwrap().push(invalid);
        assert!(router.exchange("a", "a", &a).is_err());
        let after = router.exchange("c", "c", &c)?;
        assert_eq!(
            before["peers"].as_array().unwrap().len(),
            after["peers"].as_array().unwrap().len()
        );
        for peer in before["peers"].as_array().unwrap() {
            assert!(after["peers"].as_array().unwrap().contains(peer));
        }
        let dest = after["peers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["machine"] == "b")
            .unwrap();
        c["commands"] = json!([{"peer":sender,"screen":1,"request":{"method":"send_message","params":{"to":dest["id"],"subject":"s","text":"body"}}}]);
        router.exchange("c", "c", &c)?;
        assert!(
            router.exchange("b", "b", &b)?["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["data"]["event"] == "offer")
        );
        Ok(())
    }

    #[test]
    fn product_decision_precedes_departure_in_same_update() -> Result<()> {
        for (method, delivery) in [("delivered", "delivered"), ("reject", "undelivered")] {
            let mut router = Router::default();
            router.open("a")?;
            router.open("b")?;
            let (a, b) = (new_id(), new_id());
            let mut recipient = snapshot(&b, "view");
            router.exchange("b", "b", &recipient)?;
            let mut sender = snapshot(&a, "view");
            let to = router.exchange("a", "a", &sender)?["peers"][0]["id"].clone();
            sender["commands"] = json!([{"peer":a,"screen":1,"request":{"method":"send_message","params":{"to":to,"subject":"topic","text":"original"}}}]);
            router.exchange("a", "a", &sender)?;
            let offer = router.exchange("b", "b", &recipient)?;
            let event = &offer["events"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["data"]["event"] == "offer")
                .unwrap()["data"];
            let command = |method: &str| json!([{"peer":b,"screen":1,"request":{"method":method,"params":{"message":event["message"]}}}]);
            recipient["commands"] = command("ready");
            router.exchange("b", "b", &recipient)?;
            router.exchange("b", "b", &json!({"peers":[],"commands":command(method)}))?;
            sender["commands"] = json!([]);
            let result = router.exchange("a", "a", &sender)?;
            let notice = &result["events"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["data"]["event"] == "notice")
                .unwrap()["data"];
            assert_eq!(notice["delivery"], delivery);
            assert_eq!(notice["state"], "closed");
        }
        Ok(())
    }

    #[test]
    fn last_view_reconnected_between_updates_waits_for_resume() -> Result<()> {
        let mut local = Hub::default();
        let mut router = Router::default();
        router.open("desk")?;
        let epoch = router.open("phone")?.to_owned();
        let (socket, _read) = UnixStream::pair()?;
        let view =
            json!({"service":"web","session":"s","cwd":"/work","proof":"view","binding":"signed"});
        local.add(1, socket.try_clone()?);
        local.input(1, &json!({"product":"dsh"}));
        let id = local.join(1, &view);
        let initial = local.network(json!({"epoch":epoch,"id":"phone","name":"phone"}));
        router.exchange("phone", "phone", &initial)?;
        let sender = new_id();
        let mut packet = snapshot(&sender, "view");
        let to = router.exchange("desk", "desk", &packet)?["peers"][0]["id"].clone();
        packet["commands"] = json!([{"peer":sender,"screen":1,"request":{"method":"send_message","params":{"to":to,"subject":"topic","text":"original"}}}]);
        router.exchange("desk", "desk", &packet)?;
        let t = router.hub.threads.values().next().unwrap();
        let key = t.record.id.clone();
        let message = t.record.last.clone();
        let mut receipt = initial;
        receipt["commands"] = json!([{"peer":id["id"],"screen":1,"request":{"method":"ready","params":{"message":message}}},
            {"peer":id["id"],"screen":1,"request":{"method":"delivered","params":{"message":message}}}]);
        router.exchange("phone", "phone", &receipt)?;
        local.leave(1, false);
        local.add(2, socket);
        local.input(2, &json!({"product":"dsh"}));
        assert_eq!(local.join(2, &view)["id"], id["id"]);
        let mut batch = local.network(json!({}));
        batch["commands"] = json!([{"peer":id["id"],"screen":2,"request":{"method":"reply","params":{"thread":key,"to_message":message,"kind":"answer","text":"too soon"}}}]);
        router.exchange("phone", "phone", &batch)?;
        let thread = &router.hub.threads[&key];
        assert_eq!(thread.turn.label(), "disconnected");
        assert_eq!(thread.record.last, message);
        assert!(router.hub.can_resume(thread));
        Ok(())
    }

    #[test]
    fn reconnect_requires_original_view_and_unexpired_lease() -> Result<()> {
        for (seconds, proof, closed) in [
            (299, "screen", false),
            (300, "screen", true),
            (1, "other", true),
        ] {
            let mut router = Router::default();
            let a = new_id();
            let b = new_id();
            router.open("a")?;
            router.open("b")?;
            assert!(router.open("b").is_err());
            router.exchange("b", "second", &snapshot(&b, "screen"))?;
            let mut s = snapshot(&a, "first");
            let to = router.exchange("a", "first", &s)?["peers"][0]["id"].clone();
            s["commands"] = json!([{"peer":a,"screen":1,"request":{"method":"send_message","params":{"to":to,"subject":"x","text":"example"}}}]);
            router.exchange("a", "first", &s)?;
            let t = router.hub.threads.values().next().unwrap();
            let key = t.record.id.clone();
            let message = t.record.last.clone();
            let mut r = snapshot(&b, "screen");
            r["commands"] = json!([{"peer":b,"screen":1,"request":{"method":"ready","params":{"message":message}}},
                {"peer":b,"screen":1,"request":{"method":"delivered","params":{"message":message}}}]);
            router.exchange("b", "second", &r)?;
            router.disconnect("b", false);
            let View::Disconnected(since) = router.hub.peers[to.as_str().unwrap()].views["screen"]
            else {
                panic!("screen still connected")
            };
            router.hub.expire_at(since + Duration::from_secs(seconds));
            router.open("b")?;
            let events = router.exchange("b", "second", &snapshot(&b, proof))?;
            assert!(!events.to_string().contains("example"));
            assert_eq!(router.hub.closed.contains_key(&key), closed);
            if !closed {
                let t = &router.hub.threads[&key];
                assert_eq!(t.turn.label(), "disconnected");
                assert!(router.hub.can_resume(t));
            }
        }
        Ok(())
    }

    #[test]
    fn authenticated_connection_cannot_claim_another_machine_or_manage_it() -> Result<()> {
        let mut router = Router::default();
        router.open("first")?;
        router.open("second")?;
        let local = new_id();
        let mut packet = snapshot(&local, "view");
        packet["peers"][0]["machine"] = json!("second");
        router.exchange("first", "desk", &packet)?;
        let peers = router.exchange("second", "phone", &snapshot(&local, "view"))?;
        assert_eq!(peers["peers"][0]["machine"], "desk");
        let reverse = router.exchange("first", "desk", &packet)?;
        assert_ne!(peers["peers"][0]["id"], reverse["peers"][0]["id"]);
        for method in [
            "disable",
            "delegate",
            "history",
            "activities",
            "activity",
            "revoke",
            "join",
        ] {
            packet["commands"] = json!([{"peer":local,"screen":1,"request":{"method":method}}]);
            assert!(router.exchange("first", "desk", &packet).is_err());
        }
        Ok(())
    }
}
