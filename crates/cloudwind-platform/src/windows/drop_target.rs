use std::{cell::{Cell, RefCell}, ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf, sync::Arc};

use windows::{
    core::{implement, w, Ref, HRESULT},
    Win32::{
        Foundation::{E_POINTER, E_UNEXPECTED, HWND, LPARAM, LRESULT, POINT, POINTL, S_OK, WPARAM},
        Globalization::{MultiByteToWideChar, CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS},
        Graphics::Gdi::ScreenToClient,
        System::{
            Com::{CoTaskMemFree, IDataObject, DATADIR_GET, FORMATETC},
            DataExchange::{GetClipboardFormatNameW, RegisterClipboardFormatW},
            Ole::{
                IDropTarget, IDropTarget_Impl, RegisterDragDrop, RevokeDragDrop, CF_DIB, CF_DIBV5,
                CF_HDROP, CF_TEXT, CF_UNICODETEXT, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE,
            },
            SystemServices::MODIFIERKEYS_FLAGS,
        },
        UI::{
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass, DROPFILES},
            WindowsAndMessaging::WM_NCDESTROY,
        },
    },
};

use crate::{
    drag::{dropped_url, DragFormats},
    DropSink, IncomingDrag, Point, Result, ShelfWindowHandle,
};

use super::{
    clipboard::{decode_dib, decode_png, MAX_IMAGE_RAW_BYTES},
    ole::{ffi, global_format, os_error, owned_hwnd, read_bytes, Apartment},
};

pub(crate) struct DropGuardInner {
    hwnd: HWND,
    active: Box<Cell<bool>>,
    _apartment: Apartment,
}

impl DropGuardInner {
    fn register(hwnd: HWND, recipient: Recipient) -> Result<Self> {
        let apartment = Apartment::enter()?;
        let active = Box::new(Cell::new(false));
        let id = std::ptr::from_ref(active.as_ref()) as usize;
        let target: IDropTarget = Target {
            hwnd,
            accepting: Cell::new(false),
            source: RefCell::new(None),
            recipient: Some(recipient),
        }
        .into();
        unsafe { RegisterDragDrop(hwnd, &target) }.map_err(os_error("RegisterDragDrop"))?;
        if !unsafe { SetWindowSubclass(hwnd, Some(revoke_on_destroy), id, 0) }.as_bool() {
            let _ = unsafe { RevokeDragDrop(hwnd) };
            return Err(super::ole::hresult("SetWindowSubclass", E_UNEXPECTED));
        }
        active.set(true);
        Ok(Self {
            hwnd,
            active,
            _apartment: apartment,
        })
    }
}

impl Drop for DropGuardInner {
    fn drop(&mut self) {
        if self.active.replace(false) {
            let id = std::ptr::from_ref(self.active.as_ref()) as usize;
            unsafe {
                let _ = RemoveWindowSubclass(self.hwnd, Some(revoke_on_destroy), id);
                let _ = RevokeDragDrop(self.hwnd);
            }
        }
    }
}

unsafe extern "system" fn revoke_on_destroy(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    _ref_data: usize,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        ffi(
            || (),
            || unsafe {
                // This pointer is valid until guard drop, which removes the subclass first.
                let was_active = (*(id as *const Cell<bool>)).replace(false);
                let _ = RemoveWindowSubclass(hwnd, Some(revoke_on_destroy), id);
                if was_active {
                    let _ = RevokeDragDrop(hwnd);
                }
            },
        );
    }
    unsafe { DefSubclassProc(hwnd, msg, wp, lp) }
}

pub(crate) fn register_drop_target(
    handle: &ShelfWindowHandle,
    sink: Arc<dyn DropSink>,
) -> Result<DropGuardInner> {
    DropGuardInner::register(owned_hwnd(handle)?, Recipient::Shelf(sink))
}

pub(super) fn register_hot_zone(
    hwnd: HWND,
    on_enter: Box<dyn Fn(Point) + Send>,
) -> Result<DropGuardInner> {
    DropGuardInner::register(hwnd, Recipient::HotZone(on_enter))
}

