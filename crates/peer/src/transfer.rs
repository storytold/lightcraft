//! Sending a file over a [`Channel`]: its bytes from where the receiver has them up to (`offset`), in
//! chunks, an empty message at the end, then the whole file's size and SHA-256. The receiver appends to a
//! partial file (`.part`), so a cut transfer resumes where it stopped; a file whose checksum doesn't match
//! is thrown away whole and fetched again.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::channel::{Channel, DATA_MAX};
use crate::{PeerError, Result, hex};

/// The bytes of one data message.
pub const CHUNK: usize = 1 << 20;

#[derive(Debug, Serialize, Deserialize)]
struct End {
    size: u64,
    sha256: String,
}

fn hash_head(file: &mut File, upto: u64, h: &mut Sha256) -> Result<()> {
    let mut left = upto;
    let mut buf = vec![0u8; CHUNK];
    file.seek(SeekFrom::Start(0))?;
    while left > 0 {
        let want = usize::try_from(left.min(CHUNK as u64)).unwrap_or(CHUNK);
        let n = file.read(&mut buf[..want])?;
        if n == 0 {
            return Err(PeerError::Io("the file is shorter than the offset asked for".into()));
        }
        h.update(&buf[..n]);
        left -= n as u64;
    }
    Ok(())
}

/// Send `path` from byte `offset`. Returns the bytes sent.
pub fn send_file<S: Read + Write>(ch: &mut Channel<S>, path: &Path, offset: u64) -> Result<u64> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    let offset = offset.min(size);
    let mut h = Sha256::new();
    hash_head(&mut file, offset, &mut h)?;
    let mut buf = vec![0u8; CHUNK];
    let mut sent = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        ch.send(&buf[..n])?;
        sent += n as u64;
    }
    ch.send(&[])?;
    ch.send_json(&End { size: offset + sent, sha256: hex(&h.finalize()) })?;
    Ok(sent)
}

/// Receive a file into `part` (appending to what it holds), at most `max` bytes in all. `Ok(true)`: the
/// file is whole and checked; `Ok(false)`: its checksum didn't match and `part` was removed.
pub fn recv_file<S: Read + Write>(ch: &mut Channel<S>, part: &Path, max: u64) -> Result<bool> {
    let mut file = OpenOptions::new().create(true).read(true).append(true).open(part)?;
    let have = file.metadata()?.len();
    let mut h = Sha256::new();
    hash_head(&mut file, have, &mut h)?;
    let mut total = have;
    loop {
        let chunk = ch.recv(DATA_MAX)?;
        if chunk.is_empty() {
            break;
        }
        total += chunk.len() as u64;
        if total > max {
            return Err(PeerError::TooLarge);
        }
        h.update(&chunk);
        file.write_all(&chunk)?;
    }
    file.sync_all()?;
    let end: End = ch.recv_json()?;
    if end.size != total || end.sha256 != hex(&h.finalize()) {
        drop(file);
        let _ = std::fs::remove_file(part);
        return Ok(false);
    }
    Ok(true)
}

/// How much of a file a partial copy at `part` already holds (0 when there is none).
pub fn resume_offset(part: &Path) -> u64 {
    std::fs::metadata(part).map_or(0, |m| m.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::tests::talk;

    fn scratch(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("lc-peer-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_cut_transfer_resumes_and_ends_with_the_same_bytes() {
        let dir = scratch("resume");
        let src = dir.join("photo.raw");
        let bytes: Vec<u8> = (0..3 * CHUNK as u32 + 123).map(|i| (i.wrapping_mul(31) % 251) as u8).collect();
        std::fs::write(&src, &bytes).unwrap();
        let part = dir.join("photo.raw.part");
        // a first attempt left part of the file
        std::fs::write(&part, &bytes[..CHUNK + 7]).unwrap();
        let offset = resume_offset(&part);
        let (mut a, mut b, _, _) = talk();
        let s = src.clone();
        let t = std::thread::spawn(move || send_file(&mut a, &s, offset).unwrap());
        assert!(recv_file(&mut b, &part, 1 << 30).unwrap());
        let sent = t.join().unwrap();
        assert!(sent < bytes.len() as u64, "only what was missing travelled");
        assert_eq!(std::fs::read(&part).unwrap(), bytes);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_partial_copy_of_another_file_is_thrown_away() {
        let dir = scratch("mismatch");
        let src = dir.join("a");
        std::fs::write(&src, vec![1u8; 5000]).unwrap();
        let part = dir.join("a.part");
        std::fs::write(&part, vec![2u8; 100]).unwrap();
        let (mut a, mut b, _, _) = talk();
        let s = src.clone();
        let t = std::thread::spawn(move || send_file(&mut a, &s, 100).unwrap());
        assert!(!recv_file(&mut b, &part, 1 << 30).unwrap());
        assert!(!part.exists(), "removed, to be fetched whole next time");
        t.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
