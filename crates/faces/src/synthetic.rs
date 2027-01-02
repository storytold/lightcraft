//! A minimal, valid ONNX model made in memory: for tests, and later for the install self-check. It is not a
//! working network (it has no layers), only a graph with the right inputs, outputs and a weight blob.

pub(crate) fn varint(mut v: u64, out: &mut Vec<u8>) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

pub fn len_field(n: u64, body: &[u8], out: &mut Vec<u8>) {
    varint(n << 3 | 2, out);
    varint(body.len() as u64, out);
    out.extend_from_slice(body);
}

pub(crate) fn varint_field(n: u64, v: u64, out: &mut Vec<u8>) {
    varint(n << 3, out);
    varint(v, out);
}

/// A graph input or output: `Ok(n)` is a fixed dimension, `Err(name)` a named (dynamic) one.
pub fn value_info_bytes(name: &str, elem: u64, dims: &[std::result::Result<u64, &str>]) -> Vec<u8> {
    let mut shape = Vec::new();
    for d in dims {
        let mut dim = Vec::new();
        match d {
            Ok(v) => varint_field(1, *v, &mut dim),
            Err(p) => len_field(2, p.as_bytes(), &mut dim),
        }
        len_field(1, &dim, &mut shape);
    }
    let mut tensor = Vec::new();
    varint_field(1, elem, &mut tensor);
    len_field(2, &shape, &mut tensor);
    let mut ty = Vec::new();
    len_field(1, &tensor, &mut ty);
    let mut vi = Vec::new();
    len_field(1, name.as_bytes(), &mut vi);
    len_field(2, &ty, &mut vi);
    vi
}

/// A small valid model shaped like a face embedder: float input `data` `[N, 3, 112, 112]`, an old-style
/// weight also listed as an input, a weight with bulk data, float output `emb` `[N, output_dim]`, opset 17.
pub fn embedder_model(output_dim: u64) -> Vec<u8> {
    let mut graph = Vec::new();
    len_field(11, &value_info_bytes("data", 1, &[Err("N"), Ok(3), Ok(112), Ok(112)]), &mut graph);
    len_field(11, &value_info_bytes("w", 1, &[Ok(4)]), &mut graph);
    let mut tensor = Vec::new();
    varint_field(1, 4, &mut tensor);
    len_field(8, b"w", &mut tensor);
    len_field(9, &[7u8; 5000], &mut tensor);
    len_field(5, &tensor, &mut graph);
    len_field(12, &value_info_bytes("emb", 1, &[Err("N"), Ok(output_dim)]), &mut graph);
    let mut ops = Vec::new();
    len_field(1, b"", &mut ops);
    varint_field(2, 17, &mut ops);
    let mut model = Vec::new();
    varint_field(1, 8, &mut model);
    len_field(2, b"pytorch", &mut model);
    len_field(7, &graph, &mut model);
    len_field(8, &ops, &mut model);
    model
}

/// A node attribute for [`node_bytes`].
enum Attribute<'a> {
    Int(i64),
    Ints(&'a [i64]),
    Float(f32),
}

fn node_bytes(op: &str, inputs: &[&str], output: &str, attrs: &[(&str, Attribute)]) -> Vec<u8> {
    let mut n = Vec::new();
    for i in inputs {
        len_field(1, i.as_bytes(), &mut n);
    }
    len_field(2, output.as_bytes(), &mut n);
    len_field(4, op.as_bytes(), &mut n);
    for (name, value) in attrs {
        let mut a = Vec::new();
        len_field(1, name.as_bytes(), &mut a);
        match value {
            Attribute::Float(v) => {
                varint(2 << 3 | 5, &mut a);
                a.extend_from_slice(&v.to_le_bytes());
                varint_field(20, 1, &mut a);
            }
            Attribute::Int(v) => {
                varint_field(3, *v as u64, &mut a);
                varint_field(20, 2, &mut a); // INT
            }
            Attribute::Ints(values) => {
                for v in *values {
                    varint_field(8, *v as u64, &mut a);
                }
                varint_field(20, 7, &mut a); // INTS
            }
        }
        len_field(5, &a, &mut n);
    }
    n
}

/// A one-dimensional INT64 initializer (a Reshape's target shape).
fn int_tensor_bytes(name: &str, values: &[i64]) -> Vec<u8> {
    let mut t = Vec::new();
    varint_field(1, values.len() as u64, &mut t);
    varint_field(2, 7, &mut t); // INT64
    len_field(8, name.as_bytes(), &mut t);
    let raw: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
    len_field(9, &raw, &mut t);
    t
}

