mod dsh;

use crate::json_input::{parse, unique};
use crate::{NAME, Product, Value, json, storage};
use anyhow::{Context, Result};
use jsonc_parser::common::Ranged;
use std::{
    env, fs,
    path::{Path, PathBuf},
};

fn edit(text: &mut String, keys: &[&str], entry: &Value) -> Result<()> {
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

struct Config {
    path: PathBuf,
    text: String,
    changes: Vec<&'static [&'static str]>,
}
const SERVERS: &[&str] = &["mcpServers", NAME];
const NESTED: &[&str] = &["mcp", "servers", NAME];
const DIRECT: &[&str] = &["mcp", NAME];

fn outside(path: &Path, project: Option<&Path>) -> bool {
    project.is_some_and(|base| {
        path.is_symlink() && !path.canonicalize().is_ok_and(|p| p.starts_with(base))
    })
}

struct Installation {
    paths: Vec<PathBuf>,
    entry: Value,
    keys: &'static [&'static [&'static str]],
    jsonc: bool,
}

pub fn install(product: Product, project: Option<&Path>, update: bool) -> Result<&'static str> {
    let exe = env::current_exe()?;
    let mut args = vec![json!("serve")];
    if let Some(dir) = project {
        args.extend([json!("--project"), json!(dir)])
    }
    let (paths, entry) = match product {
        Product::Dsh => return dsh::install(&exe, update),
        Product::Claude => {
            let path = match project {
                Some(base) => base.join(".mcp.json"),
                None => env::var_os("CLAUDE_CONFIG_DIR")
                    .map(PathBuf::from)
                    .unwrap_or(storage::home()?)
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
            let base = project
                .map(PathBuf::from)
                .unwrap_or(storage::config()?.join("opencode"));
            let mut roots = vec![base.clone()];
            let hidden = base.join(".opencode");
            if outside(&hidden, project) {
                return Ok("conflict");
            }
            if project.is_some() && hidden.exists() {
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
    let jsonc = matches!(product, Product::Opencode);
    let installation = Installation {
        paths,
        entry,
        jsonc,
        keys: if jsonc { &[NESTED, DIRECT] } else { &[SERVERS] },
    };
    installation.apply(project, update)
}

struct Plan {
    configs: Vec<Config>,
    status: &'static str,
}

impl Installation {
    fn plan(&self, project: Option<&Path>, update: bool) -> Result<Option<Plan>> {
        let mut configs = Vec::new();
        let mut found = false;
        for path in &self.paths {
            if outside(path, project) {
                return Ok(None);
            }
            if !path.try_exists()? {
                continue;
            }
            let text = fs::read_to_string(path)?;
            let Some(data) = unique(&parse(&text, self.jsonc)?) else {
                return Ok(None);
            };
            let mut changes = vec![];
            for &key in self.keys {
                if let Some(old) = key.iter().try_fold(&data, |v, k| v.get(*k)) {
                    found = true;
                    if old != &self.entry {
                        if !update {
                            return Ok(None);
                        }
                        changes.push(key)
                    }
                }
            }
            configs.push(Config {
                path: path.clone(),
                text,
                changes,
            });
        }
        if !found {
            if configs.is_empty() {
                configs.push(Config {
                    path: self.paths[0].clone(),
                    text: "{}".into(),
                    changes: vec![],
                })
            }
            configs
                .last_mut()
                .context("Missing config")?
                .changes
                .push(self.keys[0]);
        }
        configs.retain(|config| !config.changes.is_empty());
        let status = if !found {
            "added"
        } else if configs.is_empty() {
            "unchanged"
        } else {
            "updated"
        };
        Ok(Some(Plan { configs, status }))
    }

    fn apply(&self, project: Option<&Path>, update: bool) -> Result<&'static str> {
        let _lock = storage::lock(&self.paths[0])?;
        let Some(Plan {
            mut configs,
            status,
        }) = self.plan(project, update)?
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
            storage::replace(&config.path, &config.text)?;
        }
        Ok(status)
    }
}
