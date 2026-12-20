//! Real-Google smoke check for the Drive store and cross-client `drive.file` visibility.
//!
//! Prerequisites:
//! - A Google Cloud project with the Google Drive API enabled and a Desktop OAuth client.
//! - `SLIPSTREAM_GOOGLE_CLIENT_ID` and `SLIPSTREAM_GOOGLE_CLIENT_SECRET` set in the environment
//!   when building/running (read at build time via `option_env!`).
//!
//! Single-client run (sign in, write small + 20 MiB resumable objects, read full + ranged,
//! list, observe put/delete via `changed()`, and clean up only its own probe folder):
//!   PowerShell:
//!     $env:SLIPSTREAM_GOOGLE_CLIENT_ID = "..."
//!     $env:SLIPSTREAM_GOOGLE_CLIENT_SECRET = "..."
//!     cargo run -p cloudwind-agent --features shelf --example drive_probe
//!   Bash / zsh:
//!     SLIPSTREAM_GOOGLE_CLIENT_ID="..." SLIPSTREAM_GOOGLE_CLIENT_SECRET="..." \
//!       cargo run -p cloudwind-agent --features shelf --example drive_probe
//!
//! Cross-client visibility check (second Desktop OAuth client in the same Google project):
//!   Also set `SLIPSTREAM_GOOGLE_SECOND_CLIENT_ID` and `SLIPSTREAM_GOOGLE_SECOND_CLIENT_SECRET`,
//!   then pass `-- --second-client`:
//!     cargo run -p cloudwind-agent --features shelf --example drive_probe -- --second-client
//!
//! Sign in with the same Google account for both prompts. The probe isolates itself under a
//! random namespace in a temporary "Slipstream" folder, deletes only its own files and folder
//! on exit, and keeps tokens in memory (temporary local SQLite dir only).

fn main() -> anyhow::Result<()> {
    let second_client = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => false,
        [flag] if flag == "--second-client" => true,
        _ => anyhow::bail!("Use --second-client to check a second OAuth client"),
    };
    Ok(cloudwind_agent::cloud::drive::run_probe(second_client)?)
}
