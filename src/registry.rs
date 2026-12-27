use crate::{Value, directory, json, setup::codex, storage, tools::valid_arguments};
use anyhow::{Context, Result, ensure};
use serde_json::Map;
use std::{
    fs,
    io::{self, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
use toml_edit::{Document, InlineTable, Item, Key, Table};

pub type Agents = Map<String, Value>;

#[derive(Clone, Copy)]
enum ReadMode {
    List,
    Register,
}

impl ReadMode {
    fn invalid(&self, summary: &'static str, detail: impl std::fmt::Display) -> anyhow::Error {
        match self {
            Self::List => anyhow::anyhow!(summary),
            Self::Register => anyhow::anyhow!("{summary}{detail}"),
        }
    }
}

pub struct Registry {
    project: Option<String>,
    path: PathBuf,
}
impl Registry {
    pub fn new(project: Option<&Path>) -> Result<Self> {
        Ok(Self {
            project: project
                .map(directory)
                .transpose()?
                .map(|p| p.to_string_lossy().into_owned()),
            path: storage::config()?.join("agentic-connector/agents.toml"),
        })
    }
    fn read_text(&self, mode: ReadMode) -> Result<String> {
        // Without O_NONBLOCK, opening a FIFO waits for a writer and stalls the server.
        let mut file = match fs::OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NONBLOCK)
            .open(&self.path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
            Err(error) => return Err(error.into()),
        };
        ensure!(
            file.metadata()?.is_file(),
            mode.invalid("Invalid agent registry", ": not a regular file")
        );
        let mut text = String::new();
        file.read_to_string(&mut text)?;
        Ok(text)
    }
    fn read(&self, mode: ReadMode) -> Result<(String, Value)> {
        let text = self.read_text(mode)?;
        let data: Value = toml::from_str(&text).map_err(|error| {
            // The parser's diagnostic can include a whole line of private settings.
            let Some(prefix) = error.span().and_then(|span| text.get(..span.start)) else {
                return mode.invalid("Invalid agent registry", ": cannot parse TOML");
            };
            let line = prefix.matches('\n').count() + 1;
            let column = prefix.chars().rev().take_while(|&c| c != '\n').count() + 1;
            mode.invalid(
                "Invalid agent registry",
                format_args!(": cannot parse TOML at line {line}, column {column}"),
            )
        })?;
        for (scope, entries) in data.as_object().context("Invalid registry")? {
            let entries = entries
                .as_object()
                .ok_or_else(|| mode.invalid("Invalid scope", format_args!(" {scope:?}")))?;
            for (name, item) in entries {
                ensure!(
                    valid_arguments("register", item)
                        && item["name"] == *name
                        && item["scope"] == if scope == "user" { "user" } else { "project" },
                    mode.invalid(
                        "Invalid agent registration",
                        format_args!(" in scope {scope:?} with name {name:?}")
                    )
                );
            }
        }
        Ok((text, data))
    }
    pub fn agents(&self) -> Result<Agents> {
        let (_, mut data) = self.read(ReadMode::List)?;
        let mut entries = data
            .get_mut("user")
            .and_then(Value::as_object_mut)
            .map(std::mem::take)
            .unwrap_or_default();
        if let Some(scope) = &self.project
            && let Some(Value::Object(local)) = data.get_mut(scope)
        {
            entries.append(local);
        }
        Ok(entries)
    }
    pub async fn register_file(&self, path: &Path, update: bool) -> Result<()> {
        let mut text = String::new();
        if path == Path::new("-") {
            io::stdin().read_to_string(&mut text)?;
        } else {
            text = fs::read_to_string(path)?;
        }
        let Some(Value::Array(items)) = crate::json_input::strict_json(&text) else {
            anyhow::bail!("Expected a JSON array of register arguments with unique keys");
        };
        let mut failed = false;
        for mut item in items {
            let name = item["name"].as_str().map(str::to_owned);
            let result = if valid_arguments("register", &item) {
                // Only the operator, not a file supplied to the CLI, can authorize replacement.
                item["update"] = json!(update);
                self.register(item).await.unwrap_or_else(|error| {
                    let _ = writeln!(io::stderr(), "{}: {error}", self.path.display());
                    json!({"error":"registry_error"})
                })
            } else {
                json!({"error":"invalid_arguments"})
            };
            failed |= result == "conflict" || result.get("error").is_some();
            let row = if let Some(error) = result.get("error") {
                json!({"name":name,"error":error})
            } else {
                json!({"name":name,"status":result})
            };
            writeln!(io::stdout(), "{row}")?;
        }
        ensure!(!failed, "One or more registrations failed");
        Ok(())
    }

    pub async fn register(&self, mut item: Value) -> Result<Value> {
        let scope = if item["scope"] == "project" {
            let Some(scope) = &self.project else {
                return Ok(json!({"error":"project_required"}));
            };
            scope.as_str()
        } else {
            "user"
        };
        let update = item.as_object_mut().and_then(|o| o.remove("update")) == Some(json!(true));
        let name = item["name"].as_str().context("Missing name")?.to_owned();
        let _lock = storage::lock_async(&self.path).await?;
        let (text, mut data) = self.read(ReadMode::Register)?;
        let status = match data[scope].get(&name) {
            Some(old) if equivalent(old, &item) => return Ok(json!("unchanged")),
            Some(_) if !update => return Ok(json!("conflict")),
            Some(_) => "updated",
            None => "added",
        };
        if self.path.is_symlink() {
            return Ok(json!({"error":"registry_symlink"}));
        }
        data[scope][&name] = item;
        let Some(edited) = edit(&text, scope, &name, &data) else {
            return Ok(json!({"error":"unsafe_registry_edit"}));
        };
        storage::replace_private(&self.path, &edited)?;
        Ok(json!(status))
    }
}

/// Splice only the selected registration. Rendering the entire document can
/// regroup unrelated dotted keys and normalize line endings.
fn edit(text: &str, scope: &str, name: &str, expected: &Value) -> Option<String> {
    let doc = Document::parse(text).ok()?;
    let entries = doc.get(scope);
    let old = entries.and_then(|entries| entries.get(name));
    let item = &expected[scope][name];
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut result = text.to_owned();

    // An inline scope, as used by older registries, cannot be extended by a header.
    if let Some(entry) = old.and_then(Item::as_inline_table) {
        let mut value = toml::Value::try_from(item).ok()?.to_string();
        if entry.is_dotted() {
            let table = entries?.as_inline_table()?;
            replace_dotted(&mut result, table, name, &value)?;
        } else {
            let range = entry.span()?;
            let comments = codex::comment_lines(&text[range.clone()]);
            if !comments.is_empty() {
                value.insert_str(1, &format!("{newline}{comments}"));
            }
            result.replace_range(range, &value);
        }
    } else if let Some(table) = entries.and_then(Item::as_inline_table) {
        let value = toml::Value::try_from(item).ok()?;
        let separator = if table.is_empty() { "" } else { ", " };
        result.insert_str(
            table.span()?.start + 1,
            &format!("{} = {value}{separator}", Key::new(name)),
        );
    } else {
        let mut block = toml::to_string(&json!({(scope): {(name): item}})).ok()?;
        if newline == "\r\n" {
            block = with_crlf(&block);
        }
        let at = old
            .and_then(Item::as_table)
            .and_then(|table| cut(&mut result, table));
        if let Some(start) = at {
            result.insert_str(start, &block);
        } else {
            if !result.is_empty() {
                result.push_str(newline);
            }
            result.push_str(&block);
        }
    }
    (toml::from_str::<Value>(&result).ok()? == *expected
        && codex::comments(text) == codex::comments(&result))
    .then_some(result)
}

/// Convert only TOML line endings. Newlines inside multiline strings are data.
fn with_crlf(block: &str) -> String {
    toml_parser::Source::new(block)
        .lex()
        .map(|token| match token.kind() {
            toml_parser::lexer::TokenKind::Newline => "\r\n",
            _ => &block[token.span().start()..token.span().end()],
        })
        .collect()
}

/// Remove the old sections in reverse order so the remaining spans stay valid.
/// A header in place of dotted keys would change the scope of following keys.
fn cut(text: &mut String, table: &Table) -> Option<usize> {
    let mut next = None;
    for part in codex::table_parts(table).into_iter().rev() {
        let mut lines = codex::whole_lines(text, &part);
        // Consume separators between consecutive sections of this entry.
        if let Some(start) = next
            && text[lines.end..start].trim().is_empty()
        {
            lines.end = start;
        }
        next = Some(lines.start);
        let kept = codex::comment_lines(&text[lines.clone()]);
        text.replace_range(lines, &kept);
    }
    next.filter(|_| !table.is_dotted())
}

/// In `user = { a.name = ..., b.name = ..., a.model = ... }` the entry has no
/// braces of its own. Each later field starts after the preceding value's end.
fn replace_dotted(text: &mut String, table: &InlineTable, name: &str, value: &str) -> Option<()> {
    let mut fields = table.get_values();
    fields.sort_by_key(|(_, value)| value.span().map(|span| span.start));
    let mut previous = None;
    let mut ranges = Vec::new();
    for (keys, field) in fields {
        let end = field.span()?.end;
        if keys.first()?.get() == name {
            let start = if ranges.is_empty() {
                keys.first()?.span()?.start
            } else {
                previous?
            };
            ranges.push(start..end);
        }
        previous = Some(end);
    }
    let start = ranges.first()?.start;
    for range in ranges.into_iter().rev() {
        let comments = codex::comment_lines(&text[range.clone()]);
        text.replace_range(range, &comments);
    }
    text.insert_str(start, &format!("{} = {value}", Key::new(name)));
    Some(())
}

fn same_integer(integer: &Value, float: &Value) -> bool {
    integer
        .as_u64()
        .zip(float.as_f64())
        .is_some_and(|(i, f)| float.is_f64() && f.fract() == 0. && f as u128 == u128::from(i))
}

fn equivalent(old: &Value, item: &Value) -> bool {
    if old == item {
        return true;
    }
    let mut candidate = item.clone();
    if let Some(profiles) = candidate["profiles"].as_object_mut() {
        for (name, profile) in profiles {
            for key in ["idle", "total"] {
                let previous = &old["profiles"][name][key];
                let current = &profile[key];
                if same_integer(previous, current) || same_integer(current, previous) {
                    profile[key] = previous.clone();
                }
            }
        }
    }
    old == &candidate
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_preserves_interleaved_dotted_keys_and_checks_other_values() {
        for text in [
            "user.a.x = 1\nuser.b.x  =  2 # keep\nuser.a.y = 3\n",
            "user = { a.x = 1, b.x  =  2, a.y = 3 } # keep\n",
            "user = { a = { x = 1, # keep\n y = 3 }, b.x  =  2 }\n",
        ] {
            let mut expected = json!({"user":{"a":{"z":4},"b":{"x":2}}});
            let edited = edit(text, "user", "a", &expected).unwrap();
            assert!(edited.contains("b.x  =  2"));
            assert!(edited.contains("# keep"));
            assert_eq!(toml::from_str::<Value>(&edited).unwrap(), expected);
            expected["user"]["b"]["x"] = json!(5);
            assert!(edit(text, "user", "a", &expected).is_none());
        }
    }

    #[test]
    fn large_integer_timeouts_cannot_be_rounded_into_equivalence() {
        let original = json!({"profiles":{"review":{"total":9_007_199_254_740_993_u64}}});
        let rounded = json!({"profiles":{"review":{"total":9_007_199_254_740_992.0}}});
        assert!(!equivalent(&original, &rounded));
        assert!(!equivalent(&rounded, &original));
    }
}
