//! The two system services behind protected items, over D-Bus: the Secret Service (GNOME Keyring,
//! KWallet, KeePassXC) keeps the key, polkit asks for the user's password. No helper programs:
//! `secret-tool` is not installed by default, and does not tell a locked keyring from an empty one.

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use zbus::{
    blocking::{connection::Builder, Connection, Proxy},
    zvariant::{OwnedObjectPath, OwnedValue, Value},
};

use super::secrets::{hex_decode_key, hex_encode, Key};
use crate::{PlatformError, Result};

pub(super) struct Found {
    pub(super) keys: Vec<Key>,
    /// There is a key, and the keyring wants its password first.
    pub(super) locked: bool,
    /// There is a keyring, but it did not answer: there may be a key.
    pub(super) unsure: bool,
}

pub(super) trait Keyring {
    /// The keys in the keyring. `ask` lets it ask for its password.
    fn keys(&mut self, ask: bool) -> Found;
    /// Add a key, if that needs no password. `false` when there is no keyring to take it.
    fn store(&mut self, key: &Key) -> bool;
}

const SERVICE: &str = "org.freedesktop.secrets";
const SERVICE_PATH: &str = "/org/freedesktop/secrets";
const SERVICE_IFACE: &str = "org.freedesktop.Secret.Service";
/// What `secret-tool` of 0.2.0 stored the key under.
const ATTRIBUTES: [(&str, &str); 2] = [
    ("service", "slipstream-shelf"),
    ("account", "secret-master-key"),
];
/// A cancelled password question is not repeated right away: several items may ask in a row.
const QUIET: Duration = Duration::from_secs(30);

static CANCELLED: Mutex<Option<Instant>> = Mutex::new(None);

type Secret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

#[derive(Default)]
pub(super) struct SecretService {
    connection: Option<Connection>,
}

impl SecretService {
    fn service(&mut self) -> zbus::Result<Proxy<'static>> {
        if self.connection.is_none() {
            self.connection = Some(
                Builder::session()?
                    .method_timeout(Duration::from_secs(5))
                    .build()?,
            );
        }
        let connection = self.connection.as_ref().expect("connected");
        Proxy::new(connection, SERVICE, SERVICE_PATH, SERVICE_IFACE)
    }

    fn try_keys(&mut self, ask: bool) -> zbus::Result<Found> {
        let service = self.service()?;
        let connection = service.connection().clone();
        let (mut items, locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) =
            service.call("SearchItems", &(HashMap::from(ATTRIBUTES),))?;
        let mut still_locked = !locked.is_empty();
        if ask && still_locked && !recently_cancelled() {
            let (open, prompt): (Vec<OwnedObjectPath>, OwnedObjectPath) =
                service.call("Unlock", &(&locked,))?;
            items.extend(open);
            if prompt.as_str() != "/" {
                if answer(&connection, &prompt)? {
                    items.extend(locked);
                    still_locked = false;
                } else {
                    *CANCELLED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
                }
            } else {
                still_locked = false;
            }
        }
        let mut keys = Vec::new();
        if !items.is_empty() {
            let session = open_session(&service)?;
            for item in items {
                let item = Proxy::new(
                    &connection,
                    SERVICE,
                    item,
                    "org.freedesktop.Secret.Item",
                )?;
                let (_, _, value, _): Secret = item.call::<_, _, (Secret,)>("GetSecret", &(&session,))?.0;
                keys.extend(std::str::from_utf8(&value).ok().and_then(hex_decode_key));
            }
        }
        Ok(Found {
            keys,
            locked: still_locked,
            unsure: false,
        })
    }

    fn try_store(&mut self, key: &Key) -> zbus::Result<bool> {
        let service = self.service()?;
        let path: OwnedObjectPath = service.call("ReadAlias", &("default",))?;
        if path.as_str() == "/" {
            return Ok(false);
        }
        let collection = Proxy::new(
            service.connection(),
            SERVICE,
            path,
            "org.freedesktop.Secret.Collection",
        )?;
        if collection.get_property::<bool>("Locked")? {
            return Ok(false);
        }
        let session = open_session(&service)?;
        let properties = HashMap::from([
            (
                "org.freedesktop.Secret.Item.Label",
                Value::from("Slipstream: protected items"),
            ),
            (
                "org.freedesktop.Secret.Item.Attributes",
                Value::from(HashMap::from(ATTRIBUTES)),
            ),
        ]);
        let secret = (&session, Vec::<u8>::new(), hex_encode(key).into_bytes(), "text/plain");
        let (item, _prompt): (OwnedObjectPath, OwnedObjectPath) =
            collection.call("CreateItem", &(properties, secret, false))?;
        if item.as_str() == "/" {
            return Ok(false);
        }
        // Only a key that can be read back may be used.
        Ok(self.try_keys(false)?.keys.contains(key))
    }
}

