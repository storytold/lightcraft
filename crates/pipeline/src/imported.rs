//! Imported creative profiles' content, resolved once per render job (issue #1001).
//!
//! An imported profile can render through a `.cube` LUT ([`crate::lut`]), or through develop
//! settings of its own ([`crate::profiles::Look`]) and a colour table ([`crate::color_table`]). Profile ids are only unique within one library
//! (the same id can name a `.cube` profile in one library and a look in another, or a profile whose
//! content changed when it was imported again), and a process can hold several sessions. So there
//! is no process-wide registry: each session keeps its own catalogue ([`ImportedProfiles`]), and a
//! render job takes a snapshot of it when the job is built ([`crate::SourceInfo::profiles`]). The
//! render reads the profile's LUT, look and table from that snapshot, and the job's cache keys take the
//! profile's [`ImportedProfile::fingerprint`] from the same snapshot: a library opened, a profile
//! imported again or another session using the same id after the job was built changes neither
//! the job's pixels nor its keys.
//!
//! A catalogue is shared copy-on-write: a snapshot is a reference count, and a change to the
//! session's catalogue copies its (small) index, never the snapshots jobs hold.
//!
//! The fingerprint goes into the render, view and thumbnail cache keys: it stays the same for the
//! same content (a profile imported again unchanged keeps its cached renders, also across runs) and
//! changes when the content is replaced or removed.

use std::collections::HashMap;
use std::sync::Arc;

use crate::lut::Lut3d;
use crate::profiles::Look;

/// Everything one imported profile renders with, before it is resolved into a catalogue.
#[derive(Clone, Debug, Default)]
pub struct Registration {
    /// Its `.cube` table.
    pub lut: Option<Lut3d>,
    /// Its own develop settings.
    pub look: Option<Look>,
    /// Its colour table.
    pub table: Option<crate::color_table::ColorTable>,
    /// The camera the profile is made for (`crs:CameraModelRestriction`; `None`: any camera).
    /// A render of a photo from another camera resolves it to nothing ([`ImportedProfiles::for_camera`]).
    pub camera: Option<String>,
    /// The profile says it is made for standard dynamic range only (`crs:SupportsHighDynamicRange`
    /// false): in an HDR render it shapes the range up to SDR white and leaves the headroom above
    /// it as it is (it never clips the headroom away).
    pub sdr_only: bool,
}

impl Registration {
    /// The fingerprint of this content (`0`: nothing to render with): a 128-bit digest, as strong as the colour
    /// table's own ([`crate::color_table::ColorTable::fingerprint`]).
    pub fn fingerprint(&self) -> u128 {
        if self.lut.is_none() && self.look.is_none() && self.table.is_none() {
            return 0;
        }
        let mut h = Digest::new();
        h.str("imported-profile-v2");
        match &self.lut {
            Some(l) => {
                // (read as sRGB whatever the output)
                h.str("lut-srgb").u64(l.size as u64);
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
        h.u128(self.table.as_ref().map_or(0, crate::color_table::ColorTable::fingerprint));
        if self.sdr_only {
            h.str("sdr-only");
        }
        // the camera it is made for decides which photos it renders for: a profile imported again with only another
        // camera is other content, so whatever compares fingerprints (catalogues, a thumbnail's record) sees the
        // change its photos' render keys ([`ImportedProfiles::fingerprint_for`]) see. (Spelled as `camera_matches`
        // reads it; nothing is added without one, so an unrestricted profile keeps the fingerprint it always had.)
        let camera = self.camera.as_deref().map(norm_camera).unwrap_or_default();
        if !camera.is_empty() {
            h.str("camera").str(&camera);
        }
        // (never 0 for a registration that has something)
        h.finish().max(1)
    }
}

/// One imported profile's content as a render uses it.
#[derive(Debug)]
pub struct ImportedProfile {
    /// Its `.cube` table.
    pub lut: Option<Arc<Lut3d>>,
    /// Its own develop settings.
    pub look: Option<Arc<Look>>,
    /// Its colour table.
    pub table: Option<Arc<crate::color_table::ColorTable>>,
    /// [`Registration::camera`].
    pub camera: Option<String>,
    /// [`Registration::sdr_only`].
    pub sdr_only: bool,
    /// [`Registration::fingerprint`] of this content (never 0).
    pub fingerprint: u128,
}

/// Everything one imported profile renders with, as plain data ([`ImportedProfile::content`]): what a render job's
/// snapshot of its profile becomes to cross to a render worker (a separate instance with no session), where
/// [`ProfileContent::registration`] gives the same content, and the same [`Registration::fingerprint`], back.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ProfileContent {
    lut: Option<LutParts>,
    look: Option<crate::profiles::LookParts>,
    table: Option<crate::color_table::TableParts>,
    camera: Option<String>,
    sdr_only: bool,
}

/// A `.cube` table as plain data.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct LutParts {
    size: usize,
    data: Vec<[f32; 3]>,
    domain_min: [f32; 3],
    domain_max: [f32; 3],
    title: Option<String>,
}

