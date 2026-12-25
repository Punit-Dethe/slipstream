//! A `ShelfApi` with real locked collections in a temporary store, for tests and screenshots.

#![allow(dead_code)]

use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    mpsc::Receiver,
    Arc,
};

use cloudwind_shelf_core::{
    fake::{FakeShelfApi, FakeStore},
    sqlite::{LockedShelf, SqliteStore},
    Category, CategoryId, CollectionLock, Device, DeviceId, EventWake, ItemId, ItemStore,
    Lane, NewItem, Origin, Result, SendHandle, SendProgress, ShelfApi, ShelfError, ShelfSettings,
    TestSealer,
};

pub const NOW: u64 = 1_800_000_000;

pub struct LockedApi {
    _dir: tempfile::TempDir,
    pub store: Arc<SqliteStore>,
    shelf: Arc<LockedShelf>,
    rest: FakeShelfApi,
    /// How the next questions of the system are answered, and how many there were.
    pub allow: AtomicBool,
    pub asked: AtomicUsize,
    /// The key has not come with the sync yet.
    pub no_key: AtomicBool,
}

impl LockedApi {
    /// "Keys" with two notes, "Work" with one, and one more note in All.
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(
            SqliteStore::open_in_state_dir(dir.path())
                .unwrap()
                .with_sealer(Arc::new(TestSealer::default())),
        );
        store.library_set_device(&"a".repeat(64)).unwrap();
        let api = Self {
            _dir: dir,
            shelf: Arc::new(LockedShelf::new(store.clone())),
            store,
            rest: FakeShelfApi::with_store(Arc::new(FakeStore::new()), Vec::new()),
            allow: AtomicBool::new(true),
            asked: AtomicUsize::new(0),
            no_key: AtomicBool::new(false),
        };
        for (position, name) in ["Keys", "Work"].into_iter().enumerate() {
            api.store
                .upsert_category(Category {
                    id: CategoryId::from(name),
                    name: name.into(),
                    position: position as u32,
                    color: None,
                })
                .unwrap();
        }
        api.note("Router: correct horse battery", Some("Keys"), 300);
        api.note("sk-live-51H8xKeQ", Some("Keys"), 200);
        api.note("Ship the build on Friday", Some("Work"), 100);
        api.note("A note in All", None, 50);
        api
    }

    pub fn note(&self, text: &str, collection: Option<&str>, age: u64) -> ItemId {
        let item = NewItem::from_text(Lane::Clipboard, text, Origin::pc(None), NOW - age);
        self.store
            .insert(item.in_category(collection.map(CategoryId::from)))
            .unwrap()
            .id
    }

    fn ask(&self) -> Result<()> {
        self.asked.fetch_add(1, SeqCst);
        if self.allow.load(SeqCst) {
            Ok(())
        } else {
            Err(ShelfError::Cancelled)
        }
    }
}

impl ShelfApi for LockedApi {
    fn store(&self) -> Arc<dyn ItemStore> {
        self.shelf.clone()
    }
    fn devices(&self) -> Vec<Device> {
        Vec::new()
    }
    fn subscribe_devices_with_wake(&self, wake: EventWake) -> Receiver<()> {
        self.rest.subscribe_devices_with_wake(wake)
    }
    fn send_to_device(&self, dev: &DeviceId, items: &[ItemId]) -> Result<SendHandle> {
        self.rest.send_to_device(dev, items)
    }
    fn send_progress(&self, handle: &SendHandle) -> SendProgress {
        self.rest.send_progress(handle)
    }
    fn cancel_send(&self, handle: &SendHandle) -> Result<()> {
        self.rest.cancel_send(handle)
    }
    fn promote(&self, id: &ItemId) -> Result<()> {
        self.rest.promote(id)
    }
    fn delete(&self, id: &ItemId) -> Result<()> {
        self.store.delete(id)
    }
    fn settings(&self) -> ShelfSettings {
        self.rest.settings()
    }
    fn turn_on_clipboard_history(&self) -> Result<()> {
        self.rest.turn_on_clipboard_history()
    }
    fn open(&self, _: &ItemId) -> cloudwind_shelf_core::Result<()> {
        Ok(())
    }
    fn reveal(&self, _: &ItemId) {}
    fn copy_to_clipboard(&self, _: &ItemId) -> Result<()> {
        Ok(())
    }
    fn category_shared(&self, id: &CategoryId) -> Option<bool> {
        self.store.category_shared(id)
    }
    fn set_category_shared(&self, id: &CategoryId, shared: bool) -> Result<()> {
        self.store.set_category_shared(id, shared)
    }
    fn delete_category(&self, id: &CategoryId) -> Result<()> {
        if self.store.category_locked(id) && !self.shelf.is_open() {
            self.ask()?;
        }
        self.store.delete_locked_category(id).map(|_| ())
    }
    fn collection_lock(&self, id: &CategoryId) -> CollectionLock {
        if !self.store.category_locked(id) {
            CollectionLock::None
        } else if self.no_key.load(SeqCst) {
            CollectionLock::NoKey
        } else if self.shelf.is_open() {
            CollectionLock::Open
        } else {
            CollectionLock::Closed
        }
    }
    fn lock_collection(&self, id: &CategoryId) -> Result<()> {
        if !self.store.has_vault()? {
            self.ask()?;
            self.store.make_vault()?;
        }
        self.store.set_category_locked(id, true)?;
        self.store.settle_collection(id).map(|_| ())
    }
    fn remove_collection_lock(&self, id: &CategoryId) -> Result<()> {
        if !self.shelf.is_open() {
            self.ask()?;
        }
        self.store.set_category_locked(id, false)?;
        self.store.settle_collection(id).map(|_| ())
    }
    fn open_locked_collections(&self) -> Result<()> {
        self.ask()?;
        self.shelf.open().map(|_| ())
    }
    fn close_locked_collections(&self) {
        self.shelf.close();
    }
}
