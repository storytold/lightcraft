//! A bounded read of a small TensorFlow Lite model into the same [`Graph`] the ONNX reader makes, so
//! [`crate::net`] runs it: for models published only as `.tflite`, such as Google's MediaPipe face
//! landmark and iris models (Apache-2.0), used as downloaded with no conversion step.
//!
//! Only what such convolutional models use is read: `CONV_2D`, `DEPTHWISE_CONV_2D`, `ADD`, `PRELU`,
//! `MAX_POOL_2D`, `PAD` (of channels, made a 1 × 1 convolution), `RESHAPE` (of one pixel's channels) and `DEQUANTIZE` of float16 weights, on float32 activations, one subgraph, one
//! input. Anything else is an error that names it. TFLite works in NHWC; the graph made here is NCHW
//! like ONNX (weights transposed, `SAME` padding worked out from the tensors' shapes, which TFLite
//! records).
//!
//! The file is a FlatBuffer and is treated as hostile: every offset and length is checked against
//! the file, the number of tensors, operators and weight elements is capped, and a malformed file is
//! an error, never a panic.

use std::collections::HashMap;

use crate::graph::{Attr, Data, Graph, Node, Weight};

const MAX_BYTES: usize = 64 << 20;
const MAX_TENSORS: usize = 20_000;
const MAX_OPS: usize = 20_000;
const MAX_ELEMENTS: usize = 32 << 20;
const MAX_RANK: usize = 8;

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum TfliteError {
    #[error("not a usable TensorFlow Lite model: {0}")]
    Malformed(&'static str),
    #[error("this TensorFlow Lite model uses {0}, which LightCraft can't run")]
    Unsupported(String),
}

type Result<T> = std::result::Result<T, TfliteError>;

fn bad<T>(why: &'static str) -> Result<T> {
    Err(TfliteError::Malformed(why))
}

/// A FlatBuffer table: where it starts and where its vtable is.
#[derive(Clone, Copy)]
struct Table<'a> {
    buf: &'a [u8],
    pos: usize,
    vt: usize,
    vt_len: usize,
}

fn u16_at(b: &[u8], p: usize) -> Result<u16> {
    b.get(p..p.checked_add(2).ok_or(TfliteError::Malformed("an offset overflows"))?)
        .and_then(|s| s.try_into().ok())
        .map(u16::from_le_bytes)
        .ok_or(TfliteError::Malformed("a read past the end of the file"))
}

fn u32_at(b: &[u8], p: usize) -> Result<u32> {
    b.get(p..p.checked_add(4).ok_or(TfliteError::Malformed("an offset overflows"))?)
        .and_then(|s| s.try_into().ok())
        .map(u32::from_le_bytes)
        .ok_or(TfliteError::Malformed("a read past the end of the file"))
}

fn i32_at(b: &[u8], p: usize) -> Result<i32> {
    u32_at(b, p).map(|v| v as i32)
}

impl<'a> Table<'a> {
    fn at(buf: &'a [u8], pos: usize) -> Result<Table<'a>> {
        let soff = i64::from(i32_at(buf, pos)?);
        let vt = i64::try_from(pos).map_err(|_| TfliteError::Malformed("a table offset is too large"))? - soff;
        let vt = usize::try_from(vt).map_err(|_| TfliteError::Malformed("a vtable before the file"))?;
        let vt_len = usize::from(u16_at(buf, vt)?);
        if vt_len < 4 || vt.checked_add(vt_len).is_none_or(|e| e > buf.len()) {
            return bad("a vtable past the end of the file");
        }
        Ok(Table { buf, pos, vt, vt_len })
    }

    /// Where field `i` is, when present.
    fn field(&self, i: usize) -> Result<Option<usize>> {
        let at = 4 + 2 * i;
        if at + 2 > self.vt_len {
            return Ok(None);
        }
        let off = usize::from(u16_at(self.buf, self.vt + at)?);
        Ok((off != 0).then_some(self.pos + off))
    }

    fn u8_or(&self, i: usize, d: u8) -> Result<u8> {
        Ok(match self.field(i)? {
            Some(p) => *self.buf.get(p).ok_or(TfliteError::Malformed("a read past the end of the file"))?,
            None => d,
        })
    }

    fn i32_or(&self, i: usize, d: i32) -> Result<i32> {
        Ok(match self.field(i)? {
            Some(p) => i32_at(self.buf, p)?,
            None => d,
        })
    }

    /// The position a reference field points at (a table, a vector or a string).
    fn target(&self, i: usize) -> Result<Option<usize>> {
        match self.field(i)? {
            None => Ok(None),
            Some(p) => {
                let rel = usize::try_from(u32_at(self.buf, p)?).map_err(|_| TfliteError::Malformed("an offset is too large"))?;
                let t = p.checked_add(rel).filter(|t| *t < self.buf.len()).ok_or(TfliteError::Malformed("a reference past the end of the file"))?;
                Ok(Some(t))
            }
        }
    }

    fn table(&self, i: usize) -> Result<Option<Table<'a>>> {
        self.target(i)?.map(|p| Table::at(self.buf, p)).transpose()
    }