impl ProfileContent {
    /// The content back as a registration (its colour table's text is read again).
    pub fn registration(self) -> Result<Registration, String> {
        let lut = self.lut.map(|l| Lut3d { size: l.size, data: l.data, domain_min: l.domain_min, domain_max: l.domain_max, title: l.title });
        if let Some(l) = &lut
            && l.data.len() != l.size.saturating_mul(l.size).saturating_mul(l.size)
        {
            return Err(format!("a LUT of size {} with {} entries", l.size, l.data.len()));
        }
        let table = self.table.map(crate::color_table::ColorTable::from_parts_checked).transpose()?;
        Ok(Registration { lut, look: self.look.map(Look::from_parts), table, camera: self.camera, sdr_only: self.sdr_only })
    }
}

impl ImportedProfile {
    /// Its content as plain data ([`ProfileContent`]).
    pub fn content(&self) -> ProfileContent {
        ProfileContent {
            lut: self.lut.as_deref().map(|l| LutParts {
                size: l.size,
                data: l.data.clone(),
                domain_min: l.domain_min,
                domain_max: l.domain_max,
                title: l.title.clone(),
            }),
            look: self.look.as_deref().map(Look::parts),
            table: self.table.as_deref().map(crate::color_table::ColorTable::parts),
            camera: self.camera.clone(),
            sdr_only: self.sdr_only,
        }
    }

    /// Whether it changes a render at profile Amount `amount` (0–200 %): its `.cube` table at an Amount above 0, its
    /// look at the strength it applies at ([`Self::look_strength`]), or its colour table at the fraction of it the table
    /// applies at ([`crate::color_table::ColorTable::amount_fraction`]). Where none of them applies, nothing of the
    /// profile (its being made for SDR only included) may change the photo. At 0 % that is a profile with an Amount,
    /// unless its colour table's Amount range starts above 0: such a table (and the look with it) applies at the
    /// range's lower bound, at 0 % as at any Amount below it.
    pub fn applies_at(&self, amount: f64) -> bool {
        (self.lut.is_some() && (amount / 100.0).clamp(0.0, 2.0) > 0.0)
            || self.look_strength(amount) > 0.0
            || self.table.as_ref().is_some_and(|t| t.amount_fraction(amount) > 0.0)
    }

    /// The strength (0–2) its look applies at, at profile Amount `amount` (0–200 %): `0` when it has no look, or one
    /// that changes nothing. A look without an Amount applies fully; one with an Amount applies at it, within its colour
    /// table's Amount range when it has one ([`crate::color_table::ColorTable::amount_fraction`]). The one calculation
    /// both what a render applies ([`crate::profiles::effective`]) and whether the profile changes it
    /// ([`Self::applies_at`]) use, so the two never disagree.
    pub fn look_strength(&self, amount: f64) -> f64 {
        let Some(look) = self.look.as_ref().filter(|l| !l.is_empty()) else { return 0.0 };
        let k = match &self.table {
            // a profile with a colour table applies its look within the table's Amount range
            Some(t) if look.supports_amount() => t.amount_fraction(amount),
            _ if look.supports_amount() => (amount / 100.0).clamp(0.0, 2.0),
            _ => 1.0,
        };
        if k.is_nan() || k <= 0.0 { 0.0 } else { k }
    }

    /// Whether the profile is in a render at Amount `amount` whose resolution reported `look_applied`
    /// ([`crate::profiles::resolve`], [`crate::Plan::profile_look_applied`]): its LUT at an Amount above 0, its colour
    /// table where its Amount applies it, or a look that changed the settings at the strength the render applied it at
    /// ([`Self::look_strength`]; [`crate::profiles::Look::applied_to`]: a look the photo's own point curve blocks whole
    /// applied nothing).
    pub fn applied_to(&self, look_applied: bool, amount: f64) -> bool {
        (self.lut.is_some() && (amount / 100.0).clamp(0.0, 2.0) > 0.0)
            || self.table.as_ref().is_some_and(|t| t.amount_fraction(amount) > 0.0)
            || self.look.as_ref().is_some_and(|l| l.applied_to(look_applied, self.look_strength(amount)))
    }

