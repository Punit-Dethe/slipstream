//! Temporary Linux X11 Paste Stack observer (listen-only XInput2 raw key events +
//! `_NET_ACTIVE_WINDOW` tracking, active ONLY while armed).
//!
//! Wayland does not expose global key observation; [`watch_paste_advance`] returns
//! `PlatformError::Unsupported` there so the host falls back cleanly.

use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use x11rb::{
    connection::Connection,
    protocol::{
        xinput::{self, ConnectionExt as _, EventMask, XIEventMask},
        xproto::{self, AtomEnum, ConnectionExt as _, EventMask as CoreEventMask, Window},
        Event,
    },
    rust_connection::RustConnection,
};
use xkeysym::key;

use crate::{PasteWatchEvent, PlatformError, Result};

fn active_window_xid(conn: &RustConnection, root: Window) -> Option<u32> {
    let atom = conn
        .intern_atom(false, b"_NET_ACTIVE_WINDOW")
        .ok()?
        .reply()
        .ok()?
        .atom;
    let reply = conn
        .get_property(false, root, atom, AtomEnum::WINDOW, 0, 1)
        .ok()?
        .reply()
        .ok()?;
    let active = reply.value32()?.next().filter(|&w| w != 0);
    active
}

pub(crate) fn current_foreground_target_id() -> Option<String> {
    if super::wayland_session() {
        return None;
    }
    let (conn, screen_num) = RustConnection::connect(None).ok()?;
    let root = conn.setup().roots.get(screen_num)?.root;
    active_window_xid(&conn, root).map(|w| format!("xid:{w}"))
}

