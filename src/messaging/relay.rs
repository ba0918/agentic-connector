use super::turn::{State, Turn};
use super::{Product, Value, config, json};
use crate::activity::thread::Archive;
use clap::ValueEnum;
use std::{
    collections::{HashMap, HashSet},
    io::Write,
    os::unix::net::UnixStream,
    sync::LazyLock,
    time::{Duration, Instant},
};

fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}
fn string<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}
fn error(reason: &str) -> Value {
    json!({"error":reason})
}
static TOOLS: LazyLock<Vec<Value>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("tools.json")).expect("Bundled messaging schemas are JSON")
});
mod operations;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Departure {
    Leave,
    Disconnect,
    Invalidated,
}

struct Client {
    out: UnixStream,
    product: String,
    peer: String,
    proof: String,
    caller: bool,
}
struct Challenge {
    caller: usize,
    pause_generation: Option<u64>,
    peer: String,
    screens: HashSet<usize>,
    request: Value,
    since: Instant,
}
enum View {
    Connected(usize),
    Disconnected(Instant),
}
struct Peer {
    key: Value,
    public: Value,
    views: HashMap<String, View>,
    undo: bool,
}
struct Pending {
    since: Instant,
    screen: usize,
    started: bool,
    event: Value,
    early: Vec<(usize, Value)>,
}
struct Continuation {
    early: Vec<(usize, Value)>,
    token: String,
    screen: usize,
    caller: usize,
    request: Value,
    since: Instant,
}
struct Thread {
    continuation: Option<Continuation>,
    originals: Option<[HashSet<String>; 2]>,
    id: String,
    parties: [String; 2],
    subject: String,
    turn: Turn,
    pending: Option<Pending>,
    last: String,
    delivery: &'static str,
    archive: Option<Archive>,
    reason: &'static str,
}
impl Thread {
    fn recorded(&self) -> bool {
        self.archive.as_ref().is_some_and(Archive::complete)
    }
    fn status(&self) -> Value {
        json!({"thread":self.id,"state":self.turn.label(),"next":(self.turn.state!=State::Closed).then_some(&self.parties[self.turn.next]),
            "message":self.last,"delivery":self.delivery,"reason":self.reason,
            "activity_id":self.archive.as_ref().map(Archive::id),"recorded":self.recorded()})
    }
    fn record(&mut self) {
        if let Some(a) = &mut self.archive
            && a.update(self.turn.label(), self.delivery).is_err()
        {
            self.archive = None;
        }
    }
}
impl Peer {
    fn screens(&self) -> impl Iterator<Item = usize> + '_ {
        self.views.values().filter_map(|view| match view {
            View::Connected(id) => Some(*id),
            View::Disconnected(_) => None,
        })
    }
    fn screen(&self) -> Option<usize> {
        self.screens().next()
    }
}

