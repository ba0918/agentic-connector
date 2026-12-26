mod codex;

use super::{BASE, EditError, ID, Product};
use crate::{
    Value, json,
    json_input::{self, ValueError},
    setup,
};
use anyhow::{Context, Result, ensure};
use jsonc_parser::{
    Scanner, ast,
    common::{Range, Ranged},
    tokens::Token,
};
use std::{collections::BTreeSet, ops::Range as Span, path::Path};

/// Containers created by enable. Older installations have no record.
pub(super) type Created = Option<BTreeSet<String>>;
pub(super) const FILE: &str = "file";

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

// Append before any trailing whitespace or JSONC comma. Removing the same
// entry then restores the original bytes, even for an empty container.
fn push(text: &mut String, container: Range, last: Option<Range>, item: &str) {
    match last {
        Some(last) => text.insert_str(last.end, &format!(", {item}")),
        None => text.insert_str(container.start + 1, item),
    }
}

fn cut(items: &[impl Ranged], index: usize) -> Span<usize> {
    match (index.checked_sub(1), items.get(index + 1)) {
        (Some(previous), _) => items[previous].end()..items[index].end(),
        (None, Some(next)) => items[0].start()..next.start(),
        (None, None) => items[0].start()..items[0].end(),
    }
}

fn array_index(list: &[Value], item: &Value) -> Result<Option<usize>> {
    let mut found = None;
    for (index, value) in list.iter().enumerate() {
        if value == item {
            ensure!(
                found.is_none(),
                EditError::conflict("duplicate messaging entry in array")
            );
            found = Some(index);
        } else {
            let raw = value.to_string();
            ensure!(
                !raw.contains(BASE) && !raw.contains("mcp__agentic-message__"),
                EditError::conflict("unexpected or edited messaging entry in array")
            );
        }
    }
    Ok(found)
}

// Do not include parser diagnostics or user-supplied keys in errors.
fn parse(text: &str, jsonc: bool) -> Result<ast::Value<'_>> {
    json_input::parse(text, jsonc).map_err(|status| {
        EditError {
            status,
            detail: "conflict: cannot parse JSON".into(),
        }
        .into()
    })
}

fn settings_value(parsed: &ast::Value<'_>) -> Result<Value> {
    json_input::unique_value(parsed).map_err(|reason| match reason {
        ValueError::DuplicateKey => EditError::conflict("duplicate key in JSON").into(),
        ValueError::InvalidNumber => EditError::conflict("cannot parse JSON number").into(),
    })
}

fn check_annotations(raw: &str) -> Result<()> {
    let collect = jsonc_parser::CollectOptions {
        comments: jsonc_parser::CommentCollectionStrategy::Separate,
        tokens: false,
    };
    let parsed = jsonc_parser::parse_to_ast(raw, &collect, &Default::default())?;
    ensure!(
        parsed.comments.is_none_or(|comments| comments.is_empty()),
        "conflict: annotated array"
    );
    Ok(())
}

#[derive(Clone, Copy)]
enum Setting<'a> {
    Server,
    Title,
    Array(&'a [&'a str]),
}

impl Setting<'_> {
    fn keys(&self) -> &[&str] {
        match self {
            Self::Server => &["mcpServers", ID],
            Self::Title => &["title"],
            Self::Array(keys) => keys,
        }
    }

    // Only the missing part of the path is serialized.
    fn addition(&self, missing: &[&str], item: &Value, created: &mut Created) -> String {
        let (containers, mut value) = match self {
            Self::Array(_) => (missing, format!("[{item}]")),
            _ => (&missing[..missing.len() - 1], item.to_string()),
        };
        if !containers.is_empty() {
            created
                .get_or_insert_default()
                .extend(containers.iter().map(|k| k.to_string()));
        }
        for key in missing[1..].iter().rev() {
            value = format!("{{\"{key}\": {value}}}");
        }
        format!("\"{}\": {value}", missing[0])
    }
}

fn cut_element(
    text: &str,
    list: &ast::Array<'_>,
    index: usize,
    property: Option<Span<usize>>,
) -> Result<Span<usize>> {
    let mut span = cut(&list.elements, index);
    if list.elements.len() > 1 {
        return Ok(span);
    }
    if let Some(property) = property {
        // Preserve comments beside the plugins key. The array itself was
        // checked for annotations before requesting this edit.
        let before = &text[property.start..list.start()];
        let after = &text[list.end()..property.end];
        if !before.contains('/') && !after.contains('/') {
            if before.contains(',') || after.contains(',') {
                return Ok(property);
            }
            // A sole property followed by a JSONC comma must stay in place.
            let mut tail = Scanner::new(&text[property.end..], &Default::default());
            while let Some(token) = tail.scan()? {
                match token {
                    Token::CommentBlock(_) | Token::CommentLine(_) => continue,
                    Token::CloseBrace => return Ok(property),
                    _ => break,
                }
            }
        }
    }
    // A lone JSONC element may have a trailing comma.
    if let Some(comma) = text[span.end..list.end()].find(',') {
        span.end += comma + 1;
    }
    Ok(span)
}

