mod wire;

use super::{Value, json, relay::Router};
use crate::storage;
use anyhow::{Context, Result, ensure};
use clap::Subcommand;

#[test]
fn incomplete_handshakes_have_a_shared_limit_and_release_capacity() {
    let slots = Arc::new(Admission::default());
    let ip = |n| IpAddr::from([127, 0, 0, n]);
    let first = slots.admit(ip(1)).unwrap();
    let mut held = Vec::new();
    for n in 1..=8 {
        for _ in usize::from(n == 1)..4 {
            held.push(slots.admit(ip(n)).unwrap());
        }
        assert!(slots.admit(ip(n)).is_none());
    }
    assert!(slots.admit(ip(9)).is_none());
    drop(first);
    assert!(slots.admit(ip(1)).is_some());
}

#[test]
fn partial_auth_reads_cannot_extend_accept_deadline() -> Result<()> {
    use std::io::Read;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let mut client = TcpStream::connect(listener.local_addr()?)?;
    let mut server = wire::Accepted::new(
        listener.accept()?.0,
        Instant::now() + Duration::from_millis(100),
    );
    client.write_all(b"ab")?;
    server.read_exact(&mut [0])?;
    thread::sleep(Duration::from_millis(110));
    assert_eq!(
        server.read(&mut [0]).unwrap_err().kind(),
        io::ErrorKind::TimedOut
    );
    Ok(())
}

#[test]
fn temporary_accept_failures_do_not_stop_the_listener() {
    for code in [nix::libc::EMFILE, nix::libc::ECONNABORTED, nix::libc::EINTR] {
        assert!(retry_accept(&io::Error::from_raw_os_error(code)));
    }
    assert!(!retry_accept(&io::Error::from_raw_os_error(
        nix::libc::EBADF
    )));
}
use std::{
    fs::{self, File},
    io::{self, IsTerminal, Write},
    net::{IpAddr, SocketAddr, TcpListener, TcpStream},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Subcommand)]
pub enum HubCommand {
    Start {
        #[arg(long)]
        listen: SocketAddr,
        #[arg(long)]
        name: String,
    },
    Invite {
        name: String,
    },
    Revoke {
        name: String,
    },
}

#[derive(Subcommand, Clone, Copy)]
pub enum NodeCommand {
    Join,
    Status,
    Leave,
}

fn string<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

fn token() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

fn path() -> Result<PathBuf> {
    Ok(storage::config()?.join(crate::NAME).join("network"))
}

fn private(m: &fs::Metadata) -> Result<()> {
    ensure!(
        m.uid() == nix::unistd::Uid::effective().as_raw() && m.mode() & 0o077 == 0,
        "Private network settings required"
    );
    Ok(())
}

fn lock() -> Result<File> {
    let dir = path()?;
    let lock = storage::lock_settings_dir(&dir)?;
    ensure!(dir.symlink_metadata()?.is_dir());
    private(&lock.metadata()?)?;
    Ok(lock)
}

fn valid_token(value: &Value) -> bool {
    value.as_str().is_some_and(|s| {
        s.len() == 32
            && uuid::Uuid::parse_str(s).is_ok_and(|id| {
                id.get_version_num() == 4
                    && id.get_variant() == uuid::Variant::RFC4122
                    && id.simple().to_string() == s
            })
    })
}
fn valid_registration(value: &Value) -> bool {
    valid_token(&value["auth"]) && valid_token(&value["id"])
}
fn valid_member(value: &Value) -> bool {
    if value.get("secret").is_some() || value.get("expires").is_some() {
        valid_token(&value["secret"])
            && value["expires"].is_u64()
            && value.get("auth").is_none()
            && value.get("id").is_none()
    } else {
        valid_registration(value)
    }
}
fn load(role: &str) -> Result<Option<Value>> {
    let dir = path()?;
    let file = dir.join(role);
    let file_meta = match file.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        meta => meta?,
    };
    let m = dir.symlink_metadata()?;
    ensure!(m.is_dir());
    private(&m)?;
    ensure!(file_meta.is_file(), "Regular network settings required");
    private(&file_meta)?;
    let config: Value = serde_json::from_slice(&fs::read(file)?)?;
    ensure!(
        valid_registration(&config)
            && ["address", "name", "pin"]
                .iter()
                .all(|k| !string(&config, k).is_empty())
    );
    if role == HUB {
        let members = config["members"].as_object().context("Invalid registry")?;
        ensure!(members.values().all(valid_member));
    }
    Ok(Some(config))
}