    /// A vector field: (first element's position, length).
    fn vector(&self, i: usize, elem: usize) -> Result<(usize, usize)> {
        let Some(p) = self.target(i)? else { return Ok((0, 0)) };
        let n = usize::try_from(u32_at(self.buf, p)?).map_err(|_| TfliteError::Malformed("a vector is too long"))?;
        let end = n.checked_mul(elem).and_then(|b| b.checked_add(p + 4));
        if end.is_none_or(|e| e > self.buf.len()) {
            return bad("a vector past the end of the file");
        }
        Ok((p + 4, n))
    }

    fn tables(&self, i: usize, max: usize) -> Result<Vec<Table<'a>>> {
        let (start, n) = self.vector(i, 4)?;
        if n > max {
            return bad("too many entries");
        }
        (0..n)
            .map(|k| {
                let at = start + 4 * k;
                let rel = usize::try_from(u32_at(self.buf, at)?).map_err(|_| TfliteError::Malformed("an offset is too large"))?;
                Table::at(self.buf, at.checked_add(rel).ok_or(TfliteError::Malformed("an offset overflows"))?)
            })
            .collect()
    }

    fn i32s(&self, i: usize, max: usize) -> Result<Vec<i32>> {
        let (start, n) = self.vector(i, 4)?;
        if n > max {
            return bad("too many entries");
        }
        (0..n).map(|k| i32_at(self.buf, start + 4 * k)).collect()
    }

    fn bytes(&self, i: usize) -> Result<&'a [u8]> {
        let (start, n) = self.vector(i, 1)?;
        self.buf.get(start..start + n).ok_or(TfliteError::Malformed("a vector past the end of the file"))
    }
}

/// Built-in operator codes (TFLite's `BuiltinOperator`).
const ADD: i32 = 0;
const CONV_2D: i32 = 3;
const DEPTHWISE_CONV_2D: i32 = 4;
const DEQUANTIZE: i32 = 6;
const MAX_POOL_2D: i32 = 17;
const PAD: i32 = 34;
const PRELU: i32 = 54;
const RESHAPE: i32 = 22;

const FLOAT32: u8 = 0;
const FLOAT16: u8 = 1;
const INT32: u8 = 2;

struct Tensor<'a> {
    shape: Vec<usize>,
    kind: u8,
    data: &'a [u8],
}

fn f16_to_f32(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = i32::from((h >> 10) & 0x1f);
    let frac = f32::from(h & 0x3ff);
    match exp {
        0 => sign * frac * 2f32.powi(-24),
        31 => {
            if frac == 0.0 {
                sign * f32::INFINITY
            } else {
                f32::NAN
            }
        }
        e => sign * (1.0 + frac / 1024.0) * 2f32.powi(e - 15),
    }
}

/// A constant tensor's values as float32.
fn floats(t: &Tensor) -> Result<Vec<f32>> {
    let n = elements(&t.shape)?;
    let v: Vec<f32> = match t.kind {
        FLOAT32 => t.data.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect(),
        FLOAT16 => t.data.as_chunks::<2>().0.iter().map(|b| f16_to_f32(u16::from_le_bytes(*b))).collect(),
        _ => return Err(TfliteError::Unsupported("weights that are neither float32 nor float16".into())),
    };
    if v.len() != n {
        return bad("a weight's data does not match its shape");
    }
    if v.iter().any(|x| !x.is_finite()) {
        return bad("a weight is not a finite number");
    }
    Ok(v)
}

fn elements(shape: &[usize]) -> Result<usize> {
    shape.iter().try_fold(1usize, |a, d| a.checked_mul(*d)).filter(|n| *n <= MAX_ELEMENTS).ok_or(TfliteError::Malformed("a tensor is too large"))
}

