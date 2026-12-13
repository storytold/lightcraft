//! Imported creative profiles' registrations, kept by one owner (issue #1001).
//!
//! An imported profile can render through a `.cube` LUT ([`crate::lut`]), or through develop
//! settings of its own ([`crate::profiles::Look`]) and a colour table ([`crate::color_table`]). Those registries are process-wide and keyed by
//! profile ids, which are only unique within one library: the same id can name a `.cube` profile
//! in one library and a look in another, or a profile whose content changed when it was imported
//! again. So a profile is always registered whole, through [`set`]: every kind it doesn't have is
//! cleared under its id, and a fingerprint of its content is kept. Each registration belongs to
//! an owner (a session), and [`release`] lets an owner drop every registration it no longer lists
//! (a library opening in place of another).
//!
//! [`fingerprint`] goes into the render, view and thumbnail cache keys: it stays the same for the
//! same content (a profile imported again unchanged keeps its cached renders, also across runs) and
//! changes when the content is replaced or removed.

use std::collections::HashMap;
use std::sync::{LazyLock, PoisonError, RwLock};

use crate::lut::Lut3d;
use crate::profiles::Look;

/// Everything one imported profile renders with.
#[derive(Clone, Debug, Default)]
pub struct Registration {
    /// Its `.cube` table.
    pub lut: Option<Lut3d>,
    /// Its own develop settings.
    pub look: Option<Look>,
    /// Its colour table.
    pub table: Option<crate::color_table::ColorTable>,
}

impl Registration {
    /// The fingerprint of this content (`0`: nothing to render with).
    pub fn fingerprint(&self) -> u64 {
        if self.lut.is_none() && self.look.is_none() && self.table.is_none() {
            return 0;
        }
        let mut h = Fnv::new();
        h.str("imported-profile-v1");
        match &self.lut {
            Some(l) => {
                h.str("lut").u64(l.size as u64);
                for v in l.domain_min.iter().chain(&l.domain_max) {
                    h.u64(u64::from(v.to_bits()));
                }
                for px in &l.data {
                    for v in px {
                        h.u64(u64::from(v.to_bits()));
                    }
                }
            }
            None => {
                h.str("no-lut");
            }
        }
        h.u64(self.look.as_ref().map_or(0, Look::fingerprint));
        h.u64(self.table.as_ref().map_or(0, crate::color_table::ColorTable::fingerprint));
        // (never 0 for a registration that has something)
        h.finish().max(1)
    }
}

#[derive(Clone, Copy)]
struct Owned {
    owner: u64,
    fingerprint: u64,
}

static OWNED: LazyLock<RwLock<HashMap<String, Owned>>> = LazyLock::new(Default::default);

/// Make `reg` everything profile `id` renders with, for `owner`: each kind it has is registered
/// and each kind it hasn't is cleared (a `.cube` profile that became a look, or the reverse, never
/// keeps the other's registration).
pub fn set(owner: u64, id: &str, reg: Registration) {
    let fingerprint = reg.fingerprint();
    match reg.lut {
        Some(l) => crate::lut::register(id, l),
        None => crate::lut::unregister(id),
    }
    match reg.look {
        Some(l) => crate::profiles::register_look(id, l),
        None => crate::profiles::unregister_look(id),
    }
    match reg.table {
        Some(t) => crate::color_table::register(id, t),
        None => crate::color_table::unregister(id),
    }
    OWNED.write().unwrap_or_else(PoisonError::into_inner).insert(id.to_string(), Owned { owner, fingerprint });
}

/// Profile `id` renders with nothing of its own any more (deleted).
pub fn remove(id: &str) {
    crate::lut::unregister(id);
    crate::profiles::unregister_look(id);
    crate::color_table::unregister(id);
    OWNED.write().unwrap_or_else(PoisonError::into_inner).remove(id);
}

/// Drop every registration of `owner` whose id `keep` doesn't keep.
pub fn release(owner: u64, keep: &dyn Fn(&str) -> bool) {
    let gone: Vec<String> = OWNED
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter(|(id, o)| o.owner == owner && !keep(id))
        .map(|(id, _)| id.clone())
        .collect();
    for id in gone {
        remove(&id);
    }
}

/// The fingerprint of what profile `id` renders with (`0`: not an imported profile, or one with
/// nothing registered).
pub fn fingerprint(id: &str) -> u64 {
    OWNED.read().unwrap_or_else(PoisonError::into_inner).get(id).map_or(0, |o| o.fingerprint)
}

/// FNV-1a, 64 bits: stable across runs and builds (the fingerprints key caches kept on disk).
pub(crate) struct Fnv(u64);

impl Fnv {
    pub(crate) fn new() -> Fnv {
        Fnv(0xcbf2_9ce4_8422_2325)
    }