fn update(
    text: &mut String,
    setting: Setting<'_>,
    item: &Value,
    action: Action,
    created: &mut Created,
) -> Result<bool> {
    let keys = setting.keys();
    let jsonc = keys == ["plugins"];
    let parsed = parse(text, jsonc)?;
    let data = settings_value(&parsed)?;
    let mut current = &data;
    let mut node = &parsed;
    let mut property = None;
    let was_created = |key: &str| created.as_ref().is_some_and(|names| names.contains(key));
    for (depth, key) in keys.iter().enumerate() {
        let object = node.as_object().with_context(|| {
            if depth == 0 {
                EditError::conflict("settings must be a JSON object")
            } else {
                EditError::conflict(format_args!("{} must be an object", keys[depth - 1]))
            }
        })?;
        let Some(index) = object
            .properties
            .iter()
            .position(|p| p.name.as_str() == *key)
        else {
            if action == Action::Enable {
                let addition = setting.addition(&keys[depth..], item, created);
                let last = object.properties.last().map(Ranged::range);
                let range = object.range();
                push(text, range, last, &addition);
            }
            return Ok(false);
        };
        // Remove an enclosing property only if we created it and it will
        // have no children left.
        if depth == 0 || object.properties.len() > 1 || !was_created(keys[depth - 1]) {
            property = Some(cut(&object.properties, index));
        }
        node = &object.properties[index].value;
        current = &current[key];
    }
    let property = property.context("conflict: cannot locate settings property")?;
    let span = match setting {
        Setting::Title if current != item => {
            ensure!(
                action == Action::Inspect,
                "conflict: existing agy title command"
            );
            return Ok(false);
        }
        Setting::Server | Setting::Title => {
            ensure!(
                current == item,
                EditError::conflict("a different agentic-message server entry exists")
            );
            if action != Action::Disable {
                return Ok(true);
            }
            property
        }
        Setting::Array(_) => {
            let expected =
                || EditError::conflict(format_args!("{} must be an array", keys.join(".")));
            let list = node.as_array().with_context(expected)?;
            let index = array_index(current.as_array().with_context(expected)?, item)
                .with_context(|| keys.join("."))?;
            if action
                .desired()
                .is_none_or(|install| install == index.is_some())
            {
                return Ok(index.is_some());
            }
            if jsonc {
                check_annotations(list.text(text))?;
            }
            let Some(index) = index else {
                let last = list.elements.last().map(Ranged::range);
                let range = list.range();
                push(text, range, last, &item.to_string());
                return Ok(false);
            };
            let remove = was_created(keys[keys.len() - 1]).then_some(property);
            cut_element(text, list, index, remove)?
        }
    };
    text.replace_range(span, "");
    Ok(true)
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
    let mut added = None;
    let containers = if action == Action::Enable {
        &mut added
    } else {
        &mut *created
    };
    let found = match product {
        Product::Dsh => return cordis_patch(old, &entry, action),
        Product::Codex if path.ends_with("config.toml") => {
            return codex::server(old, dir, path, action);
        }
        Product::Codex => return codex::hooks(current, &entry, action, created),
        Product::Opencode => update(
            &mut text,
            Setting::Array(&["plugins"]),
            &json!(dir),
            action,
            containers,
        )?,
        Product::Claude if path.ends_with(".claude.json") => update(
            &mut text,
            Setting::Server,
            &json!({"command":"node","args":[entry],"type":"stdio"}),
            action,
            containers,
        )?,
        Product::Agy if path.ends_with("mcp_config.json") => update(
            &mut text,
            Setting::Server,
            &json!({"command":"node","args":[entry]}),
            action,
            containers,
        )?,
        Product::Agy => {
            let title =
                json!({"type":"command","command":format!("node {} title", quoted(&entry)?)});
            update(&mut text, Setting::Title, &title, action, containers)?
        }
        Product::Claude => claude_hooks(&mut text, &entry, action, containers)?,
    };
    if action == Action::Enable && !found {
        *created = added;
    }
    Ok((text, found))
}
fn cordis_patch(old: &str, entry: &Path, action: Action) -> Result<(String, bool)> {
    let patch = format!("- insert:\n    - id: {ID}\n      name: {}", json!(entry));
    let mut rows = setup::dsh::parse_rows(old).map_err(|reason| match reason {
        setup::Reason::InvalidYaml => EditError::conflict("cannot parse YAML"),
        setup::Reason::DuplicateKey => EditError::conflict("duplicate key in YAML"),
        _ => EditError::conflict(
            "unsupported YAML patch, expected a single sequence without aliases",
        ),
    })?;
    let row = setup::dsh::rows(&patch)
        .and_then(|mut v| v.pop())
        .context("invalid patch")?;
    let found = rows.contains(&row);
    let Some(install) = action.desired() else {
        return Ok((old.to_owned(), found));
    };
    let rest = old.replacen(&patch, "", 1);
    ensure!(
        !rest.contains(ID) && !rest.contains(BASE),
        "conflict: duplicate or edited agentic-message patch"
    );
    let mut text = old.to_owned();
    if install != found {
        if install {
            rows.push(row);
            text = format!("{}\n{patch}\n", if old.trim() == "[]" { "" } else { old });
        } else {
            rows.retain(|v| v != &row);
            text = rest;
        }
        ensure!(
            setup::dsh::rows(&text).as_ref() == Some(&rows),
            "conflict: cannot safely edit the YAML patch without changing other entries"
        );
    }

    Ok((text, found))
}
/// `path` as one word of a shell command.
fn quoted(path: &Path) -> Result<String> {
    let path = path.to_str().context("invalid path")?;
    Ok(format!("'{}'", path.replace('\'', "'\\''")))
}
fn hook_command(entry: &Path) -> Result<String> {
    Ok(format!("node {} hook", quoted(entry)?))
}
fn claude_hooks(
    text: &mut String,
    entry: &Path,
    action: Action,
    created: &mut Created,
) -> Result<bool> {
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
        present.push(update(
            text,
            Setting::Array(&["hooks", event]),
            &hook,
            action,
            created,
        )?);
    }
    present.push(update(
        text,
        Setting::Array(&["permissions", "allow"]),
        &json!("mcp__agentic-message__*"),
        action,
        created,
    )?);
    ensure!(
        present.iter().all(|p| *p == present[0]),
        "conflict: partial hooks"
    );

    Ok(present[0])
}
