use std::sync::atomic::AtomicUsize;

use cloudwind_shelf_core::{
    sqlite::SqliteStore, Category, LibraryFilter, LibraryTab, NewItem, Origin, TestSealer,
};

use super::*;

thread_local! {
    static CLIP: std::cell::RefCell<(String, Vec<PathBuf>)> = const {
        std::cell::RefCell::new((String::new(), Vec::new()))
    };
}

fn io() -> SecretIo {
    SecretIo {
        clock: Instant::now,
        secret_text: |text| {
            CLIP.with_borrow_mut(|clip| *clip = (text.to_owned(), Vec::new()));
            Ok(())
        },
        files: |files| {
            CLIP.with_borrow_mut(|clip| *clip = (String::new(), files.to_vec()));
            Ok(())
        },
        mixed: |text, files| {
            CLIP.with_borrow_mut(|clip| *clip = (text.unwrap_or_default().into(), files.to_vec()));
            Ok(())
        },
        open: |_| {},
        reveal: |_| {},
    }
}

struct Computer {
    _dir: tempfile::TempDir,
    store: Arc<SqliteStore>,
    api: AgentShelfApi,
    prompts: Arc<AtomicUsize>,
    allow: Arc<AtomicBool>,
}

impl Computer {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Arc::new(Runtime::new(
            None,
            dir.path().join("received"),
            3600,
            0,
            0,
            String::new(),
            None,
            String::new(),
        ));
        let store = Arc::new(
            SqliteStore::open_in_state_dir(dir.path())
                .unwrap()
                .with_sealer(Arc::new(TestSealer::default())),
        );
        store.library_set_device(&"a".repeat(64)).unwrap();
        let drops = Arc::new(DropStore::load(dir.path()).unwrap());
        let bridge = Arc::new(ShelfBridge::new(store.clone(), 3600));
        let (prompts, allow) = (
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicBool::new(true)),
        );
        let (asked, answer) = (prompts.clone(), allow.clone());
        let api = AgentShelfApi::new(runtime, drops, bridge).with_fakes(
            Box::new(move |_| {
                asked.fetch_add(1, Ordering::SeqCst);
                Ok(answer.load(Ordering::SeqCst))
            }),
            io(),
        );
        Self {
            _dir: dir,
            store,
            api,
            prompts,
            allow,
        }
    }

    fn collection(&self, name: &str) -> CategoryId {
        let id = CategoryId::from(name);
        self.store
            .upsert_category(Category {
                id: id.clone(),
                name: name.into(),
                position: 0,
                color: None,
            })
            .unwrap();
        id
    }

    fn text(&self, text: &str, category: &CategoryId) -> ItemId {
        self.api
            .create_text_clip(text.into(), None, Some(category.clone()))
            .unwrap()
            .id
    }

    fn asked(&self) -> usize {
        self.prompts.swap(0, Ordering::SeqCst)
    }

    /// Encrypting goes on in the background.
    fn settled(&self) {
        for _ in 0..200 {
            let left = self.store.settle_stragglers(&mut BTreeMap::new(), 0, 0);
            if left.unwrap() == 0 {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("items stay unsettled");
    }
}

#[test]
fn one_unlock_opens_everything_until_the_shelf_closes() {
    let pc = Computer::new();
    let keys = pc.collection("Keys");
    let other = pc.collection("Other");
    let token = pc.text("token-1", &keys);
    let path = pc
        .store
        .write_owned_file("plan.pdf", b"the plan", false)
        .unwrap();
    let file = pc
        .store
        .insert(
            NewItem::from_file(
                Lane::Clipboard,
                path,
                8,
                "application/pdf",
                None,
                Origin::pc(None),
                cloudwind_shelf_core::now_secs(),
            )
            .in_category(Some(keys.clone())),
        )
        .unwrap()
        .id;

    // Nobody locks without the unlock.
    pc.allow.store(false, Ordering::SeqCst);
    assert!(pc.api.lock_collection(&keys).is_err());
    assert_eq!(pc.api.collection_lock(&keys), CollectionLock::None);
    pc.allow.store(true, Ordering::SeqCst);
    let code = pc.api.lock_collection(&keys).unwrap().unwrap();
    assert_eq!(code.chars().filter(char::is_ascii_alphanumeric).count(), 25);
    pc.settled();
    pc.api.close_locked_collections();
    pc.asked();

    assert_eq!(pc.api.collection_lock(&keys), CollectionLock::Closed);
    assert_eq!(pc.api.collection_lock(&other), CollectionLock::None);
    assert!(pc.api.store().get(&token).is_none());
    assert!(pc.api.delete(&token).is_err());
    assert!(pc.api.set_category(&token, Some(other.clone())).is_err());
    assert!(pc.api.delete_category(&keys).is_err());
    assert_eq!(pc.asked(), 0);

    pc.allow.store(false, Ordering::SeqCst);
    assert!(pc.api.open_locked_collections().is_err());
    assert_eq!(pc.api.collection_lock(&keys), CollectionLock::Closed);
    pc.allow.store(true, Ordering::SeqCst);
    pc.api.open_locked_collections().unwrap();
    assert_eq!(pc.asked(), 2);
    assert_eq!(pc.api.collection_lock(&keys), CollectionLock::Open);
    let filter = LibraryFilter {
        tab: LibraryTab::Category(keys.clone()),
        ..Default::default()
    };
    assert_eq!(pc.api.store().try_list_cards(&filter).unwrap().len(), 2);

    pc.api.copy_to_clipboard(&token).unwrap();
    assert_eq!(CLIP.with_borrow(|clip| clip.0.clone()), "token-1");
    pc.api
        .copy_items_to_clipboard(&[token.clone(), file.clone()])
        .unwrap();
    let copied = CLIP.with_borrow(|clip| clip.1[0].clone());
    assert_eq!(std::fs::read(&copied).unwrap(), b"the plan");
    let shown = |id: &ItemId| {
        let item = pc.api.store().get(id).unwrap();
        match pc.api.with_readable_file(item).payload {
            Payload::File { path, .. } => path,
            _ => panic!(),
        }
    };
    let preview = shown(&file);
    assert_eq!(std::fs::read(&preview).unwrap(), b"the plan");
    assert_eq!(shown(&file), preview);
    assert_eq!(pc.asked(), 0);

    // Another item can be added while it is closed, and the preview's copy goes away.
    pc.api.close_locked_collections();
    let added = pc.text("token-2", &keys);
    assert!(pc.api.store().get(&added).is_none());
    for _ in 0..200 {
        if !preview.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!preview.exists());
    assert!(copied.exists(), "what was copied can still be pasted");

    // Pasting it later from the stack asks once.
    pc.asked();
    let stub = pc.store.get(&token).unwrap();
    pc.api.prepare_concealed_copy(&stub).unwrap()().unwrap();
    assert_eq!(CLIP.with_borrow(|clip| clip.0.clone()), "token-1");
    assert_eq!(pc.asked(), 1);
    assert_eq!(pc.api.collection_lock(&keys), CollectionLock::Closed);
}

#[test]
fn moving_out_removing_the_lock_and_deleting() {
    let pc = Computer::new();
    let keys = pc.collection("Keys");
    let other = pc.collection("Other");
    let moved = pc.text("moved", &keys);
    let kept = pc.text("kept", &keys);
    pc.api.lock_collection(&keys).unwrap();
    pc.settled();
    pc.api.open_locked_collections().unwrap();
    pc.api.set_category(&moved, Some(other.clone())).unwrap();
    assert_eq!(
        pc.store.get(&moved).unwrap().payload,
        Payload::Text("moved".into())
    );

    pc.api.remove_collection_lock(&keys).unwrap();
    pc.settled();
    assert_eq!(pc.api.collection_lock(&keys), CollectionLock::None);
    assert_eq!(
        pc.store.get(&kept).unwrap().payload,
        Payload::Text("kept".into())
    );

    // The second lock makes no new code. Deleting takes what is in it along.
    assert!(pc.api.lock_collection(&keys).unwrap().is_none());
    pc.settled();
    pc.api.delete_category(&keys).unwrap();
    assert!(pc.store.get(&kept).is_none());
    assert!(pc.store.get(&moved).is_some());
    assert!(pc.store.categories().iter().all(|c| c.id != keys));

    let old = pc.api.new_recovery_code().unwrap();
    assert!(pc.api.use_recovery_code(&old).unwrap());
    assert!(!pc
        .api
        .use_recovery_code("00000-00000-00000-00000-00000")
        .unwrap());
}