    /// Whether a photo from camera `camera` (its maker and model, as the catalog has them) may use it.
    pub fn fits_camera<'a>(&self, camera: impl Into<PhotoCamera<'a>>) -> bool {
        let camera = camera.into();
        self.camera.as_deref().is_none_or(|want| camera_matches(want, camera))
    }
}

/// A photo's camera as the catalog has it: `camera` (maker and model together) and `make` (the maker alone, Exif
/// `Make`; empty when not recorded, as for photos added before the catalog kept it). The maker is never guessed from
/// `camera` (makers of several words, "NIKON CORPORATION", are common), so a photo without it recorded goes by the
/// rule for a camera whose maker isn't known ([`camera_matches`]). A plain `&str` (the `From` conversions) is a camera
/// without its maker recorded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PhotoCamera<'a> {
    pub make: &'a str,
    pub camera: &'a str,
}

impl<'a> PhotoCamera<'a> {
    pub fn new(make: &'a str, camera: &'a str) -> PhotoCamera<'a> {
        PhotoCamera { make, camera }
    }
}

impl<'a> From<&'a str> for PhotoCamera<'a> {
    fn from(camera: &'a str) -> PhotoCamera<'a> {
        PhotoCamera { make: "", camera }
    }
}

impl<'a> From<&'a String> for PhotoCamera<'a> {
    fn from(camera: &'a String) -> PhotoCamera<'a> {
        PhotoCamera { make: "", camera }
    }
}

/// A camera name as [`camera_matches`] compares it: lower case, single spaces.
fn norm_camera(s: &str) -> String {
    s.split_whitespace().map(str::to_lowercase).collect::<Vec<_>>().join(" ")
}

/// Whether a photo from camera `camera` (its maker and model, as the catalog has them) may use a profile made for the
/// camera `want` names (a profile's `crs:CameraModelRestriction`: a model, with or without its maker): it is that
/// camera (case, spacing and the maker on one side only don't count), or the photo's camera isn't recorded. A
/// restriction without the maker is the photo's model exactly, never the end of it ("S1" is not the "Testmaker Mini
/// S1": its model is "Mini S1"), when the photo's maker is recorded ([`PhotoCamera::make`]); without it, which words
/// are the maker's isn't known, so a restriction matches the end of the camera name at a word ("Z 8" and "Nikon Z 8"
/// are the "NIKON CORPORATION NIKON Z 8", and so "S1" is the "Testmaker Mini S1"). The rule is that a
/// profile made for another camera never applies, and a camera that isn't known is not another camera: a photo
/// without one (an offline catalogue record, a file whose metadata has no camera) keeps and renders the profile it
/// names, and is offered it, rather than losing it.
pub fn camera_matches<'a>(want: &str, camera: impl Into<PhotoCamera<'a>>) -> bool {
    let photo = camera.into();
    let (want, camera, make) = (norm_camera(want), norm_camera(photo.camera), norm_camera(photo.make));
    if want.is_empty() || camera.is_empty() {
        return true;
    }
    if camera == want {
        return true;
    }
    if make.is_empty() {
        // the maker not recorded: never guessed (it may be several words), so the restriction is the end of the name,
        // or the name the end of the restriction (a catalog name without the maker matches a restriction with it only
        // when it names more than a bare model number: "Synthetic S1" is "Testmaker Synthetic S1", "S1" isn't)
        return camera.ends_with(&format!(" {want}")) || (camera.contains(' ') && want.ends_with(&format!(" {camera}")));
    }
    // the maker recorded: the restriction is the photo's model, or its maker and model, exactly (a camera name that
    // ends a restriction is not that camera when the restriction names another maker before it: "Othermaker Testmaker
    // Mini S1" is not the "Testmaker Mini S1")
    let model = camera.strip_prefix(&make).and_then(|m| m.strip_prefix(' ')).unwrap_or(&camera);
    model == want || format!("{make} {model}") == want
}

/// A session's imported profiles by id: what a render can resolve a profile id to. Cloning it is a
/// snapshot (see the module documentation).
#[derive(Clone, Debug, Default)]
pub struct ImportedProfiles {
    map: Arc<HashMap<String, Arc<ImportedProfile>>>,
    /// How many of them are made for one camera: with none (every `.cube` profile), a snapshot for a photo
    /// ([`Self::for_camera`]) is the catalogue itself, taken without looking at each profile (a profile browser
    /// builds one job per profile, so a scan per job grows with the square of the profiles imported).
    restricted: usize,
}

