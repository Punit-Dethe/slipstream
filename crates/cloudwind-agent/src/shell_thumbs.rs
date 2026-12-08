//! Background Shell thumbnails in a short-lived helper process (Windows).
//!
//! The background thumbnailer asks the Windows Shell (`IShellItemImageFactory`) for file items
//! that the bounded image decoder can't read: PDFs, documents, audio, images that need a system
//! codec. In-process, the first such call loads ~15 Shell/COM/imaging DLLs (`Windows.Storage`,
//! `thumbcache`, `WindowsCodecs`, `PROPSYS`, `urlmon`…), two threads and their heap state for the
//! life of the agent: +3.5 MiB commit always and +1.8–1.9 MiB private working set whenever the
//! shelf is open (docs/perf/Q-shelf-memory-attribution.md). The helper is this same executable
//! started with [`HELPER_ARG`]; it serves requests over stdin/stdout and exits after
//! [`HELPER_IDLE`] without one, so a backfill burst pays one process start, not one per file.
//!
//! Protocol, native-endian (same executable on both ends):
//! request `u32 max, u32 units, [u16; units] path`; response `u32 ok (0/1), u32 width,
//! u32 height, [u8; width * height * 4] rgba` (width and height 0 when `ok` is 0).

use std::path::Path;

/// First argument that turns this executable into the Shell thumbnail helper.
pub const HELPER_ARG: &str = "--shell-thumbnail-helper";

/// The helper exits after this long without a request.
#[cfg(windows)]
const HELPER_IDLE: std::time::Duration = std::time::Duration::from_secs(3);

/// Largest side the helper may answer with (the in-process path bounds the bitmap the same way).
#[cfg(windows)]
const MAX_SIDE: u32 = 4_096;

#[cfg(windows)]
static HELPER_CAPABLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// If this process was started as the Shell thumbnail helper, serve requests and exit. Call first
/// thing in `main` of every agent binary; it also marks the executable as able to host the helper
/// (test and example binaries never are, so they keep the in-process path).
pub fn run_helper_if_requested() {
    #[cfg(windows)]
    {
        if std::env::args_os()
            .nth(1)
            .is_some_and(|arg| arg == HELPER_ARG)
        {
            imp::serve();
            std::process::exit(0);
        }
        HELPER_CAPABLE.store(true, std::sync::atomic::Ordering::Release);
    }
}

/// Shell thumbnails for the background thumbnailer: through the helper process when this
/// executable can host it, else in-process. Owned by the one thumbnail worker thread.
#[derive(Default)]
#[cfg_attr(not(windows), allow(dead_code))] // Linux/macOS decode in-process.
pub(crate) struct ShellThumbnailer {
    #[cfg(windows)]
    helper: Option<imp::Helper>,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl ShellThumbnailer {
    pub(crate) fn thumbnail(
        &mut self,
        path: &Path,
        max: u32,
    ) -> anyhow::Result<cloudwind_platform::Image> {
        #[cfg(windows)]
        if HELPER_CAPABLE.load(std::sync::atomic::Ordering::Acquire) {
            return imp::thumbnail(&mut self.helper, path, max);
        }
        Ok(cloudwind_platform::shell_thumbnail(path, max)?)
    }
}

#[cfg(windows)]
mod imp {
    use std::{
        io::{BufReader, BufWriter, Read, Write},
        os::windows::{ffi::OsStrExt, process::CommandExt},
        path::{Path, PathBuf},
        process::{Child, ChildStdin, ChildStdout, Command, Stdio},
        sync::{
            atomic::{AtomicU64, Ordering},
            Arc,
        },
        time::Instant,
    };

    use anyhow::{bail, Context, Result};
    use cloudwind_platform::Image;

    use super::{HELPER_ARG, HELPER_IDLE, MAX_SIDE};

    pub(super) struct Helper {
        child: Child,
        stdin: BufWriter<ChildStdin>,
        stdout: BufReader<ChildStdout>,
    }

    impl Drop for Helper {
        fn drop(&mut self) {
            // Closing stdin ends the helper's loop; reap it so no handle or zombie is left.
            let _ = self.stdin.flush();
            if self.child.try_wait().ok().flatten().is_none() {
                let _ = self.child.kill();
            }
            let _ = self.child.wait();
        }
    }

    fn spawn() -> Result<Helper> {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut child = Command::new(std::env::current_exe()?)
            .arg(HELPER_ARG)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .context("starting the thumbnail helper")?;
        let stdin = BufWriter::new(child.stdin.take().context("helper stdin")?);
        let stdout = BufReader::new(child.stdout.take().context("helper stdout")?);
        Ok(Helper {
            child,
            stdin,
            stdout,
        })
    }

