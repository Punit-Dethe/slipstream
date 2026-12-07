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
}
