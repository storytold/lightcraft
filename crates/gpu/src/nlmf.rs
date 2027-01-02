//! The nonlocal matching-and-filtering raw denoiser (`lightcraft_denoise::nlmf`) on the graphics card.
//!
//! The same network as the processor runs, from the same weights, as a list of compute steps planned once for a tile
//! size: the dense convolutions use the denoise networks' tiled matrix-product kernel (`wgsl/nn_conv.wgsl`; a 2 × 2,
//! stride-2 convolution becomes space-to-depth and a 1 × 1 one), and five small kernels do the rest
//! (`wgsl/nlmf_*.wgsl`: the depthwise convolutions with their shrinkage gate, the neighbour gather, the grouped
//! transforms, the residual sums, space-to-depth). Tensors are NHWC with their channels padded to a multiple of four.
//!
//! It uses the denoise device of [`crate::nn`] (its own context, the same switches, crash sentinel and
//! give-up-on-error rules), and every failure is an `Err`: the caller then runs the tile on the processor.

use std::time::Duration;

use bytemuck::{Pod, Zeroable};
use lightcraft_denoise::nlmf::{Conv, ConvNext, Depthwise, Forward, Net, Nonlocal, Up};
use lightcraft_denoise::run::Error;
use wgpu::util::DeviceExt;

use crate::nn::{
    CLOSING, ConvParams, Dev, TIMEOUT, Workspaces, blocks, broken_reason, conv_bgl, conv_source, dev, entry, mark_broken, pipeline, round_up, storage,
};

