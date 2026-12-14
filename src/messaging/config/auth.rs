use super::{Product, configured, installations, read, registrations, snapshot};
use crate::{Value, json};
use anyhow::{Context, Result, ensure};
use sha2::Sha256;
use std::path::Path;

pub(in crate::messaging) fn authenticate(product: Product, args: &Value) -> Result<bool> {
    let dir = super::super::account::directory()?;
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
