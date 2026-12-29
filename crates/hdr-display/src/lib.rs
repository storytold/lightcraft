//! HDR display (LR-VIEW-HDR-DISPLAY): paints an HDR edit's loupe render into the window when its
//! surface is HDR.
//!
//! The window asks egui-wgpu for an HDR surface (`WgpuConfiguration::prefer_hdr`): `Rgba16Float` in
//! the extended linear sRGB color space (scRGB, where 1.0 is SDR white and larger values are
//! brighter). wgpu sets that up per platform (Vulkan, Metal EDR, DX12), so this crate has no
//! platform code and no `unsafe`. [`HdrDisplay`] implements ui-egui's
//! [`HdrPresenter`]: it uploads each render's HDR values as a half-float texture (the whole frame
//! and the zoomed window over it, each only when its render changes) and draws them with an
//! egui-wgpu paint callback over the image's rectangle, easing highlights above the display's
//! headroom in instead of letting the panel clip them. The UI around it stays at SDR white.
//!
//! See `docs/hdr-display.md`.
//!
//! Desktop only: on wasm32 (the web build draws with glow) the crate is empty.
#![cfg(not(target_arch = "wasm32"))]
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use std::sync::Arc;

use egui_wgpu::{CallbackResources, CallbackTrait, RenderState, ScreenDescriptor, wgpu};
use lightcraft_ui_egui::hdr_view::{HdrPixels, HdrPresenter};

const SHADER: &str = r"
@group(0) @binding(0) var tex: texture_2d<f32>;
@group(0) @binding(1) var samp: sampler;
struct Params {
    // x: the display's headroom (highest value it shows, SDR white = 1); 0 = unknown, no roll-off
    headroom: vec4<f32>,
    // the image's whole rectangle in framebuffer pixels: left, top, width, height
    rect: vec4<f32>,
};
@group(0) @binding(2) var<uniform> params: Params;

// two triangles over the viewport (egui-wgpu sets it to the callback's rectangle clamped to the
// window, so a zoomed photo's viewport is not its rectangle: texture coordinates come from the
// fragment's position in that rectangle instead)
@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, -1.0), vec2<f32>(-1.0, 1.0),
        vec2<f32>(-1.0, 1.0), vec2<f32>(1.0, -1.0), vec2<f32>(1.0, 1.0),
    );
    return vec4<f32>(corners[i], 0.0, 1.0);
}

// scRGB is linear sRGB with 1.0 at SDR white: the HDR values as they are, with the brightest
// channel eased in towards the headroom from 80 % of it (hue kept) when the headroom is known
@fragment
fn fs_main(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let uv = (pos.xy - params.rect.xy) / max(params.rect.zw, vec2<f32>(1e-6));
    let c = max(textureSample(tex, samp, uv).rgb, vec3<f32>(0.0));
    let h = params.headroom.x;
    let m = max(c.r, max(c.g, c.b));
    let knee = max(1.0, 0.8 * h);
    if (h > 1.0 && m > knee) {
        let room = h - knee;
        let mapped = knee + room * (1.0 - exp(-(m - knee) / room));
        return vec4<f32>(c * (mapped / m), 1.0);
    }
    return vec4<f32>(c, 1.0);
}
";

/// The shader's roll-off on the CPU (for tests): the brightest channel of `c` eased in towards
/// `headroom` from 80 % of it; `headroom` ≤ 1 (or not finite) leaves `c` as it is.
pub fn roll_off(c: [f32; 3], headroom: f32) -> [f32; 3] {
    let c = c.map(|v| if v.is_finite() { v.max(0.0) } else { 0.0 });
    let m = c[0].max(c[1]).max(c[2]);
    let knee = (0.8 * headroom).max(1.0);
    if !(headroom.is_finite() && headroom > 1.0 && m > knee) {
        return c;
    }
    let room = headroom - knee;
    let mapped = knee + room * (1.0 - (-(m - knee) / room).exp());
    c.map(|v| v * mapped / m)
}

