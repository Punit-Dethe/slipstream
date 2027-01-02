use std::{
    cell::Cell,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    thread,
    time::{SystemTime, UNIX_EPOCH},
};

use serde::Deserialize;
use serde_json::{json, Value};
use slint::{ComponentHandle, Weak};

use crate::{api::Api, MainWindow, SettingsState};

const ENDPOINT: &str = "/api/cloud-backup";
const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;
const TIB: u64 = 1024 * GIB;

thread_local! {
    static ACTION_FAILED: Cell<bool> = const { Cell::new(false) };
}

#[derive(Deserialize)]
struct Snapshot {
    account: String,
    email: Option<String>,
    enabled: bool,
    collections_enabled: bool,
    activity: String,
    last_sync: Option<u64>,
    backed_up: u64,
    waiting: u64,
    over_limit: u64,
    bytes_used: u64,
    drive_free: Option<u64>,
    limits: Limits,
    deletion_pending: bool,
    message: Option<String>,
    #[serde(default)]
    switch: Option<Switch>,
}

/// Signed in to a different Google account than this computer last used.
#[derive(Deserialize)]
struct Switch {
    devices: Vec<String>,
    unsent: u64,
    #[serde(default)]
    group_conflict: bool,
}

#[derive(Deserialize)]
struct Limits {
    file_bytes: u64,
    total_bytes: u64,
    reserve_bytes: u64,
}

pub fn attach(window: &MainWindow, api: Api) {
    let settings = window.global::<SettingsState>();
    let reading = Arc::new(AtomicBool::new(false));
    let revision = Arc::new(AtomicU64::new(0));
    {
        let weak = window.as_weak();
        let api = api.clone();
        let reading = reading.clone();
        let revision = revision.clone();
        settings.on_cloud_refresh(move || {
            let Some(w) = weak.upgrade() else { return };
            if w.global::<SettingsState>().get_cloud_busy() || reading.swap(true, Ordering::Relaxed)
            {
                return;
            }
            let started = revision.load(Ordering::Relaxed);
            let weak = weak.clone();
            let api = api.clone();
            let reading = reading.clone();
            let revision = revision.clone();
            thread::spawn(move || {
                let result = api.get(ENDPOINT);
                let released = reading.clone();
                if weak
                    .upgrade_in_event_loop(move |w| {
                        reading.store(false, Ordering::Relaxed);
                        if started == revision.load(Ordering::Relaxed) {
                            if let Ok(snapshot) = result {
                                apply(&w, snapshot);
                            }
                        }
                    })
                    .is_err()
                {
                    released.store(false, Ordering::Relaxed);
                }
            });
        });
    }
    {
        let weak = window.as_weak();
        let api = api.clone();
        let revision = revision.clone();
        settings.on_cloud_action(move |action| {
            if let Some(w) = weak.upgrade().filter(|w| w.get_page() == crate::welcome::PAGE) {
                let settings = w.global::<SettingsState>();
                if action == "sign_in" && !matches!(settings.get_cloud_account().as_str(),
                    "signed_out" | "sign_in_again") {
                    return;
                }
            }
            let body = match action.as_str() {
                "enable" => json!({"action": "set_enabled", "enabled": true}),
                "disable" => json!({"action": "set_enabled", "enabled": false}),
                action => json!({"action": action}),
            };
            post(&weak, &api, &revision, body);
        });
    }
    // Both answers that replace this computer's data pick a file first, off the UI thread.
    let picking = Arc::new(AtomicBool::new(false));
    {
        let weak = window.as_weak();
        let api = api.clone();
        let revision = revision.clone();
        let picking = picking.clone();
        settings.on_cloud_switch(move |save_copy| {
            if !save_copy {
                post(
                    &weak,
                    &api,
                    &revision,
                    json!({"action": "switch_account", "copy": null}),
                );
                return;
            }
            let name = crate::copy_dialog::default_name(
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |time| time.as_secs()),
            );
            pick(
                &weak,
                &api,
                &revision,
                &picking,
                move || crate::copy_dialog::save(&name),
                |path| json!({"action": "switch_account", "copy": path}),
            );
        });
    }
    {
        let weak = window.as_weak();
        let api = api.clone();
        let revision = revision.clone();
        settings.on_cloud_restore(move || {
            pick(
                &weak,
                &api,
                &revision,
                &picking,
                crate::copy_dialog::open,
                |path| json!({"action": "restore_copy", "path": path}),
            );
        });
    }
    {
        let weak = window.as_weak();
        settings.on_cloud_save_limits(move |file, total, reserve| {
            let bytes = |gb: &str| {
                gb.trim()
                    .replace(',', ".")
                    .parse::<f64>()
                    .ok()
                    .filter(|gb| (0.0..=1e6).contains(gb))
                    .map(|gb| (gb * GIB as f64) as u64)
            };
            let (Some(file), Some(total), Some(reserve)) =
                (bytes(&file), bytes(&total), bytes(&reserve))
            else {
                if let Some(w) = weak.upgrade() {
                    w.global::<SettingsState>().set_cloud_message(
                        "Enter each limit as a number of GB, such as 2 or 0.5.".into(),
                    );
                }
                return;
            };
            post(
                &weak,
                &api,
                &revision,
                json!({
                    "action": "set_limits",
                    "file_bytes": file,
                    "total_bytes": total,
                    "reserve_bytes": reserve,
                }),
            );
        });
    }
}

