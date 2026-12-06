//! The nonlocal matching-and-filtering raw denoiser of Sánchez-Beeckman and Buades, "Learned Nonlocal Feature
//! Matching and Filtering for RAW Image Denoising" (arXiv 2604.17453, 2026), run on the processor in pure Rust.
//!
//! It is a three-scale U-Net with one nonlocal block per scale. A block finds, for every pixel, a few similar places
//! in its neighbourhood (a small network predicts where: offsets of at most `MAX_SEARCH` cells, sampled bilinearly, as
//! deformable convolution does, Dai et al., arXiv 1703.06211), then filters the stack of what it found as a classical
//! patch-based denoiser would (a learned transform, a learned Wiener-like shrinkage, the inverse transform and the
//! aggregation). It takes the four Bayer planes and, beside them, a map of the noise's standard deviation, and gives
//! the four planes cleaned; LightCraft then demosaics them with the built-in denoiser's demosaic.
//!
//! The network is written here from the paper and from the shapes of the published weights (the authors' release
//! v1.0.0 of `MIA-UIB/nonlocal-matchfilter`, MIT); the weights are read from their PyTorch checkpoint by
//! [`crate::torch`]. Tensors are kept pixel-major (`[pixel][channel]`), so every 1 × 1 convolution is one matrix
//! product over rows of pixels, split across the processor's threads.

use std::sync::Arc;

use faer::{Parallelism, mat};
use rayon::prelude::*;

use crate::run::{Error, TileRunner};
use crate::torch::StateDict;

/// Largest offset of a neighbour, in cells of the block's scale (the published models' `max_search_dist`).
const MAX_SEARCH: f32 = 9.0;
/// Slope of the leaky ReLUs in the offset networks.
const LEAKY: f32 = 0.1;
/// Pixels a thread multiplies at once.
const ROWS: usize = 256;
/// Largest tile side run.
const MAX_TILE: usize = 1024;

fn bad(why: impl Into<String>) -> Error {
    Error::Load(why.into())
}

/// A pixel-major tensor: `h × w` pixels of `c` channels.
#[derive(Clone, Debug)]
struct T {
    c: usize,
    h: usize,
    w: usize,
    d: Vec<f32>,
}

impl T {
    fn zeros(c: usize, h: usize, w: usize) -> Result<T, Error> {
        let n = c.checked_mul(h).and_then(|n| n.checked_mul(w)).ok_or_else(|| Error::Runtime("a tensor is too large".into()))?;
        let mut d = Vec::new();
        d.try_reserve_exact(n).map_err(|_| Error::Runtime("not enough memory for a denoise tile".into()))?;
        d.resize(n, 0.0);
        Ok(T { c, h, w, d })
    }
}

/// A convolution's weights, ready to multiply: `[k·k·cin_per_group][cout]` per group.
#[derive(Clone, Debug)]
pub struct Conv {
    pub cin: usize,
    pub cout: usize,
    pub k: usize,
    pub stride: usize,
    pub pad: usize,
    pub groups: usize,
    /// One matrix per group, `[(ky·k + kx)·cin_g + ci][co_g]`.
    pub w: Vec<f32>,
    pub bias: Option<Vec<f32>>,
}

/// A depthwise convolution (one filter per channel): `[channel][ky·k + kx]`.
#[derive(Clone, Debug)]
pub struct Depthwise {
    pub c: usize,
    pub k: usize,
    pub w: Vec<f32>,
}

/// A 2 × 2, stride-2 transposed convolution: `[cin][(ky·2 + kx)·cout + co]`.
#[derive(Clone, Debug)]
pub struct Up {
    pub cin: usize,
    pub cout: usize,
    pub w: Vec<f32>,
}

/// Depthwise 7 × 7, then two linear layers with a ReLU between, added to the input.
#[derive(Clone, Debug)]
pub struct ConvNext {
    pub dw: Depthwise,
    pub fc1: Conv,
    pub fc2: Conv,
}

#[derive(Clone, Debug)]
pub struct Nonlocal {
    pub c: usize,
    pub nh: usize,
    pub nw: usize,
    pub encoder: ConvNext,
    pub decoder: ConvNext,
    pub offsets: Vec<Conv>,
    pub dct: Conv,
    pub wiener: [(Conv, Depthwise); 3],
    pub aggregate: Conv,
}

/// The whole network.
#[derive(Clone, Debug)]
pub struct Net {
    pub head: Conv,
    pub down1: (Nonlocal, Conv),
    pub down2: (Nonlocal, Conv),
    pub body: Nonlocal,
    pub up2: (Up, Nonlocal),
    pub up1: (Up, Nonlocal),
    pub tail: Conv,
    params: usize,
}

/// Reads the tensors of one model out of a state dict, by name, checking each one's shape.
struct Weights<'a> {
    sd: &'a StateDict,
    prefix: &'a str,
    params: usize,
}

