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

pub fn install(product: Product, project: Option<&Path>, update: bool) -> Result<&'static str> {
    let exe = env::current_exe()?;
    let mut args = vec![json!("serve")];
    if let Some(dir) = project {
        args.extend([json!("--project"), json!(dir)])
    }
    let (mut paths, entry) = match product {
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
            if project.is_some() && hidden.exists() && hidden.canonicalize()? != base {
                roots.push(hidden.canonicalize()?)
            }
            let paths = roots
                .iter()
                .flat_map(|p| [p.join("opencode.json"), p.join("opencode.jsonc")])
                .collect();
            (paths, json!({"command":args,"type":"local"}))
        }
    };
    let _lock = storage::lock(&paths[0])?;
    let open = matches!(product, Product::Opencode);
    let keys: &[&[&str]] = if open { &[NESTED, DIRECT] } else { &[SERVERS] };
    let mut configs = Vec::new();
    let mut found = false;
    for path in &paths {
        if outside(path, project) {
            return Ok("conflict");
        }
        if !path.try_exists()? {
            continue;
        }
        let text = fs::read_to_string(path)?;
        let Some(data) = unique(&parse(&text, open)?) else {
            return Ok("conflict");
        };
        let mut changes = vec![];
        for &key in keys {
            if let Some(old) = key.iter().try_fold(&data, |v, k| v.get(*k)) {
                found = true;
                if old != &entry {
                    if !update {
                        return Ok("conflict");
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
                path: paths.remove(0),
                text: "{}".into(),
                changes: vec![],
            })
        }
        configs
            .last_mut()
            .context("Missing config")?
            .changes
            .push(keys[0]);
    }
    let mut changed = false;
    for config in configs.iter_mut().filter(|c| !c.changes.is_empty()) {
        for key in &config.changes {
            edit(&mut config.text, key, &entry)?
        }
        changed = true;
    }
    for config in configs.iter().filter(|c| !c.changes.is_empty()) {
        storage::replace(&config.path, &config.text)?;
    }
    Ok(if !found {
        "added"
    } else if changed {
        "updated"
    } else {
        "unchanged"
    })
}
