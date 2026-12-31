//! Linux secret sealing (ChaCha20-Poly1305 with a key in the keyring, or in a `0600` file in the
//! configuration folder) and the unlock (the user's own password, through polkit).
//!
//! A key is never replaced: losing it would make everything sealed with it unreadable. A new one
//! is made only when neither the file nor the keyring has one, and what is sealed is opened with
//! whichever key fits.

use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Mutex,
};

use chacha20poly1305::{
    aead::{Aead, KeyInit},
    ChaCha20Poly1305, Nonce,
};
use rand::RngCore;

use super::keyring::{self, Keyring};
use crate::{PlatformError, Result};

const ENVELOPE_VERSION: u8 = 1;
const NONCE_LEN: usize = 12;
const KEY_LEN: usize = 32;
const KEY_FILE: &str = "secret.key";
const NO_ANSWER: &str = "the keyring with the key for protected items does not answer. Try again";
/// Says that this user's key went into a keyring once.
const KEYRING_MARK: &str = "secret.keyring";

pub(super) type Key = [u8; KEY_LEN];

/// One at a time: two callers must not both find no key and make one.
static KEYS: Mutex<()> = Mutex::new(());

pub(super) fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(super) fn hex_decode_key(raw: &str) -> Option<Key> {
    let s = raw.trim();
    if s.len() != KEY_LEN * 2 || !s.is_ascii() {
        return None;
    }
    let mut out = [0u8; KEY_LEN];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

fn other(message: &'static str) -> PlatformError {
    PlatformError::Io(std::io::Error::other(message))
}

fn key_dir() -> Result<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".config"))
        })
        .ok_or_else(|| other("HOME / XDG_CONFIG_HOME is not set"))?;
    Ok(base.join("cloudwind"))
}

fn load_key_file(dir: &Path) -> Result<Option<Key>> {
    match fs::read_to_string(dir.join(KEY_FILE)) {
        // Nothing was ever sealed with a key that did not reach the disk.
        Ok(content) if content.trim().is_empty() => Ok(None),
        Ok(content) => hex_decode_key(&content)
            .map(Some)
            .ok_or_else(|| other("the key file for protected items is damaged")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(PlatformError::Io(e)),
    }
}

/// Written beside its place and moved there, so that a full disk never leaves half a key.
fn write_private(dir: &Path, name: &str, content: &[u8]) -> Result<()> {
    if !dir.is_dir() {
        fs::create_dir_all(dir)?;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    let mut file = tempfile::Builder::new()
        .prefix(name)
        .permissions(fs::Permissions::from_mode(0o600))
        .tempfile_in(dir)?;
    file.write_all(content)?;
    file.as_file().sync_all()?;
    file.persist(dir.join(name)).map_err(|error| error.error)?;
    Ok(())
}

/// Where the keys are.
struct Keys<'a> {
    dir: &'a Path,
    keyring: &'a mut dyn Keyring,
}

impl Keys<'_> {
    /// The key for something new. Made if there is none anywhere.
    fn for_sealing(&mut self) -> Result<Key> {
        let found = self.keyring.keys(false);
        if let Some(key) = found.keys.first() {
            return Ok(*key);
        }
        if let Some(key) = load_key_file(self.dir)? {
            return Ok(key);
        }
        if found.locked {
            // There is one, behind the password of the keyring.
            return self
                .keyring
                .keys(true)
                .keys
                .first()
                .copied()
                .ok_or_else(|| other("the keyring with the key for protected items is locked"));
        }
        if found.unsure {
            return Err(other(NO_ANSWER));
        }
        let mut key = [0u8; KEY_LEN];
        rand::rngs::OsRng.fill_bytes(&mut key);
        // A second key goes to the file: the first one is in the keyring of another desktop, and
        // both desktops can read a file.
        if !self.dir.join(KEYRING_MARK).exists() && self.keyring.store(&key) {
            if let Err(error) = write_private(self.dir, KEYRING_MARK, b"") {
                eprintln!("warning: could not note where the key for protected items is: {error}");
            }
            return Ok(key);
        }
        write_private(self.dir, KEY_FILE, hex_encode(&key).as_bytes())?;
        Ok(key)
    }

    /// Open `sealed` with the key that fits. The password of a locked keyring is asked for only
    /// when no other key does.
    fn open(&mut self, sealed: &[u8]) -> Result<Vec<u8>> {
        let mut found = self.keyring.keys(false);
        let file = load_key_file(self.dir);
        if let Ok(Some(key)) = &file {
            found.keys.push(*key);
        }
        let mut any = !found.keys.is_empty();
        if let Some(plain) = found.keys.iter().find_map(|key| decrypt(key, sealed)) {
            return Ok(plain);
        }
        file?;
        if found.locked {
            let unlocked = self.keyring.keys(true).keys;
            if unlocked.is_empty() {
                return Err(other(
                    "the keyring with the key for protected items is locked",
                ));
            }
            any = true;
            if let Some(plain) = unlocked.iter().find_map(|key| decrypt(key, sealed)) {
                return Ok(plain);
            }
        }
        Err(other(if found.unsure {
            NO_ANSWER
        } else if any {
            "the key for this protected item is not on this computer"
        } else {
            "the key for protected items was not found"
        }))
    }
}

