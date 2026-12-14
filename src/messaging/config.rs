use super::{Product, Value, json};
use crate::{
    json_input::{parse, unique},
    setup, storage,
};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    env, fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

const ID: &str = "agentic-message";
const BASE: &str = "agentic-connector/messaging";

fn root(product: Product) -> Result<PathBuf> {
    Ok(storage::config()?.join(BASE).join(product.name()))
}

// Only enable can register a key location. The relay may have inherited a
// different HOME or XDG configuration from the first connected product.
type Installation = (PathBuf, Vec<PathBuf>);

fn registrations(product: Product, dir: &fs::File) -> PathBuf {
    storage::pinned(dir).join(format!("{}.json", product.name()))
}

fn installations(text: Option<&str>) -> Result<Vec<Installation>> {
    Ok(serde_json::from_str(text.unwrap_or("[]"))?)
}

pub(super) fn authenticate(product: Product, args: &Value) -> Result<bool> {
    let dir = super::transport::directory()?;
    let path = registrations(product, &dir);
    let mut enabled = false;
    for (root, paths) in installations(snapshot(&path)?.as_deref())? {
        if configured(product, &root, &paths).unwrap_or(false) {
            enabled = true;
            if verify(product, &root, args).is_ok() {
                return Ok(true);
            }
        }
    }
    ensure!(enabled, "disabled");
    Ok(false)
}

fn verify(product: Product, dir: &Path, args: &Value) -> Result<()> {
    use hmac::{Hmac, KeyInit, Mac};
    let secret = read(&dir.join(".binding"))?;
    ensure!(uuid::Uuid::parse_str(secret.trim()).is_ok(), "invalid key");
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes())?;
    let signed = json!([
        product.name(),
        args["service"],
        args["session"],
        args["cwd"],
        args["proof"],
        args["caller"] == true
    ]);
    mac.update(signed.to_string().as_bytes());
    let hex = args["binding"].as_str().context("missing signature")?;
    ensure!(hex.len() == 64 && hex.is_ascii(), "invalid signature");
    let mut signature = [0; 32];
    for (byte, pair) in signature.iter_mut().zip(hex.as_bytes().as_chunks::<2>().0) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair)?, 16)?;
    }
    mac.verify_slice(&signature)?;
    Ok(())
}

fn opencode_settings(base: &Path) -> Result<PathBuf> {
    let path = base.join("opencode.json");
    let alt = base.join("opencode.jsonc");
    ensure!(
        !(alt.try_exists()? && path.try_exists()?),
        "conflict: multiple OpenCode settings"
    );
    Ok(if alt.try_exists()? { alt } else { path })
}

fn files(product: Product) -> Result<Vec<PathBuf>> {
    let paths = match product {
        Product::Claude => {
            let home = storage::home()?;
            let cfg = env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from);
            vec![
                cfg.as_ref().unwrap_or(&home).join(".claude.json"),
                cfg.unwrap_or_else(|| home.join(".claude"))
                    .join("settings.json"),
            ]
        }
        Product::Opencode => vec![opencode_settings(&storage::config()?.join("opencode"))?],
        Product::Dsh => vec![setup::dsh::settings()?],
    };
    paths
        .into_iter()
        .map(|path| Ok(std::path::absolute(path)?))
        .collect()
}

