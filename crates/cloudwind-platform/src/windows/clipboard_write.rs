use std::{os::windows::ffi::OsStrExt, path::PathBuf, thread, time::Duration};

use windows::{
    core::w,
    Win32::{
        Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND},
        System::{
            DataExchange::{
                CloseClipboard, EmptyClipboard, GetClipboardSequenceNumber, OpenClipboard, RegisterClipboardFormatW,
                SetClipboardData,
            },
            Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT},
            Ole::{CF_DIBV5, CF_HDROP, CF_UNICODETEXT, DROPEFFECT_COPY},
        },
        UI::{
            Shell::DROPFILES,
            WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
            },
        },
    },
};

use super::clipboard::SELF_WRITE_MARKER;
use super::ole::{last_error, os_error};
use crate::{PlatformError, Result};

pub(crate) fn set_clipboard_text(text: &str) -> Result<()> {
    write_formats([(CF_UNICODETEXT.0.into(), text_bytes(text)?)])
}

pub(crate) fn write_rich_text(
    plain: &str,
    html: Option<&[u8]>,
    rtf: Option<&[u8]>,
) -> Result<()> {
    let mut formats = vec![(CF_UNICODETEXT.0.into(), text_bytes(plain)?)];
    add_rich_formats(&mut formats, html, rtf)?;
    write_formats(formats)
}

fn add_rich_formats(formats: &mut Vec<(u32, Vec<u8>)>, html: Option<&[u8]>, rtf: Option<&[u8]>) -> Result<()> {
    if let Some(html) = html.filter(|b| !b.is_empty()) {
        let cf_html = unsafe { RegisterClipboardFormatW(w!("HTML Format")) };
        if cf_html == 0 {
            return Err(last_error("RegisterClipboardFormatW"));
        }
        formats.push((cf_html, crate::rich_text::format_cf_html(html)));
    }
    if let Some(rtf) = rtf.filter(|b| !b.is_empty()) {
        let cf_rtf = unsafe { RegisterClipboardFormatW(w!("Rich Text Format")) };
        if cf_rtf == 0 {
            return Err(last_error("RegisterClipboardFormatW"));
        }
        formats.push((cf_rtf, crate::rich_text::format_cf_rtf(rtf)));
    }
    Ok(())
}

/// Write protected contents with Windows privacy/exclusion formats
/// (`ExcludeClipboardContentFromMonitorProcessing`, `CanIncludeInClipboardHistory = 0`,
/// `CanUploadToCloudClipboard = 0`) plus Slipstream's own self-write marker.
pub(crate) fn set_clipboard_secret_mixed(text: Option<&str>, paths: &[PathBuf]) -> Result<()> {
    write_transient(mixed_formats(text, paths)?)
}

pub(crate) fn set_clipboard_files(paths: &[PathBuf]) -> Result<()> {
    if paths.is_empty() {
        return Err(PlatformError::InvalidArgument(
            "clipboard file list is empty".into(),
        ));
    }
    set_clipboard_mixed(None, paths)
}

/// Text (`CF_UNICODETEXT`), a file list (`CF_HDROP`), or both in a single clipboard write.
pub(crate) fn set_clipboard_mixed(text: Option<&str>, paths: &[PathBuf]) -> Result<()> {
    write_formats(mixed_formats(text, paths)?)
}

fn mixed_formats(text: Option<&str>, paths: &[PathBuf]) -> Result<Vec<(u32, Vec<u8>)>> {
    let mut formats = Vec::with_capacity(3);
    if !paths.is_empty() {
        let effect = unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) };
        if effect == 0 {
            return Err(last_error("RegisterClipboardFormatW"));
        }
        formats.push((CF_HDROP.0.into(), file_list(paths)?));
        formats.push((effect, DROPEFFECT_COPY.0.to_le_bytes().to_vec()));
    }
    if let Some(text) = text {
        formats.push((CF_UNICODETEXT.0.into(), text_bytes(text)?));
    }
    if formats.is_empty() {
        return Err(PlatformError::InvalidArgument("nothing to copy".into()));
    }
    Ok(formats)
}

