use crate::{Value, directory, json, storage, tools::valid_arguments};
use anyhow::{Context, Result, ensure};
use serde_json::Map;
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

pub type Agents = Map<String, Value>;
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
        for (scope, entries) in data.as_object().context("Invalid registry")? {
            for (name, item) in entries.as_object().context("Invalid scope")? {
                ensure!(
                    valid_arguments("register", item)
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
                self.register(item)
                    .await
                    .unwrap_or_else(|_| json!({"error":"registry_error"}))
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
    fn large_integer_timeouts_cannot_be_rounded_into_equivalence() {
        let original = json!({"profiles":{"review":{"total":9_007_199_254_740_993_u64}}});
        let rounded = json!({"profiles":{"review":{"total":9_007_199_254_740_992.0}}});
        assert!(!equivalent(&original, &rounded));
        assert!(!equivalent(&rounded, &original));
    }
}
