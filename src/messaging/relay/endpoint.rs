use super::*;
use sha2::{Digest, Sha256};

#[derive(Default)]
pub(super) struct Endpoint {
    registration: String,
    leave_waiters: HashSet<usize>,
    name: String,
    epoch: String,
    pub(super) link: String,
    connection: Connection,
    pub(super) peers: Vec<Value>,
    commands: Vec<Value>,
    calls: HashMap<String, Call>,
    retiring: Vec<String>,
    draining: Option<Drain>,
    submissions: HashMap<String, Submission>,
    unconfirmed: HashMap<String, Vec<Submission>>,
    threads: HashMap<String, Mirror>,
    challenges: HashMap<(String, usize), Instant>,
    incoming: HashMap<String, Incoming>,
    pub(super) interrupted: HashSet<String>,
    pending_closes: HashSet<String>,
    sent_closes: Vec<String>,
}

#[derive(Default, PartialEq, Eq)]
enum Connection {
    #[default]
    Offline,
    Recovering,
    Online,
}

enum Drain {
    AwaitingSnapshot,
    AwaitingResponse,
}

struct Call {
    caller: Option<usize>,
    screen: Option<usize>,
    request: Value,
}

struct Submission {
    local: String,
    event: Value,
    recipient: Value,
}

impl Submission {
    fn closed_status(&self, reason: &str) -> Value {
        json!({"thread":self.event["thread"],"message":self.event["message"],"state":"closed",
            "reason":reason,"delivery":"unknown","next":null,"recorded":false,"activity_id":null})
    }
}

struct Incoming {
    thread: String,
    peer: String,
    screen: usize,
    handed: bool,
}

struct Mirror {
    local: String,
    remote: String,
    status: Value,
    archive: Option<Archive>,
    lost: Option<Instant>,
    closed_here: bool,
    evidence: Option<&'static str>,
}

#[test]
fn departing_early_replier_releases_body_while_another_screen_stays() -> anyhow::Result<()> {
    let mut hub = Hub::default();
    let mut router = Router::default();
    router.open("desk")?;
    let epoch = router.open("phone")?.to_owned();
    let (socket, _reader) = UnixStream::pair()?;
    let join = |hub: &mut Hub, id: usize| -> anyhow::Result<String> {
        hub.add(id, socket.try_clone()?);
        hub.input(id, &json!({"product":"dsh"}));
        Ok(string(&hub.join(id,&json!({"service":"web","session":"s","cwd":"/work","proof":id.to_string(),"binding":"signed"})),"id").into())
    };
    let peer = join(&mut hub, 1)?;
    let packet = hub.network(json!({"epoch":epoch,"id":"phone","name":"phone"}));
    router.exchange("phone", "phone", &packet)?;
    let sender = new_id();
    let mut desk = json!({"peers":[{"id":sender,"product":"dsh","cwd":"/desk","views":{"view":1}}],"commands":[]});
    let to = router.exchange("desk", "desk", &desk)?["peers"][0]["id"].clone();
    desk["commands"] = json!([{"screen":1,"peer":sender,"request":{"method":"send_message","params":{"to":to,"subject":"s","text":"first"}}}]);
    let response = router.exchange("desk", "desk", &desk)?;
    let accepted = response["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["data"]["status"] == "accepted")
        .unwrap();
    let key = string(&accepted["data"], "thread");
    let message = &accepted["data"]["message"];
    let events = router.exchange("phone", "phone", &packet)?;
    hub.network(events);
    hub.input(1, &json!({"method":"ready","params":{"message":message}}));
    let delivered = router.exchange("phone", "phone", &hub.network(json!({})))?;
    // Model an unavailable archive without touching the user's activity store.
    let status = delivered["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["sync"]["thread"] == key)
        .unwrap();
    hub.endpoint.threads.insert(
        key.into(),
        Mirror {
            local: peer.clone(),
            remote: sender,
            status: status["sync"].clone(),
            archive: None,
            lost: None,
            closed_here: false,
            evidence: None,
        },
    );
    assert_eq!(join(&mut hub, 2)?, peer);
    hub.input(2,&json!({"method":"reply","params":{"thread":key,"to_message":message,"kind":"answer","text":"early"}}));
    let queued = router.exchange("phone", "phone", &hub.network(json!({})))?;
    hub.network(queued);
    assert_eq!(hub.endpoint.submissions.len(), 1);
    hub.remove(2);
    let update = router.exchange("phone", "phone", &hub.network(json!({})))?;
    hub.network(update);
    hub.input(
        1,
        &json!({"method":"delivered","params":{"message":message}}),
    );
    let settled = router.exchange("phone", "phone", &hub.network(json!({})))?;
    hub.network(settled);
    assert_eq!(hub.endpoint.threads[key].status["delivery"], "delivered");
    assert!(hub.endpoint.calls.is_empty() && hub.endpoint.submissions.is_empty());
    Ok(())
}

#[test]
fn lost_thread_notifies_each_remaining_view_once() -> anyhow::Result<()> {
    use std::io::{BufRead, BufReader};
    let mut hub = Hub::default();
    let mut router = Router::default();
    let epoch = router.open("phone")?.to_owned();
    let hello = json!({"epoch":epoch,"id":"phone","name":"phone"});
    hub.network(hello.clone());
    let mut readers = vec![];
    let mut peer = String::new();
    for id in 1..=2 {
        let (socket, reader) = UnixStream::pair()?;
        readers.push(reader);
        hub.add(id, socket);
        hub.input(id, &json!({"product":"dsh"}));
        let joined=hub.join(id,&json!({"service":"web","session":"s","cwd":"/work","proof":id.to_string(),"binding":"signed"}));
        peer = string(&joined, "id").into();
    }
    hub.endpoint.threads.insert(
        "old".into(),
        Mirror {
            local: peer,
            remote: "desk:screen".into(),
            archive: None,
            lost: None,
            closed_here: false,
            evidence: None,
            status: json!({"thread":"old","message":"m","delivery":"delivered","state":"open"}),
        },
    );
    hub.network(json!({"offline":true,"id":"phone","name":"phone"}));
    let recovery = hub.network(hello);
    let response = router.exchange("phone", "phone", &recovery)?;
    hub.network(response.clone());
    hub.network(response);
    drop(hub);
    for reader in readers {
        let mut notices = vec![];
        for line in BufReader::new(reader).lines() {
            let item: Value = serde_json::from_str(&line?)?;
            if item["event"] == "notice" && item["state"] == "closed" {
                notices.push(item);
            }
        }
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0]["reason"], "disconnected");
        assert_eq!(notices[0]["delivery"], "delivered");
        assert_eq!(notices[0]["thread"], "old");
    }
    Ok(())
}

