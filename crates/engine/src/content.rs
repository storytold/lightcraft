//! Whether two files are the same content (issue #5232).
//!
//! A photo's content is its file's SHA-256 (`Photo::sha256`). A photo catalogued before that was kept is known by an
//! older hash instead (`Photo::content_hash`, a 128-bit SipHash with a fixed, public key, so a file can be made to
//! have another file's) until its file has been read again (`library.upgradeContentHashes`). Two contents are the
//! same when their SHA-256 is; where one of them has none, when their older hash is; a content known only by the one
//! is never taken for a content known only by the other. So the older hash is taken of a file, in the read that takes
//! its SHA-256, only while the library has photos known by it alone ([`crate::Session::older_hash_wanted`]).

/// The content an older hash stands for: a Duplicate's own hash is the original's plus `:dup<id>`.
pub(crate) fn base_hash(h: &str) -> &str {
    // (at the suffix, not at any ':': a probe may give a Windows path as a hash, and no two of those are alike)
    h.split_once(":dup").map_or(h, |(hash, _)| hash)
}

/// Whether a recorded content string is a SHA-256 (64 hex digits) rather than the older hash (32). Restore, the DNG
/// conversions and their aliases ([`lightcraft_catalog::Photo::dng_origin`]) keep a content as one string of either
/// kind.
pub(crate) fn is_sha256(key: &str) -> bool {
    lightcraft_catalog::is_sha256(key)
}

/// The one string photo `p`'s content is recorded as: its SHA-256, else its older hash.
pub(crate) fn recorded(p: &lightcraft_catalog::Photo) -> Option<&str> {
    p.sha256.as_deref().or_else(|| p.content_hash.as_deref().map(base_hash).filter(|h| !h.is_empty()))
}

/// The string photo `p` is indexed under for matching files: [`recorded`], but with the older hash as it is stored, so
/// that a Duplicate's `:dup<id>` one matches no file.
pub(crate) fn indexed(p: &lightcraft_catalog::Photo) -> Option<&str> {
    p.sha256.as_deref().or(p.content_hash.as_deref())
}

/// Whether a content recorded as `key` can be compared with whatever a library has: the older hash can't with the
/// photos known by their SHA-256 alone (every one catalogued since, at least), and a SHA-256 can't with photos still
/// known by the older hash alone (`on_older`: the library has such photos). A browsed file whose record can't is
/// read again when it is imported, which takes what it is compared by.
pub(crate) fn compares_with_library(key: &str, on_older: bool) -> bool {
    is_sha256(key) && !on_older
}

/// The one string to record for a file just read.
pub(crate) fn key_of(info: &crate::media::ProbeInfo) -> Option<&str> {
    info.sha256.as_deref().or(info.content_hash.as_deref())
}

/// Every string a file just read may be found under.
pub(crate) fn keys_of(info: &crate::media::ProbeInfo) -> impl Iterator<Item = &str> {
    [info.sha256.as_deref(), info.content_hash.as_deref()].into_iter().flatten()
}

/// Whether the file read as `info` has the content recorded as `key`.
pub(crate) fn file_is(info: &crate::media::ProbeInfo, key: &str) -> bool {
    Id::of_key(key).same(Id::of_file(info))
}

/// Whether the file read as `info` is the content on record for `p`; `None` when nothing is known of one of them.
pub(crate) fn same_content(p: &lightcraft_catalog::Photo, info: &crate::media::ProbeInfo) -> Option<bool> {
    let (was, now) = (Id::of(p), Id::of_file(info));
    (was.is_known() && now.is_known()).then(|| was.same(now))
}

/// What a content is known by: its SHA-256, the older hash, or both.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Id<'a> {
    pub sha256: Option<&'a str>,
    pub hash: Option<&'a str>,
}

impl<'a> Id<'a> {
    pub fn new(hash: Option<&'a str>, sha256: Option<&'a str>) -> Self {
        Id { sha256, hash: hash.map(base_hash) }
    }
    /// The content one recorded string stands for ([`is_sha256`]).
    pub fn of_key(key: &'a str) -> Self {
        if is_sha256(key) { Id::new(None, Some(key)) } else { Id::new(Some(key), None) }
    }
    pub fn of(p: &'a lightcraft_catalog::Photo) -> Self {
        Id::new(p.content_hash.as_deref(), p.sha256.as_deref())
    }
    pub fn of_file(info: &'a crate::media::ProbeInfo) -> Self {
        Id::new(info.content_hash.as_deref(), info.sha256.as_deref())
    }
    /// Whether anything is known of the content.
    pub fn is_known(self) -> bool {
        self.sha256.is_some() || self.hash.is_some()
    }
    /// Whether this and `other` are the same content: by the SHA-256 where both have one, else by the older hash
    /// where both have that, else not.
    pub fn same(self, other: Id<'_>) -> bool {
        match ((self.sha256, other.sha256), (self.hash, other.hash)) {
            ((Some(a), Some(b)), _) => a == b,
            (_, (Some(a), Some(b))) => a == b,
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two contents are the same by the SHA-256 where both have one, by the older hash where both have that and one
    /// has no SHA-256, and are never compared across the two.
    #[test]
    fn contents_are_compared_by_what_both_are_known_by() {
        let (a, b) = ("a".repeat(64), "b".repeat(64));
        fn id<'a>(hash: Option<&'a str>, sha256: Option<&'a String>) -> Id<'a> {
            Id::new(hash, sha256.map(String::as_str))
        }
        assert!(id(None, Some(&a)).same(id(None, Some(&a))) && !id(None, Some(&a)).same(id(None, Some(&b))));
        // a file made to have the older hash of another is another content
        assert!(!id(Some("11"), Some(&a)).same(id(Some("11"), Some(&b))));
        assert!(id(Some("22"), Some(&a)).same(id(Some("11"), Some(&a))), "the SHA-256 decides where both have one");
        // only the `:dup<id>` suffix is set aside: a ':' elsewhere tells two hashes apart
        assert!(!id(Some(r"C:\a"), None).same(id(Some(r"C:\b"), None)));
        // a photo catalogued before the SHA-256 was kept: by the older hash, a Duplicate's `:dup<id>` aside
        assert!(id(Some("11:dup7"), None).same(id(Some("11"), Some(&a))) && !id(Some("11"), None).same(id(Some("22"), None)));
        assert!(!id(Some("11"), None).same(id(None, Some(&a))), "never across the two");
        assert!(!id(None, None).same(id(None, None)));
    }
}
