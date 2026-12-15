//! What a frame costs when only a small element changes over a compositor's effect slot.
//!
//! A window of 1180 x 860 points shows a large static "page" and a 42 x 42 point grid whose
//! cells change colour every frame. `EFFECT_MODE` picks how the page is drawn:
//! - `cpu`: an ordinary image (`El::pixels`), with no compositor;
//! - `slot`: an effect slot (`El::effect`) a compositor paints from a texture it keeps;
//! - `slot-quiet`: the same, with `Compositor::draws_own` false;
//! - `slot-partial`: the same, opted in to partial frames (`Compositor::partial_frames`), its
//!   page unchanged each frame (`Frame::effects_unchanged`).
//!
//! After two seconds of warm-up it counts the frames drawn over `EFFECT_SECONDS` (default 10)
//! and exits. Build with `--features frame-profile` and set `RUNE_FRAME_LOG=FILE` to see each
//! frame's damage and why one drew whole; on macOS, the process's GPU time is the
//! `accumulatedGPUTime` of its `AGXDeviceUserClient` (`ioreg -r -c AGXDeviceUserClient`).
//! `EFFECT_CHROME=1` adds a sidebar of text rows in shadowed panels; `EFFECT_WINDOW=WxH` sets
//! the window's size in points.
//!
//! cargo run --profile perf -p rune --example effect_damage_cost --features frame-profile

use std::time::Duration;

use rune::compose::{Compositor, Frame};
use rune::render::EffectSite;
use rune::{App, AppSpec, Cx, El, Pixels, Tx, col, effect, el, oklch, row};

const PAGE: (f32, f32) = (760.0, 780.0);
const TEXTURE: u32 = 1024;
const WARMUP: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, PartialEq)]
enum Mode { Cpu, Slot, SlotQuiet, SlotPartial }

fn mode() -> Mode {
    match rune::env::var("EFFECT_MODE").as_deref() {
        Some("cpu") => Mode::Cpu,
        Some("slot-quiet") => Mode::SlotQuiet,
        Some("slot-partial") => Mode::SlotPartial,
        _ => Mode::Slot,
    }
}

/// The page's pixels: a checker with a gradient, so a copy that drops texels shows.
fn page_rgba() -> Vec<u8> {
    let mut px = Vec::with_capacity((TEXTURE * TEXTURE * 4) as usize);
    for y in 0..TEXTURE {
        for x in 0..TEXTURE {
            let v: u32 = if ((x / 32) + (y / 32)) % 2 == 0 { 235 } else { 200 };
            px.extend_from_slice(&[v as u8, (v * y / TEXTURE) as u8, (v * x / TEXTURE) as u8, 255]);
        }
    }
    px
}

struct State { tick: u64, pixels: Pixels, mode: Mode }

fn page_pixels() -> Pixels {
    let pixels = Pixels::new();
    pixels.set(TEXTURE, TEXTURE, page_rgba());
    pixels
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let page = match s.mode {
        Mode::Cpu => el().pixels(&s.pixels),
        Mode::Slot | Mode::SlotQuiet | Mode::SlotPartial => effect(1),
    }
    .key("page").size(PAGE.0, PAGE.1).radius(8.0);
    let cells = (0..9).map(|i| {
        let hue = ((s.tick * 7 + i * 40) % 360) as f32;
        el().size(12.0, 12.0).radius(3.0).fill(oklch(0.7, 0.15, hue))
    });
    let grid = row().key("grid").size(42.0, 42.0).flex_wrap().gap(3.0).children(cells);
    let body = col().gap(16.0)
        .child(row().gap(16.0).center_y().child(grid).child(rune::text("Only the grid changes")))
        .child(page);
    let mut root = row().w_full().h_full().fill(oklch(0.18, 0.01, 260.0)).padding(24.0).gap(16.0);
    if std::env::var_os("EFFECT_CHROME").is_some() {
        // An app's chrome around the page: a sidebar of rows in shadowed panels.
        let rows = (0..36).map(|i| row().w_full().h(18.0).px(8.0).gap(6.0).center_y()
            .child(el().size(10.0, 10.0).radius(5.0).fill(oklch(0.6, 0.1, (i * 23 % 360) as f32)))
            .child(rune::text(format!("Outline entry {i}: a heading of the document")).font(rune::TextStyle::new(11.0, 400.0))));
        root = root.child(col().w(320.0).h_full().gap(8.0).radius(12.0).fill(oklch(0.24, 0.01, 260.0))
            .shadow(6.0, 18.0, rune::Color::BLACK.alpha(0.5)).padding(8.0).children(rows));
    }
    root.child(body)
}

