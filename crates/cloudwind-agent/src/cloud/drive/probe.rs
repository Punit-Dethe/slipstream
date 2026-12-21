use std::{
    collections::BTreeSet,
    io::{self, Cursor, Read, Write},
    path::PathBuf,
    sync::{atomic::Ordering, Arc},
    thread,
    time::{Duration, Instant},
};

use cloudwind_shelf_core::{ItemStore, Lane, NewItem, Origin, Payload, Query};

use super::{
    auth::{self, Credentials, Endpoints},
    http::{invalid, Http, TRACE},
    Change, Drive, ObjectStore, SignIn, SignInState, SqliteStore, Upload, FOLDER_KEY, README_KEY,
};
use crate::cloud::{wire::item_bucket, Engine, Limits, Tick};

const SMALL: [(&str, &[u8]); 3] = [
    ("probe/a", b"alpha"),
    ("probe/b", b"bravo"),
    ("probe/empty", b""),
];
const LARGE_KEY: &str = "probe/large";
const LARGE_BYTES: u64 = 100 * 1024 * 1024;
const VISIBILITY_WAIT: Duration = Duration::from_secs(25);

pub fn run(part: &str, second_client: bool) -> io::Result<()> {
    let trace = std::env::var_os("SLIPSTREAM_DRIVE_PROBE_TRACE").is_some();
    TRACE.store(trace, Ordering::Relaxed);
    let credentials = Credentials::configured()
        .ok_or_else(|| io::Error::other("Configure the first Desktop OAuth client"))?;
    let first = sign_in(credentials)?;
    if part == "edits" {
        return two_computers(&first);
    }
    let second = if second_client {
        let id = std::env::var("SLIPSTREAM_GOOGLE_SECOND_CLIENT_ID").unwrap_or_default();
        let secret = std::env::var("SLIPSTREAM_GOOGLE_SECOND_CLIENT_SECRET").unwrap_or_default();
        let second = Credentials::new(id, secret)
            .filter(|second| second.id != first.credentials.id)
            .ok_or_else(|| io::Error::other("Configure a different second Desktop OAuth client"))?;
        Some(second)
    } else {
        None
    };
    let temp = tempfile::tempdir()?;
    let shelf = super::SqliteStore::open_in_state_dir(temp.path()).map_err(super::db)?;
    let shelf = std::sync::Arc::new(shelf);
    let namespace = format!("slipstream-probe-{}", auth::random_string()?);
    let drive = Drive::with_namespace(first.clone(), shelf.clone(), namespace.clone())?;
    let observer = if let Some(second) = second {
        let second = sign_in(second)?;
        if first.binding()?.1 != second.binding()?.1 {
            return Err(io::Error::other(
                "Choose the same Google account for both clients",
            ));
        }
        Some(Drive::with_namespace(second, shelf, namespace)?)
    } else {
        None
    };
    let result = match part {
        "contract" => exercise(&drive, observer.as_ref()),
        "files" => many_files(&drive),
        "large" => large_file(&drive),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Unknown probe part",
        )),
    };
    match (result, cleanup(&drive, part)) {
        (Ok(()), cleanup) => cleanup,
        (Err(error), Ok(())) => Err(error),
        (Err(error), Err(cleanup)) => Err(io::Error::other(format!(
            "{error}. Probe cleanup also failed: {cleanup}"
        ))),
    }
}

fn sign_in(credentials: Credentials) -> io::Result<std::sync::Arc<SignIn>> {
    // Repeated measurements can keep one sealed sign-in instead of asking every time.
    let vault = std::env::var_os("SLIPSTREAM_DRIVE_PROBE_STATE")
        .map(|dir| PathBuf::from(dir).join("google-drive.sealed"));
    let sign_in = SignIn::with_config(credentials, Endpoints::default(), Http::default(), vault)?;
    if matches!(sign_in.state(), SignInState::SignedIn { .. }) {
        return Ok(sign_in);
    }
    Err(io::Error::new(
        io::ErrorKind::NotConnected,
        "The probe requires a saved Google Drive sign-in",
    ))
}

