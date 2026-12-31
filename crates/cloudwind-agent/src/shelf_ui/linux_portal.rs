//! Global shortcuts on compositors backed by xdg-desktop-portal.

use std::{
    collections::HashMap,
    sync::atomic::{AtomicU32, Ordering},
    thread::{self, JoinHandle},
};

use anyhow::{bail, Context, Result};
use cloudwind_platform::HotkeySpec;
use futures_lite::{future, StreamExt};
use zbus::{
    zvariant::{OwnedObjectPath, OwnedValue, Value},
    Connection, Proxy,
};

const DESTINATION: &str = "org.freedesktop.portal.Desktop";
const ROOT: &str = "/org/freedesktop/portal/desktop";
const SHORTCUTS: &str = "org.freedesktop.portal.GlobalShortcuts";
const APP_ID: &str = "app.slipstream.agent";
const SETTINGS: &str = "org.freedesktop.portal.Settings";
const REQUEST: &str = "org.freedesktop.portal.Request";
const SESSION: &str = "org.freedesktop.portal.Session";

static NEXT_TOKEN: AtomicU32 = AtomicU32::new(0);

pub(super) enum Activation {
    /// The open binding, with the compositor's activation token when it sent one.
    Open(Option<String>),
    /// Any other binding, by ID.
    Shortcut(String),
    ColorScheme(bool),
}

/// One GlobalShortcuts binding: a fixed ID, its description in the desktop's settings, and an
/// optional preferred trigger.
pub(super) struct PortalBinding {
    pub(super) id: String,
    pub(super) description: String,
    pub(super) trigger: Option<HotkeySpec>,
}

/// One-shot read of `org.freedesktop.appearance.color-scheme` from `xdg-desktop-portal`
/// (`Some(true)` = light, `Some(false)` = dark, `None` if unavailable). Skips immediately
/// when no D-Bus session bus is present so headless/CI sessions incur zero overhead.
pub(super) fn read_portal_color_scheme() -> Option<bool> {
    if !crate::xdg::has_session_bus() {
        return None;
    }
    future::block_on(async {
        let connection = Connection::session().await.ok()?;
        read_color_scheme_on(&connection).await
    })
}

async fn read_color_scheme_on(connection: &Connection) -> Option<bool> {
    let settings = Proxy::new(connection, DESTINATION, ROOT, SETTINGS)
        .await
        .ok()?;
    let value: OwnedValue = match settings
        .call("ReadOne", &("org.freedesktop.appearance", "color-scheme"))
        .await
    {
        Ok(val) => val,
        Err(_) => settings
            .call("Read", &("org.freedesktop.appearance", "color-scheme"))
            .await
            .ok()?,
    };
    let raw = extract_portal_u32(&value)?;
    cloudwind_platform::parse_portal_color_scheme(raw)
}

fn extract_portal_u32(mut value: &Value<'_>) -> Option<u32> {
    while let Value::Value(inner) = value {
        value = inner;
    }
    match value {
        Value::U32(n) => Some(*n),
        _ => None,
    }
}

pub(super) struct Portal {
    stop: async_channel::Sender<()>,
    thread: Option<JoinHandle<()>>,
}

