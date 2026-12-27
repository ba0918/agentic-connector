pub(crate) mod codex;
pub(crate) mod dsh;

use crate::json_input::{ValueError, parse, unique, unique_value};
use crate::{NAME, Product, Value, json, storage};
use anyhow::Result;
use jsonc_parser::{Scanner, ast, common::Ranged, errors::ParseError, tokens::Token};
use std::{
    env, fmt, fs,
    path::{Path, PathBuf},
};

#[derive(Debug)]
pub struct Conflict {
    path: PathBuf,
    reason: Reason,
}

#[derive(Debug)]
pub(crate) enum Reason {
    DifferentEntry,
    DuplicateKey,
    Symlink,
    OutsideProject,
    NotUtf8,
    NotObject,
    InvalidJson { line: usize, column: usize },
    EmptyJson,
    InvalidJsonNumber,
    InvalidToml,
    InvalidYaml,
    UnsafeEdit,
}

impl Reason {
    fn at(self, path: &Path) -> Conflict {
        Conflict {
            path: path.to_owned(),
            reason: self,
        }
    }
}

impl std::error::Error for Conflict {}

impl fmt::Display for Conflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Parser diagnostics can include keys, values and entire lines.
        let message = match self.reason {
            Reason::DifferentEntry => {
                "a different agentic-connector entry exists. Use --update to replace it"
            }
            Reason::DuplicateKey => "duplicate key",
            Reason::Symlink => "settings file is a symbolic link",
            Reason::OutsideProject => {
                "symbolic link points outside the project or cannot be resolved"
            }
            Reason::NotUtf8 => "settings file is not valid UTF-8",
            Reason::NotObject => "expected a settings object",
            Reason::InvalidJson { line, column } => {
                return write!(
                    f,
                    "{}: cannot parse JSON at line {line}, column {column}",
                    self.path.display()
                );
            }
            Reason::EmptyJson => "no JSON value found",
            Reason::InvalidJsonNumber => "cannot parse JSON number",
            Reason::InvalidToml => "cannot parse TOML",
            Reason::InvalidYaml => "cannot parse YAML",
            Reason::UnsafeEdit => "cannot safely edit these settings",
        };
        write!(f, "{}: {message}", self.path.display())
    }
}

fn comments(text: &str) -> Option<Vec<&str>> {
    let mut scanner = Scanner::new(text, &Default::default());
    let mut found = Vec::new();
    while let Some(token) = scanner.scan().ok()? {
        if matches!(token, Token::CommentLine(_) | Token::CommentBlock(_)) {
            found.push(&text[scanner.token_start()..scanner.token_end()]);
        }
    }
    Some(found)
}

/// Edit matching containers from the end so the original offsets stay valid.
/// When the shape changes, keep even comments from discarded keys or arguments.
fn splice(text: &mut String, node: &ast::Value<'_>, value: &Value) -> Option<()> {
    match (node, value) {
        (ast::Value::StringLit(old), Value::String(new)) if old.value == *new => {}
        (ast::Value::Object(old), Value::Object(new))
            if old.properties.len() == new.len() && new.keys().all(|k| old.get(k).is_some()) =>
        {
            for prop in old.properties.iter().rev() {
                splice(text, &prop.value, &new[prop.name.as_str()])?;
            }
        }
        (ast::Value::Array(old), Value::Array(new)) if old.elements.len() == new.len() => {
            for (element, item) in old.elements.iter().zip(new).rev() {
                splice(text, element, item)?;
            }
        }
        _ => {
            let original = node.text(text);
            let mut replacement = value.to_string();
            let kept = comments(original)?;
            if !kept.is_empty() {
                let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
                // Put comments inside a new container, or before a scalar.
                let at = if value.is_object() || value.is_array() {
                    1
                } else {
                    0
                };
                replacement.insert_str(at, &format!("{newline}{}{newline}", kept.join(newline)));
            }
            text.replace_range(node.start()..node.end(), &replacement);
        }
    }
    Some(())
}