impl Weights<'_> {
    fn get(&mut self, name: &str, shape: &[usize]) -> Result<Vec<f32>, Error> {
        let full = format!("{}{name}", self.prefix);
        let t = self.sd.get(&full).ok_or_else(|| bad(format!("the weights have no `{full}`")))?;
        if t.shape != shape || shape.iter().try_fold(1usize, |n, &d| n.checked_mul(d)) != Some(t.data.len()) {
            return Err(bad(format!("`{full}` has the shape {:?} and {} numbers, not {:?}", t.shape, t.data.len(), shape)));
        }
        if t.data.iter().any(|v| !v.is_finite()) {
            return Err(bad(format!("`{full}` has numbers that are not finite")));
        }
        self.params += t.data.len();
        Ok(t.data.clone())
    }

    fn shape(&self, name: &str) -> Option<&[usize]> {
        self.sd.get(&format!("{}{name}", self.prefix)).map(|t| t.shape.as_slice())
    }

    /// A convolution stored as PyTorch does, `[cout][cin/groups][k][k]`.
    /// `shape` is `[cin, cout, k, stride, groups]`.
    fn conv(&mut self, name: &str, shape: [usize; 5], bias: bool) -> Result<Conv, Error> {
        let [cin, cout, k, stride, groups] = shape;
        if groups == 0 || !cin.is_multiple_of(groups) || !cout.is_multiple_of(groups) {
            return Err(bad(format!("`{name}` has groups that do not divide its channels")));
        }
        let (cg, og) = (cin / groups, cout / groups);
        let raw = self.get(&format!("{name}.weight"), &[cout, cg, k, k])?;
        let bias = if bias { Some(self.get(&format!("{name}.bias"), &[cout])?) } else { None };
        let mut w = vec![0f32; raw.len()];
        for co in 0..cout {
            let (g, o) = (co / og, co % og);
            for ci in 0..cg {
                for t in 0..k * k {
                    let from = (co * cg + ci) * k * k + t;
                    let to = g * (k * k * cg * og) + (t * cg + ci) * og + o;
                    if let (Some(d), Some(&v)) = (w.get_mut(to), raw.get(from)) {
                        *d = v;
                    }
                }
            }
        }
        // "same" padding for odd kernels; none for the 2 × 2, stride-2 down-convolutions
        let pad = if k % 2 == 1 { k / 2 } else { 0 };
        Ok(Conv { cin, cout, k, stride, pad, groups, w, bias })
    }

    /// A linear layer, `[out][in]`: a 1 × 1 convolution.
    fn linear(&mut self, name: &str, cin: usize, cout: usize) -> Result<Conv, Error> {
        let raw = self.get(&format!("{name}.weight"), &[cout, cin])?;
        let mut w = vec![0f32; raw.len()];
        for co in 0..cout {
            for ci in 0..cin {
                if let (Some(d), Some(&v)) = (w.get_mut(ci * cout + co), raw.get(co * cin + ci)) {
                    *d = v;
                }
            }
        }
        Ok(Conv { cin, cout, k: 1, stride: 1, pad: 0, groups: 1, w, bias: None })
    }

    fn depthwise(&mut self, name: &str, c: usize, k: usize) -> Result<Depthwise, Error> {
        Ok(Depthwise { c, k, w: self.get(&format!("{name}.weight"), &[c, 1, k, k])? })
    }

    fn up(&mut self, name: &str, cin: usize, cout: usize) -> Result<Up, Error> {
        let raw = self.get(&format!("{name}.weight"), &[cin, cout, 2, 2])?;
        let mut w = vec![0f32; raw.len()];
        for ci in 0..cin {
            for co in 0..cout {
                for t in 0..4 {
                    if let (Some(d), Some(&v)) = (w.get_mut(ci * 4 * cout + t * cout + co), raw.get((ci * cout + co) * 4 + t)) {
                        *d = v;
                    }
                }
            }
        }
        Ok(Up { cin, cout, w })
    }

    fn convnext(&mut self, name: &str, c: usize) -> Result<ConvNext, Error> {
        Ok(ConvNext {
            dw: self.depthwise(&format!("{name}.dwconv"), c, 7)?,
            fc1: self.linear(&format!("{name}.ffn.ffn.0"), c, 2 * c)?,
            fc2: self.linear(&format!("{name}.ffn.ffn.4"), 2 * c, c)?,
        })
    }

    fn nonlocal(&mut self, name: &str, c: usize) -> Result<Nonlocal, Error> {
        // the neighbourhood's shape, from the offset network's last layer (two numbers per neighbour)
        let last = format!("{name}.offset_cnn.cnn.10.weight");
        let k = self.shape(&last).and_then(|s| s.first()).map(|n| n / 2).ok_or_else(|| bad(format!("the weights have no `{last}`")))?;
        let (nh, nw) = match k {
            25 => (5, 5),
            15 => (3, 5),
            9 => (3, 3),
            _ => return Err(bad(format!("a nonlocal block with {k} neighbours is not one of the published shapes"))),
        };
        let ck = c * k;
        let mut offsets = Vec::new();
        for (i, (cin, cout, ks)) in [(c, c, 1), (c, c, 3), (c, c, 3), (c, c, 3), (c, c, 3), (c, 2 * k, 1)].into_iter().enumerate() {
            offsets.push(self.conv(&format!("{name}.offset_cnn.cnn.{}", 2 * i), [cin, cout, ks, 1, 1], true)?);
        }
        let wiener = [
            (self.conv(&format!("{name}.wiener_sub.0"), [ck, ck, 1, 1, 1], false)?, self.depthwise(&format!("{name}.wiener_sub.1"), ck, 3)?),
            (self.conv(&format!("{name}.wiener_sub.3"), [ck, ck, 1, 1, 1], false)?, self.depthwise(&format!("{name}.wiener_sub.4"), ck, 3)?),
            (self.conv(&format!("{name}.wiener_sub.6"), [ck, ck, 1, 1, 1], false)?, self.depthwise(&format!("{name}.wiener_sub.7"), ck, 3)?),
        ];
        Ok(Nonlocal {
            c,
            nh,
            nw,
            encoder: self.convnext(&format!("{name}.encoder.0"), c)?,
            decoder: self.convnext(&format!("{name}.decoder.0"), c)?,
            offsets,
            dct: self.conv(&format!("{name}.dct_sub"), [ck, ck, 1, 1, c], false)?,
            wiener,
            // the inverse transform and the aggregation are linear and adjacent: one matrix does both
            aggregate: compose_grouped(
                &self.conv(&format!("{name}.inv_dct_sub.0"), [ck, ck, 1, 1, c], false)?,
                &self.conv(&format!("{name}.inv_dct_sub.1"), [ck, c, 1, 1, 1], false)?,
            )?,
        })
    }
}

