use super::{Change, Reason};
use crate::{NAME, storage};
use anyhow::{Context, Result};
use std::{env, path::Path};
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
    parse_rows(text).ok()
}

pub(crate) fn parse_rows(text: &str) -> Result<Vec<Yaml>, Reason> {
    // Reject aliases before the loader expands them, and bound recursive traversal.
    let mut parser = Parser::new_from_str(text);
    let mut depth = 0;
    loop {
        match parser.next_token().map_err(|_| Reason::InvalidYaml)?.0 {
            Event::StreamEnd => break,
            Event::Alias(_) => return Err(Reason::UnsafeEdit),
            Event::SequenceStart(..) | Event::MappingStart(..) => {
                depth += 1;
                if depth > 128 {
                    return Err(Reason::UnsafeEdit);
                }
            }
            Event::SequenceEnd | Event::MappingEnd => depth -= 1,
            _ => {}
        }
    }
    let mut docs = YamlLoader::load_from_str(text).map_err(|error| {
        if error.info().ends_with(": duplicated key in mapping") {
            Reason::DuplicateKey
        } else {
            Reason::InvalidYaml
        }
    })?;
    match docs.len() {
        0 => Ok(vec![]),
        1 => docs
            .pop()
            .and_then(Yaml::into_vec)
            .ok_or(Reason::UnsafeEdit),
        _ => Err(Reason::UnsafeEdit),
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

fn edit(path: &Path, text: &str, desired: &str, update: bool) -> Result<(String, &'static str)> {
    let mut entries = parse_rows(text).map_err(|reason| reason.at(path))?;
    let entry = rows(desired)
        .and_then(|mut rows| rows.pop())
        .context("Invalid DSH patch")?;
    let mut matches = entries.iter_mut().filter(|row| overlaps(row));
    let (result, change) = if let Some(old) = matches.next() {
        if matches.next().is_some() {
            return Err(Reason::UnsafeEdit.at(path).into());
        }
        if *old == entry {
            return Ok((text.into(), "unchanged"));
        }
        let command = old["insert"][0]["config"]["command"]
            .as_str()
            .ok_or_else(|| Reason::UnsafeEdit.at(path))?;
        let previous = patch(command)?;
        *old = entry;
        (text.replacen(&previous, desired, 1), Change::Replace)
    } else {
        entries.push(entry);
        let prefix = if text.trim() == "[]" { "" } else { text };
        let newline = if prefix.is_empty() || prefix.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        (format!("{prefix}{newline}{desired}\n"), Change::Add)
    };
    // Only write if the splice changed exactly the intended top-level row.
    if rows(&result).as_ref() != Some(&entries) {
        return Err(Reason::UnsafeEdit.at(path).into());
    }
    let status = change.status(update).map_err(|reason| reason.at(path))?;
    Ok((result, status))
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
    super::edit_file(&path, |bytes| {
        let text = std::str::from_utf8(bytes).map_err(|_| Reason::NotUtf8.at(&path))?;
        edit(&path, text, &desired, update)
    })
}