pub fn refresh(window: &MainWindow) {
    window.global::<SettingsState>().invoke_cloud_refresh();
}

fn post(weak: &Weak<MainWindow>, api: &Api, revision: &AtomicU64, body: Value) {
    let Some(window) = weak.upgrade() else { return };
    let settings = window.global::<SettingsState>();
    if settings.get_cloud_busy() {
        return;
    }
    revision.fetch_add(1, Ordering::Relaxed);
    ACTION_FAILED.set(false);
    settings.set_cloud_busy(true);
    settings.set_cloud_message("".into());
    let weak = weak.clone();
    let api = api.clone();
    thread::spawn(move || {
        let result = api.post(ENDPOINT, &body);
        let _ = weak.upgrade_in_event_loop(move |w| {
            let settings = w.global::<SettingsState>();
            settings.set_cloud_busy(false);
            match result {
                Ok(snapshot) => apply(&w, snapshot),
                Err(err) => {
                    ACTION_FAILED.set(true);
                    settings.set_cloud_message(err.to_string().into());
                }
            }
        });
    });
}

/// Open a file picker on its own thread, then post `body(path)`. Cancelling posts nothing.
fn pick(
    weak: &Weak<MainWindow>,
    api: &Api,
    revision: &Arc<AtomicU64>,
    picking: &Arc<AtomicBool>,
    choose: impl FnOnce() -> anyhow::Result<Option<PathBuf>> + Send + 'static,
    body: impl FnOnce(String) -> Value + Send + 'static,
) {
    if picking.swap(true, Ordering::Relaxed) {
        return;
    }
    let (weak, api, revision, picking) =
        (weak.clone(), api.clone(), revision.clone(), picking.clone());
    thread::spawn(move || {
        let chosen = choose();
        picking.store(false, Ordering::Relaxed);
        let _ = weak.clone().upgrade_in_event_loop(move |w| match chosen {
            Ok(Some(path)) => post(
                &weak,
                &api,
                &revision,
                body(path.to_string_lossy().into_owned()),
            ),
            Ok(None) => {}
            Err(err) => w
                .global::<SettingsState>()
                .set_cloud_message(err.to_string().into()),
        });
    });
}

fn changes_not_reached(unsent: u64) -> String {
    match unsent {
        0 => String::new(),
        1 => "1 change on this computer has not reached another device yet.".into(),
        n => format!("{n} changes on this computer have not reached another device yet."),
    }
}