fn exercise(drive: &Drive, observer: Option<&Drive>) -> io::Result<()> {
    let mut checkpoint = begin(drive)?;
    let mut cross_checkpoint = observer.map(begin).transpose()?;
    let (key, data) = SMALL[0];
    drive.put(
        key,
        Upload {
            bytes: data.len() as u64,
            reader: &mut Cursor::new(data),
        },
    )?;
    let started = Instant::now();
    let measured = wait_for(drive, &mut checkpoint, false, &BTreeSet::from([key]))?;
    println!(
        "First object visible in changed after {:?}",
        measured.duration_since(started)
    );
    for &(key, data) in &SMALL[1..] {
        drive.put(
            key,
            Upload {
                bytes: data.len() as u64,
                reader: &mut Cursor::new(data),
            },
        )?;
    }
    let keys: BTreeSet<_> = SMALL.map(|(key, _)| key).into_iter().collect();
    let remaining = keys
        .iter()
        .copied()
        .filter(|key| *key != SMALL[0].0)
        .collect();
    wait_for(drive, &mut checkpoint, false, &remaining)?;
    check_listing_and_downloads(drive, &keys)?;
    if let (Some(observer), Some(cross_checkpoint)) = (observer, &mut cross_checkpoint) {
        wait_for(observer, cross_checkpoint, false, &keys).map_err(|error| {
            io::Error::new(
                error.kind(),
                "The second client did not observe all probe objects",
            )
        })?;
        check_listing_and_downloads(observer, &keys)?;
        println!("The second OAuth client listed and read all three objects.");
    }
    let mut tail = Vec::new();
    drive.get(SMALL[0].0, 2)?.read_to_end(&mut tail)?;
    if tail != SMALL[0].1[2..] {
        return Err(invalid("A ranged Drive download did not match"));
    }
    for key in &keys {
        drive.delete(key)?;
    }
    wait_for(drive, &mut checkpoint, true, &keys)?;
    Ok(())
}

fn begin(drive: &Drive) -> io::Result<String> {
    let changes = drive.changed(None)?;
    if changes.entries.into_iter().next().transpose()?.is_some() {
        return Err(invalid("The probe namespace was unexpectedly occupied"));
    }
    Ok(changes.token)
}

fn wait_for(
    drive: &Drive,
    checkpoint: &mut String,
    deletes: bool,
    keys: &BTreeSet<&str>,
) -> io::Result<Instant> {
    let deadline = Instant::now() + VISIBILITY_WAIT;
    let mut observed = BTreeSet::new();
    loop {
        let changes = drive.changed(Some(checkpoint))?;
        for entry in changes.entries {
            match entry? {
                Change::Delete(key) if deletes => {
                    observed.insert(key);
                }
                Change::Put(object) if !deletes => {
                    observed.insert(object.key);
                }
                _ => {}
            }
        }
        *checkpoint = changes.token;
        if keys.iter().all(|key| observed.contains(*key)) {
            return Ok(Instant::now());
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Timed out waiting for the Drive change feed",
            ));
        }
        thread::sleep(Duration::from_secs(1));
    }
}

fn check_listing_and_downloads(drive: &Drive, keys: &BTreeSet<&str>) -> io::Result<()> {
    let deadline = Instant::now() + VISIBILITY_WAIT;
    loop {
        let listed = drive
            .list("probe/")?
            .map(|object| object.map(|object| object.key))
            .collect::<io::Result<BTreeSet<_>>>()?;
        if keys.iter().all(|key| listed.contains(*key)) {
            break;
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Timed out waiting for a Drive listing",
            ));
        }
        thread::sleep(Duration::from_secs(1));
    }
    for (key, bytes) in SMALL {
        let mut actual = Vec::new();
        drive
            .get(key, 0)?
            .take(bytes.len() as u64 + 1)
            .read_to_end(&mut actual)?;
        if actual != bytes {
            return Err(invalid("A small Drive download did not match"));
        }
    }
    Ok(())
}