fn poll(s: &mut State, _: f64, tx: &mut Tx) -> bool {
    s.tick += 1;
    tx.wake_after(Duration::ZERO);
    true
}

/// Paints the page slot from a texture made once.
struct Pages {
    quiet: bool,
    partial: bool,
    gpu: Option<(rune_gpu::RenderPipeline, rune_gpu::BindGroup, rune_gpu::TextureFormat)>,
    meter: Meter,
}

const SHADER: &str = r#"
@group(0) @binding(0) var page: texture_2d<f32>;
@group(0) @binding(1) var smp: sampler;
struct Out { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> }
@vertex fn vs(@builtin(vertex_index) i: u32) -> Out {
    let p = array(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0))[i];
    return Out(vec4(p, 0.0, 1.0), vec2(p.x * 0.5 + 0.5, 0.5 - p.y * 0.5));
}
@fragment fn fs(o: Out) -> @location(0) vec4<f32> { return textureSample(page, smp, o.uv); }
"#;

fn make(device: &rune_gpu::Device, queue: &rune_gpu::Queue, format: rune_gpu::TextureFormat) -> (rune_gpu::RenderPipeline, rune_gpu::BindGroup, rune_gpu::TextureFormat) {
    let size = rune_gpu::Extent3d { width: TEXTURE, height: TEXTURE, depth_or_array_layers: 1 };
    let texture = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("page"), size, mip_level_count: 1, sample_count: 1, dimension: rune_gpu::TextureDimension::D2,
        format: rune_gpu::TextureFormat::Rgba8Unorm, usage: rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::COPY_DST, view_formats: &[],
    });
    queue.write_texture(texture.as_image_copy(), &page_rgba(),
        rune_gpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(TEXTURE * 4), rows_per_image: None }, size);
    let view = texture.create_view(&Default::default());
    let sampler = device.create_sampler(&rune_gpu::SamplerDescriptor { mag_filter: rune_gpu::FilterMode::Linear, min_filter: rune_gpu::FilterMode::Linear, ..Default::default() });
    let module = device.create_shader_module(rune_gpu::ShaderModuleDescriptor { label: Some("page"), source: rune_gpu::ShaderSource::Wgsl(SHADER.into()) });
    let bgl = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
        label: Some("page"),
        entries: &[
            rune_gpu::BindGroupLayoutEntry {
                binding: 0, visibility: rune_gpu::ShaderStages::FRAGMENT, count: None,
                ty: rune_gpu::BindingType::Texture { sample_type: rune_gpu::TextureSampleType::Float { filterable: true }, view_dimension: rune_gpu::TextureViewDimension::D2, multisampled: false },
            },
            rune_gpu::BindGroupLayoutEntry {
                binding: 1, visibility: rune_gpu::ShaderStages::FRAGMENT, count: None,
                ty: rune_gpu::BindingType::Sampler(rune_gpu::SamplerBindingType::Filtering),
            },
        ],
    });
    let layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor { label: Some("page"), bind_group_layouts: &[Some(&bgl)], immediate_size: 0 });
    let pipeline = device.create_render_pipeline(&rune_gpu::RenderPipelineDescriptor {
        label: Some("page"), layout: Some(&layout),
        vertex: rune_gpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
        primitive: Default::default(), depth_stencil: None, multisample: Default::default(),
        fragment: Some(rune_gpu::FragmentState { module: &module, entry_point: Some("fs"), compilation_options: Default::default(),
            targets: &[Some(rune_gpu::ColorTargetState { format, blend: None, write_mask: rune_gpu::ColorWrites::ALL })] }),
        multiview_mask: None, cache: None,
    });
    let group = device.create_bind_group(&rune_gpu::BindGroupDescriptor {
        label: Some("page"), layout: &bgl,
        entries: &[rune_gpu::BindGroupEntry { binding: 0, resource: rune_gpu::BindingResource::TextureView(&view) },
                   rune_gpu::BindGroupEntry { binding: 1, resource: rune_gpu::BindingResource::Sampler(&sampler) }],
    });
    (pipeline, group, format)
}

