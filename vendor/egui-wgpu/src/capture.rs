use egui::ScreenshotCallback;
use epaint::ColorImage;
use epaint::mutex::Mutex;
use std::sync::Arc;
use wgpu::{BindGroupLayout, MultisampleState, StoreOp};

#[cfg(feature = "winit")]
pub(crate) struct CapturedScreenshot {
    pub image: Arc<ColorImage>,
    pub callbacks: Vec<ScreenshotCallback>,
}

/// A texture and a buffer for reading the rendered frame back to the cpu.
///
/// The texture is required since [`wgpu::TextureUsages::COPY_SRC`] is not an allowed
/// flag for the surface texture on all platforms. This means that anytime we want to
/// capture the frame, we first render it to this texture, and then we can copy it to
/// both the surface texture (via a render pass) and the buffer (via a texture to buffer copy),
/// from where we can pull it back
/// to the cpu.
///
/// Since the frame is rendered to this texture and not to the surface, a capture needs no
/// surface texture at all: an occluded or minimized window, which has none to give, can still
/// be captured.
pub struct CaptureState {
    #[cfg(any(feature = "winit", test))]
    output_format: wgpu::TextureFormat,
    readback_blitter: Option<wgpu::util::TextureBlitter>,
    output: wgpu::Buffer,
    pub texture: wgpu::Texture,
    pipeline: wgpu::RenderPipeline,
    bind_group: wgpu::BindGroup,
}

/// A screenshot copied by [`CaptureState::copy_textures`] and its original layout.
pub struct CapturedFrame {
    bands: Vec<ReadbackBand>,
    format: wgpu::TextureFormat,
    extent: wgpu::Extent3d,
}

struct ReadbackBand {
    buffer: wgpu::Buffer,
    padding: BufferPadding,
}

impl CaptureState {
    /// `size` and `format` are those of the surface we would otherwise render to.
    pub fn new(device: &wgpu::Device, size: wgpu::Extent3d, format: wgpu::TextureFormat) -> Self {
        Self::for_output(device, size, format, format)
    }