impl PartialEq for ImportedProfiles {
    fn eq(&self, other: &ImportedProfiles) -> bool {
        Arc::ptr_eq(&self.map, &other.map)
            || (self.map.len() == other.map.len() && self.map.iter().all(|(id, p)| other.map.get(id).is_some_and(|q| q.fingerprint == p.fingerprint)))
    }
}

impl ImportedProfiles {
    /// Profile `id`'s content.
    pub fn get(&self, id: &str) -> Option<&Arc<ImportedProfile>> {
        self.map.get(id)
    }

    /// Profile `id`'s `.cube` table.
    pub fn lut(&self, id: &str) -> Option<Arc<Lut3d>> {
        self.get(id).and_then(|p| p.lut.clone())
    }

    /// Profile `id`'s own develop settings.
    pub fn look(&self, id: &str) -> Option<Arc<Look>> {
        self.get(id).and_then(|p| p.look.clone())
    }

    /// Profile `id`'s colour table.
    pub fn table(&self, id: &str) -> Option<Arc<crate::color_table::ColorTable>> {
        self.get(id).and_then(|p| p.table.clone())
    }

    /// The fingerprint of what profile `id` renders with (`0`: not an imported profile, or one
    /// with nothing to render with).
    pub fn fingerprint(&self, id: &str) -> u128 {
        self.get(id).map_or(0, |p| p.fingerprint)
    }

    /// Make `reg` everything profile `id` renders with: whatever it had before is replaced whole
    /// (a `.cube` profile that became a look keeps nothing of the cube). A registration with
    /// nothing in it leaves the id with nothing.
    pub fn set(&mut self, id: &str, reg: Registration) {
        let fingerprint = reg.fingerprint();
        self.remove(id);
        if fingerprint == 0 {
            return;
        }
        let camera = reg.camera.filter(|c| !c.trim().is_empty());
        let p = ImportedProfile {
            lut: reg.lut.map(Arc::new),
            look: reg.look.map(Arc::new),
            table: reg.table.map(Arc::new),
            camera,
            sdr_only: reg.sdr_only,
            fingerprint,
        };
        self.restricted += usize::from(p.camera.is_some());
        Arc::make_mut(&mut self.map).insert(id.to_string(), Arc::new(p));
    }

    /// A catalogue of just profile `id` with `p`'s content: a render worker's snapshot for one job.
    pub fn only(id: &str, p: Arc<ImportedProfile>) -> ImportedProfiles {
        let restricted = usize::from(p.camera.is_some());
        ImportedProfiles { map: Arc::new(HashMap::from([(id.to_string(), p)])), restricted }
    }

    /// Profile `id` renders with nothing of its own any more (deleted).
    pub fn remove(&mut self, id: &str) {
        if self.map.contains_key(id)
            && let Some(gone) = Arc::make_mut(&mut self.map).remove(id)
        {
            self.restricted = self.restricted.saturating_sub(usize::from(gone.camera.is_some()));
        }
    }

    /// Just profile `id`, when a photo from camera `camera` can use it (empty otherwise): the snapshot of a render job
    /// whose settings can't change and name `id` (a profile browser's variant tile). Looked up, never a pass over the
    /// whole catalogue, so a browser of many tiles over many profiles costs one lookup per tile.
    pub fn for_profile<'a>(&self, id: &str, camera: impl Into<PhotoCamera<'a>>) -> ImportedProfiles {
        let camera = camera.into();
        match self.map.get(id).filter(|p| p.fits_camera(camera)) {
            Some(p) => {
                let restricted = usize::from(p.camera.is_some());
                ImportedProfiles { map: Arc::new(HashMap::from([(id.to_string(), p.clone())])), restricted }
            }
            None => ImportedProfiles::default(),
        }
    }

    /// The profiles a photo from camera `camera` can use: those made for another camera are left
    /// out (a render job's snapshot for that photo).
    pub fn for_camera<'a>(&self, camera: impl Into<PhotoCamera<'a>>) -> ImportedProfiles {
        let camera = camera.into();
        if self.restricted == 0 || self.map.values().all(|p| p.fits_camera(camera)) {
            return self.clone();
        }
        let map: HashMap<_, _> = self.map.iter().filter(|(_, p)| p.fits_camera(camera)).map(|(id, p)| (id.clone(), p.clone())).collect();
        let restricted = map.values().filter(|p| p.camera.is_some()).count();
        ImportedProfiles { map: Arc::new(map), restricted }
    }

    /// [`Self::fingerprint`] of profile `id` for a photo from camera `camera` (`0` when it is made
    /// for another camera): what [`Self::for_camera`]'s snapshot gives.
    pub fn fingerprint_for<'a>(&self, id: &str, camera: impl Into<PhotoCamera<'a>>) -> u128 {
        let camera = camera.into();
        self.get(id).filter(|p| p.fits_camera(camera)).map_or(0, |p| p.fingerprint)
    }

    /// How many profiles it holds.
    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// A 128-bit digest (SHA-256, cut to its first 16 bytes): stable across runs and builds, and out of reach of
