//! Headless GPU playback for [`LoweredFrame`] backed by
//! [`Renderer::render_instances_to_offscreen_timed`].

use rune_host::render::{
    Gpu, OFFSCREEN_FORMAT, Offscreen, OffscreenFrameReport, OffscreenTimer, Renderer,
};
use rune_image::pixels::Pixels;
use rune_paint::{
    ColorFilter, Instance, KIND_IMAGE, Kind, NO_CLIP, RenderEffectChain, premul_to_straight_rgba,
};

use crate::conformance::RgbaBuffer;
use crate::lower::LoweredFrame;
use crate::lower::geom::placed_image_flags;

/// Rendered GPU output and per-frame timing report.
#[derive(Clone, Debug)]
pub struct GpuFrame {
    /// Tightly packed premultiplied RGBA8 pixels read back from the offscreen target.
    pub image: RgbaBuffer,
    /// CPU encode/submit and optional GPU timestamp-query timing.
    pub report: OffscreenFrameReport,
}

/// Reusable headless GPU playback runner owning a [`Gpu`] device, [`Renderer`], and optional
/// [`OffscreenTimer`].
pub struct GpuPlayer {
    gpu: Gpu,
    renderer: Renderer,
    timer: Option<OffscreenTimer>,
}

impl GpuPlayer {
    /// Creates a player from an existing [`Gpu`] handle.
    pub fn from_gpu(gpu: Gpu) -> Self {
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        renderer.set_srgb_blend(true);
        let timer = OffscreenTimer::new(&gpu.device, &gpu.queue);
        Self { gpu, renderer, timer }
    }

    /// Initializes a headless GPU adapter/device, returning an error when unavailable.
    pub fn try_new() -> Result<Self, String> {
        Gpu::try_new(Gpu::instance(), None).map(Self::from_gpu)
    }

    /// Test helper mirroring `Gpu::test_headless` (returns `None` when `RUNE_ALLOW_NO_GPU=1` and
    /// no GPU adapter is present).
    pub fn test_new() -> Option<Self> {
        Gpu::test_headless().map(Self::from_gpu)
    }

    /// Returns metadata for the active GPU adapter.
    pub fn adapter_info(&self) -> rune_gpu::AdapterInfo {
        self.gpu.adapter.get_info()
    }

    /// Renders `frame` into a fresh offscreen target and reads back premultiplied RGBA8 pixels.
    pub fn render(&mut self, frame: &mut LoweredFrame) -> GpuFrame {
        render_with_renderer(
            &mut self.renderer,
            &self.gpu.device,
            &self.gpu.queue,
            frame,
            self.timer.as_mut(),
        )
    }
}