    pub(crate) fn for_output(
        device: &wgpu::Device,
        size: wgpu::Extent3d,
        format: wgpu::TextureFormat,
        output_format: wgpu::TextureFormat,
    ) -> Self {
        let shader = device.create_shader_module(wgpu::include_wgsl!("texture_copy.wgsl"));

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("texture_copy"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(output_format.into())],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let bind_group_layout = pipeline.get_bind_group_layout(0);

        use wgpu::util::DeviceExt as _;
        let output = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("egui presentation transform"),
            contents: bytemuck::bytes_of(&[1.0f32, 0.0, 0.0, 0.0]),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });

        let (texture, bind_group) =
            Self::create_texture(device, size, format, &bind_group_layout, &output);

        Self {
            #[cfg(any(feature = "winit", test))]
            output_format,
            readback_blitter: None,
            output,
            texture,
            pipeline,
            bind_group,
        }
    }

    fn create_texture(
        device: &wgpu::Device,
        size: wgpu::Extent3d,
        format: wgpu::TextureFormat,
        layout: &BindGroupLayout,
        output: &wgpu::Buffer,
    ) -> (wgpu::Texture, wgpu::BindGroup) {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("egui_screen_capture_texture"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });

        let view = texture.create_view(&Default::default());

        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: output.as_entire_binding(),
                },
            ],
            label: None,
        });

        (texture, bind_group)
    }

    /// Updates the [`CaptureState`] if the size of the surface has changed
    pub fn update(&mut self, device: &wgpu::Device, size: wgpu::Extent3d) {
        if self.texture.size() != size {
            let format = self.texture.format();
            let (new_texture, bind_group) = Self::create_texture(
                device,
                size,
                format,
                &self.pipeline.get_bind_group_layout(0),
                &self.output,
            );
            self.texture = new_texture;
            self.bind_group = bind_group;
        }
    }

    /// Copies the rendered frame into readback buffers and presents to `output_frame` if given.
    /// Pass the returned frame to [`Self::read_screen_rgba`] after submitting the encoder.
    pub fn copy_textures(
        &mut self,
        device: &wgpu::Device,
        output_frame: Option<&wgpu::SurfaceTexture>,
        encoder: &mut wgpu::CommandEncoder,
    ) -> CapturedFrame {
        debug_assert!(
            output_frame.is_none_or(|frame| frame.texture.size() == self.texture.size()),
            "Texture sizes must match, `CaptureState::update` was probably not called"
        );

        use wgpu::TextureFormat as F;
        let source = &self.texture;
        let converted;
        let tex = match source.format() {
            F::Rgba8Unorm
            | F::Bgra8Unorm
            | F::Rgba8UnormSrgb
            | F::Bgra8UnormSrgb
            | F::Rgba16Float => source,
            // Other surface formats (such as RGB10A2) also use egui's gamma framebuffer shader.
            // Let the GPU unpack them before copying four bytes per pixel into the readback buffer.
            _ => {
                converted = device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("egui_screenshot_rgba8"),
                    size: source.size(),
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: F::Rgba8Unorm,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                    view_formats: &[],
                });
                self.readback_blitter
                    .get_or_insert_with(|| wgpu::util::TextureBlitter::new(device, F::Rgba8Unorm))
                    .copy(
                        device,
                        encoder,
                        &source.create_view(&Default::default()),
                        &converted.create_view(&Default::default()),
                    );
                &converted
            }
        };
        let frame = CapturedFrame::copy(device, encoder, tex);
        if let Some(output) = output_frame {
            self.present(&output.texture, encoder);
        }
        frame
    }

    #[cfg(any(feature = "winit", test))]
    pub(crate) fn set_output(&self, queue: &wgpu::Queue, white: f32, pq: bool) {
        let encode_srgb = self.texture.format() == wgpu::TextureFormat::Rgba16Float
            && matches!(
                self.output_format,
                wgpu::TextureFormat::Bgra8Unorm
                    | wgpu::TextureFormat::Rgba8Unorm
                    | wgpu::TextureFormat::Rgb10a2Unorm
            );
        queue.write_buffer(
            &self.output,
            0,
            bytemuck::bytes_of(&[
                white,
                f32::from(u8::from(pq)),
                f32::from(u8::from(encode_srgb)),
                0.0,
            ]),
        );
    }

    pub(crate) fn present(&self, output: &wgpu::Texture, encoder: &mut wgpu::CommandEncoder) {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("texture_copy"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &output.create_view(&Default::default()),
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: StoreOp::Store,
                },
                depth_slice: None,
            })],
            depth_stencil_attachment: None,
            occlusion_query_set: None,
            timestamp_writes: None,
            multiview_mask: None,
        });

        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind_group, &[]);
        pass.draw(0..3, 0..1);
    }

    /// Reads the copied texture data back to the CPU without blocking and calls the callbacks
    /// when it is ready. wgpu can run these callbacks during a later poll or queue submission.
    /// Pass in the frame returned from [`Self::copy_textures`] after submitting the encoder.
    /// Resizing the capture state does not change a copied frame.
    pub fn read_screen_rgba(&self, frame: CapturedFrame, callbacks: Vec<ScreenshotCallback>) {
        frame.read(move |image| {
            for callback in callbacks {
                callback.complete(Arc::clone(&image));
            }
        });
    }

    /// Queues the image and its callbacks for completion outside wgpu's poll and submission
    /// calls. Requests a repaint on completion. The readback holds `running` until it settles.
    #[cfg(feature = "winit")]
    pub(crate) fn read_screen_rgba_queued(
        frame: CapturedFrame,
        callbacks: Vec<ScreenshotCallback>,
        completed: Arc<Mutex<Vec<CapturedScreenshot>>>,
        context: egui::Context,
        running: Arc<()>,
    ) {
        frame.read(move |image| {
            completed
                .lock()
                .push(CapturedScreenshot { image, callbacks });
            context.request_repaint();
            drop(running);
        });
    }
}