/// content crafted to collide with other content (the fingerprints key caches kept on disk).
pub(crate) struct Digest(sha2::Sha256);

impl Digest {
    pub(crate) fn new() -> Digest {
        use sha2::Digest as _;
        Digest(sha2::Sha256::new())
    }

    pub(crate) fn bytes(&mut self, b: &[u8]) -> &mut Digest {
        use sha2::Digest as _;
        self.0.update(b);
        self
    }

    pub(crate) fn u64(&mut self, v: u64) -> &mut Digest {
        self.bytes(&v.to_le_bytes())
    }

    pub(crate) fn u128(&mut self, v: u128) -> &mut Digest {
        self.bytes(&v.to_le_bytes())
    }

    pub(crate) fn f64(&mut self, v: f64) -> &mut Digest {
        self.u64(v.to_bits())
    }

    pub(crate) fn str(&mut self, s: &str) -> &mut Digest {
        self.u64(s.len() as u64).bytes(s.as_bytes())
    }

    pub(crate) fn finish(&self) -> u128 {
        use sha2::Digest as _;
        let d = self.0.clone().finalize();
        let mut b = [0u8; 16];
        for (o, i) in b.iter_mut().zip(d.iter()) {
            *o = *i;
        }
        u128::from_le_bytes(b)
    }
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
    fn a_profile_set_whole_clears_the_other_kind() {
        let id = "lut:test-imported-kind";
        let mut c = ImportedProfiles::default();
        c.set(id, Registration { lut: Some(lut(0.5)), ..Default::default() });
        assert!(c.lut(id).is_some());
        let cube = c.fingerprint(id);
        assert_ne!(cube, 0);
        c.set(id, Registration { look: Some(look(30.0)), ..Default::default() });
        assert!(c.lut(id).is_none(), "the cube is gone");
        assert!(c.look(id).is_some());
        let l30 = c.fingerprint(id);
        assert_ne!(l30, cube);
        c.set(id, Registration { look: Some(look(30.0)), ..Default::default() });
        assert_eq!(c.fingerprint(id), l30, "the same content, the same fingerprint");
        c.set(id, Registration { look: Some(look(40.0)), ..Default::default() });
        assert_ne!(c.fingerprint(id), l30);
        c.set(id, Registration { lut: Some(lut(0.5)), ..Default::default() });
        assert!(c.look(id).is_none(), "the look is gone");
        assert_eq!(c.fingerprint(id), cube);
        c.remove(id);
        assert_eq!(c.fingerprint(id), 0);
        assert!(c.get(id).is_none());
    }

    /// A snapshot keeps what the catalogue held when it was taken; catalogues of two sessions
    /// using the same id are independent.
    #[test]
    fn snapshots_and_catalogues_are_independent() {
        let id = "lut:test-imported-snapshot";
        let mut a = ImportedProfiles::default();
        a.set(id, Registration { lut: Some(lut(0.1)), ..Default::default() });
        let snap = a.clone();
        assert_eq!(snap, a);
        a.set(id, Registration { lut: Some(lut(0.9)), ..Default::default() });
        assert_ne!(snap, a);
        assert_eq!(snap.lut(id).map(|l| l.data[0]), Some([0.1; 3]), "the snapshot keeps the old table");
        let mut b = ImportedProfiles::default();
        b.set(id, Registration { look: Some(look(10.0)), ..Default::default() });
        assert_eq!(a.lut(id).map(|l| l.data[0]), Some([0.9; 3]), "another session's id doesn't touch this one");
        assert!(b.lut(id).is_none());
        b.remove(id);
        assert!(a.get(id).is_some());
    }

