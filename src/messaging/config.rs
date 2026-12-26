mod auth;
mod plugin;
mod settings;
mod transaction;

use super::Product;
use crate::{setup, storage};
use anyhow::{Context, Result, ensure};
pub(super) use auth::authenticate;
use settings::{Action, Created};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fmt, fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};
use transaction::{Content, Edit, apply, check_link, snapshot};

const ID: &str = "agentic-message";
const BASE: &str = "agentic-connector/messaging";

// Status and the edit planner both inspect registrations, including both
// OpenCode files. Keep the extra diagnostics specific to enable and disable.
#[derive(Debug)]
struct EditError {
    status: anyhow::Error,
    detail: String,
}

impl fmt::Display for EditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.detail)
    }
}

impl std::error::Error for EditError {}

impl EditError {
    fn conflict(detail: impl fmt::Display) -> Self {
        Self {
            status: anyhow::anyhow!("conflict"),
            detail: format!("conflict: {detail}"),
        }
    }

    fn at(path: &Path, error: anyhow::Error) -> Self {
        Self {
            detail: format!("{}: {error:#}", path.display()),
            status: Self::for_status(error),
        }
    }

    fn for_status(error: anyhow::Error) -> anyhow::Error {
        match error.downcast::<Self>() {
            Ok(edit) => edit.status,
            Err(error) => error,
        }
    }
}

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
        (true, true) => Err(EditError {
            status: anyhow::anyhow!("conflict: duplicate OpenCode messaging plugin"),
            detail: format!(
                "conflict: duplicate OpenCode messaging plugin in {} and {}",
                path.display(),
                alt.display()
            ),
        }
        .into()),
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
            let cfg = env::var_os("CLAUDE_CONFIG_DIR")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from);
            vec![
                cfg.as_ref().unwrap_or(&home).join(".claude.json"),
                cfg.unwrap_or_else(|| home.join(".claude"))
                    .join("settings.json"),
            ]
        }
        Product::Codex => {
            // The registration names this directory, so spell it the same way
            // whichever alias CODEX_HOME uses.
            let home = std::path::absolute(setup::codex::home()?)?;
            let (_, base, tail) = storage::resolve(&home, true)?;
            let home = base.join(tail);
            vec![home.join("config.toml"), home.join("hooks.json")]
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
    check_enabled(product).map_err(EditError::for_status)
}

fn check_enabled(product: Product) -> Result<bool> {
    let dir = root(product)?;
    let account = super::account::directory()?;
    let registered = snapshot(&registrations(product, &account))?;
    let entries = installations(registered.as_deref())?;
    // Settings that messaging never touched cannot make it fail, not even
    // while looking for them.
    if !entries.iter().any(|(plugin, _)| *plugin == dir) {
        return Ok(false);
    }
    let paths = files(product, &dir)?;
    let entry = (dir, paths);
    Ok(entries.contains(&entry) && configured(product, &entry.0, &entry.1)?)
}