fn array(text: &mut String, keys: &[&str], item: &Value, install: Option<bool>) -> Result<bool> {
    let data = unique(&parse(text, true)?).context("conflict")?;
    let mut node = &data;
    for key in keys {
        ensure!(node.is_object(), "conflict");
        let Some(next) = node.get(key) else {
            if install == Some(true) {
                setup::edit(text, keys, &json!([item]))?;
            }
            return Ok(false);
        };
        node = next;
    }
    let list = node.as_array().context("conflict")?;
    let mut kept = vec![];
    let mut found = false;
    for value in list {
        if value == item {
            ensure!(!found, "conflict");
            found = true;
        } else {
            let raw = value.to_string();
            ensure!(
                !raw.contains(BASE) && !raw.contains("mcp__agentic-message__"),
                "conflict"
            );
            kept.push(value);
        }
    }
    if let Some(install) = install
        && install != found
    {
        if install {
            kept.push(item);
        }
        // An array rewrite must not discard anyone's JSONC annotations.
        let parsed = parse(text, true)?;
        let mut node = &parsed;
        for key in keys {
            node = &node
                .as_object()
                .context("conflict")?
                .get(key)
                .context("conflict")?
                .value;
        }
        use jsonc_parser::common::Ranged;
        let range = node.range();
        let raw = &text[range.start..range.end];
        let collect = jsonc_parser::CollectOptions {
            comments: jsonc_parser::CommentCollectionStrategy::Separate,
            tokens: false,
        };
        let parsed = jsonc_parser::parse_to_ast(raw, &collect, &Default::default())?;
        ensure!(
            parsed.comments.is_none_or(|comments| comments.is_empty()),
            "conflict: annotated array"
        );
        setup::edit(text, keys, &json!(kept))?;
    }
    Ok(found)
}

fn change(
    product: Product,
    dir: &Path,
    path: &Path,
    old: &str,
    install: Option<bool>,
) -> Result<(String, bool)> {
    let entry = dir.join("index.js");
    let mut text = if old.trim().is_empty() {
        "{}".to_string()
    } else {
        old.to_string()
    };
    let found = match product {
        Product::Dsh => {
            let patch = format!("- insert:\n    - id: {ID}\n      name: {}", json!(entry));
            let mut rows = setup::dsh::rows(old).context("conflict")?;
            let row = setup::dsh::rows(&patch)
                .and_then(|mut v| v.pop())
                .context("invalid patch")?;
            let found = rows.contains(&row);
            let Some(install) = install else {
                return Ok((text, found));
            };
            let rest = old.replacen(&patch, "", 1);
            ensure!(!rest.contains(ID) && !rest.contains(BASE), "conflict");
            text = old.to_owned();
            if install != found {
                if install {
                    rows.push(row);
                    text = format!("{}\n{patch}\n", if old.trim() == "[]" { "" } else { old });
                } else {
                    rows.retain(|v| v != &row);
                    text = rest;
                }
                ensure!(setup::dsh::rows(&text).as_ref() == Some(&rows), "conflict");
            }
            found
        }
        Product::Opencode => array(&mut text, &["plugins"], &json!(dir), install)?,
        Product::Claude if path.ends_with(".claude.json") => {
            let mut data = unique(&parse(&text, false)?).context("conflict")?;
            ensure!(data.is_object(), "conflict");
            let item = json!({"command":"node","args":[entry],"type":"stdio"});
            let servers = data
                .as_object_mut()
                .context("conflict")?
                .entry("mcpServers")
                .or_insert(json!({}))
                .as_object_mut()
                .context("conflict")?;
            let found = servers.contains_key(ID);
            if found {
                ensure!(servers[ID] == item, "conflict");
            }
            if let Some(install) = install
                && install != found
            {
                if install {
                    servers.insert(ID.to_owned(), item);
                } else {
                    servers.remove(ID);
                }
                text = serde_json::to_string_pretty(&data)?;
            }
            found
        }
        Product::Claude => {
            parse(&text, false)?;
            let cmd = format!(
                "node '{}' hook",
                entry
                    .to_str()
                    .context("invalid path")?
                    .replace('\'', "'\\''")
            );
            let mut present = vec![];
            for event in [
                "SessionStart",
                "SessionEnd",
                "PreToolUse",
                "UserPromptSubmit",
            ] {
                let mut hook = json!({"hooks":[{"type":"command","command":cmd}]});
                if event == "PreToolUse" {
                    hook["matcher"] = json!("^mcp__agentic-message__");
                }
                present.push(array(&mut text, &["hooks", event], &hook, install)?);
            }
            present.push(array(
                &mut text,
                &["permissions", "allow"],
                &json!("mcp__agentic-message__*"),
                install,
            )?);
            ensure!(
                present.iter().all(|p| *p == present[0]),
                "conflict: partial hooks"
            );
            present[0]
        }
    };
    Ok((text, found))
}

