use super::{Value, json, relay::Hub};
use crate::storage;
use anyhow::{Context, Result, ensure};
use std::{
    fs::{self, File, Permissions},
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, PermissionsExt},
        net::{UnixListener, UnixStream},
        process::CommandExt,
    },
    path::PathBuf,
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

pub(super) fn directory() -> Result<File> {
    let path = storage::coordinator()?.with_file_name("messaging");
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&path)?;
    let m = path.symlink_metadata()?;
    ensure!(
        m.is_dir() && m.uid() == nix::unistd::Uid::effective().as_raw() && m.mode() & 0o077 == 0,
        "Private messaging directory required"
    );
    Ok(File::open(path)?)
}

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
    let path = socket(&dir);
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
    thread::spawn(move || {
        let _ = child.wait();
    });
    handshake(UnixStream::connect(path)?)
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

pub fn connect(product: &'static str) -> Result<()> {
    let mut s = open(true)?.context("No relay")?;
    writeln!(s, "{}", json!({"product":product}))?;
    let mut writer = s.try_clone()?;
    thread::spawn(move || {
        let mut input = io::stdin().lock();
        while let Some(data) = read(&mut input) {
            if writeln!(writer, "{data}").is_err() {
                break;
            }
        }
        let _ = writer.shutdown(std::net::Shutdown::Write);
    });
    let mut input = BufReader::new(s);
    while let Some(data) = read(&mut input) {
        println!("{data}");
    }
    Ok(())
}

enum Event {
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
    loop {
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(Event::Connected(id, mut out)) => {
                if out.write_all(&[1]).is_ok() {
                    hub.add(id, out);
                }
            }
            Ok(Event::Input(id, data)) => hub.input(id, &data),
            Ok(Event::End(id)) => hub.remove(id),
            Err(mpsc::RecvTimeoutError::Timeout) if hub.empty() => {
                if dir.try_lock().is_ok() {
                    fs::remove_file(path)?;
                    return Ok(());
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
        }
        hub.expire();
    }
}
