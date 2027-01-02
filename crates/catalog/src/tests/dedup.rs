use std::cell::Cell;
use std::collections::HashSet;
use std::hash::{BuildHasherDefault, DefaultHasher, Hash, Hasher};
use std::thread::LocalKey;

use crate::{PhotoId, StackId};

// Keep the measurements independent of other tests and of the other keys in the same pass.
thread_local! {
    static NAMES: Cell<usize> = const { Cell::new(0) };
    static PHOTOS: Cell<usize> = const { Cell::new(0) };
    static STACKS: Cell<usize> = const { Cell::new(0) };
}

pub(crate) trait Counted {
    const WORK: &'static LocalKey<Cell<usize>>;
}

impl Counted for String {
    const WORK: &'static LocalKey<Cell<usize>> = &NAMES;
}

impl Counted for PhotoId {
    const WORK: &'static LocalKey<Cell<usize>> = &PHOTOS;
}

impl Counted for StackId {
    const WORK: &'static LocalKey<Cell<usize>> = &STACKS;
}

pub(crate) fn key_work<T: Counted>() -> usize {
    T::WORK.with(Cell::get)
}

pub(crate) fn assert_work<T: Counted>(before: usize, candidates: usize) {
    let work = key_work::<T>() - before;
    // Require the lookup pass to have run. Allow room for rehashing and collisions as the set grows.
    assert!((candidates..=8 * candidates).contains(&work), "{candidates} candidates took {work} key operations");
}

#[derive(Eq)]
struct Key<T: Counted>(T);

impl<T: Counted + PartialEq> PartialEq for Key<T> {
    fn eq(&self, other: &Self) -> bool {
        T::WORK.with(|work| work.set(work.get() + 1));
        self.0 == other.0
    }
}

impl<T: Counted + Hash> Hash for Key<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        T::WORK.with(|work| work.set(work.get() + 1));
        self.0.hash(state);
    }
}

/// The same set with counted keys and a fixed hash seed for repeatable work measurements.
pub(crate) struct DedupSet<T: Counted>(HashSet<Key<T>, BuildHasherDefault<DefaultHasher>>);

impl<T: Counted + Eq + Hash> DedupSet<T> {
    pub(crate) fn new() -> Self {
        Self(HashSet::default())
    }

    pub(crate) fn insert(&mut self, key: T) -> bool {
        self.0.insert(Key(key))
    }
}