fn save(role: &str, value: &Value) -> Result<()> {
    Ok(storage::replace_private(
        &path()?.join(role),
        &value.to_string(),
    )?)
}

const HUB: &str = "hub.json";
const NODE: &str = "node.json";

fn install_node(
    dir: &Path,
    node: &Value,
    write: impl FnOnce(&Path, &str) -> io::Result<()>,
) -> io::Result<()> {
    // A failed directory sync can leave the new file visible. The relay only
    // opens NODE, so publish that name after all fallible persistence steps.
    let pending = dir.join("node.pending");
    write(&pending, &node.to_string())?;
    fs::rename(pending, dir.join(NODE))
}

#[test]
fn failed_directory_sync_never_activates_a_registration_even_without_cleanup() -> Result<()> {
    let dir = tempfile::tempdir_in(".")?;
    let result = install_node(dir.path(), &json!({"name":"phone"}), |path, data| {
        // EIO after placement (e.g. delayed writeback on a failing disk).
        storage::replace_private(path, data)?;
        Err(io::Error::from_raw_os_error(nix::libc::EIO))
    });
    assert!(result.is_err());
    assert!(!dir.path().join(NODE).exists());
    Ok(())
}

fn registry() -> Result<Value> {
    load(HUB)?.context("Hub not configured")
}

fn valid(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || "-_.".contains(c))
}

fn consent(address: SocketAddr, name: &str) -> Result<()> {
    ensure!(
        valid(name) && !address.ip().is_unspecified() && address.port() != 0,
        "Invalid machine name or address"
    );
    eprintln!(
        "Hub: {address}\nMachine: {name}\n\
         All registered machines can see the titles and absolute paths of all current and future conversations that can receive messages.\n\
         The Hub can read the subjects and contents of messages it relays.\n\
         Do you agree? [yes/no]"
    );
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    ensure!(answer.trim() == "yes", "Consent required");
    Ok(())
}

fn invitation() -> Result<Value> {
    use nix::sys::termios::{LocalFlags, SetArg, tcgetattr, tcsetattr};
    let input = io::stdin();
    let original = input.is_terminal().then(|| tcgetattr(&input)).transpose()?;
    if let Some(mut mode) = original.clone() {
        mode.local_flags
            .remove(LocalFlags::ECHO | LocalFlags::ECHONL);
        tcsetattr(&input, SetArg::TCSANOW, &mode)?;
    }
    eprint!("Invitation: ");
    let mut line = String::new();
    let result = input.read_line(&mut line);
    if let Some(mode) = original {
        tcsetattr(&input, SetArg::TCSANOW, &mode)?;
    }
    eprintln!();
    result?;
    let bytes = openssl::base64::decode_block(line.trim())?;
    Ok(serde_json::from_slice(&bytes)?)
}

fn join() -> Result<()> {
    ensure!(
        load(HUB)?.is_none() && load(NODE)?.is_none(),
        "Already configured"
    );
    let invite = invitation().map_err(|_| anyhow::anyhow!("Invalid invitation"))?;
    let name = string(&invite, "name");
    let address = string(&invite, "address").parse()?;
    consent(address, name)?;
    let _guard = lock()?;
    ensure!(
        load(HUB)?.is_none() && load(NODE)?.is_none(),
        "Already configured"
    );
    let mut socket = wire::connect(&invite)
        .map_err(|_| anyhow::anyhow!("Hub unavailable or certificate mismatch"))?;
    let mut register = || -> Result<()> {
        wire::write(
            &mut socket,
            &json!({"op":"join","name":name,"secret":invite["secret"]}),
        )?;
        let registration = wire::read(&mut socket, 4096)?;
        ensure!(valid_registration(&registration));
        let node = json!({"address":address.to_string(),"pin":invite["pin"],"name":name,
            "auth":registration["auth"],"id":registration["id"]});
        install_node(&path()?, &node, storage::replace_private)?;
        Ok(())
    };
    register().map_err(|_| {
        anyhow::anyhow!(
            "Could not confirm registration. Run `agentic-connector hub revoke {name}` on the Hub, then issue a new invitation."
        )
    })?;
    println!("Registered: {name}");
    Ok(())
}