/// TensorFlow's `SAME` padding of one axis: (before, after).
fn same_pad(input: usize, output: usize, k: usize, stride: usize) -> (i64, i64) {
    let total = (output.saturating_sub(1) * stride + k).saturating_sub(input) as i64;
    (total / 2, total - total / 2)
}

/// NHWC `[a, b, c, d]` of a 4-D shape.
fn nhwc(shape: &[usize]) -> Result<[usize; 4]> {
    shape.try_into().map_err(|_| TfliteError::Unsupported(format!("a tensor of shape {shape:?} (only 4-D activations)")))
}

/// Read a `.tflite` model into a [`Graph`].
pub fn load(bytes: &[u8]) -> Result<Graph> {
    if bytes.len() > MAX_BYTES {
        return bad("the file is larger than 64 MiB");
    }
    if bytes.get(4..8) != Some(b"TFL3") {
        return bad("no TFL3 identifier");
    }
    let root = usize::try_from(u32_at(bytes, 0)?).map_err(|_| TfliteError::Malformed("a bad root"))?;
    let model = Table::at(bytes, root)?;
    let codes: Vec<i32> = model.tables(1, 1000)?.iter().map(|c| Ok(i32::from(c.u8_or(0, 0)? as i8).max(c.i32_or(3, 0)?))).collect::<Result<_>>()?;
    let subgraphs = model.tables(2, 16)?;
    let [g] = subgraphs.as_slice() else { return Err(TfliteError::Unsupported("several subgraphs".into())) };
    let buffers = model.tables(4, MAX_TENSORS + 1)?;
    let tensors: Vec<Tensor> = g
        .tables(0, MAX_TENSORS)?
        .iter()
        .map(|t| {
            let shape = t
                .i32s(0, MAX_RANK)?
                .iter()
                .map(|d| usize::try_from(*d).map_err(|_| TfliteError::Malformed("a negative dimension")))
                .collect::<Result<Vec<_>>>()?;
            elements(&shape)?;
            let buffer = usize::try_from(t.i32_or(2, 0)? as u32).map_err(|_| TfliteError::Malformed("a bad buffer index"))?;
            let data = match buffers.get(buffer) {
                Some(b) => b.bytes(0)?,
                None if buffer == 0 => &[][..],
                None => return bad("a tensor names a buffer that isn't there"),
            };
            Ok(Tensor { shape, kind: t.u8_or(1, FLOAT32)?, data })
        })
        .collect::<Result<_>>()?;
    let tensor = |i: i32| -> Result<&Tensor> {
        usize::try_from(i).ok().and_then(|i| tensors.get(i)).ok_or(TfliteError::Malformed("an operator names a tensor that isn't there"))
    };
    let name = |i: i32| format!("t{i}");
    let inputs = g.i32s(1, 4)?;
    let outputs = g.i32s(2, 16)?;
    let [input] = inputs.as_slice() else { return Err(TfliteError::Unsupported("more than one input".into())) };
    let [n, h, w, c] = nhwc(&tensor(*input)?.shape)?;
    if tensor(*input)?.kind != FLOAT32 {
        return Err(TfliteError::Unsupported("a non-float input".into()));
    }
    let (mut nodes, mut weights): (Vec<Node>, HashMap<String, Weight>) = (Vec::new(), HashMap::new());
    // float16 weights turned float32 by DEQUANTIZE: the output tensor's values
    let mut constants: HashMap<i32, Vec<f32>> = HashMap::new();
    let mut budget = MAX_ELEMENTS;
    let mut take = |n: usize| -> Result<()> {
        budget = budget.checked_sub(n).ok_or(TfliteError::Malformed("the weights are too large"))?;
        Ok(())
    };
    let ops = g.tables(3, MAX_OPS)?;
    for op in &ops {
        let code = usize::try_from(op.i32_or(0, 0)? as u32)
            .ok()
            .and_then(|i| codes.get(i))
            .copied()
            .ok_or(TfliteError::Malformed("an operator names an unknown code"))?;
        let ins = op.i32s(1, 8)?;
        let outs = op.i32s(2, 8)?;
        let [out] = outs.as_slice() else { return Err(TfliteError::Unsupported("an operator with several outputs".into())) };
        let opts = op.table(4)?;
        let opt_i32 = |i: usize, d: i32| -> Result<i32> { opts.map_or(Ok(d), |t| t.i32_or(i, d)) };
        let opt_u8 = |i: usize, d: u8| -> Result<u8> { opts.map_or(Ok(d), |t| t.u8_or(i, d)) };
        let input = |k: usize| -> Result<i32> { ins.get(k).copied().ok_or(TfliteError::Malformed("an operator is missing an input")) };
        // a weight input: a constant tensor, or a dequantized one
        let mut weight = |k: usize| -> Result<Vec<f32>> {
            let i = input(k)?;
            if let Some(v) = constants.get(&i) {
                // each use is a copy of its own in the graph
                take(v.len())?;
                return Ok(v.clone());
            }
            let v = floats(tensor(i)?)?;
            take(v.len())?;
            Ok(v)
        };
        let mut node = |op: &str, inputs: Vec<String>, attrs: Vec<(&str, Attr)>| nodes.push(make(op, inputs, name(*out), attrs));
        match code {
            DEQUANTIZE => {
                let v = floats(tensor(input(0)?)?)?;
                take(v.len())?;
                constants.insert(*out, v);
                continue;
            }
            CONV_2D | DEPTHWISE_CONV_2D => {
                let depthwise = code == DEPTHWISE_CONV_2D;
                let [_, ih, iw, ic] = nhwc(&tensor(input(0)?)?.shape)?;
                let [_, oh, ow, oc] = nhwc(&tensor(*out)?.shape)?;
                let [k0, kh, kw, k3] = nhwc(&tensor(input(1)?)?.shape)?;
                // stride (w, h) and dilation: options 1, 2 and 4/5 (conv) or 5/6 (depthwise)
                let (sw, sh) = (opt_i32(1, 1)?, opt_i32(2, 1)?);
                let (dil_w, dil_h, act) =
                    if depthwise { (opt_i32(5, 1)?, opt_i32(6, 1)?, opt_u8(4, 0)?) } else { (opt_i32(4, 1)?, opt_i32(5, 1)?, opt_u8(3, 0)?) };
                if (dil_w, dil_h) != (1, 1) {
                    return Err(TfliteError::Unsupported("dilated convolutions".into()));
                }
                let (sw, sh) = (usize::try_from(sw).ok().filter(|s| *s >= 1), usize::try_from(sh).ok().filter(|s| *s >= 1));
                let (Some(sw), Some(sh)) = (sw, sh) else { return bad("a convolution's stride is not positive") };
                let kernel = weight(1)?;
                // OHWI (or 1HW(C·m) for depthwise) → OIHW
                let (cout, cin_g) = if depthwise { (k3, 1) } else { (k0, k3) };
                if cout != oc || (!depthwise && cin_g != ic) || (depthwise && k0 != 1) {
                    return bad("a convolution's kernel does not match its tensors");
                }
                let mut oihw = vec![0f32; kernel.len()];
                for o in 0..cout {
                    for y in 0..kh {
                        for x in 0..kw {
                            for i in 0..cin_g {
                                let src = if depthwise { (y * kw + x) * cout + o } else { ((o * kh + y) * kw + x) * cin_g + i };
                                let dst = ((o * cin_g + i) * kh + y) * kw + x;
                                if let (Some(d), Some(s)) = (oihw.get_mut(dst), kernel.get(src)) {
                                    *d = *s;
                                }
                            }
                        }
                    }
                }
                let wname = format!("{}_w", name(*out));
                weights.insert(wname.clone(), Weight { dims: vec![cout, cin_g, kh, kw], data: Data::F32(oihw) });
                let mut inputs = vec![name(input(0)?), wname];
                if ins.get(2).is_some_and(|b| *b >= 0) {
                    let bias = weight(2)?;
                    if bias.len() != cout {
                        return bad("a convolution's bias does not match its outputs");
                    }
                    let bname = format!("{}_b", name(*out));
                    weights.insert(bname.clone(), Weight { dims: vec![cout], data: Data::F32(bias) });
                    inputs.push(bname);
                }
                let (pt, pb) = same_or_valid(opt_u8(0, 0)?, ih, oh, kh, sh);
                let (pl, pr) = same_or_valid(opt_u8(0, 0)?, iw, ow, kw, sw);
                let mut attrs = vec![
                    ("kernel_shape", Attr::Ints(vec![kh as i64, kw as i64])),
                    ("strides", Attr::Ints(vec![sh as i64, sw as i64])),
                    ("pads", Attr::Ints(vec![pt, pl, pb, pr])),
                ];
                if depthwise {
                    if oc % ic.max(1) != 0 {
                        return bad("a depthwise convolution's channels do not divide");
                    }
                    attrs.push(("group", Attr::Int(ic as i64)));
                }
                activation(act, *out, &mut node, inputs, attrs, "Conv")?;
            }
            ADD => {
                let act = opt_u8(0, 0)?;
                let inputs = vec![name(input(0)?), name(input(1)?)];
                activation(act, *out, &mut node, inputs, Vec::new(), "Add")?;
            }
            PRELU => {
                let alpha = weight(1)?;
                let shape = &tensor(input(1)?)?.shape;
                let channels = shape.last().copied().unwrap_or(1);
                if alpha.len() != channels {
                    return Err(TfliteError::Unsupported("a PReLU slope per pixel".into()));
                }
                let aname = format!("{}_a", name(*out));
                weights.insert(aname.clone(), Weight { dims: vec![channels, 1, 1], data: Data::F32(alpha) });
                node("PRelu", vec![name(input(0)?), aname], Vec::new());
            }
            MAX_POOL_2D => {
                let (sw, sh, fw, fh, act) = (opt_i32(1, 1)?, opt_i32(2, 1)?, opt_i32(3, 1)?, opt_i32(4, 1)?, opt_u8(5, 0)?);
                let pos = |v: i32| usize::try_from(v).ok().filter(|v| *v >= 1);
                let (Some(sw), Some(sh), Some(fw), Some(fh)) = (pos(sw), pos(sh), pos(fw), pos(fh)) else {
                    return bad("a pool's window or stride is not positive");
                };
                let [_, ih, iw, _] = nhwc(&tensor(input(0)?)?.shape)?;
                let [_, oh, ow, _] = nhwc(&tensor(*out)?.shape)?;
                let (pt, pb) = same_or_valid(opt_u8(0, 0)?, ih, oh, fh, sh);
                let (pl, pr) = same_or_valid(opt_u8(0, 0)?, iw, ow, fw, sw);
                if (pt, pl, pb, pr) != (0, 0, 0, 0) {
                    return Err(TfliteError::Unsupported("a padded max pool".into()));
                }
                if act != 0 {
                    return Err(TfliteError::Unsupported("an activation fused into a pool".into()));
                }
                node(
                    "MaxPool",
                    vec![name(input(0)?)],
                    vec![("kernel_shape", Attr::Ints(vec![fh as i64, fw as i64])), ("strides", Attr::Ints(vec![sh as i64, sw as i64]))],
                );
            }
            PAD => {
                let p = tensor(input(1)?)?;
                if p.kind != INT32 || p.shape != [4, 2] {
                    return Err(TfliteError::Unsupported("padding that is not a 4 × 2 table of whole numbers".into()));
                }
                let v: Vec<i64> = p.data.as_chunks::<4>().0.iter().map(|b| i64::from(i32::from_le_bytes(*b))).collect();
                let [nb, ne, hb, he, wb, we, cb, ce] = v.as_slice().try_into().map_err(|_| TfliteError::Malformed("a short padding table"))?;
                if [nb, ne, hb, he, wb, we].iter().any(|x| *x != 0) {
                    return Err(TfliteError::Unsupported("padding other than adding channels".into()));
                }
                let [_, _, _, c] = nhwc(&tensor(input(0)?)?.shape)?;
                let (Ok(cb), Ok(ce)) = (usize::try_from(cb), usize::try_from(ce)) else { return bad("a negative pad") };
                let cout = c
                    .checked_add(cb)
                    .and_then(|n| n.checked_add(ce))
                    .filter(|n| *n <= 65_536)
                    .ok_or(TfliteError::Malformed("too many padded channels"))?;
                // zero channels added before and after: a 1 × 1 convolution that copies channel i to
                // channel cb + i (no new operator for the interpreter to learn)
                take(cout * c)?;
                let mut eye = vec![0f32; cout * c];
                for i in 0..c {
                    if let Some(w) = eye.get_mut((cb + i) * c + i) {
                        *w = 1.0;
                    }
                }
                let wname = format!("{}_w", name(*out));
                weights.insert(wname.clone(), Weight { dims: vec![cout, c, 1, 1], data: Data::F32(eye) });
                node("Conv", vec![name(input(0)?), wname], vec![("kernel_shape", Attr::Ints(vec![1, 1]))]);
            }
            RESHAPE => {
                // only a flattening of one pixel's channels: there the NHWC and NCHW orders agree
                let from = &tensor(input(0)?)?.shape;
                if from.len() == 4 && from.get(1..3) != Some(&[1, 1][..]) {
                    return Err(TfliteError::Unsupported("a reshape that reorders pixels".into()));
                }
                let to = &tensor(*out)?.shape;
                if elements(to)? != elements(from)? {
                    return bad("a reshape changes the number of values");
                }
                let dims =
                    to.iter().map(|d| i64::try_from(*d).map_err(|_| TfliteError::Malformed("a huge dimension"))).collect::<Result<Vec<_>>>()?;
                let sname = format!("{}_s", name(*out));
                weights.insert(sname.clone(), Weight { dims: vec![dims.len()], data: Data::I64(dims) });
                node("Reshape", vec![name(input(0)?), sname], Vec::new());
            }
            other => return Err(TfliteError::Unsupported(format!("operator {other}"))),
        }
    }
    if nodes.is_empty() {
        return bad("the model has no operators");
    }
    Ok(Graph { nodes, weights, inputs: vec![(name(*input), vec![n, c, h, w])], outputs: outputs.iter().map(|o| name(*o)).collect() })
}

