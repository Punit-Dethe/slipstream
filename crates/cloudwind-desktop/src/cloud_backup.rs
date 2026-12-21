use std::{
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
            let body = match action.as_str() {
                "enable" => json!({"action": "set_enabled", "enabled": true}),
                "disable" => json!({"action": "set_enabled", "enabled": false}),
                action => json!({"action": action}),
            };
            post(&weak, &api, &revision, body);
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
    let settings = window.global::<SettingsState>();
    if settings.get_category() == "General" {
        settings.invoke_cloud_refresh();
    }
}

fn post(weak: &Weak<MainWindow>, api: &Api, revision: &AtomicU64, body: Value) {
    let Some(window) = weak.upgrade() else { return };
    let settings = window.global::<SettingsState>();
    if settings.get_cloud_busy() {
        return;
    }
    revision.fetch_add(1, Ordering::Relaxed);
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
                Err(err) => settings.set_cloud_message(err.to_string().into()),
            }
        });
    });
}

fn apply(window: &MainWindow, snapshot: Snapshot) {
    let settings = window.global::<SettingsState>();
    let activity = match (snapshot.account.as_str(), snapshot.activity.as_str()) {
        ("waiting_for_browser", _) => "Finish signing in in your browser.".into(),
        ("signed_out" | "sign_in_again", _) if snapshot.deletion_pending => {
            "Sign in again to finish deleting the backup.".into()
        }
        ("sign_in_again", _) => "Sign in again to resume cloud backup.".into(),
        (_, "deleting") => "Deleting the backup from Google Drive…".into(),
        (_, "delete_failed") => "Could not finish deleting the backup. You can retry.".into(),
        ("signed_in", "paused") if snapshot.enabled => {
            "Paused while collection syncing is off.".into()
        }
        ("signed_in", "paused") => "Cloud backup is off.".into(),
        (_, "syncing") => "Syncing…".into(),
        (_, "offline") => "Offline. Slipstream will try again.".into(),
        (_, "rate_limited") => {
            "Google Drive is limiting requests. Slipstream will try again.".into()
        }
        (_, "over_limit") => "Backup is waiting for space or a higher limit.".into(),
        (_, "error") => "Some changes could not sync.".into(),
        (_, "up_to_date") => match snapshot.last_sync {
            Some(when) => format!("Up to date · checked {}", ago(when)),
            None => "Up to date".into(),
        },
        _ => String::new(),
    };
    let activity_tone = match (snapshot.account.as_str(), snapshot.activity.as_str()) {
        ("waiting_for_browser", _) | (_, "syncing") => "blue",
        ("signed_out" | "sign_in_again", _) if snapshot.deletion_pending => "red",
        ("sign_in_again", _) | (_, "delete_failed" | "error") => "red",
        ("signed_in", "up_to_date") if snapshot.enabled => "green",
        _ => "neutral",
    };
    let usage = match snapshot.drive_free {
        Some(free) => format!(
            "{} used by Slipstream · {} free in Google Drive",
            size(snapshot.bytes_used),
            size(free)
        ),
        None => format!("{} used by Slipstream", size(snapshot.bytes_used)),
    };
    if snapshot.account != "signed_in" {
        settings.set_cloud_confirming(false);
        settings.set_cloud_editing(false);
    }
    settings.set_cloud_account(snapshot.account.into());
    settings.set_cloud_email(snapshot.email.unwrap_or_default().into());
    settings.set_cloud_enabled(snapshot.enabled);
    settings.set_cloud_can_sync(snapshot.enabled && snapshot.collections_enabled);
    settings.set_cloud_toggle(snapshot.enabled);
    settings.set_cloud_deleting(snapshot.activity == "deleting");
    settings.set_cloud_delete_pending(snapshot.deletion_pending);
    settings.set_cloud_activity(activity.into());
    settings.set_cloud_activity_tone(activity_tone.into());
    settings.set_cloud_usage(usage.into());
    let mut counts = format!("{} backed up", snapshot.backed_up);
    if snapshot.waiting > 0 {
        counts += &format!(" · {} waiting", snapshot.waiting);
    }
    if snapshot.over_limit > 0 {
        counts += &format!(" · {} over the limit", snapshot.over_limit);
    }
    settings.set_cloud_counts(counts.into());
    settings.set_cloud_file_gb(gigabytes(snapshot.limits.file_bytes));
    settings.set_cloud_total_gb(gigabytes(snapshot.limits.total_bytes));
    settings.set_cloud_reserve_gb(gigabytes(snapshot.limits.reserve_bytes));
    settings.set_cloud_message(snapshot.message.unwrap_or_default().into());
}

fn gigabytes(bytes: u64) -> slint::SharedString {
    let text = format!("{:.2}", bytes as f64 / GIB as f64);
    text.trim_end_matches('0').trim_end_matches('.').into()
}

fn size(bytes: u64) -> String {
    match bytes {
        0 => "0 MB".into(),
        1..MIB => "less than 1 MB".into(),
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
        1 => "1 minute ago".into(),
        2..60 => format!("{minutes} minutes ago"),
        60..120 => "1 hour ago".into(),
        120..1440 => format!("{} hours ago", minutes / 60),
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
    use super::ago_from;

    #[test]
    fn ago_formats_minutes_hours_and_days() {
        assert_eq!(ago_from(1000, 1020), "just now");
        assert_eq!(ago_from(1000, 1060), "1 minute ago");
        assert_eq!(ago_from(1000, 1300), "5 minutes ago");
        assert_eq!(ago_from(1000, 4600), "1 hour ago");
        assert_eq!(ago_from(1000, 11_800), "3 hours ago");
        assert_eq!(ago_from(1000, 87_400), "1 day ago");
        assert_eq!(ago_from(1000, 260_200), "3 days ago");
    }
}