fn large_file(drive: &Drive) -> io::Result<()> {
    begin(drive)?;
    drive.put_new(
        "probe/warm",
        Upload {
            bytes: 1,
            reader: &mut Cursor::new([0x23]),
        },
    )?;
    let mut source = tempfile::tempfile()?;
    io::copy(&mut io::repeat(0x72).take(LARGE_BYTES), &mut source)?;
    let started = Instant::now();
    drive.put_new(
        LARGE_KEY,
        Upload {
            bytes: LARGE_BYTES,
            reader: &mut source,
        },
    )?;
    speed("Uploaded", started);

    let started = Instant::now();
    let mut verify = RepeatCheck { bytes: 0 };
    io::copy(&mut drive.get(LARGE_KEY, 0)?, &mut verify)?;
    speed("Downloaded", started);
    if verify.bytes != LARGE_BYTES {
        return Err(invalid("The Drive download was incomplete"));
    }
    Ok(())
}

fn many_files(drive: &Drive) -> io::Result<()> {
    begin(drive)?;
    let warm = [0x23; 1];
    drive.put_new(
        "probe/warm",
        Upload {
            bytes: 1,
            reader: &mut Cursor::new(warm),
        },
    )?;
    let size = 3 * 1024 * 1024;
    let mut source = tempfile::tempfile()?;
    io::copy(&mut io::repeat(0x72).take(size), &mut source)?;
    let started = Instant::now();
    drive.put_new(
        "probe/warm-3m",
        Upload {
            bytes: size,
            reader: &mut source,
        },
    )?;
    println!(
        "Warm 3 MiB upload: {:.2} s",
        started.elapsed().as_secs_f64()
    );
    let started = Instant::now();
    let mut verify = RepeatCheck { bytes: 0 };
    io::copy(&mut drive.get("probe/warm-3m", 0)?, &mut verify)?;
    if verify.bytes != size {
        return Err(invalid("The warm download was incomplete"));
    }
    println!(
        "Warm 3 MiB download: {:.2} s",
        started.elapsed().as_secs_f64()
    );
    let body = vec![0xc2; 200 * 1024];
    let started = Instant::now();
    for batch in (0..20).collect::<Vec<_>>().chunks(4) {
        crate::cloud::parallel(batch.to_vec(), |i| {
            drive.put_new(
                &format!("probe/files/{i}"),
                Upload {
                    bytes: body.len() as u64,
                    reader: &mut Cursor::new(&body),
                },
            )
        })
        .into_iter()
        .collect::<io::Result<Vec<_>>>()?;
    }
    println!(
        "Uploaded 20 x 200 KiB in {:.2} s",
        started.elapsed().as_secs_f64()
    );
    Ok(())
}

fn speed(what: &str, started: Instant) {
    let seconds = started.elapsed().as_secs_f64();
    println!(
        "{what} 100 MiB in {seconds:.1} s ({:.0} Mbit/s)",
        LARGE_BYTES as f64 * 8.0 / 1e6 / seconds
    );
}

struct RepeatCheck {
    bytes: u64,
}

