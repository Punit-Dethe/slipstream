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
        // Segment heap (Windows 10 2004+; older builds ignore the element). The shelf's freed
        // memory goes back to the OS instead of staying committed in the NT heap, and large
        // per-frame render buffers are reused instead of VirtualAlloc'd each frame.
        // Measurements: docs/perf/A-process-memory.md.
        res.set_manifest(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <heapType xmlns="http://schemas.microsoft.com/SMI/2020/WindowsSettings">SegmentHeap</heapType>
    </windowsSettings>
  </application>
</assembly>
"#,
        );
        res.compile().expect("embed Slipstream Windows resources");
    }
}
