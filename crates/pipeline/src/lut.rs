//! 3D LUT profiles, backed by `craft_develop::lut`.

//!
//! An imported `.cube` profile's table is resolved through the render's
//! [`crate::SourceInfo::profiles`] ([`crate::imported`]), never through a process-wide registry.

pub use craft_develop::lut::{Lut3d, is_lut_profile};