/// The shader's texture coordinate (for tests) at framebuffer pixel `px` (a fragment's position:
/// pixel centres at +0.5) for an image whose whole rectangle is `rect` (left, top, width, height
/// in pixels), however much of it the window clips.
pub fn uv_at(px: [f32; 2], rect: [f32; 4]) -> [f32; 2] {
    [(px[0] - rect[0]) / rect[2].max(1e-6), (px[1] - rect[1]) / rect[3].max(1e-6)]
}

/// The callback's uniform: the headroom, then the image's whole rectangle (`rect`, points) in
/// framebuffer pixels at `pixels_per_point`, as the shader's `Params` (little-endian `f32`s).
fn params_bytes(headroom: f32, rect: egui::Rect, pixels_per_point: f32) -> Vec<u8> {
    let h = if headroom.is_finite() { headroom.max(0.0) } else { 0.0 };
    let ppp = if pixels_per_point.is_finite() && pixels_per_point > 0.0 { pixels_per_point } else { 1.0 };
    let r = [rect.min.x * ppp, rect.min.y * ppp, rect.width() * ppp, rect.height() * ppp];
    [h, 0.0, 0.0, 0.0, r[0], r[1], r[2], r[3]].iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// What a frame draws, by key: kept while each frame uses it, dropped by the first that does not.
struct FrameCache<T> {
    entries: Vec<CacheEntry<T>>,
    /// Entries were asked for since the last [`Self::end_frame`].
    in_use: bool,
}

struct CacheEntry<T> {
    key: u64,
    used: bool,
    value: T,
}

impl<T> FrameCache<T> {
    fn new() -> Self {
        Self { entries: Vec::new(), in_use: false }
    }

    /// The entry of `key` for this frame, made by `make` when it is not held.
    fn get_or_make(&mut self, key: u64, make: impl FnOnce() -> T) -> Option<&mut T> {
        self.in_use = true;
        let held = self.entries.iter().position(|e| e.key == key);
        let at = held.unwrap_or(self.entries.len());
        if held.is_none() {
            self.entries.push(CacheEntry { key, used: true, value: make() });
        }
        let entry = self.entries.get_mut(at)?;
        entry.used = true;
        Some(&mut entry.value)
    }

    /// Drop what this frame did not ask for. Every callback of a frame calls it once they have all
    /// asked: only the first call counts.
    fn end_frame(&mut self) {
        if std::mem::take(&mut self.in_use) {
            self.entries.retain_mut(|e| std::mem::take(&mut e.used));
        }
    }
}

/// An uploaded photo, and its last binding with the uniform and the sampler choice it was made for.
struct Uploaded {
    view: wgpu::TextureView,
    prepared: Option<(Vec<u8>, bool, wgpu::BindGroup)>,
}

/// The pipeline and the HDR textures on screen, kept in egui-wgpu's callback resources.
struct Resources {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    /// Blends magnified pixels.
    linear: wgpu::Sampler,
    /// Shows magnified pixels as blocks; shrinking still blends.
    pixel_grid: wgpu::Sampler,
    textures: FrameCache<Uploaded>,
}

impl Resources {
    fn new(device: &wgpu::Device, target: wgpu::TextureFormat) -> Self {
        let module =
            device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("hdr_display"), source: wgpu::ShaderSource::Wgsl(SHADER.into()) });
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::FRAGMENT, ty, count: None };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("hdr_display"),
            entries: &[
                entry(
                    0,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                entry(1, wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering)),
                entry(2, wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("hdr_display"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("hdr_display"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState { module: &module, entry_point: Some("vs_main"), compilation_options: Default::default(), buffers: &[] },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format: target, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        let sampler = |mag_filter: wgpu::FilterMode| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("hdr_display"),
                mag_filter,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            })
        };
        let (linear, pixel_grid) = (sampler(wgpu::FilterMode::Linear), sampler(wgpu::FilterMode::Nearest));
        Self { pipeline, layout, linear, pixel_grid, textures: FrameCache::new() }
    }

    /// Upload the validated photo.
    fn upload(device: &wgpu::Device, queue: &wgpu::Queue, px: &HdrPixels, size: wgpu::Extent3d) -> Uploaded {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("hdr_display"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            texture.as_image_copy(),
            px.rgba_f16(),
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(size.width * 8), rows_per_image: Some(size.height) },
            size,
        );
        Uploaded { view: texture.create_view(&Default::default()), prepared: None }
    }

    /// What draws `photo`, uploaded unless it is already on the GPU.
    fn binding(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, photo: &Callback, pixels_per_point: f32) -> Option<wgpu::BindGroup> {
        use wgpu::util::DeviceExt as _;
        let bytes = params_bytes(photo.headroom, photo.rect, pixels_per_point);
        let uploaded = self.textures.get_or_make(photo.pixels.key, || Self::upload(device, queue, &photo.pixels, photo.size))?;
        if let Some((old, pixel_grid, bind)) = &uploaded.prepared
            && bytes == *old
            && photo.pixel_grid == *pixel_grid
        {
            return Some(bind.clone());
        }
        let sampler = if photo.pixel_grid { &self.pixel_grid } else { &self.linear };
        let params = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("hdr_display"),
            contents: &bytes,
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("hdr_display"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&uploaded.view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(sampler) },
                wgpu::BindGroupEntry { binding: 2, resource: params.as_entire_binding() },
            ],
        });
        uploaded.prepared = Some((bytes, photo.pixel_grid, bind.clone()));
        Some(bind)
    }
}