    pub(crate) fn bytes(&mut self, b: &[u8]) -> &mut Fnv {
        for x in b {
            self.0 ^= u64::from(*x);
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
        self
    }

    pub(crate) fn u64(&mut self, v: u64) -> &mut Fnv {
        self.bytes(&v.to_le_bytes())
    }

    pub(crate) fn f64(&mut self, v: f64) -> &mut Fnv {
        self.u64(v.to_bits())
    }

    pub(crate) fn str(&mut self, s: &str) -> &mut Fnv {
        self.u64(s.len() as u64).bytes(s.as_bytes())
    }

    pub(crate) fn finish(&self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lut(v: f32) -> Lut3d {
        Lut3d { size: 2, data: vec![[v; 3]; 8], domain_min: [0.0; 3], domain_max: [1.0; 3], title: None }
    }

    fn look(contrast: f64) -> Look {
        let mut d = lightcraft_develop::DevelopSettings::default();
        d.light.contrast = contrast;
        Look::new(&d, true)
    }

    /// A profile changing kind under the same id keeps nothing of the other kind, and its
    /// fingerprint follows its content.
    #[test]
    fn a_profile_registered_whole_clears_the_other_kind() {
        let id = "lut:test-imported-kind";
        set(1, id, Registration { lut: Some(lut(0.5)), ..Default::default() });
        assert!(crate::lut::get(id).is_some());
        let cube = fingerprint(id);
        assert_ne!(cube, 0);
        set(1, id, Registration { look: Some(look(30.0)), ..Default::default() });
        assert!(crate::lut::get(id).is_none(), "the cube is gone");
        assert!(crate::profiles::look(id).is_some());
        let l30 = fingerprint(id);
        assert_ne!(l30, cube);
        set(1, id, Registration { look: Some(look(30.0)), ..Default::default() });
        assert_eq!(fingerprint(id), l30, "the same content, the same fingerprint");
        set(1, id, Registration { look: Some(look(40.0)), ..Default::default() });
        assert_ne!(fingerprint(id), l30);
        set(1, id, Registration { lut: Some(lut(0.5)), ..Default::default() });
        assert!(crate::profiles::look(id).is_none(), "the look is gone");
        assert_eq!(fingerprint(id), cube);
        remove(id);
        assert_eq!(fingerprint(id), 0);
        assert!(crate::lut::get(id).is_none());
    }

    /// An owner releases only its own registrations, and keeps those it still lists.
    #[test]
    fn release_drops_only_the_owners_unlisted_profiles() {
        set(7001, "lut:test-imported-a", Registration { lut: Some(lut(0.1)), ..Default::default() });
        set(7001, "lut:test-imported-b", Registration { look: Some(look(10.0)), ..Default::default() });
        set(7002, "lut:test-imported-c", Registration { lut: Some(lut(0.2)), ..Default::default() });
        release(7001, &|id| id == "lut:test-imported-a");
        assert!(crate::lut::get("lut:test-imported-a").is_some());
        assert!(crate::profiles::look("lut:test-imported-b").is_none());
        assert_eq!(fingerprint("lut:test-imported-b"), 0);
        assert!(crate::lut::get("lut:test-imported-c").is_some(), "another owner's");
        for id in ["lut:test-imported-a", "lut:test-imported-c"] {
            remove(id);
        }
    }

    /// A look that loses its colour table (or whose table changes) under the same id has none
    /// left registered, and its fingerprint follows.
    #[test]
    fn a_look_without_its_table_has_none_registered() {
        let id = "lut:test-imported-table";
        let grey = crate::color_table::decode::encode::table(5, |c| [(c[0] + c[1] + c[2]) / 3.0; 3], (0, 1, 0, 0.0, 2.0));
        let swap = crate::color_table::decode::encode::table(5, |c| [c[1], c[0], c[2]], (0, 1, 0, 0.0, 2.0));
        let table = |t: &str| crate::color_table::decode(t).ok();
        set(1, id, Registration { look: Some(look(10.0)), table: table(&grey), ..Default::default() });
        assert!(crate::color_table::get(id).is_some());
        let with_grey = fingerprint(id);
        set(1, id, Registration { look: Some(look(10.0)), table: table(&grey), ..Default::default() });
        assert_eq!(fingerprint(id), with_grey);
        set(1, id, Registration { look: Some(look(10.0)), table: table(&swap), ..Default::default() });
        assert_ne!(fingerprint(id), with_grey, "another table");
        set(1, id, Registration { look: Some(look(10.0)), ..Default::default() });
        assert!(crate::color_table::get(id).is_none(), "no table left behind");
        assert_ne!(fingerprint(id), with_grey);
        set(1, id, Registration { lut: Some(lut(0.3)), ..Default::default() });
        assert!(crate::color_table::get(id).is_none() && crate::profiles::look(id).is_none());
        remove(id);
    }
}
