use super::*;
use crate::cloud::{
    fake::Fake,
    tests::{attach_test_hub, simulator_file_parts, FakeHub},
    Changes, Engine, LanFiles, Limits, Listing, Object, ObjectStore, Tick, Upload, Usage,
};
use cloudwind_shelf_core::sqlite::LibraryPending;
use std::sync::atomic::{AtomicUsize, Ordering};

struct RealLan {
    manager: Arc<PeerManager>,
    library: Arc<LibrarySync>,
}

impl LanFiles for RealLan {
    fn fetch(&self, item: &LibraryPending, allowed: &dyn Fn() -> bool) -> io::Result<bool> {
        self.library.fetch_from_lan(&self.manager, item, allowed)
    }

    fn epoch(&self) -> u64 {
        self.manager.collection_links_epoch()
    }

    fn discard_completed_parts(&self, hash: &str) {
        self.library.discard_completed_parts(hash);
    }
}

#[derive(Clone)]
struct PausedDrive {
    inner: Fake,
    opened: flume::Sender<()>,
    resume: flume::Receiver<()>,
    blob_reads: Arc<AtomicUsize>,
}

struct PausedBody {
    body: Box<dyn Read + Send>,
    opened: Option<flume::Sender<()>>,
    resume: flume::Receiver<()>,
    received: usize,
}

impl Read for PausedBody {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.received >= 64 * 1024 {
            if let Some(opened) = self.opened.take() {
                if opened.send(()).is_err() || self.resume.recv_timeout(SYNC_LIMIT).is_err() {
                    return Err(io::Error::from(io::ErrorKind::TimedOut));
                }
            }
        }
        let n = self.body.read(buf)?;
        self.received += n;
        Ok(n)
    }
}

impl ObjectStore for PausedDrive {
    fn put(&self, key: &str, upload: Upload<'_>) -> io::Result<Object> {
        self.inner.put(key, upload)
    }

    fn put_new(&self, key: &str, upload: Upload<'_>) -> io::Result<Object> {
        self.inner.put_new(key, upload)
    }

    fn get(&self, key: &str, offset: u64) -> io::Result<Box<dyn Read + Send>> {
        let body = self.inner.get(key, offset)?;
        if !key.starts_with("slipstream/v1/blob/")
            || self.blob_reads.fetch_add(1, Ordering::Relaxed) != 0
        {
            return Ok(body);
        }
        Ok(Box::new(PausedBody {
            body,
            opened: Some(self.opened.clone()),
            resume: self.resume.clone(),
            received: 0,
        }))
    }

    fn list(&self, prefix: &str) -> io::Result<Listing<'_, Object>> {
        self.inner.list(prefix)
    }

    fn changed(&self, token: Option<&str>) -> io::Result<Changes<'_>> {
        self.inner.changed(token)
    }

    fn delete(&self, key: &str) -> io::Result<()> {
        self.inner.delete(key)
    }

    fn usage(&self) -> io::Result<Usage> {
        self.inner.usage()
    }
}

fn engine<S: ObjectStore>(pc: &Computer, drive: S, clock: Fake) -> Engine<S, impl Fn() -> i64> {
    Engine::new(
        pc.store.clone(),
        drive,
        move || clock.now(),
        pc.id().into(),
        Limits {
            reserve_bytes: 0,
            automatic_download_bytes: 0,
            ..Default::default()
        },
    )
    .unwrap()
}

fn flush<S: ObjectStore, C: Fn() -> i64>(engine: &mut Engine<S, C>) {
    engine.wake();
    engine
        .tick(Tick {
            flush: true,
            ..Default::default()
        })
        .unwrap();
}

