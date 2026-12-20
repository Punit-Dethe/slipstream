use std::io::{self, Read, Seek};

pub use cloudwind_shelf_core::sqlite::CloudObject as Object;

pub const CHUNK_BYTES: usize = 8 * 1024 * 1024;

pub trait UploadReader: Read + Seek {}
impl<T: Read + Seek> UploadReader for T {}

pub struct Upload<'a> {
    pub bytes: u64,
    pub reader: &'a mut dyn UploadReader,
}

#[derive(Debug, Clone, Copy)]
pub struct Usage {
    pub available: Option<u64>,
}

#[derive(Clone, Debug)]
pub enum Change {
    Put(Object),
    Delete(String),
}

pub type Listing<'a, T> = Box<dyn Iterator<Item = io::Result<T>> + 'a>;

pub struct Changes<'a> {
    pub token: String,
    pub full: bool,
    pub entries: Listing<'a, Change>,
}

/// Keys refer to individual objects even when the backend permits duplicate display names.
/// A put never replaces an object: it returns an existing one of the same size, or fails with
/// `AlreadyExists`. Delete a damaged object first.
/// A failed put must leave either the complete object or no readable object. The seekable
/// source lets adapters resume and retry 8 MiB chunks without buffering the whole object.
/// Calls may overlap, including range reads of the same object. If an upload source pauses,
/// retain completed chunks for a subsequent put of the same key.
///
/// Error kinds matter to the engine. `WouldBlock` from an upload source means the caller paused
/// and must come back unchanged. `NetworkUnreachable` (offline), `NotConnected` (signed out) and
/// `ResourceBusy` (rate limited) concern the whole store and end a pass. `StorageFull` only stops
/// uploads. `NotFound` and everything else concern the one object.
pub trait ObjectStore: Send + Sync + 'static {
    fn put(&self, key: &str, stream: Upload<'_>) -> io::Result<Object>;
    fn get(&self, key: &str, offset: u64) -> io::Result<Box<dyn Read + Send>>;
    fn list(&self, prefix: &str) -> io::Result<Listing<'_, Object>>;
    /// None or an expired token yields a complete inventory (full = true). Otherwise report
    /// the final outcome per key at the returned checkpoint. Entries may repeat or be reordered.
    fn changed(&self, token: Option<&str>) -> io::Result<Changes<'_>>;
    fn delete(&self, key: &str) -> io::Result<()>;
    fn usage(&self) -> io::Result<Usage>;
}
