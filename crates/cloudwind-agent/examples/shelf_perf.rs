//! Whole-process measurement harness for the shelf agent (docs/perf/HARNESS.md).
//!
//! Seeds scratch profiles under `%TEMP%`, starts the release `cloudwind-app.exe` on a private,
//! never-shown Windows desktop (so nothing appears on the user's screen and focus never moves),
//! drives the shelf through the agent's `CLOUDWIND_PERF_PROBE` window, and samples the process
//! from outside after every step. Writes `samples.csv`, `timings.csv` and `summary.md`.
//!
//! ```text
//! cargo build --release -p cloudwind-agent --features shelf
//! cargo run --release -p cloudwind-agent --features shelf --example shelf_perf -- \
//!     --items 0,500,5000 --runs 3 --label baseline
//! ```

#[cfg(not(windows))]
fn main() {
    eprintln!("shelf_perf runs on Windows only");
}

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    if harness::report()? {
        return Ok(());
    }
    harness::main()
}

#[cfg(windows)]
mod harness {
    use std::{
        collections::BTreeMap,
        ffi::OsStr,
        fmt::Write as _,
        fs,
        io::BufWriter,
        os::windows::ffi::OsStrExt,
        os::windows::process::CommandExt,
        path::{Path, PathBuf},
        ptr,
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };

