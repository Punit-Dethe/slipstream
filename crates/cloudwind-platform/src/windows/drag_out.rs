use std::{ffi::c_void, os::windows::ffi::OsStrExt, path::PathBuf};

use windows::{
    core::{implement, w, BOOL, HRESULT, PCSTR, PCWSTR},
    Win32::{
        Foundation::{
            COLORREF, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, POINT,
            SIZE, S_OK,
        },
        Globalization::{WideCharToMultiByte, CP_ACP},
        Graphics::Gdi::{
            CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
        },
        System::{
            Com::{CoCreateInstance, IDataObject, CLSCTX_INPROC_SERVER},
            DataExchange::RegisterClipboardFormatW,
            Ole::{
                DoDragDrop, IDropSource, IDropSource_Impl, CF_HDROP, CF_TEXT, CF_UNICODETEXT,
                DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE,
            },
            SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS},
        },
        UI::Shell::{
            CLSID_DragDropHelper, IDragSourceHelper, SHCreateDataObject, DROPFILES, SHDRAGIMAGE,
        },
    },
};

/// Private Win32 clipboard format carried by [`DragPayload::Opaque`]. External apps do not
/// recognize this format (so they reject drops and never receive plaintext), while Slipstream's
/// own shelf drop target accepts it to route internal category / Quick Send drops.
pub(super) const OPAQUE_DRAG_FORMAT: PCWSTR = w!("SlipstreamOpaqueDrag");
pub(super) const OPAQUE_DRAG_FORMAT_NAME: &str = "SlipstreamOpaqueDrag";

use crate::{DragOutcome, DragPayload, Image, PlatformError, Result, ShelfWindowHandle};

use super::ole::{hresult, last_error, os_error, owned_hwnd, store_bytes, Apartment};

pub(crate) fn start_drag(
    handle: &ShelfWindowHandle,
    payload: DragPayload,
    preview: Option<Image>,
) -> Result<DragOutcome> {
    owned_hwnd(handle)?;
    let _apartment = Apartment::enter()?;
    let data = data_object(payload)?;
    if let Some(preview) = preview {
        initialize_preview(&data, preview)?;
    }
    let source: IDropSource = Source.into();
    let mut effect = DROPEFFECT_NONE;
    // The native loop pumps Win32 messages while the primary button is held. The shelf keeps
    // its files, so offer only COPY (including when a file target is on the same volume).
    let status = unsafe { DoDragDrop(&data, &source, DROPEFFECT_COPY, &mut effect) };
    if status.is_err() {
        return Err(hresult("DoDragDrop", status));
    }
    if status != DRAGDROP_S_DROP {
        return Ok(DragOutcome::Cancelled);
    }
    Ok(if effect.contains(DROPEFFECT_COPY) {
        DragOutcome::Copied
    } else if effect.contains(DROPEFFECT_MOVE) {
        DragOutcome::Moved
    } else if effect.contains(DROPEFFECT_LINK) {
        DragOutcome::Linked
    } else {
        DragOutcome::Cancelled
    })
}

pub(super) fn data_object(payload: DragPayload) -> Result<IDataObject> {
    // An empty Shell data object manages HGLOBAL ownership and supports the private formats
    // added by IDragSourceHelper. Populate only the intended user data formats.
    let data: IDataObject = unsafe { SHCreateDataObject(None, None, None::<&IDataObject>) }
        .map_err(os_error("SHCreateDataObject"))?;
    match payload {
        DragPayload::Files(paths) => store_bytes(&data, CF_HDROP.0, &file_list(paths)?)?,
        DragPayload::Text(text) => store_text(&data, &text)?,
        DragPayload::Mixed { files, text } => {
            store_bytes(&data, CF_HDROP.0, &file_list(files)?)?;
            store_text(&data, &text)?;
        }
        DragPayload::Opaque(token) => {
            let fmt = unsafe { RegisterClipboardFormatW(OPAQUE_DRAG_FORMAT) } as u16;
            if fmt == 0 {
                return Err(last_error("RegisterClipboardFormatW"));
            }
            let bytes = if token.is_empty() {
                b"opaque".as_slice()
            } else {
                token.as_bytes()
            };
            store_bytes(&data, fmt, bytes)?;
        }
    }
    Ok(data)
}