/// One 1 × 1 convolution doing `grouped` (bias-free, groups of equal size) and then `full` (bias-free, one group).
fn compose_grouped(grouped: &Conv, full: &Conv) -> Result<Conv, Error> {
    let ok = grouped.k == 1 && full.k == 1 && full.groups == 1 && grouped.cout == full.cin && grouped.cin == grouped.cout;
    if !ok || grouped.bias.is_some() || full.bias.is_some() || grouped.groups == 0 {
        return Err(bad("layers that cannot be joined"));
    }
    let (n, k, co) = (grouped.cin, grouped.cin / grouped.groups, full.cout);
    let mut w = vec![0f32; n * co];
    for i in 0..n {
        let (g, il) = (i / k, i % k);
        let row = w.get_mut(i * co..(i + 1) * co).ok_or_else(|| bad("short weights"))?;
        for jl in 0..k {
            let a = grouped.w.get(g * k * k + il * k + jl).copied().unwrap_or(0.0);
            let from = full.w.get((g * k + jl) * co..(g * k + jl + 1) * co).ok_or_else(|| bad("short weights"))?;
            for (r, &b) in row.iter_mut().zip(from) {
                *r += a * b;
            }
        }
    }
    Ok(Conv { cin: n, cout: co, k: 1, stride: 1, pad: 0, groups: 1, w, bias: None })
}

impl Net {
    /// The network in `sd` (a training checkpoint names its tensors `model.…`; a bare state dict does not).
    pub fn from_state_dict(sd: &StateDict) -> Result<Net, Error> {
        let prefix = if sd.contains_key("model.head.weight") { "model." } else { "" };
        let mut w = Weights { sd, prefix, params: 0 };
        let head_shape = w.shape("head.weight").map(<[usize]>::to_vec).ok_or_else(|| bad("the weights have no `head.weight`: not this network"))?;
        let [f, cin, 3, 3] = head_shape.as_slice() else { return Err(bad("the first layer is not a 3 × 3 convolution")) };
        let (f, cin) = (*f, *cin);
        if cin != 8 || f == 0 || f > 256 {
            return Err(bad(format!("the network takes {cin} channels with {f} features; the raw model takes 8 (four planes and their noise)")));
        }
        let net = Net {
            head: w.conv("head", [8, f, 3, 1, 1], false)?,
            down1: (w.nonlocal("down1.0", f)?, w.conv("down1.1", [f, 2 * f, 2, 2, 1], false)?),
            down2: (w.nonlocal("down2.0", 2 * f)?, w.conv("down2.1", [2 * f, 4 * f, 2, 2, 1], false)?),
            body: w.nonlocal("body.0", 4 * f)?,
            up2: (w.up("up2.0", 4 * f, 2 * f)?, w.nonlocal("up2.1", 2 * f)?),
            up1: (w.up("up1.0", 2 * f, f)?, w.nonlocal("up1.1", f)?),
            tail: w.conv("tail", [f, 4, 3, 1, 1], false)?,
            params: 0,
        };
        Ok(Net { params: w.params, ..net })
    }

    /// Numbers in the network.
    pub fn params(&self) -> usize {
        self.params
    }

    /// Multiply-adds for a `side × side` tile (for estimating time).
    pub fn macs(&self, side: usize) -> u64 {
        let conv = |c: &Conv, px: u64| px * (c.k * c.k * (c.cin / c.groups) * c.cout) as u64;
        let dw = |d: &Depthwise, px: u64| px * (d.c * d.k * d.k) as u64;
        let cn = |b: &ConvNext, px: u64| dw(&b.dw, px) + conv(&b.fc1, px) + conv(&b.fc2, px);
        let nl = |b: &Nonlocal, px: u64| {
            cn(&b.encoder, px)
                + cn(&b.decoder, px)
                + b.offsets.iter().map(|c| conv(c, px)).sum::<u64>()
                + conv(&b.dct, px)
                + b.wiener.iter().map(|(c, d)| conv(c, px) + dw(d, px)).sum::<u64>()
                + conv(&b.aggregate, px)
        };
        let px = (side * side) as u64;
        conv(&self.head, px)
            + nl(&self.down1.0, px)
            + conv(&self.down1.1, px / 4)
            + nl(&self.down2.0, px / 4)
            + conv(&self.down2.1, px / 16)
            + nl(&self.body, px / 16)
            + px / 16 * (self.up2.0.cin * self.up2.0.cout * 4) as u64
            + nl(&self.up2.1, px / 4)
            + px / 4 * (self.up1.0.cin * self.up1.0.cout * 4) as u64
            + nl(&self.up1.1, px)
            + conv(&self.tail, px)
    }

