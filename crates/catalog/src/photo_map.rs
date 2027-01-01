//! The catalog's photos by id, in id order, held in shards of neighbouring ids that copies of the
//! catalog share.
//!
//! A copy of the catalog (a count on a worker thread takes one) then costs one step per shard, not
//! one per photo; and the first change after a copy, while the copy is still held, copies the one
//! shard it touches, not the whole map. Ids added in runs fill shards; a library that deletions
//! left with about one photo per 1024 ids has a shard per photo, and its copy costs what a copy of
//! a plain map did (`tests/copy_heap.rs` measures both). Read as a `BTreeMap<PhotoId, Arc<Photo>>` with the
//! methods the catalog uses, and saved exactly as one.

use std::collections::BTreeMap;
use std::fmt;
use std::marker::PhantomData;
use std::ops::Bound;
use std::sync::Arc;

use serde::de::{MapAccess, Visitor};
use serde::ser::SerializeMap as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::{Photo, PhotoId};

/// Ids per shard, as a power of two: a shard holds the ids that agree above this many low bits.
/// About a thousand photos is a copy of a few microseconds when a change needs one, and a
/// thousand shards for a million photos.
const SHARD_BITS: u32 = 10;

type Shard = BTreeMap<PhotoId, Arc<Photo>>;

fn shard_of(id: PhotoId) -> u64 {
    id.0 >> SHARD_BITS
}

#[derive(Clone, Default)]
pub(crate) struct PhotoMap {
    /// Shard number ([`shard_of`]) → its photos; never an empty shard.
    shards: BTreeMap<u64, Arc<Shard>>,
    len: usize,
}

impl PhotoMap {
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub(crate) fn get(&self, id: &PhotoId) -> Option<&Arc<Photo>> {
        self.shards.get(&shard_of(*id))?.get(id)
    }

    pub(crate) fn contains_key(&self, id: &PhotoId) -> bool {
        self.get(id).is_some()
    }

    /// The photo, to change: its shard is copied first if a copy of the catalog shares it.
    pub(crate) fn get_mut(&mut self, id: &PhotoId) -> Option<&mut Arc<Photo>> {
        let shard = self.shards.get_mut(&shard_of(*id))?;
        if !shard.contains_key(id) {
            return None;
        }
        Arc::make_mut(shard).get_mut(id)
    }

    pub(crate) fn insert(&mut self, id: PhotoId, photo: Arc<Photo>) -> Option<Arc<Photo>> {
        let old = Arc::make_mut(self.shards.entry(shard_of(id)).or_default()).insert(id, photo);
        if old.is_none() {
            self.len = self.len.saturating_add(1);
        }
        old
    }

    pub(crate) fn remove(&mut self, id: &PhotoId) -> Option<Arc<Photo>> {
        let key = shard_of(*id);
        let shard = self.shards.get_mut(&key)?;
        if !shard.contains_key(id) {
            return None;
        }
        let shard = Arc::make_mut(shard);
        let old = shard.remove(id);
        if shard.is_empty() {
            self.shards.remove(&key);
        }
        if old.is_some() {
            self.len = self.len.saturating_sub(1);
        }
        old
    }

    pub(crate) fn iter(&self) -> impl DoubleEndedIterator<Item = (&PhotoId, &Arc<Photo>)> {
        self.shards.values().flat_map(|s| s.iter())
    }

    pub(crate) fn values(&self) -> impl DoubleEndedIterator<Item = &Arc<Photo>> {
        self.iter().map(|(_, p)| p)
    }

    /// The photos with ids from `lo` to `hi`, in id order; none when the bounds are the wrong way
    /// round, which `BTreeMap::range` would not take.
    pub(crate) fn range(&self, lo: Bound<PhotoId>, hi: Bound<PhotoId>) -> impl DoubleEndedIterator<Item = (&PhotoId, &Arc<Photo>)> {
        let ordered = match (lo, hi) {
            (Bound::Included(a), Bound::Included(b)) => a <= b,
            (Bound::Included(a) | Bound::Excluded(a), Bound::Excluded(b)) | (Bound::Excluded(a), Bound::Included(b)) => a < b,
            (Bound::Unbounded, _) | (_, Bound::Unbounded) => true,
        };
        let (lo, hi) = if ordered { (lo, hi) } else { (Bound::Included(PhotoId(0)), Bound::Excluded(PhotoId(0))) };
        // only the shards that can hold such ids
        let first = match lo {
            Bound::Included(id) | Bound::Excluded(id) => shard_of(id),
            Bound::Unbounded => 0,
        };
        let last = match hi {
            Bound::Included(id) | Bound::Excluded(id) => shard_of(id),
            Bound::Unbounded => u64::MAX,
        };
        self.shards.range(first..=last).flat_map(move |(_, s)| s.range((lo, hi)))
    }