fn apply(window: &MainWindow, snapshot: Snapshot) {
    let settings = window.global::<SettingsState>();
    let activity = match (snapshot.account.as_str(), snapshot.activity.as_str()) {
        ("waiting_for_browser", _) => "Finish signing in in your browser.".into(),
        ("signed_out" | "sign_in_again", _) if snapshot.deletion_pending => {
            "Sign in again to finish deleting the backup.".into()
        }
        ("sign_in_again", _) => "Sign in again to resume cloud backup.".into(),
        (_, "switching") => "Switching Google accounts…".into(),
        (_, "restoring") => "Restoring this computer from the copy…".into(),
        ("signed_in", _) if snapshot.switch.is_some() => "Waiting for your answer below.".into(),
        (_, "deleting") => "Deleting the backup from Google Drive…".into(),
        (_, "delete_failed") => snapshot
            .message
            .as_deref()
            .unwrap_or("Backup deletion is unfinished. Retry deletion.")
            .into(),
        ("signed_in", "paused") if snapshot.enabled => {
            "Paused while collection syncing is off.".into()
        }
        ("signed_in", "paused") => "Cloud backup is off.".into(),
        (_, "syncing") => "Syncing…".into(),
        (_, "offline") => "Offline. Perch will try again.".into(),
        (_, "rate_limited") => {
            "Google Drive is limiting requests. Perch will try again.".into()
        }
        (_, "over_limit") => "Backup is waiting for space or a higher limit.".into(),
        (_, "error") => snapshot
            .message
            .as_deref()
            .unwrap_or("Cloud backup couldn't finish. Try Sync now.")
            .into(),
        (_, "up_to_date") => match snapshot.last_sync {
            Some(when) => format!("Up to date · {}", ago(when)),
            None => "Up to date".into(),
        },
        _ => String::new(),
    };
    let activity_tone = match (snapshot.account.as_str(), snapshot.activity.as_str()) {
        ("waiting_for_browser", _) | (_, "syncing" | "switching" | "restoring") => "blue",
        ("signed_out" | "sign_in_again", _) if snapshot.deletion_pending => "red",
        ("sign_in_again", _) | (_, "delete_failed" | "error") => "red",
        ("signed_in", "up_to_date") if snapshot.enabled => "green",
        _ => "neutral",
    };
    let free = snapshot.drive_free.map(size).unwrap_or_default();
    if snapshot.account != "signed_in" {
        settings.set_cloud_confirming(false);
        settings.set_cloud_editing(false);
    }
    let switching = snapshot.switch.is_some();
    if !switching {
        // The next warning starts with a copy again.
        settings.set_cloud_save_copy(true);
    }
    let (devices, unsent, group_conflict) =
        snapshot.switch.map_or((String::new(), 0, false), |s| {
            (s.devices.join(", "), s.unsent, s.group_conflict)
        });
    settings.set_cloud_synced(match snapshot.last_sync {
        Some(when) => ago(when).into(),
        None => "Not yet".into(),
    });
    settings.set_cloud_switching(switching);
    settings.set_cloud_switch_group_conflict(group_conflict);
    settings.set_cloud_switch_devices(devices.into());
    settings.set_cloud_switch_unsent(changes_not_reached(unsent).into());
    settings.set_cloud_replacing(matches!(
        snapshot.activity.as_str(),
        "switching" | "restoring"
    ));
    settings.set_cloud_account(snapshot.account.into());
    settings.set_cloud_email(snapshot.email.unwrap_or_default().into());
    settings.set_cloud_enabled(snapshot.enabled);
    settings.set_cloud_can_sync(snapshot.enabled && snapshot.collections_enabled);
    settings.set_cloud_toggle(snapshot.enabled);
    settings.set_cloud_deleting(snapshot.activity == "deleting");
    settings.set_cloud_delete_pending(snapshot.deletion_pending);
    settings.set_cloud_activity(activity.into());
    settings.set_cloud_activity_tone(activity_tone.into());
    let mut backed_up = match snapshot.backed_up {
        1 => "1 item".to_owned(),
        n => format!("{n} items"),
    };
    backed_up += &format!(" · {}", size(snapshot.bytes_used));
    if snapshot.waiting > 0 {
        backed_up += &format!(" · {} waiting", snapshot.waiting);
    }
    if snapshot.over_limit > 0 {
        backed_up += &format!(" · {} over the limit", snapshot.over_limit);
    }
    settings.set_cloud_backed_up(backed_up.into());
    settings.set_cloud_free(free.into());
    settings.set_cloud_file_gb(gigabytes(snapshot.limits.file_bytes));
    settings.set_cloud_total_gb(gigabytes(snapshot.limits.total_bytes));
    settings.set_cloud_reserve_gb(gigabytes(snapshot.limits.reserve_bytes));
    if let Some(message) = snapshot.message {
        ACTION_FAILED.set(false);
        settings.set_cloud_message(message.into());
    } else if !ACTION_FAILED.get() {
        settings.set_cloud_message("".into());
    }
}

