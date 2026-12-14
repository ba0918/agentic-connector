use super::{Store, body_file, messages, open_discussion, persist, reserve, store, summary};
use crate::{Value, json, records::now};
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Seek, SeekFrom},
};
pub fn call(tool: &str, args: &Value) -> Result<Value> {
    let mut store = Store::open()?;
    let cwd = args["cwd"].as_str().unwrap_or_default();
    let id = args["id"].as_str().unwrap_or_default();
    if tool == "conclude" {
        let Some((dir, mut meta)) = open_discussion(&store, id, cwd)? else {
            return Ok(json!({"error":"invalid_discussion"}));
        };
        meta["conclusion"] = json!("recorded");
        meta["text"] = args["text"].clone();
        meta["time"] = json!(now());
        reserve(&mut meta, 0)?;
        persist(&mut store, &dir, &meta)?;
        return Ok(json!({"status":"recorded"}));
    }
    let store = store.into_view()?;
    if tool == "activity" {
        let Some(entry) = store.find(id) else {
            return Ok(json!({"error":"not_found"}));
        };
        let Some((entry, meta)) = store.snapshot_if_present(entry)? else {
            return Ok(json!({"error":"not_found"}));
        };
        if meta["cwd"] != cwd && meta["peer_cwd"] != cwd {
            return Ok(json!({"error":"not_found"}));
        }
        return Ok(store::if_present(message_page(&entry, &meta, args))?
            .unwrap_or_else(|| json!({"error":"not_found"})));
    }
    list_page(&store, cwd, args["cursor"].as_str().unwrap_or_default())
}
fn list_page(store: &store::View, cwd: &str, cursor: &str) -> Result<Value> {
    let mut result = json!({});
    // Last-update order is for the terminal. A conclusion or a new chunk
    // must never move a location or ID across the MCP continuation key.

    let mut items = BTreeMap::new();
    for entry in store.local() {
        let Some((entry, meta)) = store.snapshot_if_present(entry)? else {
            continue;
        };
        let location = meta["cwd"].as_str().context("Missing location")?;
        if cwd.is_empty() && location > cursor {
            items.insert(location.to_owned(), json!(location));
        } else if (location == cwd || meta["peer_cwd"] == cwd) && entry.id() > cursor {
            items.insert(entry.id().to_owned(), summary(&entry, &meta)?);
        }
        if cwd.is_empty()
            && let Some(peer) = meta["peer_cwd"].as_str().filter(|s| *s > cursor)
        {
            items.insert(peer.to_string(), json!(peer));
        }
    }
    let mut page = vec![];
    let mut bytes = 0;
    let mut last = None;
    result["next_cursor"] = Value::Null;
    for (key, item) in items {
        bytes += serde_json::to_vec(&item)?.len();
        if bytes > 64 << 10 && !page.is_empty() {
            result["next_cursor"] = json!(last);
            break;
        }
        last = Some(key);
        page.push(item)
    }
    result[if cwd.is_empty() { "locations" } else { "items" }] = Value::Array(page);
    Ok(result)
}

fn read_part(
    entry: &store::Entry,
    meta: &Value,
    item: &mut Value,
    offset: usize,
    limit: usize,
) -> Result<Option<usize>> {
    if item["kind"] == "conclusion" && meta["thread"].is_null() {
        let text = meta["text"].as_str().context("Invalid conclusion")?;
        let end = text.floor_char_boundary(offset.saturating_add(limit));
        item["text"] = json!(text.get(offset..end).context("Invalid cursor")?);
        return Ok((end < text.len()).then_some(end));
    }
    if meta["thread"].is_null() && !matches!(item["status"].as_str(), Some("sent" | "answered")) {
        return Ok(None);
    }
    let (path, expected) = body_file(entry, meta, item)?;
    let expected = expected.as_u64().context("Missing length")?;
    let mut file = File::open(path)?;
    ensure!(
        file.metadata()?.len() == expected && offset as u64 <= expected,
        "Missing text"
    );
    file.seek(SeekFrom::Start(offset as u64))?;
    let mut bytes = vec![0; limit.min(expected as usize - offset)];
    file.read_exact(&mut bytes)?;
    let text = match std::str::from_utf8(&bytes) {
        Ok(s) => s,
        Err(e) if e.error_len().is_none() && offset + bytes.len() < expected as usize => {
            std::str::from_utf8(&bytes[..e.valid_up_to()])?
        }
        Err(e) => return Err(e.into()),
    };
    let end = offset + text.len();
    item["text"] = json!(text);
    Ok((end < expected as usize).then_some(end))
}

fn message_page(entry: &store::Entry, meta: &Value, args: &Value) -> Result<Value> {
    let mut result = if meta["thread"].is_string() {
        super::thread::details(meta)
    } else {
        json!({"conclusion":meta["conclusion"]})
    };
    let (start, offset) = args["cursor"]
        .as_str()
        .unwrap_or("0:0")
        .split_once(':')
        .context("Invalid cursor")?;
    let start = start.parse::<usize>()?;
    let mut offset = offset.parse::<usize>()?;
    let mut page = Vec::new();
    let mut remaining = 32 << 10;
    result["next_cursor"] = Value::Null;
    for mut item in messages(entry, meta, start)? {
        let pos = item["index"].as_u64().context("Missing message index")? as usize;
        if pos < start {
            continue;
        }
        if pos != start {
            offset = 0
        }
        if remaining < 4 {
            result["next_cursor"] = json!(format!("{pos}:0"));
            break;
        }
        let next = read_part(entry, meta, &mut item, offset, remaining).unwrap_or_else(|_| {
            item["status"] = json!("missing");
            None
        });
        remaining = remaining.saturating_sub(serde_json::to_vec(&item)?.len());
        page.push(item);
        if let Some(byte) = next {
            result["next_cursor"] = json!(format!("{pos}:{byte}"));
            break;
        }
        offset = 0;
    }
    result["items"] = Value::Array(page);
    Ok(result)
}
