# macOS shelf memory

The shelf renders into a reusable software buffer on macOS. A patched
softbuffer 0.4.8 AppKit presenter passes premultiplied pixels to a
`CALayer` as a CGImage. Slint uses the buffer's age to redraw dirty
regions. The presenter copies the updated buffer into an immutable
snapshot for Core Animation, which can outlive the render call.

The agent asks winit to destroy its native shelf window on hide. That clears
the layer and drops the render buffer and display link. The shared hide path
then suspends the controller, releases SQLite's page cache, prunes device
subscriptions, and calls `malloc_zone_pressure_relief`. The existing idle
release handles settled background activity. Slint's winit display link
drives frames on macOS 14 and later, with winit's redraw fallback on 12 and
13. The animation durations come from the existing shelf components.

## Measurement

`tools/macos-shelf-memory.sh` starts a fresh agent for each item count with
its own scratch configuration, scratch store and synthetic text fixtures.
The local API opens and hides the shelf. The harness confirms visibility by
checking the agent's popup-menu-level window through Core Graphics.

The Mac job uploads RSS (KiB), thread counts, Activity Monitor's physical
footprint and the full `vmmap -summary` categories, including dirty and
swapped or compressed memory. Clean mapped pages can contribute to RSS
without increasing physical footprint. [Apple's memory accounting guide](https://developer.apple.com/documentation/xcode/analyzing-the-memory-usage-of-your-metal-app)

To repeat in a macOS desktop session, build and sign the bundle, build the
fixture tools, then run the harness from the repository root.

```sh
sh packaging/package-macos.sh
codesign --force --deep --sign - target/Slipstream.app
cargo build --release -p cloudwind-agent --features shelf --bin cloudwind --example macos_memory_seed
bash tools/macos-shelf-memory.sh target/Slipstream.app/Contents/MacOS/cloudwind-app /tmp/slipstream-memory-results
```

Clipboard capture defaults to off in the harness. CI enables
`SLIPSTREAM_MEMORY_CAPTURE=1` in its dedicated runner session and compares
closed idle wakeups with capture enabled and disabled.

## Attribution

The FemtoVG baseline already ran with destroy-on-hide. Slint winit's
OpenGL renderer clears its graphics context during suspension and winit
destroys the native window. At 5,000 items it still retained 1.97 MiB of
dirty IOSurface memory 60 seconds after a single hide, and 39.4 MiB after
20 cycles. IOSurfaces grew from 4 regions after one hide to 42 after
20 cycles. The OpenGL GLSL region and IOAccelerator mappings also
survived hide. [FemtoVG baseline run](https://github.com/Punit-Dethe/slipstream/actions/runs/47679001345)

The baseline malloc zones held 2.52 MiB in live allocations before the
first open, 8.63 MiB open and 4.26 MiB after 20 cycles. AppKit and
Core Animation still account for part of the process floor, including a
0.98 MiB CG backing store after hide. The stacks fell to 0.33 MiB
of dirty pages, with 11 threads after 20 cycles. The SQLite cache and
the UI's item models are released by the existing hide path. VM
categories group several clients in the same malloc zones, so they
cannot isolate the font cache, SQLite and the Slint item tree by owner.

## Alternatives

- **FemtoVG with destroy-on-hide.** The baseline recovered 5.2 MiB of
  footprint on the first hide at 5,000 items. The retained IOSurfaces
  made the result worse with each subsequent reopen.
- **Unmodified softbuffer.** Its CoreGraphics presenter interprets the
  high byte as padding and allocates a new render buffer for every frame.
  The transparent window needs that byte for premultiplied alpha.
- **Direct IOSurface presentation.** A compositor-safe buffer handoff
  would be needed to prevent repaint from mutating pixels that Core
  Animation still reads. The CGImage snapshot keeps that ownership
  simple at the cost of a visible-frame copy.

## Verify on a real Mac

- Check the top shelf against a notched display and an external display with
  different scale factors. Inspect the black notch inset, transparent corners
  and menu-bar overlap. Move across Spaces and run a fullscreen app.
- Check hover reveal, hotkey, Cmd+F, click-through, Escape, image preview,
  drag and drop, and paste-back into the prior app.
- Measure time to first frame and frame intervals on 60 Hz and ProMotion
  displays while opening, scrolling and previewing images. Check macOS 12
  or 13 separately for the fallback frame clock.
- Repeat idle, capture burst and 20-cycle measurements on an otherwise
  idle desktop session. Use Instruments VM Tracker and Allocations if
  the remaining dirty memory needs attribution inside the allocator.