#[test]
fn file_hands_off_from_lan_to_fake_drive_and_back_with_fake_hub() {
    let nodes = pair();
    let [a, b] = &nodes;
    let fake = Fake::default();
    let (drive_started, started) = flume::bounded(1);
    let (resume_drive, resume) = flume::bounded(1);
    let blob_reads = Arc::new(AtomicUsize::new(0));
    let mut sender = engine(a.pc(), fake.clone(), fake.clone());
    let mut receiver = engine(
        b.pc(),
        PausedDrive {
            inner: fake.clone(),
            opened: drive_started,
            resume,
            blob_reads: blob_reads.clone(),
        },
        fake.clone(),
    );
    let server = FakeHub::start();
    let ha = attach_test_hub(
        &mut sender,
        &server,
        &fake,
        a.pc().id(),
        a.pc().store.clone(),
    );
    let hb = attach_test_hub(
        &mut receiver,
        &server,
        &fake,
        b.pc().id(),
        b.pc().store.clone(),
    );
    let lan = Arc::new(RealLan {
        manager: b.pc().agent.manager.clone(),
        library: b.pc().library.clone(),
    });
    receiver.set_lan_files(Some(lan.clone()));

    a.pc().create_category("Routes");
    a.pc()
        .store
        .set_category_cloud(&a.pc().category("Routes").unwrap(), true)
        .unwrap();
    wait(
        "both devices joined the fake hub and know the collection",
        SYNC_LIMIT,
        || {
            ha.online(b.pc().id())
                && hb.online(a.pc().id())
                && a.pc().store.hub_has_changes().is_ok()
                && b.pc().category("Routes").is_some()
        },
    );
    // With both LAN endpoints down and no Drive tick, the hub alone delivers the note.
    fault_all(&nodes, Fault::Cut);
    a.pc().note("Routes", "fake hub while LAN is down");
    timed("fake hub delivers with LAN down", SYNC_LIMIT, || {
        find(&b.pc().store, "fake hub while LAN is down").is_some()
    });

    a.proxy.set(Fault::Healthy);
    wait("receiver reconnects to the source", SYNC_LIMIT, || {
        b.pc().connected(a.pc()) && a.pc().feed.has_listener(b.pc().id())
    });
    let bytes = file_bytes(44, 2 * 1024 * 1024);
    a.proxy.set(Fault::CutAfter(384 * 1024));
    let file = a.pc().file("Routes", "route-change.bin", &bytes);
    let uid = a.pc().store.cloud_item_uid(&file.id).unwrap().unwrap();
    timed("LAN was cut after writing a partial", SYNC_LIMIT, || {
        a.proxy.cut_finished() && !b.pc().connected(a.pc()) && partial_size(b.dir.path()) > 0
    });
    let saved = partial_size(b.dir.path());
    let begin = Instant::now();
    flush(&mut sender);
    // Upload runs through the production file worker.
    let key = format!("slipstream/v1/blob/{:x}", Sha256::digest(&bytes));
    wait("sender backed up the blob", SYNC_LIMIT, || {
        fake.keys().contains(&key)
    });
    flush(&mut receiver);
    let ticket = receiver.fetch_now([uid]);
    started
        .recv_timeout(SYNC_LIMIT)
        .expect("Drive began downloading after LAN failed");
    eprintln!(
        "simulator LAN failure to Drive bytes: {} ms",
        begin.elapsed().as_millis()
    );
    let drive_parts = simulator_file_parts(&receiver);
    assert_eq!(drive_parts.len(), 1);
    assert_eq!(fs::metadata(&drive_parts[0]).unwrap().len(), 64 * 1024);

    let epoch = lan.epoch();
    a.proxy.set(Fault::Healthy);
    let began = Instant::now();
    wait("LAN reappeared during the Drive read", SYNC_LIMIT, || {
        lan.epoch() != epoch && a.pc().ranges.lock().unwrap().contains(&saved)
    });
    resume_drive.send(()).unwrap();
    timed(
        "Drive yields to LAN and verifies the completed file",
        SYNC_LIMIT,
        || {
            ticket.all_here()
                && has_file(&b.pc().store, "route-change.bin", &bytes)
                && simulator_file_parts(&receiver).is_empty()
                && drained(&nodes)
        },
    );
    assert!(began.elapsed() < SYNC_LIMIT);
    assert_eq!(blob_reads.load(Ordering::Relaxed), 1);
    assert_eq!(snapshot(a.pc()), snapshot(b.pc()));
}

#[test]
fn drive_completion_discards_an_interrupted_lan_partial() {
    let nodes = pair();
    let [a, b] = &nodes;
    let fake = Fake::default();
    let mut sender = engine(a.pc(), fake.clone(), fake.clone());
    let mut receiver = engine(b.pc(), fake.clone(), fake.clone());
    receiver.set_lan_files(Some(Arc::new(RealLan {
        manager: b.pc().agent.manager.clone(),
        library: b.pc().library.clone(),
    })));
    let files = a.pc().create_category("Files");
    a.pc().store.set_category_cloud(&files, true).unwrap();
    wait("collection available for LAN pull", SYNC_LIMIT, || {
        b.pc().category("Files").is_some()
    });
    download_only(a, b);
    let bytes = file_bytes(70, 1024 * 1024);
    a.proxy.set(Fault::CutAfter(256 * 1024));
    let file = a.pc().file("Files", "drive-fallback.bin", &bytes);
    wait("LAN cut left a resumable prefix", SYNC_LIMIT, || {
        a.proxy.cut_finished() && partial_size(b.dir.path()) > 0
    });

    let key = format!("slipstream/v1/blob/{:x}", Sha256::digest(&bytes));
    flush(&mut sender);
    wait("Drive has the blob", SYNC_LIMIT, || {
        fake.keys().contains(&key)
    });
    flush(&mut receiver);
    let uid = a.pc().store.cloud_item_uid(&file.id).unwrap().unwrap();
    let ticket = receiver.fetch_now([uid]);
    timed(
        "Drive completion after LAN interruption",
        SYNC_LIMIT,
        || ticket.all_here() && has_file(&b.pc().store, "drive-fallback.bin", &bytes),
    );
    assert_eq!(snapshot(a.pc()), snapshot(b.pc()));
    assert!(
        drained(&nodes),
        "Drive installed the file but left a LAN partial"
    );
    assert!(simulator_file_parts(&receiver).is_empty());
}