pub(crate) struct PasteWatchGuardInner {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl Drop for PasteWatchGuardInner {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}

fn find_keycodes(conn: &RustConnection, targets: &[u32]) -> Vec<u8> {
    let min = conn.setup().min_keycode;
    let max = conn.setup().max_keycode;
    let count = max.saturating_sub(min).saturating_add(1);
    let Ok(cookie) = conn.get_keyboard_mapping(min, count) else {
        return Vec::new();
    };
    let Ok(reply) = cookie.reply() else {
        return Vec::new();
    };
    let per = reply.keysyms_per_keycode as usize;
    if per == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (idx, chunk) in reply.keysyms.chunks(per).enumerate() {
        if chunk.iter().any(|sym| targets.contains(sym)) {
            if let Ok(kc) = u8::try_from(usize::from(min) + idx) {
                out.push(kc);
            }
        }
    }
    out
}

pub(crate) fn watch_paste_advance(
    target_id: String,
    on_event: Arc<dyn Fn(PasteWatchEvent) + Send + Sync>,
) -> Result<PasteWatchGuardInner> {
    if super::wayland_session() {
        return Err(PlatformError::Unsupported(
            "Wayland does not allow global paste-key observation",
        ));
    }
    // `None` watches every window (collect mode): no Esc cancel, no focus tracking.
    let target_xid = if target_id == crate::PASTE_WATCH_ANY_APP {
        None
    } else {
        Some(
            target_id
                .strip_prefix("xid:")
                .and_then(|s| s.parse::<u32>().ok())
                .ok_or_else(|| {
                    PlatformError::InvalidArgument(format!("invalid X11 target id: {target_id}"))
                })?,
        )
    };

    let stop = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = mpsc::channel::<Result<()>>();
    let stop_bg = Arc::clone(&stop);

    let join = thread::Builder::new()
        .name("paste-stack-x11".into())
        .stack_size(64 * 1024)
        .spawn(move || {
            let Ok((conn, screen_num)) = RustConnection::connect(None) else {
                let _ = ready_tx.send(Err(PlatformError::Unsupported("X11 display unavailable")));
                return;
            };
            let Some(screen) = conn.setup().roots.get(screen_num) else {
                let _ = ready_tx.send(Err(PlatformError::Unsupported("X11 root missing")));
                return;
            };
            let root = screen.root;
            if conn.xinput_xi_query_version(2, 0).ok().and_then(|c| c.reply().ok()).is_none() {
                let _ = ready_tx.send(Err(PlatformError::Unsupported("XInput2 unavailable")));
                return;
            }
            let mask = EventMask {
                deviceid: xinput::Device::ALL_MASTER.into(),
                mask: vec![XIEventMask::RAW_KEY_PRESS | XIEventMask::RAW_KEY_RELEASE],
            };
            if conn.xinput_xi_select_events(root, &[mask]).is_err() {
                let _ = ready_tx.send(Err(PlatformError::Unsupported("XI select events failed")));
                return;
            }
            if target_xid.is_some() {
                let _ = conn.change_window_attributes(
                    root,
                    &xproto::ChangeWindowAttributesAux::new()
                        .event_mask(CoreEventMask::PROPERTY_CHANGE),
                );
            }
            let _ = conn.flush();

            let ctrl_codes = find_keycodes(&conn, &[key::Control_L, key::Control_R]);
            let alt_codes = find_keycodes(&conn, &[key::Alt_L, key::Alt_R]);
            let v_codes = find_keycodes(&conn, &[key::v, key::V]);
            let esc_codes = find_keycodes(&conn, &[key::Escape]);
            let active_atom = conn
                .intern_atom(false, b"_NET_ACTIVE_WINDOW")
                .ok()
                .and_then(|c| c.reply().ok())
                .map(|r| r.atom);

            let _ = ready_tx.send(Ok(()));

            let mut ctrl_down = false;
            let mut alt_down = false;

            while !stop_bg.load(Ordering::Acquire) {
                let mut had_event = false;
                while let Ok(Some(ev)) = conn.poll_for_event() {
                    had_event = true;
                    match ev {
                        Event::XinputRawKeyPress(e) => {
                            let kc = e.detail as u8;
                            if ctrl_codes.contains(&kc) {
                                ctrl_down = true;
                            } else if alt_codes.contains(&kc) {
                                alt_down = true;
                            } else if esc_codes.contains(&kc) && target_xid.is_some() {
                                on_event(PasteWatchEvent::Cancelled);
                                return;
                            }
                        }
                        Event::XinputRawKeyRelease(e) => {
                            let kc = e.detail as u8;
                            if ctrl_codes.contains(&kc) {
                                ctrl_down = false;
                            } else if alt_codes.contains(&kc) {
                                alt_down = false;
                            } else if v_codes.contains(&kc) && ctrl_down && !alt_down {
                                let Some(target_xid) = target_xid else {
                                    on_event(PasteWatchEvent::PasteTriggered);
                                    continue;
                                };
                                match active_window_xid(&conn, root) {
                                    Some(xid) if xid == target_xid => {
                                        on_event(PasteWatchEvent::PasteTriggered);
                                    }
                                    Some(xid) => {
                                        on_event(PasteWatchEvent::ForegroundChanged(format!(
                                            "xid:{xid}"
                                        )));
                                        return;
                                    }
                                    None => {}
                                }
                            }
                        }
                        Event::PropertyNotify(e) if Some(e.atom) == active_atom => {
                            if let (Some(xid), Some(target_xid)) =
                                (active_window_xid(&conn, root), target_xid)
                            {
                                if xid != target_xid {
                                    on_event(PasteWatchEvent::ForegroundChanged(format!(
                                        "xid:{xid}"
                                    )));
                                    return;
                                }
                            }
                        }
                        _ => {}
                    }
                }
                if !had_event {
                    thread::sleep(Duration::from_millis(25));
                }
            }
        })?;

    match ready_rx.recv_timeout(Duration::from_secs(2)) {
        Ok(Ok(())) => Ok(PasteWatchGuardInner {
            stop,
            join: Some(join),
        }),
        Ok(Err(e)) => {
            let _ = join.join();
            Err(e)
        }
        Err(_) => {
            stop.store(true, Ordering::Release);
            let _ = join.join();
            Err(PlatformError::Os {
                op: "paste-stack-x11",
                code: -1,
            })
        }
    }
}