impl Keyring for SecretService {
    fn keys(&mut self, ask: bool) -> Found {
        self.try_keys(ask).unwrap_or_else(|error| Found {
            keys: Vec::new(),
            locked: false,
            unsure: self.connection.is_some() && !no_keyring(&error),
        })
    }

    fn store(&mut self, key: &Key) -> bool {
        self.try_store(key).unwrap_or(false)
    }
}

/// The answer of a session without a keyring, or with one that does not do this.
fn no_keyring(error: &zbus::Error) -> bool {
    match error {
        zbus::Error::MethodError(name, _, _) => {
            let name = name.as_str();
            name.starts_with("org.freedesktop.DBus.Error.Spawn.")
                || name
                    .strip_prefix("org.freedesktop.DBus.Error.")
                    .is_some_and(|name| {
                        [
                            "ServiceUnknown",
                            "NameHasNoOwner",
                            "UnknownMethod",
                            "UnknownInterface",
                            "UnknownObject",
                            "NotSupported",
                        ]
                        .contains(&name)
                    })
        }
        _ => false,
    }
}

fn recently_cancelled() -> bool {
    CANCELLED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some_and(|at| at.elapsed() < QUIET)
}

fn open_session(service: &Proxy<'_>) -> zbus::Result<OwnedObjectPath> {
    let (_, session): (OwnedValue, OwnedObjectPath) =
        service.call("OpenSession", &("plain", Value::from("")))?;
    Ok(session)
}

/// Show a password question of the keyring and wait for it. `false` when it was cancelled.
fn answer(connection: &Connection, prompt: &OwnedObjectPath) -> zbus::Result<bool> {
    let prompt = Proxy::new(
        connection,
        SERVICE,
        prompt,
        "org.freedesktop.Secret.Prompt",
    )?;
    let mut completed = prompt.receive_signal("Completed")?;
    prompt.call::<_, _, ()>("Prompt", &("",))?;
    let Some(signal) = completed.next() else {
        return Ok(false);
    };
    let (dismissed, _): (bool, OwnedValue) = signal.body().deserialize()?;
    Ok(!dismissed)
}

/// Installed with the package (packaging/app.slipstream.agent.policy).
const ACTION: &str = "app.slipstream.agent.unlock";
/// Without the package: the password polkit asks for before it runs something as the
/// administrator. Nothing is run.
const FALLBACK_ACTION: &str = "org.freedesktop.policykit.exec";

pub(super) fn ask_password() -> Result<bool> {
    let failed = |error: zbus::Error| {
        PlatformError::Io(std::io::Error::other(format!(
            "this desktop can't ask for your password: {error}"
        )))
    };
    // No time limit: the person is typing.
    let connection = Connection::system().map_err(failed)?;
    let name = connection
        .unique_name()
        .map(|name| name.to_string())
        .unwrap_or_default();
    let authority = Proxy::new(
        &connection,
        "org.freedesktop.PolicyKit1",
        "/org/freedesktop/PolicyKit1/Authority",
        "org.freedesktop.PolicyKit1.Authority",
    )
    .map_err(failed)?;
    let check = |action: &str| {
        const ALLOW_USER_INTERACTION: u32 = 1;
        authority
            .call::<_, _, ((bool, bool, HashMap<String, String>),)>(
                "CheckAuthorization",
                &(
                    (
                        "system-bus-name",
                        HashMap::from([("name", Value::from(name.as_str()))]),
                    ),
                    action,
                    HashMap::<&str, &str>::new(),
                    ALLOW_USER_INTERACTION,
                    "",
                ),
            )
            .map(|answer| answer.0)
    };
    let (authorized, unanswered, _) = check(ACTION)
        .or_else(|_| check(FALLBACK_ACTION))
        .map_err(failed)?;
    if !authorized && unanswered {
        // Nothing is there to show the question (Sway without a polkit agent).
        return Err(PlatformError::Unsupported(
            "a password window: this desktop has no polkit agent",
        ));
    }
    Ok(authorized)
}
