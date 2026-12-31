//! Slipstream's shortcuts on GNOME's Wayland desktop.
//!
//! X11 grabs do nothing there while a Wayland window has the keyboard, and GNOME has no shortcut
//! portal before version 48. So they are kept where people look for them: Settings, Keyboard,
//! Custom Shortcuts. Each one runs `cloudwind shortcut <keys>`, which tells the running agent.
//! Only entries of our own (`slipstream-<n>`) are ever changed.

use std::{
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
};

use cloudwind_platform::{HotkeySpec, Modifiers};

const MEDIA_KEYS: &str = "org.gnome.settings-daemon.plugins.media-keys";
const CUSTOM: &str = "org.gnome.settings-daemon.plugins.media-keys.custom-keybinding";
const FOLDER: &str = "/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/";
/// Where GNOME keeps the shortcuts of its own.
const TAKEN_BY_GNOME: [&str; 4] = [
    "org.gnome.shell.keybindings",
    "org.gnome.desktop.wm.keybindings",
    "org.gnome.mutter.keybindings",
    MEDIA_KEYS,
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Key {
    pub(super) name: String,
    pub(super) spec: HotkeySpec,
}

/// Whether this desktop keeps custom shortcuts the GNOME way.
pub(super) fn available() -> bool {
    static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        cloudwind_platform::linux::gnome_desktop()
            && crate::xdg::has_session_bus()
            && gsettings(&["get", MEDIA_KEYS, "custom-keybindings"]).is_some()
    })
}

static NEWEST: AtomicU64 = AtomicU64::new(0);
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// Make GNOME's list hold exactly these shortcuts of ours. Returns at once; the newest call wins.
pub(super) fn sync(keys: Vec<Key>, config: Option<std::path::PathBuf>) {
    let turn = NEWEST.fetch_add(1, Ordering::AcqRel) + 1;
    let _ = std::thread::Builder::new()
        .name("shelf-gnome-keys".into())
        .stack_size(128 * 1024)
        .spawn(move || {
            let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|poison| poison.into_inner());
            if NEWEST.load(Ordering::Acquire) == turn {
                write(&keys, config.as_deref());
            }
        });
}

/// Take our shortcuts out of GNOME's list. While Slipstream does not run they would do nothing and
/// still keep the keys from every app (Ctrl+Shift+V pastes in a terminal).
pub(crate) fn forget() {
    // What is still waiting to be written must not come after this.
    NEWEST.fetch_add(1, Ordering::AcqRel);
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|poison| poison.into_inner());
    let list = gsettings(&["get", MEDIA_KEYS, "custom-keybindings"]).unwrap_or_default();
    if strings(&list).iter().any(|path| is_ours(path)) {
        write(&[], None);
    }
}

fn write(keys: &[Key], config: Option<&std::path::Path>) {
    let Some(list) = gsettings(&["get", MEDIA_KEYS, "custom-keybindings"]) else {
        return;
    };
    let current = strings(&list);
    let mut next: Vec<String> =
        current.iter().filter(|path| !is_ours(path)).cloned().collect();
    for (index, key) in keys.iter().enumerate() {
        let path = format!("{FOLDER}slipstream-{index}/");
        let entry = format!("{CUSTOM}:{path}");
        let now = gsettings(&["list-recursively", &entry]).unwrap_or_default();
        for (field, value) in [
            ("name", format!("Slipstream: {}", key.name)),
            ("command", command(&key.spec, config)),
            ("binding", accelerator(&key.spec)),
        ] {
            let value = quote(&value);
            if !now.lines().any(|line| line.ends_with(&format!(" {field} {value}"))) {
                gsettings(&["set", &entry, field, &value]);
            }
        }
        next.push(path);
    }
    if next != current {
        let list: Vec<String> = next.iter().map(|path| quote(path)).collect();
        let value = if list.is_empty() {
            "@as []".to_owned()
        } else {
            format!("[{}]", list.join(", "))
        };
        gsettings(&["set", MEDIA_KEYS, "custom-keybindings", &value]);
    }
    for path in current.iter().filter(|path| is_ours(path) && !next.contains(path)) {
        gsettings(&["reset-recursively", &format!("{CUSTOM}:{path}")]);
    }
}

fn is_ours(path: &str) -> bool {
    path.strip_prefix(FOLDER)
        .is_some_and(|name| name.starts_with("slipstream-"))
}

