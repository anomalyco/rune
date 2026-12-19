//! The frame a GPU thread draws once, offscreen, for a window that opened on the CPU, before
//! the window goes to the GPU (`win32::handover`, `linux::handover`): what the GPU's first frame
//! would make on the app's thread (the pipelines its layers' formats need, its layers' targets,
//! the staging space, the instance buffer) is made there instead.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::render::{Gpu, Renderer};

/// Scrubbed CPU frame payload prepared on the UI thread for the GPU handover warm frame:
/// `Kind::BackdropBlur` records are scrubbed to transparent `KIND_RECT` so `warm_frame_prepared`
/// warms only backdrop-blur pipelines without allocating `Backdrop` or `Pyramid` GPU textures.
#[derive(Default)]
#[doc(hidden)] pub struct WarmInstances {
    #[doc(hidden)] pub instances: Vec<crate::render::Instance>,
    #[doc(hidden)] pub has_backdrop_blur: bool,
    #[doc(hidden)] pub has_backdrop_filter: bool,
}

/// On the GPU thread, before the hand-over: the renderer draws the window's latest scrubbed CPU
/// frame once, into a target of the swap chain's format, and waits for the GPU. Its first frame's
/// costs are paid here, so the hand-over frame on the app's thread costs what a frame does: the
/// pipelines its layers' formats need, its layers' targets (the hand-over frame's layers are the
/// latest frame's, or nearly), the staging space and the instance buffer. Its own target goes as
/// soon as the GPU is done with it. Backdrop blurs are warmed pipeline-only after `target.destroy()`
/// so the warm frame never pins `Backdrop` or `Pyramid` textures in `gpu-allocator` blocks. The
/// atlas is an empty one: the glyphs land with the hand-over frame's own prepare.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn ensure_normal_thread_priority() {
    use rune_win32::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_NORMAL};
    // SAFETY: pseudo-handle for the calling `rune-gpu-window` handover thread.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_NORMAL) };
}

#[doc(hidden)] pub fn warm_frame_prepared(
    gpu: &Gpu,
    renderer: &mut Renderer,
    format: rune_gpu::TextureFormat,
    srgb: bool,
    size: (u32, u32),
    warmed: &WarmInstances,
) {
    #[cfg(target_os = "windows")]
    ensure_normal_thread_priority();
    renderer.set_format(&gpu.device, format);
    renderer.set_srgb_blend(srgb);
    debug_assert_eq!(renderer.format(), format);
    // Warm pipelines, staging, and instance buffers into a tiny `<= 8x8` offscreen target
    // (<= 256 B) instead of allocating a full-window 16.4 MiB throwaway texture and blocking
    // `rune-gpu-window` on `PollType::wait_indefinitely()`. Dropping `target` without
    // `.destroy()` lets wgpu reclaim it asynchronously when the warm pass retires.
    let warm_size = (size.0.clamp(1, 8), size.1.clamp(1, 8));
    let target = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("rune warm frame"),
        size: rune_gpu::Extent3d { width: warm_size.0, height: warm_size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    let mut atlas = crate::text::Atlas::new();
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &warmed.instances, warm_size);
    renderer.draw(&mut enc, &view, [0.0; 4]);
    renderer.submit(&gpu.queue, enc);
    drop((view, target));
    rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::Poll).ok();
    if warmed.has_backdrop_blur {
        renderer.core.warm_backdrop_blur_pipelines(&gpu.device, warmed.has_backdrop_filter);
    }
    renderer.clear_layer_cache_tags();
}

/// Test helper that scrubs `instances` and runs [`warm_frame_prepared`].
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn warm_frame(
    gpu: &Gpu,
    renderer: &mut Renderer,
    format: rune_gpu::TextureFormat,
    srgb: bool,
    size: (u32, u32),
    instances: &[crate::render::Instance],
) {
    let warmed = scrub_instances(instances);
    warm_frame_prepared(gpu, renderer, format, srgb, size, &warmed);
}

/// A CPU frame's instances as the warm frame draws them: what reads the app's own state (an
/// image's slot, a glyph's atlas page, a compositor's effect) or would allocate transient
/// full-panel backdrop textures (`Kind::BackdropBlur`) draws as a plain box, so the frame needs
/// nothing but the renderer while recording backdrop-blur pipeline warmup flags.
/// With startup spans on, the first copy (the one made as the GPU thread starts) is timed:
/// `startup.gpu.warm_copy`, on the app's thread.
#[doc(hidden)] pub fn warm_instances(
    instances: &[crate::render::Instance],
) -> WarmInstances {
    const COPY: (&str, &str) = ("startup.gpu.warm_copy.begin", "startup.gpu.warm_copy.end");
    static TIMED: AtomicBool = AtomicBool::new(false);
    let first = crate::marks::spans_on() && !TIMED.swap(true, Ordering::Relaxed);
    let begin = first.then(crate::time::now);
    let warmed = scrub_instances(instances);
    crate::marks::span_end(begin, COPY);
    warmed
}