enum Recipient {
    Shelf(Arc<dyn DropSink>),
    HotZone(Box<dyn Fn(Point) + Send>),
}

// COM must marshal calls back to the UI apartment. The target owns UI-thread state.
#[implement(IDropTarget, Agile = false)]
struct Target {
    hwnd: HWND,
    accepting: Cell<bool>,
    source: RefCell<Option<super::SourceProcess>>,
    recipient: Option<Recipient>,
}

impl Drop for Target {
    fn drop(&mut self) {
        // The final COM Release can also destroy user-owned captures.
        ffi(|| (), || drop(self.recipient.take()));
    }
}

impl Target {
    fn position(&self, point: &POINTL) -> Point {
        let mut client = POINT {
            x: point.x,
            y: point.y,
        };
        let _ = unsafe { ScreenToClient(self.hwnd, &mut client) };
        Point {
            x: client.x,
            y: client.y,
        }
    }

    fn effect(
        &self,
        effect: *mut DROPEFFECT,
        event: impl FnOnce(bool) -> bool,
    ) -> windows::core::Result<()> {
        if effect.is_null() {
            return Err(E_POINTER.into());
        }
        let allows_copy = unsafe { (*effect).contains(DROPEFFECT_COPY) };
        unsafe { *effect = DROPEFFECT_NONE };
        ffi(
            || Err(E_UNEXPECTED.into()),
            || {
                if event(allows_copy) {
                    unsafe { *effect = DROPEFFECT_COPY };
                }
                Ok(())
            },
        )
    }
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(
        &self,
        data: Ref<IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        self.effect(effect, |allows_copy| {
            self.accepting.set(false);
            self.source.take();
            match self.recipient.as_ref() {
                Some(Recipient::Shelf(sink)) => {
                    let Some(data) = data.as_ref() else {
                        return false;
                    };
                    let offer = Offer::new(data);
                    let supported = offer.formats.supports_drop();
                    if supported {
                        self.source.replace(super::app_source::external_drag_source());
                    }
                    let acceptable = supported || offer.opaque;
                    sink.on_enter(offer.metadata);
                    let position = self.position(point);
                    sink.on_over(position);
                    self.accepting.set(acceptable);
                    allows_copy && self.accepting.get() && sink.accepts_drop_at(position)
                }
                Some(Recipient::HotZone(on_enter)) => {
                    on_enter(Point {
                        x: point.x,
                        y: point.y,
                    });
                    false
                }
                None => false,
            }
        })
    }

    fn DragOver(
        &self,
        _keys: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        self.effect(effect, |allows_copy| {
            if let Some(Recipient::Shelf(sink)) = self.recipient.as_ref() {
                let position = self.position(point);
                sink.on_over(position);
                return allows_copy && self.accepting.get() && sink.accepts_drop_at(position);
            }
            false
        })
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        self.accepting.set(false);
        self.source.take();
        ffi(
            || Err(E_UNEXPECTED.into()),
            || {
                if let Some(Recipient::Shelf(sink)) = self.recipient.as_ref() {
                    sink.on_leave();
                }
                Ok(())
            },
        )
    }

    fn Drop(
        &self,
        data: Ref<IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        self.accepting.set(false);
        let mut source = self.source.take();
        self.effect(effect, |allows_copy| {
            let Some(Recipient::Shelf(sink)) = self.recipient.as_ref() else {
                return false;
            };
            let position = self.position(point);
            if let Some(data) = data
                .as_ref()
                .filter(|_| allows_copy && sink.accepts_drop_at(position))
            {
                let offer = Offer::new(data);
                let opaque = offer.opaque && !offer.formats.supports_drop();
                let mut payload = offer.read(data);
                payload.source = source.take();
                if !payload.is_empty() || opaque {
                    sink.on_drop(payload, position);
                    return true;
                }
            }
            sink.on_leave();
            false
        })
    }
}