/// What already uses these keys, in words for a message.
pub(super) fn taken_by(spec: &HotkeySpec) -> Option<String> {
    let wanted = parse_accelerator(&accelerator(spec))?;
    let uses = |line: &str| strings(line).iter().any(|a| parse_accelerator(a) == Some(wanted.clone()));
    for schema in TAKEN_BY_GNOME {
        for line in gsettings(&["list-recursively", schema]).unwrap_or_default().lines() {
            if uses(line) {
                let name = line.split(' ').nth(1).unwrap_or_default().replace('-', " ");
                return Some(format!("GNOME ({name})"));
            }
        }
    }
    let list = gsettings(&["get", MEDIA_KEYS, "custom-keybindings"])?;
    strings(&list).iter().filter(|path| !is_ours(path)).find_map(|path| {
        let entry = format!("{CUSTOM}:{path}");
        uses(&gsettings(&["get", &entry, "binding"])?).then(|| {
            gsettings(&["get", &entry, "name"])
                .and_then(|name| strings(&name).pop())
                .unwrap_or_else(|| "another custom shortcut".into())
        })
    })
}

fn gsettings(args: &[&str]) -> Option<String> {
    let out = Command::new("gsettings")
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim_end().to_owned())
}

/// The command line GNOME runs. It splits it like a shell does.
fn command(spec: &HotkeySpec, config: Option<&std::path::Path>) -> String {
    let program = std::env::current_exe()
        .ok()
        .map(|exe| exe.with_file_name("cloudwind"))
        .filter(|exe| exe.is_file())
        .unwrap_or_else(|| "cloudwind".into());
    let word = |text: &str| format!("'{}'", text.replace('\'', r"'\''"));
    let mut line = word(&program.to_string_lossy());
    if let Some(config) = config {
        line += &format!(" --config {}", word(&config.to_string_lossy()));
    }
    line + &format!(" shortcut {}", word(&spec.to_string()))
}

/// GTK's way to write a shortcut: `<Control><Shift>v`.
fn accelerator(spec: &HotkeySpec) -> String {
    let mut out = String::new();
    for (on, name) in [
        (spec.modifiers.ctrl, "<Control>"),
        (spec.modifiers.shift, "<Shift>"),
        (spec.modifiers.alt, "<Alt>"),
        (spec.modifiers.win, "<Super>"),
    ] {
        if on {
            out.push_str(name);
        }
    }
    out + &super::linux_portal::xkb_key(&spec.key)
}

fn parse_accelerator(text: &str) -> Option<(Modifiers, String)> {
    let mut modifiers = Modifiers::default();
    let mut rest = text;
    while let Some(tail) = rest.strip_prefix('<') {
        let (name, after) = tail.split_once('>')?;
        match name.to_ascii_lowercase().as_str() {
            "control" | "ctrl" | "primary" => modifiers.ctrl = true,
            "shift" => modifiers.shift = true,
            "alt" | "mod1" => modifiers.alt = true,
            "super" | "mod4" => modifiers.win = true,
            _ => return None,
        }
        rest = after;
    }
    (!rest.is_empty()).then(|| (modifiers, rest.to_ascii_lowercase()))
}

/// A string as GVariant text.
fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\\', r"\\").replace('\'', r"\'"))
}

/// The strings in GVariant text such as `['a', "it's"]`.
fn strings(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut chars = text.chars();
    while let Some(open) = chars.next() {
        if open != '\'' && open != '"' {
            continue;
        }
        let mut value = String::new();
        while let Some(c) = chars.next() {
            match c {
                '\\' => value.extend(chars.next()),
                c if c == open => break,
                c => value.push(c),
            }
        }
        found.push(value);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(text: &str) -> HotkeySpec {
        cloudwind_platform::parse_hotkey(text).unwrap()
    }

    #[test]
    fn shortcuts_are_written_the_gnome_way() {
        assert_eq!(accelerator(&spec("Alt+Shift+V")), "<Shift><Alt>v");
        assert_eq!(accelerator(&spec("Ctrl+Win+PageUp")), "<Control><Super>Page_Up");
        assert_eq!(
            parse_accelerator("<Primary><shift>V"),
            parse_accelerator(&accelerator(&spec("Ctrl+Shift+V")))
        );
        assert_ne!(
            parse_accelerator("<Super>v"),
            parse_accelerator(&accelerator(&spec("Alt+V")))
        );
        assert_eq!(parse_accelerator(""), None);
    }

    #[test]
    fn lists_survive_reading_and_writing() {
        assert!(strings("@as []").is_empty());
        let paths = ["/a/custom0/", "/it's\\here/"];
        let text = format!("[{}]", paths.map(quote).join(", "));
        assert_eq!(strings(&text), paths);
        assert_eq!(strings(r#"schema key ["it's", '<Super>v']"#), ["it's", "<Super>v"]);
    }

    #[test]
    fn only_our_own_entries_count_as_ours() {
        assert!(is_ours(&format!("{FOLDER}slipstream-0/")));
        assert!(!is_ours(&format!("{FOLDER}custom0/")));
        assert!(!is_ours("/elsewhere/slipstream-0/"));
    }
}
