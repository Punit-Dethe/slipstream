# Softbuffer 0.4.8

The workspace pins the crates.io 0.4.8 source here to add a premultiplied-alpha
presentation mode. `src/backends/cg.rs` changes behavior, and one line in `wayland/buffer.rs` (below). The
`appkit-premultiplied` feature applies to AppKit windows declared non-opaque.
X11 surfaces keep the upstream contract.

Slint supplies premultiplied ARGB words. CoreGraphics reads them as BGRA bytes
and publishes an immutable CGImage through the layer. The surface keeps one
mutable render buffer and reports age one after a successful present, so Slint
can repaint dirty regions. An image snapshot requires a full buffer copy. The
presenter clears and detaches the layer on teardown.

The original source is dual-licensed under MIT and Apache 2.0. The license
texts in this directory come from the crate.

Wayland buffers are ARGB instead of XRGB, so a window can have round corners. Slint's software
renderer writes premultiplied pixels with their alpha.