fn store_text(data: &IDataObject, text: &str) -> Result<()> {
    if text.contains('\0') {
        return Err(PlatformError::InvalidArgument(
            "drag text contains a NUL".into(),
        ));
    }
    let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let ansi = ansi_text(&wide)?;
    let unicode: Vec<u8> = wide.into_iter().flat_map(u16::to_le_bytes).collect();
    store_bytes(data, CF_UNICODETEXT.0, &unicode)?;
    store_bytes(data, CF_TEXT.0, &ansi)
}

fn file_list(paths: Vec<PathBuf>) -> Result<Vec<u8>> {
    if paths.is_empty() {
        return Err(PlatformError::InvalidArgument(
            "drag file list is empty".into(),
        ));
    }
    let header_size = size_of::<DROPFILES>();
    // DROPFILES is five DWORDs: list offset, x/y, fNC, fWide. Coordinates are unused.
    let mut bytes = vec![0; header_size];
    bytes[..4].copy_from_slice(&(header_size as u32).to_le_bytes());
    bytes[16] = 1;
    for path in paths {
        let absolute = std::path::absolute(path)?;
        for unit in absolute.as_os_str().encode_wide() {
            if unit == 0 {
                return Err(PlatformError::InvalidArgument(
                    "drag path contains a NUL".into(),
                ));
            }
            bytes.extend(unit.to_le_bytes());
        }
        bytes.extend([0, 0]);
    }
    bytes.extend([0, 0]);
    Ok(bytes)
}

fn ansi_text(wide: &[u16]) -> Result<Vec<u8>> {
    if wide.len() > i32::MAX as usize {
        return Err(PlatformError::InvalidArgument(
            "drag text is too long".into(),
        ));
    }
    let len = unsafe { WideCharToMultiByte(CP_ACP, 0, wide, None, PCSTR::null(), None) };
    if len == 0 {
        return Err(last_error("WideCharToMultiByte"));
    }
    let mut bytes = vec![0; len as usize];
    if unsafe { WideCharToMultiByte(CP_ACP, 0, wide, Some(&mut bytes), PCSTR::null(), None) } != len
    {
        return Err(last_error("WideCharToMultiByte"));
    }
    Ok(bytes)
}

pub(super) fn initialize_preview(data: &IDataObject, image: Image) -> Result<()> {
    let width = i32::try_from(image.width).ok().filter(|&w| w > 0);
    let height = i32::try_from(image.height).ok().filter(|&h| h > 0);
    let (Some(width), Some(height)) = (width, height) else {
        return Err(PlatformError::InvalidArgument(
            "invalid drag preview dimensions".into(),
        ));
    };
    let expected = u64::from(image.width) * u64::from(image.height) * 4;
    if expected != image.rgba.len() as u64 {
        return Err(PlatformError::InvalidArgument(
            "invalid drag preview RGBA buffer".into(),
        ));
    }
    let helper: IDragSourceHelper =
        unsafe { CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER) }
            .map_err(os_error("CoCreateInstance(CLSID_DragDropHelper)"))?;
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height, // top-down, like Image
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pixels: *mut c_void = std::ptr::null_mut();
    let bitmap = unsafe { CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut pixels, None, 0) }
        .map_err(os_error("CreateDIBSection"))?;
    let dest = unsafe { std::slice::from_raw_parts_mut(pixels.cast::<u8>(), image.rgba.len()) };
    for (rgba, bgra) in image.rgba.chunks_exact(4).zip(dest.chunks_exact_mut(4)) {
        bgra.copy_from_slice(&[rgba[2], rgba[1], rgba[0], rgba[3]]);
    }
    let drag_image = SHDRAGIMAGE {
        sizeDragImage: SIZE {
            cx: width,
            cy: height,
        },
        ptOffset: POINT {
            x: width / 2,
            y: height / 2,
        },
        hbmpDragImage: bitmap,
        crColorKey: COLORREF(u32::MAX),
    };
    // The helper takes the bitmap on success. It does its own alpha premultiplication.
    if let Err(error) = unsafe { helper.InitializeFromBitmap(&drag_image, data) } {
        let _ = unsafe { DeleteObject(bitmap.into()) };
        return Err(os_error("IDragSourceHelper::InitializeFromBitmap")(error));
    }
    Ok(())
}

#[implement(IDropSource, Agile = false)]
struct Source;

impl IDropSource_Impl for Source_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        if escape.as_bool() {
            DRAGDROP_S_CANCEL
        } else if keys.contains(MK_LBUTTON) {
            S_OK
        } else {
            DRAGDROP_S_DROP
        }
    }

    fn GiveFeedback(&self, _effect: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}