#[test]
fn lost_recovery_after_last_exit_releases_the_sender() -> anyhow::Result<()> {
    let mut hub = Hub::default();
    let (socket, _reader) = UnixStream::pair()?;
    hub.add(1, socket);
    hub.input(1, &json!({"product":"dsh"}));
    hub.join(
        1,
        &json!({"service":"web","session":"s","cwd":"/work","proof":"view","binding":"signed"}),
    );
    let offline = json!({"offline":true,"id":"phone","name":"phone"});
    let mut router = Router::default();
    router.open("desk")?;
    let hello = json!({"epoch":router.open("phone")?,"id":"phone","name":"phone"});
    router.exchange("desk","desk",&json!({"peers":[{"id":new_id(),"product":"dsh","cwd":"/desk","views":{"view":1}}],"commands":[]}))?;
    let peers = router.exchange("phone", "phone", &hub.network(hello.clone()))?;
    let to = peers["peers"][0]["id"].clone();
    hub.network(peers);
    hub.input(
        1,
        &json!({"method":"send_message","params":{"to":to,"subject":"s","text":"pending"}}),
    );
    router.exchange("phone", "phone", &hub.network(json!({})))?;
    router.disconnect("phone", false);
    hub.network(offline.clone());
    router.open("phone")?;
    let recovery = hub.network(hello);
    router.exchange("phone", "phone", &recovery)?;
    hub.remove(1);
    assert!(!hub.empty());
    assert_eq!(hub.endpoint.unconfirmed.len(), 1);
    router.disconnect("phone", false);
    hub.network(offline);
    assert!(hub.empty());
    assert!(hub.endpoint.unconfirmed.is_empty());
    Ok(())
}

