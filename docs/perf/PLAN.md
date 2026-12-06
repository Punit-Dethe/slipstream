# Optimisation phase (1.1): shelf and notches

Started 2026-12-06. Each session reads the shared context below, then its own section.

### Context (shared by all four optimisation sessions)

Slipstream (the code still says "cloudwind") is a Rust workspace for Windows: a background agent with a hover/hotkey **shelf** (Slint 1.19.1, software renderer, our own Win32 layered-window platform in `crates/cloudwind-shelf-ui/src/windows.rs` + `adapter.rs`, `crates/cloudwind-platform/src/windows/layered.rs`) plus small **notches** (the top-centre notch, and the separate non-activating status notch: `status_notch.slint`, `notch_motion.rs`). The main exe is `cloudwind-app.exe`, built by `cargo build --release -p cloudwind-agent --features shelf`.

We are starting the **optimisation phase** of 1.1. The owner's words: the bar for memory optimisation is *research level*; the shelf and notches must use as little memory as possible at every moment and must feel extremely fluid and fast. Priority order: **memory first, then speed/fluidity, binary size last**. A bigger binary is fine when it buys speed (e.g. `opt-level = 3` on hot crates). Scope is **only the shelf and the notches** (plus the agent process they live in). Not the `cloudwind-desktop` app, not Android.

Read first: `docs/SIZE_MEMORY.md`, `docs/audit/MEMORY_STORAGE_AUDIT.md`, `docs/SHELF_PLAN.md`, `docs/SHELF_PREVIEW.md`, `docs/HOVER_TRIGGER.md`. Earlier work already did: working-set trim on hide (`runtime::trim_memory`: HeapCompact + SetProcessWorkingSetSizeEx), 1 KiB text prefixes in the card model, shared icon bytes, bounded thumbnail decode, idle-wakeup reductions. Known numbers: 500 items open ≈ 7.7 MiB private bytes / 5.5 MiB private WS; closed after 20 cycles 7.6 MiB private bytes but only 0.26 MiB private WS (i.e. committed memory is not returned). Beat these, and find what nobody has looked at yet.

Four sessions run in parallel, each in its own worktree, on separate areas:
- **A (Claude)**: measurement harness + process-level memory (heap/allocator, commit after close, fonts, threads, lifecycle).
- **B (Claude)**: render pipeline and windows (shelf + notches): frame cost, buffers, partial redraw, open latency, frame pacing, compiler opt levels.
- **C (Gemini)**: data path: card model, store→model updates, thumbnails/image cache, search, preview memory.
- **D (Gemini)**: the Slint UI tree: element/instance count, hidden subtrees, timers/animations/bindings that cost CPU or memory while open or closed.
Stay in your own area. If you find something big in another area, write it in your report instead of fixing it. Keep diffs local (especially in `app.slint` and `lib.rs`, which C and D both touch) so the branches merge cleanly.

### How to work

