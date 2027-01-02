//! Puts a downloaded and checked version in the place of this one, in the way of each system.

use std::{
    path::Path,
    process::Command,
    sync::{Arc, OnceLock},
};

use anyhow::{bail, Context, Result};

use crate::runtime::Runtime;

/// The file of a release that can be put in place here. `None`: only by hand, from the page.
pub(super) fn kind() -> Option<&'static str> {
    static KIND: OnceLock<Option<&str>> = OnceLock::new();
    *KIND.get_or_init(|| find_kind(&std::env::current_exe().ok()?))
}

#[cfg(windows)]
fn find_kind(exe: &Path) -> Option<&'static str> {
    let same = |a: &Path, b: &Path| Some(a.canonicalize().ok()? == b.canonicalize().ok()?);
    let installed = crate::install::setup_app_exe()?;
    same(installed.parent()?, exe.parent()?)?.then_some("windows-x64")
}

#[cfg(target_os = "macos")]
fn find_kind(exe: &Path) -> Option<&'static str> {
    writable(app_bundle(exe)?.parent()?).then_some("macos")
}

#[cfg(target_os = "linux")]
fn find_kind(exe: &Path) -> Option<&'static str> {
    if cfg!(not(target_arch = "x86_64")) {
        return None;
    }
    // Only this one goes on as the new version (`start_new_version`).
    if exe.file_name()? != "cloudwind-app" {
        return None;
    }
    let dir = exe.parent()?;
    if dir == Path::new("/usr/bin") {
        let tools = ["/usr/bin/pkexec", "/usr/bin/apt-get"];
        return tools.iter().all(|tool| Path::new(tool).is_file()).then_some("linux-x64-deb");
    }
    writable(dir).then_some("linux-x64")
}

#[cfg(unix)]
fn writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".perch-update-{}", std::process::id()));
    let made = std::fs::create_dir(&probe).is_ok();
    let _ = std::fs::remove_dir(&probe);
    made
}

/// `…/Perch.app` of `…/Perch.app/Contents/MacOS/cloudwind-app`.
#[cfg(any(target_os = "macos", all(test, unix)))]
fn app_bundle(exe: &Path) -> Option<std::path::PathBuf> {
    let bundle = exe.ancestors().nth(3)?;
    let inside = exe.strip_prefix(bundle).ok()?.starts_with("Contents/MacOS");
    (inside && bundle.extension()? == "app").then(|| bundle.to_path_buf())
}

