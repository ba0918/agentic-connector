use super::{
    ID, Product,
    transaction::{Edit, check_link, snapshot},
};
use crate::{Value, json};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{env, path::Path};

pub(super) fn plan_install(product: Product, dir: &Path) -> Result<Vec<Edit>> {
    let mut edits = vec![];
    check_link(dir)?;
    let secret = dir.join(".binding");
    check_link(&secret)?;
    let manifest = dir.join(".managed");
    let original = snapshot(&manifest)?;
    let previous = original.as_deref().unwrap_or_default();
    let previous: Value = if previous.is_empty() {
        json!({})
    } else {
        serde_json::from_str(previous)
            .ok()
            .with_context(|| format!("{}: conflict: invalid plugin manifest", manifest.display()))?
    };
    let mut files = vec![];
    let mut package = json!({"name":ID,"version":crate::VERSION,"type":"module","main":"./index.js","exports":{".":"./index.js","./cli":"./index.js","./server":"./index.js","./tui":"./index.js","./package.json":"./package.json"}});
    let code = match product {
        Product::Agy => include_str!("../agy.js"),
        Product::Dsh => {
            package["dsh"] = json!({"client":{"platform":"web","inject":["@deepseek-ai/dsh-api-session-controller"]}});
            package["exports"]["./client"] = json!("./client.js");
            files.push(("client.js", include_str!("../client.js").to_owned()));
            include_str!("../dsh.js")
        }
        Product::Claude => include_str!("../claude.js"),
        Product::Codex => include_str!("../codex.js"),
        Product::Opencode => include_str!("../opencode.js"),
    };
    files.push(("package.json", package.to_string()));
    files.push(("index.js", code.to_owned()));
    files.push((
        "bridge.js",
        format!(
            "const exe = {};\n{}",
            json!(env::current_exe()?),
            include_str!("../bridge.js")
        ),
    ));
    files.push(("tools.json", include_str!("../tools.json").to_owned()));
    let mut hashes = json!({});
    if !secret.try_exists()? {
        edits.push((secret, None, format!("{}\n", uuid::Uuid::new_v4()).into()));
    }
    for (name, contents) in files {
        let path = dir.join(name);
        let old = snapshot(&path)?;
        if let Some(old) = &old {
            ensure!(
                previous[name] == json!(Sha256::digest(old.as_bytes()).as_slice()),
                "conflict: unmanaged or edited plugin file {}",
                path.display()
            );
        }
        let normalized = format!("{}\n", contents.strip_suffix('\n').unwrap_or(&contents));
        hashes[name] = json!(Sha256::digest(normalized.as_bytes()).as_slice());
        edits.push((path, old, normalized.into()));
    }
    edits.push((manifest, original, format!("{hashes}\n").into()));
    Ok(edits)
}