    /// A profile made for one camera is left out of the snapshot of a photo from another; the
    /// maker may or may not be part of either name.
    #[test]
    fn a_camera_restricted_profile_resolves_only_for_its_camera() {
        let id = "lut:test-imported-camera";
        let mut c = ImportedProfiles::default();
        c.set(id, Registration { look: Some(look(20.0)), camera: Some("Synthetic S1".into()), ..Default::default() });
        c.set("lut:test-any", Registration { look: Some(look(10.0)), ..Default::default() });
        for camera in ["Testmaker Synthetic S1", "testmaker  synthetic s1", "Synthetic S1"] {
            assert!(c.for_camera(camera).get(id).is_some(), "{camera}");
            assert_ne!(c.fingerprint_for(id, camera), 0, "{camera}");
        }
        // (a camera that isn't recorded is not another camera: see `camera_matches`)
        for camera in ["", "  "] {
            assert!(c.for_camera(camera).get(id).is_some(), "{camera:?}");
            assert_ne!(c.fingerprint_for(id, camera), 0, "{camera:?}");
        }
        for camera in ["Testmaker Synthetic X2", "Othermaker Q 9", "S1"] {
            assert!(c.for_camera(camera).get(id).is_none(), "{camera}");
            assert_eq!(c.fingerprint_for(id, camera), 0, "{camera}");
            assert!(c.for_camera(camera).get("lut:test-any").is_some(), "an unrestricted one stays: {camera}");
        }
        assert!(camera_matches("Testmaker Synthetic S1", "Synthetic S1"), "a restriction naming the maker, a catalog without it");
    }

    /// A look that loses its colour table (or whose table changes) under the same id has none
    /// left, and its fingerprint follows.
    #[test]
    fn a_look_without_its_table_has_none() {
        let id = "lut:test-imported-table";
        let grey = crate::color_table::decode::encode::table(5, |c| [(c[0] + c[1] + c[2]) / 3.0; 3], (0, 1, 0, 0.0, 2.0));
        let swap = crate::color_table::decode::encode::table(5, |c| [c[1], c[0], c[2]], (0, 1, 0, 0.0, 2.0));
        let table = |t: &str| crate::color_table::decode(t).ok();
        let mut c = ImportedProfiles::default();
        c.set(id, Registration { look: Some(look(10.0)), table: table(&grey), ..Default::default() });
        assert!(c.table(id).is_some());
        let with_grey = c.fingerprint(id);
        c.set(id, Registration { look: Some(look(10.0)), table: table(&grey), ..Default::default() });
        assert_eq!(c.fingerprint(id), with_grey);
        c.set(id, Registration { look: Some(look(10.0)), table: table(&swap), ..Default::default() });
        assert_ne!(c.fingerprint(id), with_grey, "another table");
        c.set(id, Registration { look: Some(look(10.0)), ..Default::default() });
        assert!(c.table(id).is_none(), "no table left behind");
        assert_ne!(c.fingerprint(id), with_grey);
        c.set(id, Registration { lut: Some(lut(0.3)), ..Default::default() });
        assert!(c.table(id).is_none() && c.look(id).is_none());
    }

    /// A catalogue keeps count of its camera-restricted profiles through every change, so a photo's
    /// snapshot of one with none is the catalogue itself (no scan of its profiles per render job),
    /// and one with some still leaves them out for other cameras.
    #[test]
    fn a_snapshot_without_camera_restricted_profiles_is_the_catalogue_itself() {
        let mut c = ImportedProfiles::default();
        for i in 0..50 {
            c.set(&format!("lut:test-many-{i}"), Registration { lut: Some(lut(i as f32 / 50.0)), ..Default::default() });
        }
        assert_eq!(c.restricted, 0);
        assert!(Arc::ptr_eq(&c.for_camera("Othermaker Q 9").map, &c.map), "the same catalogue, not a copy");
        let id = "lut:test-many-3";
        c.set(id, Registration { look: Some(look(20.0)), camera: Some("Synthetic S1".into()), ..Default::default() });
        assert_eq!(c.restricted, 1);
        assert!(c.for_camera("Othermaker Q 9").get(id).is_none(), "left out for another camera");
        assert_eq!(c.for_camera("Othermaker Q 9").restricted, 0, "the snapshot counts what it kept");
        assert!(c.for_camera("Testmaker Synthetic S1").get(id).is_some());
        // replaced by an unrestricted profile under the same id, then restricted again and removed
        c.set(id, Registration { lut: Some(lut(0.3)), ..Default::default() });
        assert_eq!(c.restricted, 0);
        c.set(id, Registration { look: Some(look(20.0)), camera: Some("Synthetic S1".into()), ..Default::default() });
        c.set(id, Registration::default());
        assert_eq!(c.restricted, 0, "a registration with nothing in it leaves nothing counted");
        c.set(id, Registration { look: Some(look(20.0)), camera: Some("Synthetic S1".into()), ..Default::default() });
        c.remove(id);
        assert_eq!(c.restricted, 0);
        assert!(Arc::ptr_eq(&c.for_camera("Othermaker Q 9").map, &c.map));
        assert_eq!(c.len(), 49);
    }

