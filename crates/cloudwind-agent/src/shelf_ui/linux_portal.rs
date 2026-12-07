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
const SETTINGS: &str = "org.freedesktop.portal.Settings";
const REQUEST: &str = "org.freedesktop.portal.Request";
const SESSION: &str = "org.freedesktop.portal.Session";

static NEXT_TOKEN: AtomicU32 = AtomicU32::new(0);

pub(super) enum Activation {
    Open(Option<String>),
    Pause,
    ColorScheme(bool),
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
    pub(super) fn start(
        open: HotkeySpec,
        pause: Option<HotkeySpec>,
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
                        run(&connection, &open, pause.as_ref(), &activate),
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
    open: &HotkeySpec,
    pause: Option<&HotkeySpec>,
    activate: &impl Fn(Activation),
) -> Result<()> {
    let portal = Proxy::new(connection, DESTINATION, ROOT, SHORTCUTS).await?;
    // New portal versions let unpackaged apps declare their desktop file ID.
    if let Ok(registry) = Proxy::new(
        connection,
        DESTINATION,
        ROOT,
        "org.freedesktop.portal.Registry",
    )
    .await
    {
        let _: zbus::Result<()> = registry
            .call(
                "Register",
                &("app.slipstream.agent", HashMap::<&str, Value<'_>>::new()),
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
    let mut bindings = vec![binding("open", "Open Slipstream Shelf", open)];
    if let Some(pause) = pause {
        bindings.push(binding("pause", "Pause or resume clipboard capture", pause));
    }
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

    if let Some(is_light) = read_color_scheme_on(connection).await {
        activate(Activation::ColorScheme(is_light));
    }
    let settings_proxy = Proxy::new(connection, DESTINATION, ROOT, SETTINGS).await.ok();
    let settings_stream = match settings_proxy.as_ref() {
        Some(proxy) => proxy.receive_signal("SettingChanged").await.ok(),
        None => None,
    };
    let color_watch = async {
        if let Some(mut stream) = settings_stream {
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
        future::pending::<Result<()>>().await
    };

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
                        "pause" => activate(Activation::Pause),
                        _ => {}
                    }
                }
                bail!("portal activation stream closed");
            },
            color_watch,
        ),
        async {
            let mut closed = closed;
            let _ = closed.next().await;
            bail!("portal shortcut session closed");
        },
    )
    .await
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
    let (status, results): (u32, HashMap<String, OwnedValue>) = signal.body().deserialize()?;
    if status != 0 {
        bail!("portal declined the request (status {status})");
    }
    Ok(results)
}

fn token() -> String {
    format!(
        "slipstream_{}_{}",
        std::process::id(),
        NEXT_TOKEN.fetch_add(1, Ordering::Relaxed)
    )
}

fn binding(
    id: &'static str,
    description: &'static str,
    spec: &HotkeySpec,
) -> (&'static str, HashMap<&'static str, Value<'static>>) {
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
    let key = match spec.key.as_str() {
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
    let key = if key.len() == 1 {
        key.to_ascii_lowercase()
    } else {
        key.to_owned()
    };
    keys.push(&key);
    (
        id,
        HashMap::from([
            ("description", Value::from(description)),
            ("preferred_trigger", Value::from(keys.join("+"))),
        ]),
    )
}
