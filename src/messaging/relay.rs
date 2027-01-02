use super::turn::{Kind, State, Turn};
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

fn product_decision(request: &Value) -> bool {
    matches!(
        string(request, "method"),
        "delivered" | "reject" | "unknown"
    )
}

// Both relays can identify the same submission even if the acknowledgement
// never arrives. Only the authenticated endpoint supplies the namespace.
fn submission_id(registration: &str, request: &Value, kind: &str) -> String {
    match uuid::Uuid::parse_str(string(request, "tag")) {
        Ok(tag) => format!("{kind}:{registration}:{}", tag.simple()),
        Err(_) => new_id(),
    }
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
mod delivery;
mod endpoint;
mod federation;
pub(super) use federation::Router;
mod departure;
mod expiry;
mod lifecycle;
mod operations;
mod participation;
mod resume;
#[cfg(test)]
mod tests;
mod verification;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Departure {
    Leave,
    Disconnect,
    Invalidated,
}

struct Client {
    out: Output,
    product: Option<Product>,
    disabled: bool,
    peer: String,
    proof: String,
    caller: bool,
}
enum Output {
    Local(UnixStream),
    Network { registration: String, screen: u64 },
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
const MAX_EARLY_REPLIES: usize = 32;

struct Pending {
    since: Instant,
    screen: usize,
    kind: Kind,
    // Ownership of the payload passes to the product exactly once.
    unsent: Option<Value>,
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
    subject: String,
    turn: Turn,
    pending: Option<Pending>,
    record: ThreadRecord,
}

// Closed discussions only need participant checks and the final status.
struct ThreadRecord {
    receipts: [Option<String>; 2],
    id: String,
    parties: [String; 2],
    last: String,
    delivery: &'static str,
    archive: Option<Archive>,
    reason: &'static str,
}
impl ThreadRecord {
    fn recorded(&self) -> bool {
        self.archive.as_ref().is_some_and(Archive::complete)
    }
    fn status(&self, state: &str, next: Option<usize>) -> Value {
        json!({
            "thread": self.id, "state": state,
            "next": next.map(|side| &self.parties[side]),
            "message": self.last, "delivery": self.delivery, "reason": self.reason,
            "activity_id": self.archive.as_ref().map(Archive::id), "recorded": self.recorded()
        })
    }
    fn check_archive(&mut self) {
        if self.archive.as_ref().is_some_and(Archive::removed) {
            self.archive = None;
        }
    }
}
impl Thread {
    fn status(&self) -> Value {
        let next = (self.turn.state != State::Closed).then_some(self.turn.next);
        self.record.status(self.turn.label(), next)
    }
    /// Let another screen report an input that `from` handed to the product.
    fn hand_over(&mut self, from: usize, to: usize) -> bool {
        let screen = match (&mut self.pending, &mut self.continuation) {
            (Some(p), _) if p.unsent.is_none() => &mut p.screen,
            (None, Some(p)) => &mut p.screen,
            _ => return false,
        };
        let held = *screen == from;
        if held {
            *screen = to;
        }
        held
    }
    fn persist(&mut self) {
        if let Some(a) = &mut self.record.archive
            && a.update(self.turn.label(), self.record.delivery).is_err()
        {
            self.record.archive = None;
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
    routes: Option<HashMap<String, Vec<Value>>>,
    endpoint: endpoint::Endpoint,
    challenges: HashMap<String, Challenge>,
    clients: HashMap<usize, Client>,
    peers: HashMap<String, Peer>,
    // Only deliveries and resume notifications await an acknowledgement.
    // Both are tied to the thread's last message until it is settled.
    awaiting: HashMap<String, String>,
    threads: HashMap<String, Thread>,
    closed: HashMap<String, ThreadRecord>,
}
impl Hub {
    fn input_id(&self, id: usize, request: &Value, kind: &str) -> String {
        if let Some(Client {
            out: Output::Network { registration, .. },
            ..
        }) = self.clients.get(&id)
        {
            submission_id(registration, request, kind)
        } else {
            new_id()
        }
    }
    pub fn add(&mut self, id: usize, out: UnixStream) {
        let _ = out.set_write_timeout(Some(Duration::from_secs(2)));
        self.clients.insert(
            id,
            Client {
                out: Output::Local(out),
                product: None,
                disabled: false,
                peer: String::new(),
                proof: String::new(),
                caller: false,
            },
        );
    }
    /// Codex reports an accepted prompt to every screen of the session, not only
    /// to the one that queued it.
    fn confirms_together(&self, peer: &str) -> bool {
        self.peers
            .get(peer)
            .is_some_and(|p| p.public["product"] == Product::Codex.name())
    }
    fn can_confirm(&self, id: usize, screen: usize, peer: &str, accepted: bool) -> bool {
        screen == id
            || (accepted
                && self.confirms_together(peer)
                && self.clients.get(&id).is_some_and(|c| c.peer == peer))
    }
    pub fn empty(&self) -> bool {
        self.clients.is_empty() && !self.draining()
    }
    pub fn idle(&self) -> bool {
        self.clients.is_empty()
    }
    fn send(&mut self, id: usize, mut data: Value, request: &Value) {
        if let Some(tag) = request.get("tag") {
            data["tag"] = tag.clone();
        }
        if let Some(c) = self.clients.get_mut(&id) {
            match &mut c.out {
                Output::Local(out) => {
                    if writeln!(out, "{data}").is_err() {
                        let _ = out.shutdown(std::net::Shutdown::Both);
                    }
                }
                Output::Network {
                    registration,
                    screen,
                } => {
                    if let Some(queue) = self.routes.as_mut().and_then(|r| r.get_mut(registration))
                    {
                        queue.push(json!({"screen":screen,"peer":c.peer,"data":data}));
                    }
                }
            }
        }
    }
    fn handshake(&mut self, id: usize, r: &Value) {
        let product = string(r, "product");
        if r.get("admin").is_some() {
            if r["admin"] == "network_leave" {
                return self.wait_for_leave(id, product);
            }
            if r["admin"] == "network" {
                return self.send(
                    id,
                    json!({"link":self.endpoint.link,"configured":self.endpoint.configured()}),
                    r,
                );
            }
            if r["admin"] == "disable" {
                self.disable(product);
            }
            let mut counts = json!({});
            for p in self.peers.values().filter(|p| p.screen().is_some()) {
                let name = string(&p.public, "product");
                counts[name] = json!(counts[name].as_u64().unwrap_or(0) + 1);
            }
            self.send(id, counts, r);
        } else if let Some(c) = self.clients.get_mut(&id) {
            c.product = Product::from_str(product, false).ok();
        }
    }
    fn disable(&mut self, product: &str) {
        let ids: Vec<_> = self
            .clients
            .iter()
            .filter_map(|(i, c)| (c.product.map(Product::name) == Some(product)).then_some(*i))
            .collect();
        for i in ids {
            self.leave(i, true);
            if let Some(client) = self.clients.get_mut(&i) {
                client.disabled = true;
            }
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
    pub fn input(&mut self, id: usize, r: &Value) {
        let Some(c) = self.clients.get(&id) else {
            return;
        };
        let Some(product) = c.product else {
            self.handshake(id, r);
            return;
        };
        let params = &r["params"];
        let method = string(r, "method");
        if self.routes.is_none()
            && !c.disabled
            && self
                .peers
                .get(&c.peer)
                .is_some_and(|p| p.screen().is_some())
            && self.remote_request(id, r)
        {
            return;
        }
        let Some(c) = self.clients.get(&id) else {
            return;
        };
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
        if c.disabled {
            return self.send(id, error("disabled"), r);
        }
        if matches!(method, "join" | "withdraw") && c.peer.is_empty() {
            return self.register_view(id, product, r);
        }
        let me = &c.peer;
        let result = if !self.peers.get(me).is_some_and(|p| p.screen().is_some()) {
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
            if let Some(p) = self.peers.get_mut(me) {
                p.public["title"] = params["title"].clone();
            }
            json!({"ok":true})
        } else if method == "availability" {
            if let Some(p) = self.peers.get_mut(me) {
                p.undo = params["undo"] == true;
            }
            json!({"ok":true})
        } else if !TOOLS
            .iter()
            .any(|t| t["name"] == method && crate::tools::valid(params, &t["inputSchema"]))
        {
            error("invalid_arguments")
        } else if method == "peers" {
            let mut items: Vec<_> = self
                .peers
                .iter()
                .filter(|(key, peer)| *key != me && peer.screen().is_some() && !peer.undo)
                .map(|(_, peer)| self.endpoint.local(&peer.public))
                .collect();
            items.extend(self.endpoint.peers.iter().cloned());
            let caller = self.endpoint.local(&json!({"product": product.name()}));
            json!({"self": caller, "items": items})
        } else {
            let me = me.clone();
            self.operation(id, &me, r, None);
            return;
        };
        self.send(id, result, r);
    }
    pub fn remove(&mut self, id: usize) {
        self.leave(id, false);
        // EOF lets the connector exit and its owner tear down the archive.
        // Keep the socket alive until the final state has been persisted.
        let departing = self.clients.remove(&id);
        if self.clients.is_empty() {
            self.endpoint.finish();
            for t in self.threads.values_mut() {
                t.turn.state = State::Closed;
                t.persist();
            }
            self.peers.clear();
            self.threads.clear();
            self.awaiting.clear();
            self.closed.clear();
        }
        drop(departing);
    }
}