/// Renders `frame` using a caller-owned [`Renderer`], device, and queue via
/// [`Renderer::render_instances_to_offscreen_timed`].
///
/// Call [`LoweredFrame::render_cpu`] before this function when rendering the same
/// [`LoweredFrame`] on both backends, because `Renderer::upload_images` releases CPU atlas
/// shadow buffers after uploading them to the GPU.
pub fn render_with_renderer(
    renderer: &mut Renderer,
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    frame: &mut LoweredFrame,
    mut timer: Option<&mut OffscreenTimer>,
) -> GpuFrame {
    if frame.width == 0 || frame.height == 0 {
        return GpuFrame {
            image: RgbaBuffer { width: frame.width, height: frame.height, pixels: Vec::new() },
            report: OffscreenFrameReport {
                width: frame.width,
                height: frame.height,
                cpu_record_ms: 0.0,
                gpu_ms: None,
            },
        };
    }
    renderer.set_srgb_blend(frame.srgb_blend);
    renderer.set_dither(frame.dither);
    renderer.set_layer_masks(&[]);
    renderer.set_layer_drop_shadows(&[]);

    let mut extra_cpu_ms = 0.0_f64;
    let mut extra_gpu_ms = 0.0_f64;
    let mut saw_gpu_ms = false;

    let resolved;
    let instances: &[Instance] =
        if frame.layer_color_filters.is_empty() && frame.layer_render_effects.is_empty() {
            &frame.instances
        } else {
            let src = frame.instances.clone();
            let cfs = frame.layer_color_filters.clone();
            let rfx = frame.layer_render_effects.clone();
            let mut ctx = ResolveCx {
                renderer,
                device,
                queue,
                srgb_blend: frame.srgb_blend,
                cfs: &cfs,
                rfx: &rfx,
                cpu_ms: &mut extra_cpu_ms,
                gpu_ms: &mut extra_gpu_ms,
                saw_gpu_ms: &mut saw_gpu_ms,
            };
            resolved = ctx.resolve_range(&src, 0, src.len(), &mut frame.images, &mut frame.text.atlas, timer.as_deref_mut());
            &resolved
        };

    renderer.upload_images(device, queue, &mut frame.images);
    renderer.set_layer_masks(&frame.layer_masks);
    renderer.set_layer_drop_shadows(&frame.layer_drop_shadows);
    let target = Offscreen::new(device, frame.width, frame.height);
    let out = renderer.render_instances_to_offscreen_timed(
        device,
        queue,
        &target,
        &mut frame.text.atlas,
        instances,
        frame.clear,
        timer,
    );
    let gpu_ms = match (out.report.gpu_ms, saw_gpu_ms) {
        (Some(v), true) => Some(v + extra_gpu_ms),
        (Some(v), false) => Some(v),
        (None, true) => Some(extra_gpu_ms),
        (None, false) => None,
    };
    GpuFrame {
        image: RgbaBuffer { width: frame.width, height: frame.height, pixels: out.pixels },
        report: OffscreenFrameReport {
            width: out.report.width,
            height: out.report.height,
            cpu_record_ms: out.report.cpu_record_ms + extra_cpu_ms,
            gpu_ms,
        },
    }
}

struct ResolveCx<'a> {
    renderer: &'a mut Renderer,
    device: &'a rune_gpu::Device,
    queue: &'a rune_gpu::Queue,
    srgb_blend: bool,
    cfs: &'a [rune_cpu_boot::LayerColorFilterDraw],
    rfx: &'a [rune_cpu_boot::LayerRenderEffectDraw],
    cpu_ms: &'a mut f64,
    gpu_ms: &'a mut f64,
    saw_gpu_ms: &'a mut bool,
}

