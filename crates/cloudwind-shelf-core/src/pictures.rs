//! Pictures of open locked items, by the path their items show. They are never on disk.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
};

use zeroize::Zeroizing;

pub(crate) type Pictures = HashMap<PathBuf, Arc<Zeroizing<Vec<u8>>>>;

static OPEN: RwLock<Option<Pictures>> = RwLock::new(None);

/// The small picture of an item in an open locked collection.
pub fn locked_picture(path: &Path) -> Option<Arc<Zeroizing<Vec<u8>>>> {
    OPEN.read().ok()?.as_ref()?.get(path).cloned()
}

#[cfg_attr(not(feature = "sqlite"), allow(dead_code))]
pub(crate) fn show_pictures(pictures: Option<Pictures>) {
    *OPEN.write().unwrap_or_else(|e| e.into_inner()) = pictures;
}