    /// A profile set again with only its camera changed is other content: the catalogue no longer equals the old one
    /// (what decides that a photo's thumbnail is stale), as the render keys of the photos it now fits or no longer
    /// fits changed. Set again unchanged (the camera spelled the way matching reads it the same), it is equal.
    #[test]
    fn a_profile_set_again_with_only_another_camera_is_other_content() {
        let id = "lut:test-imported-recamera";
        let reg = |camera: Option<&str>| Registration { look: Some(look(20.0)), camera: camera.map(str::to_string), ..Default::default() };
        let mut c = ImportedProfiles::default();
        c.set(id, reg(Some("Synthetic S1")));
        let before = c.clone();
        c.set(id, reg(Some("synthetic  S1")));
        assert_eq!(c, before, "the same camera, spelled otherwise: the same content");
        c.set(id, reg(Some("Synthetic X2")));
        assert_ne!(c, before, "another camera: other content");
        assert_ne!(c.fingerprint_for(id, "Testmaker Synthetic X2"), before.fingerprint_for(id, "Testmaker Synthetic X2"));
        c.set(id, reg(None));
        assert_ne!(c, before, "no restriction: other content");
        let mut d = ImportedProfiles::default();
        d.set(id, reg(Some("  ")));
        assert_eq!(d, c, "a blank restriction is none");
    }

    /// Whether a profile changes a render and what the render applies of its look come from one calculation: a look
    /// whose colour table's Amount range is 0–0 applies nothing at any Amount, so the profile doesn't change the render
    /// (and being made for SDR only keeps no headroom of the photo's vignette). Before, the check used the raw Amount
    /// and said it applied.
    #[test]
    fn a_look_its_tables_range_applies_nothing_of_doesnt_change_the_render() {
        let text = crate::color_table::decode::encode::table(5, |c| c, (0, 1, 0, 0.0, 2.0));
        let mut table = crate::color_table::decode(&text).unwrap();
        table.amount = [0.0, 0.0];
        let id = "lut:test-look-range-none";
        let mut c = ImportedProfiles::default();
        c.set(id, Registration { look: Some(look(30.0)), table: Some(table), sdr_only: true, ..Default::default() });
        let p = c.get(id).unwrap().clone();
        let mut s = lightcraft_develop::DevelopSettings::default();
        s.profile.id = id.into();
        let info = crate::SourceInfo { profiles: c, ..Default::default() };
        for amount in [0.0, 50.0, 100.0, 200.0] {
            s.profile.amount = amount;
            assert_eq!(p.look_strength(amount), 0.0, "{amount}");
            assert!(!p.applies_at(amount), "nothing of it applies at {amount}");
            assert_eq!(*crate::profiles::effective(&s, &info), s, "the render applies nothing at {amount}");
        }
        // with a range that applies it, both agree again
        let mut table = crate::color_table::decode(&text).unwrap();
        table.amount = [0.5, 1.5];
        let mut c = ImportedProfiles::default();
        c.set(id, Registration { look: Some(look(30.0)), table: Some(table), sdr_only: true, ..Default::default() });
        let p = c.get(id).unwrap().clone();
        let info = crate::SourceInfo { profiles: c, ..Default::default() };
        s.profile.amount = 0.0;
        assert_eq!(p.look_strength(0.0), 0.5);
        assert!(p.applies_at(0.0));
        assert_ne!(*crate::profiles::effective(&s, &info), s, "the range's lower bound applies at 0 %");
    }