fn encrypt(key: &Key, plaintext: &[u8]) -> Result<Vec<u8>> {
    let mut nonce_bytes = [0u8; NONCE_LEN];
    rand::rngs::OsRng.fill_bytes(&mut nonce_bytes);
    let ciphertext = ChaCha20Poly1305::new(key.into())
        .encrypt(Nonce::from_slice(&nonce_bytes), plaintext)
        .map_err(|_| other("secret encryption failed"))?;
    let mut out = Vec::with_capacity(1 + NONCE_LEN + ciphertext.len());
    out.push(ENVELOPE_VERSION);
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

fn decrypt(key: &Key, sealed: &[u8]) -> Option<Vec<u8>> {
    let (nonce, ciphertext) = sealed[1..].split_at(NONCE_LEN);
    ChaCha20Poly1305::new(key.into())
        .decrypt(Nonce::from_slice(nonce), ciphertext)
        .ok()
}

fn with_keys<T>(f: impl FnOnce(&mut Keys<'_>) -> Result<T>) -> Result<T> {
    let _one = KEYS.lock().unwrap_or_else(|poison| poison.into_inner());
    let dir = key_dir()?;
    f(&mut Keys {
        dir: &dir,
        keyring: &mut keyring::SecretService::default(),
    })
}

pub(crate) fn seal_secret(plaintext: &[u8]) -> Result<Vec<u8>> {
    encrypt(&with_keys(|keys| keys.for_sealing())?, plaintext)
}

pub(crate) fn unseal_secret(sealed: &[u8]) -> Result<Vec<u8>> {
    if sealed.len() < 1 + NONCE_LEN + 16 || sealed[0] != ENVELOPE_VERSION {
        return Err(PlatformError::InvalidArgument(
            "invalid sealed secret envelope".into(),
        ));
    }
    with_keys(|keys| keys.open(sealed))
}

/// Ask for the user's own password through polkit. `Ok(false)` when they cancel. An error when
/// nothing on this desktop can ask: what is protected stays closed then.
pub(crate) fn authenticate_secret_access(_reason: &str) -> Result<bool> {
    keyring::ask_password()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linux::keyring::Found;

    #[derive(Default)]
    struct Fake {
        keys: Vec<Key>,
        locked: bool,
        /// The person enters the password when asked.
        opens: bool,
        takes: bool,
        silent: bool,
        asked: usize,
    }

    impl Keyring for Fake {
        fn keys(&mut self, ask: bool) -> Found {
            self.asked += usize::from(ask);
            if self.silent {
                return Found { keys: Vec::new(), locked: false, unsure: true };
            }
            let shown = !self.locked || (ask && self.opens);
            Found {
                keys: if shown { self.keys.clone() } else { Vec::new() },
                locked: !shown && !self.keys.is_empty(),
                unsure: false,
            }
        }
        fn store(&mut self, key: &Key) -> bool {
            if self.takes {
                self.keys.push(*key);
            }
            self.takes
        }
    }

    fn seal(dir: &Path, keyring: &mut Fake) -> Result<Vec<u8>> {
        encrypt(&Keys { dir, keyring }.for_sealing()?, b"secret")
    }

    fn open(dir: &Path, keyring: &mut Fake, sealed: &[u8]) -> Result<Vec<u8>> {
        Keys { dir, keyring }.open(sealed)
    }

    #[test]
    fn a_locked_or_missing_keyring_never_loses_the_key() {
        let dir = tempfile::tempdir().unwrap();
        let mut keyring = Fake { takes: true, ..Fake::default() };
        let sealed = seal(dir.path(), &mut keyring).unwrap();
        assert_eq!(keyring.keys.len(), 1);
        assert!(!dir.path().join(KEY_FILE).exists());

        // Locked, and the person cancels: no other key is made.
        keyring.locked = true;
        assert!(seal(dir.path(), &mut keyring).is_err());
        assert!(open(dir.path(), &mut keyring, &sealed).is_err());
        assert!(!dir.path().join(KEY_FILE).exists());
        keyring.opens = true;
        assert_eq!(open(dir.path(), &mut keyring, &sealed).unwrap(), b"secret");
        assert_eq!(keyring.asked, 3);
        keyring.locked = false;
        assert_eq!(keyring.keys.len(), 1);

        // It does not answer: again no other key.
        keyring.silent = true;
        assert!(seal(dir.path(), &mut keyring).is_err());
        assert!(!dir.path().join(KEY_FILE).exists());
        keyring.silent = false;

        // Another desktop with a keyring of its own: a file both can read.
        let mut second = Fake { takes: true, ..Fake::default() };
        let there = seal(dir.path(), &mut second).unwrap();
        assert!(second.keys.is_empty());
        assert!(open(dir.path(), &mut second, &sealed).is_err());
        assert_eq!(open(dir.path(), &mut keyring, &there).unwrap(), b"secret");
        assert_eq!(open(dir.path(), &mut keyring, &sealed).unwrap(), b"secret");
    }

    #[test]
    fn without_a_keyring_the_key_is_in_a_private_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut none = Fake::default();
        let sealed = seal(dir.path(), &mut none).unwrap();
        let file = dir.path().join(KEY_FILE);
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(open(dir.path(), &mut none, &sealed).unwrap(), b"secret");
        // A key in both places (0.2.0 could make a second one): the one that fits opens.
        let mut both = Fake { keys: vec![[7; KEY_LEN]], ..Fake::default() };
        assert_eq!(open(dir.path(), &mut both, &sealed).unwrap(), b"secret");
        // A damaged file is not replaced.
        fs::write(&file, "half a k").unwrap();
        assert!(seal(dir.path(), &mut none).is_err());
        assert_eq!(fs::read(&file).unwrap(), b"half a k");
    }
}
