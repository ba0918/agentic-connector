use crate::{NAME, storage};
use anyhow::{Context, Result};
use std::{
    env,
    ops::Range,
    path::{Path, PathBuf},
};
use toml::Table;
use toml_edit::{Array, Document, DocumentMut, Item, Key, Value, value};

const SERVERS: &str = "mcp_servers";

pub(crate) fn block(name: &str, command: &str, args: &[&str]) -> String {
    format!(
        "[{SERVERS}.{name}]\ncommand = {}\nargs = {}\n",
        Value::from(command),
        Array::from_iter(args.iter().copied())
    )
}

fn append(text: &str, block: &str) -> String {
    let separator = match text {
        "" => "",
        _ if text.ends_with('\n') => "\n",
        _ => "\n\n",
    };
    format!("{text}{separator}{block}")
}

fn comments(text: &str) -> Vec<&str> {
    toml_parser::Source::new(text)
        .lex()
        .filter(|token| token.kind() == toml_parser::lexer::TokenKind::Comment)
        .filter_map(|token| text.get(token.span().start()..token.span().end()))
        .collect()
}

fn lost_comments<'a>(before: &'a str, after: &str) -> Vec<&'a str> {
    let mut kept = comments(after);
    let mut lost = comments(before);
    lost.retain(|comment| match kept.iter().position(|c| c == comment) {
        Some(index) => {
            kept.swap_remove(index);
            false
        }
        None => true,
    });
    lost
}

/// Put `block`'s entry in the existing server table, keeping what surrounds it.
/// Values that `old` already holds keep their formatting and comments.
fn splice(text: &str, name: &str, block: &str, old: Option<&toml::Value>) -> Option<String> {
    let parsed = toml::from_str::<Table>(block).ok()?;
    let new_entry = &parsed[SERVERS][name];
    let desired: DocumentMut = block.parse().ok()?;
    let desired = desired[SERVERS][name].as_table()?;
    let mut doc: DocumentMut = text.parse().ok()?;
    let servers = doc.get_mut(SERVERS)?.as_table_like_mut()?;
    let Some(entry) = servers.get_mut(name).and_then(Item::as_table_like_mut) else {
        servers.insert(name, value(desired.clone().into_inline_table()));
        return Some(doc.to_string());
    };
    let extra: Vec<_> = entry
        .iter()
        .map(|(key, _)| key.to_owned())
        .filter(|key| !desired.contains_key(key))
        .collect();
    for key in extra {
        entry.remove(&key);
    }
    for (key, item) in desired {
        if old.and_then(|old| old.get(key)) == new_entry.get(key) {
            continue;
        }
        let Some(current) = entry.get_mut(key) else {
            entry.insert(key, item.clone());
            continue;
        };
        let mut new = item.as_value()?.clone();
        if let Some(old) = current.as_value() {
            *new.decor_mut() = old.decor().clone();
        }
        *current = Item::Value(new);
    }
    keep_comments(text, name, doc)
}

/// The part of `text` that holds nothing but the whole `entry`, from its own
/// header to the next one, if the entry is written that way.
fn section(text: &str, name: &str, entry: &toml::Value) -> Option<Range<usize>> {
    let doc = Document::parse(text).ok()?;
    let start = doc.get(SERVERS)?.get(name)?.as_table()?.span()?.start;
    let whole = Table::from_iter([(
        SERVERS.to_owned(),
        Table::from_iter([(name.to_owned(), entry.clone())]).into(),
    )]);
    text.get(start..)?
        .match_indices('\n')
        .map(|(index, _)| start + index + 1)
        .filter(|&end| text[end..].trim_start().starts_with('['))
        .chain([text.len()])
        .find(|&end| toml::from_str::<Table>(&text[start..end]).is_ok_and(|t| t == whole))
        .map(|end| start..end)
}

/// `toml_edit` groups dotted keys that share a prefix, so it can only write
/// back a document whose keys are not interleaved.
fn keeps_order(text: &str) -> bool {
    let lines = |text: &str| text.replace("\r\n", "\n").trim_end().to_owned();
    text.parse::<DocumentMut>()
        .is_ok_and(|doc| lines(&doc.to_string()) == lines(text))
}

