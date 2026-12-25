//! Native pickers: a copy of this computer's data to save or restore, and the folder for received
//! files. Each one blocks, so call them off the UI thread. `Ok(None)` means the user cancelled.

use std::path::PathBuf;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::process::{Command, Output, Stdio};

const FAILED: &str = "Couldn't open the file window. Try again";

/// "Slipstream copy 2026-12-22.tar" for the day `unix_secs` falls on (UTC).
pub fn default_name(unix_secs: u64) -> String {
    // Days to a civil date (Howard Hinnant's algorithm).
    let z = (unix_secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("Slipstream copy {year:04}-{month:02}-{day:02}.tar")
}

#[cfg(windows)]
fn dialog(save: bool, name: &str) -> anyhow::Result<Option<PathBuf>> {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};
    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, GetSaveFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR,
        OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };

    let mut buf = vec![0u16; 4_096];
    for (slot, unit) in buf.iter_mut().zip(name.encode_utf16()) {
        *slot = unit;
    }
    let filter: Vec<u16> = "Slipstream copy (*.tar)\0*.tar\0All files (*.*)\0*.*\0\0"
        .encode_utf16()
        .collect();
    let ext: Vec<u16> = "tar\0".encode_utf16().collect();
    let title: Vec<u16> = if save {
        "Save a copy\0"
    } else {
        "Restore from a copy\0"
    }
    .encode_utf16()
    .collect();
    // SAFETY: an all-zero OPENFILENAMEW is the documented empty value; every pointer set below
    // outlives the call.
    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.lpstrFilter = filter.as_ptr();
    ofn.lpstrFile = buf.as_mut_ptr();
    ofn.nMaxFile = buf.len() as u32;
    ofn.lpstrTitle = title.as_ptr();
    ofn.lpstrDefExt = ext.as_ptr();
    ofn.Flags = OFN_EXPLORER | OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST;
    let ok = if save {
        ofn.Flags |= OFN_OVERWRITEPROMPT;
        // SAFETY: see above.
        unsafe { GetSaveFileNameW(&mut ofn) }
    } else {
        ofn.Flags |= OFN_FILEMUSTEXIST;
        // SAFETY: see above.
        unsafe { GetOpenFileNameW(&mut ofn) }
    };
    if ok == 0 {
        return Ok(None);
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Ok(Some(PathBuf::from(OsString::from_wide(&buf[..len]))))
}

#[cfg(target_os = "macos")]
fn dialog(save: bool, name: &str) -> anyhow::Result<Option<PathBuf>> {
    let script = if save {
        format!(
            "POSIX path of (choose file name with prompt \"Save a copy\" default name \"{}\")",
            name.replace('"', "")
        )
    } else {
        "POSIX path of (choose file with prompt \"Restore from a copy\")".into()
    };
    picked(
        Command::new("/usr/bin/osascript")
            .stdin(Stdio::null())
            .args(["-e", &script])
            .output(),
    )
}

#[cfg(target_os = "linux")]
fn dialog(save: bool, name: &str) -> anyhow::Result<Option<PathBuf>> {
    let mut zenity = Command::new("zenity");
    zenity.stdin(Stdio::null()).arg("--file-selection");
    if save {
        zenity.args([
            "--save",
            "--confirm-overwrite",
            &format!("--filename={name}"),
        ]);
    }
    let output = zenity.output();
    if output
        .as_ref()
        .is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound)
    {
        let mut kdialog = Command::new("kdialog");
        kdialog.stdin(Stdio::null());
        if save {
            kdialog.args(["--getsavefilename", name]);
        } else {
            kdialog.args(["--getopenfilename", "."]);
        }
        return picked(kdialog.output());
    }
    picked(output)
}

#[cfg(windows)]
fn folder_dialog(start: &str) -> anyhow::Result<Option<PathBuf>> {
    Ok(cloudwind_platform::pick_folder(
        "Choose a folder for received files",
        std::path::Path::new(start),
    )?)
}

#[cfg(target_os = "macos")]
fn folder_dialog(_start: &str) -> anyhow::Result<Option<PathBuf>> {
    picked(
        Command::new("/usr/bin/osascript")
            .stdin(Stdio::null())
            .args([
                "-e",
                "POSIX path of (choose folder with prompt \"Choose a folder for received files\")",
            ])
            .output(),
    )
}

#[cfg(target_os = "linux")]
fn folder_dialog(start: &str) -> anyhow::Result<Option<PathBuf>> {
    let output = Command::new("zenity")
        .stdin(Stdio::null())
        .args(["--file-selection", "--directory"])
        .arg(format!("--filename={start}/"))
        .output();
    if output
        .as_ref()
        .is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound)
    {
        return picked(
            Command::new("kdialog")
                .stdin(Stdio::null())
                .args(["--getexistingdirectory", start])
                .output(),
        );
    }
    picked(output)
}

/// Every picker here exits 1 on cancel and prints the path on success.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn picked(output: std::io::Result<Output>) -> anyhow::Result<Option<PathBuf>> {
    let output = output.map_err(|_| anyhow::anyhow!(FAILED))?;
    if output.status.code() == Some(1) {
        return Ok(None);
    }
    anyhow::ensure!(output.status.success(), FAILED);
    let path = String::from_utf8(output.stdout)?;
    let path = path.trim_end_matches('\n');
    Ok((!path.is_empty()).then(|| PathBuf::from(path)))
}

/// Where to save a copy, proposing `name`.
pub fn save(name: &str) -> anyhow::Result<Option<PathBuf>> {
    dialog(true, name).map_err(|_| anyhow::anyhow!(FAILED))
}

/// A copy to restore from.
pub fn open() -> anyhow::Result<Option<PathBuf>> {
    dialog(false, "").map_err(|_| anyhow::anyhow!(FAILED))
}

/// A folder for received files, starting at `start`.
pub fn folder(start: &str) -> anyhow::Result<Option<PathBuf>> {
    folder_dialog(start).map_err(|_| anyhow::anyhow!("Couldn't open the folder window. Try again"))
}

#[cfg(test)]
mod tests {
    use super::default_name;

    #[test]
    fn the_proposed_name_carries_the_date() {
        assert_eq!(default_name(0), "Slipstream copy 1970-01-01.tar");
        assert_eq!(default_name(951_782_400), "Slipstream copy 2000-02-29.tar");
        assert_eq!(
            default_name(1_798_000_000),
            "Slipstream copy 2026-12-23.tar"
        );
    }
}
