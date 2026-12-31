//! How this window looks (dark, narrow sidebar), remembered next to the settings of Slipstream.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use slint::ComponentHandle;

use crate::{DesktopTheme, MainWindow, SidebarState};

#[derive(Serialize, Deserialize, Default, Clone, PartialEq, Debug)]
#[serde(default)]
struct Look {
    dark: bool,
    compact: bool,
}

fn file() -> Option<PathBuf> {
    Some(crate::api::token_file()?.with_file_name("desktop.json"))
}

fn parse(bytes: &[u8]) -> Look {
    serde_json::from_slice(bytes).unwrap_or_default()
}

/// Show the window as it was, and remember every change from now on.
pub fn attach(window: &MainWindow) {
    if let Some(bytes) = file().and_then(|file| std::fs::read(file).ok()) {
        let look = parse(&bytes);
        window.global::<DesktopTheme>().set_dark(look.dark);
        window.global::<SidebarState>().set_compact(look.compact);
    }
    let weak = window.as_weak();
    window.global::<SidebarState>().on_changed_look(move || {
        let (Some(window), Some(file)) = (weak.upgrade(), file()) else { return };
        let look = Look {
            dark: window.global::<DesktopTheme>().get_dark(),
            compact: window.global::<SidebarState>().get_compact(),
        };
        let written = serde_json::to_vec(&look).map_err(Into::into).and_then(|json| std::fs::write(file, json));
        if let Err(err) = written {
            eprintln!("could not remember the look of the window: {err}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_broken_file_is_the_default_look() {
        assert_eq!(parse(b"{\"dark\":"), Look::default());
        assert_eq!(parse(b"{\"dark\":true,\"later\":1}"), Look { dark: true, compact: false });
    }
}