    fn request(helper: &mut Helper, path: &Path, max: u32) -> std::io::Result<Option<Image>> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        let mut out = Vec::with_capacity(8 + wide.len() * 2);
        out.extend_from_slice(&max.to_ne_bytes());
        out.extend_from_slice(&(wide.len() as u32).to_ne_bytes());
        for unit in wide {
            out.extend_from_slice(&unit.to_ne_bytes());
        }
        helper.stdin.write_all(&out)?;
        helper.stdin.flush()?;
        let mut head = [0u8; 12];
        helper.stdout.read_exact(&mut head)?;
        let word = |i: usize| u32::from_ne_bytes(head[i * 4..i * 4 + 4].try_into().unwrap());
        let (ok, width, height) = (word(0), word(1), word(2));
        if ok == 0 {
            return Ok(None);
        }
        if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
            return Err(std::io::Error::other(
                "thumbnail helper sent an invalid size",
            ));
        }
        let mut rgba = vec![0; width as usize * height as usize * 4];
        helper.stdout.read_exact(&mut rgba)?;
        Ok(Some(Image {
            width,
            height,
            rgba,
        }))
    }

    pub(super) fn thumbnail(slot: &mut Option<Helper>, path: &Path, max: u32) -> Result<Image> {
        // A helper that idled out (or died) fails the write or read: start a fresh one, once.
        for attempt in 0..2 {
            if slot.is_none() {
                *slot = Some(spawn()?);
            }
            let helper = slot.as_mut().expect("helper just started");
            match request(helper, path, max) {
                Ok(Some(image)) => return Ok(image),
                Ok(None) => bail!("no Shell thumbnail for this file"),
                Err(error) => {
                    *slot = None;
                    if attempt == 1 {
                        return Err(error).context("thumbnail helper");
                    }
                }
            }
        }
        unreachable!("the loop returns on its second attempt")
    }

    /// Helper side: one request at a time until stdin closes or [`HELPER_IDLE`] passes.
    pub(super) fn serve() {
        let started = Instant::now();
        let last = Arc::new(AtomicU64::new(0));
        {
            let last = Arc::clone(&last);
            let _ = std::thread::Builder::new()
                .name("idle-exit".into())
                .stack_size(64 * 1024)
                .spawn(move || loop {
                    std::thread::sleep(HELPER_IDLE / 4);
                    // `last` is far in the future while a request is being served: idle 0.
                    let idle = (started.elapsed().as_millis() as u64)
                        .saturating_sub(last.load(Ordering::Acquire));
                    if idle >= HELPER_IDLE.as_millis() as u64 {
                        std::process::exit(0);
                    }
                });
        }
        let mut stdin = BufReader::new(std::io::stdin().lock());
        let mut stdout = BufWriter::new(std::io::stdout().lock());
        loop {
            let mut head = [0u8; 8];
            if stdin.read_exact(&mut head).is_err() {
                return;
            }
            let max = u32::from_ne_bytes(head[..4].try_into().unwrap());
            let units = u32::from_ne_bytes(head[4..].try_into().unwrap()) as usize;
            if units > 32 * 1024 {
                return;
            }
            let mut raw = vec![0u8; units * 2];
            if stdin.read_exact(&mut raw).is_err() {
                return;
            }
            // Busy from here: the idle timer must not end a slow Shell extraction.
            last.store(u64::MAX / 2, Ordering::Release);
            let wide: Vec<u16> = raw
                .chunks_exact(2)
                .map(|b| u16::from_ne_bytes([b[0], b[1]]))
                .collect();
            let path = PathBuf::from(
                <std::ffi::OsString as std::os::windows::ffi::OsStringExt>::from_wide(&wide),
            );
            let image = cloudwind_platform::shell_thumbnail(&path, max.clamp(1, super::MAX_SIDE))
                .ok()
                .filter(|image| {
                    image.width > 0
                        && image.height > 0
                        && image.width <= super::MAX_SIDE
                        && image.height <= super::MAX_SIDE
                        && image.rgba.len() == image.width as usize * image.height as usize * 4
                });
            let written = match &image {
                Some(image) => stdout
                    .write_all(&1u32.to_ne_bytes())
                    .and_then(|()| stdout.write_all(&image.width.to_ne_bytes()))
                    .and_then(|()| stdout.write_all(&image.height.to_ne_bytes()))
                    .and_then(|()| stdout.write_all(&image.rgba)),
                None => stdout.write_all(&[0u8; 12]),
            };
            if written.and_then(|()| stdout.flush()).is_err() {
                return;
            }
            last.store(started.elapsed().as_millis() as u64, Ordering::Release);
        }
    }
}
