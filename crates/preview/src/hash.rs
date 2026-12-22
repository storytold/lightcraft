//! Content hashing. A file's identity is its SHA-256 ([`ContentId`]). The 128-bit SipHash-1-3 (fixed key)
//! here keys caches; it also was a photo's content hash before the SHA-256 was kept, and is still
//! taken of a file, in the same pass, where a photo catalogued then has to be matched (`legacy`).
//! It is not cryptographic: its key is public, so a file can be made to collide.

use std::fmt;
use std::hash::Hasher;

use sha2::{Digest as _, Sha256};
use siphasher::sip128::{Hasher128 as _, SipHasher13};

/// A 128-bit hash, shown as 32 hex digits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Hash128(pub u128);

impl fmt::Display for Hash128 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:032x}", self.0)
    }
}

impl Hash128 {
    pub fn parse(s: &str) -> Option<Hash128> {
        // `from_str_radix` also accepts a leading '+', so check the digits explicitly.
        (s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())).then(|| u128::from_str_radix(s, 16).ok().map(Hash128)).flatten()
    }
}

/// Streaming hasher.
#[derive(Clone, Debug)]
pub struct Hasher128(SipHasher13);

impl Default for Hasher128 {
    fn default() -> Self {
        Hasher128(SipHasher13::new_with_keys(0x4c69_6768_7443_7261, 0x6674_2043_6f6e_7465))
    }
}

impl Hasher128 {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn update(&mut self, bytes: &[u8]) -> &mut Self {
        self.0.write(bytes);
        self
    }
    /// Length-prefixed string (so `("ab","c")` and `("a","bc")` differ).
    pub fn str(&mut self, s: &str) -> &mut Self {
        self.0.write(&(s.len() as u64).to_le_bytes());
        self.0.write(s.as_bytes());
        self
    }
    pub fn u64(&mut self, v: u64) -> &mut Self {
        self.0.write(&v.to_le_bytes());
        self
    }
    pub fn finish(&self) -> Hash128 {
        Hash128(self.0.finish128().as_u128())
    }
}

/// Hash of a whole byte string.
pub fn hash_bytes(bytes: &[u8]) -> Hash128 {
    Hasher128::new().update(bytes).finish()
}

/// What a file's bytes are: their SHA-256 (lowercase hex), and, where asked for, the hash
/// ([`hash_bytes`]) that photos catalogued before the SHA-256 was kept are known by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContentId {
    pub sha256: String,
    pub legacy: Option<Hash128>,
}

/// Streaming [`ContentId`]: one pass over the bytes.
#[derive(Clone, Debug)]
pub struct ContentHasher {
    sha256: Sha256,
    legacy: Option<Hasher128>,
}

impl ContentHasher {
    /// `legacy`: take the older hash too (a second hash of every byte: only where it is compared).
    pub fn new(legacy: bool) -> Self {
        ContentHasher { sha256: Sha256::new(), legacy: legacy.then(Hasher128::new) }
    }
    pub fn update(&mut self, bytes: &[u8]) -> &mut Self {
        self.sha256.update(bytes);
        if let Some(h) = &mut self.legacy {
            h.update(bytes);
        }
        self
    }
    pub fn finish(self) -> ContentId {
        ContentId { sha256: self.sha256.finalize().iter().map(|b| format!("{b:02x}")).collect(), legacy: self.legacy.map(|h| h.finish()) }
    }
}

/// [`ContentId`] of a whole byte string.
pub fn content_id(bytes: &[u8], legacy: bool) -> ContentId {
    let mut h = ContentHasher::new(legacy);
    if !legacy {
        h.update(bytes);
        return h.finish();
    }
    // (piece by piece, so each piece is still in the CPU's cache for the second hash)
    for piece in bytes.chunks(1 << 16) {
        h.update(piece);
    }
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The SHA-256 is the standard one however the bytes are cut into pieces, and the older hash
    /// is taken only where asked for, and is then the one photos were catalogued by.
    #[test]
    fn content_id_is_the_standard_sha256_and_the_older_hash_on_request() {
        let bytes: Vec<u8> = (0..200_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
        let both = content_id(&bytes, true);
        assert_eq!(both.legacy, Some(hash_bytes(&bytes)));
        let mut pieces = ContentHasher::new(true);
        for piece in bytes.chunks(7919) {
            pieces.update(piece);
        }
        assert_eq!(pieces.finish(), both);
        let alone = content_id(&bytes, false);
        assert_eq!((alone.sha256.as_str(), alone.legacy), (both.sha256.as_str(), None));
        assert_eq!(content_id(b"abc", false).sha256, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn parse_rejects_signed_and_non_hex() {
        assert_eq!(Hash128::parse(&format!("+{}", "1".repeat(31))), None);
        assert_eq!(Hash128::parse(&format!("-{}", "1".repeat(31))), None);
        let h = "0123456789abcdefABCDEF0123456789";
        assert_eq!(Hash128::parse(h).map(|x| x.to_string()), Some(h.to_lowercase()));
    }
}