#[test]
fn offline_close_only_goes_to_original_hub_and_registration() {
    for (id, epoch, same) in [("a", "one", true), ("a", "two", false), ("b", "one", false)] {
        let mut hub = Hub::default();
        hub.network(json!({"epoch":"one","id":"a","name":"desk"}));
        hub.endpoint.threads.insert(
            "old".into(),
            Mirror {
                local: "p".into(),
                remote: "other".into(),
                status: json!({"state":"closed"}),
                archive: None,
                lost: None,
                closed_here: true,
                evidence: None,
            },
        );
        let packet = hub.network(json!({"epoch":epoch,"id":id,"name":"desk"}));
        assert_eq!(
            packet["closed"],
            if same { json!(["old"]) } else { json!([]) }
        );
        let next = hub.network(json!({"peers":[],"events":[]}));
        assert_eq!(next["closed"], json!([]));
    }
}
impl Mirror {
    fn earlier_receipt<'a>(
        &self,
        receipt: &'a Value,
        status: &Value,
        confirmed: bool,
    ) -> Option<&'a str> {
        let id = receipt.as_str()?;
        if self.status["message"] != id || status["message"] == id {
            return None;
        }
        let provisional = self.lost.is_some()
            && self.status["delivery"] == "unknown"
            && status["state"] == "closed";
        (confirmed || provisional).then_some(id)
    }

    fn notice(&mut self) -> (String, Value) {
        let mut notice = super::lifecycle::notice(self.status.clone());
        self.annotate(&mut notice);
        (self.local.clone(), notice)
    }

    fn synchronize(&mut self, status: Value, closing: bool, earlier: Option<&str>) -> bool {
        self.closed_here |= closing;
        let previous = self.lost.map(|_| {
            (
                self.status["delivery"].clone(),
                self.status["state"].clone(),
            )
        });
        self.update(status, earlier);
        self.lost = None;
        previous.is_some_and(|(delivery, state)| {
            delivery != self.status["delivery"] || state != self.status["state"]
        })
    }

    fn annotate(&mut self, data: &mut Value) {
        if self.archive.as_ref().is_some_and(Archive::removed) {
            self.archive = None;
        }
        data["recorded"] = json!(self.archive.as_ref().is_some_and(Archive::complete));
        if data.get("state").is_some() {
            data["activity_id"] = json!(self.archive.as_ref().map(Archive::id));
        }
    }

    fn update(&mut self, mut status: Value, earlier: Option<&str>) {
        // Only the same Hub can resolve a provisional unknown. It must have
        // settled this exact input before detecting the lost connection.
        let resolved = self.lost.is_some()
            && self.status["delivery"] == "unknown"
            && self.status["message"] == status["message"]
            && ((status["state"] == "closed" && status["delivery"] == "undelivered")
                || (matches!(string(&status, "state"), "closed" | "disconnected")
                    && status["delivery"] == "delivered"));
        if self.closed_here {
            // A close fixes the turn, but the Hub still owns the outcome of
            // an accepted input whose acknowledgement was lost.
            if (self.status["message"] != status["message"] && earlier.is_none())
                || status["delivery"] == "pending"
            {
                return;
            }
            status["state"] = json!("closed");
            status["next"] = Value::Null;
            status["reason"] = json!("closed_by_user");
        } else if self.status["state"] == "closed" && !resolved && earlier.is_none() {
            return;
        }
        if self.status["message"] != status["message"] {
            self.evidence = None;
        } else if let Some(delivery) = self.evidence
            && status["delivery"] == "unknown"
        {
            status["delivery"] = json!(delivery);
        }
        if self.status == status {
            return;
        }
        // The Hub may already be reporting an unseen reply. Only settle
        // the local submission proven by this registration's receipt.
        let (message, delivery) = earlier.map_or(
            (string(&status, "message"), string(&status, "delivery")),
            |id| (id, "delivered"),
        );
        if let Some(archive) = &mut self.archive
            && status["delivery"] != "pending"
            && archive
                .update_message(string(&status, "state"), delivery, Some(message))
                .is_err()
        {
            self.archive = None;
        }
        self.status = status;
    }

    fn stop(&mut self, reason: &str, closed: bool) {
        let mut status = self.status.clone();
        if status["delivery"] == "pending" {
            status["delivery"] = json!(self.evidence.unwrap_or("unknown"));
        }
        status["state"] = json!(if closed { "closed" } else { "disconnected" });
        status["reason"] = json!(reason);
        if closed {
            status["next"] = Value::Null;
        }
        self.update(status, None);
        self.closed_here = closed;
    }
}