fn update_opencode(
    text: &str,
    root: &ast::Value<'_>,
    node: &ast::Value<'_>,
    keys: &[&str],
    entry: &Value,
) -> Option<String> {
    let mut expected = unique(root)?;
    let target = keys.iter().try_fold(&mut expected, |v, k| v.get_mut(*k))?;
    *target = entry.clone();

    let mut result = text.to_owned();
    splice(&mut result, node, entry)?;
    // Compare the full document, including the order and multiplicity of comments.
    (unique(&parse(&result, true).ok()?)? == expected && comments(text)? == comments(&result)?)
        .then_some(result)
}

fn edit(path: &Path, text: &mut String, keys: &[&str], entry: &Value) -> Result<()> {
    let jsonc = keys == NESTED || keys == DIRECT;
    let root = parse(text, jsonc)?;
    let mut node = &root;
    for (index, key) in keys.iter().enumerate() {
        let obj = node.as_object().ok_or_else(|| Reason::NotObject.at(path))?;
        if let Some(prop) = obj.get(key) {
            node = &prop.value;
            continue;
        }
        let nested = keys[index + 1..]
            .iter()
            .rev()
            .fold(entry.clone(), |v, k| json!({(*k):v}));
        let comma = if obj.properties.is_empty() { "" } else { ", " };
        text.insert_str(obj.range.start + 1, &format!("\"{key}\": {nested}{comma}"));
        return Ok(());
    }
    if jsonc {
        *text = update_opencode(text, &root, node, keys, entry)
            .ok_or_else(|| Reason::UnsafeEdit.at(path))?;
    } else {
        text.replace_range(node.start()..node.end(), &entry.to_string());
    }
    Ok(())
}

fn parse_settings<'a>(path: &Path, text: &'a str, jsonc: bool) -> Result<ast::Value<'a>> {
    parse(text, jsonc).map_err(|error| {
        let reason = match error.downcast_ref::<ParseError>() {
            Some(error) => Reason::InvalidJson {
                line: error.line_display(),
                column: error.column_display(),
            },
            None => Reason::EmptyJson,
        };
        reason.at(path).into()
    })
}

type KeyPath = &'static [&'static str];

struct Config {
    path: PathBuf,
    text: String,
    changes: Vec<KeyPath>,
}
const SERVERS: &[&str] = &["mcpServers", NAME];
const NESTED: &[&str] = &["mcp", "servers", NAME];
const DIRECT: &[&str] = &["mcp", NAME];

fn link_escapes_project(path: &Path, project: Option<&Path>) -> bool {
    project.is_some_and(|base| {
        path.is_symlink() && !path.canonicalize().is_ok_and(|p| p.starts_with(base))
    })
}

enum Change {
    Add,
    Replace,
}

impl Change {
    // Check this after validating the edit so we only suggest --update
    // when the existing entry can actually be replaced.
    fn status(self, update: bool) -> Result<&'static str, Reason> {
        match self {
            Self::Add => Ok("added"),
            Self::Replace if update => Ok("updated"),
            Self::Replace => Err(Reason::DifferentEntry),
        }
    }
}

fn edit_file(
    path: &Path,
    edit: impl FnOnce(&[u8]) -> Result<(String, &'static str)>,
) -> Result<&'static str> {
    let _lock = storage::lock_settings_dir(storage::parent(path))?;
    if path.is_symlink() {
        return Err(Reason::Symlink.at(path).into());
    }
    let original = if path.try_exists()? {
        fs::read(path)?
    } else {
        Vec::new()
    };
    let (result, status) = edit(&original)?;
    if result.as_bytes() != original {
        storage::replace_settings(path, &result)?;
    }
    Ok(status)
}

struct Installation {
    paths: Vec<PathBuf>,
    entry: Value,
    product: Product,
}