fn float_tensor_bytes(name: &str, dims: &[u64], values: &[f32]) -> Vec<u8> {
    let mut t = Vec::new();
    for d in dims {
        varint_field(1, *d, &mut t);
    }
    varint_field(2, 1, &mut t); // FLOAT
    len_field(8, name.as_bytes(), &mut t);
    let raw: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
    len_field(9, &raw, &mut t);
    t
}

/// A tiny working network shaped like a face embedder, for tests of the runtime: input `data`
/// `[1, 3, 112, 112]`, a 1 × 1 convolution to `dim` channels, global average pooling and flattening to
/// `[1, dim]`. Its output depends on the picture's per-channel brightness, which is all the tests need.
pub fn tiny_embedder_model(dim: u64) -> Vec<u8> {
    let mut graph = Vec::new();
    len_field(1, &node_bytes("Conv", &["data", "w", "b"], "c", &[("kernel_shape", Attribute::Ints(&[1, 1]))]), &mut graph);
    len_field(1, &node_bytes("GlobalAveragePool", &["c"], "p", &[]), &mut graph);
    len_field(1, &node_bytes("Flatten", &["p"], "emb", &[("axis", Attribute::Int(1))]), &mut graph);
    let w: Vec<f32> = (0..dim * 3).map(|i| ((i * 37 % 19) as f32 - 9.0) / 20.0).collect();
    let b: Vec<f32> = (0..dim).map(|i| (i % 5) as f32 / 10.0 - 0.2).collect();
    len_field(5, &float_tensor_bytes("w", &[dim, 3, 1, 1], &w), &mut graph);
    len_field(5, &float_tensor_bytes("b", &[dim], &b), &mut graph);
    len_field(11, &value_info_bytes("data", 1, &[Ok(1), Ok(3), Ok(112), Ok(112)]), &mut graph);
    len_field(12, &value_info_bytes("emb", 1, &[Ok(1), Ok(dim)]), &mut graph);
    let mut ops = Vec::new();
    len_field(1, b"", &mut ops);
    varint_field(2, 13, &mut ops);
    let mut model = Vec::new();
    varint_field(1, 8, &mut model);
    len_field(7, &graph, &mut model);
    len_field(8, &ops, &mut model);
    model
}

/// A deterministic small recognition graph using all SFace/AuraFace operators (no downloaded weights).
/// Intended for runtime regression and independent reference comparisons.
pub fn recognition_model(mut seed: u32) -> Vec<u8> {
    let mut random = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        ((seed >> 16) as f32 / 65535.0 - 0.5) * 0.2
    };
    let mut g = Vec::new();
    for (op, inputs, out, attrs) in [
        ("Sub", vec!["data", "center"], "centered", vec![]),
        ("Mul", vec!["centered", "scale"], "scaled", vec![]),
        ("Conv", vec!["scaled", "conv.w", "conv.b"], "conv", vec![("pads", Attribute::Ints(&[1, 1, 1, 1])), ("strides", Attribute::Ints(&[2, 2]))]),
        ("BatchNormalization", vec!["conv", "bn.s", "bn.b", "bn.m", "bn.v"], "bn", vec![("epsilon", Attribute::Float(1e-5))]),
        ("PRelu", vec!["bn", "slope"], "act", vec![]),
        ("Add", vec!["act", "bn"], "skip", vec![]),
        ("Dropout", vec!["skip"], "drop", vec![("ratio", Attribute::Float(0.4))]),
        ("GlobalAveragePool", vec!["drop"], "pool", vec![]),
        ("Flatten", vec!["pool"], "flat", vec![]),
        ("Gemm", vec!["flat", "fc.w", "fc.b"], "emb", vec![("transB", Attribute::Int(1))]),
    ] {
        len_field(1, &node_bytes(op, &inputs, out, &attrs), &mut g);
    }
    for (name, dims, data) in [
        ("center", vec![1], vec![127.5]),
        ("scale", vec![1], vec![1.0 / 127.5]),
        ("conv.w", vec![5, 3, 3, 3], (0..135).map(|_| random()).collect()),
        ("conv.b", vec![5], (0..5).map(|_| random()).collect()),
        ("bn.s", vec![5], (0..5).map(|_| 1.0 + random()).collect()),
        ("bn.b", vec![5], (0..5).map(|_| random()).collect()),
        ("bn.m", vec![5], (0..5).map(|_| random()).collect()),
        ("bn.v", vec![5], (0..5).map(|_| 1.0 + random()).collect()),
        ("slope", vec![5, 1, 1], (0..5).map(|_| 0.2 + random()).collect()),
        ("fc.w", vec![8, 5], (0..40).map(|_| random()).collect()),
        ("fc.b", vec![8], (0..8).map(|_| random()).collect()),
    ] {
        len_field(5, &float_tensor_bytes(name, &dims, &data), &mut g);
    }
    len_field(11, &value_info_bytes("data", 1, &[Ok(1), Ok(3), Ok(112), Ok(112)]), &mut g);
    len_field(12, &value_info_bytes("emb", 1, &[Ok(1), Ok(8)]), &mut g);
    let mut ops = Vec::new();
    varint_field(2, 11, &mut ops);
    let mut model = Vec::new();
    varint_field(1, 8, &mut model);
    len_field(7, &g, &mut model);
    len_field(8, &ops, &mut model);
    model
}