fn scrub_instances(instances: &[crate::render::Instance]) -> WarmInstances {
    use crate::render::{BACKDROP_FILTER_PARAM, KIND_RECT, Kind};
    let scrub_to_rect = |i: &mut crate::render::Instance| {
        let sid = i.spatial_id();
        i.params[1] = KIND_RECT;
        if sid != 0 {
            *i = i.with_spatial_id(sid);
        }
    };
    let mut has_backdrop_blur = false;
    let mut has_backdrop_filter = false;
    let instances = instances
        .iter()
        .map(|i| {
            let mut i = *i;
            match i.kind() {
                Some(Kind::Image) => scrub_to_rect(&mut i),
                Some(Kind::Effect) => {
                    scrub_to_rect(&mut i);
                    i.fill = [0.0, 0.0, 0.0, i.fill[3]];
                    i.border = [0.0; 4];
                }
                Some(Kind::BackdropBlur) => {
                    has_backdrop_blur = true;
                    if i.params[2] == BACKDROP_FILTER_PARAM {
                        has_backdrop_filter = true;
                    }
                    scrub_to_rect(&mut i);
                    i.fill = [0.0; 4];
                    i.border = [0.0; 4];
                }
                Some(Kind::Glyph) => i.params[2] = 0.0,
                _ => {}
            }
            i
        })
        .collect();
    WarmInstances { instances, has_backdrop_blur, has_backdrop_filter }
}

#[cfg(test)]
mod tests {
    use super::{warm_frame, warm_instances};
    use crate::Color;
    use crate::render::{
        BACKDROP_FILTER_PARAM, Gpu, Instance, KIND_BACKDROP_BLUR, KIND_EFFECT, KIND_RECT,
        NO_CLIP, OFFSCREEN_FORMAT, Renderer,
    };
    use bytemuck::Zeroable;

    #[test]
    fn warm_instances_scrubs_effect_fallback_payload() {
        let (packed, bw) = Instance::pack_effect_fallback(Color::WHITE, 2.0, Color::BLACK);
        let fx = Instance {
            rect: [0.0, 0.0, 32.0, 32.0],
            fill: [packed[0], packed[1], packed[2], 0.75],
            border: [1.0, 0.0, 0.2, bw],
            params: [0.0, KIND_EFFECT, 0.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        };
        let warmed = warm_instances(&[fx]);
        assert!(!warmed.has_backdrop_blur);
        assert!(!warmed.has_backdrop_filter);
        assert_eq!(warmed.instances[0].params[1], KIND_RECT);
        assert_eq!(warmed.instances[0].fill, [0.0, 0.0, 0.0, 0.75]);
        assert_eq!(warmed.instances[0].border, [0.0; 4]);
    }

    #[test]
    fn warm_instances_scrubs_backdrop_blur_and_records_filter_flag() {
        let plain = Instance {
            rect: [10.0, 10.0, 120.0, 80.0],
            fill: [0.2, 0.3, 0.4, 0.9],
            border: [1.0, 1.0, 1.0, 1.0],
            params: [12.0, KIND_BACKDROP_BLUR, 0.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        };
        let w_plain = warm_instances(&[plain]);
        assert!(w_plain.has_backdrop_blur);
        assert!(!w_plain.has_backdrop_filter);
        assert_eq!(w_plain.instances[0].params[1], KIND_RECT);
        assert_eq!(w_plain.instances[0].fill, [0.0; 4]);
        assert_eq!(w_plain.instances[0].border, [0.0; 4]);

        let filtered = Instance {
            params: [12.0, KIND_BACKDROP_BLUR, BACKDROP_FILTER_PARAM, 1.0],
            ..plain
        };
        let w_filt = warm_instances(&[plain, filtered]);
        assert!(w_filt.has_backdrop_blur);
        assert!(w_filt.has_backdrop_filter);
        assert_eq!(w_filt.instances[1].params[1], KIND_RECT);
        assert_eq!(w_filt.instances[1].fill, [0.0; 4]);
        assert_eq!(w_filt.instances[1].border, [0.0; 4]);
    }

    #[test]
    fn warm_frame_warms_backdrop_blur_pipelines_without_allocating_textures() {
        let Some(gpu) = Gpu::test_headless_or_noop() else { return };
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let instances = [
            Instance {
                rect: [0.0, 0.0, 256.0, 256.0],
                fill: [0.1, 0.2, 0.3, 1.0],
                params: [0.0, KIND_RECT, 0.0, 1.0],
                clip: NO_CLIP,
                ..Instance::zeroed()
            },
            Instance {
                rect: [16.0, 16.0, 180.0, 140.0],
                fill: [0.0, 0.0, 0.0, 1.0],
                params: [12.0, KIND_BACKDROP_BLUR, BACKDROP_FILTER_PARAM, 1.0],
                clip: NO_CLIP,
                ..Instance::zeroed()
            },
        ];
        rune_render_core::backdrop_blur::register_backdrop_blur();
        warm_frame(&gpu, &mut renderer, OFFSCREEN_FORMAT, true, (256, 256), &instances);
        assert!(
            renderer.core.backdrops.is_empty(),
            "warm_frame must not allocate pooled Backdrop copy textures",
        );
        assert!(
            renderer.core.backdrop_blur.is_none(),
            "warm_frame must not allocate BackdropBlur pyramid/stand-in textures",
        );
    }

    #[test]
    fn warm_instances_preserves_spatial_id_when_scrubbing() {
        use crate::render::{KIND_IMAGE, Kind};
        let mk = |kind: f32, sid: u16| {
            Instance {
                rect: [0.0, 0.0, 16.0, 16.0],
                fill: [1.0, 0.5, 0.25, 0.8],
                border: [0.1, 0.2, 0.3, 0.4],
                params: [0.0, kind, 0.0, 1.0],
                clip: NO_CLIP,
                ..Instance::zeroed()
            }
            .with_spatial_id(sid)
        };
        let warmed = warm_instances(&[mk(KIND_IMAGE, 3), mk(KIND_EFFECT, 7), mk(KIND_BACKDROP_BLUR, 12)]);
        for (inst, sid) in warmed.instances.iter().zip([3u16, 7, 12]) {
            assert_eq!(inst.kind(), Some(Kind::Rect));
            assert_eq!(inst.spatial_id(), sid);
        }
        assert!(warmed.has_backdrop_blur);
    }
}
