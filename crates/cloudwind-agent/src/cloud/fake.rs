use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Cursor, Read, SeekFrom},
    sync::{Arc, Mutex},
};

use super::*;

type JournalEntry = (String, Option<Object>);

#[derive(Clone)]
struct Bytes(Arc<Vec<u8>>);

impl AsRef<[u8]> for Bytes {
    fn as_ref(&self) -> &[u8] {
        self.0.as_slice()
    }
}

#[derive(Default)]
struct Data {
    now: i64,
    history: Vec<JournalEntry>,
    objects: BTreeMap<String, (Object, Arc<Vec<u8>>)>,
    partial: BTreeMap<String, Vec<u8>>,
    uploads: usize,
    operations: usize,
    fault: Option<(usize, Fault)>,
    put_fault: Option<Fault>,
    put_faults: BTreeMap<String, Vec<Fault>>,
    get_faults: BTreeMap<String, Vec<Fault>>,
    duplicate: bool,
    reverse: bool,
    delay: usize,
    quota: Option<u64>,
    offsets: Vec<u64>,
    /// How long a download takes, how many run now, and how many began with no other running.
    slow: std::time::Duration,
    reading: usize,
    alone: usize,
}

#[derive(Clone, Copy, Debug)]
pub enum Fault {
    Fail,
    NetworkDown,
    NotConnected,
    ReadNetworkDown,
    /// Not there, as when its owner replaces it at that moment.
    Missing,
    Cut(usize),
    CorruptPut,
    CrashBefore,
    CrashAfter,
}

#[derive(Clone, Default)]
pub struct Fake(Arc<Mutex<Data>>);

impl Fake {
    pub fn now(&self) -> i64 {
        self.0.lock().unwrap().now
    }

    pub fn advance(&self, seconds: i64) {
        self.0.lock().unwrap().now += seconds;
    }

    pub fn disorder(&self, delay: usize, duplicate: bool, reverse: bool) {
        let mut data = self.0.lock().unwrap();
        data.delay = delay;
        data.duplicate = duplicate;
        data.reverse = reverse;
    }

    pub fn fault(&self, nth_operation: usize, fault: Fault) {
        let mut data = self.0.lock().unwrap();
        data.fault = Some((data.operations + nth_operation, fault));
    }

    pub fn next_put_fault(&self, fault: Fault) {
        self.0.lock().unwrap().put_fault = Some(fault);
    }

    pub fn file_fault(&self, key: &str, upload: bool, fault: Fault) {
        let mut data = self.0.lock().unwrap();
        if upload {
            &mut data.put_faults
        } else {
            &mut data.get_faults
        }
        .entry(key.to_owned())
        .or_default()
        .push(fault);
    }

    /// Replaces stored bytes behind the engine's back, as disk damage or a person could.
    pub fn damage(&self, key: &str, bytes: &[u8]) {
        self.0.lock().unwrap().objects.remove(key).unwrap();
        self.put(
            key,
            Upload {
                bytes: bytes.len() as u64,
                reader: &mut Cursor::new(bytes),
            },
        )
        .unwrap();
    }

    pub fn slow_downloads(&self, each: std::time::Duration) {
        let mut data = self.0.lock().unwrap();
        data.slow = each;
        data.alone = 0;
    }

    pub fn downloads_alone(&self) -> usize {
        self.0.lock().unwrap().alone
    }

    pub fn quota(&self, limit: Option<u64>) {
        self.0.lock().unwrap().quota = limit;
    }

    pub(super) fn operations(&self) -> usize {
        self.0.lock().unwrap().operations
    }

    pub fn uploads(&self) -> usize {
        self.0.lock().unwrap().uploads
    }

    pub fn keys(&self) -> Vec<String> {
        self.0.lock().unwrap().objects.keys().cloned().collect()
    }

    pub fn offsets(&self) -> Vec<u64> {
        self.0.lock().unwrap().offsets.clone()
    }

