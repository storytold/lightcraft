//! 3D colour LUT profiles: the shared registry, with each LUT claimed by the sessions that made it available.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock, RwLock};

pub use craft_develop::lut::{Lut3d, is_lut_profile};

/// The owners of each LUT registered through here: `0` is shared by every scope, any other number is one session's
/// (see [`in_scope`]). An id the shared registry holds without a line here is every scope's.
fn owners() -> &'static RwLock<HashMap<String, HashSet<u64>>> {
    static R: OnceLock<RwLock<HashMap<String, HashSet<u64>>>> = OnceLock::new();
    R.get_or_init(Default::default)
}

thread_local! {
    /// The session whose renders run on this thread (`None`: no session is named, every registered LUT may be used).
    static SCOPE: Cell<Option<u64>> = const { Cell::new(None) };
}

/// Run `f` with renders on this thread resolving LUTs for session `owner`: a LUT only another session registered is
/// not found. `None` names no session.
pub fn in_scope<T>(owner: Option<u64>, f: impl FnOnce() -> T) -> T {
    /// Puts the scope back when dropped, so also when `f` panics.
    struct Restore(Option<u64>);
    impl Drop for Restore {
        /// Restore the thread's previous scope.
        fn drop(&mut self) {
            SCOPE.with(|s| s.set(self.0));
        }
    }
    let _restore = Restore(SCOPE.with(|s| s.replace(owner)));
    f()
}

/// The session whose renders run on this thread, to hand to a worker ([`in_scope`]).
pub fn current_scope() -> Option<u64> {
    SCOPE.with(Cell::get)
}

/// Make a LUT available to renders under profile id `id` (`lut:…`), to every scope.
pub fn register(id: &str, lut: Lut3d) {
    register_for(0, id, lut);
}

/// Make a LUT available to renders of session `owner` under profile id `id`. A session that made its own copy of the
/// id shares the entry with the others that did; the last LUT registered is the one all of them use.
pub fn register_for(owner: u64, id: &str, lut: Lut3d) {
    let mut map = owners().write().unwrap_or_else(|e| e.into_inner());
    map.entry(id.to_string()).or_default().insert(owner);
    craft_develop::lut::register(id, lut);
}

/// The LUT registered for profile `id`, for the scope of this thread ([`in_scope`]).
pub fn get(id: &str) -> Option<Arc<Lut3d>> {
    let map = owners().read().unwrap_or_else(|e| e.into_inner());
    if let (Some(scope), Some(claims)) = (current_scope(), map.get(id))
        && !claims.contains(&scope)
        && !claims.contains(&0)
    {
        return None;
    }
    craft_develop::lut::get(id)
}

/// Forget a LUT profile, for every owner.
pub fn unregister(id: &str) {
    let mut map = owners().write().unwrap_or_else(|e| e.into_inner());
    map.remove(id);
    craft_develop::lut::unregister(id);
}

/// Forget session `owner`'s claim on a LUT profile; the LUT goes once no owner is left.
pub fn unregister_for(owner: u64, id: &str) {
    let mut map = owners().write().unwrap_or_else(|e| e.into_inner());
    if let Some(claims) = map.get_mut(id) {
        claims.remove(&owner);
        if claims.is_empty() {
            map.remove(id);
            craft_develop::lut::unregister(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A LUT registered for one session is found by that session and by a thread that names none, not by another session;
    /// a shared one is found by all, and the LUT goes once its last owner lets it go.
    #[test]
    fn a_registered_lut_is_found_only_in_the_scope_of_its_owners() {
        let before = current_scope();
        assert!(std::panic::catch_unwind(|| in_scope::<()>(Some(4_000_009), || panic!("scope test"))).is_err());
        assert_eq!(current_scope(), before, "a panic leaves no scope behind");
        let lut = || Lut3d::parse_cube(&format!("LUT_3D_SIZE 2\n{}", "0 0 0\n".repeat(8))).unwrap();
        let (mine, shared) = ("lut:scope-test-mine", "lut:scope-test-shared");
        register_for(4_000_001, mine, lut());
        register(shared, lut());
        let found = |scope: Option<u64>, id: &str| in_scope(scope, || get(id)).is_some();
        assert!(found(Some(4_000_001), mine) && found(None, mine), "its owner and a thread that names no session");
        assert!(!found(Some(4_000_002), mine), "not another session");
        assert!(found(Some(4_000_002), shared), "a shared one is every session's");
        unregister_for(4_000_001, mine);
        assert!(!found(None, mine), "gone with its last owner");
        unregister(shared);
    }
}