impl Portal {
    /// Without `bindings` it only follows the desktop's light or dark preference.
    pub(super) fn start(
        bindings: Option<Vec<PortalBinding>>,
        activate: impl Fn(Activation) + Send + 'static,
        failed: impl FnOnce(anyhow::Error) + Send + 'static,
    ) -> Result<Self> {
        let (stop, stopped) = async_channel::bounded(1);
        // Avoid spawning a thread or initializing zbus/async-io when no D-Bus session bus exists.
        if !crate::xdg::has_session_bus() {
            failed(anyhow::anyhow!("no D-Bus session bus in this session"));
            return Ok(Self { stop, thread: None });
        }
        let thread = thread::Builder::new()
            .name("shelf-wayland-shortcuts".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                let connection = future::block_on(future::race(
                    async { Connection::session().await.map(Some).map_err(Into::into) },
                    async {
                        let _ = stopped.recv().await;
                        Ok(None)
                    },
                ));
                let result = connection.and_then(|connection| {
                    let Some(connection) = connection else {
                        return Ok(());
                    };
                    future::block_on(future::race(
                        async {
                            match &bindings {
                                Some(bindings) => run(&connection, bindings, &activate).await,
                                None => watch_colors(&connection, &activate).await,
                            }
                        },
                        async {
                            let _ = stopped.recv().await;
                            Ok(())
                        },
                    ))
                });
                if let Err(error) = result {
                    failed(error);
                }
            })?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for Portal {
    fn drop(&mut self) {
        self.stop.close();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

async fn run(
    connection: &Connection,
    bindings: &[PortalBinding],
    activate: &impl Fn(Activation),
) -> Result<()> {
    let portal = Proxy::new(connection, DESTINATION, ROOT, SHORTCUTS).await?;
    // New portal versions refuse shortcuts of an app they do not know. One that was not started from
    // the app list has to say which desktop file it belongs to.
    if let Ok(registry) = Proxy::new(
        connection,
        DESTINATION,
        ROOT,
        "org.freedesktop.host.portal.Registry",
    )
    .await
    {
        let _: zbus::Result<()> = registry
            .call(
                "Register",
                &(APP_ID, HashMap::<&str, Value<'_>>::new()),
            )
            .await;
    }
    let session_token = token();
    let create_token = token();
    let mut created = request(
        connection,
        &portal,
        "CreateSession",
        &create_token,
        &(HashMap::from([
            ("handle_token", Value::from(create_token.as_str())),
            ("session_handle_token", Value::from(session_token.as_str())),
        ]),),
    )
    .await
    .context("create GlobalShortcuts session")?;
    let handle = created
        .remove("session_handle")
        .context("portal returned no session handle")?;
    // Older portal versions encoded the object path as a string.
    let session = OwnedObjectPath::try_from(handle.try_clone()?).or_else(|_| {
        String::try_from(handle)
            .and_then(|path| OwnedObjectPath::try_from(path).map_err(Into::into))
    })?;
    let session_proxy = Proxy::new(connection, DESTINATION, session.as_str(), SESSION).await?;
    let closed = session_proxy.receive_signal("Closed").await?;
    let mut activated = portal.receive_signal("Activated").await?;
    let bind_token = token();
    let bindings: Vec<_> = bindings.iter().map(binding).collect();
    request(
        connection,
        &portal,
        "BindShortcuts",
        &bind_token,
        &(
            &session,
            bindings,
            "",
            HashMap::from([("handle_token", Value::from(bind_token.as_str()))]),
        ),
    )
    .await
    .context("bind GlobalShortcuts")?;

    future::race(
        future::race(
            async {
                while let Some(signal) = activated.next().await {
                    let (id, shortcut, _, options): (
                        OwnedObjectPath,
                        String,
                        u64,
                        HashMap<String, OwnedValue>,
                    ) = signal.body().deserialize()?;
                    if id != session {
                        continue;
                    }
                    match shortcut.as_str() {
                        "open" => {
                            let token = options
                                .get("activation_token")
                                .and_then(|value| value.try_clone().ok())
                                .and_then(|value| String::try_from(value).ok());
                            activate(Activation::Open(token));
                        }
                        other => activate(Activation::Shortcut(other.to_owned())),
                    }
                }
                bail!("portal activation stream closed");
            },
            watch_colors(connection, activate),
        ),
        async {
            let mut closed = closed;
            let _ = closed.next().await;
            bail!("portal shortcut session closed");
        },
    )
    .await
}

/// Report the desktop's light or dark preference now and after every change. Never ends.
async fn watch_colors(connection: &Connection, activate: &impl Fn(Activation)) -> Result<()> {
    if let Some(is_light) = read_color_scheme_on(connection).await {
        activate(Activation::ColorScheme(is_light));
    }
    let settings = Proxy::new(connection, DESTINATION, ROOT, SETTINGS).await.ok();
    let changes = match settings.as_ref() {
        Some(proxy) => proxy.receive_signal("SettingChanged").await.ok(),
        None => None,
    };
    if let Some(mut stream) = changes {
        while let Some(signal) = stream.next().await {
            if let Ok((ns, key, value)) =
                signal.body().deserialize::<(String, String, OwnedValue)>()
            {
                if ns == "org.freedesktop.appearance" && key == "color-scheme" {
                    if let Some(is_light) = extract_portal_u32(&value)
                        .and_then(cloudwind_platform::parse_portal_color_scheme)
                    {
                        activate(Activation::ColorScheme(is_light));
                    }
                }
            }
        }
    }
    future::pending().await
}

async fn request<B>(
    connection: &Connection,
    portal: &Proxy<'_>,
    method: &str,
    token: &str,
    body: &B,
) -> Result<HashMap<String, OwnedValue>>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
{
    let (status, results) = request_status(connection, portal, method, token, body).await?;
    if status != 0 {
        bail!("portal declined the request (status {status})");
    }
    Ok(results)
}

/// A portal request and its `Response`: the status (0 ok, 1 cancelled, 2 other) and results.
async fn request_status<B>(
    connection: &Connection,
    portal: &Proxy<'_>,
    method: &str,
    token: &str,
    body: &B,
) -> Result<(u32, HashMap<String, OwnedValue>)>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
{
    let sender = connection
        .unique_name()
        .context("D-Bus connection has no unique name")?;
    let sender = sender.as_str().trim_start_matches(':').replace('.', "_");
    let path = format!("{ROOT}/request/{sender}/{token}");
    let proxy = Proxy::new(connection, DESTINATION, path.as_str(), REQUEST).await?;
    let mut response = proxy.receive_signal("Response").await?;
    let returned: OwnedObjectPath = portal.call(method, body).await?;
    if returned.as_str() != path {
        bail!("portal returned an unexpected request path");
    }
    let signal = response.next().await.context("portal closed its request")?;
    Ok(signal.body().deserialize()?)
}

fn token() -> String {
    format!(
        "slipstream_{}_{}",
        std::process::id(),
        NEXT_TOKEN.fetch_add(1, Ordering::Relaxed)
    )
}

/// KDE keeps the key it once saved for a shortcut and ignores a new suggestion. When the user has
/// chosen another one in our settings it has to forget the old, and asks about the new one.
pub(super) fn forget_on_kde(ids: impl IntoIterator<Item = String>) {
    let ids: Vec<_> = ids.into_iter().collect();
    if ids.is_empty() || !crate::xdg::has_session_bus() {
        return;
    }
    let _: zbus::Result<()> = future::block_on(async {
        let connection = Connection::session().await?;
        let keys = Proxy::new(
            &connection,
            "org.kde.kglobalaccel",
            "/kglobalaccel",
            "org.kde.KGlobalAccel",
        )
        .await?;
        for id in &ids {
            let _: bool = keys.call("unregister", &(APP_ID, id)).await?;
        }
        Ok(())
    });
}

fn binding(binding: &PortalBinding) -> (String, HashMap<&'static str, Value<'static>>) {
    let mut options = HashMap::from([("description", Value::from(binding.description.clone()))]);
    if let Some(spec) = &binding.trigger {
        options.insert("preferred_trigger", Value::from(trigger(spec)));
    }
    (binding.id.clone(), options)
}

fn trigger(spec: &HotkeySpec) -> String {
    let mut keys = Vec::new();
    for (enabled, name) in [
        (spec.modifiers.ctrl, "CTRL"),
        (spec.modifiers.shift, "SHIFT"),
        (spec.modifiers.alt, "ALT"),
        (spec.modifiers.win, "LOGO"),
    ] {
        if enabled {
            keys.push(name);
        }
    }
    let key = xkb_key(&spec.key);
    keys.push(&key);
    keys.join("+")
}

/// The key's name in xkbcommon, which GTK and the portal use too.
pub(super) fn xkb_key(key: &str) -> String {
    let key = match key {
        "Esc" => "Escape",
        "Enter" => "Return",
        "Space" => "space",
        "PageUp" => "Page_Up",
        "PageDown" => "Page_Down",
        "Backspace" => "BackSpace",
        "Backquote" => "grave",
        "Minus" => "minus",
        "Equal" => "equal",
        "Comma" => "comma",
        "Period" => "period",
        "Slash" => "slash",
        "Semicolon" => "semicolon",
        "Quote" => "apostrophe",
        "BracketLeft" => "bracketleft",
        "BracketRight" => "bracketright",
        "Backslash" => "backslash",
        key => key,
    };
    if key.len() == 1 {
        key.to_ascii_lowercase()
    } else {
        key.to_owned()
    }
}

/// Ask the Screenshot portal for an interactive capture (region / window picker). Blocks the
/// calling (short-lived) thread until the user finishes. `Ok(None)` when they cancel. The
/// returned file belongs to the user (e.g. ~/Pictures/Screenshots) and is never deleted.
pub(crate) fn portal_screenshot() -> Result<Option<std::path::PathBuf>> {
    if !crate::xdg::has_session_bus() {
        bail!("no D-Bus session bus in this session");
    }
    future::block_on(async {
        let connection = Connection::session().await?;
        let portal = Proxy::new(
            &connection,
            DESTINATION,
            ROOT,
            "org.freedesktop.portal.Screenshot",
        )
        .await?;
        let handle = token();
        let asked = std::time::Instant::now();
        let (status, mut results) = request_status(
            &connection,
            &portal,
            "Screenshot",
            &handle,
            &(
                "",
                HashMap::from([
                    ("handle_token", Value::from(handle.as_str())),
                    ("interactive", Value::from(true)),
                ]),
            ),
        )
        .await
        .context("Screenshot portal")?;
        // 1 = cancelled by the user. GNOME answers 2 when Esc closes its picker, but also when it
        // could not open it, which is known at once.
        let closed = status == 2 && asked.elapsed() > std::time::Duration::from_millis(700);
        if status == 1 || closed {
            return Ok(None);
        }
        if status != 0 {
            bail!("the screenshot portal declined (status {status})");
        }
        let uri = results
            .remove("uri")
            .context("portal returned no screenshot")?;
        let uri = String::try_from(uri)?;
        file_uri_path(&uri)
            .map(Some)
            .context("the screenshot is not a local file")
    })
}

/// `file:///home/u/Pictures/Screenshot%20at%2010.png` -> the local path.
fn file_uri_path(uri: &str) -> Option<std::path::PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let rest = uri.strip_prefix("file://")?;
    let path = rest.strip_prefix("localhost").unwrap_or(rest);
    if !path.starts_with('/') {
        return None;
    }
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Some(std::ffi::OsString::from_vec(out).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screenshot_uris_decode_to_paths() {
        assert_eq!(
            file_uri_path("file:///home/u/Pictures/Screenshot%20from%202026.png"),
            Some("/home/u/Pictures/Screenshot from 2026.png".into())
        );
        assert_eq!(file_uri_path("file://localhost/tmp/a.png"), Some("/tmp/a.png".into()));
        assert_eq!(file_uri_path("https://example.com/a.png"), None);
        assert_eq!(file_uri_path("file:///bad%2"), None);
    }

    #[test]
    fn portal_triggers_use_xkb_names() {
        let spec = cloudwind_platform::parse_hotkey("Alt+Shift+C").unwrap();
        assert_eq!(trigger(&spec), "SHIFT+ALT+c");
        let (id, options) = binding(&PortalBinding {
            id: "capture-2".into(),
            description: "Capture to slot 2 (All)".into(),
            trigger: None,
        });
        assert_eq!(id, "capture-2");
        assert!(!options.contains_key("preferred_trigger"));
    }
}