impl Endpoint {
    pub(super) fn configured(&self) -> bool {
        !self.registration.is_empty()
    }
    pub(super) fn tracked<'a>(&'a self, peer: &'a str) -> impl Iterator<Item = (&'a String, bool)> {
        self.threads
            .iter()
            .filter(move |(_, t)| t.local == peer && t.status["state"] != "closed")
            .map(|(key, t)| (key, t.status["state"] == "disconnected"))
    }

    pub(super) fn online(&self) -> bool {
        self.connection == Connection::Online
    }

    fn unconfirmed_control(
        &mut self,
        local: &str,
        key: &str,
        method: &str,
        args: &Value,
    ) -> Option<Value> {
        let proposal = self
            .unconfirmed
            .get(key)?
            .iter()
            .find(|s| s.local == local && s.event["kind"] == "proposal")?;
        if method == "thread_control" && args["action"] == "close" {
            self.pending_closes.insert(key.into());
        } else if method != "thread_status" || !self.pending_closes.contains(key) {
            return Some(error("unavailable"));
        }
        Some(proposal.closed_status("closed_by_user"))
    }

    pub(super) fn retire(&mut self, local: &str) {
        self.incoming.retain(|_, input| input.peer != local);
        if self.connection != Connection::Recovering {
            self.unconfirmed
                .retain(|_, group| !group.iter().any(|s| s.local == local));
        }
        self.threads.retain(|key, t| {
            if t.local != local
                || t.status["state"] != "closed"
                || self.unconfirmed.contains_key(key)
            {
                return true;
            }
            if t.closed_here {
                self.pending_closes.insert(key.clone());
            }
            false
        });
    }

    pub(super) fn finish(&mut self) {
        if self.connection != Connection::Offline {
            // Both a normal response and a recovery response can confirm an
            // input before the next snapshot removes the departed views.
            self.draining = Some(Drain::AwaitingSnapshot);
            return;
        }
        if self.draining.is_some() {
            return;
        }
        self.submissions.clear();
        self.unconfirmed.clear();
        for (key, mut t) in self.threads.drain() {
            if t.status["state"] != "closed" {
                t.stop("disconnected", true);
            } else if t.closed_here {
                self.pending_closes.insert(key);
            }
        }
        self.incoming.clear();
    }

    fn acknowledge_closes(&mut self) {
        for key in self.sent_closes.drain(..) {
            self.pending_closes.remove(&key);
            if let Some(t) = self.threads.get_mut(&key) {
                t.closed_here = false;
                t.lost = None;
            }
        }
    }

    fn finish_departed(&mut self, peers: &HashMap<String, Peer>) {
        if !matches!(self.draining, Some(Drain::AwaitingResponse)) {
            return;
        }
        self.draining = None;
        self.incoming
            .retain(|_, input| peers.contains_key(&input.peer));
        self.unconfirmed
            .retain(|_, group| group.iter().all(|s| peers.contains_key(&s.local)));
        self.threads.retain(|_, t| {
            if peers.contains_key(&t.local) {
                return true;
            }
            if t.status["state"] != "closed" {
                t.stop("disconnected", true);
            }
            false
        });
    }

    fn translate(&self, data: &mut Value) {
        if let Some((reg, local)) = string(data, "next").split_once(':')
            && reg == self.registration
        {
            data["next"] = json!(local);
        }
    }
    pub(super) fn local(&self, public: &Value) -> Value {
        let mut item = public.clone();
        if !self.name.is_empty() {
            item["machine"] = json!(self.name);
        }
        item
    }

    fn record(&mut self, event: &Value, local: &str, mains: [&Value; 2]) {
        let key = string(event, "thread");
        let status = json!({"thread":key,"state":"open","message":event["message"],"delivery":"pending","next":event["from"],"reason":""});
        if event["kind"] == "proposal" {
            self.threads.entry(key.into()).or_insert_with(|| Mirror {
                local: local.into(),
                remote: string(mains[1], "id").into(),
                status,
                archive: Archive::create(event, mains).ok(),
                lost: None,
                closed_here: false,
                evidence: None,
            });
        } else if let Some(t) = self.threads.get_mut(key) {
            t.evidence = None;
            t.status = status;
            if let Some(a) = &mut t.archive
                && a.append(event).is_err()
            {
                t.archive = None;
            }
        }
    }

    fn remember(&mut self, command: &Value, public: &Value) {
        let request = &command["request"];
        let params = &request["params"];
        let (thread, recipient, kind) = match string(request, "method") {
            "send_message" => {
                let Some(peer) = self.peers.iter().find(|p| p["id"] == params["to"]) else {
                    return;
                };
                (
                    submission_id(&self.registration, request, "thread"),
                    peer.clone(),
                    "proposal",
                )
            }
            "reply" => {
                let key = string(params, "thread");
                let Some(t) = self.threads.get(key) else {
                    return;
                };
                (key.into(), json!({"id":t.remote}), string(params, "kind"))
            }
            _ => return,
        };
        let local = string(command, "peer");
        let mut sender = self.local(public);
        sender["id"] = json!(format!("{}:{local}", self.registration));
        let event = json!({"thread":thread,"message":submission_id(&self.registration,request,"message"),
            "sender":sender,"from":sender["id"],"to":recipient["id"],"kind":kind,"subject":params["subject"],"text":params["text"]});
        self.submissions.insert(
            string(request, "tag").into(),
            Submission {
                local: local.into(),
                event,
                recipient,
            },
        );
    }

    fn record_submission(&mut self, submission: &Submission) {
        let event = &submission.event;
        self.record(
            event,
            &submission.local,
            [&event["sender"], &submission.recipient],
        );
    }

    fn lost_call(&mut self, tag: &str) -> Value {
        let Some(submission) = self.submissions.remove(tag) else {
            return error("disconnected");
        };
        // A missing response is also possible for an out-of-turn request.
        // Keep the candidate only in memory until the Hub identifies it.
        let event = &submission.event;
        let result = json!({"thread":event["thread"],"message":event["message"],
            "delivery":"unknown","reason":"unconfirmed","recorded":false});
        self.unconfirmed
            .entry(string(event, "thread").into())
            .or_default()
            .push(submission);
        result
    }
}

