use super::{Change, Reason};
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

pub(crate) fn comments(text: &str) -> Vec<&str> {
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
) -> Result<(String, &'static str), Reason> {
    let entry =
        toml::from_str::<Table>(block).map_err(|_| Reason::UnsafeEdit)?[SERVERS][name].clone();
    let mut expected: Table = toml::from_str(text).map_err(|error| {
        if error.message() == "duplicate key" {
            Reason::DuplicateKey
        } else {
            Reason::InvalidToml
        }
    })?;
    let servers = expected
        .entry(SERVERS)
        .or_insert_with(|| Table::new().into())
        .as_table_mut()
        .ok_or(Reason::UnsafeEdit)?;
    let (result, change) = match servers.insert(name.into(), entry.clone()) {
        Some(old) if old == entry => return Ok((text.into(), "unchanged")),
        Some(old) => (
            splice_in_order(text, name, block, Some(&old)).ok_or(Reason::UnsafeEdit)?,
            Change::Replace,
        ),
        None => {
            let appended = append(text, block);
            // An inline server table cannot be extended by a header.
            let result = if toml::from_str::<Table>(&appended).is_ok() {
                appended
            } else {
                splice_in_order(text, name, block, None).ok_or(Reason::UnsafeEdit)?
            };
            (result, Change::Add)
        }
    };
    // Only write if the edit changed exactly the intended entry.
    if !toml::from_str::<Table>(&result).is_ok_and(|table| table == expected)
        || !lost_comments(text, &result).is_empty()
    {
        return Err(Reason::UnsafeEdit);
    }
    Ok((result, change.status(update)?))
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
    edit(text, name, block, false, append)
        .ok()
        .map(|(result, _)| result)
}

/// Collect the parts of the text that hold `table`: from each of its headers to
/// the last setting below it, or a setting alone when its header is not part of
/// the table. `own` takes the settings below the header that `table` is part of.
fn parts(table: &toml_edit::Table, own: &mut Vec<Range<usize>>, found: &mut Vec<Range<usize>>) {
    if table.is_dotted() {
        return settings(table, own, found);
    }
    let mut below = vec![];
    settings(table, &mut below, found);
    match table.span().filter(|_| !table.is_implicit()) {
        Some(header) => {
            let end = below
                .iter()
                .map(|part| part.end)
                .fold(header.end, usize::max);
            found.push(header.start..end);
        }
        None => found.append(&mut below),
    }
}

fn settings(table: &toml_edit::Table, own: &mut Vec<Range<usize>>, found: &mut Vec<Range<usize>>) {
    for (key, item) in table.iter() {
        match item {
            Item::Table(table) => parts(table, own, found),
            Item::ArrayOfTables(tables) => tables.iter().for_each(|table| parts(table, own, found)),
            _ => {
                let key = table.key(key).and_then(Key::span);
                own.extend(
                    key.zip(item.span())
                        .map(|(key, value)| key.start..value.end),
                );
            }
        }
    }
}

fn without_line_end(text: &str) -> Option<&str> {
    let line = text.strip_suffix('\n')?;
    Some(line.strip_suffix('\r').unwrap_or(line))
}

/// Where the line that holds `index` starts.
fn line_start(text: &str, index: usize) -> usize {
    text[..index].rfind('\n').map_or(0, |end| end + 1)
}

/// The comments in `lines` with their own line ends, and with their indentation
/// where nothing else precedes them.
pub(crate) fn comment_lines(lines: &str) -> String {
    toml_parser::Source::new(lines)
        .lex()
        .filter(|token| token.kind() == toml_parser::lexer::TokenKind::Comment)
        .filter_map(|token| {
            let comment = token.span().start();
            let line = line_start(lines, comment);
            let blank = lines[line..comment].trim().is_empty();
            lines[if blank { line } else { comment }..]
                .split_inclusive('\n')
                .next()
        })
        .collect()
}

/// The source ranges belonging to a table, including its nested tables.
pub(crate) fn table_parts(entry: &toml_edit::Table) -> Vec<Range<usize>> {
    let (mut own, mut found) = (vec![], vec![]);
    parts(entry, &mut own, &mut found);
    found.append(&mut own);
    found.sort_by_key(|part| part.start);
    found
}

pub(crate) fn whole_lines(text: &str, part: &Range<usize>) -> Range<usize> {
    let start = line_start(text, part.start);
    let end = text[part.end..]
        .find('\n')
        .map_or(text.len(), |index| part.end + index + 1);
    start..end
}

/// Cut the entry out of the text it is written in, leaving its comments. `None`
/// when it is part of an inline table.
fn cut(text: &str, name: &str) -> Option<String> {
    let doc = Document::parse(text).ok()?;
    let entry = doc.get(SERVERS)?.get(name)?.as_table()?;
    let header = entry.span()?.start;
    let mut result = text.to_owned();
    for part in table_parts(entry).into_iter().rev() {
        let Range { start, end } = whole_lines(text, &part);
        let kept = comment_lines(&text[start..end]);
        let last = part.start == header && result.len() == end;
        // The empty line that `add` or the person put before it goes as well, or
        // the line end that `add` gave to a text without one.
        let before = without_line_end(&text[..start])
            .filter(|before| kept.is_empty() && (last || before.ends_with('\n')));
        // A later part may have taken the line end of this one.
        let end = end.min(result.len());
        result.replace_range(before.map_or(start, str::len)..end, &kept);
    }
    Some(result)
}

/// Remove the entry with everything in it, without changing anything else.
pub(crate) fn remove(text: &str, name: &str) -> Option<String> {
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
    cut(text, name).filter(valid).or_else(|| {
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
    let path = home.join("config.toml");
    if super::link_escapes_project(&home, project) {
        return Err(Reason::OutsideProject.at(&path).into());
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
    super::edit_file(&path, |bytes| {
        let text = std::str::from_utf8(bytes).map_err(|_| Reason::InvalidToml.at(&path))?;
        edit(text, NAME, &block, update, append).map_err(|reason| reason.at(&path).into())
    })
}
