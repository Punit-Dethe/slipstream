//! Pictures of files that our own decoder cannot read (videos, PDFs, documents): what the file
//! manager has made already, else the thumbnail program the desktop has installed for the type.
//! Both follow the freedesktop thumbnail standard, so they are the pictures the file manager
//! shows.

use std::{
    ffi::{OsStr, OsString},
    fmt::Write as _,
    io::{BufRead, BufReader, Read},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant, UNIX_EPOCH},
};

use crate::{Image, MediaInfo, Result};

/// A thumbnail program that takes longer is stopped.
const TIME_LIMIT: Duration = Duration::from_secs(10);

pub(crate) fn shell_thumbnail(path: &Path, max: u32) -> Result<Image> {
    let own = match cloudwind_shelf_core::thumbs::decode_thumbnail(path, max) {
        Ok(image) => return Ok(image.into()),
        Err(own) => own,
    };
    // Thumbnail programs are told the address of the file, so it has to be a whole one.
    let path = std::path::absolute(path)?;
    let picture = |file: &Path| cloudwind_shelf_core::thumbs::decode_thumbnail(file, max);
    if let Some(image) = made_already(&path, max).and_then(|file| picture(&file).ok()) {
        return Ok(image.into());
    }
    if let Some(folder) = run_program(&path, max) {
        return Ok(picture(&folder.path().join(OUTPUT))?.into());
    }
    Err(own.into())
}

pub(crate) fn media_info(path: &Path) -> Option<MediaInfo> {
    super::media_facts::read(&mut BufReader::new(std::fs::File::open(path).ok()?))
}

/// The address of a file as GLib writes it: the names in the cache are made from it.
fn address(path: &Path) -> String {
    let mut uri = String::from("file://");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"!$&'()*+,-./:=@_~".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    uri
}

/// The picture in `~/.cache/thumbnails`, if it was made from the file as it is now.
fn made_already(path: &Path, max: u32) -> Option<PathBuf> {
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".cache")))?
        .join("thumbnails");
    let changed = std::fs::metadata(path).ok()?.modified().ok()?;
    let changed = changed.duration_since(UNIX_EPOCH).ok()?.as_secs().to_string();
    let name = md5(address(path).as_bytes()).iter().fold(String::new(), |mut name, byte| {
        let _ = write!(name, "{byte:02x}");
        name
    }) + ".png";
    [(128, "normal"), (256, "large"), (512, "x-large"), (1024, "xx-large")]
        .into_iter()
        // Never one that would be blown up to twice its size or more.
        .filter(|(side, _)| side * 2 > max)
        .map(|(_, folder)| cache.join(folder).join(&name))
        .find(|file| modified_note(file).as_deref() == Some(changed.as_str()))
}

/// `Thumb::MTime` in the head of a PNG.
fn modified_note(file: &Path) -> Option<String> {
    let mut head = Vec::new();
    std::fs::File::open(file).ok()?.take(16 * 1024).read_to_end(&mut head).ok()?;
    let mut rest = head.strip_prefix(b"\x89PNG\r\n\x1a\n")?;
    while rest.len() >= 12 {
        let size = u32::from_be_bytes(rest[..4].try_into().ok()?) as usize;
        let body = rest.get(8..8usize.checked_add(size)?)?;
        if &rest[4..8] == b"tEXt" {
            if let Some(value) = body.strip_prefix(b"Thumb::MTime\0") {
                return String::from_utf8(value.to_vec()).ok();
            }
        }
        rest = rest.get(size + 12..)?;
    }
    None
}

const OUTPUT: &str = "picture.png";

/// One program at a time, whoever asks.
static RUNNING: Mutex<()> = Mutex::new(());

fn run_program(path: &Path, max: u32) -> Option<tempfile::TempDir> {
    let exec = program_for(&mime_types(path))?;
    let _one = RUNNING.lock().unwrap_or_else(|poison| poison.into_inner());
    let folder = tempfile::Builder::new().prefix("slipstream-thumbnail").tempdir().ok()?;
    let output = folder.path().join(OUTPUT);
    let words = command_words(&exec, path, &output, max)?;
    let mut command = if sandbox_works() {
        // The program reads a file that may come from anywhere: it can see everything, but write
        // only its picture, and not reach the network. The file manager does the same.
        let mut command = Command::new("bwrap");
        command.args(SANDBOX).arg("--bind").arg(folder.path()).arg(folder.path());
        command.arg("--setenv").arg("HOME").arg(folder.path()).arg("--").args(&words);
        command
    } else {
        let mut command = Command::new(&words[0]);
        command.args(&words[1..]);
        command
    };
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let end = Instant::now() + TIME_LIMIT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    (status?.success() && output.is_file()).then_some(folder)
}

const SANDBOX: [&str; 8] = [
    "--ro-bind",
    "/",
    "/",
    "--dev",
    "/dev",
    "--unshare-all",
    "--die-with-parent",
    "--new-session",
];