#[cfg(test)]
pub(crate) fn norm_overflow_model() -> Vec<u8> {
    let mut graph = Vec::new();
    len_field(1, &node_bytes("Flatten", &["data"], "flat", &[]), &mut graph);
    len_field(1, &node_bytes("Gemm", &["flat", "w"], "emb", &[("transB", Attribute::Int(1))]), &mut graph);
    let plane = 112 * 112;
    let mut weights = vec![0.0; 3 * 3 * plane];
    for c in 0..3 {
        weights[c * 3 * plane + c * plane] = 5e37;
    }
    len_field(5, &float_tensor_bytes("w", &[3, (3 * plane) as u64], &weights), &mut graph);
    len_field(11, &value_info_bytes("data", 1, &[Ok(1), Ok(3), Ok(112), Ok(112)]), &mut graph);
    len_field(12, &value_info_bytes("emb", 1, &[Ok(1), Ok(3)]), &mut graph);
    let mut ops = Vec::new();
    varint_field(2, 11, &mut ops);
    let mut model = Vec::new();
    len_field(7, &graph, &mut model);
    len_field(8, &ops, &mut model);
    model
}

/// A tiny embedder whose output depends on where things are in the picture (one fully connected layer over every
/// pixel, `dim` numbers out), so unlike [`tiny_embedder_model`] it tells a face from its mirror image.
pub fn positional_embedder_model(dim: u64) -> Vec<u8> {
    sloped_embedder_model(dim, false)
}

/// [`positional_embedder_model`] with the slope running down the picture, not across it. Averaging a face with its
/// mirror image (what a photo scan stores) leaves that slope in, so this one tells a face from the same face lying on
/// its side.
pub fn upright_embedder_model(dim: u64) -> Vec<u8> {
    sloped_embedder_model(dim, true)
}

fn sloped_embedder_model(dim: u64, down: bool) -> Vec<u8> {
    let mut graph = Vec::new();
    len_field(1, &node_bytes("Flatten", &["data"], "flat", &[]), &mut graph);
    len_field(1, &node_bytes("Gemm", &["flat", "w"], "emb", &[("transB", Attribute::Int(1))]), &mut graph);
    let n = 3 * 112 * 112;
    // each output weighs the pixels by a different slope across (or down) the picture, so its two sides count differently
    let weights: Vec<f32> = (0..dim as usize * n)
        .map(|i| {
            let (k, p) = (i / n, i % n);
            let x = (if down { (p / 112) % 112 } else { p % 112 }) as f32 / 111.0;
            ((k as f32 + 1.0) * x - 0.4 * (k % 3) as f32) / n as f32
        })
        .collect();
    len_field(5, &float_tensor_bytes("w", &[dim, n as u64], &weights), &mut graph);
    len_field(11, &value_info_bytes("data", 1, &[Ok(1), Ok(3), Ok(112), Ok(112)]), &mut graph);
    len_field(12, &value_info_bytes("emb", 1, &[Ok(1), Ok(dim)]), &mut graph);
    let mut ops = Vec::new();
    varint_field(2, 11, &mut ops);
    let mut model = Vec::new();
    len_field(7, &graph, &mut model);
    len_field(8, &ops, &mut model);
    model
}

/// A small YuNet-shaped stand-in that reports no faces, independent of the real downloaded model. Like YuNet it is
/// fully convolutional (a zero 1 x 1 convolution per stride, then `[1, cells, components]`), so it runs at any input
/// size that is a multiple of 32.
pub fn tiny_detector_model() -> Vec<u8> {
    detector_model(false, false, None)
}

/// Like [`tiny_detector_model`], but its Reshape targets are literal (the cells of a 64 x 64 input), as in a
/// shape-fixed export: it runs at 64 x 64 and at nothing else.
pub fn fixed_shape_detector_model() -> Vec<u8> {
    detector_model(true, false, None)
}