struct Offer {
    metadata: IncomingDrag,
    formats: DragFormats,
    opaque: bool,
    url_id: u16,
    png_id: u16,
}

impl Offer {
    fn new(data: &IDataObject) -> Self {
        let url_id = unsafe { RegisterClipboardFormatW(w!("UniformResourceLocatorW")) } as u16;
        let png_id = unsafe { RegisterClipboardFormatW(w!("PNG")) } as u16;
        let opaque_id =
            unsafe { RegisterClipboardFormatW(super::drag_out::OPAQUE_DRAG_FORMAT) } as u16;
        let mut formats = format_names(data);
        let mut readable = Vec::new();
        for (id, name) in [
            (CF_HDROP.0, "CF_HDROP"),
            (CF_UNICODETEXT.0, "CF_UNICODETEXT"),
            (CF_TEXT.0, "CF_TEXT"),
            (url_id, "UniformResourceLocatorW"),
            (CF_DIB.0, "CF_DIB"),
            (CF_DIBV5.0, "CF_DIBV5"),
            (png_id, "PNG"),
        ] {
            // Some sources implement QueryGetData without listing the format in EnumFormatEtc.
            if id != 0 && unsafe { data.QueryGetData(&global_format(id)) } == S_OK {
                if !formats.iter().any(|f| f.eq_ignore_ascii_case(name)) {
                    formats.push(name.to_owned());
                }
                readable.push(name);
            }
        }
        let opaque = opaque_id != 0
            && unsafe { data.QueryGetData(&global_format(opaque_id)) } == S_OK;
        if opaque
            && !formats
                .iter()
                .any(|f| f.eq_ignore_ascii_case(super::drag_out::OPAQUE_DRAG_FORMAT_NAME))
        {
            formats.push(super::drag_out::OPAQUE_DRAG_FORMAT_NAME.to_owned());
        }
        let readable = DragFormats::from_names(&readable);
        Self {
            metadata: IncomingDrag {
                formats,
                has_image: readable.image,
                ..Default::default()
            },
            formats: readable,
            opaque,
            url_id,
            png_id,
        }
    }

    fn read(mut self, data: &IDataObject) -> IncomingDrag {
        const MAX_PATHS_BYTES: usize = 16 * 1024 * 1024;
        const MAX_TEXT_BYTES: usize = 4 * 1024 * 1024;
        if self.formats.files {
            self.metadata.files =
                read_bytes(data, CF_HDROP.0, MAX_PATHS_BYTES, read_file_list).unwrap_or_default();
        }
        if self.formats.text {
            self.metadata.text = read_bytes(data, CF_UNICODETEXT.0, MAX_TEXT_BYTES, read_text)
                .or_else(|| {
                    read_bytes(data, CF_TEXT.0, MAX_TEXT_BYTES, |bytes| {
                        let end = bytes.iter().position(|&byte| byte == 0)?;
                        decode_ansi(&bytes[..end]).map(|units| String::from_utf16_lossy(&units))
                    })
                });
        }
        let url = if self.formats.url {
            read_bytes(data, self.url_id, MAX_TEXT_BYTES, read_text)
        } else {
            None
        };
        self.metadata.url = dropped_url(url, self.metadata.text.as_deref());
        if self.formats.image
            && self.metadata.files.is_empty()
            && self.metadata.url.is_none()
            && self
                .metadata
                .text
                .as_deref()
                .is_none_or(|text| text.trim().is_empty())
        {
            self.metadata.image = read_bytes(data, self.png_id, MAX_IMAGE_RAW_BYTES, decode_png)
                .or_else(|| read_bytes(data, CF_DIBV5.0, MAX_IMAGE_RAW_BYTES, decode_dib))
                .or_else(|| read_bytes(data, CF_DIB.0, MAX_IMAGE_RAW_BYTES, decode_dib))
                .filter(|image| {
                    image.rgba.len() <= cloudwind_shelf_core::capture::DEFAULT_MAX_IMAGE_BYTES
                });
        }
        self.metadata
    }
}