fn gigabytes(bytes: u64) -> slint::SharedString {
    let text = format!("{:.2}", bytes as f64 / GIB as f64);
    text.trim_end_matches('0').trim_end_matches('.').into()
}

fn size(bytes: u64) -> String {
    match bytes {
        0 => "0 MB".into(),
        1..MIB => "less than 1 MB".into(),
        _ if bytes >= TIB => format!("{:.1} TB", bytes as f64 / TIB as f64),
        _ if bytes >= GIB => format!("{:.1} GB", bytes as f64 / GIB as f64),
        _ => format!("{:.0} MB", bytes as f64 / MIB as f64),
    }
}

fn ago(when: u64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(when, |time| time.as_secs());
    ago_from(when, now)
}

fn ago_from(when: u64, now: u64) -> String {
    let minutes = now.saturating_sub(when) / 60;
    match minutes {
        0 => "just now".into(),
        1..60 => format!("{minutes} min ago"),
        60..1440 => format!("{} h ago", minutes / 60),
        1440..2880 => "1 day ago".into(),
        _ => format!("{} days ago", minutes / 1440),
    }
}

pub(crate) fn opened(api: &crate::api::Api) {
    let _ = api.post_optional_json(
        "/api/cloud-backup",
        &serde_json::json!({ "action": "opened" }),
        std::time::Duration::from_secs(1),
    );
}

#[cfg(test)]
mod tests {
    use super::{ago_from, changes_not_reached, size, Snapshot, GIB, MIB};

    #[test]
    fn sizes_use_the_largest_fitting_unit() {
        assert_eq!(size(0), "0 MB");
        assert_eq!(size(10), "less than 1 MB");
        assert_eq!(size(183 * MIB), "183 MB");
        assert_eq!(size(12 * GIB + GIB / 2), "12.5 GB");
        assert_eq!(size(5_119 * GIB), "5.0 TB");
    }

    #[test]
    fn the_switch_warning_reads_from_the_snapshot() {
        let snapshot: Snapshot = serde_json::from_value(serde_json::json!({
            "account": "signed_in", "email": null, "enabled": true,
            "collections_enabled": true, "activity": "paused", "last_sync": null,
            "backed_up": 0, "waiting": 0, "over_limit": 0, "bytes_used": 0,
            "drive_free": null, "deletion_pending": false, "message": null,
            "limits": {"file_bytes": 1, "total_bytes": 1, "reserve_bytes": 1},
            "switch": {"devices": ["Desk", "Pixel"], "unsent": 3}
        }))
        .unwrap();
        let switch = snapshot.switch.unwrap();
        assert_eq!(switch.devices.join(", "), "Desk, Pixel");
        assert_eq!(
            changes_not_reached(switch.unsent),
            "3 changes on this computer have not reached another device yet."
        );
        assert_eq!(changes_not_reached(0), "");
    }

    #[test]
    fn ago_formats_minutes_hours_and_days() {
        assert_eq!(ago_from(1000, 1020), "just now");
        assert_eq!(ago_from(1000, 1060), "1 min ago");
        assert_eq!(ago_from(1000, 1300), "5 min ago");
        assert_eq!(ago_from(1000, 4600), "1 h ago");
        assert_eq!(ago_from(1000, 11_800), "3 h ago");
        assert_eq!(ago_from(1000, 87_400), "1 day ago");
        assert_eq!(ago_from(1000, 260_200), "3 days ago");
    }
}