    /// The highest id held.
    pub(crate) fn last_id(&self) -> Option<PhotoId> {
        self.shards.values().next_back()?.keys().next_back().copied()
    }

    /// The photos after `after` (all of them for `None`), in id order.
    pub(crate) fn after(&self, after: Option<PhotoId>) -> impl Iterator<Item = &Arc<Photo>> {
        use std::ops::Bound::{Excluded, Unbounded};
        let from = after.map_or(0, shard_of);
        let start = after.map_or(Unbounded, Excluded);
        self.shards.range(from..).flat_map(move |(_, s)| s.range((start, Unbounded)).map(|(_, p)| p))
    }

    /// Every photo, to change: each shard a copy of the catalog shares is copied first (a pass over
    /// all the photos, which is what the caller makes anyway).
    pub(crate) fn iter_mut(&mut self) -> impl Iterator<Item = (&PhotoId, &mut Arc<Photo>)> {
        self.shards.values_mut().flat_map(|s| Arc::make_mut(s).iter_mut())
    }

    pub(crate) fn values_mut(&mut self) -> impl Iterator<Item = &mut Arc<Photo>> {
        self.iter_mut().map(|(_, p)| p)
    }
}

impl FromIterator<(PhotoId, Arc<Photo>)> for PhotoMap {
    fn from_iter<I: IntoIterator<Item = (PhotoId, Arc<Photo>)>>(iter: I) -> Self {
        let mut m = PhotoMap::default();
        for (id, p) in iter {
            m.insert(id, p);
        }
        m
    }
}

impl PartialEq for PhotoMap {
    fn eq(&self, other: &Self) -> bool {
        self.len == other.len && self.iter().eq(other.iter())
    }
}

impl fmt::Debug for PhotoMap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