fn read_text(bytes: &[u8]) -> Option<String> {
    let mut units = bytes
        .chunks_exact(2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]));
    let text: Vec<u16> = units.by_ref().take_while(|&unit| unit != 0).collect();
    (text.len() < bytes.len() / 2).then(|| String::from_utf16_lossy(&text))
}

fn read_file_list(bytes: &[u8]) -> Option<Vec<PathBuf>> {
    if bytes.len() < size_of::<DROPFILES>() {
        return None;
    }
    let offset = u32::from_le_bytes(bytes[..4].try_into().ok()?) as usize;
    if offset < size_of::<DROPFILES>() {
        return None;
    }
    let list = bytes.get(offset..)?;
    let wide = bytes[16..20] != [0; 4];
    let units: Vec<u16> = if wide {
        list.chunks_exact(2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
            .collect()
    } else {
        decode_ansi(list)?
    };
    let mut paths = Vec::new();
    for path in units.split_inclusive(|&unit| unit == 0) {
        let path = path.strip_suffix(&[0])?;
        if path.is_empty() {
            return Some(paths);
        }
        paths.push(PathBuf::from(OsString::from_wide(path)));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DragPayload, Image};
    use windows::Win32::{
        UI::Shell::{DragQueryFileW, HDROP},
        UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_POPUP},
    };

    use super::super::{
        drag_out::{data_object, initialize_preview},
        ole::store_bytes,
    };

    #[test]
    fn shell_data_object_round_trips_files_and_text_as_disjoint_formats() {
        let _sta = Apartment::enter().unwrap();
        let path = std::env::temp_dir().join("Cloudwind 雲  test.txt");
        let data = data_object(DragPayload::Files(vec![path.clone()])).unwrap();
        assert_eq!(format_names(&data), ["CF_HDROP"]);
        assert_ne!(
            unsafe { data.QueryGetData(&global_format(CF_UNICODETEXT.0)) },
            S_OK
        );
        let medium = unsafe { data.GetData(&global_format(CF_HDROP.0)) }.unwrap();
        let drop = HDROP(unsafe { medium.u.hGlobal.0 });
        assert_eq!(unsafe { DragQueryFileW(drop, u32::MAX, None) }, 1);
        let length = unsafe { DragQueryFileW(drop, 0, None) } as usize;
        let mut filename = vec![0; length + 1];
        assert_eq!(
            unsafe { DragQueryFileW(drop, 0, Some(&mut filename)) } as usize,
            length
        );
        let mut medium = medium;
        unsafe { windows::Win32::System::Ole::ReleaseStgMedium(&mut medium) };
        assert_eq!(
            PathBuf::from(OsString::from_wide(&filename[..length])),
            path
        );
        let offer = Offer::new(&data);
        assert!(offer.metadata.files.is_empty());
        assert_eq!(offer.read(&data).files, [path]);

        let text = "A Cloudwind 雲 drop\r\nhttps://example.org/";
        let data = data_object(DragPayload::Text(text.into())).unwrap();
        let mut formats = format_names(&data);
        formats.sort_unstable();
        assert_eq!(formats, ["CF_TEXT", "CF_UNICODETEXT"]);
        assert!(unsafe { data.GetData(&global_format(CF_HDROP.0)) }.is_err());
        let ansi = read_bytes(&data, CF_TEXT.0, 1024, |bytes| Some(bytes.to_vec())).unwrap();
        assert!(ansi.starts_with(b"A Cloudwind "));
        assert!(ansi.contains(&0));
        let offer = Offer::new(&data);
        assert!(offer.metadata.text.is_none());
        assert_eq!(offer.read(&data).text.as_deref(), Some(text));

        // Several shelf items with files and text carry both formats in one data object.
        let path = std::env::temp_dir().join("Cloudwind mixed.txt");
        let data = data_object(DragPayload::Mixed {
            files: vec![path.clone()],
            text: text.into(),
        })
        .unwrap();
        let mut formats = format_names(&data);
        formats.sort_unstable();
        assert_eq!(formats, ["CF_HDROP", "CF_TEXT", "CF_UNICODETEXT"]);
        let read = Offer::new(&data).read(&data);
        assert_eq!(read.files, [path]);
        assert_eq!(read.text.as_deref(), Some(text));
    }

    #[test]
    fn shell_preview_uses_private_formats_without_adding_file_or_bitmap_payload() {
        let _sta = Apartment::enter().unwrap();
        let data = data_object(DragPayload::Text("preview".into())).unwrap();
        initialize_preview(&data, Image::new(16, 16, vec![255; 16 * 16 * 4]).unwrap()).unwrap();
        let names = format_names(&data);
        assert!(
            names.iter().any(|name| name == "DragImageBits"),
            "{names:?}"
        );
        let offer = Offer::new(&data);
        assert!(!offer.formats.files);
        assert!(!offer.metadata.has_image);
        assert_eq!(offer.read(&data).text.as_deref(), Some("preview"));
    }

    #[test]
    fn prefers_explicit_url_over_text_and_preview_image() {
        let _sta = Apartment::enter().unwrap();
        let data = data_object(DragPayload::Text("https://fallback.example".into())).unwrap();
        let url = "https://explicit.example";
        let bytes: Vec<_> = url
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        let url_id = unsafe { RegisterClipboardFormatW(w!("UniformResourceLocatorW")) } as u16;
        let png_id = unsafe { RegisterClipboardFormatW(w!("PNG")) } as u16;
        store_bytes(&data, url_id, &bytes).unwrap();
        store_bytes(&data, png_id, b"unused test bytes").unwrap();
        let offer = Offer::new(&data);
        assert!(offer.metadata.has_image);
        assert!(offer.metadata.url.is_none() && offer.metadata.text.is_none());
        let drop = offer.read(&data);
        assert_eq!(drop.url.as_deref(), Some(url));
        assert_eq!(drop.text.as_deref(), Some("https://fallback.example"));
        assert!(drop.has_image);
        assert!(drop.image.is_none());
    }

    #[test]
    fn reads_bitmap_pixels_only_on_drop() {
        let _sta = Apartment::enter().unwrap();
        let data = data_object(DragPayload::Text(String::new())).unwrap();
        let mut dib = vec![0u8; 44];
        dib[0..4].copy_from_slice(&40u32.to_le_bytes());
        dib[4..8].copy_from_slice(&1i32.to_le_bytes());
        dib[8..12].copy_from_slice(&1i32.to_le_bytes());
        dib[12..14].copy_from_slice(&1u16.to_le_bytes());
        dib[14..16].copy_from_slice(&32u16.to_le_bytes());
        dib[40..44].copy_from_slice(&[30, 20, 10, 255]);
        store_bytes(&data, CF_DIB.0, &dib).unwrap();
        let offer = Offer::new(&data);
        assert!(offer.metadata.has_image && offer.metadata.image.is_none());
        let image = offer.read(&data).image.unwrap();
        assert_eq!(
            (image.width, image.height, image.rgba),
            (1, 1, vec![10, 20, 30, 255])
        );
    }

    #[test]
    fn revokes_registration_when_guard_or_hwnd_is_destroyed() {
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        let first = Arc::new(NoopSink);
        let weak_first = Arc::downgrade(&first);
        let guard = DropGuardInner::register(hwnd, Recipient::Shelf(first)).unwrap();
        assert!(weak_first.upgrade().is_some());
        drop(guard);
        assert!(weak_first.upgrade().is_none());

        let second = Arc::new(NoopSink);
        let weak_second = Arc::downgrade(&second);
        let guard = DropGuardInner::register(hwnd, Recipient::Shelf(second)).unwrap();
        unsafe { DestroyWindow(hwnd) }.unwrap();
        assert!(weak_second.upgrade().is_none());
        drop(guard);
    }

    #[test]
    fn callback_panic_becomes_com_error_and_refuses_drop() {
        let _sta = Apartment::enter().unwrap();
        let target: IDropTarget = Target {
            hwnd: HWND::default(),
            accepting: Cell::new(false),
            source: RefCell::new(None),
            recipient: Some(Recipient::HotZone(Box::new(|_| panic!("test callback")))),
        }
        .into();
        let data = data_object(DragPayload::Text("test".into())).unwrap();
        let mut effect = DROPEFFECT_COPY;
        let error = unsafe {
            target.DragEnter(&data, MODIFIERKEYS_FLAGS(0), POINTL::default(), &mut effect)
        }
        .unwrap_err();
        assert_eq!(error.code(), E_UNEXPECTED);
        assert_eq!(effect, DROPEFFECT_NONE);
    }

    #[test]
    fn opaque_drag_carries_no_plaintext_and_only_private_format() {
        let _sta = Apartment::enter().unwrap();
        let data = data_object(DragPayload::Opaque("secret-item-1".into())).unwrap();
        let offer = Offer::new(&data);
        assert!(offer.opaque, "private opaque format must be advertised");
        assert!(
            !offer.formats.supports_drop(),
            "opaque drag must not advertise CF_UNICODETEXT, CF_TEXT, CF_HDROP, or image formats"
        );
        let read = offer.read(&data);
        assert!(read.text.is_none());
        assert!(read.url.is_none());
        assert!(read.files.is_empty());
        assert!(read.image.is_none());
        assert!(read
            .formats
            .iter()
            .any(|f| f.eq_ignore_ascii_case(super::super::drag_out::OPAQUE_DRAG_FORMAT_NAME)));
    }

    struct NoopSink;

    impl DropSink for NoopSink {
        fn on_enter(&self, _: IncomingDrag) {}
        fn on_over(&self, _: Point) {}
        fn on_leave(&self) {}
        fn on_drop(&self, _: IncomingDrag, _: Point) {}
    }
}

