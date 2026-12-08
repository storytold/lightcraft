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
    h.split(':').next().unwrap_or(h)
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

/// Who has each content ([`Id::same`]).
#[derive(Debug)]
pub(crate) struct Known<V> {
    by_sha256: std::collections::HashMap<String, V>,
    /// (who, whether a SHA-256 is known for it too: such a content is found by this hash only by one that has none)
    by_hash: std::collections::HashMap<String, Vec<(V, bool)>>,
}

impl<V> Default for Known<V> {
    fn default() -> Self {
        Known { by_sha256: Default::default(), by_hash: Default::default() }
    }
}

impl<V: Copy> Known<V> {
    /// Who has the content `id`.
    pub fn get(&self, id: Id<'_>) -> Option<V> {
        if let Some(who) = id.sha256.and_then(|s| self.by_sha256.get(s)) {
            return Some(*who);
        }
        let with_hash = self.by_hash.get(id.hash?)?;
        with_hash.iter().find(|(_, has_sha256)| !(*has_sha256 && id.sha256.is_some())).map(|(who, _)| *who)
    }
    /// `who` has the content `id` now (in place of who had it).
    pub fn insert(&mut self, id: Id<'_>, who: V) {
        if let Some(s) = id.sha256 {
            self.by_sha256.insert(s.to_string(), who);
        }
        if let Some(h) = id.hash {
            let entry = (who, id.sha256.is_some());
            let with_hash = self.by_hash.entry(h.to_string()).or_default();
            // (contents with one older hash and a SHA-256 each are told apart by `by_sha256`; here, the last stands)
            match with_hash.iter_mut().find(|(_, has_sha256)| *has_sha256 == entry.1) {
                Some(had) => *had = entry,
                None => with_hash.push(entry),
            }
        }
    }
    /// How many contents are known.
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.by_sha256.len() + self.by_hash.values().flatten().filter(|(_, has_sha256)| !has_sha256).count()
    }
    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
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
        let c = "c".repeat(64);
        assert!(id(Some("22"), Some(&a)).same(id(Some("11"), Some(&a))), "the SHA-256 decides where both have one");
        // a photo catalogued before the SHA-256 was kept: by the older hash, a Duplicate's `:dup<id>` aside
        assert!(id(Some("11:dup7"), None).same(id(Some("11"), Some(&a))) && !id(Some("11"), None).same(id(Some("22"), None)));
        assert!(!id(Some("11"), None).same(id(None, Some(&a))), "never across the two");
        assert!(!id(None, None).same(id(None, None)));

        let mut known: Known<u64> = Known::default();
        known.insert(id(Some("11"), None), 1);
        known.insert(id(None, Some(&a)), 2);
        assert_eq!((known.get(id(Some("11"), Some(&b))), known.get(id(None, Some(&a))), known.get(id(None, Some(&b)))), (Some(1), Some(2), None));
        assert_eq!(known.get(id(Some("11"), None)), Some(1));
        // a content known by both is found by either, but by the older hash only by a content with no SHA-256
        known.insert(id(Some("33"), Some(&b)), 3);
        assert_eq!((known.get(id(Some("33"), None)), known.get(id(None, Some(&b))), known.get(id(Some("33"), Some(&c)))), (Some(3), Some(3), None));
        assert_eq!(known.len(), 3);
    }
}
