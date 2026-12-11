//! 3D LUT profiles, backed by `craft_develop::lut`.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};

pub use craft_develop::lut::{Lut3d, is_lut_profile};

fn registry() -> &'static RwLock<HashMap<String, Arc<Lut3d>>> {
    static R: OnceLock<RwLock<HashMap<String, Arc<Lut3d>>>> = OnceLock::new();
    R.get_or_init(Default::default)
}

/// Make a LUT available to renders under profile id `id` (`lut:…`).
pub fn register(id: &str, lut: Lut3d) {
    register_shared(id, Arc::new(lut));
}

/// [`register`] for a table that other profile ids share (one file, several ids): no copy is made.
pub fn register_shared(id: &str, lut: Arc<Lut3d>) {
    registry().write().unwrap_or_else(|e| e.into_inner()).insert(id.to_string(), lut);
}

/// The LUT registered for profile `id`.
pub fn get(id: &str) -> Option<Arc<Lut3d>> {
    if !is_lut_profile(id) {
        return None;
    }
    registry().read().unwrap_or_else(|e| e.into_inner()).get(id).cloned()
}

/// Forget a LUT profile.
pub fn unregister(id: &str) {
    registry().write().unwrap_or_else(|e| e.into_inner()).remove(id);
}