    /// Run on an 8-channel input of `h × w` pixels (both multiples of 4), pixel-major; gives 4 channels, pixel-major.
    fn forward(&self, x: &T) -> Result<T, Error> {
        if x.c != 8 || !x.h.is_multiple_of(4) || !x.w.is_multiple_of(4) || x.h == 0 || x.w == 0 {
            return Err(Error::Input("the network takes 8 channels of a size that divides by 4".into()));
        }
        let f0 = conv(x, &self.head)?;
        let f1 = conv(&nonlocal(&f0, &self.down1.0)?, &self.down1.1)?;
        let f2 = conv(&nonlocal(&f1, &self.down2.0)?, &self.down2.1)?;
        let f2 = add(nonlocal(&f2, &self.body)?, &f2)?;
        let f1 = add(nonlocal(&up(&f2, &self.up2.0)?, &self.up2.1)?, &f1)?;
        let f0 = add(nonlocal(&up(&f1, &self.up1.0)?, &self.up1.1)?, &f0)?;
        conv(&f0, &self.tail)
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// layers

fn add(mut a: T, b: &T) -> Result<T, Error> {
    if a.d.len() != b.d.len() || a.c != b.c {
        return Err(Error::Runtime("adding tensors of different shapes".into()));
    }
    a.d.par_iter_mut().zip(&b.d).for_each(|(x, y)| *x += y);
    Ok(a)
}

/// `y = a · b` for row-major `a` (`n × k`, row stride `sa`), `b` (`k × m`, row stride `sb`), into `y` (`n × m`, row stride
/// `sy`); the strides let a group's columns be taken out of wider rows. Every size is checked against its slice first,
/// so the matrix library's own assertions never see a size that does not fit.
/// Rows of a matrix: its numbers and the distance between the starts of its rows.
struct View<'a> {
    s: &'a [f32],
    stride: usize,
}

fn gemm(a: View<'_>, b: View<'_>, y: &mut [f32], sy: usize, (n, k, m): (usize, usize, usize)) -> Result<(), Error> {
    let (View { s: a, stride: sa }, View { s: b, stride: sb }) = (a, b);
    // the last element a row-major `rows × cols` view with this stride touches must be inside the slice
    let fits = |len: usize, rows: usize, stride: usize, cols: usize| {
        cols <= stride && (rows - 1).checked_mul(stride).and_then(|v| v.checked_add(cols)).is_some_and(|end| end <= len)
    };
    if n == 0 || k == 0 || m == 0 || !fits(a.len(), n, sa, k) || !fits(b.len(), k, sb, m) || !fits(y.len(), n, sy, m) {
        return Err(Error::Runtime("matrix sizes do not fit".into()));
    }
    // a row-major view with a row stride is the transpose of a column-major one with that column stride
    let av = mat::from_column_major_slice_with_stride::<f32>(a, k, n, sa).transpose();
    let bv = mat::from_column_major_slice_with_stride::<f32>(b, m, k, sb).transpose();
    let yv = mat::from_column_major_slice_with_stride_mut::<f32>(y, m, n, sy).transpose_mut();
    faer::mul::matmul(yv, av, bv, None, 1.0, Parallelism::None);
    Ok(())
}

/// What follows a layer, applied while its output is still in cache.
#[derive(Clone, Copy, PartialEq)]
enum Act {
    None,
    Relu,
    Leaky,
    /// The offsets: at most `MAX_SEARCH` cells either way.
    Search,
}

impl Act {
    fn apply(self, v: f32) -> f32 {
        match self {
            Act::None => v,
            Act::Relu => v.max(0.0),
            Act::Leaky => {
                if v < 0.0 {
                    v * LEAKY
                } else {
                    v
                }
            }
            Act::Search => MAX_SEARCH * v.tanh(),
        }
    }
}

fn conv(x: &T, c: &Conv) -> Result<T, Error> {
    conv_act(x, c, Act::None)
}

/// A convolution, pixel-major in and out, then `act`. 1 × 1 convolutions multiply rows of pixels as they are; larger
/// kernels gather each block of output pixels' taps first.
fn conv_act(x: &T, c: &Conv, act: Act) -> Result<T, Error> {
    if x.c != c.cin {
        return Err(Error::Runtime(format!("a convolution of {} channels got {}", c.cin, x.c)));
    }
    let oh = (x.h + 2 * c.pad).checked_sub(c.k).map(|n| n / c.stride + 1).ok_or_else(|| Error::Runtime("the tile is too small".into()))?;
    let ow = (x.w + 2 * c.pad).checked_sub(c.k).map(|n| n / c.stride + 1).ok_or_else(|| Error::Runtime("the tile is too small".into()))?;
    let mut out = T::zeros(c.cout, oh, ow)?;
    let (cg, og) = (c.cin / c.groups, c.cout / c.groups);
    let taps = c.k * c.k * cg;
    let direct = c.k == 1 && c.stride == 1 && c.pad == 0;
    out.d.par_chunks_mut(ROWS * c.cout).enumerate().try_for_each(|(block, y)| -> Result<(), Error> {
        let p0 = block * ROWS;
        let n = y.len() / c.cout;
        // many small groups (the transforms of each channel's neighbours): per pixel, without a matrix call per group
        if direct && c.groups > 1 {
            let a = x.d.get(p0 * c.cin..(p0 + n) * c.cin).ok_or_else(|| Error::Runtime("short input".into()))?;
            for (px, out) in a.chunks_exact(c.cin).zip(y.chunks_exact_mut(c.cout)) {
                for ((xs, ys), wg) in px.chunks_exact(cg).zip(out.chunks_exact_mut(og)).zip(c.w.chunks_exact(cg * og)) {
                    for (&v, wrow) in xs.iter().zip(wg.chunks_exact(og)) {
                        for (o, &w) in ys.iter_mut().zip(wrow) {
                            *o += v * w;
                        }
                    }
                }
                finish(out, c.bias.as_deref(), act);
            }
            return Ok(());
        }
        let mut lowered = if direct { Vec::new() } else { vec![0f32; n * taps] };
        for g in 0..c.groups {
            let wg = c.w.get(g * taps * og..(g + 1) * taps * og).ok_or_else(|| Error::Runtime("short weights".into()))?;
            let yg = y.get_mut(g * og..).ok_or_else(|| Error::Runtime("short output".into()))?;
            if direct {
                let a = x.d.get(p0 * c.cin + g * cg..).ok_or_else(|| Error::Runtime("short input".into()))?;
                gemm(View { s: a, stride: c.cin }, View { s: wg, stride: og }, yg, c.cout, (n, cg, og))?;
            } else {
                for (r, row) in lowered.chunks_exact_mut(taps).enumerate() {
                    let (oy, ox) = ((p0 + r) / ow, (p0 + r) % ow);
                    for ky in 0..c.k {
                        for kx in 0..c.k {
                            let dst =
                                row.get_mut((ky * c.k + kx) * cg..(ky * c.k + kx + 1) * cg).ok_or_else(|| Error::Runtime("short taps".into()))?;
                            let (iy, ix) = ((oy * c.stride + ky).checked_sub(c.pad), (ox * c.stride + kx).checked_sub(c.pad));
                            match (iy, ix) {
                                (Some(iy), Some(ix)) if iy < x.h && ix < x.w => {
                                    let at = (iy * x.w + ix) * c.cin + g * cg;
                                    dst.copy_from_slice(x.d.get(at..at + cg).ok_or_else(|| Error::Runtime("short input".into()))?);
                                }
                                _ => dst.fill(0.0),
                            }
                        }
                    }
                }
                gemm(View { s: &lowered, stride: taps }, View { s: wg, stride: og }, yg, c.cout, (n, taps, og))?;
            }
        }
        if c.bias.is_some() || act != Act::None {
            for row in y.chunks_exact_mut(c.cout) {
                finish(row, c.bias.as_deref(), act);
            }
        }
        Ok(())
    })?;
    Ok(out)
}

/// Add the bias and apply the activation to one pixel's channels.
fn finish(px: &mut [f32], bias: Option<&[f32]>, act: Act) {
    match bias {
        Some(b) => px.iter_mut().zip(b).for_each(|(v, b)| *v = act.apply(*v + b)),
        None if act != Act::None => px.iter_mut().for_each(|v| *v = act.apply(*v)),
        None => {}
    }
}

fn depthwise(x: &T, d: &Depthwise) -> Result<T, Error> {
    depthwise_act(x, d, Act::None, None)
}

/// A depthwise convolution with "same" zero padding, then `act`; with `gate`, the result is instead `gate · sigmoid(v)`
/// (the shrinkage applied to the transform).
fn depthwise_act(x: &T, d: &Depthwise, act: Act, gate: Option<&T>) -> Result<T, Error> {
    if gate.is_some_and(|g| g.d.len() != x.d.len()) {
        return Err(Error::Runtime("a gate of the wrong size".into()));
    }
    if x.c != d.c {
        return Err(Error::Runtime("a depthwise convolution got the wrong channels".into()));
    }
    let mut out = T::zeros(x.c, x.h, x.w)?;
    let (c, k, pad) = (x.c, d.k, d.k / 2);
    // weights tap-major, so the inner loop runs over contiguous channels
    let mut wt = vec![0f32; k * k * c];
    for ch in 0..c {
        for t in 0..k * k {
            if let (Some(dst), Some(&v)) = (wt.get_mut(t * c + ch), d.w.get(ch * k * k + t)) {
                *dst = v;
            }
        }
    }
    out.d.par_chunks_mut(x.w * c).enumerate().for_each(|(oy, row)| {
        for ox in 0..x.w {
            let Some(o) = row.get_mut(ox * c..(ox + 1) * c) else { continue };
            for ky in 0..k {
                let Some(iy) = (oy + ky).checked_sub(pad).filter(|&v| v < x.h) else { continue };
                for kx in 0..k {
                    let Some(ix) = (ox + kx).checked_sub(pad).filter(|&v| v < x.w) else { continue };
                    let (Some(src), Some(w)) =
                        (x.d.get((iy * x.w + ix) * c..(iy * x.w + ix + 1) * c), wt.get((ky * k + kx) * c..(ky * k + kx + 1) * c))
                    else {
                        continue;
                    };
                    for ((o, s), w) in o.iter_mut().zip(src).zip(w) {
                        *o += s * w;
                    }
                }
            }
            let at = (oy * x.w + ox) * c;
            match gate.and_then(|g| g.d.get(at..at + c)) {
                Some(g) => o.iter_mut().zip(g).for_each(|(v, g)| *v = g / (1.0 + (-*v).exp())),
                None => finish(o, None, act),
            }
        }
    });
    Ok(out)
}

/// A 2 × 2, stride-2 transposed convolution: each input pixel becomes a 2 × 2 block.
fn up(x: &T, u: &Up) -> Result<T, Error> {
    if x.c != u.cin {
        return Err(Error::Runtime("an up-convolution got the wrong channels".into()));
    }
    let (ow, co) = (2 * x.w, u.cout);
    let mut out = T::zeros(co, 2 * x.h, ow)?;
    out.d.par_chunks_mut(2 * ow * co).enumerate().try_for_each(|(iy, rows)| -> Result<(), Error> {
        let a = x.d.get(iy * x.w * x.c..(iy + 1) * x.w * x.c).ok_or_else(|| Error::Runtime("short input".into()))?;
        let mut y = vec![0f32; x.w * 4 * co];
        gemm(View { s: a, stride: x.c }, View { s: &u.w, stride: 4 * co }, &mut y, 4 * co, (x.w, x.c, 4 * co))?;
        for ix in 0..x.w {
            for t in 0..4 {
                let (dy, dx) = (t / 2, t % 2);
                let to = (dy * ow + 2 * ix + dx) * co;
                if let (Some(d), Some(s)) = (rows.get_mut(to..to + co), y.get((ix * 4 + t) * co..(ix * 4 + t + 1) * co)) {
                    d.copy_from_slice(s);
                }
            }
        }
        Ok(())
    })?;
    Ok(out)
}

fn convnext(x: &T, b: &ConvNext) -> Result<T, Error> {
    let y = conv_act(&depthwise(x, &b.dw)?, &b.fc1, Act::Relu)?;
    add(conv(&y, &b.fc2)?, x)
}

/// Bilinear sample of channel-run `c` at `(y, x)`, zero outside, as deformable convolution samples.
fn corners(h: usize, w: usize, y: f32, x: f32) -> [(Option<usize>, f32); 4] {
    let none = [(None, 0.0); 4];
    if !(y > -1.0 && y < h as f32 && x > -1.0 && x < w as f32) {
        return none;
    }
    let (y0, x0) = (y.floor(), x.floor());
    let (ly, lx) = (y - y0, x - x0);
    let at =
        |yy: f32, xx: f32| -> Option<usize> { (yy >= 0.0 && xx >= 0.0 && yy < h as f32 && xx < w as f32).then(|| yy as usize * w + xx as usize) };
    [
        (at(y0, x0), (1.0 - ly) * (1.0 - lx)),
        (at(y0, x0 + 1.0), (1.0 - ly) * lx),
        (at(y0 + 1.0, x0), ly * (1.0 - lx)),
        (at(y0 + 1.0, x0 + 1.0), ly * lx),
    ]
}

/// For every pixel, the `nh × nw` neighbourhood around it moved by the learned offsets: `c · K` channels, channel `ch`'s
/// neighbour `k` at `ch · K + k`.
fn gather(x: &T, offsets: &T, nh: usize, nw: usize) -> Result<T, Error> {
    let k = nh * nw;
    if offsets.c != 2 * k || offsets.h != x.h || offsets.w != x.w {
        return Err(Error::Runtime("the offsets do not fit the neighbourhood".into()));
    }
    let c = x.c;
    let mut out = T::zeros(c * k, x.h, x.w)?;
    // a row of pixels per task; each pixel's samples are made channel-contiguous in `sample`, then spread to `ch · K + n`
    out.d.par_chunks_mut(x.w * c * k).enumerate().for_each(|(row, line)| {
        let mut sample = vec![0f32; c];
        for (col, o) in line.chunks_exact_mut(c * k).enumerate() {
            let p = row * x.w + col;
            let Some(off) = offsets.d.get(p * 2 * k..(p + 1) * 2 * k) else { continue };
            for i in 0..nh {
                for j in 0..nw {
                    let n = i * nw + j;
                    let (dy, dx) = (off.get(2 * n).copied().unwrap_or(0.0), off.get(2 * n + 1).copied().unwrap_or(0.0));
                    let y = row as f32 - (nh / 2) as f32 + i as f32 + dy;
                    let xx = col as f32 - (nw / 2) as f32 + j as f32 + dx;
                    sample.fill(0.0);
                    for (at, wt) in corners(x.h, x.w, y, xx) {
                        let Some(src) = at.and_then(|q| x.d.get(q * c..(q + 1) * c)) else { continue };
                        for (s, &v) in sample.iter_mut().zip(src) {
                            *s += wt * v;
                        }
                    }
                    for (d, &s) in o.iter_mut().skip(n).step_by(k).zip(&sample) {
                        *d = s;
                    }
                }
            }
        }
    });
    Ok(out)
}

fn nonlocal(x: &T, b: &Nonlocal) -> Result<T, Error> {
    let x = convnext(x, &b.encoder)?;
    let last = b.offsets.len().saturating_sub(1);
    let mut off: Option<T> = None;
    for (i, c) in b.offsets.iter().enumerate() {
        let act = if i < last { Act::Leaky } else { Act::Search };
        off = Some(conv_act(off.as_ref().unwrap_or(&x), c, act)?);
    }
    let off = off.ok_or_else(|| Error::Runtime("a nonlocal block has no offset network".into()))?;
    let stack = gather(&x, &off, b.nh, b.nw)?;
    drop(off);
    let dct = conv(&stack, &b.dct)?;
    let mut w = stack;
    for (i, (c, d)) in b.wiener.iter().enumerate() {
        // ReLU after the first two, and the last one's sigmoid gates the transform
        let (act, gate) = if i < 2 { (Act::Relu, None) } else { (Act::None, Some(&dct)) };
        w = depthwise_act(&conv(&w, c)?, d, act, gate)?;
    }
    drop(dct);
    let y = conv(&w, &b.aggregate)?;
    if y.c != b.c {
        return Err(Error::Runtime("a nonlocal block gave the wrong channels".into()));
    }
    convnext(&y, &b.decoder)
}

// ---------------------------------------------------------------------------------------------------------------------
// the tile runner

/// Something that runs the network on one tile: `x` is `t × t` pixels of 8 channels (the four planes, then their noise),
/// pixel-major; the answer is `t × t` pixels of the 4 cleaned planes, pixel-major. The processor ([`Net`]) and the
/// graphics card (`lightcraft_gpu::nlmf`) both do.
pub trait Forward: Send + Sync {
    fn forward(&self, x: &[f32], t: usize) -> Result<Vec<f32>, Error>;
}

impl Forward for Net {
    fn forward(&self, x: &[f32], t: usize) -> Result<Vec<f32>, Error> {
        if t == 0 || t > MAX_TILE || x.len() != 8 * t * t {
            return Err(Error::Input("the tile is not 8 channels of t × t pixels".into()));
        }
        let y = Net::forward(self, &T { c: 8, h: t, w: t, d: x.to_vec() })?;
        if y.c != 4 || y.h != t || y.w != t {
            return Err(Error::Model("an output of the wrong size".into()));
        }
        Ok(y.d)
    }
}

/// The network as a [`TileRunner`].
#[derive(Clone)]
pub struct NlmfRunner {
    pub net: Arc<dyn Forward>,
    /// The photo's noise as `(a, b)`, variance = `a · signal + b` (white = 1; see `builtin::measure_noise`). Without it
    /// each tile is measured on its own, which is rougher.
    pub noise: Option<(f32, f32)>,
}

impl NlmfRunner {
    /// Clean four planes `[R, G1, G2, B]` of `t × t` cells; gives them cleaned in the same order.
    pub fn clean_planes(&self, input: &[f32], t: usize) -> Result<Vec<Vec<f32>>, Error> {
        if t == 0 || t > MAX_TILE || !t.is_multiple_of(4) || input.len() != 4 * t * t {
            return Err(Error::Input("the tile is not four square planes of a side that divides by 4".into()));
        }
        let n = t * t;
        let (a, b) = self.noise.unwrap_or_else(|| tile_noise(input, t));
        let (a, b) = (if a.is_finite() { a.max(0.0) } else { 0.0 }, if b.is_finite() { b.max(0.0) } else { 0.0 });
        // the network's order is R, Gr, B, Gb: our G1 shares the red row, G2 the blue one
        const ORDER: [usize; 4] = [0, 1, 3, 2];
        let mut x = vec![0f32; 8 * n];
        for (p, px) in x.as_chunks_mut::<8>().0.iter_mut().enumerate() {
            for (i, &plane) in ORDER.iter().enumerate() {
                let v = input.get(plane * n + p).copied().filter(|v| v.is_finite()).unwrap_or(0.0).clamp(0.0, 1.0);
                if let Some(d) = px.get_mut(i) {
                    *d = v;
                }
                if let Some(d) = px.get_mut(4 + i) {
                    *d = (a * v + b).max(0.0).sqrt();
                }
            }
        }
        let y = self.net.forward(&x, t)?;
        if y.len() != 4 * n || y.iter().any(|v| !v.is_finite()) {
            return Err(Error::Model("an output of the wrong size, or numbers that are not finite".into()));
        }
        let mut planes = vec![vec![0f32; n]; 4];
        for (p, px) in y.as_chunks::<4>().0.iter().enumerate() {
            for (i, &plane) in ORDER.iter().enumerate() {
                if let (Some(d), Some(&v)) = (planes.get_mut(plane).and_then(|pl| pl.get_mut(p)), px.get(i)) {
                    *d = v;
                }
            }
        }
        Ok(planes)
    }
}

/// The noise of one tile of four planes, measured from the tile (see `builtin::measure_noise`), or almost none when it
/// cannot be.
fn tile_noise(planes: &[f32], t: usize) -> (f32, f32) {
    let (n, s) = (t * t, 2 * t);
    let mut mosaic = vec![0f32; s * s];
    for y in 0..t {
        for x in 0..t {
            for (plane, (dx, dy)) in [(0, 0), (1, 0), (0, 1), (1, 1)].into_iter().enumerate() {
                if let (Some(d), Some(&v)) = (mosaic.get_mut((2 * y + dy) * s + 2 * x + dx), planes.get(plane * n + y * t + x)) {
                    *d = v;
                }
            }
        }
    }
    crate::builtin::measure_noise(&mosaic, s, s).unwrap_or((0.0, 1e-6))
}

/// What [`self_check`] found: the error of a noisy synthetic tile against its clean truth, before and after.
#[derive(Clone, Copy, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SelfCheck {
    pub rms_before: f32,
    pub rms_after: f32,
    pub ms: f64,
}