/// Change only the named entry, leaving the rest in its original order.
fn splice_in_order(
    text: &str,
    name: &str,
    block: &str,
    old: Option<&toml::Value>,
) -> Option<String> {
    if let Some(range) = old.and_then(|old| section(text, name, old)) {
        let current = &text[range.clone()];
        let mut edited = splice(current, name, block, old)?;
        if current.contains("\r\n") {
            edited = edited.replace("\r\n", "\n").replace('\n', "\r\n");
        }
        return Some([&text[..range.start], &edited, &text[range.end..]].concat());
    }
    keeps_order(text).then(|| splice(text, name, block, old))?
}

/// Move comments that annotated a dropped setting above the entry, or to the
/// end of the file when the entry has no header of its own.
fn keep_comments(text: &str, name: &str, mut doc: DocumentMut) -> Option<String> {
    let edited = doc.to_string();
    let lost = lost_comments(text, &edited);
    if lost.is_empty() {
        return Some(edited);
    }
    let lost = lost.join("\n");
    let Some(table) = doc[SERVERS][name]
        .as_table_mut()
        .filter(|table| !table.is_dotted())
    else {
        return Some(append(&edited, &format!("{lost}\n")));
    };
    let decor = table.decor_mut();
    let prefix = decor.prefix().and_then(|p| p.as_str()).unwrap_or("\n");
    decor.set_prefix(format!("{prefix}{lost}\n"));
    Some(doc.to_string())
}

fn edit(
    text: &str,
    name: &str,
    block: &str,
    update: bool,
    append: impl Fn(&str, &str) -> String,
) -> Option<(String, &'static str)> {
    let entry = toml::from_str::<Table>(block).ok()?[SERVERS][name].clone();
    let mut expected: Table = toml::from_str(text).ok()?;
    let servers = expected
        .entry(SERVERS)
        .or_insert_with(|| Table::new().into())
        .as_table_mut()?;
    let (result, status) = match servers.insert(name.into(), entry.clone()) {
        Some(old) if old == entry => return Some((text.into(), "unchanged")),
        Some(_) if !update => return None,
        Some(old) => (splice_in_order(text, name, block, Some(&old))?, "updated"),
        None => {
            let appended = append(text, block);
            // An inline server table cannot be extended by a header.
            let result = if toml::from_str::<Table>(&appended).is_ok() {
                appended
            } else {
                splice_in_order(text, name, block, None)?
            };
            (result, "added")
        }
    };
    // Only write if the edit changed exactly the intended entry.
    (toml::from_str::<Table>(&result).ok()? == expected && lost_comments(text, &result).is_empty())
        .then_some((result, status))
}

/// The current entry, or `None` when the text is not a usable settings file.
pub(crate) fn entry(text: &str, name: &str) -> Option<Option<toml::Value>> {
    let settings: Table = toml::from_str(text).ok()?;
    match settings.get(SERVERS) {
        Some(servers) => Some(servers.as_table()?.get(name).cloned()),
        None => Some(None),
    }
}

/// Add `block` so that `remove` can restore the original bytes. Exactly one
/// separating newline works whether or not the original ended with one.
pub(crate) fn add(text: &str, name: &str, block: &str) -> Option<String> {
    let append = |text: &str, block: &str| {
        let separator = if text.is_empty() { "" } else { "\n" };
        format!("{text}{separator}{block}")
    };
    edit(text, name, block, false, append).map(|(result, _)| result)
}

/// Collect the lines of `table`: its header with everything up to the next one,
/// or each setting when a header elsewhere covers it.
fn regions(table: &toml_edit::Table, found: &mut Vec<Range<usize>>) {
    let mut own = vec![];
    for (key, item) in table.iter() {
        match item {
            Item::Table(table) if table.is_dotted() => regions(table, &mut own),
            Item::Table(table) => regions(table, found),
            _ => {
                let start = table.key(key).and_then(Key::span);
                own.extend(
                    start
                        .zip(item.span())
                        .map(|(key, value)| key.start..value.end),
                );
            }
        }
    }
    let header = table
        .span()
        .filter(|_| !table.is_dotted() && !table.is_implicit());
    match header {
        Some(header) => {
            let end = own
                .iter()
                .map(|range| range.end)
                .fold(header.end, usize::max);
            found.push(header.start..end);
        }
        None => found.append(&mut own),
    }
}

