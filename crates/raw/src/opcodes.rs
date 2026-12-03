//! DNG OpcodeList1/2/3 execution, backed by `craft_develop::sensor::opcodes`.

use crate::Rgb32f;

pub use craft_develop::sensor::opcodes::{apply_list, is_applied};
pub use craft_raw::opcodes::{Area, Opcode, OpcodeLists, WR2_LEN, applied_ops, parse_list, wr2_factor, write_list};

#[cfg(test)]
use crate::Cfa;
#[cfg(test)]
const MAX_LIST_PASSES: usize = 32;
#[cfg(test)]
const MAX_LIST3_PASSES: usize = 8;

#[cfg(test)]
pub(crate) fn max_radius(cx: f64, cy: f64, w: f64, h: f64) -> f64 {
    let corners = [(0.0, 0.0), (w, 0.0), (0.0, h), (w, h)];
    corners.iter().map(|&(x, y)| (x - cx).hypot(y - cy)).fold(0.0f64, f64::max).max(1e-9)
}

pub fn apply_list3(list: &[Opcode], img: &mut Rgb32f) {
    let mut craft = crate::bridge::take_craft_rgb32f(img);
    craft_develop::sensor::opcodes::apply_list3(list, &mut craft);
    crate::bridge::put_craft_rgb32f(img, craft);
}

pub fn warp_rectilinear(img: &Rgb32f, planes: &[[f64; 6]], center: [f64; 2]) -> Rgb32f {
    crate::bridge::from_craft_rgb32f(craft_develop::sensor::opcodes::warp_rectilinear(&crate::bridge::to_craft_rgb32f(img), planes, center))
}

pub fn warp_rectilinear2(img: &Rgb32f, planes: &[[f64; WR2_LEN]], center: [f64; 2], reciprocal: bool) -> Rgb32f {
    crate::bridge::from_craft_rgb32f(craft_develop::sensor::opcodes::warp_rectilinear2(
        &crate::bridge::to_craft_rgb32f(img),
        planes,
        center,
        reciprocal,
    ))
}

/// Convert a Sony raw-IFD 16-entry distortion table (`0x7037`, radial scale unit `16384 = 1.0`)
/// into a DNG `WarpRectilinear` opcode when the capture is native 3:2 Bayer.
pub fn sony_distortion_opcode(sony: &crate::lens_metadata::SonyLensCorrections) -> Option<Opcode> {
    if sony.geometry.linear_ycbcr || !sony.geometry.native_3_2 || sony.distortion.table.source != Some(crate::lens_metadata::SonySource::RawIfd) {
        return None;
    }
    let table = sony.distortion.table.value.as_ref()?;
    let active = crate::Rect::new(0, 0, sony.geometry.storage_width, sony.geometry.storage_height);
    sony_distortion_table(table, active, sony.geometry.reference)
}

fn sony_distortion_table(table: &[i16; 16], active: crate::Rect, crop: crate::Rect) -> Option<Opcode> {
    const SAMPLES: usize = 1024;
    const MAX_ERROR: f64 = 0.0005;
    if table.iter().all(|v| *v == 0) || table.iter().any(|v| !(-4096..=4096).contains(v)) {
        return None;
    }
    let crop = crop.clipped(active.width, active.height);
    if active.width < 2 || active.height < 2 || crop.width < 2 || crop.height < 2 {
        return None;
    }
    if (crop.width as f64 / crop.height as f64 - 1.5).abs() > 0.005 {
        return None;
    }
    let scale = |r: f64| {
        let at = r.clamp(0.0, 1.0) * 15.0;
        let i = (at.floor() as usize).min(14);
        let a = f64::from(table[i]);
        let b = f64::from(table[i + 1]);
        1.0 + (a + (b - a) * (at - i as f64)) / 16384.0
    };
    let (cw, ch) = (crop.width as f64 - 1.0, crop.height as f64 - 1.0);
    let diagonal = cw.hypot(ch);
    let nearest = cw.min(ch) / diagonal;
    let max_scale = (0..16).map(|i| i as f64 / 15.0).filter(|&r| r >= nearest).map(scale).fold(scale(nearest), f64::max);
    let zoom = 1.0 / max_scale;
    let basis = |r: f64| {
        let r2 = r * r;
        [r, r * r2, r * r2 * r2, r * r2 * r2 * r2]
    };
    let mut matrix = [[0.0; 4]; 4];
    let mut rhs = [0.0; 4];
    let mut previous = -1.0;
    for j in 0..=SAMPLES {
        let r = j as f64 / SAMPLES as f64;
        let source = r * scale(r) * zoom;
        if source <= previous {
            return None;
        }
        previous = source;
        let terms = basis(r);
        for (i, &a) in terms.iter().enumerate() {
            rhs[i] += a * source;
            for (k, &b) in terms.iter().enumerate() {
                matrix[i][k] += a * b;
            }
        }
    }
    let mut k = solve4(matrix, rhs)?;
    for j in 0..=SAMPLES {
        let r = j as f64 / SAMPLES as f64;
        let fit = basis(r).iter().zip(k).map(|(a, b)| a * b).sum::<f64>();
        let r2 = r * r;
        let derivative = k[0] + r2 * (3.0 * k[1] + r2 * (5.0 * k[2] + r2 * 7.0 * k[3]));
        if (fit - r * scale(r) * zoom).abs() > MAX_ERROR || derivative <= 0.0 {
            return None;
        }
    }
    let (ax, ay) = (active.width as f64 - 1.0, active.height as f64 - 1.0);
    let (cx, cy) = (crop.x as f64 + cw / 2.0, crop.y as f64 + ch / 2.0);
    let farthest = cx.max(ax - cx).hypot(cy.max(ay - cy));
    let ratio2 = (2.0 * farthest / diagonal).powi(2);
    for (i, coefficient) in k.iter_mut().enumerate() {
        *coefficient *= ratio2.powi(i as i32);
    }
    Some(Opcode::WarpRectilinear { planes: vec![[k[0], k[1], k[2], k[3], 0.0, 0.0]], center: [cx / ax, cy / ay] })
}

fn solve4(mut a: [[f64; 4]; 4], mut b: [f64; 4]) -> Option<[f64; 4]> {
    for col in 0..4 {
        let pivot = (col..4).max_by(|&i, &j| a[i][col].abs().total_cmp(&a[j][col].abs()))?;
        if !a[pivot][col].is_finite() || a[pivot][col].abs() < 1e-12 {
            return None;
        }
        a.swap(col, pivot);
        b.swap(col, pivot);
        for row in col + 1..4 {
            let factor = a[row][col] / a[col][col];
            for j in col..4 {
                a[row][j] -= factor * a[col][j];
            }
            b[row] -= factor * b[col];
        }
    }
    let mut x = [0.0; 4];
    for i in (0..4).rev() {
        x[i] = (b[i] - (i + 1..4).map(|j| a[i][j] * x[j]).sum::<f64>()) / a[i][i];
    }
    x.iter().all(|v| v.is_finite()).then_some(x)
}

#[cfg(test)]
pub(crate) mod tests;