fn status(config: &Value) -> Result<Value> {
    let relay = super::transport::admin("network", "")?;
    let mut socket = wire::connect(config)?;
    // With no running relay, test admission on this connection. Otherwise
    // verify the relay's actual session, including exclusive use of its slot.
    let op = if relay.get("link").is_some() {
        "status"
    } else {
        "connect"
    };
    wire::write(
        &mut socket,
        &json!({"op":op,"link":relay["link"],"name":config["name"],"auth":config["auth"]}),
    )?;
    let response = wire::read(&mut socket, 4096)?;
    if response["epoch"].is_string() {
        return Ok(json!({"state":"connected"}));
    }
    Ok(response)
}

pub fn node(action: NodeCommand) -> Result<()> {
    match action {
        NodeCommand::Join => join()?,
        NodeCommand::Leave => {
            let node = {
                let _guard = lock()?;
                let node = load(NODE)?.context("No node registration")?;
                fs::remove_file(path()?.join(NODE))?;
                node
            };
            super::transport::admin("network_leave", string(&node, "id"))?;
        }
        NodeCommand::Status => {
            let Ok(config) = settings() else {
                println!("Hub: disconnected");
                return Ok(());
            };
            if let Some(c) = config {
                let reply = status(&c).unwrap_or_else(|_| json!({"state":"disconnected"}));
                println!(
                    "Hub: {} {}\nMachine: {}",
                    string(&c, "address"),
                    string(&reply, "state"),
                    string(&c, "name")
                );
            } else if super::transport::admin("network", "")?["configured"] == true {
                println!("Hub: disconnected");
            } else {
                println!("Hub: unconfigured");
            }
        }
    }
    Ok(())
}

fn setup(address: SocketAddr, name: &str) -> Result<(Value, TcpListener)> {
    ensure!(load(NODE)?.is_none(), "Already a node");
    if let Some(c) = load(HUB)? {
        ensure!(
            c["address"] == address.to_string() && c["name"] == name,
            "Different Hub configuration"
        );
        return Ok((c, TcpListener::bind(address)?));
    }
    consent(address, name)?;
    let listener = TcpListener::bind(address)?;
    let _guard = lock()?;
    ensure!(
        load(NODE)?.is_none() && load(HUB)?.is_none(),
        "Already configured"
    );
    let mut c = wire::identity()?;
    c["address"] = json!(address.to_string());
    c["name"] = json!(name);
    c["auth"] = json!(token());
    c["id"] = json!(token());
    c["members"] = json!({});
    save(HUB, &c)?;
    Ok((c, listener))
}

fn unused(entry: &Value, time: u64) -> bool {
    entry.is_null() || entry["expires"].as_u64().is_some_and(|end| time >= end)
}

#[derive(Default)]
struct Admission(Mutex<std::collections::HashMap<IpAddr, usize>>);
struct Permit {
    slots: Arc<Admission>,
    ip: IpAddr,
}
impl Admission {
    fn admit(self: &Arc<Self>, ip: IpAddr) -> Option<Permit> {
        let mut counts = self.0.lock().ok()?;
        if counts.values().sum::<usize>() >= 32 || counts.get(&ip).copied().unwrap_or_default() >= 4
        {
            return None;
        }
        *counts.entry(ip).or_default() += 1;
        Some(Permit {
            slots: self.clone(),
            ip,
        })
    }
}
impl Drop for Permit {
    fn drop(&mut self) {
        if let Ok(mut counts) = self.slots.0.lock()
            && let Some(count) = counts.get_mut(&self.ip)
        {
            *count -= 1;
            if *count == 0 {
                counts.remove(&self.ip);
            }
        }
    }
}

fn retry_accept(error: &io::Error) -> bool {
    use nix::errno::Errno::{self, *};
    matches!(
        error.raw_os_error().map(Errno::from_raw),
        Some(
            EINTR
                | EAGAIN
                | ECONNABORTED
                | EMFILE
                | ENFILE
                | ENOBUFS
                | ENOMEM
                | ENETDOWN
                | EPROTO
                | ENOPROTOOPT
                | EHOSTDOWN
                | ENONET
                | EHOSTUNREACH
                | EOPNOTSUPP
                | ENETUNREACH
        )
    )
}

