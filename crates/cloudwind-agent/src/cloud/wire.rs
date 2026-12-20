use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
};

use cloudwind_shelf_core::sqlite::CloudRecord;
use flate2::{bufread::GzDecoder, write::GzEncoder, Compression};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const STATE: &str = "slipstream/v1/state/";
pub const STATE_END: &str = "slipstream/v1/state0";
pub const BLOB: &str = "slipstream/v1/blob/";
pub const BLOB_END: &str = "slipstream/v1/blob0";
pub const THUMB: &str = "slipstream/v1/thumb/";
pub const THUMB_END: &str = "slipstream/v1/thumb0";
pub const COLLECTIONS: u8 = 64;

pub fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid cloud object")
}

pub fn hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn kind(record: &CloudRecord) -> i64 {
    i64::from(matches!(record, CloudRecord::Item(_)))
}

pub fn bucket(record: &CloudRecord) -> u8 {
    match record {
        CloudRecord::Collection(_) => COLLECTIONS,
        CloudRecord::Item(item) => Sha256::digest(item.uid.as_bytes())[0] & 63,
    }
}

pub fn content_file(record: &CloudRecord) -> Option<(&str, u64)> {
    let CloudRecord::Item(item) = record else {
        return None;
    };
    let content = &item.content.as_ref()?.v;
    if content.text.is_some() {
        return None;
    }
    let hash = content.sha256.as_deref().filter(|h| hex(h, 64))?;
    Some((hash, content.size?))
}

pub fn fingerprint(record: &CloudRecord) -> io::Result<String> {
    // Name and content matching hints can grow when a replica projects a record.
    // Aliases travel as part of identity; hints alone do not require another upload.
    let mut record = record.clone();
    match &mut record {
        CloudRecord::Collection(record) => {
            record.keys.clear();
            record.sources.clear();
        }
        CloudRecord::Item(record) => record.keys.clear(),
    }
    let mut digest = Sha256::new();
    serde_json::to_writer(&mut digest, &record)?;
    Ok(format!("{:x}", digest.finalize()))
}

pub struct StateKey<'a> {
    pub writer: &'a str,
    pub bucket: u8,
    pub write: &'a str,
}

impl<'a> StateKey<'a> {
    pub fn parse(key: &'a str) -> Option<Self> {
        let (writer, suffix) = key.strip_prefix(STATE)?.split_once('/')?;
        let (name, write) = suffix.split_once('/')?;
        let write = write.strip_suffix(".json.gz")?;
        let bucket = if name == "collections" {
            COLLECTIONS
        } else {
            let shard = name.strip_prefix("items-")?;
            if !hex(shard, 2) {
                return None;
            }
            u8::from_str_radix(shard, 16)
                .ok()
                .filter(|b| *b < COLLECTIONS)?
        };
        (hex(writer, 32) && hex(write, 32)).then_some(Self {
            writer,
            bucket,
            write,
        })
    }

    pub fn path(writer: &str, bucket: u8, write: &str) -> String {
        let name = if bucket == COLLECTIONS {
            "collections".to_owned()
        } else {
            format!("items-{bucket:02x}")
        };
        format!("{STATE}{writer}/{name}/{write}.json.gz")
    }
}

#[derive(Serialize, Deserialize)]
struct Header {
    v: u8,
    writer: String,
    write: String,
    device: String,
    enc: Option<String>,
}

pub fn write_state(key: &StateKey<'_>, device: &str, records: &mut File) -> io::Result<File> {
    let mut gzip = GzEncoder::new(tempfile::tempfile()?, Compression::fast());
    let header = Header {
        v: 1,
        writer: key.writer.into(),
        write: key.write.into(),
        device: device.into(),
        enc: None,
    };
    serde_json::to_writer(&mut gzip, &header)?;
    gzip.write_all(b"\n")?;
    records.seek(SeekFrom::Start(0))?;
    io::copy(records, &mut gzip)?;
    let mut body = gzip.finish()?;
    body.seek(SeekFrom::Start(0))?;
    Ok(body)
}

pub fn read_state(
    key: &StateKey<'_>,
    input: impl Read,
    mut visit: impl FnMut(CloudRecord) -> anyhow::Result<()>,
) -> anyhow::Result<(String, String)> {
    let mut reader = BufReader::new(GzDecoder::new(BufReader::new(input)));
    let mut line = Vec::new();
    if reader.by_ref().take(4096).read_until(b'\n', &mut line)? == 0 || !line.ends_with(b"\n") {
        return Err(invalid().into());
    }
    let header: Header = serde_json::from_slice(&line)?;
    if header.v != 1
        || header.enc.is_some()
        || header.writer != key.writer
        || header.write != key.write
    {
        return Err(invalid().into());
    }
    let mut digest = Sha256::new();
    let mut previous = String::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        if !line.ends_with(b"\n") {
            return Err(invalid().into());
        }
        let record: CloudRecord = serde_json::from_slice(&line)?;
        if bucket(&record) != key.bucket || record.uid() <= previous.as_str() {
            return Err(invalid().into());
        }
        digest.update(fingerprint(&record)?);
        record.uid().clone_into(&mut previous);
        visit(record)?;
    }
    // Read through the gzip trailer and reject trailing bytes.
    if !reader.into_inner().into_inner().fill_buf()?.is_empty() {
        return Err(invalid().into());
    }
    Ok((header.device, format!("{:x}", digest.finalize())))
}