struct Callback {
    binding: egui::mutex::Mutex<Option<wgpu::BindGroup>>,
    size: wgpu::Extent3d,
    pixels: Arc<HdrPixels>,
    headroom: f32,
    /// The image's whole rectangle (points; it may reach past the window).
    rect: egui::Rect,
    /// Show magnified pixels as blocks.
    pixel_grid: bool,
}

impl CallbackTrait for Callback {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        screen: &ScreenDescriptor,
        _encoder: &mut wgpu::CommandEncoder,
        resources: &mut CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        let r = resources.entry::<Resources>().or_insert_with(|| Resources::new(device, wgpu::TextureFormat::Rgba16Float));
        *self.binding.lock() = r.binding(device, queue, self, screen.pixels_per_point);
        Vec::new()
    }

    fn finish_prepare(
        &self,
        _device: &wgpu::Device,
        _queue: &wgpu::Queue,
        _encoder: &mut wgpu::CommandEncoder,
        resources: &mut CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        if let Some(r) = resources.get_mut::<Resources>() {
            r.textures.end_frame();
        }
        Vec::new()
    }

    fn paint(&self, _info: egui::PaintCallbackInfo, pass: &mut wgpu::RenderPass<'static>, resources: &CallbackResources) {
        let Some(r) = resources.get::<Resources>() else { return };
        let binding = self.binding.lock();
        let Some(bind) = binding.as_ref() else { return };
        pass.set_pipeline(&r.pipeline);
        pass.set_bind_group(0, bind, &[]);
        pass.draw(0..6, 0..1);
    }
}

/// The window's HDR presenter (an [`HdrPresenter`] for ui-egui).
pub struct HdrDisplay {
    max_side: u32,
    output: Arc<egui::mutex::RwLock<egui_wgpu::DisplayOutput>>,
}

impl HdrDisplay {
    /// The presenter draws into a linear float target. egui applies the negotiated output transform.
    pub fn supports(format: wgpu::TextureFormat, color_space: Option<wgpu::SurfaceColorSpace>) -> bool {
        format == wgpu::TextureFormat::Rgba16Float
            && matches!(color_space, Some(wgpu::SurfaceColorSpace::ExtendedSrgbLinear | wgpu::SurfaceColorSpace::Bt2100Pq))
    }

    /// The presenter follows the current output of a floating-point scene, including an SDR startup.
    pub fn new(render_state: Option<&RenderState>) -> Option<HdrDisplay> {
        let rs = render_state?;
        if !rs.hdr_scene {
            return None;
        }
        Some(HdrDisplay { max_side: rs.device.limits().max_texture_dimension_2d, output: rs.display_output.clone() })
    }