impl Hub {
    pub(super) fn wait_for_leave(&mut self, id: usize, registration: &str) {
        if self.endpoint.registration == registration {
            self.endpoint.leave_waiters.insert(id);
        } else {
            self.send(id, json!({"ok":true}), &Value::Null);
        }
    }
    pub(super) fn draining(&self) -> bool {
        self.endpoint.draining.is_some()
    }
    pub(super) fn detach_calls(&mut self, id: usize) {
        self.endpoint.leave_waiters.remove(&id);
        let net = &mut self.endpoint;
        let mut failed = vec![];
        for call in net.calls.values_mut() {
            if call.caller == Some(id) {
                call.caller = None;
            }
            if call.screen == Some(id) {
                call.screen = None;
            }
        }
        net.commands.retain(|cmd| {
            if product_decision(&cmd["request"]) {
                return true;
            }
            let tag = string(&cmd["request"], "tag");
            if net
                .calls
                .get(tag)
                .is_some_and(|c| c.caller.is_none() || c.screen.is_none())
            {
                if let Some(Call {
                    caller: Some(caller),
                    request,
                    ..
                }) = net.calls.remove(tag)
                {
                    failed.push((caller, request));
                }
                net.submissions.remove(tag);
                return false;
            }
            true
        });
        for (caller, request) in failed {
            self.send(caller, error("disconnected"), &request);
        }
    }

