use super::{Action, BASE, ID, hook_command, parse, quoted, unique};
use crate::{Value, json, setup::codex};
use anyhow::{Context, Result, ensure};
use jsonc_parser::{
    ast,
    common::{Range, Ranged},
};
use std::{collections::BTreeSet, path::Path};
use toml_edit::{InlineTable, Value as TomlValue};

const TOOLS: &str = "tools";

// Codex might not pass these variables on to MCP servers. As a precaution, name
// the directories this installation was made with, for the connector and for
// `codex queue`.
fn block(dir: &Path, path: &Path) -> Result<String> {
    let text = |path: Option<&Path>| {
        path.and_then(Path::to_str)
            .map(str::to_owned)
            .context("invalid path")
    };
    let env = InlineTable::from_iter([
        ("CODEX_HOME", text(path.parent())?),
        (
            "XDG_CONFIG_HOME",
            text(
                dir.ancestors()
                    .nth(Path::new(BASE).components().count() + 1),
            )?,
        ),
    ]);
    let entry = text(Some(&dir.join("index.js")))?;
    Ok(format!(
        "{}env ={}\n",
        codex::block(ID, "node", &[&entry]),
        TomlValue::from(env).decorated(" ", "")
    ))
}

pub(super) fn server(old: &str, dir: &Path, path: &Path, action: Action) -> Result<(String, bool)> {
    let block = block(dir, path)?;
    let mut current = codex::entry(old, ID).context("conflict")?;
    // Codex stores the approvals of single tools inside the registration.
    if let Some(toml::Value::Table(entry)) = &mut current
        && entry.get(TOOLS).is_some_and(toml::Value::is_table)
    {
        entry.remove(TOOLS);
    }
    let found = current.is_some();
    ensure!(
        !found || current == codex::entry(&block, ID).flatten(),
        "conflict"
    );
    let settings: toml::Table = toml::from_str(old).ok().context("conflict")?;
    ensure!(
        settings
            .get("hooks")
            .is_none_or(|hooks| !hooks.to_string().contains(BASE)),
        "conflict: messaging hooks in config.toml"
    );
    let text = match (action, found) {
        (Action::Enable, false) => codex::add(old, ID, &block).context("conflict")?,
        (Action::Disable, true) => codex::remove(old, ID, &block, TOOLS).context("conflict")?,
        _ => old.to_owned(),
    };
    Ok((text, found))
}

/// What enabling had to create around its hooks: the file, the `hooks` object
/// and the events. `None` when an earlier version did not record it.
pub(in super::super) type Created = Option<BTreeSet<String>>;
pub(in super::super) const FILE: &str = "file";
const HOOKS: &str = "hooks";

fn property<'a>(object: &'a ast::Object<'a>, name: &str) -> Option<&'a ast::ObjectProp<'a>> {
    object.properties.iter().find(|p| p.name.as_str() == name)
}

// Splice text instead of writing values back. Codex users share this file with
// other hooks, whose order and formatting must survive.
fn push(text: &mut String, container: Range, last: Option<Range>, item: &str) {
    match last {
        Some(last) => text.insert_str(last.end, &format!(", {item}")),
        None => text.insert_str(container.start + 1, item),
    }
}

fn cut(text: &mut String, items: &[Range], index: usize) {
    let range = match (index.checked_sub(1), items.get(index + 1)) {
        (Some(previous), _) => items[previous].end..items[index].end,
        (None, Some(next)) => items[0].start..next.start,
        (None, None) => items[0].start..items[0].end,
    };
    text.replace_range(range, "");
}

fn add(text: &mut String, event: &str, hook: &Value) -> Result<()> {
    let source = text.clone();
    let parsed = parse(&source, false)?;
    let root = parsed.as_object().context("conflict")?;
    let last = |object: &ast::Object| object.properties.last().map(Ranged::range);
    let Some(hooks) = property(root, "hooks") else {
        let item = format!("\"hooks\": {{\"{event}\": [{hook}]}}");
        push(text, root.range(), last(root), &item);
        return Ok(());
    };
    let hooks = hooks.value.as_object().context("conflict")?;
    let Some(list) = property(hooks, event) else {
        let item = format!("\"{event}\": [{hook}]");
        push(text, hooks.range(), last(hooks), &item);
        return Ok(());
    };
    let list = list.value.as_array().context("conflict")?;
    let last = list.elements.last().map(Ranged::range);
    push(text, list.range(), last, &hook.to_string());
    Ok(())
}

