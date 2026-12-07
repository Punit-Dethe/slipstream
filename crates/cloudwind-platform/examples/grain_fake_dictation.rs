//! Manual Grain integration helper. Running it replaces the system clipboard.

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::time::{SystemTime, UNIX_EPOCH};
    use windows::{
        core::{w, Error},
        Win32::{
            Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND},
            System::{
                Com::CoCreateGuid,
                DataExchange::{
                    CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW,
                    SetClipboardData,
                },
                Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE},
                Ole::CF_UNICODETEXT,
            },
            UI::WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
            },
        },
    };

    struct Owner(HWND);
    impl Drop for Owner {
        fn drop(&mut self) {
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }

    struct Clipboard;
    impl Drop for Clipboard {
        fn drop(&mut self) {
            let _ = unsafe { CloseClipboard() };
        }
    }

    struct Data(HGLOBAL);
    impl Data {
        fn new(bytes: &[u8]) -> windows::core::Result<Self> {
            let data = Self(unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }?);
            let ptr = unsafe { GlobalLock(data.0) };
            if ptr.is_null() {
                return Err(Error::from_thread());
            }
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast(), bytes.len());
                let _ = GlobalUnlock(data.0);
            }
            Ok(data)
        }

        fn publish(mut self, format: u32) -> windows::core::Result<()> {
            unsafe { SetClipboardData(format, Some(HANDLE(self.0 .0))) }?;
            self.0 = HGLOBAL::default();
            Ok(())
        }
    }
    impl Drop for Data {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                let _ = unsafe { GlobalFree(Some(self.0)) };
            }
        }
    }

    let text = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
    if text.trim().is_empty() {
        return Err("provide the dictation text as an argument".into());
    }
    let guid = unsafe { CoCreateGuid() }?;
    let id = format!("{guid:?}");
    let ts = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
    let marker = serde_json::to_vec(&serde_json::json!({ "v": 1, "id": id, "ts": ts }))?;
    let marker_format = unsafe { RegisterClipboardFormatW(w!("Grain.Dictation.v1")) };
    if marker_format == 0 {
        return Err(Error::from_thread().into());
    }
    let wide = text
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<_>>();
    let text = Data::new(&wide)?;
    let marker = Data::new(&marker)?;
    let owner = Owner(unsafe {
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
    }?);
    unsafe { OpenClipboard(Some(owner.0)) }?;
    let _clipboard = Clipboard;
    unsafe { EmptyClipboard() }?;
    text.publish(CF_UNICODETEXT.0.into())?;
    marker.publish(marker_format)?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
    use x11rb::{
        connection::Connection,
        protocol::{xproto::*, Event},
        wrapper::ConnectionExt as _,
        CURRENT_TIME, NONE,
    };

    x11rb::atom_manager! {
        Atoms: AtomCookie {
            CLIPBOARD,
            TARGETS,
            UTF8_STRING,
            PLAIN_UTF8: b"text/plain;charset=utf-8",
            PLAIN: b"text/plain",
            GRAIN: b"application/x-grain-dictation-v1",
            TRANSIENT: b"application/x-grain-transient-v1",
            KDE_HINT: b"x-kde-passwordManagerHint",
        }
    }

    let mut transient = false;
    let mut hold_ms: u64 = 1500;
    let mut id_override: Option<String> = None;
    let mut words = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--transient" => transient = true,
            "--hold-ms" => {
                if let Some(v) = args.next() {
                    hold_ms = v.parse()?;
                }
            }
            "--id" => id_override = args.next(),
            _ => words.push(arg),
        }
    }
    let text = words.join(" ");
    if text.trim().is_empty() {
        return Err("provide the dictation text as an argument".into());
    }
    let ts = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
    let id = id_override.unwrap_or_else(|| {
        format!(
            "{:08x}-{:04x}-4{:03x}-8{:03x}-{:012x}",
            (ts & 0xffff_ffff) as u32,
            ((ts >> 32) & 0xffff) as u16,
            (std::process::id() & 0x0fff) as u16,
            ((ts ^ 0x5a5a) & 0x0fff) as u16,
            (ts.wrapping_mul(6364136223846793005)) & 0xffff_ffff_ffff
        )
    });
    let marker = serde_json::to_vec(&serde_json::json!({ "v": 1, "id": id, "ts": ts }))?;

    let (conn, screen_num) = x11rb::connect(None)?;
    let root = conn.setup().roots[screen_num].root;
    let atoms = Atoms::new(&conn)?.reply()?;
    let win = conn.generate_id()?;
    conn.create_window(0, win, root, 0, 0, 1, 1, 0, WindowClass::INPUT_ONLY, 0, &CreateWindowAux::new())?
        .check()?;
    conn.set_selection_owner(win, atoms.CLIPBOARD, CURRENT_TIME)?.check()?;
    conn.flush()?;

    let mut offered = vec![atoms.TARGETS, atoms.UTF8_STRING, atoms.PLAIN_UTF8, atoms.PLAIN];
    if transient {
        offered.push(atoms.TRANSIENT);
        offered.push(atoms.KDE_HINT);
    } else {
        offered.push(atoms.GRAIN);
    }

    let deadline = Instant::now() + Duration::from_millis(hold_ms);
    while Instant::now() < deadline {
        if let Some(ev) = conn.poll_for_event()? {
            match ev {
                Event::SelectionClear(_) => break,
                Event::SelectionRequest(req) if req.selection == atoms.CLIPBOARD => {
                    let prop = if req.property == NONE { req.target } else { req.property };
                    let mut ok = true;
                    if req.target == atoms.TARGETS {
                        conn.change_property32(PropMode::REPLACE, req.requestor, prop, AtomEnum::ATOM, &offered)?;
                    } else if req.target == atoms.UTF8_STRING
                        || req.target == atoms.PLAIN_UTF8
                        || req.target == atoms.PLAIN
                    {
                        conn.change_property8(PropMode::REPLACE, req.requestor, prop, req.target, text.as_bytes())?;
                    } else if !transient && req.target == atoms.GRAIN {
                        conn.change_property8(PropMode::REPLACE, req.requestor, prop, atoms.GRAIN, &marker)?;
                    } else if transient && req.target == atoms.TRANSIENT {
                        conn.change_property8(PropMode::REPLACE, req.requestor, prop, atoms.TRANSIENT, b"1")?;
                    } else if transient && req.target == atoms.KDE_HINT {
                        conn.change_property8(PropMode::REPLACE, req.requestor, prop, atoms.KDE_HINT, b"secret")?;
                    } else {
                        ok = false;
                    }
                    conn.send_event(
                        false,
                        req.requestor,
                        EventMask::NO_EVENT,
                        SelectionNotifyEvent {
                            response_type: SELECTION_NOTIFY_EVENT,
                            sequence: 0,
                            time: req.time,
                            requestor: req.requestor,
                            selection: req.selection,
                            target: req.target,
                            property: if ok { prop } else { NONE },
                        },
                    )?;
                    conn.flush()?;
                }
                _ => {}
            }
        } else {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::time::{SystemTime, UNIX_EPOCH};

    use objc2::runtime::ProtocolObject;
    use objc2_app_kit::{NSPasteboard, NSPasteboardItem, NSPasteboardTypeString, NSPasteboardWriting};
    use objc2_foundation::{ns_string, NSArray, NSData, NSString};

    let mut transient = false;
    let mut id_override: Option<String> = None;
    let mut words = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--transient" => transient = true,
            "--id" => id_override = args.next(),
            _ => words.push(arg),
        }
    }
    let text = words.join(" ");
    if text.trim().is_empty() {
        return Err("provide the dictation text as an argument".into());
    }
    let ts = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
    let id = id_override.unwrap_or_else(|| {
        format!(
            "{:08x}-{:04x}-4{:03x}-8{:03x}-{:012x}",
            (ts & 0xffff_ffff) as u32,
            ((ts >> 32) & 0xffff) as u16,
            (std::process::id() & 0x0fff) as u16,
            ((ts ^ 0x5a5a) & 0x0fff) as u16,
            (ts.wrapping_mul(6364136223846793005)) & 0xffff_ffff_ffff
        )
    });
    let marker = serde_json::to_vec(&serde_json::json!({ "v": 1, "id": id, "ts": ts }))?;

    let item = NSPasteboardItem::new();
    item.setString_forType(&NSString::from_str(&text), unsafe { NSPasteboardTypeString });
    if transient {
        item.setData_forType(
            &NSData::with_bytes(b"1"),
            ns_string!("org.nspasteboard.TransientType"),
        );
    } else {
        item.setData_forType(&NSData::with_bytes(&marker), ns_string!("app.grain.dictation.v1"));
    }
    let writer: &ProtocolObject<dyn NSPasteboardWriting> = ProtocolObject::from_ref(&*item);
    let board = NSPasteboard::generalPasteboard();
    board.clearContents();
    if !board.writeObjects(&NSArray::from_slice(&[writer])) {
        return Err("NSPasteboard writeObjects failed".into());
    }
    Ok(())
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn main() {
    eprintln!("This example requires Windows, macOS, or Linux.");
}