impl ReadbackBand {
    fn copy(
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        texture: &wgpu::Texture,
        origin: wgpu::Origin3d,
        extent: wgpu::Extent3d,
    ) -> Self {
        let padding = BufferPadding::new(extent.width, texture.format());
        let stride = padding.padded_bytes_per_row;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("egui_screen_capture_buffer"),
            size: u64::from(extent.height - 1) * u64::from(stride)
                + u64::from(padding.unpadded_bytes_per_row),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                origin,
                ..texture.as_image_copy()
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: None,
                },
            },
            extent,
        );
        Self { buffer, padding }
    }
}

impl CapturedFrame {
    fn read(self, on_ready: impl FnOnce(Arc<ColorImage>) + Send + 'static) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let remaining = Arc::new(AtomicUsize::new(self.bands.len()));
        let on_ready = Arc::new(Mutex::new(Some(on_ready)));
        #[allow(clippy::allow_attributes, clippy::arc_with_non_send_sync)] // For wasm
        let frame = Arc::new(self);
        for band in &frame.bands {
            let frame = Arc::clone(&frame);
            let remaining = Arc::clone(&remaining);
            let on_ready = Arc::clone(&on_ready);
            band.buffer
                .slice(..)
                .map_async(wgpu::MapMode::Read, move |result| {
                    if let Err(err) = result {
                        log::error!("Failed to map screenshot buffer: {err}");
                        return;
                    }
                    if remaining.fetch_sub(1, Ordering::AcqRel) == 1
                        && let Some(image) = frame.image()
                    {
                        let callback = on_ready.lock().take();
                        if let Some(callback) = callback {
                            callback(Arc::new(image));
                        }
                    }
                });
        }
    }

    fn copy(
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        tex: &wgpu::Texture,
    ) -> Self {
        let format = tex.format();
        let extent = tex.size();
        let limit = device.limits().max_buffer_size;
        let row = BufferPadding::new(extent.width, format);
        let pixel_bytes = row.unpadded_bytes_per_row / extent.width;
        let cols = (limit / u64::from(pixel_bytes)).min(u64::from(extent.width)) as u32;
        let rows =
            (limit / u64::from(row.padded_bytes_per_row)).clamp(1, u64::from(extent.height)) as u32;
        let mut bands = Vec::new();
        // Copy full-width bands. If one row exceeds the limit, copy it in horizontal pieces.
        for y in (0..extent.height).step_by(rows as usize) {
            let height = rows.min(extent.height - y);
            for x in (0..extent.width).step_by(cols as usize) {
                let width = cols.min(extent.width - x);
                bands.push(ReadbackBand::copy(
                    device,
                    encoder,
                    tex,
                    wgpu::Origin3d { x, y, z: 0 },
                    wgpu::Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    },
                ));
            }
        }
        Self {
            bands,
            format,
            extent,
        }
    }

    fn image(&self) -> Option<ColorImage> {
        let format = self.format;
        let size = [self.extent.width as usize, self.extent.height as usize];
        let bgra = matches!(
            format,
            wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb
        );
        let mut pixels = Vec::with_capacity(size[0] * size[1]);
        for ReadbackBand { buffer, padding } in &self.bands {
            let buffer_slice = buffer.slice(..);
            let mapped_range = match buffer_slice.get_mapped_range() {
                Ok(range) => range,
                Err(err) => {
                    log::error!("Failed to get mapped screenshot range: {err}");
                    return None;
                }
            };
            for padded_row in mapped_range.chunks(padding.padded_bytes_per_row as usize) {
                let row = &padded_row[..padding.unpadded_bytes_per_row as usize];
                if format == wgpu::TextureFormat::Rgba16Float {
                    pixels.extend(row.chunks_exact(8).map(linear_f16_to_color32));
                    continue;
                }
                for color in row.chunks_exact(4) {
                    let [r, g, b, a] = if bgra {
                        [color[2], color[1], color[0], color[3]]
                    } else {
                        [color[0], color[1], color[2], color[3]]
                    };
                    let pixel = if format.is_srgb() && a != 0 && a != 255 {
                        use epaint::ecolor::{gamma_u8_from_linear_f32, linear_f32_from_gamma_u8};
                        let alpha = f32::from(a) / 255.0;
                        let covered_white = gamma_u8_from_linear_f32(alpha);
                        // A quantized sRGB sample of covered white can decode slightly above alpha.
                        let rgb = [r, g, b].map(|c| {
                            if c == covered_white {
                                alpha
                            } else {
                                linear_f32_from_gamma_u8(c)
                            }
                        });
                        linear_pixel_to_color32(rgb, alpha)
                    } else {
                        epaint::Color32::from_rgba_premultiplied(r, g, b, a)
                    };
                    pixels.push(pixel);
                }
            }
            drop(mapped_range);
            buffer.unmap();
        }
        Some(ColorImage::new(size, pixels))
    }
}

