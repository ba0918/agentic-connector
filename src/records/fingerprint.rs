use crate::Value;
use sha2::{Digest, Sha256};
use std::fmt::Write;

// The original digest uses json.dumps(sort_keys=True), including its spaces,
// ASCII escapes, and signed exponents padded to at least two digits.
fn quoted(out: &mut String, text: &str) {
    let escaped = serde_json::to_string(text).expect("JSON strings are serializable");
    for unit in escaped.encode_utf16() {
        if unit < 127 {
            out.push(unit as u8 as char);
        } else {
            let _ = write!(out, "\\u{unit:04x}");
        }
    }
}

fn canonical(out: &mut String, v: &Value, legacy: bool) {
    match v {
        Value::String(text) => quoted(out, text),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                canonical(out, item, legacy);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (index, (key, item)) in map.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                quoted(out, key);
                out.push_str(": ");
                canonical(out, item, legacy);
            }
            out.push('}');
        }
        Value::Number(n) if n.is_f64() => out.push_str(&python_float(n, legacy)),
        _ => {
            let _ = write!(out, "{v}");
        }
    }
}

fn python_float(n: &serde_json::Number, legacy: bool) -> String {
    // serde_json rounds shortest decimal ties like Python. Its fixed
    // notation extends one decade further, through exponent -5.
    let decimal = if legacy {
        format!("{:?}", n.as_f64().unwrap_or_default())
    } else {
        n.to_string()
    };
    if let Some((base, power)) = decimal.split_once('e')
        && let Ok(exp) = power.parse::<i32>()
    {
        format!("{base}e{exp:+03}")
    } else if let Some(digits) = decimal.trim_start_matches('-').strip_prefix("0.0000")
        && digits.starts_with(|c: char| matches!(c, '1'..='9'))
    {
        let sign = if decimal.starts_with('-') { "-" } else { "" };
        let (first, rest) = digits.split_at(1);
        let dot = if rest.is_empty() { "" } else { "." };
        format!("{sign}{first}{dot}{rest}e-05")
    } else {
        decimal
    }
}

pub fn fingerprint(profile: &Value, entry: &Value) -> String {
    digest(profile, entry, false)
}

pub fn legacy_fingerprint(profile: &Value, entry: &Value) -> String {
    digest(profile, entry, true)
}

fn digest(profile: &Value, entry: &Value, legacy: bool) -> String {
    let mut launch = profile.clone();
    if let Some(obj) = launch.as_object_mut() {
        obj.remove("quota");
    }
    let settings = Value::Array(vec![launch, Value::Bool(entry["allow_unverified"] == true)]);
    let mut encoded = String::new();
    canonical(&mut encoded, &settings, legacy);
    let mut hex = String::with_capacity(64);
    for byte in Sha256::digest(encoded) {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::json;
    #[test]
    fn python_hash_handles_escaped_arguments_and_ignores_quota() {
        let profile = json!({
            "args":["☃😀", "a\t\n\"\\\u{7f}", ""], "command":"a",
            "total":1e-5, "idle":1.25, "permission":"deny", "history":"h", "quota":"go"
        });
        let entry = json!({"allow_unverified":true});
        let expected = "8702b6e8d2c092f40da16948e601f1211dfd4a9fa1c2b5996066f264f52b62dd";
        assert_eq!(fingerprint(&profile, &entry), expected);
        assert_eq!(legacy_fingerprint(&profile, &entry), expected);
    }
    #[test]
    fn python_profile_hash_rounds_decimal_ties_to_even() {
        let profile = json!({"idle":64.0 + 1.0 / 32768.0,"total":1e16});
        assert_eq!(
            legacy_fingerprint(&profile, &json!({})),
            "ced5b0a140223f01b374d2d29f9d18468ba3e4e30018d862842ea2af57f86620"
        );
        assert_eq!(
            fingerprint(&profile, &json!({})),
            "cf4830430b799601dbd4eecb8da4e5ff46f8165ab4832130f327a87ec79eaf94"
        );
    }
    #[test]
    fn python_switches_to_scientific_notation_below_one_ten_thousandth() {
        let profile = json!({"idle":1.23456789e-5,"total":1e-4});
        assert_eq!(
            fingerprint(&profile, &json!({})),
            "2176356ace0172b82721488d1ca0edf111519a2a4446751f8346b95e44956f0b"
        );
    }
    #[test]
    fn python_profile_hash_survives_unicode_and_float_formatting() {
        let profile = json!({"args":["日本語😃"],"command":"cmd","idle":1e-5,"total":1e6,"history":"id","permission":"deny"});
        assert_eq!(
            fingerprint(&profile, &json!({})),
            "d8f1af644a2f9067476a50c90d84f29a589c0c48b36cb71919b1809ad793569f"
        );
    }
}