impl Serialize for PhotoMap {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        // the length up front, as a `BTreeMap` gives it: a serializer may need it before the entries
        let mut map = s.serialize_map(Some(self.len))?;
        for (id, photo) in self.iter() {
            map.serialize_entry(id, photo)?;
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for PhotoMap {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Photos(PhantomData<PhotoMap>);
        impl<'de> Visitor<'de> for Photos {
            type Value = PhotoMap;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a map of photos by id")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<PhotoMap, A::Error> {
                let mut m = PhotoMap::default();
                while let Some((id, p)) = map.next_entry::<PhotoId, Arc<Photo>>()? {
                    m.insert(id, p);
                }
                Ok(m)
            }
        }
        d.deserialize_map(Photos(PhantomData))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Source;

    fn photo(id: u64) -> Arc<Photo> {
        Arc::new(Photo::new(PhotoId(id), Source::Demo { scene: 0 }, "a.jpg", "JPEG", 4, 3, "2026-01-01T00:00:00"))
    }

    /// Ids spread over several shards, with gaps, and their order.
    fn ids() -> Vec<u64> {
        vec![1, 2, 1023, 1024, 1025, 5000, 70_000, 70_001, u64::MAX - 1, u64::MAX]
    }

    #[test]
    fn reads_as_a_map_in_id_order() {
        let mut m: PhotoMap = ids().into_iter().rev().map(|i| (PhotoId(i), photo(i))).collect();
        let plain: BTreeMap<PhotoId, Arc<Photo>> = ids().into_iter().map(|i| (PhotoId(i), photo(i))).collect();
        assert_eq!(m.len(), plain.len());
        assert!(m.iter().eq(plain.iter()));
        assert_eq!(m.last_id(), plain.keys().next_back().copied());
        for after in [None, Some(PhotoId(0)), Some(PhotoId(1024)), Some(PhotoId(1500)), Some(PhotoId(u64::MAX))] {
            let want: Vec<_> = plain.iter().filter(|(k, _)| after.is_none_or(|a| **k > a)).map(|(_, p)| p).collect();
            assert!(m.after(after).eq(want), "after {after:?}");
        }
        assert!(m.insert(PhotoId(1024), photo(1024)).is_some(), "an id held is replaced");
        assert_eq!(m.len(), plain.len());
        assert!(m.remove(&PhotoId(1024)).is_some());
        assert!(m.remove(&PhotoId(1024)).is_none() && m.remove(&PhotoId(3)).is_none() && !m.contains_key(&PhotoId(1024)));
        assert_eq!(m.len(), plain.len() - 1);
        for i in [5000, 70_000, 70_001] {
            m.remove(&PhotoId(i));
        }
        assert!(m.shards.values().all(|s| !s.is_empty()), "an emptied shard goes");
    }

    #[test]
    fn a_range_across_shards_is_the_plain_maps() {
        let m: PhotoMap = ids().into_iter().map(|i| (PhotoId(i), photo(i))).collect();
        let plain: BTreeMap<PhotoId, Arc<Photo>> = ids().into_iter().map(|i| (PhotoId(i), photo(i))).collect();
        let ends = [0, 1, 2, 1023, 1024, 1025, 3000, 70_000, u64::MAX];
        let bounds: Vec<Bound<PhotoId>> =
            ends.iter().flat_map(|&i| [Bound::Included(PhotoId(i)), Bound::Excluded(PhotoId(i))]).chain([Bound::Unbounded]).collect();
        for &lo in &bounds {
            for &hi in &bounds {
                // by filtering, which takes bounds in any order
                let within = |id: &PhotoId| std::ops::RangeBounds::contains(&(lo, hi), id);
                let want: Vec<_> = plain.iter().filter(|(id, _)| within(id)).collect();
                assert!(m.range(lo, hi).eq(want.iter().copied()), "{lo:?} {hi:?}");
                assert!(m.range(lo, hi).rev().eq(want.iter().rev().copied()), "backwards {lo:?} {hi:?}");
            }
        }
        assert!(m.range(Bound::Included(PhotoId(5000)), Bound::Included(PhotoId(2))).next().is_none());
    }

    #[test]
    fn saves_as_the_plain_map() {
        let m: PhotoMap = ids().into_iter().map(|i| (PhotoId(i), photo(i))).collect();
        let plain: BTreeMap<PhotoId, Arc<Photo>> = ids().into_iter().map(|i| (PhotoId(i), photo(i))).collect();
        let json = serde_json::to_string(&m).unwrap();
        assert_eq!(json, serde_json::to_string(&plain).unwrap());
        assert_eq!(serde_json::from_str::<PhotoMap>(&json).unwrap(), m);
    }

    /// A serializer that writes a map's length before its entries gets it from the map, as from a `BTreeMap`; one
    /// whose length must be given up front refuses a map without one.
    #[test]
    fn saves_with_the_length_up_front() {
        let m: PhotoMap = ids().into_iter().map(|i| (PhotoId(i), photo(i))).collect();
        assert_eq!(m.serialize(NeedsLength).unwrap(), m.len());
        assert_eq!(PhotoMap::default().serialize(NeedsLength).unwrap(), 0);
    }

    /// Serializes a map with its length given up front, to that length (its entries are not written), and nothing else.
    struct NeedsLength;

    struct Entries(usize);

    impl serde::ser::SerializeMap for Entries {
        type Ok = usize;
        type Error = fmt::Error;
        fn serialize_key<T: Serialize + ?Sized>(&mut self, _: &T) -> Result<(), fmt::Error> {
            Ok(())
        }
        fn serialize_value<T: Serialize + ?Sized>(&mut self, _: &T) -> Result<(), fmt::Error> {
            Ok(())
        }
        fn end(self) -> Result<usize, fmt::Error> {
            Ok(self.0)
        }
    }

    macro_rules! refuse {
        ($($name:ident($($t:ty),*)),* $(,)?) => {
            $(fn $name(self, $(_: $t),*) -> Result<usize, fmt::Error> { Err(fmt::Error) })*
        };
    }

    impl Serializer for NeedsLength {
        type Ok = usize;
        type Error = fmt::Error;
        type SerializeSeq = serde::ser::Impossible<usize, fmt::Error>;
        type SerializeTuple = serde::ser::Impossible<usize, fmt::Error>;
        type SerializeTupleStruct = serde::ser::Impossible<usize, fmt::Error>;
        type SerializeTupleVariant = serde::ser::Impossible<usize, fmt::Error>;
        type SerializeMap = Entries;
        type SerializeStruct = serde::ser::Impossible<usize, fmt::Error>;
        type SerializeStructVariant = serde::ser::Impossible<usize, fmt::Error>;
        refuse!(
            serialize_bool(bool),
            serialize_i8(i8),
            serialize_i16(i16),
            serialize_i32(i32),
            serialize_i64(i64),
            serialize_u8(u8),
            serialize_u16(u16),
            serialize_u32(u32),
            serialize_u64(u64),
            serialize_f32(f32),
            serialize_f64(f64),
            serialize_char(char),
            serialize_str(&str),
            serialize_bytes(&[u8]),
            serialize_none(),
            serialize_unit(),
            serialize_unit_struct(&'static str),
            serialize_unit_variant(&'static str, u32, &'static str),
        );
        fn serialize_some<T: Serialize + ?Sized>(self, _: &T) -> Result<usize, fmt::Error> {
            Err(fmt::Error)
        }
        fn serialize_newtype_struct<T: Serialize + ?Sized>(self, _: &'static str, _: &T) -> Result<usize, fmt::Error> {
            Err(fmt::Error)
        }
        fn serialize_newtype_variant<T: Serialize + ?Sized>(self, _: &'static str, _: u32, _: &'static str, _: &T) -> Result<usize, fmt::Error> {
            Err(fmt::Error)
        }
        fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, fmt::Error> {
            Err(fmt::Error)
        }
        fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, fmt::Error> {
            Err(fmt::Error)
        }
        fn serialize_tuple_struct(self, _: &'static str, _: usize) -> Result<Self::SerializeTupleStruct, fmt::Error> {
            Err(fmt::Error)
        }
        fn serialize_tuple_variant(self, _: &'static str, _: u32, _: &'static str, _: usize) -> Result<Self::SerializeTupleVariant, fmt::Error> {
            Err(fmt::Error)
        }
        fn serialize_map(self, len: Option<usize>) -> Result<Entries, fmt::Error> {
            len.map(Entries).ok_or(fmt::Error)
        }
        fn serialize_struct(self, _: &'static str, _: usize) -> Result<Self::SerializeStruct, fmt::Error> {
            Err(fmt::Error)
        }
        fn serialize_struct_variant(self, _: &'static str, _: u32, _: &'static str, _: usize) -> Result<Self::SerializeStructVariant, fmt::Error> {
            Err(fmt::Error)
        }
    }

    /// A copy shares the shards; a change after it copies only the shard it touches, and the copy keeps what it had.
    #[test]
    fn a_change_after_a_copy_copies_one_shard() {
        let mut m: PhotoMap = (1..=4096u64).map(|i| (PhotoId(i), photo(i))).collect();
        let copy = m.clone();
        let shared = |m: &PhotoMap, c: &PhotoMap| m.shards.values().zip(c.shards.values()).filter(|(a, b)| Arc::ptr_eq(a, b)).count();
        assert_eq!(shared(&m, &copy), m.shards.len(), "a copy shares every shard");
        Arc::make_mut(m.get_mut(&PhotoId(2000)).unwrap()).rating = 5;
        assert_eq!(shared(&m, &copy), m.shards.len() - 1, "one shard copied");
        assert!(m.get(&PhotoId(2000)).unwrap().rating == 5 && copy.get(&PhotoId(2000)).unwrap().rating != 5);
        m.remove(&PhotoId(3000));
        m.insert(PhotoId(9000), photo(9000));
        assert!(copy.contains_key(&PhotoId(3000)) && !copy.contains_key(&PhotoId(9000)) && copy.len() == 4096);
        assert!(m.get_mut(&PhotoId(3000)).is_none() && m.get_mut(&PhotoId(5000)).is_none());
    }
}