fn text_bytes(text: &str) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    append_wide(&mut bytes, text.encode_utf16())?;
    Ok(bytes)
}

fn file_list(paths: &[PathBuf]) -> Result<Vec<u8>> {
    if paths.is_empty() {
        return Err(PlatformError::InvalidArgument(
            "clipboard file list is empty".into(),
        ));
    }
    // DROPFILES contains five DWORDs. The file list starts at pFiles, with fWide set.
    let header_size = size_of::<DROPFILES>();
    let mut bytes = vec![0; header_size];
    bytes[..4].copy_from_slice(&(header_size as u32).to_le_bytes());
    bytes[16] = 1;
    for path in paths {
        let absolute = std::path::absolute(path)?;
        append_wide(&mut bytes, absolute.as_os_str().encode_wide())?;
    }
    bytes.extend([0, 0]);
    Ok(bytes)
}

fn append_wide(bytes: &mut Vec<u8>, wide: impl Iterator<Item = u16>) -> Result<()> {
    for unit in wide {
        if unit == 0 {
            return Err(PlatformError::InvalidArgument(
                "clipboard content contains a NUL".into(),
            ));
        }
        bytes.extend(unit.to_le_bytes());
    }
    bytes.extend([0, 0]);
    Ok(())
}

struct GlobalMemory(HGLOBAL);

impl GlobalMemory {
    fn new(bytes: &[u8]) -> Result<Self> {
        let memory = Self(
            unsafe { GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes.len()) }
                .map_err(os_error("GlobalAlloc"))?,
        );
        let pointer = unsafe { GlobalLock(memory.0) };
        if pointer.is_null() {
            return Err(last_error("GlobalLock"));
        }
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), pointer.cast(), bytes.len());
            // A zero return can mean the final lock was released.
            let _ = GlobalUnlock(memory.0);
        }
        Ok(memory)
    }

    fn transfer(mut self, format: u32) -> Result<()> {
        unsafe { SetClipboardData(format, Some(HANDLE(self.0 .0))) }
            .map_err(os_error("SetClipboardData"))?;
        // Ownership of a successfully published handle passes to the system.
        self.0 = HGLOBAL::default();
        Ok(())
    }
}

impl Drop for GlobalMemory {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { GlobalFree(Some(self.0)) };
        }
    }
}

struct ClipboardOwner(HWND);