#[derive(Default)]
pub(super) struct Hub {
    challenges: HashMap<String, Challenge>,
    clients: HashMap<usize, Client>,
    peers: HashMap<String, Peer>,
    blocked: HashSet<usize>,
    // Only deliveries and resume notifications await an acknowledgement.
    // Both are tied to the thread's last message until it is settled.
    awaiting: HashMap<String, String>,
    threads: HashMap<String, Thread>,
    closed: HashMap<String, Thread>,
}
impl Hub {
    pub fn add(&mut self, id: usize, out: UnixStream) {
        let _ = out.set_write_timeout(Some(Duration::from_secs(2)));
        self.clients.insert(
            id,
            Client {
                out,
                product: String::new(),
                peer: String::new(),
                proof: String::new(),
                caller: false,
            },
        );
    }
    pub fn empty(&self) -> bool {
        self.clients.is_empty()
    }
    fn send(&mut self, id: usize, mut data: Value, request: &Value) {
        if let Some(tag) = request.get("tag") {
            data["tag"] = tag.clone();
        }
        if let Some(c) = self.clients.get_mut(&id)
            && writeln!(c.out, "{data}").is_err()
        {
            let _ = c.out.shutdown(std::net::Shutdown::Both);
        }
    }
    pub fn input(&mut self, id: usize, r: &Value) {
        let Some(c) = self.clients.get(&id) else {
            return;
        };
        if c.product.is_empty() {
            let product = string(r, "product");
            if r.get("admin").is_some() {
                if r["admin"] == "disable" {
                    let ids: Vec<_> = self
                        .clients
                        .iter()
                        .filter_map(|(i, c)| (c.product == product).then_some(*i))
                        .collect();
                    for i in ids {
                        self.leave(i, true);
                        self.blocked.insert(i);
                        self.send(i, json!({"event":"disabled"}), &Value::Null);
                    }
                    let lost: Vec<_> = self
                        .peers
                        .iter()
                        .filter_map(|(k, p)| (p.public["product"] == product).then_some(k.clone()))
                        .collect();
                    for key in lost {
                        self.peers.remove(&key);
                        self.depart(&key, usize::MAX, true, Departure::Invalidated);
                    }
                }
                let mut counts = json!({});
                for p in self.peers.values().filter(|p| p.screen().is_some()) {
                    let name = string(&p.public, "product");
                    counts[name] = json!(counts[name].as_u64().unwrap_or(0) + 1);
                }
                self.send(id, counts, r);
            } else if matches!(product, "claude" | "opencode" | "dsh")
                && let Some(c) = self.clients.get_mut(&id)
            {
                c.product = product.into();
            }
            return;
        }
        let me = c.peer.clone();
        let params = &r["params"];
        let method = string(r, "method");
        if method == "verified" && !c.caller {
            self.verified(id, string(params, "challenge"), params["active"] == true);
            return;
        }
        if method == "continued" && !c.caller {
            self.continued(id, params);
            return;
        }
        if self
            .challenges
            .values()
            .any(|check| check.caller == id && check.pause_generation.is_none())
        {
            self.send(id, error("not_joined"), r);
            return;
        }
        let result = if self.blocked.contains(&id) {
            error("disabled")
        } else if matches!(method, "join" | "withdraw") && me.is_empty() {
            let Ok(product) = Product::from_str(&c.product, false) else {
                return;
            };
            match config::authenticate(product, params) {
                Ok(true) => {}
                Ok(false) => {
                    self.send(id, error("invalid_screen"), r);
                    return;
                }
                Err(_) => {
                    self.send(id, error("disabled"), r);
                    return;
                }
            }
            if method == "withdraw" {
                self.withdraw(&c.product.clone(), params);
                self.send(id, json!({"ok":true}), r);
                return;
            }
            let result = self.join(id, params);
            if params["caller"] == true
                && let Some(peer) = result["id"].as_str()
            {
                self.challenge(id, peer, r, None);
                return;
            }
            result
        } else if !self.peers.get(&me).is_some_and(|p| p.screen().is_some()) {
            error("not_joined")
        } else if method == "leave" {
            self.leave(id, true);
            json!({"ok":true})
        } else if matches!(
            method,
            "prepare" | "ready" | "delivered" | "unknown" | "reject"
        ) {
            self.confirm(id, r);
            return;
        } else if method == "rename" && !c.caller && params["title"].is_string() {
            if let Some(p) = self.peers.get_mut(&me) {
                p.public["title"] = params["title"].clone();
            }
            json!({"ok":true})
        } else if method == "availability" {
            if let Some(p) = self.peers.get_mut(&me) {
                p.undo = params["undo"] == true;
            }
            json!({"ok":true})
        } else if !TOOLS
            .iter()
            .any(|t| t["name"] == method && crate::tools::valid(params, &t["inputSchema"]))
        {
            error("invalid_arguments")
        } else if method == "peers" {
            json!({"items":self.peers.iter().filter_map(|(k,p)|(k!=&me && p.screen().is_some() && !p.undo).then_some(&p.public)).collect::<Vec<_>>()})
        } else {
            self.operation(id, &me, r, None);
            return;
        };
        self.send(id, result, r);
    }
    fn challenge(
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
    fn verified(&mut self, id: usize, key: &str, active: bool) {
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
    fn join(&mut self, id: usize, args: &Value) -> Value {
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
        let key = json!([c.product, args["service"], args["session"], args["cwd"]]);
        let proof = string(args, "proof");
        let mut existing = self
            .peers
            .iter()
            .find(|(_, p)| p.key == key)
            .map(|(k, _)| k.clone());
        if args["caller"] == true && c.product == "opencode" {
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
        let peer = existing.unwrap_or_else(new_id);
        let p = self.peers.entry(peer.clone()).or_insert_with(|| Peer {
            key,
            public: json!({"id":peer,"product":c.product,"cwd":args["cwd"],"title":args["title"]}),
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
        let threads: Vec<_> = self
            .threads
            .values()
            .filter(|t| t.turn.state != State::Closed && t.parties.contains(&peer))
            .map(|t| &t.id)
            .collect();
        let disconnected: Vec<_> = threads
            .iter()
            .filter(|id| self.threads[**id].turn.disconnected)
            .collect();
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
    fn leave(&mut self, id: usize, explicit: bool) {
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
    pub fn remove(&mut self, id: usize) {
        self.leave(id, false);
        // EOF lets the connector exit and its owner tear down the archive.
        // Keep the socket alive until the final state has been persisted.
        let departing = self.clients.remove(&id);
        self.blocked.remove(&id);
        if self.clients.is_empty() {
            for t in self
                .threads
                .values_mut()
                .filter(|t| t.turn.state != State::Closed)
            {
                t.turn.state = State::Closed;
                t.record();
            }
            self.peers.clear();
            self.threads.clear();
            self.awaiting.clear();
            self.closed.clear();
        }
        drop(departing);
    }
    pub fn expire(&mut self) {
        self.expire_at(Instant::now());
    }
    fn expire_at(&mut self, now: Instant) {
        let expired: Vec<_> = self
            .challenges
            .iter()
            .filter_map(|(k, c)| {
                (now.duration_since(c.since) >= Duration::from_secs(5)).then_some(k.clone())
            })
            .collect();
        for key in expired {
            if let Some(c) = self.challenges.remove(&key) {
                self.send(c.caller, error("not_joined"), &c.request);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expired_view_cannot_reclaim_participation() -> std::io::Result<()> {
        let mut hub = Hub::default();
        let (socket, _reader) = UnixStream::pair()?;
        hub.add(0, socket.try_clone()?);
        hub.input(0, &json!({"product":"dsh"}));
        hub.add(1, socket.try_clone()?);
        hub.input(1, &json!({"product":"dsh"}));
        let view =
            json!({"session":"a","service":"web","proof":"old","cwd":"/work","binding":"private"});
        let before = hub.join(1, &view);
        let other = hub.join(0, &json!({"session":"b","service":"web","proof":"other","cwd":"/work","binding":"private"}));
        hub.store_thread(Thread {
            id: "discussion".into(),
            parties: [string(&before, "id").into(), string(&other, "id").into()],
            subject: "topic".into(),
            turn: Turn::default(),
            last: "proposal".into(),
            delivery: "delivered",
            reason: "",
            archive: None,
            originals: None,
            pending: None,
            continuation: None,
        });
        hub.remove(1);
        let View::Disconnected(lost) = hub.peers[string(&before, "id")].views["old"] else {
            panic!("expected a disconnected view");
        };
        hub.expire_at(lost + Duration::from_secs(299));
        assert!(hub.peers.contains_key(string(&before, "id")));
        hub.expire_at(lost + Duration::from_secs(300));
        let status = hub.closed["discussion"].status();
        assert_eq!(status["reason"], "disconnected");
        hub.add(2, socket);
        hub.input(2, &json!({"product":"dsh"}));
        assert_ne!(hub.join(2, &view)["id"], before["id"]);
        Ok(())
    }
}
