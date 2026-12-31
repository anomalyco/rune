//! Desktop [`Host`] inspection accessors and offscreen GPU fallback renderer used by
//! `crate::tooling::inspect_socket::desktop_host`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune_core::fx::FxHashMap;
use winit::event_loop::ActiveEventLoop;

use crate::frame::host_step::{create_frame_encoder, draw_ui, prepare_gpu_resources};
use crate::frame::surface_stats::SurfaceCounts;
use crate::overlay::runtime_hooks::shell_presenters::{
    FileDialogPresenter, NativeMenuGuard, PopupMenuPresenter,
};
use crate::render::Gpu;
use crate::runtime::{AppDriver, RuntimeCore};
use crate::time::Instant;
use super::inspect_state::HostInspectState;
use crate::window::DriverBridge;

use super::super::surface::{LoopFrame, TimerFrame, Win, max_surface_dim};
use super::{CompositorFrame, Host};

#[doc(hidden)] pub use super::tooling_hooks::InspectBridge;

/// Grace period before an awaited frame or `snap` on an apparently uncovered window falls back to
/// offscreen GPU rendering (for example when the desktop is locked or display-link ticks stall).
#[doc(hidden)] pub const OFFSCREEN_FALLBACK_DELAY: Duration = Duration::from_millis(250);

/// Disjoint non-runtime fields of [`Host`] lent alongside `(RuntimeCore, AppDriver)` while
/// dispatching one synthetic `--inspect-socket` input event.
#[doc(hidden)] pub struct InspectHostParts<'a> {
    #[doc(hidden)] pub key: &'a str,
    #[doc(hidden)] pub last_down: &'a mut (f32, f32),
    #[doc(hidden)] pub drag_target: &'a mut Option<(f32, f32)>,
    #[doc(hidden)] pub file_dialog: &'a mut dyn FileDialogPresenter,
    #[doc(hidden)] pub popup: &'a mut dyn PopupMenuPresenter,
    #[doc(hidden)] pub menus: &'a dyn NativeMenuGuard,
}

#[doc(hidden)] pub struct CachedTarget {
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
#[doc(hidden)] pub struct OffscreenFallbackCache {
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
                usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
                    | rune_gpu::TextureUsages::COPY_SRC,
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

    #[doc(hidden)] pub fn retain_keys(&mut self, live_keys: &[String]) {
        self.targets
            .retain(|k, _| live_keys.iter().any(|live| live == k));
    }

    #[doc(hidden)] pub fn clear(&mut self) {
        self.targets.clear();
    }
}

/// Marks a live window surface non-quiet and touched so the next draw cannot be skipped as a
/// quiet timer no-op or loop-only frame.
fn mark_inspect_surface_dirty(timer_frame: &mut TimerFrame, loop_frame: &mut LoopFrame) {
    timer_frame.no_longer_quiet();
    loop_frame.touched();
}

