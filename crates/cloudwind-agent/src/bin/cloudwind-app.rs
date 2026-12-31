#![cfg_attr(windows, windows_subsystem = "windows")]

// Diagnostics only (docs/perf/HARNESS.md); never enabled in a shipped build.
#[cfg(all(windows, feature = "exp-alloc-trace"))]
#[global_allocator]
static GLOBAL: cloudwind_agent::alloc_trace::Tracking = cloudwind_agent::alloc_trace::Tracking;

fn main() {
    // Set before any threads start, including on direct scratch-profile launches.
    #[cfg(all(target_os = "macos", feature = "shelf"))]
    unsafe {
        std::env::set_var("SLINT_DESTROY_WINDOW_ON_HIDE", "1");
    }
    #[cfg(all(target_os = "linux", feature = "shelf"))]
    {
        cloudwind_platform::linux::survive_xwayland_restart();
        cloudwind_platform::linux::init_x11_scale_env();
    }
    cloudwind_agent::init_process_memory();
    // The preview's video player runs as this same executable (docs/perf/VIDEO_PLAYBACK.md).
    #[cfg(feature = "shelf")]
    cloudwind_platform::video::run_video_helper_if_requested();
    // Background Shell thumbnails run as this executable too (agent `shell_thumbs`).
    #[cfg(feature = "shelf")]
    cloudwind_agent::shell_thumbs::run_helper_if_requested();
    if let Err(e) = cloudwind_agent::run_desktop_app() {
        #[cfg(windows)]
        {
            use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
            let title: Vec<u16> = "Slipstream\0".encode_utf16().collect();
            let text: Vec<u16> = format!("Slipstream couldn't start.\n\n{e:#}\0").encode_utf16().collect();
            unsafe {
                MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR);
            }
        }
        #[cfg(not(windows))]
        eprintln!("Slipstream error: {e:#}");
        std::process::exit(1);
    }
    #[cfg(all(target_os = "linux", feature = "shelf"))]
    cloudwind_agent::linux_remote::start_new_version();
}