fn registered(product: Product, dir: &Path, path: &Path) -> Result<bool> {
    let (_, found) = settings::evaluate(
        product,
        dir,
        path,
        snapshot(path)?.as_deref(),
        Action::Inspect,
        &mut None,
    )
    .map_err(|error| EditError::at(path, error))?;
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
            let (_, base, tail) = storage::resolve(parent, true)
                .with_context(|| format!("cannot resolve settings path {}", path.display()))?;
            let file = base
                .join(tail)
                .join(path.file_name().context("invalid settings path")?);
            let target = targets.entry(file).or_insert(SettingsTarget {
                plugin: dir,
                selected: false,
            });
            ensure!(
                target.plugin == dir,
                "conflict: different plugins for shared settings in {}",
                path.display()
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

/// What enabling created in each settings file, kept next to the plugin so that
/// disabling leaves alone what was there before.
struct Record {
    path: PathBuf,
    original: Option<String>,
    files: BTreeMap<PathBuf, Created>,
}
impl Record {
    fn read(plugin: &Path) -> Result<Self> {
        check_link(plugin)?;
        let path = plugin.join(".created");
        let original = snapshot(&path)?;
        let files = serde_json::from_str(original.as_deref().unwrap_or("{}"))
            .ok()
            .with_context(|| {
                format!(
                    "{}: conflict: invalid record of created settings",
                    path.display()
                )
            })?;
        Ok(Self {
            path,
            original,
            files,
        })
    }
    fn edit(self) -> Result<Option<Edit>> {
        let new = if self.files.is_empty() {
            Content::Removed
        } else {
            serde_json::to_string(&self.files)?.into()
        };
        let needed = self.original.is_some() || !self.files.is_empty();
        Ok(needed.then_some((self.path, self.original, new)))
    }
}

fn plan_settings(
    product: Product,
    targets: BTreeMap<PathBuf, SettingsTarget<'_>>,
    install: bool,
) -> Result<Vec<Edit>> {
    let mut edits = vec![];
    let mut records = BTreeMap::new();
    for (path, target) in targets {
        if product == Product::Opencode {
            let parent = path.parent().context("invalid settings path")?;
            let active = opencode_settings(parent, target.plugin)?;
            ensure!(
                path == active,
                "conflict: OpenCode settings moved from {} to {}",
                path.display(),
                active.display()
            );
        }
        let action = match (target.selected, install) {
            (false, _) => Action::Inspect,
            (true, true) => Action::Enable,
            (true, false) => Action::Disable,
        };
        let old = snapshot(&path)?;
        let mut created = None;
        let record_key = match product {
            _ if !target.selected => None,
            Product::Codex if path.ends_with("hooks.json") => Some(path.clone()),
            Product::Claude => Some(path.clone()),
            Product::Agy if path.ends_with("mcp_config.json") => Some(path.clone()),
            // OpenCode can move the same registration between .json and .jsonc.
            Product::Opencode => Some(path.with_extension("json")),
            _ => None,
        };
        if let Some(key) = &record_key {
            if !records.contains_key(target.plugin) {
                records.insert(target.plugin, Record::read(target.plugin)?);
            }
            created = records[target.plugin].files.get(key).cloned().flatten();
        }
        let (new, found) = settings::evaluate(
            product,
            target.plugin,
            &path,
            old.as_deref(),
            action,
            &mut created,
        )
        .map_err(|error| EditError::at(&path, error))?;
        let ours = product == Product::Codex
            && created
                .as_ref()
                .is_some_and(|names| names.contains(settings::FILE));
        let new = if !install && ours && new.trim() == "{}" {
            Content::Removed
        } else {
            new.into()
        };
        if let Some(key) = record_key
            && let Some(record) = records.get_mut(target.plugin)
        {
            record.files.remove(&key);
            if install && created.is_some() {
                record.files.insert(key, created);
            }
        }
        if target.selected && (found || install) {
            edits.push((path, old, new));
        }
    }
    // An interrupted change may leave a record without settings, not the reverse.
    for record in records.into_values() {
        if let Some(edit) = record.edit()? {
            let index = if install { 0 } else { edits.len() };
            edits.insert(index, edit);
        }
    }
    Ok(edits)
}

pub fn set(product: Product, install: bool) -> Result<()> {
    let account = super::account::directory()?;
    let registry = registrations(product, &account);
    let _registry_lock = storage::lock(&registry)?;
    let original = snapshot(&registry)?;
    let mut entries = installations(original.as_deref()).ok().with_context(|| {
        format!(
            "{}: conflict: invalid messaging registrations",
            registry.display()
        )
    })?;
    let current = reconcile_profiles(product, &mut entries, install)?;
    let targets = settings_targets(&entries, current.as_ref())?;
    let mut directories = BTreeSet::new();
    for (path, target) in &targets {
        if target.selected {
            directories.insert(storage::parent(path));
        }
    }
    let _locks = directories
        .into_iter()
        .map(|dir| {
            storage::lock_settings_dir(dir)
                .with_context(|| format!("cannot lock settings directory {}", dir.display()))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut edits = plan_settings(product, targets, install)?;
    if !install {
        entries.clear();
    }
    edits.push((registry, original, serde_json::to_string(&entries)?.into()));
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