impl ResolveCx<'_> {
    fn resolve_range(
        &mut self,
        src: &[Instance],
        start: usize,
        end: usize,
        images: &mut rune_image::pixels::ImageAtlas,
        atlas: &mut rune_text::Atlas,
        mut timer: Option<&mut OffscreenTimer>,
    ) -> Vec<Instance> {
        let mut out = Vec::with_capacity(end.saturating_sub(start));
        let mut i = start;
        while i < end {
            let inst = src[i];
            if inst.kind() != Some(Kind::Layer) {
                out.push(inst);
                i += 1;
                continue;
            }
            let close = find_layer_end(src, i, end);
            let children = self.resolve_range(src, i + 1, close, images, atlas, timer.as_deref_mut());
            let root_idx = i as u32;
            let effect = self.rfx.iter().find(|e| e.layer_instance == root_idx).map(|e| &e.effect);
            let cf = self
                .cfs
                .iter()
                .find(|f| f.layer_instance == root_idx)
                .map(|f| &f.filter)
                .filter(|f| !f.is_identity());
            if effect.is_none() && cf.is_none() {
                out.push(inst);
                out.extend(children);
                if close < end {
                    out.push(src[close]);
                }
            } else if let Some((begin, img_inst)) = self.bake_filtered_layer(
                inst,
                children,
                effect,
                cf,
                images,
                atlas,
                timer.as_deref_mut(),
            ) {
                out.push(begin);
                out.push(img_inst);
                out.push(Instance::end_layer());
            }
            i = (close + 1).min(end);
        }
        out
    }

    fn bake_filtered_layer(
        &mut self,
        mut begin: Instance,
        mut children: Vec<Instance>,
        effect: Option<&RenderEffectChain>,
        cf: Option<&ColorFilter>,
        images: &mut rune_image::pixels::ImageAtlas,
        atlas: &mut rune_text::Atlas,
        timer: Option<&mut OffscreenTimer>,
    ) -> Option<(Instance, Instance)> {
        let [rx, ry, rw, rh] = begin.rect;
        let pad = effect.map_or([0.0; 4], |chain| {
            let b = chain.output_bounds([0.0, 0.0, 0.0, 0.0]);
            [(-b[0]).max(0.0), (-b[1]).max(0.0), b[2].max(0.0), b[3].max(0.0)]
        });
        let x0 = (rx - pad[0]).floor() as i32;
        let y0 = (ry - pad[1]).floor() as i32;
        let x1 = (rx + rw + pad[2]).ceil() as i32;
        let y1 = (ry + rh + pad[3]).ceil() as i32;
        let lw = (x1 - x0).max(0) as u32;
        let lh = (y1 - y0).max(0) as u32;
        if lw == 0 || lh == 0 || lw > 4096 || lh > 4096 {
            return None;
        }
        let (dx, dy) = (-(x0 as f32), -(y0 as f32));
        for c in &mut children {
            c.translate(dx, dy);
        }
        self.renderer.upload_images(self.device, self.queue, images);
        let target = Offscreen::new(self.device, lw, lh);
        let sub = self.renderer.render_instances_to_offscreen_timed(
            self.device,
            self.queue,
            &target,
            atlas,
            &children,
            [0.0; 4],
            timer,
        );
        *self.cpu_ms += sub.report.cpu_record_ms;
        if let Some(g) = sub.report.gpu_ms {
            *self.gpu_ms += g;
            *self.saw_gpu_ms = true;
        }
        let mut px = sub.pixels;
        if let Some(chain) = effect {
            px = chain.apply_rgba_premul_u8(&px, lw, lh, self.srgb_blend);
        }
        if let Some(filter) = cf {
            // Match `rune-cpu-boot`'s `ColorFilter::apply_bgra_premul_u8` channel math.
            for p in px.chunks_exact_mut(4) {
                let c = filter.apply_premul(
                    [
                        f32::from(p[0]) / 255.0,
                        f32::from(p[1]) / 255.0,
                        f32::from(p[2]) / 255.0,
                        f32::from(p[3]) / 255.0,
                    ],
                    self.srgb_blend,
                );
                p[0] = (c[0].clamp(0.0, 1.0) * 255.0).round() as u8;
                p[1] = (c[1].clamp(0.0, 1.0) * 255.0).round() as u8;
                p[2] = (c[2].clamp(0.0, 1.0) * 255.0).round() as u8;
                p[3] = (c[3].clamp(0.0, 1.0) * 255.0).round() as u8;
            }
        }
        premul_to_straight_rgba(&mut px, false, true);
        let pixels = Pixels::from_rgba(lw, lh, px);
        let placed = images.place(&pixels, [lw as f32, lh as f32])?;
        let rect = [x0 as f32, y0 as f32, lw as f32, lh as f32];
        begin.rect = rect;
        let img_inst = Instance {
            rect,
            radii: [0.0; 4],
            fill: [0.0, 0.0, 0.0, 1.0],
            border: [0.0; 4],
            params: [placed.page as f32, KIND_IMAGE, placed_image_flags(&placed) as f32, 1.0],
            uv: placed.rect.map(|v| v as f32),
            clip: NO_CLIP,
            fade: [0; 4],
        };
        Some((begin, img_inst))
    }
}

fn find_layer_end(src: &[Instance], open: usize, end: usize) -> usize {
    let mut depth = 0usize;
    for (idx, inst) in src.iter().enumerate().take(end).skip(open) {
        match inst.kind() {
            Some(Kind::Layer) => depth += 1,
            Some(Kind::LayerEnd) => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return idx;
                }
            }
            _ => {}
        }
    }
    end
}