fn decode_ansi(bytes: &[u8]) -> Option<Vec<u16>> {
    let flags = MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0);
    let len = unsafe { MultiByteToWideChar(CP_ACP, flags, bytes, None) };
    if len == 0 {
        return None;
    }
    let mut units = vec![0; len as usize];
    let copied = unsafe { MultiByteToWideChar(CP_ACP, flags, bytes, Some(&mut units)) };
    (copied == len).then_some(units)
}

pub(super) fn format_names(data: &IDataObject) -> Vec<String> {
    let Ok(enumeration) = (unsafe { data.EnumFormatEtc(DATADIR_GET.0 as u32) }) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for _ in 0..128 {
        let mut format = FORMATETC::default();
        let status: HRESULT = unsafe { enumeration.Next(std::slice::from_mut(&mut format), None) };
        // IEnumFORMATETC allocates target-device descriptors for the caller.
        if !format.ptd.is_null() {
            unsafe { CoTaskMemFree(Some(format.ptd.cast())) };
        }
        if status != S_OK {
            break;
        }
        let name = format_name(format.cfFormat);
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

fn format_name(id: u16) -> String {
    let builtin = [
        "",
        "CF_TEXT",
        "CF_BITMAP",
        "CF_METAFILEPICT",
        "CF_SYLK",
        "CF_DIF",
        "CF_TIFF",
        "CF_OEMTEXT",
        "CF_DIB",
        "CF_PALETTE",
        "CF_PENDATA",
        "CF_RIFF",
        "CF_WAVE",
        "CF_UNICODETEXT",
        "CF_ENHMETAFILE",
        "CF_HDROP",
        "CF_LOCALE",
        "CF_DIBV5",
    ];
    if let Some(&name) = builtin
        .get(usize::from(id))
        .filter(|&&name| !name.is_empty())
    {
        return name.to_owned();
    }
    let mut buffer = [0u16; 256];
    let len = unsafe { GetClipboardFormatNameW(u32::from(id), &mut buffer) };
    if len > 0 {
        String::from_utf16_lossy(&buffer[..len as usize])
    } else {
        format!("CF_{id:#06x}")
    }
}
