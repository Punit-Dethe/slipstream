use std::{path::PathBuf, time::SystemTime};

use anyhow::{Context, Result};
use cloudwind_shelf_core::{
    capture::execute_capture_in_category, sqlite::SqliteStore, CaptureInput, CaptureOutcome,
    CapturePolicy,
};

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let profile = PathBuf::from(
        args.next()
            .context("expected a scratch profile directory")?,
    );
    let items: usize = args
        .next()
        .context("expected item count")?
        .to_string_lossy()
        .parse()?;
    // Refuse an existing state directory so this can only populate a fresh fixture.
    let state = profile.join("state");
    std::fs::create_dir(&state)?;
    let store = SqliteStore::open_in_state_dir(&state)?;
    let policy = CapturePolicy {
        enabled: true,
        ..Default::default()
    };
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)?
        .as_secs();
    for i in 0..items {
        let input = CaptureInput {
            text: Some(format!("Synthetic shelf benchmark item {i:05}")),
            ..Default::default()
        };
        let outcome = execute_capture_in_category(&store, &store, &input, &policy, now, None)?;
        anyhow::ensure!(
            matches!(outcome, CaptureOutcome::Stored(rows) if rows.len() == 1 && rows[0].inserted),
            "expected a new item at index {i}"
        );
    }
    Ok(())
}
