use super::{directory, open_locked, read};
use anyhow::{Context, Result, ensure};
use rustix::{
    event::{PollFd, PollFlags, poll},
    net::sockopt::socket_peercred,
    process::{PidfdFlags, Signal, geteuid, pidfd_open, pidfd_send_signal},
};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, BufReader, Write},
    os::unix::net::UnixStream,
    thread,
    time::{Duration, Instant},
};

type Counts = BTreeMap<String, u64>;

fn counts(mut stream: &UnixStream) -> Result<Counts> {
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    let tag = uuid::Uuid::new_v4().to_string();
    writeln!(stream, r#"{{"admin":"status","tag":"{tag}"}}"#)?;
    let mut reply = read(&mut BufReader::new(stream)).context("No relay status")?;
    ensure!(reply["tag"] == tag, "Unexpected relay response");
    reply
        .as_object_mut()
        .context("Invalid relay status")?
        .remove("tag");
    Ok(serde_json::from_value(reply)?)
}

pub fn restart(yes: bool) -> Result<()> {
    let dir = directory()?;
    dir.lock()?;
    let Some(old) = open_locked(&dir, false)? else {
        println!("Local relay is not running.");
        return Ok(());
    };
    dir.unlock()?;
    let peer = socket_peercred(&old)?;
    ensure!(peer.uid == geteuid(), "Unexpected relay owner");
    let handle = pidfd_open(peer.pid, PidfdFlags::empty())?;
    let proc = format!("/proc/{}", peer.pid.as_raw_pid());
    let args = fs::read(format!("{proc}/cmdline"))?;
    ensure!(
        args.splitn(2, |b| *b == 0).nth(1) == Some(b"messaging\0relay\0"),
        "Unexpected relay process"
    );
    let exe = fs::read_link(format!("{proc}/exe"))
        .context("Cannot verify relay executable; run restart from the relay's environment")?;
    ensure!(
        exe.ends_with("agentic-connector"),
        "Unexpected relay executable"
    );
    counts(&old)?;
    eprintln!("Active message threads will end. In-flight delivery may be unknown.");
    if !yes {
        eprintln!("Restart the local messaging relay? [yes/no]");
        let mut answer = String::new();
        io::stdin().read_line(&mut answer)?;
        ensure!(answer.trim() == "yes", "Restart cancelled");
    }

    // Keep older bridges from starting their own binary during the handover.
    dir.lock()?;
    let current = open_locked(&dir, false)?.context("Relay stopped")?;
    ensure!(socket_peercred(&current)?.pid == peer.pid, "Relay changed");
    let before = counts(&old)?;
    pidfd_send_signal(&handle, Signal::TERM)?;
    let mut exit = [PollFd::new(&handle, PollFlags::IN)];
    poll(&mut exit, Some(&Duration::from_secs(5).try_into()?))?;
    ensure!(
        exit[0].revents().contains(PollFlags::IN),
        "Relay did not exit"
    );
    let new = open_locked(&dir, true)?.context("Relay startup failed")?;
    dir.unlock()?;

    // Keep the relay alive beyond its idle timeout while bridges retry.
    let start = Instant::now();
    loop {
        let after = counts(&new)?;
        if before.iter().all(|(k, n)| after.get(k) >= Some(n)) {
            println!(
                "Restarted local relay {}. Participants: {after:?}",
                env!("CARGO_PKG_VERSION")
            );
            return Ok(());
        }
        ensure!(
            start.elapsed() < Duration::from_secs(10),
            "Relay restarted; participant counts have not recovered. Before: {before:?}, now: {after:?}"
        );
        thread::sleep(Duration::from_millis(100));
    }
}