/// Tiles that can be on the card at once (each has buffers of its own).
const WORKSPACES: usize = 2;
/// Workgroups across one dispatch row of the element kernels (they index `(y · ROW + x) · 256 + thread`).
const ROW: usize = 8192;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct DwParams {
    h: u32,
    w: u32,
    c4: u32,
    k: u32,
    act: u32,
    gated: u32,
    total: u32,
    zero: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GatherParams {
    h: u32,
    w: u32,
    c4: u32,
    nh: u32,
    nw: u32,
    offc: u32,
    total: u32,
    zero: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Quad {
    a: u32,
    b: u32,
    c: u32,
    d: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Kernel {
    Conv(u32, u32, u32),
    Dw,
    Gather,
    Grouped,
    Add,
    S2d,
}

impl Kernel {
    /// Storage bindings after the uniform: all read-only except the last, the output.
    fn storages(self) -> u32 {
        match self {
            Kernel::Conv(..) => 5,
            Kernel::Dw => 4,
            Kernel::Gather | Kernel::Grouped | Kernel::Add => 3,
            Kernel::S2d => 2,
        }
    }
}

/// What a binding is: a tensor of the tile, a weight buffer, or nothing (an unused input).
#[derive(Clone, Copy, Debug)]
enum Bind {
    Tensor(usize),
    Weight(usize),
    None,
}

struct Step {
    kernel: Kernel,
    groups: [u32; 3],
    params: Vec<u8>,
    binds: Vec<Bind>,
}

/// A tensor of the tile: its side and its (padded) channels.
#[derive(Clone, Copy, Debug)]
struct Shape {
    c: usize,
    side: usize,
}

/// A dense 1 × 1 or odd-sized, stride-1 convolution, with `w` as `[(tap · cin + ci)][cout]`; with `up`, a 2 × 2,
/// stride-2 transposed one with `w` as `[ci][(ky · 2 + kx) · cout + co]`.
struct Dense<'a> {
    cin: usize,
    cout: usize,
    k: usize,
    w: &'a [f32],
    bias: Option<&'a [f32]>,
    act: Act,
    up: bool,
}

/// Turns the network into steps, for one tile size.
struct Plan {
    shapes: Vec<Shape>,
    steps: Vec<Step>,
    weights: Vec<Vec<f32>>,
}

/// Groups for `total` threads of an element kernel.
fn spread(total: usize) -> [u32; 3] {
    let groups = total.div_ceil(256).max(1);
    [groups.min(ROW) as u32, groups.div_ceil(ROW) as u32, 1]
}

/// Leaky slope of the offset networks, and how a dense convolution ends.
#[derive(Clone, Copy, PartialEq)]
enum Act {
    None,
    Relu,
    Leaky,
}

impl Plan {
    fn tensor(&mut self, c: usize, side: usize) -> usize {
        self.shapes.push(Shape { c: round_up(c, 4), side });
        self.shapes.len() - 1
    }

    fn shape(&self, t: usize) -> Result<Shape, String> {
        self.shapes.get(t).copied().ok_or_else(|| format!("tensor {t} does not exist"))
    }

    fn weight(&mut self, w: Vec<f32>) -> usize {
        self.weights.push(w);
        self.weights.len() - 1
    }

    /// A dense convolution through `nn_conv`.
    fn dense(&mut self, x: usize, d: Dense<'_>) -> Result<usize, String> {
        let Dense { cin, cout, k, w, bias, act, up: mode_up } = d;
        let s = self.shape(x)?;
        if s.c != cin || !cin.is_multiple_of(4) {
            return Err(format!("a convolution of {cin} channels got {}", s.c));
        }
        // columns: output channels, padded to 4 (the kernel stores four at a time); an up-convolution has 4 · cout
        let (n, side) = if mode_up { (4 * cout, 2 * s.side) } else { (round_up(cout, 4), s.side) };
        if mode_up && !cout.is_multiple_of(4) {
            return Err("an up-convolution to a channel count that is not a multiple of 4".into());
        }
        let (bm, bn, bk) = blocks(n, cin);
        let npad = round_up(n, bn as usize);
        let taps = k * k;
        let cols = if mode_up { 4 * cout } else { cout };
        let mut weight = vec![0f32; taps * cin * npad];
        for (row, src) in w.chunks_exact(cols).enumerate().take(taps * cin) {
            if let Some(dst) = weight.get_mut(row * npad..row * npad + cols) {
                dst.copy_from_slice(src);
            }
        }
        let mut b = vec![0f32; npad];
        if let Some(bias) = bias {
            for (d, v) in b.iter_mut().zip(bias) {
                *d = *v;
            }
        }
        let params = ConvParams {
            h: s.side as u32,
            w: s.side as u32,
            c0: cin as u32,
            c1: 0,
            n: n as u32,
            npad: npad as u32,
            k: k as u32,
            mode: u32::from(mode_up),
            cout: if mode_up { cout as u32 } else { n as u32 },
            leaky: u32::from(act != Act::None),
            alpha: if act == Act::Leaky { 0.1 } else { 0.0 },
            zero: 0,
            m_block: 0,
            _pad0: 0,
            _pad1: 0,
            _pad2: 0,
        };
        let (wi, bi) = (self.weight(weight), self.weight(b));
        let out = self.tensor(if mode_up { cout } else { n }, side);
        let m = s.side * s.side;
        self.steps.push(Step {
            kernel: Kernel::Conv(bm, bn, bk),
            groups: [m.div_ceil(bm as usize) as u32, (npad as u32) / bn, 1],
            params: bytemuck::bytes_of(&params).to_vec(),
            binds: vec![Bind::Tensor(x), Bind::None, Bind::Weight(wi), Bind::Weight(bi), Bind::Tensor(out)],
        });
        Ok(out)
    }

    fn conv(&mut self, x: usize, c: &Conv, act: Act) -> Result<usize, String> {
        if c.groups != 1 {
            return Err("a grouped convolution where a dense one belongs".into());
        }
        match (c.k, c.stride) {
            (k, 1) if k % 2 == 1 => self.dense(x, Dense { cin: c.cin, cout: c.cout, k, w: &c.w, bias: c.bias.as_deref(), act, up: false }),
            // 2 × 2, stride 2: the four input pixels side by side, then 1 × 1 (the weights are already in that order)
            (2, 2) => {
                let s = self.shape(x)?;
                if !s.side.is_multiple_of(2) || !s.c.is_multiple_of(4) {
                    return Err("a down-convolution over an odd side".into());
                }
                let out = self.tensor(4 * s.c, s.side / 2);
                let total = (s.side / 2) * (s.side / 2) * s.c;
                let p = Quad { a: (s.side / 2) as u32, b: (s.side / 2) as u32, c: (s.c / 4) as u32, d: total as u32 };
                self.steps.push(Step {
                    kernel: Kernel::S2d,
                    groups: spread(total),
                    params: bytemuck::bytes_of(&p).to_vec(),
                    binds: vec![Bind::Tensor(x), Bind::Tensor(out)],
                });
                self.dense(out, Dense { cin: 4 * c.cin, cout: c.cout, k: 1, w: &c.w, bias: c.bias.as_deref(), act, up: false })
            }
            (k, s) => Err(format!("a {k} × {k} convolution with stride {s}")),
        }
    }

    fn up(&mut self, x: usize, u: &Up) -> Result<usize, String> {
        self.dense(x, Dense { cin: u.cin, cout: u.cout, k: 1, w: &u.w, bias: None, act: Act::None, up: true })
    }

    /// A depthwise convolution, then a ReLU, or the gate `gate · sigmoid(v)`.
    fn depthwise(&mut self, x: usize, d: &Depthwise, relu: bool, gate: Option<usize>) -> Result<usize, String> {
        let s = self.shape(x)?;
        if s.c != d.c || !d.c.is_multiple_of(4) {
            return Err("a depthwise convolution over the wrong channels".into());
        }
        let taps = d.k * d.k;
        // tap-major, so a thread reads four channels' weights at once
        let mut w = vec![0f32; taps * d.c];
        for ch in 0..d.c {
            for t in 0..taps {
                if let (Some(dst), Some(&v)) = (w.get_mut(t * d.c + ch), d.w.get(ch * taps + t)) {
                    *dst = v;
                }
            }
        }
        let wi = self.weight(w);
        let out = self.tensor(d.c, s.side);
        let total = s.side * s.side * d.c / 4;
        let p = DwParams {
            h: s.side as u32,
            w: s.side as u32,
            c4: (d.c / 4) as u32,
            k: d.k as u32,
            act: u32::from(relu),
            gated: u32::from(gate.is_some()),
            total: total as u32,
            zero: 0,
        };
        self.steps.push(Step {
            kernel: Kernel::Dw,
            groups: spread(total),
            params: bytemuck::bytes_of(&p).to_vec(),
            binds: vec![Bind::Tensor(x), Bind::Weight(wi), gate.map_or(Bind::None, Bind::Tensor), Bind::Tensor(out)],
        });
        Ok(out)
    }

    fn add(&mut self, a: usize, b: usize) -> Result<usize, String> {
        let (sa, sb) = (self.shape(a)?, self.shape(b)?);
        if sa.c != sb.c || sa.side != sb.side {
            return Err("adding tensors of different shapes".into());
        }
        let out = self.tensor(sa.c, sa.side);
        let total = sa.side * sa.side * sa.c / 4;
        let p = Quad { a: total as u32, b: 0, c: 0, d: 0 };
        self.steps.push(Step {
            kernel: Kernel::Add,
            groups: spread(total),
            params: bytemuck::bytes_of(&p).to_vec(),
            binds: vec![Bind::Tensor(a), Bind::Tensor(b), Bind::Tensor(out)],
        });
        Ok(out)
    }

    fn convnext(&mut self, x: usize, b: &ConvNext) -> Result<usize, String> {
        let d = self.depthwise(x, &b.dw, false, None)?;
        let h = self.conv(d, &b.fc1, Act::Relu)?;
        let y = self.conv(h, &b.fc2, Act::None)?;
        self.add(y, x)
    }

    fn nonlocal(&mut self, x: usize, b: &Nonlocal) -> Result<usize, String> {
        let x = self.convnext(x, &b.encoder)?;
        let last = b.offsets.len().saturating_sub(1);
        let mut off = x;
        for (i, c) in b.offsets.iter().enumerate() {
            // the last layer's bound (MAX_SEARCH · tanh) is applied by the gather
            off = self.conv(off, c, if i < last { Act::Leaky } else { Act::None })?;
        }
        let (s, so) = (self.shape(x)?, self.shape(off)?);
        let k = b.nh * b.nw;
        if so.c < 2 * k || s.c != b.c {
            return Err("the offsets do not fit the neighbourhood".into());
        }
        let stack = self.tensor(b.c * k, s.side);
        let total = s.side * s.side * k * (b.c / 4);
        let p = GatherParams {
            h: s.side as u32,
            w: s.side as u32,
            c4: (b.c / 4) as u32,
            nh: b.nh as u32,
            nw: b.nw as u32,
            offc: so.c as u32,
            total: total as u32,
            zero: 0,
        };
        self.steps.push(Step {
            kernel: Kernel::Gather,
            groups: spread(total),
            params: bytemuck::bytes_of(&p).to_vec(),
            binds: vec![Bind::Tensor(x), Bind::Tensor(off), Bind::Tensor(stack)],
        });
        // the per-channel transform of the stack
        let ck = b.c * k;
        if b.dct.groups != b.c || b.dct.cin != ck || b.dct.cout != ck {
            return Err("the transform is not one per channel".into());
        }
        let wi = self.weight(b.dct.w.clone());
        let dct = self.tensor(ck, s.side);
        let total = s.side * s.side * ck;
        let p = Quad { a: (s.side * s.side) as u32, b: b.c as u32, c: k as u32, d: total as u32 };
        self.steps.push(Step {
            kernel: Kernel::Grouped,
            groups: spread(total),
            params: bytemuck::bytes_of(&p).to_vec(),
            binds: vec![Bind::Tensor(stack), Bind::Weight(wi), Bind::Tensor(dct)],
        });
        // the shrinkage: 1 × 1 and depthwise three times, ReLU after the first two, the sigmoid gate after the last
        let mut w = stack;
        for (i, (c, d)) in b.wiener.iter().enumerate() {
            let m = self.conv(w, c, Act::None)?;
            w = self.depthwise(m, d, i < 2, (i == 2).then_some(dct))?;
        }
        let y = self.conv(w, &b.aggregate, Act::None)?;
        self.convnext(y, &b.decoder)
    }

    fn build(net: &Net, tile: usize) -> Result<(Plan, usize, usize), String> {
        if tile == 0 || !tile.is_multiple_of(4) || tile > 1024 {
            return Err("the tile side must be a multiple of 4 up to 1024".into());
        }
        let mut p = Plan { shapes: Vec::new(), steps: Vec::new(), weights: Vec::new() };
        let input = p.tensor(8, tile);
        let f0 = p.conv(input, &net.head, Act::None)?;
        let a = p.nonlocal(f0, &net.down1.0)?;
        let f1 = p.conv(a, &net.down1.1, Act::None)?;
        let a = p.nonlocal(f1, &net.down2.0)?;
        let f2 = p.conv(a, &net.down2.1, Act::None)?;
        let a = p.nonlocal(f2, &net.body)?;
        let f2 = p.add(a, f2)?;
        let u = p.up(f2, &net.up2.0)?;
        let a = p.nonlocal(u, &net.up2.1)?;
        let f1 = p.add(a, f1)?;
        let u = p.up(f1, &net.up1.0)?;
        let a = p.nonlocal(u, &net.up1.1)?;
        let f0 = p.add(a, f0)?;
        let out = p.conv(f0, &net.tail, Act::None)?;
        if p.shape(out)?.c != 4 {
            return Err("the network does not end in four planes".into());
        }
        Ok((p, input, out))
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// buffers: every tensor gets one of a few reused buffers, by when it is last read

/// The buffer of each tensor, and the size of each buffer (bytes).
fn assign(plan: &Plan, input: usize, output: usize) -> (Vec<usize>, Vec<u64>) {
    let n = plan.shapes.len();
    let mut last = vec![0usize; n];
    for (i, s) in plan.steps.iter().enumerate() {
        for b in &s.binds {
            if let Bind::Tensor(t) = b
                && let Some(l) = last.get_mut(*t)
            {
                *l = i;
            }
        }
    }
    let bytes = |t: usize| plan.shapes.get(t).map_or(16, |s| (s.c * s.side * s.side * 4) as u64);
    let mut buffer = vec![usize::MAX; n];
    let mut sizes: Vec<u64> = Vec::new();
    let mut free: Vec<usize> = Vec::new();
    // the input and the output keep buffers of their own (written before and read after the steps)
    for t in [input, output] {
        sizes.push(bytes(t));
        if let Some(b) = buffer.get_mut(t) {
            *b = sizes.len() - 1;
        }
    }
    for (i, s) in plan.steps.iter().enumerate() {
        if let Some(Bind::Tensor(out)) = s.binds.last()
            && buffer.get(*out) == Some(&usize::MAX)
        {
            let want = bytes(*out);
            let fits =
                free.iter().enumerate().filter(|&(_, &b)| sizes.get(b).copied().unwrap_or(0) >= want).min_by_key(|&(_, &b)| sizes.get(b).copied());
            let pick = fits.map(|(j, _)| j).or_else(|| free.iter().enumerate().max_by_key(|&(_, &b)| sizes.get(b).copied()).map(|(j, _)| j));
            let b = match pick {
                Some(j) => {
                    let b = free.swap_remove(j);
                    if let Some(sz) = sizes.get_mut(b) {
                        *sz = (*sz).max(want);
                    }
                    b
                }
                None => {
                    sizes.push(want);
                    sizes.len() - 1
                }
            };
            if let Some(slot) = buffer.get_mut(*out) {
                *slot = b;
            }
        }
        // buffers whose tensors were last read here are free for the next step's result
        for bind in &s.binds {
            if let Bind::Tensor(t) = bind
                && last.get(*t) == Some(&i)
                && *t != input
                && *t != output
                && let Some(&b) = buffer.get(*t)
                && b != usize::MAX
                && !free.contains(&b)
            {
                free.push(b);
            }
        }
    }
    (buffer, sizes)
}

// ---------------------------------------------------------------------------------------------------------------------
// the GPU objects

struct Kernels {
    conv: std::collections::HashMap<(u32, u32, u32), wgpu::ComputePipeline>,
    other: std::collections::HashMap<Kernel, wgpu::ComputePipeline>,
    layouts: std::collections::HashMap<u32, wgpu::BindGroupLayout>,
}

fn layout(d: &Dev, storages: u32) -> wgpu::BindGroupLayout {
    use wgpu::BufferBindingType::{Storage, Uniform};
    let mut entries = vec![entry(0, Uniform)];
    for i in 1..=storages {
        entries.push(entry(i, Storage { read_only: i < storages }));
    }
    d.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: None, entries: &entries })
}

fn source(k: Kernel) -> &'static str {
    match k {
        Kernel::Dw => include_str!("wgsl/nlmf_dw.wgsl"),
        Kernel::Gather => include_str!("wgsl/nlmf_gather.wgsl"),
        Kernel::Grouped => include_str!("wgsl/nlmf_grouped.wgsl"),
        Kernel::Add => include_str!("wgsl/nlmf_add.wgsl"),
        Kernel::S2d => include_str!("wgsl/nlmf_s2d.wgsl"),
        Kernel::Conv(..) => "",
    }
}

fn kernels(d: &Dev, plan: &Plan) -> Kernels {
    let mut layouts = std::collections::HashMap::new();
    layouts.insert(5, conv_bgl(d));
    let (mut conv, mut other) = (std::collections::HashMap::new(), std::collections::HashMap::new());
    for s in &plan.steps {
        let n = s.kernel.storages();
        let l = layouts.entry(n).or_insert_with(|| layout(d, n));
        match s.kernel {
            Kernel::Conv(bm, bn, bk) => {
                conv.entry((bm, bn, bk)).or_insert_with(|| pipeline(d, "nn_conv", &conv_source(bm, bn, bk), l));
            }
            k => {
                other.entry(k).or_insert_with(|| pipeline(d, "nlmf", source(k), l));
            }
        }
    }
    Kernels { conv, other, layouts }
}

struct Workspace {
    buffers: Vec<wgpu::Buffer>,
    staging: wgpu::Buffer,
    bound: Vec<wgpu::BindGroup>,
}

/// Everything a tile's workspace is made from.
struct Core {
    dev: &'static Dev,
    tile: usize,
    plan: Plan,
    kernels: Kernels,
    weights: Vec<wgpu::Buffer>,
    uniforms: Vec<wgpu::Buffer>,
    dummy: wgpu::Buffer,
    buffer_of: Vec<usize>,
    sizes: Vec<u64>,
}

/// The network on the graphics card, for tiles of one size. Shared by the threads that run tiles: each call takes a
/// free workspace.
pub struct NlmfGpu {
    core: Core,
    workspaces: Workspaces<Workspace>,
}

impl NlmfGpu {
    /// The network on the card for `tile × tile` cells, or why it cannot be (no card, a buffer larger than it allows).
    pub fn new(net: &Net, tile: usize) -> Result<NlmfGpu, String> {
        let _work = crate::exit::enter().ok_or(CLOSING)?;
        let d = dev()?;
        let (mut plan, input, output) = Plan::build(net, tile)?;
        let (buffer_of, sizes) = assign(&plan, input, output);
        let max = d.limits.max_storage_buffer_binding_size.min(d.limits.max_buffer_size);
        if sizes.iter().any(|&b| b > max) || plan.weights.iter().any(|w| (w.len() * 4) as u64 > max) {
            return Err(format!("{}: a buffer of the network is larger than this card allows", d.info.name));
        }
        let scope = [
            d.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory),
            d.device.push_error_scope(wgpu::ErrorFilter::Validation),
            d.device.push_error_scope(wgpu::ErrorFilter::Internal),
        ];
        let kernels = crate::backend::with_marker("denoise kernel compilation", || kernels(d, &plan));
        let make = |v: &[u8], usage| d.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("nlmf"), contents: v, usage });
        let weights: Vec<wgpu::Buffer> = plan
            .weights
            .iter()
            .map(|w| make(bytemuck::cast_slice(if w.is_empty() { &[0f32; 4][..] } else { w }), wgpu::BufferUsages::STORAGE))
            .collect();
        let uniforms: Vec<wgpu::Buffer> = plan.steps.iter().map(|s| make(&s.params, wgpu::BufferUsages::UNIFORM)).collect();
        // the card has the weights now: the arranged copies are not kept in main memory
        plan.weights = Vec::new();
        let dummy = storage(d, "dummy", 16, wgpu::BufferUsages::empty());
        let core = Core { dev: d, tile, plan, kernels, weights, uniforms, dummy, buffer_of, sizes };
        let first = core.workspace();
        let gpu = NlmfGpu { core, workspaces: Workspaces::new(first, WORKSPACES) };
        let [oom, validation, internal] = scope;
        let errors = [pollster::block_on(internal.pop()), pollster::block_on(validation.pop()), pollster::block_on(oom.pop())];
        if let Some(e) = errors.into_iter().flatten().next() {
            return Err(format!("{}: the denoise kernels could not be set up ({e})", d.info.name));
        }
        Ok(gpu)
    }

    /// The adapter it runs on.
    pub fn adapter(&self) -> String {
        format!("{} ({:?})", self.core.dev.info.name, self.core.dev.info.backend)
    }

    /// Card memory one tile in flight uses (bytes), without the weights.
    pub fn bytes_per_tile(&self) -> u64 {
        self.core.sizes.iter().sum()
    }
}