/// TFLite padding (0 = SAME, 1 = VALID) of one axis as (before, after).
fn same_or_valid(padding: u8, input: usize, output: usize, k: usize, stride: usize) -> (i64, i64) {
    if padding == 0 { same_pad(input, output, k, stride) } else { (0, 0) }
}

fn make(op: &str, inputs: Vec<String>, output: String, attrs: Vec<(&str, Attr)>) -> Node {
    Node { op: op.into(), inputs, outputs: vec![output], attrs: attrs.into_iter().map(|(k, v)| (k.to_string(), v)).collect() }
}

/// `op` writing tensor `out`, through a ReLU when the model fuses one (TFLite activation 1); other
/// fused activations are refused. `node` adds a node writing `out`.
fn activation(
    act: u8,
    out: i32,
    node: &mut impl FnMut(&str, Vec<String>, Vec<(&str, Attr)>),
    inputs: Vec<String>,
    attrs: Vec<(&str, Attr)>,
    op: &str,
) -> Result<()> {
    match act {
        0 => {
            node(op, inputs, attrs);
            Ok(())
        }
        1 => Err(TfliteError::Unsupported(format!("a ReLU fused into {op} (tensor {out})"))),
        a => Err(TfliteError::Unsupported(format!("fused activation {a}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_floats_read_as_floats() {
        assert_eq!(f16_to_f32(0x3c00), 1.0);
        assert_eq!(f16_to_f32(0xc000), -2.0);
        assert_eq!(f16_to_f32(0x3555), 0.333_251_95);
        assert!(f16_to_f32(0x0001) > 0.0 && f16_to_f32(0x0001) < 1e-7, "subnormal");
        assert!(f16_to_f32(0x7e00).is_nan());
    }

    #[test]
    fn same_padding_puts_the_odd_pixel_after() {
        assert_eq!(same_pad(192, 96, 3, 2), (0, 1));
        assert_eq!(same_pad(96, 96, 3, 1), (1, 1));
        assert_eq!(same_pad(6, 1, 3, 3), (0, 0));
    }

    #[test]
    fn hostile_bytes_are_errors_not_panics() {
        assert!(load(b"").is_err());
        assert!(load(b"\x08\0\0\0TFL3").is_err());
        let mut b = vec![0u8; 64];
        b[4..8].copy_from_slice(b"TFL3");
        for root in [0u32, 8, 60, 63, 1000, u32::MAX] {
            b[0..4].copy_from_slice(&root.to_le_bytes());
            for fill in [0u8, 0xff, 0x7f, 4] {
                for v in b.iter_mut().skip(8) {
                    *v = fill;
                }
                assert!(load(&b).is_err());
            }
        }
        // pseudo-random bytes behind a valid header
        let mut x = 0x1234_5678u32;
        for _ in 0..200 {
            let mut b: Vec<u8> = (0..512)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 17;
                    x ^= x << 5;
                    x as u8
                })
                .collect();
            b[4..8].copy_from_slice(b"TFL3");
            b[0..4].copy_from_slice(&(x % 500).to_le_bytes());
            let _ = load(&b);
        }
    }
}