    fn begin(&self) -> io::Result<(std::sync::MutexGuard<'_, Data>, Option<Fault>)> {
        let mut data = self.0.lock().unwrap();
        data.operations += 1;
        let mut fault = None;
        if data
            .fault
            .is_some_and(|(count, _)| count == data.operations)
        {
            fault = data.fault.take().map(|(_, fault)| fault);
        }
        match fault {
            Some(Fault::Fail) => Err(io::Error::other("fake store failure")),
            Some(Fault::NetworkDown) => Err(io::Error::from(io::ErrorKind::NetworkDown)),
            Some(Fault::NotConnected) => Err(io::Error::from(io::ErrorKind::NotConnected)),
            Some(Fault::CrashBefore) => {
                drop(data);
                panic!("fake caller crash");
            }
            _ => Ok((data, fault)),
        }
    }

    fn end<T>(&self, data: std::sync::MutexGuard<'_, Data>, fault: Option<Fault>, value: T) -> T {
        drop(data);
        if matches!(fault, Some(Fault::CrashAfter)) {
            panic!("fake caller crash");
        }
        value
    }
}

impl ObjectStore for Fake {
    fn put(&self, key: &str, stream: Upload<'_>) -> io::Result<Object> {
        let (mut data, fault) = self.begin()?;
        let fault = data
            .put_faults
            .get_mut(key)
            .and_then(Vec::pop)
            .or_else(|| data.put_fault.take())
            .or(fault);
        if matches!(fault, Some(Fault::CrashBefore)) {
            drop(data);
            panic!("fake caller crash");
        }
        if matches!(fault, Some(Fault::Fail)) {
            return Err(io::Error::other("fake upload failure"));
        }
        if matches!(fault, Some(Fault::NetworkDown)) {
            return Err(io::Error::from(io::ErrorKind::NetworkDown));
        }
        // Like Drive, an existing object is kept. Replacing it takes a delete first.
        if let Some((object, _)) = data.objects.get(key) {
            return if object.bytes == stream.bytes {
                Ok(object.clone())
            } else {
                Err(io::Error::from(io::ErrorKind::AlreadyExists))
            };
        }
        let mut body = data.partial.remove(key).unwrap_or_default();
        let resumed = body.len() as u64;
        data.offsets.push(resumed);
        drop(data);
        let transferred = (|| -> io::Result<()> {
            stream.reader.seek(SeekFrom::Start(resumed))?;
            if let Some(Fault::Cut(bytes)) = fault {
                stream.reader.take(bytes as u64).read_to_end(&mut body)?;
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
            }
            while (body.len() as u64) < stream.bytes {
                let take = CHUNK_BYTES.min((stream.bytes - body.len() as u64) as usize);
                if stream.reader.take(take as u64).read_to_end(&mut body)? != take {
                    return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
                }
            }
            Ok(())
        })();
        let mut data = self.0.lock().unwrap();
        if let Err(err) = transferred {
            data.partial.insert(key.into(), body);
            return Err(err);
        }
        let bytes = body.len() as u64;
        let used = data
            .objects
            .values()
            .map(|(object, _)| object.bytes)
            .sum::<u64>();
        let replacing = data.objects.get(key).map_or(0, |(old, _)| old.bytes);
        if data
            .quota
            .is_some_and(|quota| used - replacing + bytes > quota)
        {
            return Err(io::Error::from(io::ErrorKind::StorageFull));
        }
        let sha256 = if matches!(fault, Some(Fault::CorruptPut)) {
            body[0] ^= 1;
            Some(format!("{:x}", Sha256::digest(&body)))
        } else {
            None
        };
        let object = Object {
            key: key.into(),
            bytes,
            modified: data.now,
            sha256,
        };
        let entry = (object.clone(), Arc::new(body));
        data.objects.insert(key.into(), entry.clone());
        data.history.push((key.into(), Some(object.clone())));
        data.uploads += 1;
        Ok(self.end(data, fault, object))
    }