impl Compositor<State> for Pages {
    fn render(&mut self, f: &mut Frame<'_, State>) {
        self.meter.frame();
        // The page never changes: each frame's slot paints what it painted in the last.
        if self.partial { f.effects_unchanged(); }
        let (device, queue, clear) = (f.device, f.queue, f.rt.clear_color());
        f.ui.set_fade_stops(f.rt.fade_stops());
        f.ui.prepare(device, queue, &mut f.rt.text.atlas, &f.rt.instances, f.size);
        let gpu = &mut self.gpu;
        f.ui.draw_with(f.encoder, f.target, clear, &mut |pass, site: &EffectSite<'_>| {
            if gpu.as_ref().is_none_or(|g| g.2 != site.format) { *gpu = Some(make(device, queue, site.format)); }
            let Some((pipeline, group, _)) = gpu.as_ref() else { return };
            let r = site.instance.rect;
            pass.set_viewport(r[0] - site.origin[0], r[1] - site.origin[1], r[2], r[3], 0.0, 1.0);
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, group, &[]);
            pass.draw(0..3, 0..1);
            pass.set_viewport(0.0, 0.0, site.size[0] as f32, site.size[1] as f32, 0.0, 1.0);
        });
    }
    fn draws_own(&self) -> bool { !self.quiet }
    fn partial_frames(&self) -> bool { self.partial }
}

/// The frames drawn over the measured stretch.
struct Meter { start: rune::time::Instant, from: Option<u64>, frames: u64 }

impl Meter {
    fn new() -> Self { Self { start: rune::time::now(), from: None, frames: 0 } }
    fn frame(&mut self) {
        self.frames += 1;
        let seconds: u64 = rune::env::var("EFFECT_SECONDS").and_then(|s| s.parse().ok()).unwrap_or(10);
        let at = self.start.elapsed();
        match self.from {
            None if at >= WARMUP => self.from = Some(self.frames),
            Some(from) if at >= WARMUP + Duration::from_secs(seconds) => {
                println!("frames {} in {seconds} s", self.frames - from);
                std::process::exit(0);
            }
            _ => {}
        }
    }
}

/// The window's size in points: 1180 x 860, or `EFFECT_WINDOW=WxH`.
fn window() -> (f32, f32) {
    rune::env::var("EFFECT_WINDOW").and_then(|s| { let (w, h) = s.split_once('x')?; Some((w.parse().ok()?, h.parse().ok()?)) }).unwrap_or((1180.0, 860.0))
}

fn main() {
    let mode = mode();
    let spec = AppSpec {
        poll: Some(poll),
        ..AppSpec::new("Effect damage cost", window(), || State { tick: 0, pixels: page_pixels(), mode: self::mode() }, view)
    };
    let app = App::new(spec);
    match mode {
        Mode::Cpu => {
            let mut meter = Meter::new();
            app.on_frame_drawn(move |_| meter.frame()).run();
        }
        Mode::Slot | Mode::SlotQuiet | Mode::SlotPartial => {
            app.compositor(Pages { quiet: mode == Mode::SlotQuiet, partial: mode == Mode::SlotPartial, gpu: None, meter: Meter::new() }).run()
        }
    }
}