fn sandbox_works() -> bool {
    static WORKS: OnceLock<bool> = OnceLock::new();
    *WORKS.get_or_init(|| {
        Command::new("bwrap")
            .args(SANDBOX)
            .args(["--", "true"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    })
}

/// The `Exec` line of an installed thumbnail program for one of `types`.
fn program_for(types: &[String]) -> Option<String> {
    data_folders()
        .iter()
        .filter_map(|data| std::fs::read_dir(data.join("thumbnailers")).ok())
        .flatten()
        .flatten()
        .filter(|entry| entry.path().extension() == Some(OsStr::new("thumbnailer")))
        .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
        .find_map(|entry| {
            let value = |key: &str| {
                entry
                    .lines()
                    .find_map(|line| line.strip_prefix(key)?.trim_start().strip_prefix('='))
                    .map(str::trim)
            };
            value("MimeType")?
                .split(';')
                .any(|known| types.iter().any(|wanted| wanted == known))
                .then(|| value("Exec").map(str::to_owned))
                .flatten()
        })
}

/// The type of a file by the end of its name, with the other names of that type.
fn mime_types(path: &Path) -> Vec<String> {
    let Some(name) = path.file_name() else { return Vec::new() };
    let name = name.to_string_lossy().to_lowercase();
    let mut best: Option<(usize, String)> = None;
    for data in data_folders() {
        // Lines of `weight:type:*.ending`, the most certain first.
        for_lines(&data.join("mime/globs2"), |line| {
            let mut parts = line.splitn(3, ':').skip(1);
            if let (Some(mime), Some(glob)) = (parts.next(), parts.next()) {
                let ending = glob.split(':').next().and_then(|glob| glob.strip_prefix('*'));
                if let Some(ending) = ending.filter(|ending| ending.starts_with('.')) {
                    let longer = best.as_ref().is_none_or(|(length, _)| ending.len() > *length);
                    if longer && name.ends_with(ending) {
                        best = Some((ending.len(), mime.to_owned()));
                    }
                }
            }
        });
    }
    let Some((_, mime)) = best else { return Vec::new() };
    let mut types = vec![mime];
    for data in data_folders() {
        for_lines(&data.join("mime/aliases"), |line| {
            if let Some((alias, real)) = line.split_once(' ') {
                if real == types[0] {
                    types.push(alias.to_owned());
                }
            }
        });
    }
    types
}

fn for_lines(file: &Path, mut take: impl FnMut(&str)) {
    let Ok(file) = std::fs::File::open(file) else { return };
    let mut file = BufReader::new(file);
    let mut line = String::new();
    while file.read_line(&mut line).is_ok_and(|read| read > 0) {
        take(line.trim_end());
        line.clear();
    }
}

fn data_folders() -> Vec<PathBuf> {
    let home = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).or_else(|| {
        Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/share"))
    });
    let shared = std::env::var_os("XDG_DATA_DIRS").filter(|dirs| !dirs.is_empty());
    let shared = shared.unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    home.into_iter().chain(std::env::split_paths(&shared)).collect()
}

/// The words of an `Exec` line with the file, the picture and the size filled in.
fn command_words(exec: &str, path: &Path, output: &Path, max: u32) -> Option<Vec<OsString>> {
    let words: Vec<OsString> = exec
        .split_whitespace()
        .map(|word| match word.trim_matches('"') {
            "%u" => address(path).into(),
            "%i" => path.into(),
            "%o" => output.into(),
            "%s" => max.clamp(128, 1024).to_string().into(),
            other => other.replace("%%", "%").into(),
        })
        .collect();
    (!words.is_empty()).then_some(words)
}

/// RFC 1321. Only for the names in the thumbnail cache.
fn md5(data: &[u8]) -> [u8; 16] {
    const TURNS: [[u32; 4]; 4] = [[7, 12, 17, 22], [5, 9, 14, 20], [4, 11, 16, 23], [6, 10, 15, 21]];
    let mut state = [0x6745_2301u32, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
    let mut message = data.to_vec();
    message.push(0x80);
    message.resize(message.len().next_multiple_of(64), 0);
    if data.len() % 64 >= 56 {
        message.resize(message.len() + 64, 0);
    }
    let at = message.len() - 8;
    message[at..].copy_from_slice(&(data.len() as u64 * 8).to_le_bytes());
    for block in message.chunks_exact(64) {
        let word = |i: usize| u32::from_le_bytes(block[i * 4..i * 4 + 4].try_into().expect("4 bytes"));
        let [mut a, mut b, mut c, mut d] = state;
        for i in 0..64 {
            let (mixed, from) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let constant = (((i + 1) as f64).sin().abs() * 4_294_967_296.0) as u32;
            let sum = a.wrapping_add(mixed).wrapping_add(constant).wrapping_add(word(from));
            (a, d, c) = (d, c, b);
            b = b.wrapping_add(sum.rotate_left(TURNS[i / 16][i % 4]));
        }
        for (total, part) in state.iter_mut().zip([a, b, c, d]) {
            *total = total.wrapping_add(part);
        }
    }
    let mut out = [0; 16];
    for (bytes, part) in out.chunks_exact_mut(4).zip(state) {
        bytes.copy_from_slice(&part.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_names_follow_the_standard() {
        let hex = |data: &[u8]| md5(data).iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(hex(&[b'a'; 56]), "3b0c8ac703f828b04c6c197006d17218");
        assert_eq!(hex(&[b'a'; 64]), "014842d480b571495a4a0363793f7367");
        // The example of the thumbnail standard.
        assert_eq!(
            hex(address(Path::new("/home/jens/photos/me.png")).as_bytes()),
            "c6ee772d9e49320e97ec29a7eb5b1697"
        );
        assert_eq!(address(Path::new("/a b/ü(1)#.pdf")), "file:///a%20b/%C3%BC(1)%23.pdf");
    }

    #[test]
    fn a_program_line_gets_the_file_the_picture_and_the_size() {
        let words = command_words("tool -s %s %u %o", Path::new("/x y.mp4"), Path::new("/o.png"), 4000);
        assert_eq!(words.unwrap(), ["tool", "-s", "1024", "file:///x%20y.mp4", "/o.png"]);
    }
}