    /// Queue the photo in `rect`, its magnified pixels as blocks with `pixel_grid`. False if it can't be drawn in HDR.
    fn queue(&self, painter: &egui::Painter, rect: egui::Rect, pixels: &Arc<HdrPixels>, pixel_grid: bool) -> bool {
        let (Ok(width), Ok(height)) = (u32::try_from(pixels.width), u32::try_from(pixels.height)) else { return false };
        let supported = 1..=self.max_side;
        if !supported.contains(&width) || !supported.contains(&height) {
            return false;
        }
        let size = wgpu::Extent3d { width, height, depth_or_array_layers: 1 };
        let Some(headroom) = self.headroom().filter(|h| *h > 1.0) else { return false };
        painter.add(egui_wgpu::Callback::new_paint_callback(
            rect,
            Callback { binding: Default::default(), size, pixels: pixels.clone(), headroom, rect, pixel_grid },
        ));
        true
    }
}

impl HdrPresenter for HdrDisplay {
    fn has_hdr_surface(&self) -> bool {
        self.output.read().color_space.is_some()
    }

    fn headroom(&self) -> Option<f32> {
        let output = self.output.read();
        output.color_space?;
        output.headroom.filter(|h| h.is_finite() && *h >= 1.0)
    }

    fn paint(&self, painter: &egui::Painter, rect: egui::Rect, pixels: &Arc<HdrPixels>) -> bool {
        self.queue(painter, rect, pixels, false)
    }

    fn paint_pixel_grid(&self, painter: &egui::Painter, rect: egui::Rect, pixels: &Arc<HdrPixels>) -> bool {
        self.queue(painter, rect, pixels, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shader_is_valid_wgsl() {
        let module = naga::front::wgsl::parse_str(SHADER).unwrap();
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::empty()).validate(&module).unwrap();
    }

    #[test]
    fn the_egui_shaders_translate_to_gles() {
        use naga::{ShaderStage, back::glsl};
        let module = naga::front::wgsl::parse_str(include_str!("../../../vendor/egui-wgpu/src/egui.wgsl")).unwrap();
        let info = naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::empty()).validate(&module).unwrap();
        let options = glsl::Options { version: glsl::Version::new_gles(300), ..Default::default() };
        for (shader_stage, name) in [
            (ShaderStage::Vertex, "vs_main"),
            (ShaderStage::Vertex, "vs_linear"),
            (ShaderStage::Fragment, "fs_main_gamma_framebuffer"),
            (ShaderStage::Fragment, "fs_main_linear_framebuffer_gl"),
        ] {
            let pipeline = glsl::PipelineOptions { shader_stage, entry_point: name.into(), multiview: None };
            glsl::Writer::new(&mut String::new(), &module, &info, &options, &pipeline, Default::default()).unwrap().write().unwrap();
        }
    }

    /// Zoomed in, the whole frame and the window over it are drawn in the same frame: neither may
    /// push the other out, and a replaced window must not stay on the GPU.
    #[test]
    fn a_texture_stays_uploaded_while_each_frame_draws_it() {
        let mut cache = FrameCache::new();
        let mut uploads = 0;
        let mut frame = |keys: &[u64]| {
            for &key in keys {
                let held = cache.get_or_make(key, || {
                    uploads += 1;
                    key
                });
                assert_eq!(held.copied(), Some(key));
            }
            for _ in keys {
                cache.end_frame(); // (each callback of the frame ends it)
            }
            (uploads, cache.entries.len())
        };
        assert_eq!(frame(&[1, 2]), (2, 2));
        assert_eq!(frame(&[1, 2]), (2, 2), "a repaint uploads neither again");
        assert_eq!(frame(&[1, 3]), (3, 2), "a new window replaces the old one");
        assert_eq!(frame(&[1]), (3, 1), "a window no longer drawn is let go");
    }

