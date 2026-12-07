fn main() {
    // `cfg(windows)` here is the host (winresource is a host build-dependency); the resource and
    // manifest are only for Windows targets, so cross builds (e.g. `cargo check --target
    // aarch64-apple-darwin` from Windows) skip them.
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        const ICON: &str = "../../assets/brand/slipstream.ico";
        println!("cargo:rerun-if-changed={ICON}");
        let mut res = winresource::WindowsResource::new();
        res.set_icon(ICON)
            .set("ProductName", "Slipstream")
            .set("FileDescription", "Slipstream PC Agent")
            .set("CompanyName", "Slipstream");
        // Segment heap (Windows 10 2004+; older builds ignore the element) and Per-Monitor DPI v2
        // awareness declared in the manifest so early OS/shell/DLL calls use physical coordinates
        // before `SetProcessDpiAwarenessContext` runs. Measurements: docs/perf/A-process-memory.md.
        res.set_manifest(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
      <heapType xmlns="http://schemas.microsoft.com/SMI/2020/WindowsSettings">SegmentHeap</heapType>
    </windowsSettings>
  </application>
</assembly>
"#,
        );
        res.compile().expect("embed Slipstream Windows resources");
    }
    delay_load_rare_dlls();
}

/// Secret sealing (DPAPI, `crypt32.dll`) and the CredUI fallback prompt (`credui.dll`) are only
/// used when a secret is captured or revealed. As static imports they (and ~8 dependencies:
/// ncrypt, msasn1, dpapi, cabinet, dnsapi, netutils, …) load at process start and stay resident.
/// Delay-loading defers that to the first call. docs/perf/P-post-feature-memory.md.
fn delay_load_rare_dlls() {
    let target_windows = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let target_msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    if target_windows && target_msvc {
        for dll in ["credui.dll", "crypt32.dll"] {
            println!("cargo:rustc-link-arg=/DELAYLOAD:{dll}");
        }
        println!("cargo:rustc-link-arg=delayimp.lib");
    }
}