/// Cut the table `key` out of the entry, leaving only its comments.
fn without_table(text: &str, name: &str, key: &str) -> Option<String> {
    let doc = Document::parse(text).ok()?;
    let entry = doc.get(SERVERS)?.get(name)?.as_table_like()?;
    let mut found = vec![];
    match entry.get(key)? {
        Item::Table(table) => regions(table, &mut found),
        item => found.push(entry.key(key)?.span()?.start..item.span()?.end),
    }
    found.sort_by_key(|range| range.start);
    let mut result = text.to_owned();
    for range in found.into_iter().rev() {
        let mut start = text[..range.start].rfind('\n').map_or(0, |index| index + 1);
        let end = text[range.end..]
            .find('\n')
            .map_or(text.len(), |index| range.end + index + 1);
        let kept: String = comments(&text[start..end])
            .iter()
            .map(|comment| format!("{comment}\n"))
            .collect();
        if kept.is_empty() {
            // The empty line that separated the table goes with it.
            let before = &text[..start];
            let line = before.strip_suffix('\n').unwrap_or(before);
            let line = line.strip_suffix('\r').unwrap_or(line);
            if line.ends_with('\n') {
                start = line.len();
            }
        }
        result.replace_range(start..end, &kept);
    }
    Some(result)
}

/// Remove the entry `block` describes, together with its table `extra` if there
/// is one, without changing anything else.
pub(crate) fn remove(text: &str, name: &str, block: &str, extra: &str) -> Option<String> {
    let without = |text: &str| {
        let mut settings: Table = toml::from_str(text).ok()?;
        if let Some(servers) = settings.get_mut(SERVERS) {
            let servers = servers.as_table_mut()?;
            servers.remove(name);
            if servers.is_empty() {
                settings.remove(SERVERS);
            }
        }
        Some(settings)
    };
    let expected = without(text)?;
    let valid = |result: &String| {
        entry(result, name) == Some(None)
            && without(result).as_ref() == Some(&expected)
            && lost_comments(text, result).is_empty()
    };
    let plain = without_table(text, name, extra);
    let plain = plain.as_deref().unwrap_or(text);
    let cut = plain.match_indices(block).map(|(start, _)| {
        let (mut before, after) = (&plain[..start], &plain[start + block.len()..]);
        if before.ends_with("\n\n") || after.is_empty() {
            before = before.strip_suffix('\n').unwrap_or(before);
        }
        [before, after].concat()
    });
    cut.into_iter().find(valid).or_else(|| {
        let mut doc: DocumentMut = text.parse().ok()?;
        doc.get_mut(SERVERS)?.as_table_like_mut()?.remove(name)?;
        Some(doc.to_string()).filter(|result| keeps_order(text) && valid(result))
    })
}

pub(crate) fn home() -> Result<PathBuf> {
    Ok(match env::var_os("CODEX_HOME").filter(|s| !s.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => storage::home()?.join(".codex"),
    })
}

pub(super) fn install(exe: &Path, project: Option<&Path>, update: bool) -> Result<&'static str> {
    let home = match project {
        Some(base) => base.join(".codex"),
        None => home()?,
    };
    if super::link_escapes_project(&home, project) {
        return Ok("conflict");
    }
    let mut args = vec!["serve"];
    if let Some(dir) = project {
        args.extend([
            "--project",
            dir.to_str().context("Project path must be UTF-8")?,
        ]);
    }
    let block = block(
        NAME,
        exe.to_str().context("Executable path must be UTF-8")?,
        &args,
    );
    super::edit_file(&home.join("config.toml"), |bytes| {
        Ok(std::str::from_utf8(bytes)
            .ok()
            .and_then(|text| edit(text, NAME, &block, update, append)))
    })
}