/// A stand-in that finds a bright patch: at stride 8 the cell sampled at (8 row, 8 column) of the input scores the mean
/// of its three colour values over 255 (so 1 on white, 0 on black) and boxes a 16 x 16 input-pixel square around the
/// middle of its cell; the other strides find nothing. A white patch in a black photo is thus found where it is.
pub fn bright_patch_detector_model() -> Vec<u8> {
    detector_model(false, true, None)
}

/// A detector with a full-resolution intermediate before the stride heads, to exercise the tensor size limit.
#[cfg(test)]
pub(crate) fn wide_intermediate_detector_model(channels: u64) -> Vec<u8> {
    detector_model(false, false, Some(channels))
}

/// `fixed`: literal Reshape targets for a 64 x 64 input (else `-1` for the cell count). `patch`: the stride 8
/// outputs respond to bright pixels as described at [`bright_patch_detector_model`] (else every weight and bias is zero).
fn detector_model(fixed: bool, patch: bool, intermediate_channels: Option<u64>) -> Vec<u8> {
    let mut graph = Vec::new();
    len_field(11, &value_info_bytes("input", 1, &[Ok(1), Ok(3), Ok(64), Ok(64)]), &mut graph);
    let head_input = if let Some(channels) = intermediate_channels {
        let weights = vec![0.0; (channels * 3) as usize];
        len_field(5, &float_tensor_bytes("expand", &[channels, 3, 1, 1], &weights), &mut graph);
        len_field(5, &float_tensor_bytes("project", &[3, channels, 1, 1], &weights), &mut graph);
        len_field(1, &node_bytes("Conv", &["input", "expand"], "expanded", &[]), &mut graph);
        len_field(1, &node_bytes("Conv", &["expanded", "project"], "projected", &[]), &mut graph);
        "projected"
    } else {
        "input"
    };
    for stride in [8u64, 16, 32] {
        let cells = (64 / stride) * (64 / stride);
        for (kind, components) in [("cls", 1u64), ("obj", 1), ("bbox", 4), ("kps", 10)] {
            let name = format!("{kind}_{stride}");
            let (weight, bias) = (format!("weight_{name}"), format!("bias_{name}"));
            let (shape, conv, nhwc) = (format!("shape_{name}"), format!("conv_{name}"), format!("nhwc_{name}"));
            let responds = patch && stride == 8;
            // cls and obj: the mean of the three colour planes over 255; bbox: centre of the cell, 16 px wide and high
            let mut weights = vec![0.0; (components * 3) as usize];
            let mut biases = vec![0.0; components as usize];
            if responds && (kind == "cls" || kind == "obj") {
                weights = vec![1.0 / (3.0 * 255.0); 3];
            }
            if responds && kind == "bbox" {
                biases = vec![0.5, 0.5, 2.0f32.ln(), 2.0f32.ln()];
            }
            len_field(5, &float_tensor_bytes(&weight, &[components, 3, 1, 1], &weights), &mut graph);
            len_field(5, &float_tensor_bytes(&bias, &[components], &biases), &mut graph);
            let target = if fixed { vec![1, cells as i64, components as i64] } else { vec![1, -1, components as i64] };
            len_field(5, &int_tensor_bytes(&shape, &target), &mut graph);
            let s = stride as i64;
            let attrs = [("kernel_shape", Attribute::Ints(&[1, 1])), ("strides", Attribute::Ints(&[s, s]))];
            len_field(1, &node_bytes("Conv", &[head_input, &weight, &bias], &conv, &attrs), &mut graph);
            len_field(1, &node_bytes("Transpose", &[&conv], &nhwc, &[("perm", Attribute::Ints(&[0, 2, 3, 1]))]), &mut graph);
            len_field(1, &node_bytes("Reshape", &[&nhwc, &shape], &name, &[]), &mut graph);
            len_field(12, &value_info_bytes(&name, 1, &[Ok(1), Ok(cells), Ok(components)]), &mut graph);
        }
    }
    let mut model = Vec::new();
    varint_field(1, 8, &mut model);
    len_field(7, &graph, &mut model);
    let mut ops = Vec::new();
    varint_field(2, 13, &mut ops);
    len_field(8, &ops, &mut model);
    model
}