    fn get(&self, key: &str, offset: u64) -> io::Result<Box<dyn Read + Send>> {
        let slow = {
            let mut data = self.0.lock().unwrap();
            data.alone += usize::from(data.reading == 0);
            data.reading += 1;
            data.slow
        };
        if !slow.is_zero() {
            std::thread::sleep(slow);
        }
        self.0.lock().unwrap().reading -= 1;
        let (mut data, fault) = self.begin()?;
        let fault = data.get_faults.get_mut(key).and_then(Vec::pop).or(fault);
        if matches!(fault, Some(Fault::NetworkDown)) {
            return Err(io::Error::from(io::ErrorKind::NetworkDown));
        }
        if matches!(fault, Some(Fault::Fail)) {
            return Err(io::Error::other("fake download failure"));
        }
        let Some((_, contents)) = data
            .objects
            .get(key)
            .cloned()
            .filter(|_| !matches!(fault, Some(Fault::Missing)))
        else {
            return Err(io::Error::from(io::ErrorKind::NotFound));
        };
        data.offsets.push(offset);
        let mut cursor = Cursor::new(Bytes(contents));
        cursor.set_position(offset);
        struct Disconnected;
        impl Read for Disconnected {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::from(io::ErrorKind::NetworkDown))
            }
        }
        let result: Box<dyn Read + Send> = match fault {
            Some(Fault::Cut(n)) => Box::new(cursor.take(n as u64)),
            Some(Fault::ReadNetworkDown) => Box::new(Disconnected),
            _ => Box::new(cursor),
        };
        Ok(self.end(data, fault, result))
    }

    fn list(&self, prefix: &str) -> io::Result<Listing<'_, Object>> {
        let (data, fault) = self.begin()?;
        let cut = data.history.len().saturating_sub(data.delay);
        let mut listing = BTreeMap::new();
        for (key, value) in &data.history[..cut] {
            if key.starts_with(prefix) {
                if let Some(object) = value {
                    listing.insert(key, object.clone());
                } else {
                    listing.remove(key);
                }
            }
        }
        let listing = disorder(
            listing.into_values().collect(),
            data.duplicate,
            data.reverse,
        );
        Ok(self.end(data, fault, Box::new(listing.into_iter().map(Ok))))
    }

    fn changed(&self, token: Option<&str>) -> io::Result<Changes<'_>> {
        let (data, fault) = self.begin()?;
        // Bootstrap must include the complete initial cut. Incremental publication can lag.
        let start = token.and_then(|token| token.parse::<usize>().ok());
        let full = start.is_none_or(|start| start > data.history.len());
        let end = if full {
            data.history.len()
        } else {
            data.history
                .len()
                .saturating_sub(data.delay)
                .max(start.unwrap())
        };
        let start = if full { 0 } else { start.unwrap() };
        let changed: BTreeSet<_> = data.history[start..end]
            .iter()
            .map(|(key, _)| key)
            .collect();
        let mut entries = Vec::new();
        let mut seen = BTreeSet::new();
        for (key, entry) in data.history[..end].iter().rev() {
            if changed.contains(key) && seen.insert(key) {
                match entry {
                    Some(object) => entries.push(Change::Put(object.clone())),
                    None if !full => entries.push(Change::Delete(key.clone())),
                    None => {}
                }
            }
        }
        let entries = disorder(entries, data.duplicate, data.reverse);
        Ok(self.end(
            data,
            fault,
            Changes {
                token: end.to_string(),
                full,
                entries: Box::new(entries.into_iter().map(Ok)),
            },
        ))
    }

    fn delete(&self, key: &str) -> io::Result<()> {
        let (mut data, fault) = self.begin()?;
        if data.objects.remove(key).is_some() {
            data.history.push((key.into(), None));
        }
        data.partial.remove(key);
        self.end(data, fault, ());
        Ok(())
    }

    fn usage(&self) -> io::Result<Usage> {
        let (data, fault) = self.begin()?;
        let used = data
            .objects
            .values()
            .map(|(object, _)| object.bytes)
            .sum::<u64>();
        let usage = Usage {
            available: data.quota.map(|quota| quota.saturating_sub(used)),
        };
        Ok(self.end(data, fault, usage))
    }
}

fn disorder<T: Clone>(mut values: Vec<T>, duplicate: bool, reverse: bool) -> Vec<T> {
    if duplicate {
        values.extend_from_within(..);
    }
    if reverse {
        values.reverse();
    }
    values
}
