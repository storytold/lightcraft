use super::SonyCa;
use crate::{Cfa, Method, Normalized, RawError, RawImage, Result, Rgb32f};
use rayon::prelude::*;

impl SonyCa {
    /// Develop once from untouched pixels, correcting Bayer before demosaicing and decoded camera RGB before color conversion.
    /// A full-size Bayer picture is demosaiced white balanced (`wb`) and divided back, as
    /// [`RawImage::take_develop_balanced_masked`] does. Returns the mask for [`crate::highlight::reconstruct_masked`],
    /// propagated from the original decoded samples; it is empty when no sample was clipped.
    /// Lens opcodes must have been removed for the caller's later Optics stage.
    pub fn develop(&self, raw: &RawImage, bin: Option<usize>, method: Method, wb: [f32; 3], clip: f32) -> Result<(Rgb32f, Vec<u8>)> {
        if !raw.opcodes.list3.is_empty() || raw.crop != self.crop || raw.pixel_aspect != 1.0 {
            return Err(RawError::Unsupported("Sony CA development requires its native crop and deferred lens opcodes".into()));
        }
        let mut n = raw.normalized()?;
        self.validate_samples(&n)?;
        if bin.is_some_and(|k| !(2..=32).contains(&k) || !k.is_multiple_of(2) || self.crop.width < k || self.crop.height < k) {
            return Err(RawError::Corrupt("invalid Sony CA bin size".into()));
        }
        let mask = self.apply_masked(&mut n, clip)?;
        let Some(cfa) = &self.cfa else {
            return Ok(self.finish_linear(&n, &mask, bin));
        };
        if let Some(k) = bin {
            return Ok(self.bin(&n, &mask, k, cfa));
        }
        let mask = self.clip_mask(&n, mask, method);
        // the corrected mosaic as a raw of its own (black 0, white 1, only the active area), for the library's demosaic
        let mut craft = crate::bridge::to_craft_raw_header(raw);
        (craft.width, craft.height, craft.cpp) = (n.width, n.height, 1);
        craft.active_area = crate::Rect::new(0, 0, n.width, n.height);
        (craft.cfa, craft.linearized) = (n.cfa.take(), true);
        (craft.black, craft.white) = (crate::BlackLevel::uniform(0.0), vec![1.0]);
        craft.opcodes = Default::default();
        craft.data = crate::RawData::F32(std::mem::take(&mut n.data));
        let rgb = craft_develop::sensor::RawDevelopExt::develop_balanced(&craft, method, wb)?;
        Ok((crate::bridge::from_craft_rgb32f(rgb), mask))
    }

    /// The library's demosaic clip mask over the crop, from the photosites [`Self::apply_masked`] flagged rather than
    /// their corrected values: interpolation lowers a sample that drew on a clipped one.
    fn clip_mask(&self, n: &Normalized, flags: Vec<u8>, method: Method) -> Vec<u8> {
        if flags.iter().all(|&f| f == 0) {
            return Vec::new();
        }
        let data = flags.into_iter().map(f32::from).collect();
        let flagged = Normalized { width: n.width, height: n.height, cpp: n.cpp, data, cfa: n.cfa.clone() };
        craft_develop::sensor::clip_mask(&flagged, self.crop, method, 1.0).unwrap_or_default()
    }

    fn bin(&self, n: &Normalized, mask: &[u8], k: usize, cfa: &Cfa) -> (Rgb32f, Vec<u8>) {
        let c = self.crop;
        let (w, h) = (c.width / k, c.height / k);
        let mut out = Rgb32f::new(w, h);
        let mut bits = vec![0; w * h];
        out.data.par_chunks_mut(w).zip(bits.par_chunks_mut(w)).enumerate().for_each(|(by, (row, flags))| {
            for (bx, (p, flag)) in row.iter_mut().zip(flags).enumerate() {
                let mut count = [0u32; 3];
                for dy in 0..k {
                    let y = c.y + by * k + dy;
                    for dx in 0..k {
                        let x = c.x + bx * k + dx;
                        let i = y * n.width + x;
                        let ch = usize::from(cfa.color_at(x, y));
                        p[ch] += n.data[i];
                        count[ch] += 1;
                        *flag |= mask[i] << ch;
                    }
                }
                for ch in 0..3 {
                    p[ch] /= count[ch].max(1) as f32;
                }
            }
        });
        (out, bits)
    }
}
