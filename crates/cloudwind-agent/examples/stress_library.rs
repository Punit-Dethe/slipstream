use std::{
    collections::HashSet,
    fs::{self, File},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use anyhow::{bail, ensure, Context, Result};
use clap::Parser;
use cloudwind_shelf_core::{
    capture::execute_capture_in_category,
    sqlite::SqliteStore,
    thumbs::{decode_preview_image, RequestStatus, ThumbCache},
    CaptureFile, CaptureInput, CaptureOutcome, CapturePolicy, Category, CategoryId, ItemStore,
    Kind, LinkImageKind, LinkMeta, Payload, Query,
};
use image::{codecs::jpeg::JpegEncoder, DynamicImage, ImageFormat, RgbImage, RgbaImage};
use rand::{rngs::StdRng, seq::SliceRandom, Rng, SeedableRng};

#[cfg(not(target_os = "linux"))]
const ROOT: &str = r"D:\SlipstreamBench";
const MIN_ITEMS: i64 = if cfg!(target_os = "linux") { 0 } else { 5 };
const EPOCH: u64 = 1_796_515_200;

#[derive(Parser)]
struct Args {
    #[arg(long, default_value_t = 2000, value_parser = clap::value_parser!(u32).range(MIN_ITEMS..=5000))]
    items: u32,
    #[arg(long, default_value_t = 42)]
    seed: u64,
    /// Populate the app's thumbnail cache, including on a previously generated profile.
    #[arg(long)]
    pregen_thumbs: bool,
    /// Suffix for a second profile with the same seed, e.g. library-2000-cold.
    #[arg(long, default_value = "")]
    suffix: String,
    #[arg(long)]
    init_exe: Option<PathBuf>,
    /// Existing empty scratch directory for the generated benchmark profile.
    #[cfg(target_os = "linux")]
    #[arg(long)]
    root: PathBuf,
}

#[derive(Clone, Copy)]
enum Content {
    Image(u8),
    Text,
    Code,
    Link,
    Color,
    File,
    Grain,
}

fn main() -> Result<()> {
    let args = Args::parse();
    ensure!(cfg!(any(windows, target_os = "linux")), "the stress profile generator supports Windows and Linux");
    ensure!(
        args.suffix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        "suffix must contain only ASCII letters, digits or dashes"
    );
    #[cfg(not(target_os = "linux"))]
    let root = Path::new(ROOT);
    #[cfg(not(target_os = "linux"))]
    fs::create_dir_all(root)?;
    #[cfg(not(target_os = "linux"))]
    ensure!(
        !fs::symlink_metadata(root)?.file_type().is_symlink()
            && root.canonicalize()? == Path::new(r"\\?\D:\SlipstreamBench"),
        "bench root must resolve to D:\\SlipstreamBench"
    );
    #[cfg(target_os = "linux")]
    let root = args.root.canonicalize()?;
    #[cfg(target_os = "linux")]
    ensure!(root.is_dir(), "benchmark root must be a scratch directory");
    let profile = root.join(format!("library-{}{}", args.items, args.suffix));
    let marker = format!("items={}\nseed={}\n", args.items, args.seed);
    if profile.exists() {
        ensure!(
            args.pregen_thumbs
                && profile.canonicalize()?.parent() == Some(root.canonicalize()?.as_path())
                && fs::read_to_string(profile.join("stress-profile.txt"))? == marker,
            "profile exists; choose another suffix to generate a new library"
        );
    } else {
        let exe = args.init_exe.as_deref().map(Path::to_owned).unwrap_or(
            std::env::current_exe()?
                .parent()
                .context("example directory")?
                .parent()
                .context("release directory")?
                .join(if cfg!(windows) { "cloudwind.exe" } else { "cloudwind" }),
        );
        ensure!(exe.is_file(), "init executable missing: {}", exe.display());
        fs::create_dir(&profile)?;
        initialize(&exe, &profile)?;
        generate(&profile, args.items as usize, args.seed)?;
        fs::write(profile.join("stress-profile.txt"), marker)?;
    }
    if args.pregen_thumbs {
        pregen(&profile)?;
    }
    println!("{}", profile.display());
    Ok(())
}

fn initialize(exe: &Path, profile: &Path) -> Result<()> {
    let config = profile.join("config.json");
    let init = Command::new(exe)
        .arg("--config")
        .arg(&config)
        .arg("init")
        .output()?;
    ensure!(
        init.status.success(),
        "cloudwind init: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    let mut json: serde_json::Value = serde_json::from_slice(&fs::read(&config)?)?;
    json["device_name"] = "Slipstream Bench".into();
    json["receive_dir"] = profile.join("receive").to_string_lossy().as_ref().into();
    json["lan_port"] = 49_986.into();
    json["ui_port"] = 49_987.into();
    json["shelf"] = serde_json::json!({
        "hotkey": "Ctrl+Alt+Shift+F11",
        "clipboard_capture": false,
        "hover_open_enabled": false,
        "hot_zone_enabled": false,
        "keep_grain_out_of_all": false,
        "link_preview_opt_in": false,
        "retention": {
            "clipboard_max_items": 6000,
            "clipboard_max_age_secs": 3153600000_u64,
            "clipboard_max_bytes": 100_000_000_000_u64,
            "preview_max_bytes": 2_000_000_000_u64
        }
    });
    fs::write(config, serde_json::to_vec_pretty(&json)?)?;
    Ok(())
}

fn generate(profile: &Path, n: usize, seed: u64) -> Result<()> {
    let media = profile.join("media");
    fs::create_dir(&media)?;
    let store = SqliteStore::open_in_state_dir(&profile.join("state"))?;
    let mut rng = StdRng::seed_from_u64(seed);
    let source = sources()?;
    let categories: Vec<_> = ["Work", "Research", "Design", "Pinned"]
        .iter()
        .enumerate()
        .map(|(i, name)| Category {
            id: CategoryId(name.to_lowercase()),
            name: (*name).into(),
            position: i as u32,
            color: Some(["#3B82F6", "#10B981", "#D946EF", "#F59E0B"][i].into()),
        })
        .collect();
    for category in &categories {
        store.upsert_category(category.clone())?;
    }

    let image_count = n * 2 / 5;
    let mut mix = Vec::with_capacity(n);
    for i in 0..image_count {
        mix.push(Content::Image(if i < image_count / 4 {
            0
        } else if i < image_count * 4 / 5 {
            1
        } else {
            2
        }));
    }
    let mut remaining = n - image_count;
    for (fraction, content) in [
        (28, Content::Code),
        (29, Content::Link),
        (4, Content::Color),
        (3, Content::File),
    ] {
        let count = (n - image_count) * fraction / 100;
        mix.extend(std::iter::repeat_n(content, count));
        remaining -= count;
    }
    let grain = remaining.min(2);
    mix.extend(std::iter::repeat_n(Content::Grain, grain));
    mix.extend(std::iter::repeat_n(Content::Text, remaining - grain));
    mix.shuffle(&mut rng);

    // Keep a high-resolution original at the leading edge for a repeatable preview.
    if let Some(high) = mix.iter().position(|c| matches!(c, Content::Image(2))) {
        mix.swap(0, high);
    }
    let policy = CapturePolicy {
        enabled: true,
        copy_files_up_to_bytes: 0,
        ..Default::default()
    };
    let mut used_excerpts = HashSet::new();
    let mut used_colors = HashSet::new();
    let mut manifest = vec![String::new(); n];
    for (index, content) in mix.into_iter().enumerate().rev() {
        let created_at = EPOCH - index as u64 * 65;
        let mut input = CaptureInput {
            sequence: index as u32 + 1,
            ..Default::default()
        };
        let mut dimensions = (0, 0);
        let mut format_name = "";
        let label = match content {
            Content::Image(tier) => {
                let (path, size, ext, mime) = make_image(&media, index, tier, &mut rng)?;
                dimensions = size;
                format_name = ext;
                input
                    .files
                    .push(CaptureFile::from_disk(path).with_mime(mime));
                "image"
            }
            Content::File => {
                let path = media.join(format!("notes-{index:04}.txt"));
                fs::write(&path, prose(index, &mut rng))?;
                input.files.push(CaptureFile::from_disk(path));
                "file"
            }
            Content::Code => {
                loop {
                    let (ext, lines) = source.choose(&mut rng).unwrap();
                    let start = rng.gen_range(0..lines.len());
                    let count = rng.gen_range(4..=90);
                    let excerpt = lines[start..lines.len().min(start + count)].join("\n");
                    if !excerpt.trim().is_empty() && used_excerpts.insert(excerpt.clone()) {
                        input.text = Some(format!("```{ext}\n{excerpt}\n```"));
                        break;
                    }
                }
                "code"
            }
            Content::Link => {
                let domain = [
                    "github.com",
                    "developer.mozilla.org",
                    "docs.rs",
                    "wikipedia.org",
                    "bbc.com",
                    "www.nasa.gov",
                ]
                .choose(&mut rng)
                .unwrap();
                input.text = Some(format!(
                    "https://{domain}/{}/{index}-{:08x}",
                    TOPICS.choose(&mut rng).unwrap(),
                    rng.r#gen::<u32>()
                ));
                "link"
            }
            Content::Color => {
                loop {
                    let rgb = rng.gen_range(0..=0xffffff);
                    if used_colors.insert(rgb) {
                        input.text = Some(format!("#{rgb:06X}"));
                        break;
                    }
                }
                "color"
            }
            Content::Grain | Content::Text => {
                input.text = Some(prose(index, &mut rng));
                if matches!(content, Content::Grain) {
                    input.grain_dictation_id =
                        Some(format!("3f2b9c1e-1b14-4ccd-8d6f-{index:012x}"));
                    "grain"
                } else {
                    "text"
                }
            }
        };
        let category = (index != 0 && !matches!(content, Content::Grain) && rng.gen_bool(0.27))
            .then(|| categories.choose(&mut rng).unwrap().id.clone());
        let outcome =
            execute_capture_in_category(&store, &store, &input, &policy, created_at, category)?;
        let CaptureOutcome::Stored(rows) = outcome else {
            bail!("capture failed for row {index}: {outcome:?}");
        };
        ensure!(
            rows.len() == 1 && rows[0].inserted,
            "unexpected capture deduplication at row {index}"
        );
        let item = &rows[0].item;
        if rng.gen_bool(0.07) {
            store.set_favorite(&item.id, true)?;
        }
        if matches!(content, Content::Link) && rng.gen_bool(0.35) {
            let favicon = rng.gen_bool(0.4);
            let (w, h) = if favicon { (32, 32) } else { (320, 180) };
            let mut png = std::io::Cursor::new(Vec::new());
            DynamicImage::ImageRgba8(ui_pixels(w, h, rng.r#gen(), favicon))
                .write_to(&mut png, ImageFormat::Png)?;
            let path = store.write_owned_file("link.png", png.get_ref(), true)?;
            store.set_link_meta(
                &item.id,
                Some(LinkMeta {
                    title: Some(format!("{} / {index}", TOPICS.choose(&mut rng).unwrap())),
                    image: Some(path),
                    image_kind: if favicon {
                        LinkImageKind::Favicon
                    } else {
                        LinkImageKind::Preview
                    },
                    fetched_at: created_at,
                    ..Default::default()
                }),
            )?;
        }
        manifest[index] = format!(
            "{index},{label},{},{},{},{}\n",
            dimensions.0,
            dimensions.1,
            format_name,
            item.payload.size()
        );
        if index % 100 == 0 {
            eprintln!("captured {} / {n}", n - index);
        }
    }
    let mut csv = String::from("index,content,width,height,format,bytes\n");
    for row in manifest {
        csv.push_str(&row);
    }
    fs::write(profile.join("library.csv"), csv)?;
    Ok(())
}

const TOPICS: &[&str] = &[
    "design",
    "reference",
    "review",
    "build",
    "notes",
    "release",
    "research",
    "workflow",
];
const WORDS: &[&str] = &[
    "draft", "window", "update", "test", "sample", "signal", "field", "paper", "list", "result",
    "archive", "project", "profile", "frame", "task", "schedule", "link", "check", "compare",
    "ready", "later", "today", "next",
];

fn prose(index: usize, rng: &mut StdRng) -> String {
    let words = match rng.gen_range(0..10) {
        0 => rng.gen_range(500..1800),
        1..=4 => rng.gen_range(3..12),
        _ => rng.gen_range(15..95),
    };
    let script = rng.gen_range(0..12);
    let mut text = format!("{} {index}", TOPICS.choose(rng).unwrap());
    for word in 0..words {
        text.push_str(if word > 0 && word % 72 == 0 {
            ".\n\n"
        } else if word > 0 && word % 12 == 0 {
            ". "
        } else {
            " "
        });
        match script {
            0 => text.push(char::from_u32(rng.gen_range(0x3041..0x3094)).unwrap()),
            1 => text.push(char::from_u32(rng.gen_range(0x0621..0x064a)).unwrap()),
            2 if word % 4 == 0 => {
                text.push(char::from_u32(rng.gen_range(0x1f600..0x1f640)).unwrap())
            }
            _ => text.push_str(WORDS.choose(rng).unwrap()),
        }
    }
    text.push('.');
    text
}

fn sources() -> Result<Vec<(String, Vec<String>)>> {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let tracked = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["ls-files", "-z", "--", "crates", "scripts", "tools"])
        .output()?;
    ensure!(tracked.status.success(), "git ls-files failed");
    let mut paths: Vec<_> = String::from_utf8(tracked.stdout)?
        .split_terminator('\0')
        .map(|p| repo.join(p))
        .collect();
    paths.sort();
    let mut files = Vec::new();
    for path in paths {
        let Some(
            ext @ ("rs" | "slint" | "kt" | "js" | "ts" | "css" | "html" | "py" | "ps1" | "sh"
            | "toml"),
        ) = path.extension().and_then(|s| s.to_str())
        else {
            continue;
        };
        if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= 256_000) {
            continue;
        }
        let body = fs::read_to_string(&path)?;
        let lines: Vec<_> = body.lines().map(str::to_owned).collect();
        if !lines.is_empty() {
            files.push((ext.to_owned(), lines));
        }
    }
    ensure!(
        !files.is_empty(),
        "no tracked repository source files found"
    );
    Ok(files)
}

fn make_image(
    media: &Path,
    index: usize,
    tier: u8,
    rng: &mut StdRng,
) -> Result<(PathBuf, (u32, u32), &'static str, &'static str)> {
    let choices: &[(u32, u32)] = match tier {
        0 => &[(320, 240), (512, 512), (800, 600)],
        1 => &[(1280, 960), (1920, 1080), (2560, 1440)],
        _ => &[(4000, 3000), (6000, 4000), (8000, 6000)],
    };
    let &(w, h) = choices.choose(rng).unwrap();
    let (ext, mime, format) = match (tier, rng.gen_range(0..100)) {
        (0, 0..=2) => ("gif", "image/gif", ImageFormat::Gif),
        (0, 3..=5) => ("webp", "image/webp", ImageFormat::WebP),
        (0, 6..=8) => ("bmp", "image/bmp", ImageFormat::Bmp),
        (0 | 1, 9..=42) => ("png", "image/png", ImageFormat::Png),
        _ => ("jpg", "image/jpeg", ImageFormat::Jpeg),
    };
    let path = media.join(format!("capture-{index:04}.{ext}"));
    let mut writer = BufWriter::new(File::create(&path)?);
    let seed = rng.r#gen();
    if format == ImageFormat::Jpeg {
        let mut encoder = JpegEncoder::new_with_quality(&mut writer, rng.gen_range(80..=93));
        if index != 0 && rng.gen_bool(0.035) {
            // Little-endian TIFF header and one IFD0 SHORT orientation entry.
            use image::ImageEncoder;
            encoder.set_exif_metadata(vec![
                73, 73, 42, 0, 8, 0, 0, 0, 1, 0, 18, 1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0,
            ])?;
        }
        encoder.encode_image(&photo_pixels(w, h, seed))?;
    } else {
        DynamicImage::ImageRgba8(ui_pixels(
            w,
            h,
            seed,
            format == ImageFormat::Png && rng.gen_bool(0.22),
        ))
        .write_to(&mut writer, format)?;
    }
    writer.flush()?;
    Ok((path, (w, h), ext, mime))
}

fn hash(x: u32, y: u32, seed: u32) -> u32 {
    let a = x.wrapping_mul(0x9e3779b1) ^ y.wrapping_mul(0x85ebca77) ^ seed;
    let b = (a ^ (a >> 16)).wrapping_mul(0x7feb352d);
    b ^ (b >> 15)
}

fn photo_pixels(w: u32, h: u32, seed: u32) -> RgbImage {
    let warm = (seed % 45) as i32;
    let ridge: Vec<_> = (0..w)
        .map(|x| {
            let t = x as f32 / w as f32;
            ((0.53 + 0.10 * (t * 15.0 + warm as f32).sin() + 0.036 * (t * 47.0).cos()) * h as f32)
                as u32
        })
        .collect();
    RgbImage::from_fn(w, h, |x, y| {
        let grain = (hash(x, y, seed) % 23) as i32 - 11;
        let cloud = (hash(x / 111, y / 83, seed) % 21) as i32;
        let fine = (hash(x / 7, y / 5, seed) % 30) as i32;
        let fade = (80 * y / h) as i32;
        let base = if y < ridge[x as usize] {
            [
                62 + fade + cloud + warm,
                119 + fade + cloud,
                164 + fade + cloud,
            ]
        } else if (x as i32 - (w / 2) as i32).unsigned_abs() < (y - ridge[x as usize]) / 4 {
            [93 + fine + warm, 84 + fine, 72 + fine]
        } else {
            [36 + fine + warm, 68 + fine + fade / 3, 41 + fine]
        };
        image::Rgb(base.map(|c| (c + grain).clamp(0, 255) as u8))
    })
}

fn ui_pixels(w: u32, h: u32, seed: u32, alpha: bool) -> RgbaImage {
    RgbaImage::from_fn(w, h, |x, y| {
        let sidebar = x < w / 5;
        let header = y < (h / 11).max(3);
        let panel = x % (w / 3).max(1) > w / 32 && y % (h / 4).max(1) > h / 40;
        let cell = hash(x / 8, y / 17, seed) % 16;
        let stroke = panel && y % 17 < 2 && x % 8 < 6 && cell < 12;
        let highlight = (hash(x / 145, y / 88, seed) % 11) < 2;
        let rgb = if header {
            [45, 68, 117]
        } else if stroke {
            [145, 156, 180]
        } else if highlight && panel && !sidebar {
            [45, 100, 150]
        } else if sidebar {
            [33, 39, 54]
        } else if panel {
            [54, 63, 77]
        } else {
            [24, 27, 36]
        };
        image::Rgba([
            rgb[0],
            rgb[1],
            rgb[2],
            if alpha && !header && !panel { 60 } else { 255 },
        ])
    })
}

fn pregen(profile: &Path) -> Result<()> {
    let store = Arc::new(SqliteStore::open_in_state_dir(&profile.join("state"))?);
    let target = Arc::clone(&store);
    let cache = ThumbCache::new(
        store.thumbs_dir(),
        |path, max| Ok(decode_preview_image(path, max)?),
        move |id, path| target.set_thumb(id, Some(path)).is_ok(),
    )?;
    let rows = store.try_list(&Query::All, 5000, 0)?;
    let images: Vec<_> = rows
        .into_iter()
        .filter(|item| item.kind == Kind::Image)
        .collect();
    for item in &images {
        if item.thumb.as_ref().is_some_and(|path| path.is_file()) {
            continue;
        }
        let Payload::File { path, .. } = &item.payload else {
            bail!("image missing file");
        };
        loop {
            match cache.request(item.id.clone(), path.clone(), Kind::Image) {
                RequestStatus::Queued => break,
                RequestStatus::Full => thread::sleep(Duration::from_millis(20)),
                status => bail!("thumbnail request failed: {status:?}"),
            }
        }
    }
    let start = Instant::now();
    loop {
        let missing = store
            .try_list(&Query::All, 5000, 0)?
            .into_iter()
            .filter(|i| i.kind == Kind::Image && !i.thumb.as_ref().is_some_and(|p| p.is_file()))
            .count();
        if missing == 0 {
            break;
        }
        ensure!(
            start.elapsed() < Duration::from_secs(120),
            "{missing} image thumbnails missing"
        );
        thread::sleep(Duration::from_millis(200));
    }
    eprintln!("{} image thumbnails ready", images.len());
    Ok(())
}
