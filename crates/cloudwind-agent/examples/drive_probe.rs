//! Real Drive probe using a saved sign-in and a fresh namespace for each invocation.
//! Run with `edits` (default), `files`, `large`, or `contract [--second-client]`.
//! Run bandwidth measurements alone.

fn main() -> anyhow::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let default = std::env::var("SLIPSTREAM_DRIVE_PROBE_PART").unwrap_or_else(|_| "edits".into());
    let (part, second) = match args.as_slice() {
        [] => (default.as_str(), false),
        [flag] if flag == "--second-client" => ("contract", true),
        [part] if matches!(part.as_str(), "edits" | "files" | "large" | "contract") => {
            (part.as_str(), false)
        }
        [part, flag] if part == "contract" && flag == "--second-client" => (part.as_str(), true),
        _ => anyhow::bail!("Use edits, files, large, or contract [--second-client]"),
    };
    Ok(cloudwind_agent::cloud::drive::run_probe(part, second)?)
}