impl Core {
    fn workspace(&self) -> Workspace {
        let d = self.dev;
        let buffers: Vec<wgpu::Buffer> = self
            .sizes
            .iter()
            .enumerate()
            .map(|(i, &b)| {
                let extra = if i == 0 {
                    wgpu::BufferUsages::COPY_DST
                } else if i == 1 {
                    wgpu::BufferUsages::COPY_SRC
                } else {
                    wgpu::BufferUsages::empty()
                };
                storage(d, "nlmf tensor", b, extra)
            })
            .collect();
        let out_bytes = self.sizes.get(1).copied().unwrap_or(16);
        let staging = d.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("nlmf readback"),
            size: out_bytes,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut bound = Vec::new();
        for (i, s) in self.plan.steps.iter().enumerate() {
            let buf = |b: &Bind| -> &wgpu::Buffer {
                match b {
                    Bind::Tensor(t) => self.buffer_of.get(*t).and_then(|&k| buffers.get(k)).unwrap_or(&self.dummy),
                    Bind::Weight(w) => self.weights.get(*w).unwrap_or(&self.dummy),
                    Bind::None => &self.dummy,
                }
            };
            let mut entries = vec![wgpu::BindGroupEntry { binding: 0, resource: self.uniforms.get(i).unwrap_or(&self.dummy).as_entire_binding() }];
            for (j, b) in s.binds.iter().enumerate() {
                entries.push(wgpu::BindGroupEntry { binding: j as u32 + 1, resource: buf(b).as_entire_binding() });
            }
            let layout = self.kernels.layouts.get(&s.kernel.storages());
            if let Some(layout) = layout {
                bound.push(d.device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout, entries: &entries }));
            }
        }
        Workspace { buffers, staging, bound }
    }

    fn execute(&self, w: &Workspace, x: &[f32]) -> Result<Vec<f32>, Error> {
        let d = self.dev;
        let pipe = |k: Kernel| match k {
            Kernel::Conv(a, b, c) => self.kernels.conv.get(&(a, b, c)),
            other => self.kernels.other.get(&other),
        };
        let (Some(input), Some(output)) = (w.buffers.first(), w.buffers.get(1)) else { return Err(Error::Runtime("missing buffers".into())) };
        if w.bound.len() != self.plan.steps.len() {
            return Err(Error::Runtime("a step is not bound".into()));
        }
        let scopes = [
            d.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory),
            d.device.push_error_scope(wgpu::ErrorFilter::Validation),
            d.device.push_error_scope(wgpu::ErrorFilter::Internal),
        ];
        d.queue.write_buffer(input, 0, bytemuck::cast_slice(x));
        let mut enc = d.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("nlmf tile"), timestamp_writes: None });
            for (s, bg) in self.plan.steps.iter().zip(&w.bound) {
                let Some(p) = pipe(s.kernel) else { return Err(Error::Runtime("a kernel is missing".into())) };
                pass.set_pipeline(p);
                pass.set_bind_group(0, bg, &[]);
                pass.dispatch_workgroups(s.groups[0], s.groups[1], s.groups[2]);
            }
        }
        let bytes = (4 * self.tile * self.tile * 4) as u64;
        enc.copy_buffer_to_buffer(output, 0, &w.staging, 0, bytes);
        let submitted = d.queue.submit([enc.finish()]);
        let slice = w.staging.slice(..bytes);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        // this tile's work only: another tile may be on the card at the same time
        let waited = d.device.poll(wgpu::PollType::Wait { submission_index: Some(submitted), timeout: Some(TIMEOUT) });
        let [oom, validation, internal] = scopes;
        let [internal, validation, oom] = [pollster::block_on(internal.pop()), pollster::block_on(validation.pop()), pollster::block_on(oom.pop())];
        if let Some(e) = oom {
            return Err(Error::Runtime(format!("the GPU ran out of memory: {e}")));
        }
        if let Some(e) = internal.or(validation) {
            mark_broken(&format!("device error: {e}"));
            return Err(Error::Runtime(format!("the GPU reported an error: {e}")));
        }
        if let Err(e) = waited {
            mark_broken(&format!("the GPU did not finish a tile: {e}"));
            return Err(Error::Runtime(format!("the GPU did not finish: {e}")));
        }
        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(Error::Runtime(format!("reading the result back failed: {e}"))),
            Err(e) => return Err(Error::Runtime(format!("reading the result back failed: {e}"))),
        }
        let out = {
            let data = slice.get_mapped_range().map_err(|e| Error::Runtime(format!("reading the result back failed: {e:?}")))?;
            data.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect::<Vec<f32>>()
        };
        w.staging.unmap();
        Ok(out)
    }
}

