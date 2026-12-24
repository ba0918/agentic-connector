mod codex;
pub(super) use codex::{Created, FILE};

use super::{BASE, ID, Product};
use crate::{
    Value, json,
    json_input::{parse, unique},
    setup,
};
use anyhow::{Context, Result, ensure};
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Inspect,
    Enable,
    Disable,
}

impl Action {
    fn desired(self) -> Option<bool> {
        match self {
            Self::Inspect => None,
            Self::Enable => Some(true),
            Self::Disable => Some(false),
        }
    }
}

fn update_array(text: &mut String, keys: &[&str], item: &Value, action: Action) -> Result<bool> {
    let install = action.desired();
    let parsed = parse(text, true)?;
    let data = unique(&parsed).context("conflict")?;
    let mut node = &data;
    for key in keys {
        ensure!(node.is_object(), "conflict");
        let Some(next) = node.get(key) else {
            if install == Some(true) {
                setup::edit(text, keys, &json!([item]))?;
            }
            return Ok(false);
        };
        node = next;
    }
    let list = node.as_array().context("conflict")?;
    let mut kept = vec![];
    let mut found = false;
    for value in list {
        if value == item {
            ensure!(!found, "conflict");
            found = true;
        } else {
            let raw = value.to_string();
            ensure!(
                !raw.contains(BASE) && !raw.contains("mcp__agentic-message__"),
                "conflict"
            );
            kept.push(value);
        }
    }
    if let Some(install) = install
        && install != found
    {
        if install {
            kept.push(item);
        }
        // An array rewrite must not discard anyone's JSONC annotations.
        let mut node = &parsed;
        for key in keys {
            node = &node
                .as_object()
                .context("conflict")?
                .get(key)
                .context("conflict")?
                .value;
        }
        use jsonc_parser::common::Ranged;
        let range = node.range();
        let raw = &text[range.start..range.end];
        let collect = jsonc_parser::CollectOptions {
            comments: jsonc_parser::CommentCollectionStrategy::Separate,
            tokens: false,
        };
        let parsed = jsonc_parser::parse_to_ast(raw, &collect, &Default::default())?;
        ensure!(
            parsed.comments.is_none_or(|comments| comments.is_empty()),
            "conflict: annotated array"
        );
        setup::edit(text, keys, &json!(kept))?;
    }
    Ok(found)
}

pub(super) fn evaluate(
    product: Product,
    dir: &Path,
    path: &Path,
    current: Option<&str>,
    action: Action,
    created: &mut Created,
) -> Result<(String, bool)> {
    let entry = dir.join("index.js");
    let old = current.unwrap_or_default();
    let mut text = if old.trim().is_empty() {
        "{}".to_string()
    } else {
        old.to_string()
    };
    let found = match product {
        Product::Dsh => return cordis_patch(old, &entry, action),
        Product::Codex if path.ends_with("config.toml") => {
            return codex::server(old, dir, path, action);
        }
        Product::Codex => return codex::hooks(current, &entry, action, created),
        Product::Opencode => update_array(&mut text, &["plugins"], &json!(dir), action)?,
        Product::Claude if path.ends_with(".claude.json") => server(
            &mut text,
            json!({"command":"node","args":[entry],"type":"stdio"}),
            action,
        )?,
        Product::Agy if path.ends_with("mcp_config.json") => {
            server(&mut text, json!({"command":"node","args":[entry]}), action)?
        }
        Product::Agy => agy_title(&mut text, &entry, action)?,
        Product::Claude => claude_hooks(&mut text, &entry, action)?,
    };
    Ok((text, found))
}
fn cordis_patch(old: &str, entry: &Path, action: Action) -> Result<(String, bool)> {
    let patch = format!("- insert:\n    - id: {ID}\n      name: {}", json!(entry));
    let mut rows = setup::dsh::rows(old).context("conflict")?;
    let row = setup::dsh::rows(&patch)
        .and_then(|mut v| v.pop())
        .context("invalid patch")?;
    let found = rows.contains(&row);
    let Some(install) = action.desired() else {
        return Ok((old.to_owned(), found));
    };
    let rest = old.replacen(&patch, "", 1);
    ensure!(!rest.contains(ID) && !rest.contains(BASE), "conflict");
    let mut text = old.to_owned();
    if install != found {
        if install {
            rows.push(row);
            text = format!("{}\n{patch}\n", if old.trim() == "[]" { "" } else { old });
        } else {
            rows.retain(|v| v != &row);
            text = rest;
        }
        ensure!(setup::dsh::rows(&text).as_ref() == Some(&rows), "conflict");
    }

    Ok((text, found))
}
fn agy_title(text: &mut String, entry: &Path, action: Action) -> Result<bool> {
    let mut data = unique(&parse(text, false)?).context("conflict")?;
    let settings = data.as_object_mut().context("conflict")?;
    let title = json!({"type":"command","command":format!("node {} title", quoted(entry)?)});
    let found = settings.get("title") == Some(&title);
    if let Some(install) = action.desired() {
        ensure!(
            found || !settings.contains_key("title"),
            "conflict: existing agy title command"
        );
        if install != found {
            if install {
                settings.insert("title".into(), title);
            } else {
                settings.remove("title");
            }
            *text = serde_json::to_string_pretty(&data)?;
        }
    }
    Ok(found)
}

fn server(text: &mut String, item: Value, action: Action) -> Result<bool> {
    let mut data = unique(&parse(text, false)?).context("conflict")?;
    ensure!(data.is_object(), "conflict");
    let servers = data
        .as_object_mut()
        .context("conflict")?
        .entry("mcpServers")
        .or_insert(json!({}))
        .as_object_mut()
        .context("conflict")?;
    let found = servers.contains_key(ID);
    if found {
        ensure!(servers[ID] == item, "conflict");
    }
    if let Some(install) = action.desired()
        && install != found
    {
        if install {
            servers.insert(ID.to_owned(), item);
        } else {
            servers.remove(ID);
        }
        *text = serde_json::to_string_pretty(&data)?;
    }

    Ok(found)
}
/// `path` as one word of a shell command.
fn quoted(path: &Path) -> Result<String> {
    let path = path.to_str().context("invalid path")?;
    Ok(format!("'{}'", path.replace('\'', "'\\''")))
}
fn hook_command(entry: &Path) -> Result<String> {
    Ok(format!("node {} hook", quoted(entry)?))
}
fn claude_hooks(text: &mut String, entry: &Path, action: Action) -> Result<bool> {
    parse(text, false)?;
    let cmd = hook_command(entry)?;
    let mut present = vec![];
    for event in [
        "SessionStart",
        "SessionEnd",
        "PreToolUse",
        "UserPromptSubmit",
    ] {
        let mut hook = json!({"hooks":[{"type":"command","command":cmd}]});
        if event == "PreToolUse" {
            hook["matcher"] = json!("^mcp__agentic-message__");
        }
        present.push(update_array(text, &["hooks", event], &hook, action)?);
    }
    present.push(update_array(
        text,
        &["permissions", "allow"],
        &json!("mcp__agentic-message__*"),
        action,
    )?);
    ensure!(
        present.iter().all(|p| *p == present[0]),
        "conflict: partial hooks"
    );

    Ok(present[0])
}