1. **Measure before you change anything**, with a reproducible method, then measure again after each change. Report numbers for: private bytes (commit), private working set, total working set, peak, thread count, and for speed: wall time and/or frame time (median and p95/p99), CPU time. Use release builds for numbers. Use the same scenario before and after. Say how many runs and the spread. A change that doesn't measurably help memory or speed gets reverted, even if it looks clever.
2. Think like a researcher: profile first (ETW/WPR, `GetProcessMemoryInfo`, heap walks, counting allocations with a counting global allocator in a test/example build, `cargo bloat`, per-frame timing). Rank the costs by size, attack the biggest first. Consider Windows-specific tools (segment heap, `SetProcessInformation` memory priority, `OfferVirtualMemory`/`DiscardVirtualMemory`, `VirtualAlloc` with `MEM_RESET`, `SetThreadStackGuarantee`, thread stack reserve sizes, lazy init).
3. Trade-offs: memory wins must not make the shelf slower to open or less smooth; if a trade-off is needed (e.g. drop something on close vs keep it for a fast reopen), measure both sides and pick, explaining why in your report. Hover-open must stay instant.
4. **Behaviour and look must not change.** Same pixels, same interactions, same animations (unless you're making an animation smoother at the same design). Keep: hover-open takes keyboard focus (the owner wants this; don't remove `activate_foreground`/AttachThreadInput), hide doesn't call `SetForegroundWindow(previous)`, preview not draggable, Ctrl/Shift selection, drag-to-send box, notch timings (250 ms open / 200 ms close ease-out). Dark theme only. No new user-facing features or settings.
5. Write your findings to your own doc: `docs/perf/<A|B|C|D>-<short-name>.md` (method, baseline table, each change with before/after, what you tried and rejected and why, what's left). Don't edit `docs/SIZE_MEMORY.md` or `docs/ROADMAP-1.1.md` (the orchestrator does that).

### Rules (keep exactly)

- Never touch the real `%USERPROFILE%\.config\cloudwind` in tests or measurements. Use scratch profiles/configs under `%TEMP%` and loopback ports in the 49xxx range (pick a random base to avoid colliding with the other sessions).
- Don't move the user's mouse or steal focus. Don't show windows that grab focus on the user's desktop. The owner is using this PC. Headless/offscreen measurement or posting messages to your own windows is fine.
- Only kill processes you started (track PIDs). The owner's own Slipstream may be running from `C:\Projects\cloudwind\target\release\cloudwind-app.exe`; never kill or replace it. Build in your own worktree's target dir.
- Don't build the release zip. Don't touch keystores or secrets.
- Keep the app lean: no unrequested features.
- Tests must pass: `cargo test --workspace --features cloudwind-agent/shelf --no-fail-fast`. If you change visuals by accident, `cargo run -p cloudwind-shelf-ui --example screenshots` regenerates `docs/screenshots/shelf/`; any PNG diff must be explained (the timing-dependent `15h2_card_drag_send_fade_in.png` may wobble; restore it with `git checkout`).
- Commit on your branch with clear messages. Don't push, don't merge, don't touch other branches. The orchestrator merges.

### Report back (final message)

Short: the top wins with before → after numbers, anything risky the owner should test by hand in the real app (what to try, what it should feel like), what you rejected, and the biggest remaining opportunities (including ones in other sessions' areas).

## Session A: measurement harness + process-level memory (shelf agent)

### Part 1: harness (do this first; the other sessions and the orchestrator will reuse it)
Build a reproducible measurement tool for the **real** shelf agent (release `cloudwind-app.exe` / `cloudwind.exe --features shelf`), e.g. a `crates/cloudwind-agent/examples/shelf_perf.rs` or a script under `tools/perf/`, documented in `docs/perf/HARNESS.md`. It must:
- Create a scratch profile under `%TEMP%` with seeded libraries (0, 500, 5,000 items; a realistic mix of text, links, images with thumbnails, colours, a few collections incl. a Grain one), and point the agent at it (check how existing tests/audits pointed the agent at scratch config and ports).
- Drive the shelf without the user's mouse or focus: hotkey/`WM_HOTKEY` or whatever internal trigger exists, posted to the agent's own windows; open → idle → scroll → search → open preview → close preview → hide; 20 open/close cycles; status notch show/hide.
- Record per state: private bytes, private WS (`WorkingSetPrivate`), total WS, peak WS/commit, thread count, handle/GDI/USER object counts, CPU time; and timing: trigger → first presented frame, hide → window gone, and per-frame times during the open animation and scrolling if you can get them (an env var or feature-gated trace in the adapter is fine if it costs nothing when off).
- Output a table/CSV so before/after can be diffed. Several runs, report median and spread.
Run it on the current code and commit the baseline in `docs/perf/A-process-memory.md`.

### Part 2: process-level memory work (your area)
Go after what lives in the process rather than in the card list or renderer:
- **Committed memory after close** (7.6 MiB private bytes stays committed after hide while WS is trimmed). Find out what it is (heap walk by heap, by allocation size; Slint/fontique font collection; glyph caches; renderer buffers; SQLite page cache; thread stacks) and decide what to free on hide vs keep for a fast reopen. Measure the reopen cost of each choice.
- **Allocator/heap research**: Windows segment heap (`<heapType>SegmentHeap</heapType>` in the app manifest; check how the exe embeds its manifest), the default NT heap + LFH, mimalloc (with its purge/decommit options), and whatever else is credible. Compare commit, WS, fragmentation after 20 cycles, and open/scroll speed. Pick one with data.
- **Fonts**: what does Slint load (system font enumeration, font DB, fallback fonts, embedded fonts)? Can it be narrowed/lazy, and is its memory freed on hide?
- **Threads**: count, purpose, stack reservation and commit for each thread in the agent; shrink stack reserves where safe; avoid threads that exist only while idle.
- **Lifecycle**: lazily create things only when first needed (status notch window, preview machinery, drag machinery, about panel), and release what's cheap to rebuild. The shelf window, model and closed-state should be as close to zero as possible without hurting hover-open speed.
- `SetProcessInformation(ProcessMemoryPriority)` / power throttling (EcoQoS) for the hidden state, if it measurably helps without slowing hover-open.
- SQLite settings in the agent (cache_size, mmap) only as they affect the shelf process memory.
Files you'll likely touch: `crates/cloudwind-agent/src/{runtime.rs,shelf_ui.rs,tray.rs,main or lib.rs}`, the exe manifest/build.rs, Cargo deps. Avoid `windows.rs`/`adapter.rs` render code (session B) and the card model in `lib.rs` (session C) except for narrow hooks.

## Session B: render pipeline and windows (shelf + notches)

Your area: everything from "Slint wants a frame" to "pixels on screen", for the shelf window and both notch windows.
- **Per-frame cost**: profile a frame of the shelf (open animation, hover over cards, scrolling the card row, pill row scrolling, drag-to-send fade, preview open). Where does the time go: Slint software renderer rasterisation, our pixel conversion/copy into the DIB, `UpdateLayeredWindowIndirect`, allocation per frame? Remove per-frame allocations and copies; render straight into the DIB section if possible.
- **Partial redraw**: we use `RepaintBufferType::ReusedBuffer`. Check that dirty regions are actually used end-to-end (Slint dirty region → only those rows converted → `UPDATELAYEREDWINDOWINFO.prcDirty`). Animations that move the whole window or alpha should not force full re-rasterisation when the content didn't change (e.g. use the window's SourceConstantAlpha / position for whole-window fades and slides instead of re-rendering, if it gives the same look).
- **Buffers**: how many full-size buffers exist (Slint buffer, our DIB, any staging)? Size them to the visible content, release on hide if reopen stays instant, and don't keep buffers for windows that are hidden (notches, preview canvas growth for S5/preview).
- **Open latency**: measure trigger → first presented frame, cold (first open after start) and warm. Make the first frame appear as early as possible (pre-warm cheaply, avoid sync work before the first present, defer non-visible work to after the first frame).
- **Frame pacing / fluidity**: animations are driven on the DWM compositor clock (`notch_motion.rs`, `FrameDriver`s, `with_modal_frames`). Check for dropped/doubled frames at 60/120/144 Hz, timer granularity, and jitter; check the status notch and main notch open/close at the owner's 250 ms / 200 ms ease-out. Make them perfectly smooth.
- **Compiler settings**: the workspace uses `opt-level = "s"` with fat LTO. Binary size may now grow for speed. Measure frame time with `opt-level = 3` for hot crates (`i-slint-renderer-software`, `i-slint-core`, `cloudwind-shelf-ui`, `image`, `png`, `zune-*`, font shaping crates, …) via `[profile.release.package.*]`, or for everything, plus `target-cpu` options that are safe for distribution (don't require AVX2 unless with runtime detection). Keep what clearly wins; report the size cost.
Files you'll likely touch: `crates/cloudwind-shelf-ui/src/{windows.rs,adapter.rs,notch_motion.rs}`, `crates/cloudwind-platform/src/windows/layered.rs`, workspace `Cargo.toml` profiles. Avoid the card model / controller logic in `lib.rs` (session C) and Slint UI tree restructuring in `.slint` files (session D) except tiny hooks.
For measuring: add a cheap env-var- or feature-gated frame timer (zero cost when off), and/or use the `MinimalSoftwareWindow` examples for rasteriser micro-benchmarks. Session A is building a whole-process harness in parallel; don't wait for it.

## Session C: data path (card model, updates, images, search, preview)

Your area: what the shelf loads and keeps, and how fast it reacts to data.
- **Card model**: memory per card at 500 and 5,000 items (Rust rows + Slint model rows + strings + images). Is every card instantiated as a Slint component even when off-screen? If the card row instantiates all cards, virtualise it (only the visible window plus a small margin), keeping scroll smooth and keyboard/selection/drag/Ctrl-badges/multi-select order behaviour identical. Loading only what's visible from SQLite (paged/windowed queries) is in scope if measured worthwhile; the audit recommended measuring first.
- **Store → model updates**: when one item arrives or changes, does the shelf rebuild the whole model? Make it incremental (insert/update/remove rows) and avoid re-decoding images that didn't change. Measure the cost of a new capture while the shelf is open and while it's closed.
- **Images**: thumbnail decode (thread, size, format), the card image cache (count, bytes, eviction, what's freed on hide), decoding at exactly the displayed pixel size for the current DPI, avoiding duplicate copies (Rust buffer + `SharedPixelBuffer` + Slint texture cache), link preview images and source icons. Decode off the UI thread so scrolling never waits on decode.
- **Search/filter switching**: latency from keystroke / pill click to new frame at 5,000 items; avoid full reloads where a filter can be applied incrementally; check the SQL (indexes, FTS) only as it affects shelf latency.
- **Preview**: `preview.rs` / `preview_view.rs`: memory while open (zoom raster is capped at 2560 px / 25 MiB) and that everything is released on close; decode latency to first preview frame; avoid holding both the panel raster and the zoom raster when not needed.
Files you'll likely touch: `crates/cloudwind-shelf-ui/src/{lib.rs (controller/model parts),format.rs,preview.rs,preview_view.rs,placeholder.rs}`, `crates/cloudwind-shelf-core`, and the card list part of `ui/app.slint` / `ui/card.slint` if virtualising. Session D works on the rest of the Slint tree in parallel and session B on `windows.rs`/`adapter.rs`; keep your edits to those away from their areas.
For measuring you can extend `crates/cloudwind-shelf-ui/examples/preview_memory.rs` or write a new headless example with `MinimalSoftwareWindow` and a counting global allocator, plus a release-mode timing loop. Session A is building a whole-process harness in parallel; don't wait for it.

## Session D: the Slint UI tree (cost of what exists, even when you can't see it)

Your area: the `.slint` files (`crates/cloudwind-shelf-ui/ui/*.slint`) and the Rust glue that drives their properties, except the card list itself (session C may virtualise it).
- **Instance count**: count elements/components instantiated when the shelf is open and when it's closed (menus, pill menu, card menu overflow canvas, colour picker, about panel, drag view, toast, send status, status notch, preview, search). Elements hidden with `visible: false` or `opacity: 0` still exist and still cost memory and layout/binding work; turn rarely-shown subtrees into `if` conditionals (created on demand) where that measurably reduces memory and doesn't make them slow or janky to appear. Measure creation latency for each one you convert (menus must still open instantly).
- **Idle cost while open and while closed**: animations, `Timer`s and bindings that keep ticking when nothing changes (e.g. spinners, pulsing, `animation-tick()`, timers left running when hidden). The closed shelf and idle open shelf should do zero frames and near-zero CPU. Measure redraw count and CPU with the shelf idle open for 10 s and closed for 10 s.
- **Binding churn**: properties recomputed every frame or on every model change that could be computed once; expensive expressions in repeated elements (per card, per pill); string formatting in bindings.
- **Images/icons in the tree**: SVG icons rasterised repeatedly or at multiple sizes, `@image-url` assets embedded large, images kept alive by hidden elements.
- Compare `slint` compiler options that affect runtime (e.g. inlining, `compat` features) only if they measurably help.
Keep pixels identical: regenerate screenshots (`cargo run -p cloudwind-shelf-ui --example screenshots`) and make sure the only PNG differences are none or explained.
Files: `ui/*.slint`, and the property-setting glue in `crates/cloudwind-shelf-ui/src/lib.rs` (keep edits minimal and away from the card model code session C is changing). Avoid `windows.rs`/`adapter.rs` (session B).
For measuring you can write a headless example with `MinimalSoftwareWindow` and a counting global allocator, plus release-mode timing. Session A is building a whole-process harness in parallel; don't wait for it.

## Session E: input-to-response latency and the closed agent's idle cost

Added later the same day (GPT). Sessions A–D cover memory, rendering, data and the Slint tree. This one covers **how quickly the shelf reacts to the user**, from physical input to the first visible response, plus what the closed agent costs while it waits.
- **Hover-open detection**: how long from the pointer reaching the trigger zone to the shelf starting to open? Look at the hover-zone thread (about 150 ms idle poll) and the hot zone (`crates/cloudwind-platform/src/windows/hot_zone.rs`, hover code, `HOVER_TRIGGER.md`). Can detection be event-driven (e.g. low-level mouse hook only while the pointer is near the top edge, `WM_MOUSEMOVE` on an invisible strip window, raw input) so it's both instant and cheaper at idle? Measure the latency distribution and the idle wake-ups/CPU before and after. Keep the existing intentional dwell/delay behaviour if one exists; just remove the *unintended* polling latency.
- **Drag-in arming**: from a drag starting in another app to the shelf/strip being ready for it.
- **Hotkey and close**: from the hotkey to the shelf starting to open, and from pressing Esc or the pointer leaving to the hide starting.
- **Keyboard and search**: from a keystroke in search to the echoed character, and from arrow/Ctrl+1..9/Enter to the response. Look for work done synchronously on the UI thread in these handlers (SQLite calls, clipboard writes, file IO) and move it off the input path when the visible result doesn't depend on it.
- **Clipboard capture → shelf**: from Ctrl+C in another app to the card appearing in an open shelf. Make sure capture work never blocks the UI thread.
- **Closed-agent idle cost**: context switches/s and CPU of every thread while the shelf is closed and the user is idle, and while the user is moving the mouse elsewhere. `SIZE_MEMORY.md` has the last numbers (about 11–12 ctx/s at no input). Push it down without making hover slower.
Measure with timestamps you can trust: a zero-cost-when-off trace (env var) that logs QPC times at the input and at the first `UpdateLayeredWindowIndirect`/present. Synthesise input only into your own windows or test processes, **never move the user's real mouse** (e.g. drive the detection code with injected positions in a test or example).
Files you'll likely touch: `crates/cloudwind-platform/src/windows/{hot_zone.rs,hover*.rs,…}`, the trigger and capture paths in `crates/cloudwind-agent/src/{shelf_ui.rs,shelf_runtime.rs,shelf_services.rs}`, and the input handlers in `crates/cloudwind-shelf-ui/src/lib.rs`. Session A also touches `shelf_ui.rs` (lifecycle and memory), B touches `windows.rs`/`adapter.rs` (rendering), and C touches the card model in `lib.rs`; keep your edits narrow and away from theirs. Write your report to `docs/perf/E-input-latency.md`.

## Round 2 (2026-12-06, after A–E merged)

Sessions A–E are merged on `claude/clever-noether-4ty5oc` (reports in `docs/perf/A..E-*.md`; harness in `docs/perf/HARNESS.md`). Use A's harness (`shelf_perf`, `--compare`) for before/after on the combined code. Same shared rules as above.

### Session F: lazy text services and event-driven edge detection (input path)
1. **Text Services Framework (TSF) on first open.** Session A measured that focusing the search box on hover-open loads TSF/IME for the life of the process: about **+3 MiB private and +9 to 11 threads**, paid by every user on the first open. Find a way to keep the owner's requirement (hover-open takes keyboard focus, and typing immediately goes into search, including the first character and IME input) without loading TSF until the user actually types or clicks into search. For example: the window takes focus but no `TextInput` is focused; the first character/IME key focuses search and is delivered without loss. Or associate no input context until needed (the adapter already uses `ImmAssociateContextEx(hwnd, null, 0)`). Check whether the TSF threads/DLLs can be released again on hide if they do get loaded (e.g. `ITfThreadMgr` deactivate / `CoUninitialize` patterns), and measure. Verify there's no typed-character loss, no IME regression (test with an IME such as Japanese/Chinese if one can be enabled in a test profile without touching the owner's settings; otherwise reason carefully and report), and that Esc/arrows/Ctrl+1..9 still work immediately after hover-open.
2. **Far-from-edge hover poll.** Session E left the 150 ms poll while the pointer is far from the top edge. Make edge detection event-driven or cheaper without adding latency (e.g. a thin invisible non-activating strip window at the trigger edge that receives `WM_MOUSEMOVE`/`WM_NCHITTEST`, or `WM_INPUT` raw mouse only while needed), keeping multi-monitor, fullscreen-app suppression and the dwell behaviour exactly as today. Measure idle context switches while the user moves the mouse elsewhere and the hover latency distribution.
Report: `docs/perf/F-tsf-edge.md`.

### Session G: capture write cost and preview decoding (data path)
1. **Capture write cost.** Session C's indexes made the 5,000-item closed capture batch slower in some runs (228 → 364 ms; noisy). Build an isolated write benchmark (single capture and a batch, in a scratch profile), measure the cost of each index/trigger/FTS write, and keep only what pays for itself in shelf-open/search latency. Capture must stay cheap: it runs on every Ctrl+C.
2. **Preview decoding without the Shell thumbnail stack.** Session A measured that preview decoding through the Windows Shell thumbnail stack adds about **+4 MiB while open** and leaves its DLLs loaded afterwards. For common formats (PNG, JPEG, GIF first frame, BMP, WebP if already supported) decode with our own bounded decoder at the needed size, and use the Shell path only as a fallback for other formats. The result must look the same to the eye at 1× and when zoomed (same orientation incl. EXIF, colour, sharpness: use a high-quality downscale). Exact byte-for-byte pixel equality with the Shell provider is not required here, but explain any visible difference in the screenshots. Measure memory while open, after close, and time to first preview frame.
Report: `docs/perf/G-capture-preview.md`.

### Session H: capture thumbnails off the Shell, and the phase's combined measurement
Sessions A–G are merged (reports `docs/perf/A..G-*.md`).
1. **Card thumbnails without the Shell.** Session G moved preview decoding to our own bounded decoder (PNG streaming scaler, reduced-size JPEG decoding, ICC → sRGB, EXIF orientation applied while scaling). The agent's capture thumbnailer (`ServiceOptions::thumbnailer` in `crates/cloudwind-agent/src/shelf_services.rs`, and `shelf-core/src/thumbs.rs`) still uses the Windows Shell for card thumbnails of captured image files. As a result, the first copied image file loads about 1.8 MiB and 24–27 DLLs for the rest of the process's life, and semi-transparent PNG cards get the Shell's double un-premultiply brightening bug (bright fringes). Switch it to the same decoder at the card thumbnail size for the formats G's decoder handles, keeping the Shell as the fallback for everything else (e.g. HEIC, video, PDF). The owner accepts that stored thumbnails change slightly; they must look the same or better (correct orientation, colours, clean alpha edges). Measure memory, threads, DLL count and thumbnail time per image before and after.
2. **Combined measurement for the whole phase.** Using A's harness (`docs/perf/HARNESS.md`, including `--activate` for real focus), measure the merge-base before the phase (`16777f2`) against the final code: the closed agent never opened, the first open, open at 0/500/5,000 items, closed after 20 cycles, preview open and closed, the status notch, idle wake-ups closed and open, and timings (hover → first frame, open animation frame times, scroll frame times, search keystroke → frame, click → preview). Use 5+ runs each, median and spread. Then add a new dated section at the top of `docs/SIZE_MEMORY.md` ("1.1 optimisation phase, 2026-12-06") with the before/after table, the binary size change, and a short list of what each session changed (link the reports). Keep the older sections below as history.
Report: `docs/perf/H-thumbs-and-summary.md` (short; the summary lives in SIZE_MEMORY.md).

### Session I: carry the optimisations across platforms
The owner (2026-12-06): Slipstream must stay **platform-agnostic**, so optimisations must not end up Windows-only where a cross-platform form exists. Today only Windows has a native shelf platform (`crates/cloudwind-platform/src/windows/`, `crates/cloudwind-shelf-ui/src/windows.rs`). macOS/Linux use `stub.rs` plus Slint's winit software backend. Installed Rust targets here: `x86_64-unknown-linux-gnu` and `aarch64-apple-darwin` (no WSL, no Mac; bundled C deps may not cross-compile, so try `cargo check --target …` and report what works).
1. **Audit** every change from sessions A–H and classify it as: shared code (already cross-platform), Windows-only with a macOS/Linux equivalent, or Windows-only by nature. Examples to check:
   - the segment heap manifest;
   - `trim_memory` (`HeapCompact`, `HeapOptimizeResources`, `SetProcessWorkingSetSizeEx`): the equivalents are `malloc_trim(0)` on glibc Linux and `malloc_zone_pressure_relief(NULL, 0)` on macOS;
   - the opaque-pixel blend fast path in the layered present;
   - frame pacing on the DWM clock (macOS uses CVDisplayLink/CADisplayLink and Linux Wayland frame callbacks, both via winit/Slint);
   - the hover-poll deadlines;
   - the event-driven store/device wakeups;
   - SQLite cache release on hide;
   - G's own image decoder replacing the Shell (should be shared code, with the platform fallback only behind `cfg`);
   - H's thumbnailer change;
   - the TSF finding.
2. **Fix the structure where needed.** Platform-independent logic must live in shared code (not inside `windows.rs` or `#[cfg(windows)]` blocks). Only the OS calls go behind `cfg`, through a small per-platform function (e.g. `platform::release_memory()` with Windows, Linux and macOS bodies, and a no-op elsewhere). Implement the cheap, low-risk equivalents now (e.g. `malloc_trim` / `malloc_zone_pressure_relief` in the trim path, the decoder path with no Windows dependency). Make sure non-Windows builds still compile (`cargo check` for the Linux and macOS targets as far as the toolchain allows; at minimum make sure the shared crates have no unconditional Windows-only code).
3. **Write `docs/perf/CROSS_PLATFORM.md`**: a table of each optimisation → shared / Windows (done) / macOS (status or plan) / Linux (status or plan), and what a future native macOS/Linux shelf platform must do to reach the same memory and fluidity (the checklist the Windows platform taught us: one buffer per visible window released on hide, partial redraw, present on the compositor clock, no polling when idle, release allocator memory on hide, etc.).
Don't change Windows behaviour or performance. Re-run the full Windows test command. Session H (thumbnailer + combined measurement) runs in parallel; for H's thumbnailer files, only adjust structure after H is merged, or note it in the doc.

## Round 3: memory that grows while scrolling (2026-12-06)

The owner's observation in the real app: opening the shelf raises RAM (expected), but **the more you scroll, the more RAM grows**. The goal is a **constant ceiling**: while the shelf is open, memory must stay flat no matter how far or how long you scroll, whatever the content mix (even if every card is an image). Search is lower priority.

What already exists (don't redo it, measure it):
- Slint instantiates only the visible card components plus 2 overscan (`adapter.rs`).
- The Rust/SQLite card window keeps 48 rows with a 16-row margin (`lib.rs`, `CARD_WINDOW_SIZE`/`CARD_WINDOW_MARGIN`).
- Card artwork goes through an LRU of 32 thumbnails / 4 MiB, plus 64 source icons (`placeholder.rs`), decoded on a worker and dropped on hide.

So if RAM still climbs while scrolling, it's something those bounds don't cover. Find out exactly what.

### Session J: scroll memory forensics, then a constant ceiling
**Part 1, attribution (commit the findings before fixing anything):**
- Build a scroll scenario in A's harness, and/or a headless benchmark with a counting allocator. Open the shelf, then scroll the full length and back several times, sampling after every page: private bytes, private WS (what Task Manager shows as "Memory"), total WS, **live Rust heap bytes** (counting allocator), and committed-vs-live heap gap.
- Run it on a mixed library, then on homogeneous libraries so each content type is isolated: only images (with thumbnails / without thumbnails yet / large originals), only video, only links (with link images and favicons), only text (short/long, many fonts/scripts/emoji), only code, only colours, files with source icons. Also measure keyboard navigation, Ctrl+1..9, and Ctrl/Shift selection across pages.
- For each, name the culprit with evidence. Candidates:
  - our artwork/icon caches and their byte accounting;
  - **Slint's own caches**: the software renderer's image/texture cache, scaled-image or premultiplied copies (we create images with `Image::from_rgba8`, non-premultiplied; check whether Slint converts and keeps a second copy), the glyph cache, the text shaping/layout cache, and the SVG/path caches;
  - per-card model strings, link-renderer state, timers;
  - thumbnail **generation** triggered by scrolling (transient full-size decodes);
  - **allocator retention/fragmentation**: live memory flat, but committed memory and WS ratchet up because freed memory isn't returned or reused. With the segment heap, check whether WS still climbs.
- Write the breakdown in `docs/perf/J-scroll-memory.md`: what grows, by how much per 100 cards scrolled, and whether it plateaus.

**Part 2, make the ceiling constant:**
Fix the actual culprits. Ideas to evaluate against the data (the owner's suggestions plus ours):
- **Tiered loading:** a wider window of cheap card "shells" (text/metadata only) and a narrow window of artwork (only visible ± a few). Artwork loads as a card approaches and unloads when it leaves the narrow window.
- **Fixed-size raster slot pool** (like game texture streaming): pre-size N artwork slots for the visible window and decode into the same buffers, so scrolling never allocates new raster memory and the peak is constant by construction. Compare with the LRU on peak, steady state, scroll-back cost and smoothness.
- **Byte budgets everywhere** (not item counts), including Slint caches if they can be bounded or cleared (or worked around, e.g. by supplying images in the form Slint draws directly without converting).
- **Cheaper pixel formats where pixel-identical:** e.g. opaque thumbnails as RGB8 instead of RGBA8 (−25%), if Slint draws them identically.
- **Release when scrolling stops** (e.g. 500 ms–1 s idle): drop artwork outside the window and give memory back to the OS (heap trim), without causing a hitch or visible reload.
- Watch the trade-off the owner raised: unloading and reloading can cost more than keeping things (decode CPU, allocator churn, fragmentation). Measure scroll-back smoothness and CPU, not just RAM.
Target: after the first full scroll, private WS and private bytes stay within a small fixed band (state the band) for every content mix, at 500 and 5,000 items, with scroll frames as smooth as today. Before/after numbers go in the J report. Keep it platform-agnostic (shared code; OS calls only behind `cfg`).

### Session K: the closed state (Gemini)
The owner wants the closed shelf (the agent waiting in the background) as small as possible, and wants to know exactly what it holds. Known so far:
- The closed shelf keeps no cards, thumbnails or SQLite cache (Sessions C, D and A free them on hide).
- After use and a trim, the closed private WS is ~1–1.7 MiB (H table), but private bytes are ~6.5–7.2 MiB.
- The stress bench (`tools/bench/run-bench.ps1`, library `D:\SlipstreamBench\library-2000`, report `docs/perf/STRESS_BENCH.md`) shows **5.42 MiB private WS never-opened** with thumbnails ready, and **7.65 MiB** while the thumbnail backlog runs. That's higher than after use, because nothing trims after startup.
1. **Attribution:** for never-opened, closed-after-use and closed-after-a-capture-burst, break down private bytes and private WS by module/DLL (image data pages), heap (live vs committed per heap), thread stacks (per thread: purpose, reserve and commit), mapped files and Slint/font globals. Name every MiB. Use A's harness (`docs/perf/HARNESS.md`, `--memdump`/alloc trace) and the stress library.
2. **Fixes**, measured before and after:
   - trim after startup settles and after background bursts (capture, thumbnail backlog, LAN transfer, link previews) finish, not only on hide;
   - start subsystems lazily and stop them when idle: e.g. the LAN/TLS server and rustls state only while a phone is paired or reachable, link-preview fetching, thumbnail workers that exit when their queue is empty, the status-notch window created on first use;
   - fewer threads, or smaller stack reserves, where safe;
   - DLLs that only some paths need, loaded on demand (delay-load) rather than at startup.
   Hover-open must stay instant (measure warm and first-after-idle open latency), and capture, phone receive and the hotkey must keep working immediately.
   Platform-agnostic: logic in shared code, OS calls only behind `cfg` (see `docs/perf/CROSS_PLATFORM.md`).
3. Report `docs/perf/K-closed-state.md`: a table of what the closed state holds (before/after) and what was rejected and why.
Session J (scroll memory, thumbnail decode peaks: `placeholder.rs`, the thumbnailer, `shelf-ui/src/lib.rs`) runs in parallel. Don't touch the thumbnail decode code; keep `shelf_ui.rs` edits small.
