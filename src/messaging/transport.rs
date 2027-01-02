use super::account::directory;
use super::{Product, Value, json, relay::Hub};
use crate::storage;
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::{self, File, Permissions},
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
        process::CommandExt,
    },
    path::PathBuf,
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

mod restart;
pub use restart::restart;

fn socket(dir: &File) -> PathBuf {
    storage::pinned(dir).join("relay.sock")
}

fn handshake(mut stream: UnixStream) -> Result<Option<UnixStream>> {
    // Keep the startup lock until the relay has counted this connection.
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut ready = [0];
    stream.read_exact(&mut ready)?;
    ensure!(ready == [1], "Invalid relay greeting");
    stream.set_read_timeout(None)?;
    Ok(Some(stream))
}

fn open(start: bool) -> Result<Option<UnixStream>> {
    let dir = directory()?;
    dir.lock()?;
    open_locked(&dir, start)
}

fn open_locked(dir: &File, start: bool) -> Result<Option<UnixStream>> {
    let path = socket(dir);
    match UnixStream::connect(&path) {
        Ok(s) => return handshake(s),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) => {}
        Err(e) => return Err(e.into()),
    }
    if !start {
        return Ok(None);
    }
    if path.try_exists()? {
        use std::os::unix::fs::FileTypeExt;
        ensure!(
            path.symlink_metadata()?.file_type().is_socket(),
            "Messaging socket conflict"
        );
        fs::remove_file(&path)?;
    }
    let mut child = Command::new(std::env::current_exe()?)
        .args(["messaging", "relay"])
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut ready = [0];
    child
        .stdout
        .take()
        .context("Relay startup")?
        .read_exact(&mut ready)?;
    let pid = child.id();
    thread::spawn(move || {
        let _ = child.wait();
    });
    let stream = UnixStream::connect(path)?;
    let peer = rustix::net::sockopt::socket_peercred(&stream)?;
    ensure!(
        peer.pid.as_raw_pid() as u32 == pid,
        "Unexpected relay after startup"
    );
    handshake(stream)
}

fn read(input: &mut impl BufRead) -> Option<Value> {
    let mut line = vec![];
    input
        .take(crate::MAX_LINE as u64 + 1)
        .read_until(b'\n', &mut line)
        .ok()?;
    if line.len() > crate::MAX_LINE {
        return None;
    }
    serde_json::from_slice(&line).ok()
}

pub fn admin(action: &str, product: &str) -> Result<Value> {
    let Some(mut s) = open(false)? else {
        return Ok(json!({}));
    };
    writeln!(s, "{}", json!({"admin":action,"product":product}))?;
    read(&mut BufReader::new(s)).context("Relay disconnected")
}

/// Whether the relay took the product of this connection. The relay of an earlier
/// release can outlive an update. It ignores a product it does not know and never
/// answers a join, but it still accepts an admin request there.
fn identified(s: &mut UnixStream, input: &mut impl BufRead) -> Result<bool> {
    writeln!(s, "{}", json!({"admin":"status","tag":"identified"}))?;
    loop {
        let data = read(input).context("Relay disconnected")?;
        if data["tag"] == "identified" {
            return Ok(data.get("error").is_some());
        }
        println!("{data}");
    }
}

pub fn connect(product: Product) -> Result<()> {
    let mut s = open(true)?.context("No relay")?;
    writeln!(s, "{}", json!({"product":product.name()}))?;
    let mut writer = s.try_clone()?;
    let mut input = BufReader::new(s.try_clone()?);
    // The other products were released before, so their exchange stays as it is.
    if product == Product::Codex && !identified(&mut s, &mut input)? {
        println!("{}", json!({"event":"outdated_relay"}));
        bail!("The relay of an earlier release is still running");
    }
    thread::spawn(move || {
        let mut input = io::stdin().lock();
        while let Some(data) = read(&mut input) {
            if writeln!(writer, "{data}").is_err() {
                break;
            }
        }
        let _ = writer.shutdown(std::net::Shutdown::Write);
    });
    // A relay response can combine many individually bounded inputs. Forward
    // each available chunk without waiting for another request or EOF.
    let mut output = io::stdout().lock();
    loop {
        let chunk = input.fill_buf()?;
        if chunk.is_empty() {
            break;
        }
        output.write_all(chunk)?;
        output.flush()?;
        let n = chunk.len();
        input.consume(n);
    }
    Ok(())
}

enum Event {
    Network(Value, mpsc::SyncSender<Value>),
    Connected(usize, UnixStream),
    Input(usize, Value),
    End(usize),
}
pub fn serve() -> Result<()> {
    let dir = directory()?;
    let path = socket(&dir);
    let listener = UnixListener::bind(&path)?;
    fs::set_permissions(&path, Permissions::from_mode(0o600))?;
    io::stdout().write_all(b"1")?;
    io::stdout().flush()?;
    let (tx, rx) = mpsc::sync_channel(64);
    let network = tx.clone();
    thread::spawn(move || {
        super::network::run(|data| {
            let (send, recv) = mpsc::sync_channel(1);
            network.send(Event::Network(data, send)).ok()?;
            recv.recv().ok()
        })
    });
    thread::spawn(move || {
        for (id, stream) in listener.incoming().flatten().enumerate() {
            let tx = tx.clone();
            let Ok(out) = stream.try_clone() else {
                continue;
            };
            if tx.send(Event::Connected(id, out)).is_err() {
                break;
            }
            thread::spawn(move || {
                let mut reader = BufReader::new(stream);
                while let Some(data) = read(&mut reader) {
                    if tx.send(Event::Input(id, data)).is_err() {
                        return;
                    }
                }
                let _ = tx.send(Event::End(id));
            });
        }
    });
    let mut hub = Hub::default();
    let mut idle = Instant::now();
    let mut draining_since = None;
    loop {
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(Event::Network(data, reply)) => {
                let _ = reply.send(hub.network(data));
            }
            Ok(Event::Connected(id, mut out)) => {
                if out.write_all(&[1]).is_ok() {
                    hub.add(id, out);
                }
            }
            Ok(Event::Input(id, data)) => hub.input(id, &data),
            Ok(Event::End(id)) => hub.remove(id),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
        }
        hub.expire();
        // Allow one outstanding response and the withdrawal acknowledgement.
        // Progress on a slow stream must not keep an unused relay alive forever.
        let timed_out = if hub.idle() && !hub.empty() {
            draining_since.get_or_insert_with(Instant::now).elapsed() >= Duration::from_secs(10)
        } else {
            draining_since = None;
            false
        };
        if !hub.empty() && !timed_out {
            idle = Instant::now();
        } else if (timed_out || idle.elapsed() >= Duration::from_millis(250))
            && dir.try_lock().is_ok()
        {
            if timed_out {
                hub.interrupt(false);
            }
            fs::remove_file(path)?;
            return Ok(());
        }
    }
}