    pub(super) fn remote_request(&mut self, id: usize, r: &Value) -> bool {
        let c = &self.clients[&id];
        let me = &c.peer;
        let method = string(r, "method");
        let args = &r["params"];
        let key = string(args, "thread");
        let message = string(args, "message");
        let codex = self.confirms_together(me);
        let tool = TOOLS
            .iter()
            .any(|t| t["name"] == method && crate::tools::valid(args, &t["inputSchema"]));
        let net = &mut self.endpoint;
        let screen = if c.caller {
            self.peers[me].screen()
        } else {
            Some(id)
        };
        let Some(screen) = screen else { return false };
        if tool && method == "send_message" && string(args, "to").contains(':') {
            if !net.peers.iter().any(|p| p["id"] == args["to"]) {
                self.send(id, error("unavailable"), r);
                return true;
            }
        } else if tool && matches!(method, "thread_control" | "thread_status" | "reply") {
            let Some(t) = net.threads.get_mut(key).filter(|t| t.local == *me) else {
                let Some(result) = net.unconfirmed_control(me, key, method, args) else {
                    return false;
                };
                self.send(id, result, r);
                return true;
            };
            if net.connection != Connection::Online
                || (t.status["state"] == "closed"
                    && (method != "thread_status" || t.lost.is_none() || t.closed_here))
            {
                let result = if method == "thread_status"
                    || (method == "thread_control"
                        && args["action"] == "close"
                        && (t.status["state"] != "closed" || (t.lost.is_some() && !t.closed_here)))
                {
                    if method == "thread_control" {
                        t.stop("closed_by_user", true);
                        net.pending_closes.insert(key.into());
                    }
                    let mut data = t.status.clone();
                    t.annotate(&mut data);
                    data
                } else {
                    error("unavailable")
                };
                self.send(id, result, r);
                return true;
            }
        } else if !c.caller
            && matches!(
                method,
                "prepare" | "ready" | "reject" | "unknown" | "delivered"
            )
            && let Some(incoming) = net.incoming.get(message)
            && incoming.peer == *me
            && (incoming.screen == id || (codex && method == "delivered" && incoming.handed))
        {
            if let Some(t) = net.threads.get_mut(&incoming.thread)
                && t.status["message"] == message
            {
                if method == "delivered" && incoming.handed {
                    t.evidence = Some("delivered");
                }
                if method == "reject" {
                    t.evidence = Some("undelivered");
                }
            }
            if matches!(method, "reject" | "unknown" | "delivered") {
                net.incoming.remove(message);
            }
        } else if c.caller
            || !(method == "verified"
                && net
                    .challenges
                    .remove(&(string(args, "challenge").into(), id))
                    .is_some()
                || method == "continued" && net.threads.contains_key(key))
        {
            return false;
        }
        if !net.online() {
            return false;
        }
        let mut request = r.clone();
        if tool || r.get("tag").is_some() {
            let tag = new_id();
            net.calls.insert(
                tag.clone(),
                Call {
                    caller: Some(id),
                    screen: Some(screen),
                    request: json!({"tag":r["tag"]}),
                },
            );
            request["tag"] = json!(tag);
        }
        let command = json!({"peer":me,"screen":screen,"request":request});
        net.remember(&command, &self.peers[me].public);
        net.commands.push(command);
        true
    }

    fn notify_views(&mut self, local: &str, notice: &Value) {
        for id in self.views(local) {
            self.send(id, notice.clone(), &Value::Null);
        }
    }

    fn network_event(&mut self, mut item: Value) {
        if let Some(key) = item["lost"].as_str() {
            let group = self.endpoint.unconfirmed.remove(key);
            if let Some(t) = self.endpoint.threads.get_mut(key) {
                t.lost = None;
                if t.status["state"] != "closed" {
                    t.stop("disconnected", true);
                    t.closed_here = false;
                    let (local, notice) = t.notice();
                    self.notify_views(&local, &notice);
                }
            } else if let Some(proposal) =
                group.and_then(|items| items.into_iter().find(|s| s.event["kind"] == "proposal"))
            {
                let reason = if self.endpoint.pending_closes.contains(key) {
                    "closed_by_user"
                } else {
                    "unconfirmed"
                };
                let notice = super::lifecycle::notice(proposal.closed_status(reason));
                self.notify_views(&proposal.local, &notice);
            }
            return;
        }
        if item["sync"].is_object() {
            self.endpoint.translate(&mut item["sync"]);
            let status = item["sync"].take();
            if status["delivery"] != "pending" {
                self.endpoint.incoming.remove(string(&status, "message"));
            }
            let key = string(&status, "thread").to_owned();
            let mut confirmed = false;
            if let Some(group) = self.endpoint.unconfirmed.remove(&key)
                && let Some(accepted) = group.into_iter().find(|s| {
                    s.event["message"] == status["message"] || s.event["message"] == item["receipt"]
                })
            {
                self.endpoint.record_submission(&accepted);
                confirmed = true;
            }
            if let Some(t) = self.endpoint.threads.get_mut(&key) {
                let earlier = t.earlier_receipt(&item["receipt"], &status, confirmed);
                let corrected =
                    t.synchronize(status, self.endpoint.pending_closes.contains(&key), earlier);
                if t.status["state"] == "closed" && !self.peers.contains_key(&t.local) {
                    self.endpoint.threads.remove(&key);
                } else if confirmed || corrected || earlier.is_some() {
                    let (local, mut notice) = t.notice();
                    if let Some(message) = earlier {
                        notice["message"] = json!(message);
                        notice["delivery"] = json!("delivered");
                    }
                    self.notify_views(&local, &notice);
                }
            }
            return;
        }
        let mut data = item["data"].take();
        self.endpoint.translate(&mut data);
        let key = string(&data, "thread").to_owned();
        let mut screen = item["screen"].as_u64().map(|s| s as usize);
        let peer = string(&item, "peer")
            .split_once(':')
            .map_or("", |(_, local)| local);
        let tag = string(&data, "tag");
        if let Some(submission) = self.endpoint.submissions.remove(tag)
            && data["status"] == "accepted"
        {
            self.endpoint.record_submission(&submission);
        }
        if let Some(Call {
            caller: Some(caller),
            request,
            ..
        }) = self.endpoint.calls.remove(tag)
        {
            screen = Some(caller);
            data["tag"] = request["tag"].clone();
        } else if !tag.is_empty()
            || screen.is_none_or(|s| self.clients.get(&s).is_none_or(|c| c.peer != peer))
        {
            return;
        }
        let Some(id) = screen else { return };
        match string(&data, "event") {
            "offer" => {
                self.endpoint.incoming.insert(
                    string(&data, "message").into(),
                    Incoming {
                        thread: key.clone(),
                        peer: peer.into(),
                        screen: id,
                        handed: false,
                    },
                );
            }
            "verify" => {
                self.endpoint
                    .challenges
                    .insert((string(&data, "challenge").into(), id), Instant::now());
            }
            "deliver" => {
                if let Some(incoming) = self.endpoint.incoming.get_mut(string(&data, "message")) {
                    incoming.handed = true;
                }
                let Some(p) = self.peers.get(peer) else {
                    return;
                };
                let mut recipient = self.endpoint.local(&p.public);
                recipient["id"] = data["to"].clone();
                self.endpoint
                    .record(&data, peer, [&recipient, &data["sender"]]);
            }
            _ => {}
        }
        if data["to"].is_string() {
            data["to"] = json!(peer);
        }
        if let Some(t) = self.endpoint.threads.get_mut(&key) {
            if t.closed_here && data["event"].is_string() {
                return;
            }
            if data.get("recorded").is_some() {
                if data["delivery"] == "unknown"
                    && data["message"] == t.status["message"]
                    && let Some(known) = t.evidence
                {
                    data["delivery"] = json!(known);
                }
                t.annotate(&mut data);
            }
        }
        self.send(id, data, &Value::Null);
    }