impl Write for RepeatCheck {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if !buf.iter().all(|&byte| byte == 0x72) {
            return Err(invalid("The ranged Drive download did not match"));
        }
        self.bytes += buf.len() as u64;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn cleanup(drive: &Drive, part: &str) -> io::Result<()> {
    let keys = match part {
        "contract" => SMALL.into_iter().map(|(key, _)| key.to_owned()).collect(),
        "large" => vec![LARGE_KEY.to_owned(), "probe/warm".to_owned()],
        "files" => ["probe/warm".to_owned(), "probe/warm-3m".to_owned()]
            .into_iter()
            .chain((0..20).map(|i| format!("probe/files/{i}")))
            .collect::<Vec<_>>(),
        _ => Vec::new(),
    };
    let mut failure = None;
    for batch in keys.chunks(4) {
        for result in crate::cloud::parallel(batch.to_vec(), |key| {
            if let Some(row) = drive.index.reservation(&key).map_err(super::db)? {
                if drive
                    .metadata(&row.id)?
                    .is_some_and(|file| drive.matches(&file, &key))
                {
                    return drive.purge_id(&row.id);
                }
            }
            Ok(())
        }) {
            if let Err(err) = result {
                failure.get_or_insert(err);
            }
        }
    }
    if let Err(error) = clean_layout(drive) {
        failure.get_or_insert(error);
    }
    failure.map_or(Ok(()), Err)
}

fn clean_layout(drive: &Drive) -> io::Result<()> {
    for key in [README_KEY, FOLDER_KEY] {
        let Some(row) = drive.index.reservation(key).map_err(super::db)? else {
            continue;
        };
        let Some(file) = drive.metadata(&row.id)? else {
            continue;
        };
        if !drive.matches(&file, key) {
            return Err(invalid("A probe file changed before cleanup"));
        }
        if key == FOLDER_KEY {
            let mut occupied = false;
            drive.walk_files(
                &format!("'{}' in parents and trashed = false", row.id),
                |files| {
                    for file in files {
                        occupied |= drive.metadata(&file.id)?.is_some_and(|f| !f.trashed);
                    }
                    Ok(())
                },
            )?;
            if occupied {
                return Err(io::Error::other(
                    "The probe folder still has files. It was left on Drive.",
                ));
            }
        }
        drive.purge_id(&row.id)?;
    }
    Ok(())
}

/// Runs the whole sync engine as two computers with their own temporary libraries.
fn two_computers(auth: &Arc<SignIn>) -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let namespace = format!("slipstream-probe-{}", auth::random_string()?);
    let open = |device: u64| -> io::Result<Arc<SqliteStore>> {
        let shelf = SqliteStore::open_in_state_dir(&temp.path().join(device.to_string()))
            .map_err(super::db)?;
        shelf
            .library_set_device(&format!("{device:016x}{}", "0".repeat(48)))
            .map_err(super::db)?;
        Ok(Arc::new(shelf))
    };
    let shelves = [open(1)?, open(2)?];
    let result = share(auth, &namespace, &shelves).map_err(io::Error::other);
    let clean = (|| {
        let drives = shelves
            .iter()
            .map(|shelf| Drive::with_namespace(auth.clone(), shelf.clone(), namespace.clone()))
            .collect::<io::Result<Vec<_>>>()?;
        let mut objects = std::collections::BTreeMap::new();
        drives[0].walk_files(&drives[0].query(None, true), |files| {
            for file in files {
                if let Some(key) = file
                    .key()
                    .filter(|&key| key != FOLDER_KEY && key != README_KEY)
                {
                    if drives[0].matches(&file, key) {
                        let key = key.to_owned();
                        objects.insert(file.id, key);
                    }
                }
            }
            Ok(())
        })?;
        for (drive, shelf) in drives.iter().zip(shelves) {
            for write in shelf.cloud_writes().map_err(super::db)? {
                if let Some(row) = drive.index.reservation(&write.key).map_err(super::db)? {
                    objects.insert(row.id, write.key);
                }
            }
        }
        let objects = objects.into_iter().collect::<Vec<_>>();
        println!("Removing {} test files.", objects.len());
        let mut failure = None;
        for batch in objects.chunks(4) {
            for result in crate::cloud::parallel(batch.to_vec(), |(id, key)| {
                if drives[0]
                    .metadata(&id)?
                    .is_some_and(|file| drives[0].matches(&file, &key))
                {
                    drives[0].purge_id(&id)?;
                }
                Ok::<_, io::Error>(())
            }) {
                if let Err(err) = result {
                    failure.get_or_insert(err);
                }
            }
        }
        for drive in &drives {
            if let Err(err) = clean_layout(drive) {
                failure.get_or_insert(err);
            }
        }
        failure.map_or(Ok(()), Err)
    })();
    match (result, clean) {
        (Ok(()), clean) => clean,
        (Err(err), Ok(())) => Err(err),
        (Err(err), Err(clean)) => Err(io::Error::other(format!(
            "{err}. Probe cleanup also failed: {clean}"
        ))),
    }
}

