use crate::{
    NAME, Value, json,
    registry::Registry,
    tools::{TOOLS, valid_arguments},
};
use anyhow::Result;
use futures_util::{StreamExt, stream::FuturesUnordered};
use std::{
    collections::HashMap,
    fs::File,
    io::{self, BufRead, Read, Write},
    os::fd::AsFd,
    sync::Arc,
    thread,
    time::Duration,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch};

const MAX_PENDING: usize = 128;
const REPLY_BUDGET: usize = 16 << 20;

struct Reply {
    line: String,
    _permit: OwnedSemaphorePermit,
}

impl Reply {
    fn reserve(value: &Value, budget: &Arc<Semaphore>) -> Option<Self> {
        let line = format!("{value}\n");
        // A single large answer can use the entire budget without truncation.
        let cost = line.len().min(REPLY_BUDGET) as u32;
        let permit = budget.clone().try_acquire_many_owned(cost).ok()?;
        Some(Self {
            line,
            _permit: permit,
        })
    }
}

async fn call(
    reg: &Registry,
    name: &str,
    args: &Value,
    cancel: &watch::Receiver<bool>,
) -> Result<Value> {
    if !valid_arguments(name, args) {
        return Ok(json!({"error":"invalid_arguments"}));
    }
    match name {
        "activity" | "activities" | "conclude" => {
            let name = name.to_owned();
            let args = args.clone();
            tokio::task::spawn_blocking(move || crate::activity::call(&name, &args)).await?
        }
        "register" => {
            let mut rx = cancel.clone();
            tokio::select! {
                biased;
                _=rx.wait_for(|v|*v)=>Ok(Value::Null),
                result=reg.register(args.clone())=>result,
            }
        }
        "quota" => {
            let agents = reg.agents()?;
            let mut rx = cancel.clone();
            tokio::select! {
                result=crate::quota::report(&agents)=>Ok(result),
                _=rx.wait_for(|v|*v)=>Ok(Value::Null),
            }
        }
        "consultations" => Ok(crate::records::list(&crate::directory(
            std::path::Path::new(args["cwd"].as_str().unwrap_or_default()),
        )?)?),
        "agents" => Ok(Value::Array(reg.agents()?.into_values().collect())),
        "history" | "delegate" => {
            crate::delegate::delegate(&reg.agents()?, args, name == "history", cancel).await
        }
        _ => Ok(json!({"error":"invalid_arguments"})),
    }
}
async fn respond(reg: &Registry, request: &Value, cancel: &watch::Receiver<bool>) -> Value {
    let params = &request["params"];
    let supported = ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];
    let version = params["protocolVersion"]
        .as_str()
        .filter(|v| supported.contains(v))
        .unwrap_or("2025-06-18");
    let mut response = json!({"jsonrpc":"2.0","id":request["id"]});
    let result = match request["method"].as_str() {
        Some("initialize") => {
            json!({"protocolVersion":version,"capabilities":{"tools":{}},"serverInfo":{"name":NAME,"version":crate::VERSION}})
        }
        Some("ping") => json!({}),
        Some("tools/list") => json!({"tools":*TOOLS}),
        Some("tools/call") if params["name"].is_string() => {
            let empty = json!({});
            let args = params.get("arguments").unwrap_or(&empty);
            let Ok(value) = call(
                reg,
                params["name"].as_str().unwrap_or_default(),
                args,
                cancel,
            )
            .await
            else {
                response["error"] =
                    json!({"code":-32603,"message":"Connector error; check settings and storage"});
                return response;
            };
            let mut result =
                json!({"content":[{"type":"text"}],"isError":value.get("error").is_some()});
            result["content"][0]["text"] = Value::String(value.to_string());
            result
        }
        _ => {
            response["error"] =
                json!({"code":-32601,"message":"Unknown method or missing parameter"});
            return response;
        }
    };
    response["result"] = result;
    response
}
// Tokio waits for blocking stdio workers at shutdown. Either pipe may stay blocked
// after the other disconnects, so keep both outside the runtime and its shutdown.
fn stdin_lines() -> io::Result<mpsc::Receiver<Vec<u8>>> {
    let (input_tx, lines) = mpsc::channel(8);
    thread::Builder::new().spawn(move || {
        let mut stdin = io::stdin().lock();
        loop {
            let mut line = Vec::new();
            let Ok(1..) = stdin
                .by_ref()
                .take(crate::MAX_LINE as u64 + 1)
                .read_until(b'\n', &mut line)
            else {
                break;
            };
            if line.len() > crate::MAX_LINE && !line.ends_with(b"\n") {
                if stdin.skip_until(b'\n').is_err() {
                    break;
                }
                continue;
            }
            if input_tx.blocking_send(line).is_err() {
                break;
            }
        }
    })?;
    Ok(lines)
}

