use super::{Failure, Result};
use crate::{Value, json};
use nix::{
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use std::{io, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    time::timeout,
};

pub(super) struct Transport {
    child: Child,
    input: ChildStdin,
    lines: BufReader<ChildStdout>,
    partial: Vec<u8>,
}
impl Transport {
    pub(super) fn launch(profile: &Value, cwd: &str) -> io::Result<Self> {
        let mut child = Command::new(profile["command"].as_str().unwrap_or_default())
            .args(
                profile["args"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str),
            )
            .current_dir(cwd)
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let input = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("Missing agent stdin"))?;
        let output = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("Missing agent stdout"))?;
        Ok(Self {
            child,
            input,
            lines: BufReader::new(output),
            partial: vec![],
        })
    }
    pub(super) async fn write(&mut self, mut packet: Value) -> Result<()> {
        packet["jsonrpc"] = json!("2.0");
        self.send(&format!("{packet}\n")).await
    }
    pub(super) async fn send(&mut self, payload: &str) -> Result<()> {
        self.input
            .write_all(payload.as_bytes())
            .await
            .map_err(|_| Failure::Lost)
    }
    pub(super) async fn read(&mut self) -> Result<Value> {
        tokio::task::yield_now().await;
        // Cancellation can interrupt a read; retain the prefix for the stop handshake.
        let remaining = (crate::MAX_LINE + 1).saturating_sub(self.partial.len());
        (&mut self.lines)
            .take(remaining as u64)
            .read_until(b'\n', &mut self.partial)
            .await
            .map_err(|_| Failure::Lost)?;
        if self.partial.len() > crate::MAX_LINE && !self.partial.ends_with(b"\n") {
            return Err(Failure::Lost);
        }
        let packet = std::str::from_utf8(&self.partial)
            .ok()
            .and_then(crate::json_input::strict_json)
            .ok_or(Failure::Lost);
        self.partial.clear();
        packet
    }
    pub(super) async fn close(&mut self) {
        if let Some(id) = self.child.id() {
            let _ = killpg(Pid::from_raw(id as i32), Signal::SIGTERM);
        }
        let _ = self.input.shutdown().await;
        if timeout(Duration::from_millis(500), self.child.wait())
            .await
            .is_err()
        {
            if let Some(id) = self.child.id() {
                let _ = killpg(Pid::from_raw(id as i32), Signal::SIGKILL);
            }
            let _ = self.child.start_kill();
        }
    }
}