pub fn hub(action: HubCommand) -> Result<()> {
    match action {
        HubCommand::Start { listen, name } => {
            let (config, listener) = setup(listen, &name)?;
            let tls = wire::acceptor(&config)?;
            let router = Arc::new(Mutex::new(Router::default()));
            let monitor = router.clone();
            thread::spawn(move || {
                loop {
                    thread::sleep(Duration::from_millis(100));
                    if let Ok(mut router) = monitor.lock()
                        && let Ok(c) = registry()
                        && let Some(members) = c["members"].as_object()
                    {
                        let ids = members
                            .values()
                            .chain([&c])
                            .filter_map(|v| v["id"].as_str().map(str::to_owned))
                            .collect();
                        router.maintain(&ids);
                    }
                }
            });
            println!("Hub: {listen} ({name})");
            io::stdout().flush()?;
            let slots = Arc::new(Admission::default());
            for socket in listener.incoming() {
                let socket = match socket {
                    Ok(socket) => socket,
                    Err(e) if retry_accept(&e) => {
                        thread::sleep(Duration::from_millis(50));
                        continue;
                    }
                    Err(e) => return Err(e.into()),
                };
                let deadline = Instant::now() + Duration::from_secs(5);
                let Some(permit) = socket
                    .peer_addr()
                    .ok()
                    .and_then(|addr| slots.admit(addr.ip().to_canonical()))
                else {
                    continue;
                };
                let tls = tls.clone();
                let router = router.clone();
                let _ = thread::Builder::new().spawn(move || {
                    if wire::configure(&socket).is_ok()
                        && let Ok(mut channel) = tls.accept(wire::Accepted::new(socket, deadline))
                    {
                        let _ = serve(&mut channel, &router, permit);
                    }
                });
            }
        }
        HubCommand::Invite { name } => {
            let _guard = lock()?;
            let mut c = registry()?;
            let time = now()?;
            ensure!(
                valid(&name) && c["name"] != name && unused(&c["members"][&name], time),
                "Invalid or occupied name"
            );
            let secret = token();
            c["members"][&name] = json!({"secret":secret,"expires":time+600});
            save(HUB, &c)?;
            let invite = json!({"address":c["address"],"pin":c["pin"],"name":name,"secret":secret});
            println!(
                "Invitation: {}",
                openssl::base64::encode_block(invite.to_string().as_bytes())
            );
        }
        HubCommand::Revoke { name } => {
            let _guard = lock()?;
            let mut c = registry()?;
            ensure!(
                c["members"]
                    .as_object_mut()
                    .and_then(|v| v.remove(&name))
                    .is_some(),
                "Unknown registration"
            );
            save(HUB, &c)?;
        }
    }
    Ok(())
}

fn matches_secret(entry: &Value, request: &Value, field: &str) -> bool {
    let expected = string(entry, field).as_bytes();
    let actual = string(request, field).as_bytes();
    expected.len() == 32 && actual.len() == 32 && openssl::memcmp::eq(expected, actual)
}

fn registration_lock(connection: &wire::Accepted) -> Result<File> {
    let dir = path()?;
    ensure!(dir.symlink_metadata()?.is_dir());
    let guard = File::open(dir)?;
    private(&guard.metadata()?)?;
    loop {
        let remaining = connection
            .remaining()?
            .context("Missing admission deadline")?;
        match guard.try_lock() {
            Ok(()) => return Ok(guard),
            Err(fs::TryLockError::WouldBlock) => {
                thread::sleep(remaining.min(Duration::from_millis(10)))
            }
            Err(fs::TryLockError::Error(error)) => return Err(error.into()),
        }
    }
}

fn register(request: &Value, connection: &wire::Accepted) -> Result<Value> {
    let _guard = registration_lock(connection)?;
    let mut c = registry()?;
    let name = string(request, "name");
    let entry = &mut c["members"][name];
    ensure!(!unused(entry, now()?) && matches_secret(entry, request, "secret"));
    let registration = json!({"auth":token(),"id":token()});
    *entry = registration.clone();
    connection.remaining()?;
    save(HUB, &c)?;
    Ok(registration)
}

fn authenticate(request: &Value) -> Result<Option<String>> {
    let c = registry()?;
    let name = string(request, "name");
    let entry = if c["name"] == name {
        &c
    } else {
        &c["members"][name]
    };
    Ok(matches_secret(entry, request, "auth").then(|| string(entry, "id").to_owned()))
}