impl Forward for NlmfGpu {
    fn forward(&self, x: &[f32], t: usize) -> Result<Vec<f32>, Error> {
        if let Some(why) = broken_reason() {
            return Err(Error::Runtime(format!("the GPU is not used any more: {why}")));
        }
        if t != self.core.tile || x.len() != 8 * t * t {
            return Err(Error::Input("the tile is not the size the card was set up for".into()));
        }
        let Some(_work) = crate::exit::enter() else { return Err(Error::Runtime(CLOSING.into())) };
        let w = self.workspaces.take(|| {
            if let Some(why) = broken_reason() {
                return Err(Error::Runtime(format!("the GPU is not used any more: {why}")));
            }
            // a workspace that does not fit is an error for this tile (it runs on the processor), not a broken device
            let d = self.core.dev;
            let scopes = [d.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory), d.device.push_error_scope(wgpu::ErrorFilter::Validation)];
            let w = self.core.workspace();
            let [oom, validation] = scopes;
            let (validation, oom) = (pollster::block_on(validation.pop()), pollster::block_on(oom.pop()));
            if let Some(e) = oom.or(validation) {
                return Err(Error::Runtime(format!("the GPU could not make room for another tile: {e}")));
            }
            Ok(w)
        })?;
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.core.execute(&w, x))) {
            Ok(Ok(out)) => {
                self.workspaces.give(w);
                Ok(out)
            }
            Ok(Err(e)) => {
                drop(w);
                self.workspaces.forget();
                Err(e)
            }
            Err(_) => {
                mark_broken("a denoise tile panicked");
                drop(w);
                self.workspaces.forget();
                Err(Error::Runtime("the GPU runner gave up".into()))
            }
        }
    }
}

#[cfg(test)]
mod tests;
