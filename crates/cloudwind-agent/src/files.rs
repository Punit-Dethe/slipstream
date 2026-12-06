use std::{
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
};

use anyhow::Result;

const MAX_NAME_BYTES: usize = 200;
const RESERVED: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1",
    "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// A single-level subfolder name safe on Windows/macOS/Linux (cannot traverse or create hidden dot-dirs
/// A file name that is safe on Windows, macOS and Linux and can't escape the destination folder.
pub fn safe_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .map(|c| if c.is_control() || "<>:\"|?*".contains(c) { '_' } else { c })
        .collect();
    // Windows silently strips trailing dots and spaces, which would make `a.jpg.` collide with `a.jpg`.
    let mut s = cleaned.trim().trim_end_matches(['.', ' ']).to_string();
    if s.is_empty() {
        return "file".into();
    }
    let stem = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    if RESERVED.contains(&stem.as_str()) {
        s = format!("_{s}");
    }
    if s.len() > MAX_NAME_BYTES {
        let (stem, ext) = match s.rsplit_once('.') {
            Some((st, e)) if !st.is_empty() && e.len() <= 16 => (st.to_string(), format!(".{e}")),
            _ => (s.clone(), String::new()),
        };
        let mut cut = MAX_NAME_BYTES.saturating_sub(ext.len());
        while !stem.is_char_boundary(cut) {
            cut -= 1;
        }
        s = format!("{}{}", &stem[..cut], ext);
    }
    s
}

/// Pick a path in `dir` that doesn't exist yet: `a.jpg`, `a (1).jpg`, ...
pub(crate) fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (name, String::new()),
    };
    (1..)
        .map(|i| dir.join(format!("{stem} ({i}){ext}")))
        .find(|p| !p.exists())
        .unwrap()
}

pub(crate) fn move_file(from: &Path, to: &Path, sha256: &str) -> Result<()> {
    if fs::rename(from, to).is_ok() {
        return Ok(());
    }
    let staging = to.with_file_name(format!(".cloudwind-incoming-{sha256}.tmp"));
    fs::copy(from, &staging)?;
    if let Err(e) = fs::rename(&staging, to) {
        let _ = fs::remove_file(&staging);
        return Err(e.into());
    }
    fs::remove_file(from)?;
    Ok(())
}

pub fn random_id() -> String {
    let mut b = [0u8; 16];
    File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .unwrap_or_else(|_| b = (std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos())
        .to_le_bytes());
    b.iter().map(|x| format!("{x:02x}")).collect()
}