/// Clean a 64-cell synthetic tile (a smooth scene with an edge, with shot and read noise) and say how close it came to
/// the truth. A model that works removes most of the noise.
pub fn self_check(net: &Arc<dyn Forward>) -> Result<SelfCheck, Error> {
    let t = 64;
    let (a, b) = (0.004f32, 0.00002f32);
    let truth: Vec<f32> = (0..4 * t * t)
        .map(|i| {
            let (p, x, y) = (i / (t * t), i % t, (i / t) % t);
            let base = if x > t / 2 { 0.45 } else { 0.15 } + 0.1 * (y as f32 / t as f32);
            base * [0.5, 1.0, 1.0, 0.7].get(p).copied().unwrap_or(1.0)
        })
        .collect();
    // deterministic noise with the variance the model is told
    let mut s = 0x2545_f491_4f6c_dd1du64;
    let mut unit = || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        (s >> 40) as f32 / (1u64 << 23) as f32 - 1.0
    };
    let noisy: Vec<f32> = truth.iter().map(|&v| v + unit() * 3f32.sqrt() * (a * v + b).sqrt()).collect();
    let runner = NlmfRunner { net: net.clone(), noise: Some((a, b)) };
    let started = web_time::Instant::now();
    let clean = runner.clean_planes(&noisy, t)?.concat();
    let ms = started.elapsed().as_secs_f64() * 1000.0;
    let rms = |v: &[f32]| (v.iter().zip(&truth).map(|(x, y)| (x - y) * (x - y)).sum::<f32>() / truth.len() as f32).sqrt();
    Ok(SelfCheck { rms_before: rms(&noisy), rms_after: rms(&clean), ms })
}

