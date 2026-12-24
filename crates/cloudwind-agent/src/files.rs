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

/// A file name that is safe on Windows, macOS and Linux and can't escape the destination folder.
pub fn safe_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .filter(|c| !cloudwind_core::origin::is_direction_control(*c))
        .map(|c| if c.is_control() || "<>:\"|?*".contains(c) { '_' } else { c })
        .collect();
    // Windows silently strips trailing dots and spaces, which would make `a.jpg.` collide with `a.jpg`.
    let mut s = cleaned.trim().trim_end_matches(['.', ' ']).to_string();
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
        // The cut can expose a new trailing dot or space.
        s.truncate(s.trim_end_matches(['.', ' ']).len());
    }
    if s.is_empty() {
        return "file".into();
    }
    s
}

/// Pick a path in `dir` that doesn't exist yet: `a.jpg`, `a (1).jpg`, ...
pub(crate) fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if first.symlink_metadata().is_err() {
        return first;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (name, String::new()),
    };
    (1..)
        .map(|i| dir.join(format!("{stem} ({i}){ext}")))
        .find(|p| p.symlink_metadata().is_err())
        .unwrap()
}

const EXPORT_PREFIX: &str = ".slipstream-export-";

/// Remove interrupted exports from the last run of this profile.
pub(crate) fn recover_exports(journal_dir: &Path) -> Result<()> {
    let entries = match fs::read_dir(journal_dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err.into()),
    };
    for entry in entries {
        let journal = entry?.path();
        let Ok(path) = fs::read(&journal).and_then(|bytes| {
            serde_json::from_slice::<PathBuf>(&bytes).map_err(std::io::Error::other)
        }) else {
            continue;
        };
        if path.file_name().is_some_and(|name| name.to_string_lossy().starts_with(EXPORT_PREFIX)) {
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(err.into()),
            }
        }
        fs::remove_file(journal)?;
    }
    Ok(())
}

/// Publish a complete copy without replacing a concurrently created destination.
pub(crate) fn export_file(
    dir: &Path,
    name: &str,
    journal_dir: &Path,
    write: impl FnOnce(&mut File) -> std::io::Result<()>,
) -> Result<PathBuf> {
    fs::create_dir_all(dir)?;
    fs::create_dir_all(journal_dir)?;
    let staging = std::path::absolute(dir)?.join(format!("{EXPORT_PREFIX}{}", random_id()));
    let mut journal = tempfile::NamedTempFile::new_in(journal_dir)?;
    serde_json::to_writer(journal.as_file_mut(), &staging)?;
    journal.as_file().sync_all()?;
    let stage_file = fs::OpenOptions::new().create_new(true).write(true).open(&staging)?;
    let stage_path = tempfile::TempPath::try_from_path(staging)?;
    let mut copy = tempfile::NamedTempFile::from_parts(stage_file, stage_path);
    write(copy.as_file_mut())?;
    copy.as_file().sync_all()?;
    let name = safe_name(name);
    loop {
        let dest = unique_path(dir, &name);
        match copy.persist_noclobber(&dest) {
            Ok(_) => return Ok(dest),
            Err(err) if err.error.kind() == std::io::ErrorKind::AlreadyExists => copy = err.file,
            Err(err) => return Err(err.error.into()),
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filename_truncation_keeps_a_valid_windows_suffix() {
        let stem = "x".repeat(MAX_NAME_BYTES - 1);
        assert_eq!(safe_name("invoice\u{202E}fdp.exe"), "invoicefdp.exe");
        assert_eq!(safe_name(&format!("{stem} .extension-is-too-long")), stem);
        assert_eq!(safe_name(&format!("{stem}.extension-is-too-long")), stem);
        assert_eq!(
            safe_name(&format!("{}extension-is-too-long", ".".repeat(MAX_NAME_BYTES))),
            "file"
        );
        assert_eq!(
            safe_name(&format!("{}.png", "é".repeat(MAX_NAME_BYTES))),
            format!("{}.png", "é".repeat((MAX_NAME_BYTES - 4) / 2))
        );
    }
}