fn read(path: &Path) -> Result<String> {
    ensure!(!path.is_symlink(), "conflict: symbolic link");
    Ok(if path.try_exists()? {
        fs::read_to_string(path)?
    } else {
        String::new()
    })
}

pub fn enabled(product: Product) -> Result<bool> {
    let dir = root(product)?;
    let paths = files(product)?;
    if !configured(product, &dir, &paths)? {
        return Ok(false);
    }
    let account = super::transport::directory()?;
    let registered = snapshot(&registrations(product, &account))?;
    Ok(installations(registered.as_deref())?.contains(&(dir, paths)))
}

fn configured(product: Product, dir: &Path, paths: &[PathBuf]) -> Result<bool> {
    for p in paths {
        if !change(product, dir, p, &read(p)?, None)?.1 {
            return Ok(false);
        }
    }
    Ok(!paths.is_empty() && dir.join("index.js").is_file())
}

type Edit = (PathBuf, Option<String>, String);

fn install_files(product: Product, dir: &Path) -> Result<Vec<Edit>> {
    let mut edits = vec![];
    ensure!(!dir.is_symlink(), "conflict");
    let secret = dir.join(".binding");
    ensure!(!secret.is_symlink(), "conflict");
    let manifest = dir.join(".managed");
    let original = snapshot(&manifest)?;
    let previous = original.as_deref().unwrap_or_default();
    let previous: Value = if previous.is_empty() {
        json!({})
    } else {
        serde_json::from_str(previous).context("conflict: invalid plugin manifest")?
    };
    let mut files = vec![];
    let mut package = json!({"name":ID,"version":crate::VERSION,"type":"module","main":"./index.js","exports":{".":"./index.js","./cli":"./index.js","./server":"./index.js","./tui":"./index.js","./package.json":"./package.json"}});
    let code = match product {
        Product::Dsh => {
            package["dsh"] = json!({"client":{"platform":"web","inject":["@deepseek-ai/dsh-api-session-controller"]}});
            package["exports"]["./client"] = json!("./client.js");
            files.push(("client.js", include_str!("client.js").to_owned()));
            include_str!("dsh.js")
        }
        Product::Claude => include_str!("claude.js"),
        Product::Opencode => include_str!("opencode.js"),
    };
    files.push(("package.json", package.to_string()));
    files.push(("index.js", code.to_owned()));
    files.push((
        "bridge.js",
        format!(
            "const exe = {};\n{}",
            json!(env::current_exe()?),
            include_str!("bridge.js")
        ),
    ));
    files.push(("tools.json", include_str!("tools.json").to_owned()));
    let mut hashes = json!({});
    if !secret.try_exists()? {
        edits.push((secret, None, format!("{}\n", uuid::Uuid::new_v4())));
    }
    for (name, contents) in files {
        let path = dir.join(name);
        let old = snapshot(&path)?;
        if let Some(old) = &old {
            ensure!(
                previous[name] == json!(Sha256::digest(old.as_bytes()).as_slice()),
                "conflict: unmanaged or edited plugin file {name}"
            );
        }
        let normalized = format!("{}\n", contents.strip_suffix('\n').unwrap_or(&contents));
        hashes[name] = json!(Sha256::digest(normalized.as_bytes()).as_slice());
        edits.push((path, old, normalized));
    }
    edits.push((manifest, original, format!("{hashes}\n")));
    Ok(edits)
}

struct SettingsTarget<'a> {
    plugin: &'a Path,
    selected: bool,
}

fn settings_targets<'a>(
    entries: &'a [Installation],
    current: Option<&Installation>,
) -> Result<BTreeMap<PathBuf, SettingsTarget<'a>>> {
    let mut targets = BTreeMap::new();
    for entry @ (dir, paths) in entries {
        for path in paths {
            // Two Claude profiles can share settings.json. Resolve parent aliases
            // before locking, but keep the leaf for snapshot's symlink check.
            let parent = path.parent().context("invalid settings path")?;
            let (_, base, tail) = storage::resolve(parent, true)?;
            let file = base
                .join(tail)
                .join(path.file_name().context("invalid settings path")?);
            let target = targets.entry(file).or_insert(SettingsTarget {
                plugin: dir,
                selected: false,
            });
            ensure!(
                target.plugin == dir,
                "conflict: different plugins for shared settings"
            );
            target.selected |= current.is_none_or(|profile| profile == entry);
        }
    }
    Ok(targets)
}