#[derive(Copy, Clone)]
struct BufferPadding {
    unpadded_bytes_per_row: u32,
    padded_bytes_per_row: u32,
}

/// One `Rgba16Float` pixel (little-endian, linear, premultiplied) as a gamma-encoded
/// [`epaint::Color32`]; values outside `0..=1` (HDR highlights) are clipped.
fn linear_f16_to_color32(px: &[u8]) -> epaint::Color32 {
    let channel = |i: usize| {
        let bits = px
            .get(i..i + 2)
            .map_or(0, |b| u16::from_le_bytes([b[0], b[1]]));
        f16_to_f32(bits).clamp(0.0, 1.0)
    };
    linear_pixel_to_color32([channel(0), channel(2), channel(4)], channel(6))
}

// Match the SDR presentation shader: light above the channel's covered white is additive.
fn linear_pixel_to_color32(rgb: [f32; 3], alpha: f32) -> epaint::Color32 {
    use epaint::ecolor::{gamma_from_linear, linear_u8_from_linear_f32 as byte};
    let [r, g, b] = rgb.map(|value| {
        let gamma = if alpha == 0.0 || alpha == 1.0 {
            gamma_from_linear(value)
        } else if value < alpha {
            gamma_from_linear(value / alpha) * alpha
        } else {
            alpha + gamma_from_linear((value - alpha) / (1.0 - alpha)) * (1.0 - alpha)
        };
        byte(gamma)
    });
    epaint::Color32::from_rgba_premultiplied(r, g, b, byte(alpha))
}

/// The value of an IEEE 754 half float.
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
        _ => sign * (1.0 + frac / 1024.0) * 2f32.powi(exp - 15),
    }
}