fn share(
    auth: &Arc<SignIn>,
    namespace: &str,
    [a, b]: &[Arc<SqliteStore>; 2],
) -> anyhow::Result<()> {
    let engine = |shelf: &Arc<SqliteStore>, name: &str| {
        Engine::new(
            shelf.clone(),
            Drive::with_namespace(auth.clone(), shelf.clone(), namespace.into())?,
            || cloudwind_shelf_core::now_secs() as i64,
            name.into(),
            Limits {
                automatic_download_bytes: 0,
                ..Limits::default()
            },
        )
    };
    let (mut first, mut second) = (engine(a, "probe-1")?, engine(b, "probe-2")?);
    let flush = Tick {
        flush: true,
        ..Tick::default()
    };
    let items = |shelf: &SqliteStore| shelf.try_list(&Query::All, 10, 0);
    let has_text = |shelf: &SqliteStore, text: &str| -> anyhow::Result<bool> {
        Ok(items(shelf)?
            .iter()
            .any(|item| matches!(&item.payload, Payload::Text(value) if value == text)))
    };

    let collection = a
        .sync_create_category(&format!("probe-{:032x}", 1), "Probe", None)?
        .category
        .id;
    let origin = || Origin::pc(None);
    let now = cloudwind_shelf_core::now_secs();
    let note = NewItem::from_text(Lane::Clipboard, "written on one", origin(), now);
    a.insert_with_status(note.in_category(Some(collection.clone())), false)?;
    let size = 3 * 1024 * 1024;
    let (path, hash) =
        a.write_owned_file_from("probe.pdf", &mut io::repeat(0x51).take(size), size)?;
    let file = NewItem::from_file(
        Lane::Clipboard,
        path,
        size,
        "application/pdf",
        Some(hash),
        origin(),
        now,
    );
    a.insert_with_status(file.in_category(Some(collection)), false)?;

    // Asking to sync now pauses file transfers so small changes go first, as the app will.
    let backup = Instant::now();
    first.tick(flush)?;
    until("Backed up a collection, a note and a 3 MB file", || {
        Ok(first.tick(Tick::default())?.backed_up == 2)
    })?;
    println!(
        "Initial backup including state publication: {:.2} s",
        backup.elapsed().as_secs_f64()
    );
    until("A second, empty computer received the note", || {
        second.tick(flush)?;
        has_text(b, "written on one")
    })?;
    let remote = items(b)?
        .into_iter()
        .find(|item| matches!(item.payload, Payload::File { .. }));
    let uid = match remote {
        Some(item) => b.cloud_item_uid(&item.id)?,
        None => {
            // A file that is only in the cloud is not a visible library item yet.
            let mut after = String::new();
            loop {
                let Some(row) = b.cloud_next_record(1, &after)? else {
                    break None;
                };
                if b.cloud_pending_item(&row.uid)?.is_some() {
                    break Some(row.uid);
                }
                after = row.uid;
            }
        }
    }
    .ok_or_else(|| anyhow::anyhow!("The second computer does not know the file"))?;
    let download = Instant::now();
    let ticket = second.fetch_now([uid]);
    while !ticket.finished() {
        anyhow::ensure!(
            download.elapsed() < VISIBILITY_WAIT,
            "The selected file timed out"
        );
        thread::sleep(Duration::from_millis(20));
    }
    anyhow::ensure!(ticket.all_here(), "The selected file did not arrive");
    println!(
        "3 MiB requested to installed: {:.2} s",
        download.elapsed().as_secs_f64()
    );
    let bucket_of =
        |shelf: &SqliteStore, item: &cloudwind_shelf_core::Item| -> anyhow::Result<u8> {
            let uid = shelf
                .cloud_item_uid(&item.id)?
                .ok_or_else(|| anyhow::anyhow!("The note has no sync identity"))?;
            Ok(item_bucket(&uid))
        };
    let edit = |shelf: &SqliteStore, text| -> anyhow::Result<u8> {
        let item = items(shelf)?
            .into_iter()
            .find(|item| matches!(item.payload, Payload::Text(_)))
            .ok_or_else(|| anyhow::anyhow!("The note is missing"))?;
        let bucket = bucket_of(shelf, &item)?;
        shelf.update_item(&item.id, Some(String::from(text)), None)?;
        Ok(bucket)
    };
    let bucket = edit(b, "edited on two")?;
    measure_change(
        "B to A edit",
        b,
        bucket,
        || second.tick(flush),
        || {
            first.wake();
            first.tick(Tick::default())
        },
        || has_text(a, "edited on two"),
    )?;
    let bucket = edit(a, "edited on one")?;
    measure_change(
        "A to B edit",
        a,
        bucket,
        || first.tick(flush),
        || {
            second.wake();
            second.tick(Tick::default())
        },
        || has_text(b, "edited on one"),
    )?;
    let item = items(a)?
        .into_iter()
        .find(|item| matches!(item.payload, Payload::Text(_)))
        .ok_or_else(|| anyhow::anyhow!("The note is missing"))?;
    let bucket = bucket_of(a, &item)?;
    a.delete(&item.id)?;
    measure_change(
        "A to B deletion",
        a,
        bucket,
        || first.tick(flush),
        || {
            second.wake();
            second.tick(Tick::default())
        },
        || Ok(!has_text(b, "edited on one")?),
    )?;
    second.tick(flush)?;
    Ok(())
}

