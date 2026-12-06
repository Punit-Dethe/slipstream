//! Preview decoding: the Shell thumbnail stack vs the shelf's own bounded decoder.
//! See docs/perf/G-capture-preview.md.
//!
//! For each fixture and preview side it reports, per decoder: wall time (Shell cold and warm),
//! process memory measured in a fresh child process (peak commit while decoding, private bytes
//! and loaded modules afterwards), and the pixel difference between the two outputs. It writes
//! 1:1 crops of both outputs side by side to `<out>/` for inspection.
//!
//! cargo run --release -p cloudwind-shelf-ui --example preview_decode_compare -- [out dir] [runs] [--card]
//! With --card, run both decoders at the capture thumbnail size in fresh child processes and
//! write one CSV row per trial. Each pair uses a new source path.
//!
//! Fixtures are generated under %TEMP%. Asking the Shell for a thumbnail adds entries to the
//! Windows thumbnail cache, as browsing those files in Explorer would.

#[cfg(not(windows))]
fn main() {
    eprintln!("preview_decode_compare compares against the Windows Shell.");
}

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    compare::run()
}

#[cfg(windows)]
mod compare {
    use std::{
        fs::File,
        io::BufWriter,
        path::{Path, PathBuf},
        process::Command,
        time::Instant,
    };

