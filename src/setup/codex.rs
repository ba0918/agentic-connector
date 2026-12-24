use crate::{NAME, storage};
use anyhow::{Context, Result};
use std::{
    env,
    ops::Range,
    path::{Path, PathBuf},
};
use toml::Table;
use toml_edit::{Array, Document, DocumentMut, Item, Value, value};

const SERVERS: &str = "mcp_servers";

fn block(command: &str, args: &[&str]) -> String {
    format!(
        "[{SERVERS}.{NAME}]\ncommand = {}\nargs = {}\n",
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
fn splice(text: &str, block: &str, old: Option<&toml::Value>) -> Option<String> {
    let parsed = toml::from_str::<Table>(block).ok()?;
    let new_entry = &parsed[SERVERS][NAME];
    let desired: DocumentMut = block.parse().ok()?;
    let desired = desired[SERVERS][NAME].as_table()?;
    let mut doc: DocumentMut = text.parse().ok()?;
    let servers = doc.get_mut(SERVERS)?.as_table_like_mut()?;
    let Some(entry) = servers.get_mut(NAME).and_then(Item::as_table_like_mut) else {
        servers.insert(NAME, value(desired.clone().into_inline_table()));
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
    keep_comments(text, doc)
}

/// The part of `text` that holds nothing but the whole `entry`, from its own
/// header to the next one, if the entry is written that way.
fn section(text: &str, entry: &toml::Value) -> Option<Range<usize>> {
    let doc = Document::parse(text).ok()?;
    let start = doc.get(SERVERS)?.get(NAME)?.as_table()?.span()?.start;
    let whole = Table::from_iter([(
        SERVERS.to_owned(),
        Table::from_iter([(NAME.to_owned(), entry.clone())]).into(),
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

/// Change only the connector's entry, leaving the rest in its original order.
fn splice_in_order(text: &str, block: &str, old: Option<&toml::Value>) -> Option<String> {
    if let Some(range) = old.and_then(|old| section(text, old)) {
        let current = &text[range.clone()];
        let mut edited = splice(current, block, old)?;
        if current.contains("\r\n") {
            edited = edited.replace("\r\n", "\n").replace('\n', "\r\n");
        }
        return Some([&text[..range.start], &edited, &text[range.end..]].concat());
    }
    keeps_order(text).then(|| splice(text, block, old))?
}

/// Move comments that annotated a dropped setting above the entry, or to the
/// end of the file when the entry has no header of its own.
fn keep_comments(text: &str, mut doc: DocumentMut) -> Option<String> {
    let edited = doc.to_string();
    let lost = lost_comments(text, &edited);
    if lost.is_empty() {
        return Some(edited);
    }
    let lost = lost.join("\n");
    let Some(table) = doc[SERVERS][NAME]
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

fn edit(text: &str, block: &str, update: bool) -> Option<(String, &'static str)> {
    let entry = toml::from_str::<Table>(block).ok()?[SERVERS][NAME].clone();
    let mut expected: Table = toml::from_str(text).ok()?;
    let servers = expected
        .entry(SERVERS)
        .or_insert_with(|| Table::new().into())
        .as_table_mut()?;
    let (result, status) = match servers.insert(NAME.into(), entry.clone()) {
        Some(old) if old == entry => return Some((text.into(), "unchanged")),
        Some(_) if !update => return None,
        Some(old) => (splice_in_order(text, block, Some(&old))?, "updated"),
        None => {
            let appended = append(text, block);
            // An inline server table cannot be extended by a header.
            let result = if toml::from_str::<Table>(&appended).is_ok() {
                appended
            } else {
                splice_in_order(text, block, None)?
            };
            (result, "added")
        }
    };
    // Only write if the edit changed exactly the intended entry.
    (toml::from_str::<Table>(&result).ok()? == expected && lost_comments(text, &result).is_empty())
        .then_some((result, status))
}

pub(super) fn install(exe: &Path, project: Option<&Path>, update: bool) -> Result<&'static str> {
    let home = match project {
        Some(base) => base.join(".codex"),
        None => match env::var_os("CODEX_HOME").filter(|s| !s.is_empty()) {
            Some(dir) => PathBuf::from(dir),
            None => storage::home()?.join(".codex"),
        },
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
        exe.to_str().context("Executable path must be UTF-8")?,
        &args,
    );
    super::edit_file(&home.join("config.toml"), |bytes| {
        Ok(std::str::from_utf8(bytes)
            .ok()
            .and_then(|text| edit(text, &block, update)))
    })
}
