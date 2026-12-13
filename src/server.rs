use crate::{
    NAME, Value, json,
    registry::{Registry, TOOLS, valid},
};
use anyhow::Result;
use futures_util::{StreamExt, stream::FuturesUnordered};
use std::collections::HashMap;
use tokio::{
    io::{self, AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::watch,
};

async fn call(
    reg: &Registry,
    name: &str,
    args: Value,
    cancel: &watch::Receiver<bool>,
) -> Result<Value> {
    if !TOOLS
        .iter()
        .any(|t| t["name"] == name && valid(&args, &t["inputSchema"]))
    {
        return Ok(json!({"error":"invalid_arguments"}));
    }
    match name {
        "register" => reg.register(args),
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
            crate::delegate::delegate(&reg.agents()?, &args, name == "history", cancel).await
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
            json!({"protocolVersion":version,"capabilities":{"tools":{}},"serverInfo":{"name":NAME,"version":"1"}})
        }
        Some("ping") => json!({}),
        Some("tools/list") => json!({"tools":*TOOLS}),
        Some("tools/call") if params["name"].is_string() => {
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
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
            json!({"content":[{"type":"text","text":value.to_string()}],"isError":value.get("error").is_some()})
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
pub async fn serve(reg: &Registry) -> Result<()> {
    let mut lines = BufReader::new(io::stdin()).lines();
    let mut output = io::stdout();
    let mut tasks = FuturesUnordered::new();
    let mut active = HashMap::<String, watch::Sender<bool>>::new();
    loop {
        tokio::select! {
            input=lines.next_line()=>{
                let Ok(Some(line))=input else{break};
                let Ok(req)=serde_json::from_str::<Value>(&line) else{continue};
                if let Some(id)=req.get("id"){
                    let key=id.to_string();
                    let (tx,rx)=watch::channel(false);
                    active.insert(key.clone(),tx);
                    tasks.push(async move{
                        let result=respond(reg,&req,&rx).await;
                        (key,result,rx)
                    });
                }else if req["method"]=="notifications/cancelled" && let Some(tx)=active.get(&req["params"]["requestId"].to_string()){
                    let _=tx.send(true);
                }
            }
            Some((key,result,rx))=tasks.next(),if !tasks.is_empty()=>{
                active.remove(&key);
                if !*rx.borrow() && (output.write_all(format!("{result}\n").as_bytes()).await.is_err()||output.flush().await.is_err()){break}
            }
        }
    }
    for tx in active.values() {
        let _ = tx.send(true);
    }
    while tasks.next().await.is_some() {}
    Ok(())
}