impl Drop for ClipboardOwner {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

struct OpenClipboardGuard;

impl Drop for OpenClipboardGuard {
    fn drop(&mut self) {
        let _ = unsafe { CloseClipboard() };
    }
}

/// Write raw clipboard formats marked transient: clipboard managers skip
/// `ExcludeClipboardContentFromMonitorProcessing`, and `CanIncludeInClipboardHistory = 0` keeps
/// it out of Win+V history (docs/integrations/GRAIN.md §2).
pub(crate) fn write_transient(formats: Vec<(u32, Vec<u8>)>) -> Result<()> {
    let register = |name| {
        let id = unsafe { RegisterClipboardFormatW(name) };
        if id == 0 {
            Err(last_error("RegisterClipboardFormatW"))
        } else {
            Ok(id)
        }
    };
    let exclude = register(w!("ExcludeClipboardContentFromMonitorProcessing"))?;
    let history = register(w!("CanIncludeInClipboardHistory"))?;
    let cloud = register(w!("CanUploadToCloudClipboard"))?;
    write_formats(
        [
            (exclude, vec![0]),
            (history, 0u32.to_le_bytes().to_vec()),
            (cloud, 0u32.to_le_bytes().to_vec()),
        ]
        .into_iter()
        .chain(formats),
    )
}

fn write_formats(formats: impl IntoIterator<Item = (u32, Vec<u8>)>) -> Result<()> {
    write_formats_if_current(formats, None).map(|_| ())
}

pub(crate) fn clipboard_token() -> Option<u64> {
    let seq = unsafe { GetClipboardSequenceNumber() };
    (seq != 0).then_some(u64::from(seq))
}

pub(crate) fn write_peer_clipboard(
    expected: u64, text: Option<&str>, html: Option<&[u8]>, rtf: Option<&[u8]>,
    files: &[PathBuf], png: Option<&std::path::Path>,
) -> Result<bool> {
    let mut formats = if text.is_none() && files.is_empty() {
        Vec::new()
    } else {
        mixed_formats(text, files)?
    };
    add_rich_formats(&mut formats, html, rtf)?;
    if let Some(path) = png {
        let file = std::fs::File::open(path)?;
        let mut image = super::clipboard::decode_png_reader(std::io::BufReader::new(file))
            .ok_or(PlatformError::Unsupported("clipboard PNG"))?;
        let mut dib = vec![0; 124];
        for (offset, value) in [(0, 124_u32), (4, image.width), (8, (-(image.height as i32)) as u32),
            (12, 1 | (32 << 16)), (16, 3), (20, image.rgba.len() as u32),
            (40, 0x00ff_0000), (44, 0x0000_ff00), (48, 0x0000_00ff), (52, 0xff00_0000),
            (56, 0x7352_4742), (108, 4)]
        {
            dib[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        for pixel in image.rgba.chunks_exact_mut(4) { pixel.swap(0, 2); }
        dib.append(&mut image.rgba);
        formats.push((CF_DIBV5.0.into(), dib));
        // Browsers and picture programs look for this one, which keeps the transparency.
        let png_format = unsafe { RegisterClipboardFormatW(w!("PNG")) };
        if png_format != 0 {
            formats.push((png_format, std::fs::read(path)?));
        }
    }
    if formats.is_empty() { return Ok(false); }
    write_formats_if_current(formats, Some(expected))
}

fn write_formats_if_current(formats: impl IntoIterator<Item = (u32, Vec<u8>)>, expected: Option<u64>) -> Result<bool> {
    let marker = unsafe { RegisterClipboardFormatW(SELF_WRITE_MARKER) };
    if marker == 0 {
        return Err(last_error("RegisterClipboardFormatW"));
    }
    let formats = std::iter::once((marker, vec![1]))
        .chain(formats)
        .map(|(id, bytes)| Ok((id, GlobalMemory::new(&bytes)?)))
        .collect::<Result<Vec<_>>>()?;
    // EmptyClipboard requires a real owner for SetClipboardData. Eager data survives it.
    let owner = ClipboardOwner(
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!(""),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .map_err(os_error("CreateWindowExW (clipboard owner)"))?,
    );
    // Nobody waits for a copy from another computer, and another program may be busy with the last one.
    let patience = if expected.is_some() { 100 } else { 4 };
    let mut attempts = 0;
    let _open = loop {
        match unsafe { OpenClipboard(Some(owner.0)) } {
            Ok(()) => break OpenClipboardGuard,
            Err(err) if attempts == patience => return Err(os_error("OpenClipboard")(err)),
            Err(_) => {
                attempts += 1;
                thread::sleep(Duration::from_millis(5));
            }
        }
    };
    if expected.is_some_and(|expected| clipboard_token() != Some(expected)) {
        return Ok(false);
    }
    unsafe { EmptyClipboard() }.map_err(os_error("EmptyClipboard"))?;
    for (id, memory) in formats {
        memory.transfer(id)?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

    #[test]
    fn unicode_text_and_file_list_use_native_formats() {
        assert_eq!(text_bytes("A☁").unwrap(), [65, 0, 1, 38, 0, 0]);
        assert!(text_bytes("a\0b").is_err());
        assert!(file_list(&[]).is_err());
        let paths = [
            PathBuf::from("C:\\one space.txt"),
            PathBuf::from("C:\\二.txt"),
        ];
        let bytes = file_list(&paths).unwrap();
        assert!(bytes.ends_with(&[0, 0, 0, 0]));
        let memory = GlobalMemory::new(&bytes).unwrap();
        let drop = HDROP(memory.0 .0);
        assert_eq!(unsafe { DragQueryFileW(drop, u32::MAX, None) }, 2);
        let mut name = [0u16; 100];
        for (index, path) in paths.iter().enumerate() {
            let len = unsafe { DragQueryFileW(drop, index as u32, Some(&mut name)) };
            assert_eq!(
                String::from_utf16_lossy(&name[..len as usize]),
                path.to_string_lossy()
            );
        }
    }
}
