//! `update.json`, as docs/UPDATES.md describes it: what is new, and the file for each system.

use std::collections::HashMap;

use anyhow::{bail, Context, Result};
use cloudwind_core::base64::{engine::general_purpose::STANDARD, Engine};
use ring::signature::{UnparsedPublicKey, ECDSA_P256_SHA256_ASN1};
use serde::{Deserialize, Serialize};

pub(super) const MAX_BYTES: u64 = 64 * 1024;
const MAX_FILE: u64 = 1024 * 1024 * 1024;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Note {
    pub title: String,
    pub text: String,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct File {
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct Manifest {
    format: u32,
    pub version: String,
    #[serde(default)]
    pub date: String,
    pub notes: Vec<Note>,
    #[serde(default)]
    pub files: HashMap<String, File>,
}

/// Three numbers, so that versions compare.
pub(super) fn numbers(version: &str) -> Option<[u32; 3]> {
    let mut parts = version.split('.').map(|part| {
        (part.len() <= 6 && part.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| part.parse().ok())
            .flatten()
    });
    let numbers = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(numbers)
}

pub(super) fn is_newer(version: &str, current: &str) -> bool {
    matches!((numbers(version), numbers(current)), (Some(a), Some(b)) if a > b)
}

/// Nothing in `bytes` is looked at before the signature fits.
pub(super) fn read(bytes: &[u8], signature: &str, key: &str) -> Result<Manifest> {
    let key = STANDARD.decode(key).context("update key")?;
    let signature = STANDARD.decode(signature.trim()).context("update signature")?;
    UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, key)
        .verify(bytes, &signature)
        .map_err(|_| anyhow::anyhow!("the update is not signed by us"))?;
    let mut manifest: Manifest = serde_json::from_slice(bytes).context("update.json")?;
    if manifest.format != 1 || numbers(&manifest.version).is_none() {
        bail!("update.json of another kind");
    }
    manifest.notes.truncate(6);
    for note in &mut manifest.notes {
        note.title = note.title.chars().take(40).collect();
        note.text = note.text.chars().take(140).collect();
    }
    manifest.files.retain(|_, file| {
        !file.name.is_empty()
            && !file.name.starts_with('.')
            && file.name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            && (1..=MAX_FILE).contains(&file.size)
            && file.sha256.len() == 64
    });
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;

    const JSON: &[u8] = include_bytes!("../../../../docs/fixtures/update/update.json");
    const SIGNATURE: &str = include_str!("../../../../docs/fixtures/update/update.json.sig");
    const KEY: &str = include_str!("../../../../docs/fixtures/update/public-key.txt");

    #[test]
    fn reads_what_the_release_script_signed() {
        let manifest = read(JSON, SIGNATURE, KEY.trim()).unwrap();
        assert_eq!(manifest.version, "9.8.7");
        assert_eq!(manifest.notes.len(), 2);
        for kind in ["windows-x64", "macos", "linux-x64-deb", "linux-x64", "android"] {
            assert!(manifest.files.contains_key(kind), "{kind}");
        }
    }

    #[test]
    fn refuses_anything_that_was_changed_or_signed_by_others() {
        let mut changed = JSON.to_vec();
        let at = changed.windows(5).position(|part| part == b"9.8.7").unwrap();
        changed[at] = b'8';
        assert!(read(&changed, SIGNATURE, KEY.trim()).is_err());
        assert!(read(JSON, SIGNATURE, super::super::KEY).is_err());
        assert!(read(JSON, "", KEY.trim()).is_err());
    }

    #[test]
    fn versions_only_go_up() {
        for (version, current, newer) in [
            ("0.2.5", "0.2.4", true),
            ("0.10.0", "0.9.9", true),
            ("1.0.0", "0.99.99", true),
            ("0.2.4", "0.2.4", false),
            ("0.2.3", "0.2.4", false),
            ("0.2", "0.1.0", false),
            ("0.2.5-beta", "0.2.4", false),
            ("0.2.5.1", "0.2.4", false),
            ("+1.2.3", "0.2.4", false),
        ] {
            assert_eq!(is_newer(version, current), newer, "{version} after {current}");
        }
    }
}
