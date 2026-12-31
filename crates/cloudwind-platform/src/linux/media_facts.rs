//! Length and picture size of a video, read from its own header: MP4 and MOV (`moov`), WebM and
//! MKV (`Info`, `Tracks`). A few small reads, nothing is decoded. Bounded: a damaged file gives
//! `None`, never a long loop.

use std::io::{Read, Seek, SeekFrom};

use crate::MediaInfo;

const MAX_BOXES: usize = 4_096;

pub(super) fn read(file: &mut (impl Read + Seek)) -> Option<MediaInfo> {
    let end = file.seek(SeekFrom::End(0)).ok()?;
    file.rewind().ok()?;
    let mut head = [0u8; 8];
    file.read_exact(&mut head).ok()?;
    let mut info = MediaInfo::default();
    let mut budget = MAX_BOXES;
    if head[..4] == [0x1A, 0x45, 0xDF, 0xA3] {
        let mut length = Length { scale: 1_000_000, ticks: 0.0 };
        matroska(file, 0, end, &mut info, &mut length, &mut budget);
        let ms = length.ticks * length.scale as f64 / 1e6;
        if ms.is_finite() && ms > 0.0 {
            info.duration_ms = ms as u64;
        }
    } else {
        mp4(file, 0, end, &mut info, &mut budget);
    }
    (info != MediaInfo::default()).then_some(info)
}

fn at<const N: usize>(file: &mut (impl Read + Seek), position: u64) -> Option<[u8; N]> {
    let mut bytes = [0; N];
    file.seek(SeekFrom::Start(position)).ok()?;
    file.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

fn be(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0, |value, byte| (value << 8) | u64::from(*byte))
}

fn mp4(
    file: &mut (impl Read + Seek),
    mut position: u64,
    end: u64,
    info: &mut MediaInfo,
    budget: &mut usize,
) -> Option<()> {
    while end.saturating_sub(position) >= 8 && *budget > 0 {
        *budget -= 1;
        let header: [u8; 8] = at(file, position)?;
        let (mut size, mut start) = (be(&header[..4]), position + 8);
        match size {
            0 => size = end - position,
            1 => {
                size = be(&at::<8>(file, start)?);
                start += 8;
            }
            _ => {}
        }
        let next = position.checked_add(size)?;
        if next < start || next > end {
            return None;
        }
        match &header[4..] {
            b"moov" | b"trak" => {
                mp4(file, start, next, info, budget);
            }
            b"mvhd" => {
                let body: [u8; 32] = at(file, start)?;
                let (scale, ticks) = if body[0] == 1 {
                    (be(&body[20..24]), be(&body[24..32]))
                } else {
                    (be(&body[12..16]), be(&body[16..20]))
                };
                if scale > 0 && ticks != u64::from(u32::MAX) && ticks != u64::MAX {
                    info.duration_ms = (u128::from(ticks) * 1000 / u128::from(scale)) as u64;
                }
            }
            b"tkhd" => {
                // The matrix comes before the size, 16.16 each. A phone's upright video is a
                // wide one with a quarter turn.
                let version = at::<1>(file, start)?[0];
                let matrix = start + if version == 1 { 52 } else { 40 };
                let body: [u8; 44] = at(file, matrix)?;
                let (mut width, mut height) = (be(&body[36..38]) as u32, be(&body[40..42]) as u32);
                if be(&body[..4]) == 0 && be(&body[4..8]) != 0 {
                    std::mem::swap(&mut width, &mut height);
                }
                if info.width == 0 && width > 0 && height > 0 {
                    (info.width, info.height) = (width, height);
                }
            }
            _ => {}
        }
        position = next;
    }
    Some(())
}

struct Length {
    /// Nanoseconds per tick.
    scale: u64,
    ticks: f64,
}

/// An EBML number: its length in bytes is in its first byte. `keep` leaves the length marker in,
/// as ids are written. A size of all ones means "until the end".
fn number(file: &mut (impl Read + Seek), position: u64, keep: bool) -> Option<(u64, u64, bool)> {
    let first = at::<1>(file, position)?[0];
    let length = u64::from(first.leading_zeros()) + 1;
    if length > 8 {
        return None;
    }
    let mut rest = [0u8; 7];
    let rest = &mut rest[..length as usize - 1];
    file.read_exact(rest).ok()?;
    let marker = 0x80u8 >> (length - 1);
    let lead = if keep { first } else { first & !marker };
    let unknown = first | !(marker - 1) == 0xFF
        && first & (marker - 1) == marker - 1
        && rest.iter().all(|byte| *byte == 0xFF);
    Some(((u64::from(lead) << (8 * rest.len())) | be(rest), length, unknown))
}