    pub(in crate::messaging) fn interrupt(&mut self, permanent: bool) {
        self.endpoint.draining = None;
        self.endpoint.connection = Connection::Offline;
        self.endpoint.link.clear();
        self.endpoint.interrupted.clear();
        for unsent in self.endpoint.commands.drain(..) {
            self.endpoint
                .submissions
                .remove(string(&unsent["request"], "tag"));
        }
        self.endpoint.peers.clear();
        for (message, incoming) in self.endpoint.incoming.drain() {
            if !incoming.handed
                && let Some(t) = self.endpoint.threads.get_mut(&incoming.thread)
                && t.status["message"] == message
                && t.status["delivery"] == "pending"
            {
                t.evidence = Some("undelivered");
            }
        }
        self.endpoint.challenges.clear();
        for (tag, call) in std::mem::take(&mut self.endpoint.calls) {
            let result = self.endpoint.lost_call(&tag);
            if let Some(id) = call.caller {
                self.send(id, result, &call.request);
            }
        }
        self.endpoint.retiring.clear();
        self.endpoint.submissions.clear();
        self.endpoint.unconfirmed.retain(|_, group| {
            !permanent && group.iter().all(|s| self.peers.contains_key(&s.local))
        });
        let mut notices = vec![];
        for t in self.endpoint.threads.values_mut() {
            if t.status["state"] == "closed" {
                continue;
            }
            let expired = t
                .lost
                .is_some_and(|at| at.elapsed() >= Duration::from_secs(300));
            let close = permanent
                || expired
                || (t.status["delivery"] == "pending" && t.evidence != Some("delivered"))
                || !self.peers.contains_key(&t.local);
            if close || t.lost.is_none() {
                t.lost = Some(Instant::now());
                let pending = t.status["delivery"] == "pending";
                t.stop("disconnected", close);
                if pending && !permanent && t.status["delivery"] == "unknown" {
                    t.closed_here = false;
                }
                notices.push(t.notice());
            }
        }
        self.endpoint.threads.retain(|key, t| {
            if self.peers.contains_key(&t.local) {
                return true;
            }
            if t.closed_here {
                self.endpoint.pending_closes.insert(key.clone());
            }
            false
        });
        for (peer, notice) in notices {
            for id in self.views(&peer) {
                self.send(id, notice.clone(), &Value::Null);
            }
        }
    }