fn serve(
    socket: &mut openssl::ssl::SslStream<wire::Accepted>,
    router: &Mutex<Router>,
    permit: Permit,
) -> Result<()> {
    let request = wire::read(socket, 4096)?;
    socket.get_ref().remaining()?;
    if request["op"] == "join" {
        let reply = register(&request, socket.get_ref())?;
        return wire::write(socket, &reply);
    }
    let Some(id) = authenticate(&request)? else {
        return wire::write(socket, &json!({"state":"revoked"}));
    };
    socket.get_mut().authenticated()?;
    let lock = || router.lock().map_err(|_| anyhow::anyhow!("Router stopped"));
    if request["op"] == "status" {
        let connected = lock()?
            .link(&id)
            .is_some_and(|link| request["link"] == link);
        return wire::write(
            socket,
            &json!({"state":if connected {"connected"} else {"disconnected"}}),
        );
    }
    ensure!(request["op"] == "connect");
    let handle = socket.get_ref().shutdown_handle()?;
    let (hello, link) = {
        let mut router = lock()?;
        let (epoch, link) = router.open_link(&id, Some(handle))?;
        (json!({"epoch":epoch,"link":link}), link)
    };
    drop(permit);
    let mut permanent = false;
    let result = (|| -> Result<()> {
        wire::write(socket, &hello)?;
        loop {
            let packet = wire::read_batch(socket)?;
            if packet["leave"] == true || authenticate(&request)?.as_ref() != Some(&id) {
                permanent = true;
                return Ok(());
            }
            let reply = {
                let mut router = lock()?;
                ensure!(router.link(&id) == Some(link.as_str()));
                router.exchange(&id, string(&request, "name"), &packet)?
            };
            wire::write_batch(socket, &reply)?;
        }
    })();
    lock()?.finish_link(&id, &link, permanent);
    result
}

fn settings() -> Result<Option<Value>> {
    let dir = match File::open(path()?) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        dir => dir?,
    };
    dir.lock_shared()?;
    if let Some(mut c) = load(NODE)? {
        c["hub"] = json!(false);
        return Ok(Some(c));
    }
    Ok(load(HUB)?.map(|c|json!({"hub":true,"address":c["address"],"name":c["name"],"pin":c["pin"],"auth":c["auth"],"id":c["id"]})))
}

fn active_settings(hub: bool) -> Result<Option<Value>> {
    // Only nodes can leave by deleting their registration. Keep the Hub role
    // across failed reconnects until settings can be read again.
    let config = settings()?;
    ensure!(!hub || config.is_some(), "Hub settings unavailable");
    Ok(config)
}

// The relay remains the sole owner of local state. Only this worker waits on
// TLS; each batch is consumed once, even when its response is lost.
pub(super) fn run(mut exchange: impl FnMut(Value) -> Option<Value>) {
    let mut hub = false;
    loop {
        let config = settings().ok().flatten();
        let mut revoked = false;
        if let Some(c) = &config {
            hub = c["hub"] == true;
            let _ = session(c, &mut exchange, &mut revoked);
        }
        let offline = match active_settings(hub) {
            Ok(current) => {
                hub = current.as_ref().is_some_and(|v| v["hub"] == true);
                json!({"offline":true,"revoked":revoked,
            "id":current.as_ref().map(|v|&v["id"]),"name":current.as_ref().map(|v|&v["name"])})
            }
            Err(_) => json!({"offline":true,"revoked":revoked,"unreadable":true}),
        };
        if exchange(offline).is_none() {
            return;
        }
        thread::sleep(Duration::from_millis(250));
    }
}

fn session(
    c: &Value,
    exchange: &mut impl FnMut(Value) -> Option<Value>,
    revoked: &mut bool,
) -> Result<()> {
    let mut socket = wire::connect(c)?;
    wire::write(
        &mut socket,
        &json!({"op":"connect","name":c["name"],"auth":c["auth"]}),
    )?;
    let hello = wire::read(&mut socket, 4096)?;
    *revoked = hello["state"] == "revoked";
    ensure!(hello["epoch"].is_string());
    let mut reply =
        json!({"epoch":hello["epoch"],"link":hello["link"],"id":c["id"],"name":c["name"]});
    socket
        .get_ref()
        .set_read_timeout(Some(wire::LEAVE_INTERVAL))?;
    socket
        .get_ref()
        .set_write_timeout(Some(wire::LEAVE_INTERVAL))?;
    let left = || Ok(active_settings(c["hub"] == true)?.as_ref() != Some(c));
    loop {
        if left()? {
            return wire::write(&mut socket, &json!({"leave":true}));
        }
        let batch = exchange(reply).context("Relay stopped")?;
        if left()? {
            return wire::write(&mut socket, &json!({"leave":true}));
        }
        wire::write_session(&mut socket, &batch, left)?;
        let Some(response) = wire::read_session(&mut socket, left)? else {
            return wire::write(&mut socket, &json!({"leave":true}));
        };
        reply = response;
        thread::sleep(Duration::from_millis(30));
    }
}
