use crate::{NAME, storage};
use anyhow::{Context, Result};
use std::{env, fs, path::Path};
use yaml_rust2::{
    Yaml, YamlLoader,
    parser::{Event, Parser},
};

fn patch(command: &str) -> Result<String> {
    let command = serde_json::to_string(command)?;
    Ok(format!(
        "- insert:
    - id: {NAME}
      name: '@deepseek-ai/dsh-mcp-client'
      config:
        serverName: {NAME}
        transport: stdio
        command: {command}
        args: [serve]"
    ))
}

pub(crate) fn rows(text: &str) -> Option<Vec<Yaml>> {
    // Reject aliases before the loader expands them, and bound recursive traversal.
    let mut parser = Parser::new_from_str(text);
    let mut depth = 0;
    loop {
        match parser.next_token().ok()?.0 {
            Event::StreamEnd => break,
            Event::Alias(_) => return None,
            Event::SequenceStart(..) | Event::MappingStart(..) => {
                depth += 1;
                if depth > 128 {
                    return None;
                }
            }
            Event::SequenceEnd | Event::MappingEnd => depth -= 1,
            _ => {}
        }
    }
    let mut docs = YamlLoader::load_from_str(text).ok()?;
    match docs.len() {
        0 => Some(vec![]),
        1 => docs.pop()?.into_vec(),
        _ => None,
    }
}

fn overlaps(value: &Yaml) -> bool {
    match value {
        Yaml::Array(items) => items.iter().any(overlaps),
        Yaml::Hash(map) => {
            value["id"].as_str() == Some(NAME)
                || value["serverName"].as_str() == Some(NAME)
                || !value["servers"][NAME].is_badvalue()
                || map.values().any(overlaps)
        }
        _ => false,
    }
}

fn edit(text: &str, desired: &str, update: bool) -> Result<Option<(String, &'static str)>> {
    let Some(mut entries) = rows(text) else {
        return Ok(None);
    };
    let entry = rows(desired)
        .and_then(|mut rows| rows.pop())
        .context("Invalid DSH patch")?;
    let mut matches = entries.iter_mut().filter(|row| overlaps(row));
    let (result, status) = if let Some(old) = matches.next() {
        if matches.next().is_some() {
            return Ok(None);
        }
        if *old == entry {
            return Ok(Some((text.into(), "unchanged")));
        }
        let Some(command) = old["insert"][0]["config"]["command"].as_str() else {
            return Ok(None);
        };
        if !update {
            return Ok(None);
        }
        let previous = patch(command)?;
        *old = entry;
        (text.replacen(&previous, desired, 1), "updated")
    } else {
        entries.push(entry);
        let prefix = if text.trim() == "[]" { "" } else { text };
        let newline = if prefix.is_empty() || prefix.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        (format!("{prefix}{newline}{desired}\n"), "added")
    };
    // Only write if the splice changed exactly the intended top-level row.
    Ok((rows(&result).as_ref() == Some(&entries)).then_some((result, status)))
}

pub(crate) fn settings() -> Result<std::path::PathBuf> {
    let home = match env::var("DSH_HOME") {
        Ok(path) if !path.trim().is_empty() => match Path::new(&path).strip_prefix("~") {
            Ok(rest) => storage::home()?.join(rest),
            Err(_) => path.into(),
        },
        Err(env::VarError::NotUnicode(_)) => anyhow::bail!("DSH_HOME must be UTF-8"),
        _ => storage::home()?.join(".dsh"),
    };
    Ok(home.join("cordis.patch.yml"))
}

pub(super) fn install(exe: &Path, update: bool) -> Result<&'static str> {
    let path = settings()?;
    let desired = patch(exe.to_str().context("Executable path must be UTF-8")?)?;
    let _lock = storage::lock_settings_dir(storage::parent(&path))?;
    if path.is_symlink() {
        return Ok("conflict");
    }
    let text = if path.try_exists()? {
        fs::read_to_string(&path)?
    } else {
        String::new()
    };
    let Some((result, status)) = edit(&text, &desired, update)? else {
        return Ok("conflict");
    };
    if result != text {
        storage::replace_settings(&path, &result)?;
    }
    Ok(status)
}