    use anyhow::{bail, Context, Result};
    use cloudwind_shelf_core::thumbs::{decode_preview_image, Thumbnail, MAX_THUMBNAIL_DIMENSION};
    use image::{
        codecs::{jpeg::JpegEncoder, png::PngEncoder},
        ExtendedColorType, ImageEncoder, Rgb, RgbImage, Rgba,
    };
    use windows_sys::Win32::{
        Foundation::{CloseHandle, INVALID_HANDLE_VALUE},
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD,
                THREADENTRY32,
            },
            ProcessStatus::{
                EnumProcessModules, GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
                PROCESS_MEMORY_COUNTERS_EX2,
            },
            Threading::GetCurrentProcess,
        },
    };

    const SIDES: [u32; 2] = [1200, 2560];

    /// Camera-like content: smooth light, fine periodic detail, hard edges and sensor noise.
    fn photo(width: u32, height: u32) -> RgbImage {
        let mut seed = 0x2545_f491_u32;
        RgbImage::from_fn(width, height, |x, y| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let noise = (seed % 9) as f32 - 4.0;
            let (u, v) = (x as f32 / width as f32, y as f32 / height as f32);
            let fine = ((x as f32 * 0.9).sin() * (y as f32 * 0.7).cos()) * 18.0;
            let block = if (x / 97 + y / 61) % 7 == 0 { 70.0 } else { 0.0 };
            let line = if x % 211 < 2 || y % 157 < 2 { -90.0 } else { 0.0 };
            let channel = |base: f32| (base + fine + block + line + noise).clamp(0.0, 255.0) as u8;
            Rgb([
                channel(60.0 + 170.0 * u),
                channel(40.0 + 150.0 * v),
                channel(200.0 - 140.0 * u * v),
            ])
        })
    }

    struct Fixture {
        name: &'static str,
        path: PathBuf,
    }

    fn write_jpeg(path: &Path, image: &RgbImage, exif: Option<Vec<u8>>, icc: Option<Vec<u8>>) -> Result<()> {
        let mut encoder = JpegEncoder::new_with_quality(BufWriter::new(File::create(path)?), 90);
        if let Some(exif) = exif {
            encoder.set_exif_metadata(exif)?;
        }
        if let Some(icc) = icc {
            encoder.set_icc_profile(icc)?;
        }
        encoder.write_image(image.as_raw(), image.width(), image.height(), ExtendedColorType::Rgb8)?;
        Ok(())
    }

    fn fixtures(dir: &Path) -> Result<Vec<Fixture>> {
        let mut out = Vec::new();
        let mut add = |name: &'static str, file: &str| {
            let path = dir.join(file);
            out.push(Fixture { name, path: path.clone() });
            path
        };
        // TIFF little-endian IFD with one Orientation tag, value 6 (rotate 90° clockwise).
        let exif6 = vec![
            b'I', b'I', 42, 0, 8, 0, 0, 0, 1, 0, 0x12, 1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0,
        ];
        let p3 = moxcms::ColorProfile::new_display_p3().encode().ok();
        let big = photo(6000, 4000);
        write_jpeg(&add("JPEG 24 MP", "photo-6000x4000.jpg"), &big, None, None)?;
        drop(big);
        let phone = photo(4032, 3024);
        write_jpeg(&add("JPEG 12 MP, EXIF 6", "phone-exif6.jpg"), &phone, Some(exif6), None)?;
        write_jpeg(&add("JPEG 12 MP, Display P3", "phone-p3.jpg"), &phone, None, p3)?;
        drop(phone);
        let grey = image::DynamicImage::ImageRgb8(photo(3000, 2000)).into_luma8();
        grey.save(add("JPEG grey 6 MP", "grey.jpg"))?;
        photo(3840, 2160).save(add("PNG 4K RGB", "screen-3840x2160.png"))?;
        let alpha = image::RgbaImage::from_fn(2000, 2000, |x, y| {
            let d = ((x as i32 - 1000).pow(2) + (y as i32 - 1000).pow(2)) as f32;
            let a = (255.0 - d.sqrt() / 4.0).clamp(0.0, 255.0) as u8;
            Rgba([(x / 8) as u8, (y / 8) as u8, 180, a])
        });
        alpha.save(add("PNG 2000² RGBA", "alpha-2000.png"))?;
        let mid = photo(2000, 1500);
        mid.save(add("BMP 2000×1500", "image.bmp"))?;
        mid.save(add("WebP lossless 2000×1500", "image.webp"))?;
        {
            let path = add("GIF 800×600, 2 frames", "anim.gif");
            let mut encoder = image::codecs::gif::GifEncoder::new(File::create(&path)?);
            let frame = image::DynamicImage::ImageRgb8(photo(800, 600)).into_rgba8();
            encoder.encode_frame(image::Frame::new(frame.clone()))?;
            let inverted = image::RgbaImage::from_fn(800, 600, |x, y| {
                let Rgba([r, g, b, a]) = *frame.get_pixel(x, y);
                Rgba([255 - r, 255 - g, 255 - b, a])
            });
            encoder.encode_frame(image::Frame::new(inverted))?;
        }
        Ok(out)
    }

    fn shell(path: &Path, side: u32) -> Result<Thumbnail> {
        let image = cloudwind_platform::shell_thumbnail(path, side)?;
        Thumbnail::from_raw(image.width, image.height, image.rgba).context("shell raster size")
    }

    fn ours(path: &Path, side: u32) -> Result<Thumbnail> {
        Ok(decode_preview_image(path, side)?)
    }

    struct Memory {
        private: f64,
        private_ws: f64,
        ws: f64,
        peak: f64,
        peak_ws: f64,
        modules: usize,
        threads: usize,
    }

    fn memory() -> Result<Memory> {
        let mib = |b: usize| b as f64 / 1_048_576.0;
        // SAFETY: plain out-parameters sized for the structs, on the current process.
        unsafe {
            let mut counters: PROCESS_MEMORY_COUNTERS_EX2 = std::mem::zeroed();
            counters.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32;
            if GetProcessMemoryInfo(
                GetCurrentProcess(),
                &mut counters as *mut _ as *mut PROCESS_MEMORY_COUNTERS,
                counters.cb,
            ) == 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            let mut needed = 0;
            if EnumProcessModules(GetCurrentProcess(), std::ptr::null_mut(), 0, &mut needed) == 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return Err(std::io::Error::last_os_error().into());
            }
            let mut entry: THREADENTRY32 = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
            let mut threads = 0;
            let mut ok = Thread32First(snapshot, &mut entry);
            while ok != 0 {
                threads += usize::from(entry.th32OwnerProcessID == std::process::id());
                ok = Thread32Next(snapshot, &mut entry);
            }
            CloseHandle(snapshot);
            Ok(Memory {
                private: mib(counters.PrivateUsage),
                private_ws: mib(counters.PrivateWorkingSetSize),
                ws: mib(counters.WorkingSetSize),
                peak: mib(counters.PeakPagefileUsage),
                peak_ws: mib(counters.PeakWorkingSetSize),
                modules: needed as usize / std::mem::size_of::<usize>(),
                threads,
            })
        }
    }

    /// Child mode: one decode in a fresh process. Measures time, peak commit, and memory,
    /// loaded modules and thread count after dropping the result.
    fn child(decoder: &str, path: &Path, side: u32) -> Result<()> {
        let before = memory()?;
        let started = Instant::now();
        let pixels = match decoder {
            "shell" => shell(path, side)?,
            _ => ours(path, side)?,
        };
        let elapsed = started.elapsed().as_secs_f64() * 1e3;
        std::hint::black_box(&pixels);
        drop(pixels);
        let after = memory()?;
        let modules = after.modules as i64 - before.modules as i64;
        let threads = after.threads as i64 - before.threads as i64;
        println!(
            "{:.3} {:.3} {:.3} {modules} {elapsed:.3} {threads} {:.3} {:.3} {:.3}",
            before.private,
            after.peak - before.private,
            after.private,
            after.private_ws - before.private_ws,
            after.ws - before.ws,
            after.peak_ws - before.peak_ws,
        );
        Ok(())
    }

    fn isolated(decoder: &str, path: &Path, side: u32) -> Result<[f64; 9]> {
        let output = Command::new(std::env::current_exe()?)
            .args(["--child", decoder, &path.to_string_lossy(), &side.to_string()])
            .output()?;
        if !output.status.success() {
            bail!("{decoder} child failed: {}", String::from_utf8_lossy(&output.stderr));
        }
        let text = String::from_utf8(output.stdout)?;
        let values: Vec<f64> = text.split_whitespace().map(|v| v.parse()).collect::<Result<_, _>>()?;
        values
            .try_into()
            .map_err(|_| anyhow::anyhow!("unexpected child output: {text}"))
    }

    fn median(mut values: Vec<f64>) -> f64 {
        values.sort_by(f64::total_cmp);
        values[values.len() / 2]
    }

    /// Mean and 99th percentile absolute difference over RGB, alpha-weighted, on the overlap.
    fn difference(a: &Thumbnail, b: &Thumbnail) -> (f64, u8, u8) {
        let (w, h) = (a.width().min(b.width()), a.height().min(b.height()));
        let mut histogram = [0u64; 256];
        let mut sum = 0u64;
        for y in 0..h {
            for x in 0..w {
                let (p, q) = (a.get_pixel(x, y).0, b.get_pixel(x, y).0);
                for c in 0..4 {
                    // Compare premultiplied colour so invisible pixels don't count.
                    let (pa, qa) = (u32::from(p[3]), u32::from(q[3]));
                    let (pc, qc) = if c == 3 {
                        (pa, qa)
                    } else {
                        (u32::from(p[c]) * pa / 255, u32::from(q[c]) * qa / 255)
                    };
                    let d = pc.abs_diff(qc) as usize;
                    histogram[d] += 1;
                    sum += d as u64;
                }
            }
        }
        let total: u64 = histogram.iter().sum();
        let mut seen = 0;
        let p99 = histogram
            .iter()
            .position(|&n| {
                seen += n;
                seen * 100 >= total * 99
            })
            .unwrap_or(0) as u8;
        let max = histogram.iter().rposition(|&n| n > 0).unwrap_or(0) as u8;
        (sum as f64 / total as f64, p99, max)
    }

    /// The centre 480×320 of each output at 1:1, Shell on the left.
    fn save_crops(a: &Thumbnail, b: &Thumbnail, path: &Path) -> Result<()> {
        let (cw, ch) = (480.min(a.width()).min(b.width()), 320.min(a.height()).min(b.height()));
        let mut out = image::RgbaImage::from_pixel(cw * 2 + 8, ch, Rgba([255, 0, 255, 255]));
        for (i, img) in [a, b].into_iter().enumerate() {
            let (x0, y0) = ((img.width() - cw) / 2, (img.height() - ch) / 2);
            for y in 0..ch {
                for x in 0..cw {
                    out.put_pixel(i as u32 * (cw + 8) + x, y, *img.get_pixel(x0 + x, y0 + y));
                }
            }
        }
        let file = BufWriter::new(File::create(path)?);
        PngEncoder::new(file).write_image(out.as_raw(), out.width(), out.height(), ExtendedColorType::Rgba8)?;
        Ok(())
    }

    fn compare_cards(fixtures: &[Fixture], scratch: &Path, out: &Path, runs: usize) -> Result<()> {
        let side = MAX_THUMBNAIL_DIMENSION;
        let mut csv = String::from(
            "fixture,run,decoder,ms,retained_commit_mib,peak_commit_above_start_mib,dlls,threads,private_ws_delta_mib,ws_delta_mib,peak_ws_delta_mib\n",
        );
        for fixture in fixtures {
            let stem = fixture.path.file_stem().context("fixture stem")?.to_string_lossy();
            let ext = fixture.path.extension().context("fixture extension")?.to_string_lossy();
            let name = format!("{stem}.{ext}");
            for run in 0..runs {
                // Each path is new to the Windows thumbnail cache. Both decoders get warm file data.
                let path = scratch.join(format!("{stem}-{run}.{ext}"));
                std::fs::copy(&fixture.path, &path)?;
                let order = if run % 2 == 0 { ["shell", "ours"] } else { ["ours", "shell"] };
                for decoder in order {
                    let [before, peak, after, dlls, ms, threads, private_ws, ws, peak_ws] =
                        isolated(decoder, &path, side)?;
                    use std::fmt::Write;
                    writeln!(csv, "{name},{run},{decoder},{ms:.3},{:.3},{peak:.3},{dlls},{threads},{private_ws:.3},{ws:.3},{peak_ws:.3}", after - before)?;
                }
            }
            let shell = shell(&fixture.path, side)?;
            let ours = ours(&fixture.path, side)?;
            let (mean, p99, max) = difference(&shell, &ours);
            println!(
                "{name}: {}×{} / {}×{}; absolute premultiplied channel difference mean {mean:.2}, p99 {p99}, max {max}",
                shell.width(), shell.height(), ours.width(), ours.height()
            );
            save_crops(&shell, &ours, &out.join(format!("{name}-{side}.png")))?;
        }
        std::fs::write(out.join("card-decode.csv"), csv)?;
        Ok(())
    }

    pub fn run() -> Result<()> {
        let args: Vec<String> = std::env::args().collect();
        if args.get(1).map(String::as_str) == Some("--child") {
            return child(&args[2], Path::new(&args[3]), args[4].parse()?);
        }
        let out = PathBuf::from(args.get(1).cloned().unwrap_or_else(|| {
            std::env::temp_dir().join("slipstream-preview-compare").to_string_lossy().into_owned()
        }));
        let runs: usize = args.get(2).map(|r| r.parse()).transpose()?.unwrap_or(7);
        std::fs::create_dir_all(&out)?;
        let scratch = tempfile::tempdir()?;
        let fixtures = fixtures(scratch.path())?;
        if args.get(3).is_some_and(|arg| arg == "--card") {
            return compare_cards(&fixtures, scratch.path(), &out, runs);
        }
        println!("| Fixture | Side | Shell ms first / warm | Ours ms first / warm | Shell peak commit, after, modules | Ours peak commit, after, modules | Dims Shell / ours | Diff mean / p99 / max |");
        println!("|---|---:|---:|---:|---:|---:|---|---:|");
        for fixture in &fixtures {
            for side in SIDES {
                // "First" is a fresh process (COM, codecs and the Shell's cache lookup included).
                let shell_mem = isolated("shell", &fixture.path, side)?;
                let ours_mem = isolated("ours", &fixture.path, side)?;
                let shell_px = shell(&fixture.path, side)?;
                let mut shell_ms = Vec::new();
                let mut ours_ms = Vec::new();
                let mut ours_px = None;
                for _ in 0..runs {
                    let started = Instant::now();
                    std::hint::black_box(shell(&fixture.path, side)?);
                    shell_ms.push(started.elapsed().as_secs_f64() * 1e3);
                    let started = Instant::now();
                    ours_px = Some(ours(&fixture.path, side)?);
                    ours_ms.push(started.elapsed().as_secs_f64() * 1e3);
                }
                let ours_px = ours_px.unwrap();
                let (mean, p99, max) = difference(&shell_px, &ours_px);
                let stem = fixture.path.file_stem().unwrap().to_string_lossy().into_owned();
                save_crops(&shell_px, &ours_px, &out.join(format!("{stem}-{side}.png")))?;
                println!(
                    "| {} | {side} | {:.1} / {:.1} | {:.1} / {:.1} | +{:.1} MiB, {:+.2} MiB, +{} | +{:.1} MiB, {:+.2} MiB, +{} | {}×{} / {}×{} | {mean:.2} / {p99} / {max} |",
                    fixture.name,
                    shell_mem[4],
                    median(shell_ms),
                    ours_mem[4],
                    median(ours_ms),
                    shell_mem[1],
                    shell_mem[2] - shell_mem[0],
                    shell_mem[3],
                    ours_mem[1],
                    ours_mem[2] - ours_mem[0],
                    ours_mem[3],
                    shell_px.width(),
                    shell_px.height(),
                    ours_px.width(),
                    ours_px.height(),
                );
            }
        }
        println!("\nCrops (Shell left, ours right): {}", out.display());
        Ok(())
    }
}