/// Manifest for the stand-in, for model-install and background-scan tests only.
pub fn tiny_detector_manifest() -> crate::manifest::ModelManifest {
    let bytes = tiny_detector_model();
    let mut m = crate::known::yunet();
    m.name = "Synthetic detector (tests only)".into();
    m.input.width = 64;
    m.input.height = 64;
    m.sha256 = Some(crate::hash::sha256_hex(&bytes));
    m.size_bytes = Some(bytes.len() as u64);
    m
}

/// A small network that uses every operator the interpreter runs (both kinds of convolution, batch norm, PRelu,
/// sigmoid, broadcasting add/sub/mul with values and constants, max pooling, nearest upscaling, transposes, reshape,
/// global pooling, flatten and a fully connected layer), with two outputs, for checking an accelerator's program
/// against the CPU. Its input is `[1, 4, 8, 8]`.
pub fn every_operator_graph() -> crate::graph::Graph {
    use crate::graph::{Attr, Data, Graph, Node, Weight};
    let node = |op: &str, inputs: &[&str], output: &str, attrs: &[(&str, Attr)]| Node {
        op: op.into(),
        inputs: inputs.iter().map(|s| s.to_string()).collect(),
        outputs: vec![output.into()],
        attrs: attrs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect(),
    };
    let wave = |n: usize, k: usize| -> Vec<f32> { (0..n).map(|i| (((i * k) % 23) as f32 - 11.0) * 0.04).collect() };
    let w = |dims: &[usize], v: Vec<f32>| Weight { dims: dims.to_vec(), data: Data::F32(v) };
    let weights = [
        ("w1", w(&[8, 4, 3, 3], wave(288, 7))),
        ("b1", w(&[8], wave(8, 5))),
        ("bn_s", w(&[8], (0..8).map(|i| 0.5 + i as f32 * 0.1).collect())),
        ("bn_b", w(&[8], wave(8, 3))),
        ("bn_m", w(&[8], wave(8, 11))),
        ("bn_v", w(&[8], (0..8).map(|i| 0.2 + i as f32 * 0.05).collect())),
        ("slope", w(&[8, 1, 1], (0..8).map(|i| 0.05 * i as f32).collect())),
        ("w2", w(&[8, 1, 3, 3], wave(72, 13))),
        ("scales", w(&[4], vec![1.0, 1.0, 2.0, 2.0])),
        ("half", w(&[1], vec![0.5])),
        ("per_channel", w(&[1, 8, 1, 1], wave(8, 17))),
        ("wg", w(&[5, 8], wave(40, 19))),
        ("bg", w(&[5], wave(5, 2))),
        ("flat", Weight { dims: vec![2], data: Data::I64(vec![1, -1]) }),
    ];
    let pads = |p: i64| ("pads", Attr::Ints(vec![p; 4]));
    let nodes = vec![
        node("Conv", &["x", "w1", "b1"], "c1", &[pads(1)]),
        node("BatchNormalization", &["c1", "bn_s", "bn_b", "bn_m", "bn_v"], "bn", &[]),
        node("PRelu", &["bn", "slope"], "pr", &[]),
        node("Conv", &["pr", "w2"], "c2", &[("group", Attr::Int(8)), ("strides", Attr::Ints(vec![2, 2])), pads(1)]),
        node("Sigmoid", &["c2"], "sg", &[]),
        node("Mul", &["c2", "sg"], "swish", &[]),
        node("Resize", &["swish", "", "scales"], "up", &[]),
        node("Add", &["up", "pr"], "sum", &[]),
        node("Sub", &["sum", "half"], "less", &[]),
        node("MaxPool", &["less"], "pool", &[("kernel_shape", Attr::Ints(vec![2, 2])), ("strides", Attr::Ints(vec![2, 2]))]),
        node("Relu", &["pool"], "relu", &[]),
        node("Transpose", &["relu"], "nhwc", &[("perm", Attr::Ints(vec![0, 2, 3, 1]))]),
        node("Transpose", &["nhwc"], "nchw", &[("perm", Attr::Ints(vec![0, 3, 1, 2]))]),
        node("Mul", &["nchw", "per_channel"], "scaled", &[]),
        node("Identity", &["scaled"], "same", &[]),
        node("GlobalAveragePool", &["same"], "avg", &[]),
        node("Flatten", &["avg"], "row", &[]),
        node("Reshape", &["row", "flat"], "row2", &[]),
        node("Gemm", &["row2", "wg", "bg"], "y", &[("transB", Attr::Int(1)), ("alpha", Attr::Float(0.5))]),
    ];
    Graph {
        nodes,
        weights: weights.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
        inputs: vec![("x".into(), vec![1, 4, 8, 8])],
        outputs: vec!["y".into(), "nhwc".into()],
    }
}
