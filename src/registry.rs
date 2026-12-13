use crate::{Value, directory, json, storage};
use anyhow::{Context, Result, ensure};
use serde_json::Map;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::LazyLock,
};

pub type Agents = Map<String, Value>;
pub static TOOLS: LazyLock<Vec<Value>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("tools.json")).expect("Bundled tool schemas are valid JSON")
});

pub fn valid(value: &Value, schema: &Value) -> bool {
    let min = |k: &str| schema[k].as_u64().unwrap_or(0) as usize;
    match schema["type"].as_str() {
        Some("object") => value.as_object().is_some_and(|map| {
            map.len() >= min("minProperties")
                && schema["required"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .all(|k| k.as_str().is_some_and(|k| map.contains_key(k)))
                && map.iter().all(|(k, v)| {
                    !k.is_empty()
                        && valid(
                            v,
                            schema["properties"]
                                .get(k)
                                .unwrap_or(&schema["additionalProperties"]),
                        )
                })
        }),
        Some("array") => value.as_array().is_some_and(|items| {
            items.len() >= min("minItems")
                && schema["maxItems"]
                    .as_u64()
                    .is_none_or(|max| items.len() as u64 <= max)
                && items.iter().all(|v| valid(v, &schema["items"]))
        }),
        Some("number") => value.as_f64().is_some_and(|n| n > 0. && n.is_finite()),
        Some("boolean") => value.is_boolean(),
        Some("string") => value.as_str().is_some_and(|s| {
            !s.contains('\0')
                && s.trim().len() >= min("minLength")
                && schema["enum"].as_array().is_none_or(|a| a.contains(value))
        }),
        _ => false,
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
    fn read(&self) -> Result<Value> {
        if !self.path.try_exists()? {
            return Ok(json!({}));
        }
        let data: Value = toml::from_str(&fs::read_to_string(&self.path)?)
            .map_err(|_| anyhow::anyhow!("Invalid agent registry"))?;
        let schema = &TOOLS
            .iter()
            .find(|t| t["name"] == "register")
            .context("Missing schema")?["inputSchema"];
        for (scope, entries) in data.as_object().context("Invalid registry")? {
            for (name, item) in entries.as_object().context("Invalid scope")? {
                ensure!(
                    valid(item, schema)
                        && item["name"] == *name
                        && item["scope"] == if scope == "user" { "user" } else { "project" },
                    "Invalid agent registration"
                );
            }
        }
        Ok(data)
    }
    pub fn agents(&self) -> Result<Agents> {
        let mut data = self.read()?;
        let mut entries = data["user"].as_object().cloned().unwrap_or_default();
        if let Some(scope) = &self.project
            && let Some(Value::Object(local)) = data.get_mut(scope)
        {
            entries.append(local);
        }
        Ok(entries)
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
        let mut data = self.read()?;
        let status = match data[scope].get(&name) {
            Some(old) if equivalent(old, &item) => return Ok(json!("unchanged")),
            Some(_) if !update => return Ok(json!("conflict")),
            Some(_) => "updated",
            None => "added",
        };
        data[scope][name] = item;
        storage::replace(&self.path, &toml::to_string(&data)?)?;
        Ok(json!(status))
    }
}

fn equivalent(old: &Value, item: &Value) -> bool {
    let mut candidate = item.clone();
    if let Some(profiles) = candidate["profiles"].as_object_mut() {
        for (name, profile) in profiles {
            for key in ["idle", "total"] {
                let previous = &old["profiles"][name][key];
                let current = &profile[key];
                let equal = |integer: &Value, float: &Value| {
                    integer.as_u64().zip(float.as_f64()).is_some_and(|(i, f)| {
                        float.is_f64() && f.fract() == 0. && f as u128 == u128::from(i)
                    })
                };
                if equal(previous, current) || equal(current, previous) {
                    profile[key] = previous.clone();
                }
            }
        }
    }
    old == &candidate
}