fn run(command: &mut Command) -> Result<()> {
    let name = command.get_program().to_string_lossy().into_owned();
    let output = command
        .stdin(std::process::Stdio::null())
        .output()
        .with_context(|| format!("could not run {name}"))?;
    if !output.status.success() {
        bail!("{name}: {} {}", output.status, String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(())
}

/// Ends this process soon after, when all went well.
#[cfg(windows)]
pub(super) fn in_place(_runtime: &Arc<Runtime>, file: &Path, _sha256: &str) -> Result<()> {
    // The setup ends this program and starts the new one (packaging/slipstream.iss).
    run(Command::new(file).args(["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/PERCHUPDATE=1"]))?;
    // It only comes this far when the setup did not end us.
    std::thread::sleep(std::time::Duration::from_secs(20));
    bail!("the setup left this version running")
}

/// What an update left beside the app. The version before stays until the new one runs.
pub(super) fn clean_up() {
    #[cfg(target_os = "macos")]
    if let Some(place) = std::env::current_exe().ok().as_deref().and_then(app_bundle).as_deref().and_then(Path::parent) {
        for left in [NEW, OLD] {
            let _ = std::fs::remove_dir_all(place.join(left));
        }
    }
}

#[cfg(target_os = "macos")]
const NEW: &str = ".perch-new.app";
#[cfg(target_os = "macos")]
const OLD: &str = ".perch-old.app";

/// Both change places in one step, so there is an app at any moment.
#[cfg(target_os = "macos")]
fn swap(a: &Path, b: &Path) -> std::io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let a = CString::new(a.as_os_str().as_bytes())?;
    let b = CString::new(b.as_os_str().as_bytes())?;
    // SAFETY: both are valid C strings for the whole call.
    match unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_SWAP) } {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

#[cfg(target_os = "macos")]
pub(super) fn in_place(runtime: &Arc<Runtime>, file: &Path, _sha256: &str) -> Result<()> {
    let bundle = app_bundle(&std::env::current_exe()?).context("not in an app")?;
    let place = bundle.parent().context("no folder")?;
    let fresh = place.join(NEW);
    let old = place.join(OLD);
    for left in [&fresh, &old] {
        let _ = std::fs::remove_dir_all(left);
    }
    let volume = file.with_extension("volume");
    std::fs::create_dir_all(&volume)?;
    run(Command::new("/usr/bin/hdiutil")
        .args(["attach", "-nobrowse", "-readonly", "-noautoopen", "-mountpoint"])
        .arg(&volume)
        .arg(file))?;
    let copied = (|| {
        let app = std::fs::read_dir(&volume)?
            .flatten()
            .map(|entry| entry.path())
            .find(|path| path.extension().is_some_and(|kind| kind == "app"))
            .context("no app in the download")?;
        run(Command::new("/usr/bin/ditto").arg(app).arg(&fresh))
    })();
    let _ = run(Command::new("/usr/bin/hdiutil").args(["detach", "-force"]).arg(&volume));
    copied?;
    if swap(&fresh, &bundle).is_ok() {
        let _ = std::fs::rename(&fresh, &old);
    } else {
        // A disk that cannot do that.
        std::fs::rename(&bundle, &old)?;
        if let Err(error) = std::fs::rename(&fresh, &bundle) {
            std::fs::rename(&old, &bundle)?;
            return Err(error.into());
        }
    }
    Command::new("/bin/sh")
        .args(["-c", "while kill -0 \"$1\" 2>/dev/null; do sleep 0.2; done; exec /usr/bin/open \"$2\"", "sh"])
        .arg(std::process::id().to_string())
        .arg(&bundle)
        .stdin(std::process::Stdio::null())
        .spawn()?;
    crate::desktop_launch::close_desktop(runtime);
    runtime.request_shutdown();
    Ok(())
}

/// Runs as root: installs the package `$1` with the SHA-256 `$2`. The download is in a folder of
/// the user, so it is checked again where nobody else can write.
#[cfg(target_os = "linux")]
const INSTALL_PACKAGE: &str = r#"set -eu
umask 022
dir=$(mktemp -d /tmp/perch.XXXXXXXXXX)
trap 'rm -rf "$dir"' EXIT
chmod 755 "$dir"
cp -- "$1" "$dir/perch.deb"
echo "$2  $dir/perch.deb" | sha256sum --check --status
"${3:-apt-get}" install --yes --quiet "$dir/perch.deb"
"#;

#[cfg(target_os = "linux")]
pub(super) fn in_place(runtime: &Arc<Runtime>, file: &Path, sha256: &str) -> Result<()> {
    if kind() == Some("linux-x64-deb") {
        run(Command::new("/usr/bin/pkexec")
            .args(["/bin/sh", "-c", INSTALL_PACKAGE, "perch-update"])
            .arg(file)
            .arg(sha256))?;
    } else {
        let exe = std::env::current_exe()?;
        from_archive(file, exe.parent().context("no folder")?)?;
    }
    crate::linux_remote::restart_as_new_version(runtime);
    Ok(())
}

/// The programs of the .tar.gz, each put in place with one rename: all of them or none.
#[cfg(target_os = "linux")]
fn from_archive(file: &Path, place: &Path) -> Result<()> {
    let fresh = tempfile::Builder::new().prefix(".perch-new-").tempdir_in(place)?;
    run(Command::new("tar")
        .args(["--extract", "--gzip", "--strip-components=1", "--no-same-owner", "--file"])
        .arg(file)
        .arg("--directory")
        .arg(fresh.path()))?;
    let names = ["cloudwind", "cloudwind-desktop", "cloudwind-app"];
    let bin = fresh.path().join("bin");
    if let Some(missing) = names.iter().find(|name| !bin.join(name).is_file()) {
        bail!("{missing} is not in the download");
    }
    let old = fresh.path().join("old");
    std::fs::create_dir(&old)?;
    for name in names {
        if place.join(name).exists() {
            std::fs::copy(place.join(name), old.join(name)).context("could not keep the old version")?;
        }
    }
    for name in names {
        if let Err(error) = std::fs::rename(bin.join(name), place.join(name)) {
            for name in names {
                let _ = std::fs::rename(old.join(name), place.join(name));
            }
            return Err(error.into());
        }
    }
    Ok(())
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub(super) fn in_place(_runtime: &Arc<Runtime>, _file: &Path, _sha256: &str) -> Result<()> {
    bail!("not on this system")
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn the_app_around_the_program() {
        assert_eq!(
            app_bundle(Path::new("/Applications/Perch.app/Contents/MacOS/cloudwind-app")),
            Some("/Applications/Perch.app".into())
        );
        assert_eq!(app_bundle(Path::new("/home/me/target/release/cloudwind-app")), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn two_apps_change_places() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a.app"), dir.path().join("b.app"));
        for (app, text) in [(&a, "a"), (&b, "b")] {
            std::fs::create_dir(app).unwrap();
            std::fs::write(app.join("in"), text).unwrap();
        }
        swap(&a, &b).unwrap();
        assert_eq!(std::fs::read(a.join("in")).unwrap(), b"b");
        assert_eq!(std::fs::read(b.join("in")).unwrap(), b"a");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_package_is_checked_again_before_it_is_installed() {
        let dir = tempfile::tempdir().unwrap();
        let package = dir.path().join("a package.deb");
        std::fs::write(&package, "new").unwrap();
        let sha256 = "11507a0e2f5e69d5dfa40a62a1bd7b6ee57e6bcd85c67c9b8431b36fff21c437";
        let install = |sha256: &str| {
            run(Command::new("/bin/sh").args(["-c", INSTALL_PACKAGE, "sh"]).arg(&package).args([sha256, "/bin/echo"]))
        };
        install(sha256).unwrap();
        std::fs::write(&package, "changed").unwrap();
        assert!(install(sha256).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_archive_replaces_the_programs_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let stage = dir.path().join("slipstream-9.8.7/bin");
        let place = dir.path().join("place");
        std::fs::create_dir_all(&stage).unwrap();
        std::fs::create_dir(&place).unwrap();
        std::fs::write(place.join("mine.txt"), "mine").unwrap();
        for name in ["cloudwind", "cloudwind-desktop"] {
            std::fs::write(stage.join(name), "new").unwrap();
            std::fs::write(place.join(name), "old").unwrap();
        }
        let archive = dir.path().join("new.tar.gz");
        let pack = || {
            run(Command::new("tar").arg("-czf").arg(&archive).arg("-C").arg(dir.path()).arg("slipstream-9.8.7"))
                .unwrap()
        };
        pack();
        // One is missing: nothing is touched.
        assert!(from_archive(&archive, &place).is_err());
        assert_eq!(std::fs::read(place.join("cloudwind")).unwrap(), b"old");
        std::fs::write(stage.join("cloudwind-app"), "new").unwrap();
        pack();
        from_archive(&archive, &place).unwrap();
        for name in ["cloudwind", "cloudwind-desktop", "cloudwind-app"] {
            assert_eq!(std::fs::read(place.join(name)).unwrap(), b"new");
        }
        assert_eq!(std::fs::read_dir(&place).unwrap().count(), 4);
    }
}