fn measure_change(
    label: &str,
    source: &SqliteStore,
    bucket: u8,
    publish: impl FnOnce() -> anyhow::Result<crate::cloud::Status> + Send,
    mut receive: impl FnMut() -> anyhow::Result<crate::cloud::Status>,
    visible: impl Fn() -> anyhow::Result<bool> + Sync,
) -> anyhow::Result<()> {
    let active = || -> anyhow::Result<Option<String>> {
        Ok(source
            .cloud_writes()?
            .into_iter()
            .find(|write| write.phase == 1 && write.bucket == bucket)
            .map(|write| write.key))
    };
    let previous = active()?;
    let started = Instant::now();
    thread::scope(|scope| -> anyhow::Result<()> {
        let upload = scope.spawn(publish);
        while active()? == previous {
            if upload.is_finished() && active()? == previous {
                upload.join().map_err(|_| invalid("Publication failed"))??;
                anyhow::bail!("{label} did not publish a state file");
            }
            anyhow::ensure!(
                started.elapsed() < VISIBILITY_WAIT,
                "{label} publication timed out"
            );
            thread::sleep(Duration::from_millis(10));
        }
        let published = Instant::now();
        println!(
            "{label} published: {:.2} s",
            published.duration_since(started).as_secs_f64()
        );
        let visible = &visible;
        let monitor = scope.spawn(move || -> anyhow::Result<Instant> {
            while !visible()? {
                anyhow::ensure!(
                    published.elapsed() < VISIBILITY_WAIT,
                    "{label} did not arrive"
                );
                thread::sleep(Duration::from_millis(10));
            }
            Ok(Instant::now())
        });
        until("Receiving pass finished", || {
            receive()?;
            visible()
        })?;
        let seen = monitor
            .join()
            .map_err(|_| invalid("Visibility monitor failed"))??;
        println!(
            "{label} seen after publication: {:.2} s",
            seen.duration_since(published).as_secs_f64()
        );
        println!(
            "{label} total until seen: {:.2} s",
            seen.duration_since(started).as_secs_f64()
        );
        upload.join().map_err(|_| invalid("Publication failed"))??;
        Ok(())
    })
}

fn until(what: &str, mut done: impl FnMut() -> anyhow::Result<bool>) -> anyhow::Result<()> {
    let start = Instant::now();
    while !done()? {
        anyhow::ensure!(start.elapsed() < VISIBILITY_WAIT, "Timed out: {what}");
        thread::sleep(Duration::from_millis(500));
    }
    println!("{what}: {:.1} s", start.elapsed().as_secs_f64());
    Ok(())
}
