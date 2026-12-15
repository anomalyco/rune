//! Offscreen GPU fallback rendering for `--inspect-socket` commands targeting covered, occluded,
//! minimized, or screen-locked native windows.

use std::sync::Arc;
use std::time::Duration;

use crate::frame::host_step::{create_frame_encoder, draw_ui, prepare_gpu_resources};
use crate::render::Gpu;
use crate::time::Instant;
use crate::window::DriverBridge;
use crate::window::host::{CompositorFrame, Host};
use rune_core::fx::FxHashMap;

/// Grace period before an awaited frame or `snap` on an apparently uncovered window falls back to
/// offscreen GPU rendering (for example when the desktop is locked or display-link ticks stall).
pub(super) const OFFSCREEN_FALLBACK_DELAY: Duration = Duration::from_millis(250);

struct CachedTarget {
    gpu_ptr: usize,
    size: (u32, u32),
    format: rune_gpu::TextureFormat,
    texture: rune_gpu::Texture,
    view: rune_gpu::TextureView,
}

/// Event-loop-owned cache of offscreen fallback textures keyed by window key so repeated occluded
/// captures reuse GPU textures without reallocation and drop cleanly on shutdown. Keys are this
/// app's own window keys (trusted internal keys), so the map hashes with Fx.
#[derive(Default)]
pub(super) struct OffscreenFallbackCache {
    targets: FxHashMap<String, CachedTarget>,
}

impl OffscreenFallbackCache {
    fn ensure(
        &mut self,
        key: &str,
        gpu: &Arc<Gpu>,
        size: (u32, u32),
        format: rune_gpu::TextureFormat,
    ) -> &CachedTarget {
        let gpu_ptr = Arc::as_ptr(gpu).addr();
        let create = || {
            let texture = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
                label: Some("inspect offscreen fallback"),
                size: rune_gpu::Extent3d {
                    width: size.0,
                    height: size.1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: rune_gpu::TextureDimension::D2,
                format,
                usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let view = texture.create_view(&Default::default());
            CachedTarget {
                gpu_ptr,
                size,
                format,
                texture,
                view,
            }
        };
        // A stale target is replaced in place, so a resize or GPU swap keeps the key's `String`
        // instead of allocating a new one only for `insert` to drop it.
        match self.targets.get_mut(key) {
            Some(t) if t.gpu_ptr != gpu_ptr || t.size != size || t.format != format => {
                *t = create();
            }
            Some(_) => {}
            None => {
                self.targets.insert(key.to_owned(), create());
            }
        }
        &self.targets[key]
    }

    pub(super) fn retain_keys(&mut self, live_keys: &[String]) {
        self.targets.retain(|k, _| live_keys.iter().any(|live| live == k));
    }

    pub(super) fn clear(&mut self) {
        self.targets.clear();
    }
}

impl Host {
    /// Whether this window is currently hidden, covered, occluded, or minimized so its swapchain
    /// may not present frames on demand.
    pub(super) fn is_occluded_for_inspect(&self) -> bool {
        let Some(l) = self.win.as_ref() else {
            return true;
        };
        if !self.life.shown() || !self.life.uncovered() || l.minimized() {
            return true;
        }
        #[cfg(target_os = "macos")]
        if l.natively_occluded() {
            return true;
        }
        false
    }

    /// Whether this host has a live GPU and renderer capable of rendering an offscreen fallback
    /// frame while the OS window is covered, occluded, or screen-locked.
    pub(super) fn can_offscreen_render(&self) -> bool {
        !self.life.finished() && !self.gpu_loss_failed() && self.gpu.is_some()
    }

    /// Physical pixel dimensions `(width, height)` for offscreen capture and live recording.
    pub(super) fn inspect_pixel_size(&self) -> Option<(u32, u32)> {
        let max_dim = self
            .gpu
            .as_ref()
            .map_or(8192, |(gpu, _)| gpu.device.limits().max_texture_dimension_2d.max(1));
        if let Some(l) = self.win.as_ref()
            && l.config.width > 0
            && l.config.height > 0
        {
            return Some((l.config.width.min(max_dim), l.config.height.min(max_dim)));
        }
        let (vw, vh) = self.app.rt().window_viewport();
        let scale = self.app.rt().window_scale().max(1.0);
        let w = (vw * scale).round().clamp(1.0, max_dim as f32) as u32;
        let h = (vh * scale).round().clamp(1.0, max_dim as f32) as u32;
        if w > 0 && h > 0 { Some((w, h)) } else { None }
    }
}

/// Steps `host`, renders one full frame into a cached offscreen GPU target matching `renderer`'s
/// pipeline format, completes any queued `frame_captures` off the UI thread, and advances
/// `host.inspect.offscreen_presents`.
pub(super) fn render_inspect_offscreen_frame(
    host: &mut Host,
    cache: &mut OffscreenFallbackCache,
    now: Instant,
) -> bool {
    if host.life.finished() || host.poll_gpu_loss() || host.gpu.is_none() {
        return false;
    }
    let Some(size) = host.inspect_pixel_size() else {
        return false;
    };
    let key = host.native_handle.key().to_owned();

    host.app.rt_mut().host.window_resting = true;
    let (animating, dt) = if let Some(vdt) = host.take_virtual_dt() {
        host.clock.hold(now);
        (host.app.frame(vdt) && host.has_pending_virtual_dt(), vdt)
    } else {
        let compositing = host.app.compositor_animating();
        host.app.clock_advance(&mut host.clock, now, compositing)
    };
    host.idle = !animating;
    host.clipboard.flush_core(host.app.rt_mut());

    if let Some(l) = host.win.as_mut() {
        l.damage.reset();
        crate::window::Presented::invalidate(&mut l.presented);
    }

    let Some((gpu, renderer)) = host.gpu.as_mut() else {
        return false;
    };
    let format = renderer.format();
    let target = cache.ensure(&key, gpu, size, format);
    prepare_gpu_resources(renderer, gpu, host.app.rt_mut(), size, false);

    let mut encoder = create_frame_encoder(gpu);
    if host.app.has_compositor() {
        let _comp_animating = host.app.render_compositor(CompositorFrame {
            device: &gpu.device,
            queue: &gpu.queue,
            encoder: &mut encoder,
            target: &target.view,
            format,
            size,
            dt,
            update_ms: 0.0,
            ui: renderer,
        });
    } else {
        let rt = host.app.rt_mut();
        let clear = rt.clear_color_for([size.0 as f32, size.1 as f32]);
        draw_ui(renderer, gpu, &mut encoder, &target.view, rt, size, clear);
    }

    let captures = host.app.rt_mut().take_frame_captures();
    let capture_batch = if !captures.is_empty() {
        let scale = host.app.rt().env.scale;
        crate::frame::capture::encode_gpu_captures(
            &gpu.device,
            &mut encoder,
            &target.texture,
            true,
            format,
            host.app.rt().srgb_blend(),
            size,
            scale,
            captures,
            &mut |id, res| host.frame_capture.send(id, res),
        )
    } else {
        None
    };

    let _ = renderer.submit(&gpu.queue, encoder);
    if let Some(batch) = capture_batch {
        batch.spawn_native(Arc::clone(gpu), host.frame_capture.sink());
    }

    let _present_count = host.inspect.record_offscreen_present();
    {
        let rt = host.app.rt_mut();
        for id in rt.take_after_presented() {
            rt.answer_after_presented(id, crate::PresentedOutcome::Presented(None));
        }
    }
    true
}