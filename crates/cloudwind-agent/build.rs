fn main() {
    #[cfg(windows)]
    {
        const ICON: &str = "../../assets/brand/slipstream.ico";
        println!("cargo:rerun-if-changed={ICON}");
        println!("cargo:rerun-if-env-changed=CLOUDWIND_EXP_SEGMENT_HEAP");
        let mut res = winresource::WindowsResource::new();
        res.set_icon(ICON)
            .set("ProductName", "Slipstream")
            .set("FileDescription", "Slipstream PC Agent")
            .set("CompanyName", "Slipstream");
        if std::env::var_os("CLOUDWIND_EXP_SEGMENT_HEAP").is_some() {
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
        }
        res.compile().expect("embed Slipstream Windows resources");
    }
}