    /// A restriction without the maker is the photo's model exactly, never the end of it: "S1" is not the "Testmaker
    /// Mini S1" (its model is "Mini S1"), when the photo's maker is recorded (a maker of two words too). Without it the
    /// maker is never guessed: the restriction matches the end of the name, as before (see the test after this one);
    /// a restriction with the maker, a catalog name without it and a camera not recorded match as before.
    #[test]
    fn a_model_restriction_is_the_photos_model_exactly() {
        let mini = PhotoCamera::new("Testmaker", "Testmaker Mini S1");
        assert!(!camera_matches("S1", mini), "another camera's model ends in it");
        assert!(camera_matches("S1", "Testmaker Mini S1"), "the maker not recorded: the end of the name");
        assert!(camera_matches("Mini S1", mini));
        assert!(camera_matches("mini  s1", mini), "case and spacing don't count");
        assert!(camera_matches("Testmaker Mini S1", mini));
        assert!(camera_matches("S1", PhotoCamera::new("Testmaker", "Testmaker S1")));
        assert!(camera_matches("Synthetic S1", PhotoCamera::new("Testmaker", "Testmaker Synthetic S1")));
        assert!(camera_matches("IQ4", PhotoCamera::new("Phase One", "Phase One IQ4")), "a maker of two words");
        assert!(!camera_matches("One IQ4", PhotoCamera::new("Phase One", "Phase One IQ4")));
        assert!(camera_matches("Testmaker Synthetic S1", "Synthetic S1"), "a restriction naming the maker, a catalog without it");
        assert!(camera_matches("S1", PhotoCamera::new("", "")), "a camera not recorded");
        // the maker recorded: a restriction naming another maker before the photo's camera name is another camera
        assert!(!camera_matches("Othermaker Testmaker Mini S1", mini));
        assert!(!camera_matches("Acme Imaging X1", PhotoCamera::new("Imaging", "Imaging X1")));
        assert!(camera_matches("Imaging X1", PhotoCamera::new("Imaging", "Imaging X1")));
        assert!(camera_matches("X1", PhotoCamera::new("Imaging", "Imaging X1")));
        assert!(camera_matches("Testmaker Synthetic S1", PhotoCamera::new("Testmaker", "Synthetic S1")), "a catalog name without the maker");
        assert!(camera_matches("Synthetic S1", PhotoCamera::new("Testmaker", "Synthetic S1")));
        assert!(camera_matches("Acme Imaging X1", "Imaging X1"), "the maker not recorded: the end of the restriction");
        // the catalogue's snapshot for a photo goes by the same rule
        let id = "lut:test-model-exact";
        let mut c = ImportedProfiles::default();
        c.set(id, Registration { look: Some(look(10.0)), camera: Some("S1".into()), ..Default::default() });
        assert!(c.for_camera(mini).get(id).is_none());
        assert_eq!(c.fingerprint_for(id, mini), 0);
        assert!(c.for_camera(PhotoCamera::new("Testmaker", "Testmaker S1")).get(id).is_some());
    }

    /// A photo whose maker isn't recorded (added before the catalog kept it: `make` is "") never has its maker guessed
    /// from the camera name: makers of several words ("NIKON CORPORATION", "RICOH IMAGING COMPANY, LTD.", "LEICA CAMERA
    /// AG") would leave a word of the maker in the model, and a profile made for that camera would be refused. Taking
    /// the first word for the maker refused "Nikon Z 8" for "NIKON CORPORATION NIKON Z 8".
    #[test]
    fn cameras_whose_maker_isnt_recorded_match_by_the_end_of_the_name() {
        let cases = [
            ("NIKON CORPORATION NIKON Z 8", "NIKON CORPORATION", "Nikon Z 8", "Nikon Z 9"),
            ("RICOH IMAGING COMPANY, LTD. PENTAX K-1", "RICOH IMAGING COMPANY, LTD.", "Pentax K-1", "Pentax K-3"),
            ("LEICA CAMERA AG LEICA Q2", "LEICA CAMERA AG", "Leica Q2", "Leica Q3"),
        ];
        for (camera, make, want, other) in cases {
            let unrecorded = PhotoCamera::new("", camera);
            assert!(camera_matches(want, unrecorded), "{camera}: {want}, maker not recorded");
            assert!(camera_matches(want, camera), "{camera}: {want}, a plain name");
            assert!(camera_matches(want, PhotoCamera::new(make, camera)), "{camera}: {want}, maker recorded");
            assert!(!camera_matches(other, unrecorded), "{camera}: {other} is another camera");
            assert!(!camera_matches(other, PhotoCamera::new(make, camera)), "{camera}: {other} is another camera");
            let id = "lut:test-unrecorded-maker";
            let mut c = ImportedProfiles::default();
            c.set(id, Registration { look: Some(look(10.0)), camera: Some(want.into()), ..Default::default() });
            assert!(c.for_camera(unrecorded).get(id).is_some(), "{camera}");
            assert!(c.for_profile(id, unrecorded).get(id).is_some(), "{camera}");
            assert_ne!(c.fingerprint_for(id, unrecorded), 0, "{camera}");
            assert!(c.get(id).is_some_and(|p| p.fits_camera(unrecorded)), "{camera}");
        }
    }
}