pub fn install(
    product: Product,
    project: Option<&Path>,
    update: bool,
    command: Option<&Path>,
) -> Result<&'static str> {
    let exe = match command {
        None => env::current_exe()?,
        Some(path) => {
            use nix::unistd::{AccessFlags, access};
            anyhow::ensure!(
                path.is_absolute()
                    && path.to_str().is_some()
                    && path.is_file()
                    && access(path, AccessFlags::X_OK).is_ok(),
                "--command requires an absolute UTF-8 path to an executable file"
            );
            path.to_owned()
        }
    };
    let mut args = vec![json!("serve")];
    if let Some(dir) = project {
        args.extend([json!("--project"), json!(dir)])
    }
    let (paths, entry) = match product {
        Product::Dsh => return dsh::install(&exe, update),
        Product::Codex => return codex::install(&exe, project, update),
        Product::Claude => {
            let path = match project {
                Some(base) => base.join(".mcp.json"),
                None => match env::var_os("CLAUDE_CONFIG_DIR").filter(|s| !s.is_empty()) {
                    Some(dir) => PathBuf::from(dir),
                    None => storage::home()?,
                }
                .join(".claude.json"),
            };
            (
                vec![path],
                json!({"command":exe,"args":args,"type":"stdio"}),
            )
        }
        Product::Gemini => (
            vec![storage::home()?.join(".gemini/config/mcp_config.json")],
            json!({"command":exe,"args":args,"disabled":false}),
        ),
        Product::Opencode => {
            args.insert(0, json!(exe));
            let base = match project {
                Some(dir) => dir.to_owned(),
                None => storage::config()?.join("opencode"),
            };
            let mut roots = vec![base.clone()];
            let hidden = base.join(".opencode");
            if link_escapes_project(&hidden, project) {
                return Err(Reason::OutsideProject.at(&hidden).into());
            }
            if project.is_some() && hidden.is_dir() {
                let hidden = hidden.canonicalize()?;
                if hidden != base {
                    roots.push(hidden)
                }
            }
            let paths = roots
                .iter()
                .flat_map(|p| [p.join("opencode.json"), p.join("opencode.jsonc")])
                .collect();
            (paths, json!({"command":args,"type":"local"}))
        }
    };
    let installation = Installation {
        paths,
        entry,
        product,
    };
    installation.apply(update)
}

struct Plan {
    configs: Vec<Config>,
    status: &'static str,
}

impl Installation {
    fn existing_entries<'a>(
        keys: &'static [KeyPath],
        data: &'a Value,
    ) -> impl Iterator<Item = (KeyPath, &'a Value)> {
        keys.iter().copied().filter_map(move |key| {
            let value = key.iter().try_fold(data, |v, k| v.get(*k))?;
            Some((key, value))
        })
    }

    fn plan(&self, update: bool) -> Result<Plan> {
        let (keys, jsonc): (&[KeyPath], bool) = match self.product {
            Product::Opencode => (&[NESTED, DIRECT], true),
            _ => (&[SERVERS], false),
        };
        let mut configs = Vec::new();
        let mut found = false;
        for path in &self.paths {
            if path.is_symlink() {
                return Err(Reason::Symlink.at(path).into());
            }
            if !path.try_exists()? {
                continue;
            }
            let text = String::from_utf8(fs::read(path)?).map_err(|_| Reason::NotUtf8.at(path))?;
            let root = parse_settings(path, &text, jsonc)?;
            let data = unique_value(&root).map_err(|error| match error {
                ValueError::DuplicateKey => Reason::DuplicateKey.at(path),
                ValueError::InvalidNumber => Reason::InvalidJsonNumber.at(path),
            })?;
            let mut changes = vec![];
            for (key, old) in Self::existing_entries(keys, &data) {
                found = true;
                if old == &self.entry {
                    continue;
                }
                if !update {
                    return Err(Reason::DifferentEntry.at(path).into());
                }
                changes.push(key);
            }
            configs.push(Config {
                path: path.clone(),
                text,
                changes,
            });
        }
        if !found {
            let mut target = configs.pop().unwrap_or_else(|| Config {
                path: self.paths[0].clone(),
                text: "{}".into(),
                changes: vec![],
            });
            target.changes.push(keys[0]);
            return Ok(Plan {
                configs: vec![target],
                status: "added",
            });
        }
        configs.retain(|config| !config.changes.is_empty());
        let status = if configs.is_empty() {
            "unchanged"
        } else {
            "updated"
        };
        Ok(Plan { configs, status })
    }

    fn apply(&self, update: bool) -> Result<&'static str> {
        let _lock = storage::lock_settings_dir(storage::parent(&self.paths[0]))?;
        let Plan {
            mut configs,
            status,
        } = self.plan(update)?;
        // Validate every edit before replacing the first configuration file.
        for config in &mut configs {
            for key in &config.changes {
                edit(&config.path, &mut config.text, key, &self.entry)?
            }
        }
        for config in &configs {
            storage::replace_settings(&config.path, &config.text)?;
        }
        Ok(status)
    }
}
