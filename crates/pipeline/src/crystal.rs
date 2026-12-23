//! Crystal-layer film grain, backed by `craft_develop::crystal`.

use lightcraft_develop::Grain;

pub use craft_develop::crystal::{CrystalLook, CrystalTile, FILLING, PITCH, REF_LONG, TILE_PER_LONG, TORI, lift, strength_levels};

/// The crystal grain of one render. It dereferences to `craft_develop`'s grain, so the per-pixel
/// methods borrow its tile.
#[derive(Clone, Debug)]
pub struct CrystalGrain(craft_develop::crystal::CrystalGrain);

impl std::ops::Deref for CrystalGrain {
    type Target = craft_develop::crystal::CrystalGrain;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl CrystalGrain {
    pub fn new(g: &Grain, px_per_long: f64) -> Option<CrystalGrain> {
        craft_develop::crystal::CrystalGrain::new(&crate::bridge::to_craft_grain(g), px_per_long).map(CrystalGrain)
    }

    pub fn draft(g: &Grain, px_per_long: f64) -> Option<CrystalGrain> {
        craft_develop::crystal::CrystalGrain::draft(&crate::bridge::to_craft_grain(g), px_per_long).map(CrystalGrain)
    }

    /// `apply` with the strength `k` times `scale` (local grain: the grain is built at Amount 100).
    /// The tile is borrowed.
    #[inline]
    pub fn apply_scaled(&self, e: [f32; 3], gx: f32, gy: f32, scale: f32) -> [f32; 3] {
        if !(gx.is_finite() && gy.is_finite()) {
            return e;
        }
        let tpl = TILE_PER_LONG as f32;
        self.apply_field_scaled(e, self.0.tile.field(gx * tpl, gy * tpl, self.0.foot), scale)
    }

    /// `apply_field` with the strength `k` times `scale` (the strength and the field multiply, so
    /// this scales the field). The tile is borrowed.
    #[inline]
    pub fn apply_field_scaled(&self, e: [f32; 3], g: f32, scale: f32) -> [f32; 3] {
        self.0.apply_field(e, g * scale)
    }
}