impl BufferPadding {
    fn new(width: u32, format: wgpu::TextureFormat) -> Self {
        let bytes_per_pixel = if format == wgpu::TextureFormat::Rgba16Float {
            8
        } else {
            core::mem::size_of::<u32>() as u32
        };
        let unpadded_bytes_per_row = width * bytes_per_pixel;
        let padded_bytes_per_row =
            wgpu::util::align_to(unpadded_bytes_per_row, wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        Self {
            unpadded_bytes_per_row,
            padded_bytes_per_row,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn hdr_blit_preserves_highlights_and_encodes_pq_after_composition() {
        let instance = wgpu::Instance::default();
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&Default::default())) else {
            eprintln!("No GPU adapter available for the HDR readback");
            return;
        };
        eprintln!("HDR readback adapter: {:?}", adapter.get_info().name);
        let (device, queue) =
            pollster::block_on(adapter.request_device(&Default::default())).unwrap();
        let size = wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        };
        use wgpu::TextureFormat::{Rgb10a2Unorm, Rgba8Unorm, Rgba16Float};
        for (format, white, pq, expected) in [
            (Rgba16Float, 2.0, false, [4.0, 2.0, 1.0]),
            (Rgba16Float, 100.0, true, [0.556326, 0.514262, 0.452572]),
            (Rgba8Unorm, 1.0, false, [255.0, 255.0, 188.0]),
            (Rgb10a2Unorm, 1.0, false, [255.0, 255.0, 187.0]),
            (Rgb10a2Unorm, 100.0, true, [142.0, 131.0, 115.0]),
        ] {
            let scene = CaptureState::for_output(&device, size, Rgba16Float, format);
            let mut output = CaptureState::new(&device, size, format);
            scene.set_output(&queue, white, pq);
            let mut encoder = device.create_command_encoder(&Default::default());
            let view = scene.texture.create_view(&Default::default());
            drop(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 2.0,
                            g: 1.0,
                            b: 0.5,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            }));
            scene.present(&output.texture, &mut encoder);
            let readback = output.copy_textures(&device, None, &mut encoder);
            queue.submit([encoder.finish()]);
            let (tx, rx) = std::sync::mpsc::channel();
            readback.bands[0]
                .buffer
                .slice(..)
                .map_async(wgpu::MapMode::Read, move |r| tx.send(r).unwrap());
            device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            rx.recv().unwrap().unwrap();
            let data = readback.bands[0]
                .buffer
                .slice(..)
                .get_mapped_range()
                .unwrap();
            if readback.format == Rgba8Unorm {
                if format == Rgb10a2Unorm && !pq {
                    // Quantizing sRGB(0.5) through ten and then eight bits yields 187 or 188
                    // on Metal and Mesa. Linear output would yield 128.
                    assert_eq!(&data[..2], &[255, 255]);
                    assert!(
                        (187..=188).contains(&data[2]),
                        "packed SDR blue: {}",
                        data[2]
                    );
                } else {
                    assert_eq!(&data[..3], &expected.map(|v| v as u8));
                }
                continue;
            }
            for (bytes, expected) in data.chunks_exact(2).zip(expected) {
                let value = f16_to_f32(u16::from_le_bytes([bytes[0], bytes[1]]));
                assert!(
                    (value - expected).abs() < 0.001,
                    "{value} vs {expected} (PQ {pq})"
                );
            }
        }
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn screenshot_bands_reassemble_in_pixel_order() {
        use wgpu::util::DeviceExt as _;
        let instance = wgpu::Instance::default();
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&Default::default())) else {
            eprintln!("No GPU adapter available for screenshot readback");
            return;
        };
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            required_limits: wgpu::Limits {
                max_buffer_size: 8192,
                ..Default::default()
            },
            ..Default::default()
        }))
        .unwrap();
        let blitter = wgpu::util::TextureBlitter::new(&device, wgpu::TextureFormat::Rgba8Unorm);
        for (width, height) in [(257, 11), (2051, 3)] {
            let size = wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            };
            let pixels: Vec<_> = (0..height)
                .flat_map(|y| {
                    (0..width)
                        .map(move |x| epaint::Color32::from_rgb((x % 251) as u8, y as u8, 127))
                })
                .collect();
            let texture = device.create_texture_with_data(
                &queue,
                &wgpu::TextureDescriptor {
                    label: None,
                    size,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
                Default::default(),
                &pixels.iter().flat_map(|p| p.to_array()).collect::<Vec<_>>(),
            );
            let mut encoder = device.create_command_encoder(&Default::default());
            let mut capture = CaptureState::new(&device, size, wgpu::TextureFormat::Rgba8Unorm);
            blitter.copy(
                &device,
                &mut encoder,
                &texture.create_view(&Default::default()),
                &capture.texture.create_view(&Default::default()),
            );
            let frame = capture.copy_textures(&device, None, &mut encoder);
            queue.submit([encoder.finish()]);
            capture.update(&device, wgpu::Extent3d { width: width + 1, ..size });
            let (tx, rx) = std::sync::mpsc::channel();
            capture.read_screen_rgba(
                frame,
                vec![ScreenshotCallback::new(move |image| tx.send(image).unwrap())],
            );
            device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            let image = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
            assert_eq!(image.size, [width as usize, height as usize]);
            assert_eq!(image.pixels, pixels);
        }
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn translucent_and_additive_ui_survive_capture_and_resize() {
        let instance = wgpu::Instance::default();
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&Default::default())) else {
            eprintln!("No GPU adapter available for the UI readback");
            return;
        };
        let (device, queue) =
            pollster::block_on(adapter.request_device(&Default::default())).unwrap();
        let gamma_clamped = check_ui_readback(
            &device,
            &queue,
            wgpu::TextureFormat::Rgba8Unorm,
            false,
            epaint::textures::TextureOptions::LINEAR,
        );
        for format in [
            wgpu::TextureFormat::Rgba16Float,
            wgpu::TextureFormat::Rgba8UnormSrgb,
        ] {
            let linear = epaint::textures::TextureOptions::LINEAR;
            let clamped = check_ui_readback(&device, &queue, format, false, linear);
            assert!(
                clamped.abs_diff(gamma_clamped) <= 1,
                "LOD-clamped sample on {format:?}: {clamped} vs {gamma_clamped}"
            );
            check_ui_readback(&device, &queue, format, true, linear);
            let mixed = epaint::textures::TextureOptions {
                minification: epaint::textures::TextureFilter::Nearest,
                ..linear
            };
            check_ui_readback(&device, &queue, format, false, mixed);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn check_ui_readback(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
        transparent: bool,
        filtering: epaint::textures::TextureOptions,
    ) -> u8 {
        let size = wgpu::Extent3d {
            width: 9,
            height: 1,
            depth_or_array_layers: 1,
        };
        let mut target = CaptureState::new(device, size, format);
        let mut renderer = crate::Renderer::new(device, format, Default::default());
        renderer.update_texture(
            device,
            queue,
            epaint::TextureId::default(),
            &epaint::ImageDelta::full(
                epaint::ColorImage::filled([1, 1], epaint::Color32::WHITE),
                Default::default(),
            ),
        );
        let mut mesh = epaint::Mesh::default();
        let rect = |x| egui::Rect::from_min_size(egui::pos2(x, 0.0), egui::vec2(1.0, 1.0));
        mesh.add_colored_rect(rect(0.0), epaint::Color32::from_white_alpha(128));
        mesh.add_colored_rect(rect(1.0), epaint::Color32::from_rgb_additive(128, 128, 128));
        let filtered_id = epaint::TextureId::Managed(1);
        renderer.update_texture(
            device,
            queue,
            filtered_id,
            &epaint::ImageDelta::full(
                epaint::ColorImage::new(
                    [2, 1],
                    vec![
                        epaint::Color32::from_rgb_additive(128, 255, 128),
                        epaint::Color32::from_rgb(128, 255, 128),
                    ],
                ),
                filtering,
            ),
        );
        let mut filtered = epaint::Mesh::with_texture(filtered_id);
        let midpoint = egui::pos2(0.5, 0.5);
        filtered.add_rect_with_uv(
            rect(2.0),
            egui::Rect::from_min_max(midpoint, midpoint),
            epaint::Color32::WHITE,
        );
        let mut edge = epaint::Mesh::default();
        edge.add_colored_rect(
            egui::Rect::from_min_max(egui::pos2(3.0, 0.0), egui::pos2(50_003.0, 1.0)),
            epaint::Color32::TRANSPARENT,
        );
        for v in &mut edge.vertices {
            if v.pos.x > 3.0 {
                v.color = epaint::Color32::WHITE;
            }
        }
        // The encoded black/white checker repeats horizontally and clamps vertically.
        use wgpu::util::DeviceExt as _;
        let texture = device.create_texture_with_data(
            queue,
            &wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d {
                    width: 2,
                    height: 2,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 2,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            },
            Default::default(),
            &[
                0, 0, 0, 255, 255, 255, 255, 255, 255, 255, 255, 255, 0, 0, 0,
                255, // Second mip, outside the bound view.
                0, 0, 0, 255,
            ],
        );
        let base = texture.create_view(&wgpu::TextureViewDescriptor {
            mip_level_count: Some(1),
            ..Default::default()
        });
        let view_mip_count = core::num::NonZeroU32::new(1);
        let sampler = wgpu::SamplerDescriptor {
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        };
        let id = renderer.register_native_texture_with_view_mips(
            device,
            &base,
            sampler.clone(),
            view_mip_count,
        );
        let updated_id = renderer.register_native_texture_with_sampler_options(
            device,
            &texture.create_view(&Default::default()),
            sampler.clone(),
        );
        renderer.update_native_texture_with_view_mips(
            device,
            &base,
            sampler,
            view_mip_count,
            updated_id,
        );
        let mut updated_native = epaint::Mesh::with_texture(updated_id);
        let uv = egui::pos2(0.5, 0.25);
        updated_native.add_rect_with_uv(
            rect(8.0),
            egui::Rect::from_min_max(uv, uv),
            epaint::Color32::WHITE,
        );
        let mut native = epaint::Mesh::with_texture(id);
        for (i, uv) in [
            egui::pos2(0.5, 0.25),
            egui::pos2(1.25, -0.25),
            egui::pos2(0.25, 1.25),
        ]
        .into_iter()
        .enumerate()
        {
            native.add_rect_with_uv(
                rect(4.0 + i as f32),
                egui::Rect::from_min_max(uv, uv),
                epaint::Color32::WHITE,
            );
        }
        let clamped_id = renderer.register_native_texture_with_sampler_options(
            device,
            &base,
            wgpu::SamplerDescriptor {
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Nearest,
                lod_min_clamp: 1.0,
                ..Default::default()
            },
        );
        let mut clamped = epaint::Mesh::with_texture(clamped_id);
        let uv = egui::pos2(0.5, 0.25);
        clamped.add_rect_with_uv(
            rect(7.0),
            egui::Rect::from_min_max(uv, uv),
            epaint::Color32::WHITE,
        );
        let jobs = [
            epaint::ClippedPrimitive {
                clip_rect: egui::Rect::EVERYTHING,
                primitive: epaint::Primitive::Mesh(updated_native),
            },
            epaint::ClippedPrimitive {
                clip_rect: egui::Rect::EVERYTHING,
                primitive: epaint::Primitive::Mesh(clamped),
            },
            epaint::ClippedPrimitive {
                clip_rect: egui::Rect::EVERYTHING,
                primitive: epaint::Primitive::Mesh(edge),
            },
            epaint::ClippedPrimitive {
                clip_rect: egui::Rect::EVERYTHING,
                primitive: epaint::Primitive::Mesh(native),
            },
            epaint::ClippedPrimitive {
                clip_rect: egui::Rect::EVERYTHING,
                primitive: epaint::Primitive::Mesh(filtered),
            },
            epaint::ClippedPrimitive {
                clip_rect: egui::Rect::NOTHING,
                primitive: epaint::Primitive::Mesh(Default::default()),
            },
            epaint::ClippedPrimitive {
                clip_rect: egui::Rect::EVERYTHING,
                primitive: epaint::Primitive::Mesh(Default::default()),
            },
            epaint::ClippedPrimitive {
                clip_rect: egui::Rect::EVERYTHING,
                primitive: epaint::Primitive::Mesh(mesh),
            },
        ];
        let screen = crate::ScreenDescriptor {
            size_in_pixels: [size.width, size.height],
            pixels_per_point: 1.0,
        };
        let mut encoder = device.create_command_encoder(&Default::default());
        let commands = renderer.update_buffers(device, queue, &mut encoder, &jobs, &screen);
        let view = target.texture.create_view(&Default::default());
        let mut pass = encoder
            .begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(if transparent {
                            wgpu::Color::TRANSPARENT
                        } else {
                            wgpu::Color::BLACK
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            })
            .forget_lifetime();
        renderer.render(&mut pass, &jobs, &screen);
        drop(pass);
        let frame = target.copy_textures(device, None, &mut encoder);
        queue.submit(commands.into_iter().chain([encoder.finish()]));

        target.update(device, wgpu::Extent3d { width: 128, ..size });
        let (tx, rx) = std::sync::mpsc::channel();
        frame.read(move |image| tx.send(image).unwrap());
        // Direct presentation releases the screenshot texture before readback completes.
        drop(view);
        drop(target);
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        let image = rx.recv().unwrap();
        assert_eq!(image.size, [size.width as usize, size.height as usize]);
        let clamped = image.pixels[7].r();
        let gamma_target = format == wgpu::TextureFormat::Rgba8Unorm;
        let midpoint = if gamma_target { 128 } else { 188 };
        for (index, expected) in [(4, midpoint), (5, 0), (6, 255), (8, midpoint)] {
            let pixel = image.pixels[index];
            assert!(
                pixel.r().abs_diff(expected) <= 1,
                "native texture on {format:?}: {pixel:?} vs {expected}"
            );
        }
        if gamma_target {
            return clamped;
        }
        let tolerance = u8::from(format.is_srgb());
        if transparent {
            assert_eq!(image.pixels[0], epaint::Color32::from_white_alpha(128));
            assert_eq!(
                image.pixels[1],
                epaint::Color32::from_rgb_additive(128, 128, 128)
            );
            // The filtered green channel contains more light than half-covered white.
            // Red and blue fit in the covered portion of the same pixel.
            let midpoint = image.pixels[2].to_array();
            for (actual, expected) in midpoint.into_iter().zip([88, 255, 88, 128]) {
                assert!(actual.abs_diff(expected) <= 1, "{format:?}: {midpoint:?}");
            }
            return clamped;
        }
        for (i, (pixel, expected)) in image.pixels.iter().zip([188, 128, 128, 0]).enumerate() {
            let [red, green, blue, alpha] = pixel.to_array();
            assert_eq!(alpha, 255);
            assert!(
                red.abs_diff(expected) <= tolerance
                    && green.abs_diff(if i == 2 { 255 } else { expected }) <= tolerance
                    && blue.abs_diff(expected) <= tolerance,
                "{format:?}: {pixel:?} vs {expected}"
            );
        }
        clamped
    }

    #[test]
    fn half_floats_decode() {
        assert_eq!(f16_to_f32(0x0000), 0.0);
        assert_eq!(f16_to_f32(0x3c00), 1.0);
        assert_eq!(f16_to_f32(0x3800), 0.5);
        assert_eq!(f16_to_f32(0x4c00), 16.0);
        assert_eq!(f16_to_f32(0xbc00), -1.0);
        assert_eq!(f16_to_f32(0x0001), 2f32.powi(-24), "smallest subnormal");
        assert_eq!(f16_to_f32(0x7c00), f32::INFINITY);
        assert!(f16_to_f32(0x7e00).is_nan());
    }

    #[test]
    fn scrgb_pixels_read_back_as_srgb() {
        let px = |r: u16, g: u16, b: u16, a: u16| {
            [r, g, b, a]
                .iter()
                .flat_map(|v| v.to_le_bytes())
                .collect::<Vec<u8>>()
        };
        // SDR white, an HDR highlight (16.0, clipped) and black, all opaque
        assert_eq!(
            linear_f16_to_color32(&px(0x3c00, 0x4c00, 0x0000, 0x3c00)),
            epaint::Color32::from_rgba_premultiplied(255, 255, 0, 255)
        );
        // linear 0.5 is about 188 in sRGB
        assert_eq!(
            linear_f16_to_color32(&px(0x3800, 0x3800, 0x3800, 0x3c00)).r(),
            188
        );
        assert_eq!(
            linear_f16_to_color32(&px(0x3800, 0x3800, 0x3800, 0x3800)),
            epaint::Color32::from_white_alpha(128)
        );
        // a short slice reads as missing channels instead of panicking
        assert_eq!(
            linear_f16_to_color32(&[0x00, 0x3c]),
            epaint::Color32::from_rgba_premultiplied(255, 0, 0, 0)
        );
    }

    #[test]
    fn padding_counts_eight_bytes_per_half_float_pixel() {
        let rgba8 = BufferPadding::new(10, wgpu::TextureFormat::Rgba8Unorm);
        let rgba16f = BufferPadding::new(10, wgpu::TextureFormat::Rgba16Float);
        assert_eq!(rgba8.unpadded_bytes_per_row, 40);
        assert_eq!(rgba16f.unpadded_bytes_per_row, 80);
        assert_eq!(
            rgba16f.padded_bytes_per_row % wgpu::COPY_BYTES_PER_ROW_ALIGNMENT,
            0
        );
    }
}
