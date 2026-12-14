mod auth;
mod plugin;
mod settings;
mod transaction;

use super::Product;
use crate::{setup, storage};
use anyhow::{Context, Result, ensure};
pub(super) use auth::authenticate;
use settings::Action;
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};
use transaction::{Edit, apply, snapshot};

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

fn opencode_settings(base: &Path, plugin: &Path) -> Result<PathBuf> {
    let path = base.join("opencode.json");
    let alt = base.join("opencode.jsonc");
    if !alt.try_exists()? {
        return Ok(path);
    }
    if !path.try_exists()? {
        return Ok(alt);
    }
    // OpenCode loads both files. Keep an existing registration where it
    // is, otherwise use the same default as a fresh installation.
    match (
        registered(Product::Opencode, plugin, &path)?,
        registered(Product::Opencode, plugin, &alt)?,
    ) {
        (true, true) => anyhow::bail!("conflict: duplicate OpenCode messaging plugin"),
        (false, true) => Ok(alt),
        _ => Ok(path),
    }
}

fn files(product: Product, plugin: &Path) -> Result<Vec<PathBuf>> {
    let paths = match product {
        Product::Agy => {
            let base = storage::home()?.join(".gemini");
            vec![
                base.join("config/mcp_config.json"),
                base.join("antigravity-cli/settings.json"),
            ]
        }
        Product::Claude => {
            let home = storage::home()?;
            let cfg = env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from);
            vec![
                cfg.as_ref().unwrap_or(&home).join(".claude.json"),
                cfg.unwrap_or_else(|| home.join(".claude"))
                    .join("settings.json"),
            ]
        }
        Product::Opencode => vec![opencode_settings(
            &storage::config()?.join("opencode"),
            plugin,
        )?],
        Product::Dsh => vec![setup::dsh::settings()?],
    };
    paths
        .into_iter()
        .map(|path| Ok(std::path::absolute(path)?))
        .collect()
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
    let paths = files(product, &dir)?;
    if !configured(product, &dir, &paths)? {
        return Ok(false);
    }
    let account = super::account::directory()?;
    let registered = snapshot(&registrations(product, &account))?;
    Ok(installations(registered.as_deref())?.contains(&(dir, paths)))
}

fn registered(product: Product, dir: &Path, path: &Path) -> Result<bool> {
    let (_, found) = settings::evaluate(product, dir, path, &read(path)?, Action::Inspect)?;
    Ok(found)
}

fn configured(product: Product, dir: &Path, paths: &[PathBuf]) -> Result<bool> {
    for p in paths {
        if !registered(product, dir, p)? {
            return Ok(false);
        }
    }
    Ok(!paths.is_empty() && dir.join("index.js").is_file())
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

fn reconcile_profiles(
    product: Product,
    entries: &mut Vec<Installation>,
    install: bool,
) -> Result<Option<Installation>> {
    if product == Product::Opencode {
        for (dir, paths) in entries.iter_mut() {
            for path in paths {
                *path = opencode_settings(path.parent().context("invalid settings path")?, dir)?;
            }
        }
        entries.sort();
        entries.dedup();
    }
    if !install {
        return Ok(None);
    }
    let dir = root(product)?;
    let paths = files(product, &dir)?;
    let entry = (dir, paths);
    if !entries.contains(&entry) {
        entries.push(entry.clone());
    }
    Ok(Some(entry))
}

fn plan_settings(
    product: Product,
    targets: BTreeMap<PathBuf, SettingsTarget<'_>>,
    install: bool,
) -> Result<Vec<Edit>> {
    let mut edits = vec![];
    for (path, target) in targets {
        if product == Product::Opencode {
            let parent = path.parent().context("invalid settings path")?;
            let active = opencode_settings(parent, target.plugin)?;
            ensure!(path == active, "conflict: OpenCode settings moved");
        }
        let action = match (target.selected, install) {
            (false, _) => Action::Inspect,
            (true, true) => Action::Enable,
            (true, false) => Action::Disable,
        };
        let old = snapshot(&path)?;
        let (new, found) = settings::evaluate(
            product,
            target.plugin,
            &path,
            old.as_deref().unwrap_or_default(),
            action,
        )
        .context("messaging settings conflict")?;
        if target.selected && (found || install) {
            edits.push((path, old, new));
        }
    }
    Ok(edits)
}

pub fn set(product: Product, install: bool) -> Result<()> {
    let account = super::account::directory()?;
    let registry = registrations(product, &account);
    let _registry_lock = storage::lock(&registry)?;
    let original = snapshot(&registry)?;
    let mut entries = installations(original.as_deref())?;
    let current = reconcile_profiles(product, &mut entries, install)?;
    let targets = settings_targets(&entries, current.as_ref())?;
    // Taking a lock creates its parent and file, even for a deleted profile.
    let mut lock_paths = BTreeSet::new();
    for (path, target) in &targets {
        if target.selected {
            lock_paths.insert(path.clone());
            // setup serializes edits to both OpenCode files on the JSON lock.
            if product == Product::Opencode {
                lock_paths.insert(path.with_extension("json"));
            }
        }
    }
    let _locks = lock_paths
        .iter()
        .map(|path| storage::lock(path))
        .collect::<std::io::Result<Vec<_>>>()?;
    let mut edits = plan_settings(product, targets, install)?;
    if !install {
        entries.clear();
    }
    edits.push((registry, original, serde_json::to_string(&entries)?));
    if let Some((dir, _)) = current {
        let mut managed = plugin::plan_install(product, &dir)?;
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