    use anyhow::{bail, Context, Result};
    use cloudwind_shelf_core::{
        sqlite::SqliteStore, Category, CategoryId, ItemStore, Kind, Lane, NewItem, Origin, Payload,
        SourceApp,
    };
    use windows_sys::Win32::{
        Foundation::{CloseHandle, FILETIME, HANDLE, HWND, WAIT_OBJECT_0},
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, Thread32First, Thread32Next,
                PROCESSENTRY32W, TH32CS_SNAPPROCESS, TH32CS_SNAPTHREAD, THREADENTRY32,
            },
            ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2},
            StationsAndDesktops::{CloseDesktop, CreateDesktopW, SetThreadDesktop, HDESK},
            Threading::{
                OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ,
                CreateProcessW, GetGuiResources, GetProcessHandleCount, GetProcessTimes,
                TerminateProcess, WaitForSingleObject, CREATE_NO_WINDOW, GR_GDIOBJECTS,
                GR_USEROBJECTS, PROCESS_INFORMATION, STARTUPINFOW,
            },
        },
        UI::WindowsAndMessaging::{SendMessageTimeoutW, SMTO_ABORTIFHUNG, WM_APP},
    };

    // Probe commands: keep in sync with `src/perf_probe.rs`.
    const BASE: u32 = WM_APP + 0x200;
    const PING: u32 = BASE;
    const OPEN: u32 = BASE + 1;
    const HIDE: u32 = BASE + 2;
    const STATUS: u32 = BASE + 3;
    const WHEEL: u32 = BASE + 4;
    const FOCUS_SEARCH: u32 = BASE + 5;
    const CHAR: u32 = BASE + 6;
    const CLEAR_SEARCH: u32 = BASE + 7;
    const PREVIEW: u32 = BASE + 8;
    const PREVIEW_CLOSE: u32 = BASE + 9;
    const NOTCH: u32 = BASE + 10;
    const TRACE: u32 = BASE + 11;
    const MEMDUMP: u32 = BASE + 12;
    const QUIT: u32 = BASE + 13;
    const DROP_WINDOW: u32 = BASE + 15;
    const QUERY_UNIT: u32 = BASE + 17;
    const ACTIVATE: u32 = BASE + 18;
    const PAGE_SCROLL: u32 = BASE + 19;
    const SCROLL_OFFSET: u32 = BASE + 20;
    const CARD_COUNT: u32 = BASE + 21;
    const CARD_STRIDE: u32 = BASE + 22;
    const VIEWPORT_EXTENT: u32 = BASE + 23;
    const SCROLL_INFO: u32 = BASE + 24;
    const HEAP_STAT: u32 = BASE + 25;
    const KEY_NAV: u32 = BASE + 26;
    const CAPTURE_BURST: u32 = BASE + 27;
    const VIDEO_TOGGLE: u32 = BASE + 28;
    const VIDEO_STATE: u32 = BASE + 29;
    const SIM_HOVER_POLL: u32 = BASE + 30;
    const SIM_CLIPBOARD_SOURCE: u32 = BASE + 31;
    const PAIR_TEST_DEVICE: u32 = BASE + 32;
    const CARD_COUNTERS: u32 = BASE + 33;

    const S_SHOWN: isize = 1;
    const S_MAPPED: isize = 2;
    const S_PREVIEW: isize = 4;
    const S_NOTCH: isize = 8;

    const MIB: f64 = 1024.0 * 1024.0;

    struct Args {
        exe: PathBuf,
        init_exe: PathBuf,
        items: Vec<usize>,
        runs: usize,
        cycles: usize,
        out: PathBuf,
        label: String,
        memdump: bool,
        keep: bool,
        skip: Vec<String>,
        ablate: bool,
        loopback_cli: bool,
        hover_open: bool,
        activate: bool,
        idle_context: bool,
        port_base: u16,
        mix: String,
        scroll: usize,
        scroll_notches: u32,
        scroll_pages: usize,
        scroll_keys: bool,
        scroll_rest_every: usize,
        stress_profile: Option<PathBuf>,
        cold_thumbs: bool,
        ready_thumbs: bool,
        capture_burst: bool,
        idle_watch_secs: u64,
        idle_creep: bool,
        text_size: cloudwind_shelf_core::ShelfTextSize,
        text_weight: cloudwind_shelf_core::ShelfTextWeight,
        shelf_size: cloudwind_shelf_core::ShelfSize,
        shelf_style: cloudwind_shelf_core::ShelfStyle,
        shelf_appearance: cloudwind_shelf_core::ShelfAppearance,
        /// A video file added as the second-newest card; the scenario then previews it, plays
        /// it and closes it (docs/perf/VIDEO_PLAYBACK.md).
        video: Option<PathBuf>,
    }

    fn parse_args() -> Result<Args> {
        let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/release");
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let mut args = Args {
            exe: release.join("cloudwind-app.exe"),
            init_exe: release.join("cloudwind.exe"),
            items: vec![0, 500, 5000],
            runs: 3,
            cycles: 20,
            out: std::env::temp_dir().join(format!("slipstream-perf-{stamp}")),
            label: "run".into(),
            memdump: false,
            keep: false,
            skip: Vec::new(),
            ablate: false,
            loopback_cli: false,
            hover_open: false,
            activate: false,
            idle_context: false,
            stress_profile: None,
            cold_thumbs: false,
            ready_thumbs: false,
            capture_burst: false,
            idle_watch_secs: 0,
            idle_creep: false,
            text_size: Default::default(),
            text_weight: Default::default(),
            shelf_size: Default::default(),
            shelf_style: Default::default(),
            shelf_appearance: Default::default(),
            video: None,
            port_base: 49_000 + (std::process::id() % 400) as u16 * 2,
            mix: "default".into(),
            scroll: 0,
            scroll_notches: 6,
            scroll_pages: 0,
            scroll_keys: false,
            scroll_rest_every: 0,
        };
        let mut it = std::env::args().skip(1);
        while let Some(arg) = it.next() {
            let mut value = || it.next().context("missing value");
            match arg.as_str() {
                "--exe" => args.exe = value()?.into(),
                "--init-exe" => args.init_exe = value()?.into(),
                "--items" => {
                    args.items = value()?
                        .split(',')
                        .map(|s| s.trim().parse())
                        .collect::<Result<_, _>>()?
                }
                "--runs" => args.runs = value()?.parse()?,
                "--cycles" => args.cycles = value()?.parse()?,
                "--out" => args.out = value()?.into(),
                "--label" => args.label = value()?,
                "--memdump" => args.memdump = true,
                "--keep" => args.keep = true,
                "--skip" => args.skip = value()?.split(',').map(str::to_owned).collect(),
                "--ablate" => args.ablate = true,
                "--loopback-cli" => args.loopback_cli = true,
                "--hover-open" => args.hover_open = true,
                "--activate" => args.activate = true,
                "--idle-context" => args.idle_context = true,
                "--cold-thumbs" => args.cold_thumbs = true,
                "--ready-thumbs" => args.ready_thumbs = true,
                "--capture-burst" => args.capture_burst = true,
                "--idle-watch" => args.idle_watch_secs = value()?.parse()?,
                "--idle-creep" => args.idle_creep = true,
                "--video" => args.video = Some(std::path::absolute(value()?)?),
                "--stress-profile" => args.stress_profile = Some(value()?.into()),
                "--port-base" => args.port_base = value()?.parse()?,
                "--mix" => args.mix = value()?,
                "--text-size" => args.text_size = serde_json::from_value(value()?.into())?,
                "--text-weight" => args.text_weight = serde_json::from_value(value()?.into())?,
                "--shelf-size" => args.shelf_size = serde_json::from_value(value()?.into())?,
                "--shelf-style" => args.shelf_style = serde_json::from_value(value()?.into())?,
                "--shelf-appearance" => {
                    args.shelf_appearance = serde_json::from_value(value()?.into())?
                }
                "--scroll" => args.scroll = value()?.parse()?,
                "--scroll-notches" => args.scroll_notches = value()?.parse()?,
                "--scroll-pages" => args.scroll_pages = value()?.parse()?,
                "--scroll-keys" => args.scroll_keys = true,
                "--scroll-rest-every" => args.scroll_rest_every = value()?.parse()?,
                other => bail!("unknown argument {other}"),
            }
        }
        if !(49_000..49_990).contains(&args.port_base) {
            bail!("--port-base must be in 49000..49990");
        }
        if (args.cold_thumbs || args.ready_thumbs) && args.stress_profile.is_none() {
            bail!("thumbnail mode requires --stress-profile");
        }
        if args.cold_thumbs && args.ready_thumbs {
            bail!("choose one thumbnail mode");
        }
        if let Some(profile) = &args.stress_profile {
            let profile = profile.canonicalize()?;
            if profile.parent() != Some(Path::new(r"\\?\D:\SlipstreamBench")) {
                bail!(r"stress profile must live directly under D:\SlipstreamBench");
            }
            let marker = fs::read_to_string(profile.join("stress-profile.txt"))?;
            let n = marker.lines().next().and_then(|s| s.strip_prefix("items="))
                .context("stress profile item count missing")?.parse()?;
            args.items = vec![n];
            args.skip.push("search".into());
            if args.skip.iter().any(|s| s == "preview") && !args.skip.iter().any(|s| s == "scroll") {
                bail!("stress runs include the high-resolution preview");
            }
        }
        Ok(args)
    }

    fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
        s.as_ref().encode_wide().chain(Some(0)).collect()
    }

    // ---------------------------------------------------------------------------------------
    // Seeding

    fn write_png(path: &Path, width: u32, height: u32, seed: u32) -> Result<()> {
        let file = BufWriter::new(fs::File::create(path)?);
        let mut encoder = png::Encoder::new(file, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        let mut data = vec![0u8; (width * height * 4) as usize];
        let (r0, g0, b0) = ((seed * 37) % 256, (seed * 91) % 256, (seed * 53) % 256);
        for y in 0..height {
            for x in 0..width {
                let i = ((y * width + x) * 4) as usize;
                data[i] = ((r0 + x * 255 / width) % 256) as u8;
                data[i + 1] = ((g0 + y * 255 / height) % 256) as u8;
                data[i + 2] = ((b0 + (x ^ y) % 64) % 256) as u8;
                data[i + 3] = 255;
            }
        }
        writer.write_image_data(&data)?;
        Ok(())
    }

    const WORDS: &[&str] = &[
        "meeting", "notes", "draft", "release", "invoice", "design", "shelf", "budget", "client",
        "sprint", "review", "quarterly", "follow", "up", "address", "phone", "recipe", "travel",
        "booking", "reference", "the", "and", "with", "for", "from", "about", "plan", "idea",
    ];

    fn text(i: usize, words: usize) -> String {
        let mut s = String::with_capacity(words * 8);
        let mut x = i.wrapping_mul(2_654_435_761) | 1;
        for w in 0..words {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            if w > 0 {
                s.push(if w % 14 == 0 { '\n' } else { ' ' });
            }
            s.push_str(WORDS[x % WORDS.len()]);
        }
        let _ = write!(s, " #{i}");
        s
    }

    /// Seed `state_dir/shelf.db` with `n` items: 20% images (with thumbnails), 50% text (1 in 10
    /// long), 20% links, 10% colours; 400 newest in History, the rest across three coloured
    /// categories, plus a Grain collection (5%). Three shared source-app icons.
    fn seed(state_dir: &Path, media: &Path, n: usize, video: Option<&Path>) -> Result<()> {
        fs::create_dir_all(state_dir)?;
        fs::create_dir_all(media)?;
        let store = SqliteStore::open_in_state_dir(state_dir)?;
        let categories = [("work", "Work", "#3B82F6"), ("ideas", "Ideas", "#F59E0B"), ("design", "Design", "#10B981")];
        for (position, (id, name, color)) in categories.iter().enumerate() {
            store.upsert_category(Category {
                id: CategoryId((*id).into()),
                name: (*name).into(),
                position: position as u32,
                color: Some((*color).into()),
            })?;
        }
        let mut icons = Vec::new();
        for (index, app) in ["Notepad", "Edge", "Code"].iter().enumerate() {
            let path = media.join(format!("icon-{index}.png"));
            write_png(&path, 32, 32, 900 + index as u32)?;
            icons.push(SourceApp {
                name: (*app).into(),
                key: Some(format!("exe:c:\\apps\\{app}.exe").to_lowercase()),
                icon_png: Some(fs::read(&path)?.into()),
            });
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        // Oldest first so the newest rows get the highest timestamps.
        for i in (0..n).rev() {
            let created_at = now - 30 - i as u64 * 45;
            let origin = Origin::pc(Some(icons[i % icons.len()].clone()));
            let category = if i < 400 {
                None
            } else {
                Some(CategoryId(categories[i % categories.len()].0.into()))
            };
            if i % 20 == 7 {
                let mut origin = Origin::pc(None);
                origin.grain_dictation_id = Some(format!("3f2b9c1e-1b14-4ccd-8d6f-{i:012x}"));
                store.insert_grain_dictation(NewItem::from_text(Lane::Clipboard, text(i, 40), origin, created_at))?;
                continue;
            }
            let mut item = match i % 10 {
                0 | 5 => {
                    let original = media.join(format!("img-{i}.png"));
                    let thumb = media.join(format!("thumb-{i}.png"));
                    if !original.exists() {
                        write_png(&original, 640, 400, i as u32)?;
                        write_png(&thumb, 256, 160, i as u32)?;
                    }
                    let size = fs::metadata(&original)?.len();
                    NewItem {
                        kind: Kind::Image,
                        lane: Lane::Clipboard,
                        payload: Payload::File {
                            path: original,
                            name: format!("Screenshot {i}.png"),
                            size,
                            mime: "image/png".into(),
                            sha256: Some(format!("{i:064x}")),
                        },
                        origin,
                        created_at,
                        expires_at: None,
                        favorite: false,
                        category: None,
                        thumb: Some(thumb),
                        custom_title: None,
                        secret_kind: None,
                        secret_concealed: false,
                    }
                }
                1 | 6 => NewItem::from_text(Lane::Clipboard, format!("https://example.com/articles/{i}/{}", WORDS[i % WORDS.len()]), origin, created_at),
                3 => NewItem::from_text(Lane::Clipboard, format!("#{:06X}", (i * 2_654_435_761) & 0xFF_FFFF), origin, created_at),
                _ => {
                    let words = if i % 10 == 9 { 2400 } else { 8 + (i * 7) % 60 };
                    NewItem::from_text(Lane::Clipboard, text(i, words), origin, created_at)
                }
            };
            item.category = category;
            store.insert(item)?;
        }
        if let Some(video) = video {
            // Between the newest card (an image, index 0) and the next one: card index 1.
            store.insert(NewItem {
                kind: Kind::Video,
                lane: Lane::Clipboard,
                payload: Payload::File {
                    path: video.to_path_buf(),
                    name: video.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                    size: fs::metadata(video)?.len(),
                    mime: "video/mp4".into(),
                    sha256: None,
                },
                origin: Origin::pc(None),
                created_at: now - 30 - 20,
                expires_at: None,
                favorite: false,
                category: None,
                thumb: None,
                custom_title: None,
                secret_kind: None,
                secret_concealed: false,
            })?;
        }
        Ok(())
    }

    /// Homogeneous libraries for the scroll scenario (`--mix`), so each content type's memory
    /// can be isolated. All `n` items stay in History (no retention cut). Image files are reused
    /// across items (64 distinct files), but every item has its own id and therefore its own
    /// artwork cache entry, exactly like distinct captures.
    fn seed_mix(state_dir: &Path, media: &Path, n: usize, mix: &str) -> Result<()> {
        fs::create_dir_all(state_dir)?;
        fs::create_dir_all(media)?;
        let store = SqliteStore::open_in_state_dir(state_dir)?;
        if mix == "secret" {
            // Only the seeding needs a sealer; the card never unseals.
            store.set_sealer(std::sync::Arc::new(cloudwind_shelf_core::TestSealer::new([7; 32])));
        }
        // Source icons: `files` uses 96 distinct apps (more than the 64-entry icon cache),
        // everything else three shared icons like the mixed library.
        let icon_count = if matches!(mix, "files" | "mixed") { 96 } else { 3 };
        let mut icons = Vec::new();
        for index in 0..icon_count {
            let path = media.join(format!("icon-{index}.png"));
            if !path.exists() {
                write_png(&path, 32, 32, 900 + index as u32)?;
            }
            icons.push(SourceApp {
                name: format!("App {index}"),
                key: Some(format!("exe:c:\\apps\\app{index}.exe")),
                icon_png: Some(fs::read(&path)?.into()),
            });
        }
        let distinct = 64usize;
        let (orig_w, orig_h) = if mix == "images-large" { (3840, 2160) } else { (640, 400) };
        let image_file = |i: usize| -> Result<(PathBuf, PathBuf)> {
            let k = i % distinct;
            let original = media.join(format!("img-{orig_w}-{k}.png"));
            let thumb = media.join(format!("thumb-{k}.png"));
            if !original.exists() {
                write_png(&original, orig_w, orig_h, k as u32)?;
            }
            if !thumb.exists() {
                write_png(&thumb, 256, 160, k as u32)?;
            }
            Ok((original, thumb))
        };
        const SCRIPTS: &[&str] = &[
            "日本語のテキストとカタカナ", "中文剪贴板历史记录", "한국어 클립보드 기록", "Русский текст буфера",
            "النص العربي للحافظة", "हिंदी क्लिपबोर्ड इतिहास", "ελληνικό κείμενο", "emoji 🎉🚀✨🧠📎🔥",
            "ไทย คลิปบอร์ด", "עברית לוח",
        ];
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        for i in (0..n).rev() {
            let created_at = now - 30 - i as u64 * 45;
            let origin = Origin::pc(Some(icons[i % icons.len()].clone()));
            let file_item = |kind: Kind, path: PathBuf, name: String, mime: &str, thumb: Option<PathBuf>| -> Result<NewItem> {
                let size = fs::metadata(&path).map(|m| m.len()).unwrap_or(1);
                Ok(NewItem {
                    kind,
                    lane: Lane::Clipboard,
                    payload: Payload::File { path, name, size, mime: mime.into(), sha256: Some(format!("{i:064x}")) },
                    origin: origin.clone(),
                    created_at,
                    expires_at: None,
                    favorite: false,
                    category: None,
                    thumb,
                    custom_title: None,
                    secret_kind: None,
                    secret_concealed: false,
                })
            };
            const MIXED: [&str; 10] =
                ["images", "links", "text", "colors", "text", "images", "links", "code", "video", "files"];
            // The owner's target library: 40% images (25% low, 55% mid, 20% 12-48 MP originals,
            // one in ten still without a thumbnail), the rest text, code and links.
            const STRESS: [&str; 20] = [
                "stress-image", "stress-image", "stress-image", "stress-image", "stress-image",
                "stress-image", "stress-image", "stress-image", "text", "text", "text", "text",
                "text", "text", "code", "code", "code", "links", "links", "links",
            ];
            let mix = match mix {
                "mixed" => MIXED[i % 10],
                "stress" => STRESS[i % 20],
                other => other,
            };
            let item = match mix {
                "stress-image" => {
                    let round = i / 20;
                    let (w, h, distinct) = match round % 20 {
                        0 | 1 => (4000, 3000, 2),
                        2 | 3 => (8000, 6000, 2),
                        4..=8 => (640, 400, 16),
                        _ => (1920, 1080, 16),
                    };
                    let k = (i + round) % distinct;
                    let original = media.join(format!("big-{w}-{k}.png"));
                    let thumb = media.join(format!("big-thumb-{w}-{k}.png"));
                    if !original.exists() {
                        write_png(&original, w, h, k as u32 + w)?;
                        write_png(&thumb, 256, 256 * h / w, k as u32 + w)?;
                    }
                    let thumb = (round % 10 != 5).then_some(thumb);
                    file_item(Kind::Image, original, format!("Photo {i}.png"), "image/png", thumb)?
                }
                "images" | "images-large" => {
                    let (original, thumb) = image_file(i)?;
                    file_item(Kind::Image, original, format!("Screenshot {i}.png"), "image/png", Some(thumb))?
                }
                "images-nothumb" => {
                    let (original, _) = image_file(i)?;
                    file_item(Kind::Image, original, format!("Screenshot {i}.png"), "image/png", None)?
                }
                "video" => {
                    let (_, thumb) = image_file(i)?;
                    let path = media.join(format!("clip-{}.mp4", i % distinct));
                    if !path.exists() {
                        fs::write(&path, [0u8; 64])?;
                    }
                    file_item(Kind::Video, path, format!("Clip {i}.mp4"), "video/mp4", Some(thumb))?
                }
                "files" => {
                    let path = media.join(format!("doc-{}.pdf", i % distinct));
                    if !path.exists() {
                        fs::write(&path, [0u8; 64])?;
                    }
                    file_item(Kind::File, path, format!("Report {i}.pdf"), "application/pdf", None)?
                }
                "links" | "links-preview" | "links-favicon" | "links-plain" => NewItem::from_text(Lane::Clipboard, format!("https://example.com/articles/{i}/{}", WORDS[i % WORDS.len()]), origin.clone(), created_at),
                "audio" => {
                    let path = media.join(format!("voice-{}.mp3", i % distinct));
                    if !path.exists() {
                        fs::write(&path, [0u8; 64])?;
                    }
                    file_item(Kind::File, path, format!("Voice memo {i}.mp3"), "audio/mpeg", None)?
                }
                // Short plain text (no long bodies, no fallback scripts): the per-card text floor.
                "text-short" | "rich" | "secret" => NewItem::from_text(Lane::Clipboard, text(i, 8 + (i * 7) % 24), origin.clone(), created_at),
                "colors" => NewItem::from_text(Lane::Clipboard, format!("#{:06X}", (i * 2_654_435_761) & 0xFF_FFFF), origin.clone(), created_at),
                "code" => NewItem::from_text(
                    Lane::Clipboard,
                    format!("fn item_{i}(input: &[u8]) -> u64 {{\n    let mut h = 0xcbf29ce484222325u64;\n    for &b in input {{ h ^= b as u64; h = h.wrapping_mul({i}); }}\n    h\n}}\n").repeat(1 + i % 40),
                    origin.clone(),
                    created_at,
                ),
                "text" => {
                    let body = if i % 3 == 0 {
                        format!("{} {}", SCRIPTS[i % SCRIPTS.len()], text(i, 12))
                    } else {
                        text(i, if i % 10 == 9 { 2400 } else { 8 + (i * 7) % 60 })
                    };
                    NewItem::from_text(Lane::Clipboard, body, origin.clone(), created_at)
                }
                other => bail!("unknown --mix {other}"),
            };
            let mut item = item;
            if mix == "secret" {
                item.secret_kind = Some(cloudwind_shelf_core::SecretKind::ApiKey);
                item.secret_concealed = true;
            }
            let stored = store.insert(item)?;
            if mix == "rich" {
                let html = format!("<p><b>{}</b> {}</p>", text(i, 3), text(i + 1, 12));
                store.set_rich_formats(&stored.id, Some(html.as_bytes()), None)?;
            }
            let link_kind = match mix {
                "links" if i % 2 == 0 => Some(true),
                "links" | "links-favicon" => Some(false),
                "links-preview" => Some(true),
                _ => None,
            };
            if let Some(preview) = link_kind {
                let (_, thumb) = image_file(i)?;
                let favicon = media.join(format!("icon-{}.png", i % icons.len()));
                store.set_link_meta(
                    &stored.id,
                    Some(cloudwind_shelf_core::LinkMeta {
                        title: Some(format!("Article {i}: {}", text(i, 6))),
                        description: Some(text(i + 1, 18)),
                        image: Some(if preview { thumb } else { favicon }),
                        image_kind: if preview {
                            cloudwind_shelf_core::LinkImageKind::Preview
                        } else {
                            cloudwind_shelf_core::LinkImageKind::Favicon
                        },
                        favicon: None,
                        fetched_at: created_at,
                    }),
                )?;
            }
        }
        Ok(())
    }

    fn copy_dir(from: &Path, to: &Path) -> Result<()> {
        fs::create_dir_all(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            let target = to.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                copy_dir(&entry.path(), &target)?;
            } else {
                fs::copy(entry.path(), target)?;
            }
        }
        Ok(())
    }

    fn write_config(args: &Args, profile: &Path, ports: (u16, u16)) -> Result<PathBuf> {
        let config = profile.join("config.json");
        let status = std::process::Command::new(&args.init_exe)
            .arg("--config")
            .arg(&config)
            .arg("init")
            .output()
            .context("running cloudwind.exe init")?;
        if !status.status.success() {
            bail!("init failed: {}", String::from_utf8_lossy(&status.stderr));
        }
        let mut json: serde_json::Value = serde_json::from_slice(&fs::read(&config)?)?;
        json["lan_port"] = ports.0.into();
        json["ui_port"] = ports.1.into();
        json["receive_dir"] = profile.join("receive").to_string_lossy().into_owned().into();
        json["device_name"] = "perf-harness".into();
        json["shelf"] = serde_json::json!({
            "hotkey": "Ctrl+Alt+Shift+F11",
            // Unused chords: the scratch agent must not take Alt+Shift+C/S from this desktop.
            "capture_hotkey": "Ctrl+Alt+Shift+F10",
            "screenshot_hotkey": "Ctrl+Alt+Shift+F9",
            "clipboard_capture": false,
            "link_preview_opt_in": false,
            "text_size": args.text_size,
            "text_weight": args.text_weight,
            "shelf_size": args.shelf_size,
            "style": args.shelf_style,
            "appearance": args.shelf_appearance,
            "retention": {"clipboard_max_items": 1_000_000u64, "clipboard_max_bytes": 1u64 << 40},
        });
        if args.hover_open && !args.idle_context {
            // The probe supplies the trigger. The private desktop has no live pointer.
            json["shelf"]["hover_open_enabled"] = false.into();
        }
        fs::write(&config, serde_json::to_vec_pretty(&json)?)?;
        Ok(config)
    }

    // ---------------------------------------------------------------------------------------
    // Process control

    struct Agent {
        process: HANDLE,
        pid: u32,
        probe: HWND,
        probe_dir: PathBuf,
    }

    impl Agent {
        fn send(&self, msg: u32, wparam: usize) -> Result<isize> {
            let mut result = 0usize;
            let ok = unsafe {
                SendMessageTimeoutW(self.probe, msg, wparam, 0, SMTO_ABORTIFHUNG, if msg == MEMDUMP { 600_000 } else { 20_000 }, &mut result)
            };
            if ok == 0 {
                bail!("probe message {msg:#x} failed: {}", std::io::Error::last_os_error());
            }
            Ok(result as isize)
        }

        fn status(&self) -> Result<(isize, u64)> {
            let s = self.send(STATUS, 0)?;
            Ok((s & 0xFFFF, (s >> 16) as u64))
        }

        /// Wait until `pred(status)` holds and no frame was presented for `quiet` ms.
        fn wait(&self, quiet: u64, timeout: Duration, pred: impl Fn(isize) -> bool) -> Result<()> {
            let start = Instant::now();
            loop {
                let (bits, idle) = self.status()?;
                if pred(bits) && idle >= quiet {
                    return Ok(());
                }
                if start.elapsed() > timeout {
                    bail!("timed out waiting (status {bits:#x}, idle {idle} ms)");
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        fn trace(&self, tag: usize) -> Result<Trace> {
            self.send(TRACE, tag)?;
            Trace::read(&self.probe_dir.join(format!("trace-{tag}.txt")))
        }
    }

    fn launch(
        args: &Args,
        config: &Path,
        desktop: &str,
        probe_dir: &Path,
        (lan_port, ui_port): (u16, u16),
    ) -> Result<Agent> {
        let exe = &args.exe;
        std::env::set_var("CLOUDWIND_PERF_PROBE", probe_dir);
        let mut cmdline = wide(format!(
            "\"{}\" --config \"{}\"{}",
            exe.display(),
            config.display(),
            if args.loopback_cli {
                format!(" run --bind 127.0.0.1 --port {lan_port} --ui-port {ui_port}")
            } else {
                String::new()
            }
        ));
        let mut desktop_w = wide(format!("WinSta0\\{desktop}"));
        let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        si.lpDesktop = desktop_w.as_mut_ptr();
        let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        let exe_w = wide(exe);
        let ok = unsafe {
            CreateProcessW(
                exe_w.as_ptr(),
                cmdline.as_mut_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                CREATE_NO_WINDOW,
                ptr::null(),
                ptr::null(),
                &si,
                &mut pi,
            )
        };
        std::env::remove_var("CLOUDWIND_PERF_PROBE");
        if ok == 0 {
            bail!("CreateProcessW: {}", std::io::Error::last_os_error());
        }
        unsafe { CloseHandle(pi.hThread) };
        let hwnd_file = probe_dir.join("probe.hwnd");
        let start = Instant::now();
        let probe = loop {
            if let Ok(text) = fs::read_to_string(&hwnd_file) {
                if let Some(hwnd) = text.split_whitespace().next().and_then(|h| h.parse::<isize>().ok()) {
                    break hwnd as HWND;
                }
            }
            if start.elapsed() > Duration::from_secs(120)
                || unsafe { WaitForSingleObject(pi.hProcess, 0) } == WAIT_OBJECT_0
            {
                unsafe {
                    TerminateProcess(pi.hProcess, 1);
                    CloseHandle(pi.hProcess);
                }
                bail!("agent did not start its perf probe");
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let agent = Agent {
            process: pi.hProcess,
            pid: pi.dwProcessId,
            probe,
            probe_dir: probe_dir.to_owned(),
        };
        if !matches!(agent.send(PING, 0), Ok(1)) {
            stop(&agent);
            bail!("probe did not answer");
        }
        Ok(agent)
    }

    fn stop(agent: &Agent) {
        let _ = agent.send(QUIT, 0);
        unsafe {
            if WaitForSingleObject(agent.process, 15_000) != WAIT_OBJECT_0 {
                eprintln!("agent {} did not exit; terminating it", agent.pid);
                TerminateProcess(agent.process, 1);
                WaitForSingleObject(agent.process, 5_000);
            }
            CloseHandle(agent.process);
        }
    }

    // ---------------------------------------------------------------------------------------
    // Sampling

    #[derive(Clone, Copy, Default)]
    struct Sample {
        private_bytes: f64,
        private_ws: f64,
        ws: f64,
        peak_ws: f64,
        peak_commit: f64,
        threads: u32,
        handles: u32,
        gdi: u32,
        user: u32,
        cpu_ms: f64,
    }

    fn cpu_ms(process: HANDLE) -> f64 {
        let (mut a, mut b, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        unsafe { GetProcessTimes(process, &mut a, &mut b, &mut k, &mut u) };
        let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as f64 / 10_000.0;
        t(k) + t(u)
    }

    /// Raw WMI thread counters, matching the idle-cost probe in tools/perf/shelf-input-idle.ps1.
    /// Query from the harness process so the agent does not load any instrumentation DLLs.
    fn context_switches(pid: u32) -> Result<BTreeMap<u32, (u64, u32)>> {
        let query = format!(
            "$ErrorActionPreference = 'Stop'; Get-CimInstance Win32_PerfRawData_PerfProc_Thread -Filter 'IDProcess={pid}' | ForEach-Object {{ '{{0}},{{1}},{{2}}' -f $_.IDThread,$_.Timestamp_Sys100NS,$_.ContextSwitchesPersec }}"
        );
        let output = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", &query])
            .creation_flags(CREATE_NO_WINDOW)
            .output()?;
        if !output.status.success() {
            bail!("idle thread counters: {}", String::from_utf8_lossy(&output.stderr));
        }
        String::from_utf8(output.stdout)?
            .lines()
            .map(|row| {
                let mut fields = row.trim().split(',');
                let tid = fields.next().context("missing thread ID")?.parse()?;
                let timestamp = fields.next().context("missing timestamp")?.parse()?;
                let switches = fields.next().context("missing context switches")?.parse()?;
                Ok((tid, (timestamp, switches)))
            })
            .collect()
    }

    fn thread_count(pid: u32) -> u32 {
        let mut count = 0;
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            let mut entry: THREADENTRY32 = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
            let mut ok = Thread32First(snapshot, &mut entry) != 0;
            while ok {
                if entry.th32OwnerProcessID == pid {
                    count += 1;
                }
                ok = Thread32Next(snapshot, &mut entry) != 0;
            }
            CloseHandle(snapshot);
        }
        count
    }

    /// The agent's child process (its video helper), opened for sampling.
    fn helper_process(parent: u32) -> Option<(HANDLE, u32)> {
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut ok = Process32FirstW(snapshot, &mut entry) != 0;
            let mut found = None;
            while ok {
                if entry.th32ParentProcessID == parent {
                    found = Some(entry.th32ProcessID);
                }
                ok = Process32NextW(snapshot, &mut entry) != 0;
            }
            CloseHandle(snapshot);
            let pid = found?;
            let process = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, pid);
            (!process.is_null()).then_some((process, pid))
        }
    }

    fn sample(agent: &Agent, cpu_before: f64) -> Sample {
        let mut pmc: PROCESS_MEMORY_COUNTERS_EX2 = unsafe { std::mem::zeroed() };
        pmc.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32;
        unsafe {
            GetProcessMemoryInfo(agent.process, (&raw mut pmc).cast::<PROCESS_MEMORY_COUNTERS>(), pmc.cb)
        };
        let mut handles = 0;
        unsafe { GetProcessHandleCount(agent.process, &mut handles) };
        Sample {
            private_bytes: pmc.PrivateUsage as f64 / MIB,
            private_ws: pmc.PrivateWorkingSetSize as f64 / MIB,
            ws: pmc.WorkingSetSize as f64 / MIB,
            peak_ws: pmc.PeakWorkingSetSize as f64 / MIB,
            peak_commit: pmc.PeakPagefileUsage as f64 / MIB,
            threads: thread_count(agent.pid),
            handles,
            gdi: unsafe { GetGuiResources(agent.process, GR_GDIOBJECTS) },
            user: unsafe { GetGuiResources(agent.process, GR_USEROBJECTS) },
            cpu_ms: cpu_ms(agent.process) - cpu_before,
        }
    }

    // ---------------------------------------------------------------------------------------
    // Trace analysis

    #[derive(Default)]
    struct Trace {
        events: Vec<(f64, String, i64)>,
        frames: Vec<(isize, f64, f64)>,
    }

    impl Trace {
        fn read(path: &Path) -> Result<Self> {
            let mut trace = Trace::default();
            for line in fs::read_to_string(path)?.lines() {
                let parts: Vec<&str> = line.split(' ').collect();
                match parts.as_slice() {
                    ["E", at, name, arg] => trace.events.push((at.parse::<f64>()? / 1000.0, (*name).into(), arg.parse()?)),
                    ["F", hwnd, start, end] => trace.frames.push((hwnd.parse()?, start.parse::<f64>()? / 1000.0, end.parse::<f64>()? / 1000.0)),
                    _ => {}
                }
            }
            Ok(trace)
        }

        fn event(&self, name: &str) -> Option<f64> {
            self.events.iter().find(|e| e.1 == name).map(|e| e.0)
        }

        fn first_frame_after(&self, t: f64) -> Option<f64> {
            self.frames.iter().find(|f| f.1 >= t).map(|f| f.2)
        }

        fn last_frame_end(&self) -> Option<f64> {
            self.frames.last().map(|f| f.2)
        }

        fn frame_times(&self) -> Vec<f64> {
            self.frames.iter().map(|f| f.2 - f.1).collect()
        }

        fn intervals(&self) -> Vec<f64> {
            self.frames.windows(2).map(|w| w[1].1 - w[0].1).collect()
        }
    }

    fn pct(values: &[f64], p: f64) -> f64 {
        if values.is_empty() {
            return f64::NAN;
        }
        let mut v = values.to_vec();
        v.sort_by(|a, b| a.total_cmp(b));
        let rank = (p / 100.0 * (v.len() - 1) as f64).round() as usize;
        v[rank.min(v.len() - 1)]
    }

    // ---------------------------------------------------------------------------------------
    // Scenario

    struct Run<'a> {
        agent: &'a Agent,
        samples: Vec<(String, Sample)>,
        timings: Vec<(String, f64)>,
        cpu_mark: f64,
        tag: usize,
        memdump: bool,
        skip_scroll: bool,
        skip_search: bool,
        skip_preview: bool,
        hover_open: bool,
        activate: bool,
        idle_context: bool,
        ablate: bool,
        capture_burst: bool,
        idle_watch_secs: u64,
        idle_timeline: Vec<(u64, Sample)>,
        stress_items: Option<usize>,
        video: bool,
        pages: Vec<(usize, bool, usize, isize, isize, isize)>,
    }

    impl Run<'_> {
        fn sample(&mut self, state: &str) {
            let s = sample(self.agent, self.cpu_mark);
            self.cpu_mark = cpu_ms(self.agent.process);
            self.samples.push((state.into(), s));
            if self.memdump {
                let _ = self.agent.send(MEMDUMP, self.tag * 100 + self.samples.len());
                let dumped = self.agent.probe_dir.join(format!("mem-{}.txt", self.tag * 100 + self.samples.len()));
                let named = self.agent.probe_dir.join(format!("mem-{}-{state}.txt", self.tag));
                let _ = fs::rename(dumped, named);
            }
        }

        fn dump(&mut self, state: &str) {
            if !self.memdump {
                return;
            }
            self.tag += 1;
            let _ = self.agent.send(MEMDUMP, self.tag);
            let dumped = self.agent.probe_dir.join(format!("mem-{}.txt", self.tag));
            let _ = fs::rename(dumped, self.agent.probe_dir.join(format!("mem-{state}.txt")));
        }

        fn time(&mut self, metric: &str, value: Option<f64>) {
            if let Some(v) = value.filter(|v| v.is_finite()) {
                self.timings.push((metric.into(), v));
            }
        }

        fn idle(&mut self, phase: &str, seconds: u64) -> Result<()> {
            let before = self
                .idle_context
                .then(|| context_switches(self.agent.pid))
                .transpose()?;
            std::thread::sleep(Duration::from_secs(seconds));
            if let Some(before) = before {
                let after = context_switches(self.agent.pid)?;
                let rates: Vec<f64> = before
                    .iter()
                    .filter_map(|(tid, &(start, count))| {
                        let &(end, final_count) = after.get(tid)?;
                        let elapsed = end.checked_sub(start)? as f64 / 10_000_000.0;
                        (elapsed > 0.0)
                            .then(|| f64::from(final_count.wrapping_sub(count)) / elapsed)
                    })
                    .collect();
                if rates.is_empty() {
                    bail!("no comparable thread counters for {phase}");
                }
                self.time(&format!("{phase}_ctx_per_second"), Some(rates.iter().sum()));
            }
            Ok(())
        }

        /// Record the probe's foreground, focus and text-services bits as 0/1 metrics.
        fn flags(&mut self, state: &str) -> Result<()> {
            let (bits, _) = self.agent.status()?;
            for (name, bit) in [("foreground", 64), ("focus", 128), ("msctf", 256), ("tif", 512)] {
                self.time(&format!("{state}_{name}"), Some(f64::from(u8::from(bits & bit != 0))));
            }
            Ok(())
        }

        fn trace(&mut self) -> Result<Trace> {
            self.tag += 1;
            self.agent.trace(self.tag)
        }

        fn frame_stats(&mut self, prefix: &str, trace: &Trace) {
            let times = trace.frame_times();
            let intervals = trace.intervals();
            self.time(&format!("{prefix}_frames"), Some(times.len() as f64));
            if !times.is_empty() {
                self.time(&format!("{prefix}_frame_p50"), Some(pct(&times, 50.0)));
                self.time(&format!("{prefix}_frame_p95"), Some(pct(&times, 95.0)));
                self.time(&format!("{prefix}_frame_max"), Some(pct(&times, 100.0)));
            }
            if !intervals.is_empty() {
                self.time(&format!("{prefix}_interval_p50"), Some(pct(&intervals, 50.0)));
                self.time(&format!("{prefix}_interval_p95"), Some(pct(&intervals, 95.0)));
            }
        }

        /// Click the video card (index 1): the player warms up while the panel opens. Then play
        /// for 4 s and close the preview. Samples the agent and, separately, its video helper.
        fn video_scenario(&mut self) -> Result<()> {
            let a = self.agent;
            let quiet = Duration::from_secs(10);
            self.trace()?;
            self.sample("video_before");
            let clicked = Instant::now();
            a.send(PREVIEW, 1)?;
            a.wait(100, Duration::from_secs(5), |s| s & S_PREVIEW != 0)?;
            // Pre-rolled: the player reports paused with its first frame (old builds: no player).
            let mut ready = None;
            while clicked.elapsed() < Duration::from_secs(10) {
                match a.send(VIDEO_STATE, 0)? {
                    3 => {
                        ready = Some(clicked.elapsed().as_secs_f64() * 1000.0);
                        break;
                    }
                    0 if clicked.elapsed() > Duration::from_millis(1500) => break,
                    6 => bail!("video unsupported"),
                    _ => std::thread::sleep(Duration::from_millis(2)),
                }
            }
            self.time("video_click_to_ready_wall", ready);
            a.wait(400, quiet, |s| s & S_PREVIEW != 0)?;
            std::thread::sleep(Duration::from_millis(1000));
            let t = self.trace()?;
            let at = t.event("preview").unwrap_or(0.0);
            self.time("video_click_to_ready", t.event("video_ready").map(|r| r - at));
            self.time("video_preview_poster_first_frame", t.event("preview_pixels").and_then(|p| t.first_frame_after(p)).map(|f| f - at));
            self.sample("video_preview_open");
            self.sample_helper("video_preview_open");

            let helper_cpu0 = helper_process(a.pid).map(|(h, _)| { let c = cpu_ms(h); unsafe { CloseHandle(h) }; c });
            let play_at = Instant::now();
            a.send(VIDEO_TOGGLE, 0)?;
            std::thread::sleep(Duration::from_secs(4));
            let played_ms = play_at.elapsed().as_secs_f64() * 1000.0;
            let helper_cpu1 = helper_process(a.pid).map(|(h, _)| { let c = cpu_ms(h); unsafe { CloseHandle(h) }; c });
            let t = self.trace()?;
            let toggle = t.event("video_toggle").unwrap_or(0.0);
            let first = t.events.iter().find(|e| e.1 == "video_frame" && e.0 >= toggle).map(|e| e.0);
            self.time("video_play_to_first_frame", first.and_then(|f| t.first_frame_after(f)).map(|f| f - toggle));
            let frames: Vec<f64> = t.events.iter().filter(|e| e.1 == "video_frame").map(|e| e.0).collect();
            let intervals: Vec<f64> = frames.windows(2).map(|w| w[1] - w[0]).collect();
            self.time("video_frames_4s", Some(frames.len() as f64));
            if !intervals.is_empty() {
                self.time("video_frame_interval_p50", Some(pct(&intervals, 50.0)));
                self.time("video_frame_interval_p95", Some(pct(&intervals, 95.0)));
                self.time("video_frame_interval_max", Some(pct(&intervals, 100.0)));
            }
            self.frame_stats("video_play", &t);
            let s = sample(self.agent, self.cpu_mark);
            self.time("video_play_agent_cpu_pct", Some(s.cpu_ms / played_ms * 100.0));
            if let (Some(c0), Some(c1)) = (helper_cpu0, helper_cpu1) {
                self.time("video_play_helper_cpu_pct", Some((c1 - c0) / played_ms * 100.0));
            }
            self.sample("video_playing");
            self.sample_helper("video_playing");

            a.send(PREVIEW_CLOSE, 0)?;
            std::thread::sleep(Duration::from_millis(200));
            a.wait(400, quiet, |s| s & S_PREVIEW == 0)?;
            std::thread::sleep(Duration::from_millis(1000));
            self.trace()?;
            self.time("video_helpers_after_close", Some(f64::from(u8::from(helper_process(a.pid).is_some()))));
            self.sample("video_preview_closed");
            Ok(())
        }

        /// Record the agent's child process (the video helper), if any, as `<state>_helper`.
        fn sample_helper(&mut self, state: &str) {
            if let Some((process, pid)) = helper_process(self.agent.pid) {
                let helper = Agent { process, pid, probe: ptr::null_mut(), probe_dir: PathBuf::new() };
                let s = sample(&helper, cpu_ms(process));
                unsafe { CloseHandle(process) };
                self.samples.push((format!("{state}_helper"), s));
            }
        }

        fn scenario(&mut self, cycles: usize) -> Result<()> {
            let a = self.agent;
            let quiet = Duration::from_secs(10);
            // Startup settles (tray, first trims, thumbnail worker).
            std::thread::sleep(Duration::from_secs(3));
            self.trace()?;
            self.cpu_mark = cpu_ms(a.process);
            self.sample("startup");
            self.idle("idle_closed", 5)?;
            self.sample("idle_closed_5s");
            self.flags("idle_closed")?;
            let t = self.trace()?;
            self.time("idle_closed_frames", Some(t.frames.len() as f64));

            // First open (cold: creates the window, Slint tree and model).
            a.send(OPEN, usize::from(self.hover_open))?;
            a.wait(300, quiet, |s| s & S_SHOWN != 0)?;
            if self.activate {
                a.send(ACTIVATE, 0)?;
            }
            let t = self.trace()?;
            let open = t.event("open").unwrap_or(0.0);
            self.time("cold_open_first_frame", t.first_frame_after(open).map(|f| f - open));
            self.time("cold_open_settled", t.last_frame_end().map(|f| f - open));
            self.frame_stats("cold_open", &t);
            self.sample("open_cold");
            self.flags("open_cold")?;

            let idle_seconds = if self.stress_items.is_some() { 10 } else { 3 };
            self.idle("open_idle", idle_seconds)?;
            let t = self.trace()?;
            self.time("open_idle_frames", Some(t.frames.len() as f64));
            self.sample(&format!("open_idle_{idle_seconds}s"));

            if !self.skip_scroll {
                if let Some(items) = self.stress_items {
                    self.scroll_stress(items)?;
                } else {
                    // Scroll the card row: 12 notches right then back, 40 ms apart.
                    for i in 0..24 {
                        a.send(WHEEL, if i < 12 { (-120i32) as u32 as usize } else { 120 })?;
                        std::thread::sleep(Duration::from_millis(40));
                    }
                    a.wait(300, quiet, |_| true)?;
                    let t = self.trace()?;
                    self.frame_stats("scroll", &t);
                    self.sample("scrolled");
                }
            }

            // Search: type a word into the focused search field, 120 ms per key.
            if !self.skip_search {
                self.search()?;
            }
            self.rest(cycles)
        }

        /// Scroll scenario (`--scroll <passes>`): open, then scroll the card row to the end and
        /// back `passes` times, one wheel message of `notches` notches per page, sampling the
        /// process and its heaps after every page (once the animation and artwork settle).
        fn scroll_scenario(&mut self, opts: &ScrollOpts) -> Result<Vec<ScrollRow>> {
            let a = self.agent;
            let quiet = Duration::from_secs(10);
            let mut rows = Vec::new();
            std::thread::sleep(Duration::from_secs(3));
            self.trace()?;
            self.cpu_mark = cpu_ms(a.process);
            a.send(OPEN, usize::from(self.hover_open))?;
            a.wait(300, quiet, |s| s & S_SHOWN != 0)?;
            if self.activate {
                a.send(ACTIVATE, 0)?;
            }
            std::thread::sleep(Duration::from_millis(500));
            let mut record = |run: &mut Self, pass: usize, phase: &str, page: usize| -> Result<(usize, usize)> {
                let s = sample(run.agent, run.cpu_mark);
                run.cpu_mark = cpu_ms(run.agent.process);
                let info = run.agent.send(SCROLL_INFO, 0)?;
                let heap = run.agent.send(HEAP_STAT, 0)?;
                let mut cards = [-1isize; 5];
                for (i, slot) in cards.iter_mut().enumerate() {
                    *slot = run.agent.send(CARD_COUNTERS, i).unwrap_or(-1);
                }
                if cards[3] > 0 {
                    cards[3] /= 1024;
                }
                let first = (info & 0xFFFF_FFFF) as usize;
                let total = (info >> 32) as usize;
                rows.push(ScrollRow {
                    pass,
                    phase: phase.into(),
                    page,
                    first,
                    total,
                    sample: s,
                    heap_busy: (heap & 0xFFFF_FFFF) as f64 / 1024.0,
                    heap_committed: (heap >> 32) as f64 / 1024.0,
                    cards,
                });
                Ok((first, total))
            };
            record(self, 0, "open", 0)?;
            self.dump("scroll-open");
            // Open and still: first-frame work, async artwork and the 1 s SQLite rest release done.
            std::thread::sleep(Duration::from_secs(3));
            record(self, 0, "open_idle_3s", 0)?;
            self.dump("scroll-open-idle");
            let trace = self.trace()?;
            let _ = trace;
            let mut frame_times = Vec::new();
            let delta = 120 * opts.notches as i32;
            for pass in 1..=opts.passes {
                for (phase, sign) in [("fwd", -1i32), ("back", 1)] {
                    let mut page = 0;
                    let mut last = usize::MAX;
                    loop {
                        page += 1;
                        a.send(WHEEL, (sign * delta) as u32 as usize)?;
                        std::thread::sleep(Duration::from_millis(30));
                        a.wait(150, quiet, |_| true)?;
                        if opts.rest_every > 0 && page % opts.rest_every == 0 {
                            // A reader pausing on a page (longer than the shelf's 1 s scroll rest).
                            std::thread::sleep(Duration::from_millis(1200));
                        }
                        let (first, _) = record(self, pass, phase, page)?;
                        let at_end = first == last || (sign > 0 && first == 0);
                        last = first;
                        if at_end || (opts.max_pages > 0 && page >= opts.max_pages) {
                            break;
                        }
                    }
                    frame_times.extend(self.trace()?.frame_times());
                    self.dump(&format!("scroll-p{pass}-{phase}"));
                }
            }
            if opts.keys {
                let (_, total) = record(self, 0, "keys_start", 0)?;
                let steps = if opts.max_pages > 0 { (opts.max_pages * 5).min(total) } else { total };
                for (phase, dir) in [("keys_fwd", 1usize), ("keys_back", usize::MAX)] {
                    for step in 1..=steps {
                        a.send(KEY_NAV, dir)?;
                        if step % 5 == 0 {
                            a.wait(150, quiet, |_| true)?;
                            record(self, 0, phase, step / 5)?;
                        }
                    }
                }
                self.trace()?;
            }
            self.time("scroll_frame_p50", Some(pct(&frame_times, 50.0)));
            self.time("scroll_frame_p95", Some(pct(&frame_times, 95.0)));
            self.time("scroll_frame_p99", Some(pct(&frame_times, 99.0)));
            self.time("scroll_frames", Some(frame_times.len() as f64));
            std::thread::sleep(Duration::from_secs(2));
            record(self, 0, "idle_2s", 0)?;
            // Does memory come back while the shelf stays open after scrolling stops?
            std::thread::sleep(Duration::from_secs(8));
            record(self, 0, "idle_10s", 0)?;
            std::thread::sleep(Duration::from_secs(20));
            record(self, 0, "idle_30s", 0)?;
            self.dump("scroll-settled");
            a.send(HIDE, 0)?;
            a.wait(200, quiet, |s| s & S_MAPPED == 0)?;
            std::thread::sleep(Duration::from_secs(1));
            record(self, 0, "closed", 0)?;
            self.dump("scroll-closed");
            Ok(rows)
        }

        fn search(&mut self) -> Result<()> {
            let a = self.agent;
            let quiet = Duration::from_secs(10);
            if !self.hover_open {
                a.send(FOCUS_SEARCH, 0)?;
                std::thread::sleep(Duration::from_millis(100));
            }
            self.trace()?;
            for c in "notes".chars() {
                a.send(CHAR, c as usize)?;
                std::thread::sleep(Duration::from_millis(120));
            }
            a.wait(300, quiet, |_| true)?;
            if self.hover_open {
                for (index, unit) in "notes".encode_utf16().chain(Some(0)).enumerate() {
                    anyhow::ensure!(
                        a.send(QUERY_UNIT, index)? == unit as isize,
                        "unexpected search query at UTF-16 offset {index}"
                    );
                }
            }
            let t = self.trace()?;
            let keys: Vec<f64> = t.events.iter().filter(|e| e.1 == "char").map(|e| e.0).collect();
            let lat: Vec<f64> = keys.iter().filter_map(|&k| t.first_frame_after(k).map(|f| f - k)).collect();
            let first_key = keys
                .first()
                .and_then(|&key| t.first_frame_after(key).map(|frame| frame - key));
            self.time("first_search_key_to_frame", first_key);
            self.time("search_key_to_frame_p50", Some(pct(&lat, 50.0)));
            self.time("search_key_to_frame_max", Some(pct(&lat, 100.0)));
            self.frame_stats("search", &t);
            self.sample("searched");
            self.flags("searched")?;
            a.send(CLEAR_SEARCH, 0)?;
            a.wait(300, quiet, |_| true)?;
            self.trace()?;
            Ok(())
        }

        fn scroll_stress(&mut self, items: usize) -> Result<()> {
            let a = self.agent;
            let count = a.send(CARD_COUNT, 0)?;
            if count != items as isize {
                bail!("expected {items} History cards; shelf reports {count}");
            }
            let stride = a.send(CARD_STRIDE, 0)?;
            let extent = a.send(VIEWPORT_EXTENT, 0)?;
            if stride <= 0 || extent <= 0 {
                bail!("invalid card geometry: stride {stride}, viewport {extent}");
            }
            let mut trace = Trace::default();
            for pass in 1..=3 {
                for forward in [true, false] {
                    let mut page = 0;
                    let mut previous = a.send(SCROLL_OFFSET, 0)?;
                    loop {
                        let target = a.send(PAGE_SCROLL, usize::from(forward))?;
                        if target == previous {
                            break;
                        }
                        if target < 0 || page > items || (target > previous) != forward {
                            bail!("invalid scroll step from {previous} to {target}");
                        }
                        let start = Instant::now();
                        loop {
                            let offset = a.send(SCROLL_OFFSET, 0)?;
                            if offset == target {
                                break;
                            }
                            if start.elapsed() > Duration::from_secs(5) {
                                bail!("page did not reach {target}; last offset {offset}");
                            }
                            std::thread::sleep(Duration::from_millis(12));
                        }
                        previous = target;
                        page += 1;
                        let direction = if forward { "out" } else { "back" };
                        self.sample(&format!("page_{pass}_{direction}_{page:04}"));
                        self.pages.push((pass, forward, page, target, stride, extent));
                        // Keep the agent's diagnostic trace buffer from growing with the library.
                        if page % 32 == 0 {
                            trace.frames.extend(self.trace()?.frames);
                        }
                    }
                    let end = if forward { "end" } else { "start" };
                    self.sample(&format!("scroll_{pass}_{end}"));
                    let leg = self.trace()?;
                    trace.frames.extend(leg.frames);
                    eprintln!("scroll pass {pass} reached {end} in {page} pages");
                }
            }
            self.frame_stats("scroll", &trace);
            Ok(())
        }

        fn rest(&mut self, cycles: usize) -> Result<()> {
            let a = self.agent;
            let quiet = Duration::from_secs(10);

            // Preview of the first card (if there is one), then close it.
            if !self.skip_preview {
                a.send(PREVIEW, 0)?;
                if self.stress_items.is_some() {
                    // The preview can become quiet before the high-resolution decode publishes.
                    std::thread::sleep(Duration::from_secs(2));
                }
            }
            if !self.skip_preview && a.wait(400, Duration::from_secs(5), |s| s & S_PREVIEW != 0).is_ok() {
                let t = self.trace()?;
                let at = t.event("preview").unwrap_or(0.0);
                self.time("preview_first_frame", t.first_frame_after(at).map(|f| f - at));
                self.time("preview_settled", t.last_frame_end().map(|f| f - at));
                // The panel can present before the worker's decode lands. This is the first
                // frame that can show the decoded image.
                self.time(
                    "preview_pixels_first_frame",
                    t.event("preview_pixels").and_then(|p| t.first_frame_after(p)).map(|f| f - at),
                );
                if self.stress_items.is_some() && t.event("preview_pixels").is_none() {
                    bail!("high-resolution preview did not publish pixels");
                }
                self.frame_stats("preview", &t);
                self.sample("preview_open");
                a.send(PREVIEW_CLOSE, 0)?;
                // The open bit clears when closing starts. Give the motion time to
                // present a frame before accepting quiescence from the previous trace.
                std::thread::sleep(Duration::from_millis(200));
                a.wait(400, quiet, |s| s & S_PREVIEW == 0)?;
                let t = self.trace()?;
                if let Some(at) = t.event("preview_close") {
                    self.time("preview_close_settled", t.last_frame_end().map(|f| f - at));
                }
                self.sample("preview_closed");
            } else {
                if self.stress_items.is_some() && !self.skip_preview {
                    bail!("high-resolution preview did not open");
                }
                self.trace()?;
            }

            if self.video {
                self.video_scenario()?;
            }

            // Hide.
            a.send(HIDE, 0)?;
            a.wait(200, quiet, |s| s & S_MAPPED == 0)?;
            let t = self.trace()?;
            let hide = t.event("hide").unwrap_or(0.0);
            self.time("hide_to_hidden", t.event("hidden").map(|h| h - hide));
            self.frame_stats("hide", &t);
            std::thread::sleep(Duration::from_secs(1));
            self.sample("closed");

            // Warm open/close cycles.
            let mut first = Vec::new();
            let mut settled = Vec::new();
            let mut hidden = Vec::new();
            let mut frame_times = Vec::new();
            for _ in 0..cycles {
                a.send(OPEN, usize::from(self.hover_open))?;
                a.wait(150, quiet, |s| s & S_SHOWN != 0)?;
                if self.activate {
                    a.send(ACTIVATE, 0)?;
                }
                a.send(HIDE, 0)?;
                a.wait(150, quiet, |s| s & S_MAPPED == 0)?;
                let t = self.trace()?;
                let open = t.event("open").unwrap_or(0.0);
                let hide = t.event("hide").unwrap_or(0.0);
                if let Some(f) = t.first_frame_after(open) {
                    first.push(f - open);
                }
                if let Some(f) = t.frames.iter().filter(|f| f.2 <= hide).last() {
                    settled.push(f.2 - open);
                }
                if let Some(h) = t.event("hidden") {
                    hidden.push(h - hide);
                }
                frame_times.extend(t.frame_times());
            }
            self.time("warm_open_first_frame_p50", Some(pct(&first, 50.0)));
            self.time("warm_open_first_frame_p95", Some(pct(&first, 95.0)));
            self.time("warm_open_settled_p50", Some(pct(&settled, 50.0)));
            self.time("warm_hide_p50", Some(pct(&hidden, 50.0)));
            self.time("warm_frame_p50", Some(pct(&frame_times, 50.0)));
            self.time("warm_frame_p95", Some(pct(&frame_times, 95.0)));
            self.time("warm_frame_p99", Some(pct(&frame_times, 99.0)));
            std::thread::sleep(Duration::from_millis(1500));
            self.sample(&format!("closed_after_{cycles}"));
            self.flags("closed_after")?;
            self.idle("closed_idle", 5)?;
            let t = self.trace()?;
            self.time("closed_idle_frames", Some(t.frames.len() as f64));
            self.sample("closed_idle_5s");

            if self.capture_burst {
                let stored = a.send(CAPTURE_BURST, 20)?;
                self.time("capture_burst_stored", Some(stored as f64));
                std::thread::sleep(Duration::from_millis(400));
                self.sample("capture_burst_raw");
                // Wait for thumbnail worker, 500 ms retention debounce, and 2.5 s quiet settle.
                std::thread::sleep(Duration::from_secs(5));
                self.sample("capture_burst_settled");
            }

            if self.idle_watch_secs > 0 {
                let mut watch_cpu = cpu_ms(a.process);
                for sec in 0..=self.idle_watch_secs {
                    if sec > 0 {
                        std::thread::sleep(Duration::from_secs(1));
                    }
                    let s = sample(a, watch_cpu);
                    watch_cpu = cpu_ms(a.process);
                    self.idle_timeline.push((sec, s));
                }
                self.sample("closed_after_watch");
            }

            // Status notch: drop, hold, retract, idle trim.
            a.send(NOTCH, 0)?;
            a.wait(150, quiet, |s| s & S_NOTCH != 0)?;
            let t = self.trace()?;
            let at = t.event("notch").unwrap_or(0.0);
            self.time("notch_first_frame", t.first_frame_after(at).map(|f| f - at));
            self.time("notch_settled", t.last_frame_end().map(|f| f - at));
            self.frame_stats("notch_open", &t);
            self.sample("notch_shown");
            a.wait(150, quiet, |s| s & S_NOTCH == 0)?;
            let t = self.trace()?;
            self.frame_stats("notch_close", &t);
            std::thread::sleep(Duration::from_millis(3500));
            self.sample("notch_gone");

            if self.ablate {
                // Ablation: what the hidden shelf window keeps, and what rebuilding it costs.
                if a.send(DROP_WINDOW, 0)? == 1 {
                    std::thread::sleep(Duration::from_secs(1));
                    self.trace()?;
                    self.sample("ablate_window_dropped");
                    a.send(OPEN, usize::from(self.hover_open))?;
                    a.wait(300, quiet, |s| s & S_SHOWN != 0)?;
                    let t = self.trace()?;
                    let open = t.event("open").unwrap_or(0.0);
                    self.time("ablate_reopen_first_frame", t.first_frame_after(open).map(|f| f - open));
                    a.send(HIDE, 0)?;
                    a.wait(200, quiet, |s| s & S_MAPPED == 0)?;
                    self.trace()?;
                    std::thread::sleep(Duration::from_secs(1));
                    self.sample("ablate_reopened_closed");
                }
            }
            Ok(())
        }

        /// Controlled closed-state idle-creep diagnostic: establishes a settled post-close
        /// baseline (after the 45 s post-hide trim), then drives each real-world closed-shelf
        /// background path in isolation and records Private Bytes, Private WS, Total WS and
        /// thread counts immediately, after 5 s, and after 50 s.
        fn idle_creep_scenario(&mut self, profile: &Path, probe_dir: &Path) -> Result<()> {
            let a = self.agent;
            let quiet = Duration::from_secs(10);

            // 1. Open, search (loads TSF), preview, then hide — realistic "used then closed" state.
            std::thread::sleep(Duration::from_secs(3));
            self.sample("creep_startup");
            a.send(OPEN, usize::from(self.hover_open))?;
            a.wait(300, quiet, |s| s & S_SHOWN != 0)?;
            if self.activate {
                a.send(ACTIVATE, 0)?;
            }
            a.send(FOCUS_SEARCH, 0)?;
            for ch in "notes".encode_utf16() {
                a.send(CHAR, ch as usize)?;
                std::thread::sleep(Duration::from_millis(60));
            }
            a.wait(300, quiet, |_| true)?;
            a.send(CLEAR_SEARCH, 0)?;
            a.wait(200, quiet, |_| true)?;
            a.send(PREVIEW, 0)?;
            let _ = a.wait(300, Duration::from_secs(5), |s| s & S_PREVIEW != 0);
            a.send(PREVIEW_CLOSE, 0)?;
            std::thread::sleep(Duration::from_millis(200));
            let _ = a.wait(300, quiet, |s| s & S_PREVIEW == 0);
            a.send(HIDE, 0)?;
            a.wait(200, quiet, |s| s & S_MAPPED == 0)?;
            std::thread::sleep(Duration::from_secs(2));
            self.sample("creep_closed_2s");

            // Wait past the 65 s one-shot post-hide settle so we start from the true post-settle floor.
            std::thread::sleep(Duration::from_secs(70));
            self.sample("creep_settled_70s");

            // 2. Test A: hover-zone monitor refresh (SHAppBarMessage x4) + edge suppression check.
            for _ in 0..15 {
                a.send(SIM_HOVER_POLL, 0)?;
                a.send(SIM_HOVER_POLL, 1)?;
                std::thread::sleep(Duration::from_millis(100));
            }
            self.sample("creep_hover_raw");
            std::thread::sleep(Duration::from_secs(5));
            self.sample("creep_hover_5s");

            // 3. Test B: hot-zone click/arm layered strip show/hide (simulating 10 clicks in other apps).
            for _ in 0..10 {
                a.send(SIM_HOVER_POLL, 2)?;
                std::thread::sleep(Duration::from_millis(80));
            }
            self.sample("creep_hotzone_raw");
            std::thread::sleep(Duration::from_secs(5));
            self.sample("creep_hotzone_5s");

            // 4. Test C: clipboard excluded event + source-app Shell icon resolution.
            a.send(SIM_CLIPBOARD_SOURCE, 1)?;
            std::thread::sleep(Duration::from_millis(500));
            self.sample("creep_clip_excluded_raw");
            std::thread::sleep(Duration::from_secs(4));
            self.sample("creep_clip_excluded_5s");

            a.send(SIM_CLIPBOARD_SOURCE, 0)?;
            std::thread::sleep(Duration::from_millis(500));
            self.sample("creep_clip_icon_raw");
            std::thread::sleep(Duration::from_secs(4));
            self.sample("creep_clip_icon_5s");

            // 5. Test D: paired phone LAN keepalives + TLS reconnects (/lan/v1/hello, /events, /shelf/events).
            let paired = a.send(PAIR_TEST_DEVICE, 0)?;
            if paired == 1 {
                let info = fs::read_to_string(probe_dir.join("lan_test.txt"))?;
                let mut parts = info.split_whitespace();
                let lan_port: u16 = parts.next().context("lan port")?.parse()?;
                let token = parts.next().context("lan token")?.to_owned();
                let cert_pem = fs::read_to_string(profile.join("state/lan-cert.pem"))?;
                // Re-settle before measuring LAN heartbeats so pairing write isn't mixed in.
                std::thread::sleep(Duration::from_secs(4));
                self.sample("creep_lan_before");

                // 5a: persistent keep-alive requests (/hello + /events?wait=1 + /shelf/events?wait=1)
                lan_heartbeat_burst(lan_port, &cert_pem, &token, false)?;
                self.sample("creep_lan_keepalive_raw");
                std::thread::sleep(Duration::from_secs(5));
                self.sample("creep_lan_keepalive_5s");

                // 5b: 4 fresh TLS connections (phone Wi-Fi reconnect / idle timeout -> lan-conn spawn/exit)
                lan_heartbeat_burst(lan_port, &cert_pem, &token, true)?;
                self.sample("creep_lan_reconnect_raw");
                std::thread::sleep(Duration::from_secs(5));
                self.sample("creep_lan_reconnect_5s");
            }

            // 6. Test E: Quick Send status notch while closed -> wait 3.5 s (2.5 s settle) -> wait 70 s.
            a.send(NOTCH, 0)?;
            let _ = a.wait(150, quiet, |s| s & S_NOTCH != 0);
            let _ = a.wait(150, quiet, |s| s & S_NOTCH == 0);
            std::thread::sleep(Duration::from_millis(3500));
            self.sample("creep_notch_settled_3s");
            std::thread::sleep(Duration::from_secs(68));
            self.sample("creep_notch_after_70s");

            // 7. Test F: Open -> Hide -> short activity at t=5 s -> does it cancel the 65 s post-hide settle?
            a.send(OPEN, usize::from(self.hover_open))?;
            a.wait(300, quiet, |s| s & S_SHOWN != 0)?;
            if self.activate {
                a.send(ACTIVATE, 0)?;
            }
            a.send(HIDE, 0)?;
            a.wait(200, quiet, |s| s & S_MAPPED == 0)?;
            std::thread::sleep(Duration::from_secs(5));
            let _ = a.send(CAPTURE_BURST, 2)?;
            std::thread::sleep(Duration::from_secs(5));
            self.sample("creep_cancel_10s");
            std::thread::sleep(Duration::from_secs(68));
            self.sample("creep_cancel_78s");

            Ok(())
        }
    }

    fn lan_heartbeat_burst(port: u16, cert_pem: &str, token: &str, reconnect: bool) -> Result<()> {
        use std::io::{Read, Write};
        use std::net::TcpStream;
        use std::sync::Arc;
        use rustls::{
            pki_types::{CertificateDer, ServerName},
            ClientConfig, ClientConnection, RootCertStore, StreamOwned,
        };

        let body: String = cert_pem.lines().filter(|l| !l.starts_with("-----")).collect();
        let der = {
            use cloudwind_core::base64::{engine::general_purpose::STANDARD, Engine};
            STANDARD.decode(body.trim())?
        };
        let mut roots = RootCertStore::empty();
        roots.add(CertificateDer::from(der))?;
        let cfg = Arc::new(
            ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()?
                .with_root_certificates(roots)
                .with_no_client_auth(),
        );

        let send_one = |tls: &mut StreamOwned<ClientConnection, TcpStream>, path: &str, close: bool| -> Result<()> {
            let conn = if close { "close" } else { "keep-alive" };
            let req = format!(
                "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nConnection: {conn}\r\n\r\n"
            );
            tls.write_all(req.as_bytes())?;
            tls.flush()?;
            let mut head = Vec::new();
            let mut b = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                if tls.read(&mut b)? == 0 {
                    break;
                }
                head.push(b[0]);
            }
            let head_str = String::from_utf8_lossy(&head);
            let len: usize = head_str
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length").then(|| v.trim().parse().ok()).flatten()
                })
                .unwrap_or(0);
            if len > 0 {
                let mut discard = vec![0u8; len];
                tls.read_exact(&mut discard)?;
            }
            Ok(())
        };

        let connect = || -> Result<StreamOwned<ClientConnection, TcpStream>> {
            let sock = TcpStream::connect(("127.0.0.1", port))?;
            sock.set_nodelay(true)?;
            sock.set_read_timeout(Some(Duration::from_secs(5)))?;
            let conn = ClientConnection::new(cfg.clone(), ServerName::try_from("cloudwind.local")?)?;
            Ok(StreamOwned::new(conn, sock))
        };

        if reconnect {
            for _ in 0..4 {
                let mut tls = connect()?;
                send_one(&mut tls, "/lan/v1/hello", true)?;
            }
        } else {
            let mut tls = connect()?;
            for _ in 0..3 {
                send_one(&mut tls, "/lan/v1/hello", false)?;
            }
            send_one(&mut tls, "/lan/v1/events?wait=1", false)?;
            send_one(&mut tls, "/lan/v1/shelf/events?wait=1", true)?;
        }
        Ok(())
    }

    // ---------------------------------------------------------------------------------------

    struct ScrollOpts {
        passes: usize,
        notches: u32,
        max_pages: usize,
        keys: bool,
        rest_every: usize,
    }

    struct ScrollRow {
        pass: usize,
        phase: String,
        page: usize,
        first: usize,
        total: usize,
        sample: Sample,
        heap_busy: f64,
        heap_committed: f64,
        /// `CARD_COUNTERS`: materialised cards, Rust card-window rows, artwork rasters, their
        /// KiB, source icons (-1 when the agent predates the probe query).
        cards: [isize; 5],
    }

    struct Desktop(HDESK);

    impl Drop for Desktop {
        fn drop(&mut self) {
            unsafe { CloseDesktop(self.0) };
        }
    }

    pub fn main() -> Result<()> {
        let args = parse_args()?;
        if !args.exe.exists() || (args.stress_profile.is_none() && !args.init_exe.exists()) {
            bail!("build first: cargo build --release -p cloudwind-agent --features shelf ({} missing)", args.exe.display());
        }
        let user_profile = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default();
        let temp = std::env::temp_dir();
        let root = temp.join(format!("slipstream-perf-profiles-{}", std::process::id()));
        if root.starts_with(user_profile.join(".config")) {
            bail!("refusing to use the real config directory");
        }
        fs::create_dir_all(&args.out)?;
        fs::create_dir(&root)?;
        let desktop_name = format!("SlipstreamPerf{}", std::process::id());
        let name_w = wide(&desktop_name);
        // DESKTOP_* rights: everything the agent needs to create windows and hooks there.
        let handle = unsafe { CreateDesktopW(name_w.as_ptr(), ptr::null(), ptr::null(), 0, 0x01FF | 0x000F_0000, ptr::null()) };
        if handle.is_null() {
            bail!("CreateDesktopW: {}", std::io::Error::last_os_error());
        }
        let _desktop = Desktop(handle);
        // Window messages do not cross desktops: this thread talks to the probe from inside.
        if unsafe { SetThreadDesktop(handle) } == 0 {
            bail!("SetThreadDesktop: {}", std::io::Error::last_os_error());
        }

        let mut samples_csv = String::from("label,items,run,state,private_bytes_mib,private_ws_mib,ws_mib,peak_ws_mib,peak_commit_mib,threads,handles,gdi,user,cpu_ms\n");
        let mut pages_csv = String::from("run,state,pass,direction,page,offset_px,first_card,last_card\n");
        let mut idle_csv = String::from("label,items,run,sec,private_bytes_mib,private_ws_mib,ws_mib,threads,handles,cpu_ms\n");
        let mut timings_csv = String::from("label,items,run,metric,value\n");
        let mut scroll_csv = String::from("label,items,mix,run,pass,phase,page,first,total,private_bytes_mib,private_ws_mib,ws_mib,peak_ws_mib,heap_busy_mib,heap_committed_mib,cpu_ms,cards,card_rows,rasters,raster_kib,icons\n");

        for (set, &n) in args.items.iter().enumerate() {
            let template = root.join(format!("template-{}-{n}", args.mix));
            let media = root.join(format!("media-{}", args.mix));
            let started = Instant::now();
            if args.stress_profile.is_some() {
            } else if args.mix == "default" {
                seed(&template.join("state"), &media, n, args.video.as_deref())?;
            } else {
                seed_mix(&template.join("state"), &media, n, &args.mix)?;
            }
            eprintln!("seeded {n} items in {:.1} s", started.elapsed().as_secs_f64());
            for run in 0..args.runs {
                let profile = root.join(format!("p{n}-r{run}"));
                let port = args.port_base + (set * args.runs + run) as u16 * 2 % 400;
                let ports = (port, port + 1);
                let config = if let Some(source) = &args.stress_profile {
                    let state = profile.join("state");
                    fs::create_dir_all(&state)?;
                    // Copy only the closed SQLite store. Originals and pre-generated artwork
                    // keep their absolute paths and are read from the bench library.
                    for name in ["shelf.db-wal", "shelf.db-shm"] {
                        if source.join("state").join(name).exists() {
                            bail!("close the bench library before starting a measurement");
                        }
                    }
                    fs::copy(source.join("state/shelf.db"), state.join("shelf.db"))?;
                    let store = SqliteStore::open_in_state_dir(&state)?;
                    let mut ready = 0;
                    let mut images = 0;
                    for item in store.try_list(&cloudwind_shelf_core::Query::All, n, 0)? {
                        if item.kind == Kind::Image {
                            images += 1;
                            if args.cold_thumbs {
                                store.set_thumb(&item.id, None)?;
                            } else if item.thumb.is_some_and(|p| p.is_file()) {
                                ready += 1;
                            }
                        }
                    }
                    if args.ready_thumbs && ready != images {
                        bail!("only {ready}/{images} image thumbnails exist; run stress_library --pregen-thumbs");
                    }
                    eprintln!("image thumbnails before launch: {ready}/{images}");
                    drop(store);
                    let config = profile.join("config.json");
                    let mut json: serde_json::Value =
                        serde_json::from_slice(&fs::read(source.join("config.json"))?)?;
                    json["shelf"]["keep_grain_out_of_all"] = false.into();
                    if args.shelf_size != Default::default() {
                        json["shelf"]["shelf_size"] = serde_json::to_value(args.shelf_size)?;
                    }
                    if args.hover_open {
                        json["shelf"]["hover_open_enabled"] = false.into();
                    }
                    json["lan_port"] = ports.0.into();
                    json["ui_port"] = ports.1.into();
                    json["receive_dir"] = profile.join("receive").to_string_lossy().as_ref().into();
                    fs::write(&config, serde_json::to_vec_pretty(&json)?)?;
                    config
                } else {
                    copy_dir(&template, &profile)?;
                    write_config(&args, &profile, ports)?
                };
                let probe_dir = profile.join("probe");
                fs::create_dir_all(&probe_dir)?;
                let agent = launch(&args, &config, &desktop_name, &probe_dir, ports)?;
                eprintln!("items {n} run {run}: agent pid {}", agent.pid);
                let mut r = Run {
                    agent: &agent,
                    samples: Vec::new(),
                    timings: Vec::new(),
                    cpu_mark: 0.0,
                    tag: run * 1000,
                    memdump: args.memdump,
                    skip_scroll: args.skip.iter().any(|s| s == "scroll"),
                    skip_search: args.skip.iter().any(|s| s == "search"),
                    skip_preview: args.skip.iter().any(|s| s == "preview"),
                    hover_open: args.hover_open,
                    activate: args.activate,
                    idle_context: args.idle_context,
                    ablate: args.ablate,
                    capture_burst: args.capture_burst,
                    idle_watch_secs: args.idle_watch_secs,
                    idle_timeline: Vec::new(),
                    stress_items: args.stress_profile.as_ref().map(|_| n),
                    video: args.video.is_some(),
                    pages: Vec::new(),
                };
                let result = if args.idle_creep {
                    r.idle_creep_scenario(&profile, &probe_dir)
                } else if args.scroll > 0 {
                    let opts = ScrollOpts { passes: args.scroll, notches: args.scroll_notches, max_pages: args.scroll_pages, keys: args.scroll_keys, rest_every: args.scroll_rest_every };
                    r.scroll_scenario(&opts).map(|rows| {
                        for row in rows {
                            let s = row.sample;
                            let _ = writeln!(
                                scroll_csv,
                                "{},{n},{},{run},{},{},{},{},{},{:.3},{:.3},{:.3},{:.3},{:.3},{:.3},{:.1},{},{},{},{},{}",
                                args.label, args.mix, row.pass, row.phase, row.page, row.first, row.total,
                                s.private_bytes, s.private_ws, s.ws, s.peak_ws, row.heap_busy, row.heap_committed, s.cpu_ms,
                                row.cards[0], row.cards[1], row.cards[2], row.cards[3], row.cards[4]
                            );
                        }
                    })
                } else {
                    r.scenario(args.cycles)
                };
                stop(&agent);
                result.with_context(|| format!("items {n} run {run}"))?;
                for (state, s) in &r.samples {
                    let _ = writeln!(
                        samples_csv,
                        "{},{n},{run},{state},{:.3},{:.3},{:.3},{:.3},{:.3},{},{},{},{},{:.1}",
                        args.label, s.private_bytes, s.private_ws, s.ws, s.peak_ws, s.peak_commit, s.threads, s.handles, s.gdi, s.user, s.cpu_ms
                    );
                }
                for &(pass, forward, page, offset, stride, extent) in &r.pages {
                    let direction = if forward { "out" } else { "back" };
                    let first = offset / stride;
                    let last = ((offset + extent - 1) / stride).min(n as isize - 1);
                    let _ = writeln!(pages_csv, "{run},page_{pass}_{direction}_{page:04},{pass},{direction},{page},{:.1},{first},{last}", offset as f64 / 10.0);
                }
                for &(sec, s) in &r.idle_timeline {
                    let _ = writeln!(
                        idle_csv,
                        "{},{n},{run},{sec},{:.3},{:.3},{:.3},{},{},{:.1}",
                        args.label, s.private_bytes, s.private_ws, s.ws, s.threads, s.handles, s.cpu_ms
                    );
                }
                for (metric, v) in &r.timings {
                    let _ = writeln!(timings_csv, "{},{n},{run},{metric},{v:.3}", args.label);
                }
                if args.memdump {
                    for entry in fs::read_dir(&probe_dir)?.flatten() {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        if name.starts_with("mem-") {
                            let _ = fs::copy(entry.path(), args.out.join(format!("{n}-r{run}-{name}")));
                        }
                    }
                }
                if !args.keep {
                    let _ = fs::remove_dir_all(&profile);
                }
            }
        }
        if !args.keep {
            let _ = fs::remove_dir_all(&root);
        }

        fs::write(args.out.join("samples.csv"), samples_csv)?;
        fs::write(args.out.join("timings.csv"), timings_csv)?;
        if args.stress_profile.is_some() {
            fs::write(args.out.join("pages.csv"), pages_csv)?;
        }
        if args.idle_watch_secs > 0 {
            fs::write(args.out.join("idle_timeline.csv"), idle_csv)?;
        }
        if args.scroll > 0 {
            fs::write(args.out.join("scroll.csv"), scroll_csv)?;
            eprintln!("wrote {}", args.out.join("scroll.csv").display());
            return Ok(());
        }
        let md = summarize(&args.out)?;
        println!("{md}");
        eprintln!("wrote {}", args.out.display());
        Ok(())
    }

    // ---------------------------------------------------------------------------------------
    // Reports from the CSVs (also `--summarize <dir>` and `--compare <before> <after>`).

    const STATE_ORDER: &[&str] = &[
        "startup", "idle_closed_5s", "open_cold", "open_idle_3s", "open_idle_10s", "scrolled",
        "scroll_1_end", "scroll_1_start", "scroll_2_end", "scroll_2_start", "scroll_3_end", "scroll_3_start", "searched",
        "preview_open", "preview_closed", "closed", "closed_after_", "closed_idle_5s",
        "capture_burst_raw", "capture_burst_settled", "closed_after_watch",
        "creep_startup", "creep_closed_2s", "creep_settled_50s", "creep_settled_70s",
        "creep_hover_raw", "creep_hover_5s",
        "creep_hotzone_raw", "creep_hotzone_5s",
        "creep_clip_excluded_raw", "creep_clip_excluded_5s",
        "creep_clip_icon_raw", "creep_clip_icon_5s",
        "creep_lan_before", "creep_lan_keepalive_raw", "creep_lan_keepalive_5s",
        "creep_lan_reconnect_raw", "creep_lan_reconnect_5s",
        "creep_notch_settled_3s", "creep_notch_after_48s", "creep_notch_after_70s",
        "creep_cancel_10s", "creep_cancel_55s", "creep_cancel_78s",
        "notch_shown", "notch_gone",
    ];
    const METRIC_ORDER: &[&str] = &[
        "idle_closed", "cold_open", "open_idle", "scroll", "search", "preview", "hide", "warm",
        "closed_idle", "notch_first", "notch_settled", "notch_open", "notch_close",
    ];

    fn rank(order: &[&str], name: &str) -> usize {
        order.iter().position(|p| name.starts_with(p)).unwrap_or(order.len())
    }

    type Table = BTreeMap<(usize, String), Vec<f64>>;

    /// (label, per (items, state) the 10 sample columns, per (items, metric) the values)
    fn load(dir: &Path) -> Result<(String, BTreeMap<(usize, String), Vec<Vec<f64>>>, Table)> {
        let mut label = String::new();
        let mut samples: BTreeMap<(usize, String), Vec<Vec<f64>>> = BTreeMap::new();
        for line in fs::read_to_string(dir.join("samples.csv"))?.lines().skip(1) {
            let cols: Vec<&str> = line.split(',').collect();
            label = cols[0].into();
            let values = cols[4..].iter().map(|v| v.parse().unwrap_or(f64::NAN)).collect();
            samples.entry((cols[1].parse()?, cols[3].into())).or_default().push(values);
        }
        let mut timings = Table::new();
        for line in fs::read_to_string(dir.join("timings.csv"))?.lines().skip(1) {
            let cols: Vec<&str> = line.split(',').collect();
            timings.entry((cols[1].parse()?, cols[3].into())).or_default().push(cols[4].parse()?);
        }
        Ok((label, samples, timings))
    }

    fn ordered<'a, T>(map: &'a BTreeMap<(usize, String), T>, n: usize, order: &[&str]) -> Vec<&'a String> {
        let mut keys: Vec<&String> = map.keys().filter(|k| k.0 == n).map(|k| &k.1).collect();
        keys.sort_by_key(|k| rank(order, k));
        keys
    }

    fn fmt(v: &[f64], digits: usize) -> String {
        let med = pct(v, 50.0);
        if v.len() > 1 {
            format!("{med:.digits$} [{:.digits$}–{:.digits$}]", pct(v, 0.0), pct(v, 100.0))
        } else {
            format!("{med:.digits$}")
        }
    }

    const COLUMNS: [(&str, usize); 10] = [
        ("Private bytes", 2), ("Private WS", 2), ("Total WS", 2), ("Peak WS", 2), ("Peak commit", 2),
        ("Threads", 0), ("Handles", 0), ("GDI", 0), ("USER", 0), ("CPU ms", 0),
    ];

    fn summarize(dir: &Path) -> Result<String> {
        let (label, samples, timings) = load(dir)?;
        let runs = samples.values().map(Vec::len).max().unwrap_or(0);
        let mut items: Vec<usize> = samples.keys().map(|k| k.0).collect();
        items.dedup();
        let mut md = format!(
            "# Shelf perf: {label}\n\nRuns per item count: {runs}. Cells are median [min–max]. Memory in MiB, CPU in ms since the previous sample.\n\n"
        );
        for n in items {
            let _ = write!(md, "## {n} items\n\n| State |");
            for (name, _) in COLUMNS {
                let _ = write!(md, " {name} |");
            }
            let _ = writeln!(md, "\n| --- |{}", " ---: |".repeat(COLUMNS.len()));
            for state in ordered(&samples, n, STATE_ORDER) {
                if state.starts_with("page_") {
                    continue;
                }
                let rows = &samples[&(n, state.clone())];
                let _ = write!(md, "| {state} |");
                for (c, (_, digits)) in COLUMNS.iter().enumerate() {
                    let _ = write!(md, " {} |", fmt(&rows.iter().map(|r| r[c]).collect::<Vec<_>>(), *digits));
                }
                md.push('\n');
            }
            let _ = writeln!(md, "\n| Timing (ms or count) | Value |\n| --- | ---: |");
            for metric in ordered(&timings, n, METRIC_ORDER) {
                let _ = writeln!(md, "| {metric} | {} |", fmt(&timings[&(n, metric.clone())], 2));
            }
            md.push('\n');
        }
        fs::write(dir.join("summary.md"), &md)?;
        Ok(md)
    }

    /// Medians before → after (delta) for the main memory columns and every timing.
    fn compare(before: &Path, after: &Path) -> Result<String> {
        let (la, sa, ta) = load(before)?;
        let (lb, sb, tb) = load(after)?;
        let med = |v: &[f64]| pct(v, 50.0);
        let mut items: Vec<usize> = sa.keys().map(|k| k.0).filter(|n| sb.keys().any(|k| k.0 == *n)).collect();
        items.dedup();
        let mut md = format!("# {la} → {lb}\n\nMedians over runs; MiB for memory, ms or counts for timings.\n\n");
        for n in items {
            let _ = writeln!(md, "## {n} items\n\n| State | Private bytes | Private WS | Total WS | Threads |\n| --- | ---: | ---: | ---: | ---: |");
            for state in ordered(&sa, n, STATE_ORDER) {
                let (Some(a), Some(b)) = (sa.get(&(n, state.clone())), sb.get(&(n, state.clone()))) else { continue };
                let _ = write!(md, "| {state} |");
                for (c, digits) in [(0usize, 2usize), (1, 2), (2, 2), (5, 0)] {
                    let x = med(&a.iter().map(|r| r[c]).collect::<Vec<_>>());
                    let y = med(&b.iter().map(|r| r[c]).collect::<Vec<_>>());
                    let _ = write!(md, " {x:.digits$} → {y:.digits$} ({:+.digits$}) |", y - x);
                }
                md.push('\n');
            }
            let _ = writeln!(md, "\n| Timing | Before | After | Δ |\n| --- | ---: | ---: | ---: |");
            for metric in ordered(&ta, n, METRIC_ORDER) {
                let (Some(a), Some(b)) = (ta.get(&(n, metric.clone())), tb.get(&(n, metric.clone()))) else { continue };
                let (x, y) = (med(a), med(b));
                let _ = writeln!(md, "| {metric} | {x:.2} | {y:.2} | {:+.2} |", y - x);
            }
            md.push('\n');
        }
        Ok(md)
    }

    /// `--summarize <dir>` and `--compare <before> <after>` work on existing results only.
    pub fn report() -> Result<bool> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        match args.as_slice() {
            [flag, dir] if flag == "--summarize" => {
                println!("{}", summarize(Path::new(dir))?);
                Ok(true)
            }
            [flag, before, after] if flag == "--compare" => {
                println!("{}", compare(Path::new(before), Path::new(after))?);
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}