impl Host {
    #[inline]
    #[doc(hidden)] pub fn inspect_key(&self) -> &str {
        self.native_handle.key()
    }

    #[inline]
    #[doc(hidden)] pub fn inspect_is_finished(&self) -> bool {
        self.life.finished()
    }

    #[inline]
    #[doc(hidden)] pub fn inspect_is_shown(&self) -> bool {
        self.shown_win().is_some()
    }

    #[inline]
    #[doc(hidden)] pub fn inspect_has_win(&self) -> bool {
        self.win.is_some()
    }

    #[inline]
    #[doc(hidden)] pub fn inspect_input_denied(&self) -> bool {
        self.options.is_inspect_input_denied()
    }

    #[inline]
    #[doc(hidden)] pub fn inspect_rt(&self) -> &RuntimeCore {
        self.app.rt()
    }

    #[inline]
    #[doc(hidden)] pub fn inspect_rt_mut(&mut self) -> &mut RuntimeCore {
        self.app.rt_mut()
    }

    #[inline]
    #[doc(hidden)] pub fn inspect_with_driver(
        &mut self,
        f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver),
    ) {
        self.app.with_driver(f);
    }

    #[inline]
    #[doc(hidden)] pub fn inspect_flush_clipboard(&mut self) {
        self.clipboard.flush_core(self.app.rt_mut());
    }

    #[inline]
    #[doc(hidden)] pub fn inspect_cancel_frame_captures(&mut self, error: crate::CaptureError) {
        self.app.frame_capture_cancel(error);
    }

    #[inline]
    #[doc(hidden)] pub fn inspect_surface_totals(&self) -> SurfaceCounts {
        self.meter.totals()
    }

    #[inline]
    #[doc(hidden)] pub fn inspect_meter_shared(&self) -> Arc<Mutex<crate::SurfaceStats>> {
        self.meter.shared()
    }

    #[inline]
    #[doc(hidden)] pub fn inspect_state(&self) -> &HostInspectState {
        &self.inspect
    }

    #[inline]
    #[doc(hidden)] pub fn inspect_state_mut(&mut self) -> &mut HostInspectState {
        &mut self.inspect
    }

    #[inline]
    #[doc(hidden)] pub fn inspect_rt_and_state_mut(&mut self) -> (&RuntimeCore, &mut HostInspectState) {
        (self.app.rt(), &mut self.inspect)
    }

    #[inline]
    #[doc(hidden)] pub fn inspect_rt_mut_and_state(&mut self) -> (&mut RuntimeCore, &HostInspectState) {
        (self.app.rt_mut(), &self.inspect)
    }

    /// Total frames presented by this native window host (swapchain + offscreen fallback).
    #[doc(hidden)] pub fn inspect_presented_frame(&self) -> u64 {
        self.meter
            .totals()
            .presents
            .saturating_add(self.inspect.offscreen_presents())
    }

    /// Whether this window has presented at least one frame and is currently resting with no
    /// pending animation, dirty commit, input, readback, or virtual clock step.
    #[doc(hidden)] pub fn inspect_is_idle(&self) -> bool {
        let rt = self.app.rt();
        self.inspect_presented_frame() > 0
            && self.idle
            && !self.app.compositor_animating()
            && !rt.animating
            && !rt.stale()
            && !rt.has_pending_input()
            && !rt.has_pending_clipboard()
            && !rt.has_pending_frame_captures()
            && !rt.has_pending_after_presented()
            && !self.inspect.has_pending_virtual_dt()
            && self.win.as_ref().is_none_or(Win::rests)
    }

    /// Whether this window is currently hidden, covered, occluded, or minimized so its swapchain
    /// may not present frames on demand.
    #[doc(hidden)] pub fn inspect_is_occluded(&self) -> bool {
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
    #[doc(hidden)] pub fn inspect_can_offscreen_render(&self) -> bool {
        !self.life.finished() && !self.gpu_loss_failed() && self.gpu.is_some()
    }

    /// Physical pixel dimensions `(width, height)` for offscreen capture and live recording.
    #[doc(hidden)] pub fn inspect_pixel_size(&self) -> Option<(u32, u32)> {
        let max_dim = self.gpu.as_ref().map_or(8192, |(gpu, _)| {
            gpu.device.limits().max_texture_dimension_2d.max(1)
        });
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

    #[inline]
    #[doc(hidden)] pub fn inspect_set_color_scheme(&mut self, scheme: crate::ColorScheme) {
        self.set_color_scheme(scheme);
    }

    /// Whether this window is currently shown and owns OS foreground/keyboard focus.
    ///
    /// On Windows this checks `GetForegroundWindow()` against the live `HWND` so a skipped or
    /// denied `SetForegroundWindow` call is never reported as active.
    #[doc(hidden)] pub fn inspect_is_foreground(&self) -> bool {
        let Some(w) = self.shown_win() else {
            return false;
        };
        #[cfg(target_os = "windows")]
        {
            crate::platform::win32::is_foreground_window(&w.window)
        }
        #[cfg(target_os = "macos")]
        {
            if let Some(panel) = &w.native.panel {
                return panel.is_key();
            }
            w.window.has_focus()
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        {
            w.window.has_focus()
        }
    }

    /// Shows and requests focus for this window, returning whether it currently owns foreground
    /// focus after the request.
    #[inline]
    #[doc(hidden)] pub fn inspect_show_and_focus(&mut self, event_loop: &ActiveEventLoop) -> bool {
        self.native_handle.clear_vanish_snapshot();
        #[cfg(target_os = "macos")]
        self.sync_macos_panel_input();
        if let Some(w) = &mut self.win {
            w.show(true);
        }
        self.focus(event_loop);
        self.inspect_is_foreground()
    }

    #[inline]
    #[doc(hidden)] pub fn inspect_quit_exit(&mut self, event_loop: &ActiveEventLoop) {
        self.quit_from(event_loop, crate::quit::After::Exit);
    }

    /// Wakes a live window host for a synthetic inspector mutation, clearing any frame hold and
    /// marking its surface non-quiet and touched so the next draw cannot be skipped as a quiet no-op.
    #[doc(hidden)] pub fn inspect_request_redraw(&mut self) {
        self.reset_frame_hold();
        if let Some(w) = &mut self.win {
            mark_inspect_surface_dirty(&mut w.timer_frame, &mut w.loop_frame);
            w.request_redraw();
        }
    }

    #[doc(hidden)] pub fn inspect_resize_limits(&self) -> (f64, u32) {
        let scale = self.win.as_ref().map_or_else(
            || f64::from(self.app.rt().window_scale()),
            |w| w.window.scale_factor(),
        );
        let max_physical = max_surface_dim(self.gpu.as_ref().map(|(gpu, _)| &**gpu));
        (scale, max_physical)
    }

    /// Applies an already-clamped logical resize target to this window, updating the drawable
    /// immediately on synchronous platforms (Wayland) or updating the runtime viewport directly
    /// otherwise.
    #[doc(hidden)] pub fn inspect_apply_resize(&mut self, target: (f32, f32), redraw: bool) {
        let applied = self
            .win
            .as_ref()
            .and_then(|w| crate::window::chrome::request_inner_size(&w.window, target));
        #[cfg(not(target_os = "macos"))]
        if let Some(phys) = applied {
            self.apply_immediate_resize(phys, redraw);
            return;
        }
        #[cfg(target_os = "macos")]
        let _ = (applied, redraw);
        let scale = self.app.rt().window_scale();
        self.app.rt_mut().set_viewport(target, scale);
    }

    #[doc(hidden)] pub fn inspect_with_dispatch_parts(
        &mut self,
        f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver, &mut InspectHostParts<'_>),
    ) {
        let mut parts = InspectHostParts {
            key: self.native_handle.key(),
            last_down: &mut self.inspect.last_down,
            drag_target: &mut self.inspect.drag_target,
            file_dialog: &mut self.file_dialog,
            popup: &mut self.popup,
            menus: &self.menus,
        };
        self.app
            .with_driver(&mut |rt, driver| f(rt, driver, &mut parts));
    }

    /// Steps this host, renders one full frame into a cached offscreen GPU target matching
    /// `renderer`'s pipeline format, completes any queued `frame_captures` off the UI thread, and
    /// advances `self.inspect.offscreen_presents`.
    #[doc(hidden)] pub fn inspect_render_offscreen(
        &mut self,
        cache: &mut OffscreenFallbackCache,
        now: Instant,
    ) -> bool {
        render_inspect_offscreen_frame(self, cache, now)
    }
}

fn render_inspect_offscreen_frame(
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

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub const CPU_MAX_SURFACE_DIM: u32 = super::super::surface::CPU_MAX_SURFACE_DIM;

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn test_mark_surface_dirty_clears_quiet_and_touches() {
    use super::super::surface::TouchKind;
    let mut timer_frame = TimerFrame::default();
    timer_frame.asked_quiet_app();
    let mut loop_frame = LoopFrame::default();
    assert!(loop_frame.is_untouched());
    mark_inspect_surface_dirty(&mut timer_frame, &mut loop_frame);
    assert!(
        !timer_frame.take_quiet(),
        "inspector redraw must clear quiet timer state"
    );
    assert_eq!(loop_frame.take_touch(), TouchKind::Other);
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn test_apply_immediate_resize(
    rt: &mut RuntimeCore,
    phys: (u32, u32),
    scale: f32,
    resize: impl FnMut((u32, u32)) -> (bool, (u32, u32)),
) -> bool {
    let mut frame_move = None;
    super::stepping::apply_immediate_resize(rt, &mut frame_move, phys, scale, resize)
}
