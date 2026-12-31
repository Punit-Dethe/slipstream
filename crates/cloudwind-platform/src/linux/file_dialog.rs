//! The desktop's own file window, through the FileChooser portal. `zenity` and `kdialog` are not
//! installed everywhere; they are asked only where there is no portal (Sway on its own).

use std::{
    collections::HashMap,
    ffi::OsString,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU32, Ordering},
};

use zbus::{
    blocking::{Connection, Proxy},
    zvariant::{OwnedObjectPath, OwnedValue, Value},
};

use super::error;
use crate::{linux_logic::decode_file_uri_list, Result};

/// What a file window is for.
pub enum FileDialog<'a> {
    /// One file.
    Open,
    /// Any number of files.
    OpenMany,
    /// Where to save, proposing a name.
    Save(&'a str),
    /// A folder, starting in this one.
    Folder(&'a Path),
}

/// Show the file window and wait for it. Empty when it was cancelled. Blocks: not on the UI
/// thread.
pub fn choose_files(dialog: FileDialog, title: &str) -> Result<Vec<PathBuf>> {
    portal(&dialog, title).or_else(|_| helper_program(&dialog, title))
}

fn portal(dialog: &FileDialog, title: &str) -> zbus::Result<Vec<PathBuf>> {
    static CALLS: AtomicU32 = AtomicU32::new(0);
    let connection = Connection::session()?;
    let token = format!(
        "slipstream{}_{}",
        std::process::id(),
        CALLS.fetch_add(1, Ordering::Relaxed)
    );
    let sender = connection
        .unique_name()
        .map(|name| name.trim_start_matches(':').replace('.', "_"))
        .unwrap_or_default();
    // Listen before asking: a quick answer is not missed then.
    let request = Proxy::new(
        &connection,
        "org.freedesktop.portal.Desktop",
        format!("/org/freedesktop/portal/desktop/request/{sender}/{token}"),
        "org.freedesktop.portal.Request",
    )?;
    let mut responses = request.receive_signal("Response")?;

    let mut options = HashMap::from([("handle_token", Value::from(token.as_str()))]);
    let method = match dialog {
        FileDialog::Open => "OpenFile",
        FileDialog::OpenMany => {
            options.insert("multiple", true.into());
            "OpenFile"
        }
        FileDialog::Folder(start) => {
            options.insert("directory", true.into());
            // GNOME shows an error for a folder that is not there (yet).
            let start = start.ancestors().find(|folder| folder.is_dir()).unwrap_or(start);
            let mut start = start.as_os_str().as_bytes().to_vec();
            start.push(0);
            options.insert("current_folder", Value::from(start));
            "OpenFile"
        }
        FileDialog::Save(name) => {
            options.insert("current_name", Value::from(*name));
            "SaveFile"
        }
    };
    let chooser = Proxy::new(
        &connection,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.FileChooser",
    )?;
    let _: OwnedObjectPath = chooser.call(method, &("", title, options))?;
    let shown = std::time::Instant::now();
    let Some(answer) = responses.next() else {
        return Ok(Vec::new());
    };
    let (code, mut results): (u32, HashMap<String, OwnedValue>) = answer.body().deserialize()?;
    match code {
        0 => {}
        1 => return Ok(Vec::new()),
        // Closing it with Esc counts as "ended in another way", like a window that could not be
        // opened at all. That one ends at once.
        _ if shown.elapsed() > std::time::Duration::from_millis(300) => return Ok(Vec::new()),
        _ => return Err(zbus::Error::Failure("the file window ended".into())),
    }
    let uris = match results.remove("uris") {
        Some(uris) => Vec::<String>::try_from(uris)?,
        None => Vec::new(),
    };
    Ok(uris
        .iter()
        .flat_map(|uri| decode_file_uri_list(uri.as_bytes()))
        .map(|path| PathBuf::from(OsString::from_vec(path)))
        .collect())
}

fn helper_program(dialog: &FileDialog, title: &str) -> Result<Vec<PathBuf>> {
    let mut zenity = Command::new("zenity");
    zenity.args(["--file-selection", "--title", title]);
    let mut kdialog = Command::new("kdialog");
    kdialog.args(["--title", title]);
    match dialog {
        FileDialog::Open => {
            kdialog.args(["--getopenfilename", "."]);
        }
        FileDialog::OpenMany => {
            zenity.args(["--multiple", "--separator=\n"]);
            kdialog.args(["--getopenfilename", ".", "--multiple", "--separate-output"]);
        }
        FileDialog::Save(name) => {
            zenity.args(["--save", "--confirm-overwrite", &format!("--filename={name}")]);
            kdialog.args(["--getsavefilename", name]);
        }
        FileDialog::Folder(start) => {
            zenity.arg("--directory").arg("--filename").arg(start.join(""));
            kdialog.arg("--getexistingdirectory").arg(start);
        }
    }
    let output = match zenity.stdin(Stdio::null()).output() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            kdialog.stdin(Stdio::null()).output()?
        }
        output => output?,
    };
    // Both exit with 1 when the window was cancelled.
    match output.status.code() {
        Some(0) => Ok(output
            .stdout
            .split(|byte| *byte == b'\n')
            .filter(|path| !path.is_empty())
            .map(|path| PathBuf::from(OsString::from_vec(path.to_vec())))
            .collect()),
        Some(1) => Ok(Vec::new()),
        _ => Err(error("the file window failed")),
    }
}