/// Remove the hook, then the created containers it leaves empty.
fn remove(text: &mut String, event: &str, hook: &Value, created: &Created) -> Result<()> {
    let created = |name| created.as_ref().is_none_or(|names| names.contains(name));
    let source = text.clone();
    let parsed = parse(&source, false)?;
    let root = parsed.as_object().context("conflict")?;
    let hooks = property(root, "hooks").context("conflict")?;
    let events = hooks.value.as_object().context("conflict")?;
    let list = property(events, event).context("conflict")?;
    let elements = &list.value.as_array().context("conflict")?.elements;
    let properties = |object: &ast::Object| -> Vec<Range> {
        object.properties.iter().map(Ranged::range).collect()
    };
    let (items, range) = if elements.len() > 1 || !created(event) {
        let index = elements
            .iter()
            .position(|item| unique(item).as_ref() == Some(hook))
            .context("conflict")?;
        let items: Vec<_> = elements.iter().map(Ranged::range).collect();
        cut(text, &items, index);
        return Ok(());
    } else if events.properties.len() > 1 || !created(HOOKS) {
        (properties(events), list.range())
    } else {
        (properties(root), hooks.range())
    };
    let index = items
        .iter()
        .position(|item| item.start == range.start)
        .context("conflict")?;
    cut(text, &items, index);
    Ok(())
}

// A delegated Codex may run these hooks without `node` on its PATH or without
// access to the integration, and shows every failing hook. `if` would not parse
// in every login shell.
fn quiet_hook_command(entry: &Path) -> Result<String> {
    Ok(format!(
        "command -v node >/dev/null 2>&1 && test -r {} || exit 0; {}",
        quoted(entry)?,
        hook_command(entry)?
    ))
}

pub(super) fn hooks(
    old: Option<&str>,
    entry: &Path,
    action: Action,
    created: &mut Created,
) -> Result<(String, bool)> {
    let command = quiet_hook_command(entry)?;
    // Codex cuts a longer SessionEnd timeout to 3 seconds and warns each time.
    let wanted = [
        ("SessionStart", 10),
        ("UserPromptSubmit", 10),
        ("SessionEnd", 3),
    ]
    .map(|(event, timeout)| {
        let hook = json!({"type":"command","command":command,"timeout":timeout});
        (event, json!({"hooks":[hook]}))
    });
    let mut text = old.unwrap_or("{}").to_owned();
    let data = unique(&parse(&text, false)?).context("conflict")?;
    let empty = serde_json::Map::new();
    let current = match data.as_object().context("conflict")?.get("hooks") {
        Some(hooks) => hooks.as_object().context("conflict")?,
        None => &empty,
    };
    let mut present = 0;
    for (event, list) in current {
        let hook = wanted.iter().find(|(name, _)| name == event);
        for item in list.as_array().context("conflict")? {
            if hook.is_some_and(|(_, hook)| hook == item) {
                present += 1;
            } else {
                ensure!(!item.to_string().contains(BASE), "conflict");
            }
        }
    }
    let each_once = wanted.iter().all(|(event, hook)| {
        current
            .get(*event)
            .and_then(Value::as_array)
            .is_some_and(|list| list.iter().filter(|item| *item == hook).count() == 1)
    });
    ensure!(
        present == 0 || (each_once && present == wanted.len()),
        "conflict: partial hooks"
    );
    let found = present > 0;
    if action == Action::Enable && !found {
        let events = wanted.iter().map(|(event, _)| *event);
        let mut missing: BTreeSet<_> = events.filter(|e| !current.contains_key(*e)).collect();
        if data.get(HOOKS).is_none() {
            missing.insert(HOOKS);
        }
        if old.is_none() {
            missing.insert(FILE);
        }
        *created = Some(missing.into_iter().map(str::to_owned).collect());
    }
    if action.desired().is_some_and(|install| install != found) {
        for (event, hook) in &wanted {
            if found {
                remove(&mut text, event, hook, created)?;
            } else {
                add(&mut text, event, hook)?;
            }
        }
    }
    Ok((text, found))
}
