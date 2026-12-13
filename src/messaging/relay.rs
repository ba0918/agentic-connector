use super::turn::{State, Turn};
use super::{Value, json};
use crate::activity::thread::Archive;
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

struct Client {
    out: UnixStream,
    product: String,
    peer: String,
    proof: String,
    caller: bool,
}
struct Peer {
    key: Value,
    public: Value,
    views: HashMap<String, Option<usize>>,
    lost: Option<Instant>,
    undo: bool,
}
struct Pending {
    since: Instant,
    screen: usize,
    started: bool,
    event: Value,
    early: Vec<(usize, Value)>,
}
struct Thread {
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
    fn status(&self) -> Value {
        json!({"thread":self.id,"state":self.turn.label(),"next":(self.turn.state!=State::Closed).then_some(&self.parties[self.turn.next]),
            "message":self.last,"delivery":self.delivery,"reason":self.reason,
            "activity_id":self.archive.as_ref().map(Archive::id),"recorded":self.archive.is_some()})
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
    fn screen(&self) -> Option<usize> {
        self.views.values().flatten().next().copied()
    }
}

#[derive(Default)]
pub(super) struct Hub {
    clients: HashMap<usize, Client>,
    peers: HashMap<String, Peer>,
    blocked: HashSet<usize>,
    threads: HashMap<String, Thread>,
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
                        self.depart(&key, usize::MAX, true, true);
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
        let result = if self.blocked.contains(&id) {
            error("disabled")
        } else if method == "join" && me.is_empty() {
            self.join(id, params)
        } else if !self.peers.get(&me).is_some_and(|p| p.screen().is_some()) {
            error("not_joined")
        } else if method == "leave" {
            self.leave(id, true);
            json!({"ok":true})
        } else if matches!(method, "ready" | "delivered" | "unknown" | "reject") {
            self.confirm(id, r);
            return;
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
            self.operation(id, &me, r);
            return;
        };
        self.send(id, result, r);
    }
    fn join(&mut self, id: usize, args: &Value) -> Value {
        if ["service", "session", "cwd"]
            .iter()
            .any(|k| string(args, k).is_empty())
            || !std::path::Path::new(string(args, "cwd")).is_absolute()
        {
            return error("invalid_screen");
        }
        let Some(c) = self.clients.get_mut(&id) else {
            return error("disconnected");
        };
        let key = json!([c.product, args["service"], args["session"], args["cwd"]]);
        let proof = string(args, "proof");
        let existing = self
            .peers
            .iter()
            .filter(|(_, p)| p.key == key && (p.views.contains_key(proof) || p.screen().is_some()))
            .max_by_key(|(_, p)| p.views.contains_key(proof))
            .map(|(k, _)| k.clone());
        if args["caller"] == true && c.product == "opencode" {
            let Some(peer) = existing else {
                return error("not_joined");
            };
            c.peer = peer.clone();
            c.caller = true;
            return json!({"id":peer});
        }
        if proof.is_empty() {
            return error("invalid_screen");
        }
        let peer = existing.unwrap_or_else(new_id);
        let p = self.peers.entry(peer.clone()).or_insert_with(|| Peer {
            key,
            public: json!({"id":peer,"product":c.product,"cwd":args["cwd"],"title":args["title"]}),
            views: HashMap::new(),
            lost: None,
            undo: false,
        });
        if p.views.get(proof).is_some_and(Option::is_some) {
            return error("duplicate_screen");
        }
        p.views.insert(proof.into(), Some(id));
        p.lost = None;
        p.undo = args["undo"] == true;
        c.peer = peer.clone();
        c.proof = proof.into();
        json!({"id":peer})
    }
    fn leave(&mut self, id: usize, explicit: bool) {
        let Some(c) = self.clients.get_mut(&id) else {
            return;
        };
        let me = std::mem::take(&mut c.peer);
        if c.caller {
            return;
        }
        let Some(p) = self.peers.get_mut(&me) else {
            return;
        };
        if explicit {
            p.views.remove(&c.proof);
        } else {
            p.views.insert(c.proof.clone(), None);
        }
        let last = p.screen().is_none();
        if last {
            if explicit {
                self.peers.remove(&me);
            } else {
                p.lost = Some(Instant::now());
            }
        }
        self.depart(&me, id, last, explicit);
    }
    pub fn remove(&mut self, id: usize) {
        self.leave(id, false);
        self.clients.remove(&id);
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
        }
    }
    pub fn expire(&mut self) {
        self.expire_at(Instant::now());
    }
    fn expire_at(&mut self, now: Instant) {
        let unconfirmed: Vec<_> = self
            .threads
            .iter()
            .filter_map(|(k, t)| {
                t.pending
                    .as_ref()
                    .is_some_and(|p| now.duration_since(p.since) >= Duration::from_secs(300))
                    .then_some(k.clone())
            })
            .collect();
        for key in unconfirmed {
            if let Some(mut t) = self.threads.remove(&key) {
                self.close(&mut t, "unconfirmed");
                self.threads.insert(key, t);
            }
        }
        let expired: Vec<_> = self
            .peers
            .iter()
            .filter_map(|(k, p)| {
                p.lost
                    .is_some_and(|t| now.duration_since(t) >= Duration::from_secs(300))
                    .then_some(k.clone())
            })
            .collect();
        for me in expired {
            self.peers.remove(&me);
            self.depart(&me, usize::MAX, true, true);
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
        hub.add(1, socket.try_clone()?);
        hub.input(1, &json!({"product":"dsh"}));
        let view = json!({"session":"a","service":"web","proof":"old","cwd":"/work"});
        let before = hub.join(1, &view);
        hub.remove(1);
        let lost = hub.peers[string(&before, "id")].lost.expect("disconnected");
        hub.expire_at(lost + Duration::from_secs(299));
        assert_eq!(hub.peers.len(), 1);
        hub.expire_at(lost + Duration::from_secs(300));
        hub.add(2, socket);
        hub.input(2, &json!({"product":"dsh"}));
        assert_ne!(hub.join(2, &view)["id"], before["id"]);
        Ok(())
    }
}