impl TileRunner for NlmfRunner {
    fn run(&self, input: &[f32]) -> Result<Vec<f32>, Error> {
        let t = ((input.len() / 4) as f64).sqrt().round() as usize;
        let planes = self.clean_planes(input, t)?;
        Ok(crate::builtin::demosaic(&planes, t))
    }
}

/// Deterministic numbers in [-1, 1), for synthetic weights.
fn unit_noise(n: usize, seed: u64) -> Vec<f32> {
    let mut s = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    (0..n)
        .map(|_| {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s >> 40) as f32 / (1u64 << 23) as f32 - 1.0
        })
        .collect()
}

/// The published network's tensors with random weights, for `f` features (tests here and of the GPU version).
#[doc(hidden)]
pub fn synthetic_weights(f: usize) -> StateDict {
    let mut e: Vec<(String, Vec<usize>)> = vec![("head.weight".into(), vec![f, 8, 3, 3]), ("tail.weight".into(), vec![4, f, 3, 3])];
    let mut block = |name: &str, c: usize, k: usize| {
        let ck = c * k;
        for part in ["encoder", "decoder"] {
            e.push((format!("{name}.{part}.0.dwconv.weight"), vec![c, 1, 7, 7]));
            e.push((format!("{name}.{part}.0.ffn.ffn.0.weight"), vec![2 * c, c]));
            e.push((format!("{name}.{part}.0.ffn.ffn.4.weight"), vec![c, 2 * c]));
        }
        for (i, (cout, ks)) in [(c, 1), (c, 3), (c, 3), (c, 3), (c, 3), (2 * k, 1)].into_iter().enumerate() {
            e.push((format!("{name}.offset_cnn.cnn.{}.weight", 2 * i), vec![cout, c, ks, ks]));
            e.push((format!("{name}.offset_cnn.cnn.{}.bias", 2 * i), vec![cout]));
        }
        e.push((format!("{name}.dct_sub.weight"), vec![ck, k, 1, 1]));
        for i in [0, 3, 6] {
            e.push((format!("{name}.wiener_sub.{i}.weight"), vec![ck, ck, 1, 1]));
            e.push((format!("{name}.wiener_sub.{}.weight", i + 1), vec![ck, 1, 3, 3]));
        }
        e.push((format!("{name}.inv_dct_sub.0.weight"), vec![ck, k, 1, 1]));
        e.push((format!("{name}.inv_dct_sub.1.weight"), vec![c, ck, 1, 1]));
    };
    block("down1.0", f, 25);
    block("down2.0", 2 * f, 15);
    block("body.0", 4 * f, 9);
    block("up2.1", 2 * f, 15);
    block("up1.1", f, 25);
    e.push(("down1.1.weight".into(), vec![2 * f, f, 2, 2]));
    e.push(("down2.1.weight".into(), vec![4 * f, 2 * f, 2, 2]));
    e.push(("up2.0.weight".into(), vec![4 * f, 2 * f, 2, 2]));
    e.push(("up1.0.weight".into(), vec![2 * f, f, 2, 2]));
    e.into_iter()
        .enumerate()
        .map(|(i, (n, shape))| {
            let len = shape.iter().product::<usize>();
            let scale = 0.3 / (len as f32 / shape.first().copied().unwrap_or(1).max(1) as f32).sqrt();
            (format!("model.{n}"), crate::torch::Tensor { shape, data: unit_noise(len, i as u64).into_iter().map(|v| v * scale).collect() })
        })
        .collect()
}

#[cfg(test)]
mod tests;