    pub(in crate::messaging) fn network(&mut self, mut reply: Value) -> Value {
        self.endpoint.challenges.retain(|(_, screen), issued| {
            self.clients.contains_key(screen) && issued.elapsed() < super::expiry::VERIFY_TIMEOUT
        });
        let reconnect = reply["epoch"].is_string();
        if reply["unreadable"] == true {
            self.interrupt(reply["revoked"] == true);
            return Value::Null;
        }
        if reconnect || reply["offline"] == true {
            let changed = self.endpoint.registration != string(&reply, "id")
                || (reconnect && self.endpoint.epoch != string(&reply, "epoch"));
            if changed || !reconnect {
                self.interrupt(changed || reply["revoked"] == true);
            }
            if changed {
                if self.endpoint.registration != string(&reply, "id") {
                    for id in std::mem::take(&mut self.endpoint.leave_waiters) {
                        self.send(id, json!({"ok":true}), &Value::Null);
                    }
                }
                self.endpoint.pending_closes.clear();
                self.endpoint.sent_closes.clear();
                for t in self.endpoint.threads.values_mut() {
                    t.closed_here = false;
                    t.lost = None;
                }
            }
            self.endpoint.registration = string(&reply, "id").into();
            self.endpoint.name = string(&reply, "name").into();
            if !reconnect {
                return Value::Null;
            }
            self.endpoint.epoch = string(&reply, "epoch").into();
            self.endpoint.link = string(&reply, "link").into();
        } else {
            self.endpoint.peers = reply["peers"]
                .take()
                .as_array()
                .cloned()
                .unwrap_or_default();
            if let Value::Array(events) = reply["events"].take() {
                for event in events {
                    self.network_event(event);
                }
            }
            // Settlement and close acknowledgement can share a response.
            // Keep the provisional delivery until its correction is announced.
            self.endpoint.acknowledge_closes();
            // Until the Hub has processed the removal, even a queued reply
            // may still be accepted through the old screen.
            for tag in std::mem::take(&mut self.endpoint.retiring) {
                self.endpoint.submissions.remove(&tag);
                if let Some(Call {
                    caller: Some(caller),
                    request,
                    ..
                }) = self.endpoint.calls.remove(&tag)
                {
                    self.send(caller, error("disconnected"), &request);
                }
            }
            self.endpoint.finish_departed(&self.peers);
        }
        let mut recover = vec![];
        if reconnect {
            recover.extend(self.endpoint.unconfirmed.keys());
            for (key, t) in &self.endpoint.threads {
                if t.closed_here {
                    self.endpoint.pending_closes.insert(key.clone());
                }
                if !self.endpoint.unconfirmed.contains_key(key)
                    && (!t.closed_here || t.status["delivery"] == "unknown")
                    && (t.status["state"] != "closed" || t.lost.is_some())
                {
                    recover.push(key);
                }
            }
        }
        self.endpoint.sent_closes = self.endpoint.pending_closes.iter().cloned().collect();
        if !recover.is_empty() {
            // Leave the old views disconnected until local closes made while
            // waiting for this response can travel with the first snapshot.
            self.endpoint.connection = Connection::Recovering;
            return json!({"recover":recover,"closed":self.endpoint.sent_closes});
        }
        self.endpoint.connection = Connection::Online;
        if self.endpoint.draining.is_some() {
            self.endpoint.draining = Some(Drain::AwaitingResponse);
        }
        self.endpoint.retiring = self
            .endpoint
            .calls
            .iter()
            .filter(|(_, call)| call.screen.is_none())
            .map(|(tag, _)| tag.clone())
            .collect();
        let peers: Vec<_> = self
            .peers
            .values()
            .map(|p| {
                let mut public = if p.undo || p.screen().is_none() {
                    json!({"id":p.public["id"],"hidden":true})
                } else {
                    p.public.clone()
                };
                let mut views = json!({});
                for (proof, view) in &p.views {
                    let hash = openssl::base64::encode_block(&Sha256::digest(proof.as_bytes()));
                    views[hash] = match view {
                        View::Connected(id) => json!(id),
                        View::Disconnected(_) => Value::Null,
                    };
                }
                public["views"] = views;
                public
            })
            .collect();
        let interrupted: Vec<_> = self
            .endpoint
            .interrupted
            .drain()
            .filter(|key| self.peers.get(key).and_then(Peer::screen).is_some())
            .collect();
        let commands = std::mem::take(&mut self.endpoint.commands);
        json!({"peers":peers,"commands":commands,"closed":self.endpoint.sent_closes,"recover":recover,
            "interrupted":interrupted})
    }
}
