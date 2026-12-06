fn main() -> anyhow::Result<()> {
    // The preview's video player runs as this same executable (docs/perf/VIDEO_PLAYBACK.md).
    #[cfg(feature = "shelf")]
    cloudwind_platform::video::run_video_helper_if_requested();
    cloudwind_agent::run_cli()
}
