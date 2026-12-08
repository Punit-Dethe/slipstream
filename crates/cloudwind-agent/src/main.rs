// Diagnostics only (docs/perf/HARNESS.md): lets `shelf_perf --loopback-cli` trace allocations while
// the installed app holds the single-instance lock. Never enabled in a shipped build.
#[cfg(all(windows, feature = "exp-alloc-trace"))]
#[global_allocator]
static GLOBAL: cloudwind_agent::alloc_trace::Tracking = cloudwind_agent::alloc_trace::Tracking;

fn main() -> anyhow::Result<()> {
    // The CLI's run command can also host the shelf. Set before starting threads.
    #[cfg(all(target_os = "macos", feature = "shelf"))]
    unsafe {
        std::env::set_var("SLINT_DESTROY_WINDOW_ON_HIDE", "1");
    }
    cloudwind_agent::init_process_memory();
    // The preview's video player runs as this same executable (docs/perf/VIDEO_PLAYBACK.md).
    #[cfg(feature = "shelf")]
    cloudwind_platform::video::run_video_helper_if_requested();
    // Background Shell thumbnails run as this executable too (agent `shell_thumbs`).
    #[cfg(feature = "shelf")]
    cloudwind_agent::shell_thumbs::run_helper_if_requested();
    cloudwind_agent::run_cli()
}
