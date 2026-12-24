pub(crate) mod codex;
pub(crate) mod dsh;

use crate::json_input::{parse, unique};
use crate::{NAME, Product, Value, json, storage};
use anyhow::{Context, Result};
use jsonc_parser::common::Ranged;
use std::{
    env, fs,
    path::{Path, PathBuf},
};

pub(crate) fn edit(text: &mut String, keys: &[&str], entry: &Value) -> Result<()> {
    let root = parse(text, true)?;
    let mut node = &root;
    for (index, key) in keys.iter().enumerate() {
        let obj = node.as_object().context("Expected a settings object")?;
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
    let range = node.range();
    text.replace_range(range.start..range.end, &entry.to_string());
    Ok(())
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

/// Apply an edit that returns the new text and its status, or `None` when the
/// file cannot be edited safely.
fn edit_file(
    path: &Path,
    edit: impl FnOnce(&[u8]) -> Result<Option<(String, &'static str)>>,
) -> Result<&'static str> {
    let _lock = storage::lock_settings_dir(storage::parent(path))?;
    if path.is_symlink() {
        return Ok("conflict");
    }
    let original = if path.try_exists()? {
        fs::read(path)?
    } else {
        Vec::new()
    };
    let Some((result, status)) = edit(&original)? else {
        return Ok("conflict");
    };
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
                return Ok("conflict");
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

    fn plan(&self, update: bool) -> Result<Option<Plan>> {
        let (keys, jsonc): (&[KeyPath], bool) = match self.product {
            Product::Opencode => (&[NESTED, DIRECT], true),
            _ => (&[SERVERS], false),
        };
        let mut configs = Vec::new();
        let mut found = false;
        for path in &self.paths {
            if path.is_symlink() {
                return Ok(None);
            }
            if !path.try_exists()? {
                continue;
            }
            let text = fs::read_to_string(path)?;
            let Some(data) = unique(&parse(&text, jsonc)?) else {
                return Ok(None);
            };
            let mut changes = vec![];
            for (key, old) in Self::existing_entries(keys, &data) {
                found = true;
                if old == &self.entry {
                    continue;
                }
                if !update {
                    return Ok(None);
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
            return Ok(Some(Plan {
                configs: vec![target],
                status: "added",
            }));
        }
        configs.retain(|config| !config.changes.is_empty());
        let status = if configs.is_empty() {
            "unchanged"
        } else {
            "updated"
        };
        Ok(Some(Plan { configs, status }))
    }

    fn apply(&self, update: bool) -> Result<&'static str> {
        let _lock = storage::lock_settings_dir(storage::parent(&self.paths[0]))?;
        let Some(Plan {
            mut configs,
            status,
        }) = self.plan(update)?
        else {
            return Ok("conflict");
        };
        // Validate every edit before replacing the first configuration file.
        for config in &mut configs {
            for key in &config.changes {
                edit(&mut config.text, key, &self.entry)?
            }
        }
        for config in &configs {
            storage::replace_settings(&config.path, &config.text)?;
        }
        Ok(status)
    }
}