pub fn set(product: Product, install: bool) -> Result<()> {
    let account = super::transport::directory()?;
    let registry = registrations(product, &account);
    let _registry_lock = storage::lock(&registry)?;
    let original = snapshot(&registry)?;
    let mut entries = installations(original.as_deref())?;
    if product == Product::Opencode {
        for (_, paths) in &mut entries {
            for path in paths {
                *path = opencode_settings(path.parent().context("invalid settings path")?)?;
            }
        }
        entries.sort();
        entries.dedup();
    }
    let current = if install {
        let entry = (root(product)?, files(product)?);
        if !entries.contains(&entry) {
            entries.push(entry.clone());
        }
        Some(entry)
    } else {
        None
    };
    let settings = settings_targets(&entries, current.as_ref())?;
    // Taking a lock creates its parent and file, even for a deleted profile.
    let _locks = settings
        .iter()
        .filter(|(_, target)| target.selected)
        .map(|(path, _)| storage::lock(path))
        .collect::<std::io::Result<Vec<_>>>()?;
    let mut edits = vec![];
    for (path, target) in settings {
        if product == Product::Opencode {
            let parent = path.parent().context("invalid settings path")?;
            let active = opencode_settings(parent)?;
            ensure!(path == active, "conflict: OpenCode settings moved");
        }
        let old = snapshot(&path)?;
        let (new, found) = change(
            product,
            target.plugin,
            &path,
            old.as_deref().unwrap_or_default(),
            target.selected.then_some(install),
        )
        .context("messaging settings conflict")?;
        if target.selected && (found || install) {
            edits.push((path, old, new));
        }
    }
    if !install {
        entries.clear();
    }
    edits.push((registry, original, serde_json::to_string(&entries)?));
    if let Some((dir, _)) = current {
        let mut managed = install_files(product, &dir)?;
        managed.extend(edits);
        let create = !dir.try_exists()?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)?;
        return apply(&managed).inspect_err(|_| {
            if create {
                let _ = fs::remove_dir(dir);
            }
        });
    }
    apply(&edits)
}

fn snapshot(path: &Path) -> Result<Option<String>> {
    ensure!(!path.is_symlink(), "conflict");
    match fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
fn apply(edits: &[Edit]) -> Result<()> {
    for (i, (path, old, new)) in edits.iter().enumerate() {
        let unchanged = snapshot(path).is_ok_and(|current| current == *old);
        if unchanged && old.as_ref() == Some(new) {
            continue;
        }
        if !unchanged || storage::replace_exact(path, new).is_err() {
            for (p, previous, written) in edits[..i + usize::from(unchanged)].iter().rev() {
                if previous.as_ref() != Some(written)
                    && snapshot(p).is_ok_and(|s| s.as_ref() == Some(written))
                {
                    if let Some(text) = previous {
                        storage::replace_exact(p, text)?;
                    } else {
                        fs::remove_file(p)?;
                    }
                }
            }
            anyhow::bail!("messaging settings conflict");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn concurrent_settings_change_restores_original_files() -> Result<()> {
        for original in [Some("{ }\n\n"), None] {
            let dir = tempfile::tempdir()?;
            let first = dir.path().join(".claude.json");
            let second = dir.path().join("settings.json");
            if let Some(text) = original {
                fs::write(&first, text)?;
            }
            fs::write(&second, "{\"changed\":true}")?;
            let edits = [
                (first.clone(), original.map(String::from), "{}".into()),
                (second.clone(), Some("{}".into()), "{ }".into()),
            ];
            assert!(apply(&edits).is_err());
            assert_eq!(fs::read_to_string(first).ok().as_deref(), original);
            assert_eq!(fs::read_to_string(second)?, "{\"changed\":true}");
        }
        Ok(())
    }
}
