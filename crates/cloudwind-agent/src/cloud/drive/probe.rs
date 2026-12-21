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
use crate::cloud::{Engine, Limits, Tick};

const SMALL: [(&str, &[u8]); 3] = [
    ("probe/a", b"alpha"),
    ("probe/b", b"bravo"),
    ("probe/empty", b""),
];
const LARGE_KEY: &str = "probe/large";
const LARGE_BYTES: u64 = 20 * 1024 * 1024;
const VISIBILITY_WAIT: Duration = Duration::from_secs(90);

pub fn run(second_client: bool) -> io::Result<()> {
    let trace = std::env::var_os("SLIPSTREAM_DRIVE_PROBE_TRACE").is_some();
    TRACE.store(trace, Ordering::Relaxed);
    let credentials = Credentials::configured()
        .ok_or_else(|| io::Error::other("Configure the first Desktop OAuth client"))?;
    let second = if second_client {
        let id = std::env::var("SLIPSTREAM_GOOGLE_SECOND_CLIENT_ID").unwrap_or_default();
        let secret = std::env::var("SLIPSTREAM_GOOGLE_SECOND_CLIENT_SECRET").unwrap_or_default();
        let second = Credentials::new(id, secret)
            .filter(|second| second.id != credentials.id)
            .ok_or_else(|| io::Error::other("Configure a different second Desktop OAuth client"))?;
        Some(second)
    } else {
        None
    };
    let temp = tempfile::tempdir()?;
    let shelf = super::SqliteStore::open_in_state_dir(temp.path()).map_err(super::db)?;
    let shelf = std::sync::Arc::new(shelf);
    let namespace = format!("slipstream-probe-{}", auth::random_string()?);
    let first = sign_in(credentials)?;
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
    let result = exercise(&drive, observer.as_ref()).and_then(|()| two_computers(&first));
    match (result, cleanup(&drive)) {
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
    println!("Complete Google Drive sign-in in the browser.");
    sign_in
        .start_sign_in()?
        .join()
        .map_err(|_| io::Error::other("The sign-in worker failed"))??;
    Ok(sign_in)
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
    let mut source = tempfile::tempfile()?;
    io::copy(&mut io::repeat(0x72).take(LARGE_BYTES), &mut source)?;
    let started = Instant::now();
    drive.put(
        LARGE_KEY,
        Upload {
            bytes: LARGE_BYTES,
            reader: &mut source,
        },
    )?;
    speed("Uploaded", started);

    let keys: BTreeSet<_> = SMALL
        .map(|(key, _)| key)
        .into_iter()
        .chain([LARGE_KEY])
        .collect();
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
        println!("The second OAuth client listed and read all four objects.");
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
    let offset = 1234;
    let mut verify = RepeatCheck { bytes: 0 };
    let started = Instant::now();
    io::copy(&mut drive.get(LARGE_KEY, offset)?, &mut verify)?;
    speed("Downloaded", started);
    if verify.bytes != LARGE_BYTES - offset {
        return Err(invalid("The ranged Drive download was incomplete"));
    }
    Ok(())
}

fn speed(what: &str, started: Instant) {
    let seconds = started.elapsed().as_secs_f64();
    println!(
        "{what} 20 MiB in {seconds:.1} s ({:.0} Mbit/s)",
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

fn cleanup(drive: &Drive) -> io::Result<()> {
    let mut failure = None;
    for key in SMALL.map(|(key, _)| key).into_iter().chain([LARGE_KEY]) {
        if let Err(error) = drive.delete(key) {
            failure.get_or_insert(error);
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
        let keys = drives[0]
            .list("")?
            .map(|object| object.map(|object| object.key))
            .collect::<io::Result<Vec<_>>>()?;
        println!("Removing {} test files.", keys.len());
        for key in keys {
            drives[0].delete(&key)?;
        }
        drives.iter().try_for_each(clean_layout)
    })();
    result.and(clean)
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
    first.tick(flush)?;
    until("Backed up a collection, a note and a 3 MB file", || {
        Ok(first.tick(Tick::default())?.backed_up == 2)
    })?;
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
    let ticket = second.fetch_now([uid]);
    until(
        "Downloaded the selected 3 MB file",
        || Ok(ticket.finished()),
    )?;
    anyhow::ensure!(ticket.all_here(), "The selected file did not arrive");
    let item = items(b)?
        .into_iter()
        .find(|item| matches!(item.payload, Payload::Text(_)))
        .ok_or_else(|| anyhow::anyhow!("The note is missing"))?;
    b.update_item(&item.id, Some("edited on two".into()), None)?;
    until("An edit on the second computer reached the first", || {
        second.tick(flush)?;
        first.tick(flush)?;
        has_text(a, "edited on two")
    })?;
    let item = items(a)?
        .into_iter()
        .find(|item| matches!(item.payload, Payload::Text(_)))
        .ok_or_else(|| anyhow::anyhow!("The note is missing"))?;
    a.delete(&item.id)?;
    until(
        "A deletion on the first computer reached the second",
        || {
            first.tick(flush)?;
            second.tick(flush)?;
            Ok(!has_text(b, "edited on two")?)
        },
    )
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
