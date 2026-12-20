//! Run with a Google Desktop OAuth client and Drive API enabled in its project.
//! Set SLIPSTREAM_GOOGLE_CLIENT_ID and SLIPSTREAM_GOOGLE_CLIENT_SECRET, then run:
//! cargo run -p cloudwind-agent --features shelf --example drive_probe
//!
//! To check cross-client visibility, also set SLIPSTREAM_GOOGLE_SECOND_CLIENT_ID and
//! SLIPSTREAM_GOOGLE_SECOND_CLIENT_SECRET to a second Desktop client in the same project:
//! cargo run -p cloudwind-agent --features shelf --example drive_probe -- --second-client
//!
//! Use the same Google account for both sign-ins. The probe creates a temporary Slipstream
//! folder and removes its files on exit. It uses temporary local storage and in-memory tokens.

fn main() -> anyhow::Result<()> {
    let second_client = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => false,
        [flag] if flag == "--second-client" => true,
        _ => anyhow::bail!("Use --second-client to check a second OAuth client"),
    };
    Ok(cloudwind_agent::cloud::drive::run_probe(second_client)?)
}