fn matroska(
    file: &mut (impl Read + Seek),
    mut position: u64,
    end: u64,
    info: &mut MediaInfo,
    length: &mut Length,
    budget: &mut usize,
) -> Option<()> {
    while position < end && *budget > 0 {
        *budget -= 1;
        let (id, id_length, _) = number(file, position, true)?;
        let (size, size_length, unknown) = number(file, position + id_length, false)?;
        let start = position + id_length + size_length;
        let next = if unknown { end } else { start.checked_add(size)?.min(end) };
        match id {
            // Segment, Info, Tracks, TrackEntry, Video.
            0x1853_8067 | 0x1549_A966 | 0x1654_AE6B | 0xAE | 0xE0 => {
                matroska(file, start, next, info, length, budget);
            }
            // The pictures and sounds begin: everything we want came before.
            0x1F43_B675 => return Some(()),
            0x2A_D7B1 | 0xB0 | 0xBA | 0x4489 if (1..=8).contains(&size) => {
                let mut bytes = [0u8; 8];
                let bytes = &mut bytes[..size as usize];
                file.seek(SeekFrom::Start(start)).ok()?;
                file.read_exact(bytes).ok()?;
                let value = be(bytes);
                match id {
                    0x2A_D7B1 => length.scale = value,
                    0xB0 if info.width == 0 => info.width = value.min(65_535) as u32,
                    0xBA if info.height == 0 => info.height = value.min(65_535) as u32,
                    0x4489 if size == 4 => length.ticks = f64::from(f32::from_bits(value as u32)),
                    0x4489 if size == 8 => length.ticks = f64::from_bits(value),
                    _ => {}
                }
            }
            _ => {}
        }
        position = next;
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn boxed(name: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = (body.len() as u32 + 8).to_be_bytes().to_vec();
        out.extend_from_slice(name);
        out.extend_from_slice(body);
        out
    }

    fn element(id: &[u8], body: &[u8]) -> Vec<u8> {
        let mut out = id.to_vec();
        out.extend_from_slice(&(0x4000 | body.len() as u16).to_be_bytes());
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn mp4_gives_its_length_and_upright_size() {
        let mut mvhd = vec![0u8; 100];
        mvhd[12..16].copy_from_slice(&600u32.to_be_bytes());
        mvhd[16..20].copy_from_slice(&39_000u32.to_be_bytes());
        let mut tkhd = vec![0u8; 84];
        tkhd[44..48].copy_from_slice(&0x1_0000u32.to_be_bytes());
        tkhd[76..80].copy_from_slice(&(1920u32 << 16).to_be_bytes());
        tkhd[80..84].copy_from_slice(&(1080u32 << 16).to_be_bytes());
        let sound = boxed(b"trak", &boxed(b"tkhd", &[0; 84]));
        let picture = boxed(b"trak", &boxed(b"tkhd", &tkhd));
        let moov = boxed(b"moov", &[boxed(b"mvhd", &mvhd), sound, picture].concat());
        let file = [boxed(b"ftyp", b"isom0000"), boxed(b"mdat", &[1; 50]), moov].concat();
        assert_eq!(
            read(&mut Cursor::new(&file)),
            Some(MediaInfo { width: 1080, height: 1920, duration_ms: 65_000 })
        );
        for cut in 0..file.len() {
            let _ = read(&mut Cursor::new(&file[..cut]));
        }
    }

    #[test]
    fn webm_gives_its_length_and_size() {
        let video = element(&[0xE0], &[element(&[0xB0], &[2, 128]), element(&[0xBA], &[1, 104])].concat());
        let tracks = element(&[0x16, 0x54, 0xAE, 0x6B], &element(&[0xAE], &video));
        let length = [
            element(&[0x2A, 0xD7, 0xB1], &[0x0F, 0x42, 0x40]),
            element(&[0x44, 0x89], &5000f64.to_bits().to_be_bytes()),
        ]
        .concat();
        let info = element(&[0x15, 0x49, 0xA9, 0x66], &length);
        let mut file = element(&[0x1A, 0x45, 0xDF, 0xA3], &[0; 4]);
        // A segment that was written live has no size.
        file.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x01, 255, 255, 255, 255, 255, 255, 255]);
        file.extend([info, tracks, element(&[0x1F, 0x43, 0xB6, 0x75], &[0; 9])].concat());
        assert_eq!(
            read(&mut Cursor::new(&file)),
            Some(MediaInfo { width: 640, height: 360, duration_ms: 5_000 })
        );
        for cut in 0..file.len() {
            let _ = read(&mut Cursor::new(&file[..cut]));
        }
        assert_eq!(read(&mut Cursor::new(b"just some words here")), None);
    }
}