    #[test]
    fn roll_off_eases_highlights_into_the_headroom_and_keeps_hue() {
        // unknown headroom: as they are
        assert_eq!(roll_off([3.0, 1.5, 0.5], 0.0), [3.0, 1.5, 0.5]);
        // A display just above SDR white must leave reference white intact.
        assert_eq!(roll_off([1.0; 3], 1.1), [1.0; 3]);
        let [highlight, ..] = roll_off([2.0; 3], 1.1);
        assert!(highlight > 1.0 && highlight <= 1.1);
        // below the knee (80 % of the headroom): untouched
        assert_eq!(roll_off([1.5, 1.0, 0.2], 2.0), [1.5, 1.0, 0.2]);
        // above: never past the headroom, monotone, hue kept
        let mut prev = 0.0;
        for i in 0..400 {
            let v = i as f32 * 0.05;
            let o = roll_off([v, v * 0.5, v * 0.25], 4.0);
            assert!(o[0] <= 4.0 && o[0] >= prev - 1e-5, "{v}: {o:?}");
            if v > 0.0 {
                assert!((o[1] / o[0] - 0.5).abs() < 1e-5 && (o[2] / o[0] - 0.25).abs() < 1e-5);
            }
            prev = o[0];
        }
        assert_eq!(roll_off([f32::NAN, f32::INFINITY, -1.0], 4.0), [0.0, 0.0, 0.0]);
        assert_eq!(roll_off([8.0; 3], f32::NAN), [8.0; 3]);
    }

    #[test]
    fn texture_coordinates_follow_the_whole_image_when_the_window_clips_it() {
        // a 4000 x 3000 photo at 50 % (2000 x 1500 px) in a 1400 x 1000 window, panned so its
        // centre is at the window's centre (pan 0.5) and 10 % further right (pan 0.6): egui-wgpu
        // clamps both viewports to the same 1400 x 1000, but the centre must sample u 0.5 and 0.6
        let centre = [700.0, 500.0];
        let at_half = [700.0 - 1000.0, 500.0 - 750.0, 2000.0, 1500.0];
        let at_six_tenths = [700.0 - 1200.0, 500.0 - 750.0, 2000.0, 1500.0];
        let close = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).abs() < 1e-6 && (a[1] - b[1]).abs() < 1e-6;
        assert!(close(uv_at(centre, at_half), [0.5, 0.5]));
        assert!(close(uv_at(centre, at_six_tenths), [0.6, 0.5]));
        // the window's corner is inside the photo, not its corner
        assert!(close(uv_at([0.0, 0.0], at_half), [0.15, 1.0 / 6.0]));
        // a degenerate rectangle stays finite
        assert!(uv_at(centre, [0.0, 0.0, 0.0, 0.0]).iter().all(|v| v.is_finite()));
    }

    #[test]
    fn params_carry_the_headroom_and_the_rectangle_in_pixels() {
        let f = |b: &[u8], i: usize| f32::from_le_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]);
        let rect = egui::Rect::from_min_size(egui::pos2(-150.0, -125.0), egui::vec2(1000.0, 750.0));
        let b = params_bytes(3.0, rect, 2.0);
        assert_eq!(b.len(), 32);
        assert_eq!((0..8).map(|i| f(&b, i)).collect::<Vec<_>>(), [3.0, 0.0, 0.0, 0.0, -300.0, -250.0, 2000.0, 1500.0]);
        let b = params_bytes(f32::NAN, rect, f32::NAN);
        assert_eq!([f(&b, 0), f(&b, 6)], [0.0, 1000.0]);
    }

    #[test]
    fn headroom_ignores_values_below_sdr_white_and_damaged_ones() {
        let d = HdrDisplay { max_side: 4096, output: Default::default() };
        assert_eq!(d.headroom(), None);
        d.output.write().headroom = Some(3.5);
        assert_eq!(d.headroom(), None, "an SDR surface cannot present HDR");
        d.output.write().color_space = Some(wgpu::SurfaceColorSpace::ExtendedSrgbLinear);
        assert_eq!(d.headroom(), Some(3.5));
        for bad in [Some(0.5), Some(f32::NAN), Some(f32::INFINITY), None] {
            d.output.write().headroom = bad;
            assert_eq!(d.headroom(), None, "{bad:?}");
        }
    }
}