fn stdout_queue() -> io::Result<(mpsc::Sender<Reply>, oneshot::Receiver<()>)> {
    let mut stdout = File::from(io::stdout().as_fd().try_clone_to_owned()?);
    let (output, mut replies) = mpsc::channel::<Reply>(MAX_PENDING);
    let (done, flushed) = oneshot::channel();
    thread::Builder::new().spawn(move || {
        while let Some(reply) = replies.blocking_recv() {
            if stdout.write_all(reply.line.as_bytes()).is_err() {
                break;
            }
        }
        let _ = done.send(());
    })?;
    Ok((output, flushed))
}

struct Active {
    cancel: watch::Sender<bool>,
    cancel_on_eof: bool,
}

pub async fn serve(reg: &Registry) -> Result<()> {
    let mut lines = stdin_lines()?;
    let (output, flushed) = stdout_queue()?;
    let budget = Arc::new(Semaphore::new(REPLY_BUDGET));
    let mut tasks = FuturesUnordered::new();
    let mut active = HashMap::<String, Active>::new();
    let mut eof = false;
    let deadline = tokio::time::sleep(Duration::ZERO);
    tokio::pin!(deadline);
    loop {
        if eof && tasks.is_empty() {
            break;
        }
        tokio::select! {
            _ = output.closed() => break,
            _ = &mut deadline, if eof => break,
            input = lines.recv(), if !eof => {
                let Some(line) = input else {
                    // A pipe producer can close stdin and keep reading replies.
                    // Cancel external work immediately, but let local registrations
                    // finish without waiting indefinitely for a registry lock.
                    eof = true;
                    deadline.as_mut().reset(tokio::time::Instant::now() + Duration::from_secs(1));
                    for task in active.values().filter(|task| task.cancel_on_eof) {
                        let _ = task.cancel.send(true);
                    }
                    continue;
                };
                let Ok(req) = serde_json::from_slice::<Value>(&line) else { continue };
                let Some(id) = req.get("id") else {
                    if req["method"] == "notifications/cancelled"
                        && let Some(task) = active.get(&req["params"]["requestId"].to_string())
                    {
                        let _ = task.cancel.send(true);
                    }
                    continue;
                };
                let key = id.to_string();
                if active.contains_key(&key) {
                    let error = json!({"jsonrpc":"2.0","id":id,
                        "error":{"code":-32600,"message":"Request ID already in use"}});
                    let Some(reply) = Reply::reserve(&error, &budget) else { break };
                    if output.try_send(reply).is_err() { break; }
                    continue;
                }
                if tasks.len() >= MAX_PENDING { break; }
                let (tx, rx) = watch::channel(false);
                let cancel_on_eof = req["method"] == "tools/call" && req["params"]["name"] != "register";
                active.insert(key.clone(), Active {cancel: tx, cancel_on_eof});
                tasks.push(async move {
                    let result = respond(reg, &req, &rx).await;
                    (key, result, rx)
                });
            }
            Some((key, result, rx)) = tasks.next(), if !tasks.is_empty() => {
                active.remove(&key);
                if *rx.borrow() { continue; }
                // Waiting here would stall cancellation; waiting inside each task
                // would make those tasks an unbounded second queue. On overload
                // disconnect rather than silently dropping individual responses.
                let Some(reply) = Reply::reserve(&result, &budget) else { break };
                if output.try_send(reply).is_err() { break; }
            }
        }
    }
    for task in active.values() {
        let _ = task.cancel.send(true);
    }
    drop(output);
    while tasks.next().await.is_some() {}
    if eof {
        // An unread stdout must not hold the process open after disconnect.
        let _ = tokio::time::timeout(Duration::from_millis(250), flushed).await;
    }
    Ok(())
}
