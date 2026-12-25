use thiserror::Error;

use crate::health::StorageHealthKind;

/// Text of [`ShelfError::Cancelled`]. The Shelf shows no message for it.
pub const CANCELLED: &str = "Cancelled";

/// Errors returned by [`crate::ItemStore`] and [`crate::ShelfApi`] implementations.
#[derive(Debug, Error)]
pub enum ShelfError {
    /// No item with this id exists.
    #[error("item not found: {0}")]
    ItemNotFound(String),
    /// No category with this id exists.
    #[error("category not found: {0}")]
    CategoryNotFound(String),
    /// No device with this id is known.
    #[error("device not found: {0}")]
    DeviceNotFound(String),
    /// The caller passed something malformed (empty text, bad hex, ...).
    #[error("invalid input: {0}")]
    InvalidInput(String),
    /// The user closed the question of the system (Windows Hello, Touch ID, polkit).
    #[error("{CANCELLED}")]
    Cancelled,
    /// The operation is not supported by this implementation or platform.
    #[error("unsupported: {0}")]
    Unsupported(String),
    /// Typed persistent-storage failure (locked/read-only, disk full, corrupt, newer schema).
    #[error("{message}")]
    Storage {
        kind: StorageHealthKind,
        message: String,
    },
    /// Anything else (storage, I/O, network); carries the underlying error.
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl ShelfError {
    pub fn storage(kind: StorageHealthKind, message: impl Into<String>) -> Self {
        Self::Storage {
            kind,
            message: message.into(),
        }
    }

    /// What to tell the user. The `Display` text is for logs.
    pub fn user_message(&self) -> String {
        match self {
            Self::ItemNotFound(_) => "This item is no longer there".into(),
            Self::CategoryNotFound(_) => "This collection was deleted".into(),
            Self::DeviceNotFound(_) => "This device is no longer connected to Slipstream".into(),
            Self::InvalidInput(text) => sentence(text),
            Self::Cancelled => CANCELLED.into(),
            Self::Unsupported(_) => "This isn't available here".into(),
            Self::Storage { kind, .. } => match kind {
                StorageHealthKind::DiskFull => "The disk is full. Free some space and try again",
                StorageHealthKind::Corrupt => "Slipstream's library is damaged",
                StorageHealthKind::NewerSchema => {
                    "Your library was changed by a newer version of Slipstream. Update to use it"
                }
                StorageHealthKind::ReadOnlyOrLocked | StorageHealthKind::Ok => {
                    "Another program is using this file. Try again in a moment"
                }
            }
            .into(),
            Self::Other(err) => plain_message(err),
        }
    }

    pub fn storage_kind(&self) -> Option<StorageHealthKind> {
        match self {
            Self::Storage { kind, .. } => Some(*kind),
            _ => None,
        }
    }
}

/// What to tell the user about `err`. A bare error of the system or a library says nothing useful to
/// a person; what Slipstream wrote itself does.
pub fn plain_message(err: &anyhow::Error) -> String {
    if let Some(err) = err.downcast_ref::<ShelfError>() {
        return err.user_message();
    }
    let system = err.downcast_ref::<std::io::Error>();
    if err.chain().count() > 1 || (system.is_none() && !is_library_error(err)) {
        return sentence(&err.to_string());
    }
    if let Some(system) = system {
        if system.kind() == std::io::ErrorKind::NotFound {
            return "This file is no longer there".into();
        }
        if let Some(kind) = classify_io_error(system) {
            return ShelfError::storage(kind, "").user_message();
        }
    }
    "Something went wrong. Try again".into()
}

#[cfg(feature = "sqlite")]
fn is_library_error(err: &anyhow::Error) -> bool {
    err.downcast_ref::<rusqlite::Error>().is_some()
}

#[cfg(not(feature = "sqlite"))]
fn is_library_error(_: &anyhow::Error) -> bool {
    false
}

fn sentence(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

pub(crate) fn classify_io_error(err: &std::io::Error) -> Option<StorageHealthKind> {
    use std::io::ErrorKind;
    match err.kind() {
        ErrorKind::StorageFull => return Some(StorageHealthKind::DiskFull),
        ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => {
            return Some(StorageHealthKind::ReadOnlyOrLocked);
        }
        _ => {}
    }
    match err.raw_os_error() {
        // Windows ERROR_DISK_FULL (112), ERROR_HANDLE_DISK_FULL (39), Unix ENOSPC (28)
        Some(112 | 39 | 28) => Some(StorageHealthKind::DiskFull),
        // Windows ERROR_ACCESS_DENIED (5), ERROR_SHARING_VIOLATION (32), ERROR_LOCK_VIOLATION (33)
        Some(5 | 32 | 33) => Some(StorageHealthKind::ReadOnlyOrLocked),
        _ => None,
    }
}

impl From<std::io::Error> for ShelfError {
    fn from(e: std::io::Error) -> Self {
        if let Some(kind) = classify_io_error(&e) {
            Self::Storage {
                kind,
                message: e.to_string(),
            }
        } else {
            Self::Other(e.into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn people_never_see_raw_errors() {
        let told = |err: ShelfError| err.user_message();
        assert_eq!(told(ShelfError::ItemNotFound("0197".into())), "This item is no longer there");
        assert_eq!(told(ShelfError::InvalidInput("nothing to send".into())), "Nothing to send");
        assert_eq!(told(ShelfError::Cancelled), CANCELLED);
        assert_eq!(told(ShelfError::Other(anyhow::anyhow!("Item has expired"))), "Item has expired");
        let raw = || std::io::Error::other("os error 1392");
        assert_eq!(told(ShelfError::from(raw())), "Something went wrong. Try again");
        let explained = anyhow::Error::from(raw()).context("The copy could not be saved");
        assert_eq!(told(ShelfError::Other(explained)), "The copy could not be saved");
        let gone = anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::NotFound));
        assert_eq!(plain_message(&gone), "This file is no longer there");
        let full = anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::StorageFull));
        assert_eq!(plain_message(&full), "The disk is full. Free some space and try again");
        let nested = anyhow::Error::from(ShelfError::ItemNotFound("0197".into()));
        assert_eq!(plain_message(&nested), "This item is no longer there");
    }
}

/// Result alias used throughout the shelf crates.
pub type Result<T, E = ShelfError> = std::result::Result<T, E>;
