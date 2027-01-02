//! An overlay's GPU surface: making it (and the device, for the first), resizing it, and
//! dropping it with the native window's owners.

use super::*;
use crate::machine::Effects;

#[path = "surface/attach.rs"]
mod attach;

/// What the overlay holds of its native window. On macOS, and for a Wayland layer or XWayland
/// surface, the window is made with its GPU surface; elsewhere it waits `Parked` for one, as it
/// does on X11 once a hidden overlay gives its GPU back.
///
/// `announced`: `on_created` heard of the native window. Releasing the window's owners
/// (`Overlay::release`) clears it, so the next window made is announced; a hide that destroys a
/// Wayland surface without that release leaves it set.
#[doc(hidden)] pub enum Surface<L = Live, B = Backing> {
    /// No native window: none made yet, or released or destroyed since.
    None { announced: bool },
    /// The native window without a GPU surface.
    Parked { backing: B, announced: bool },
    /// The native window and its GPU surface.
    Live {
        live: L,
        announced: bool,
        /// Lazy `COPY_SRC` upgrade state preserving `CAMetalLayer.framebufferOnly` (AFBC).
        #[cfg(target_os = "macos")]
        copy_src: crate::window::MetalCopySrc,
    },
}

impl<L, B> Default for Surface<L, B> {
    fn default() -> Self { Surface::None { announced: false } }
}

#[derive(Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum SurfaceEvent<L = Live, B = Backing> {
    /// A window was made with its GPU surface, or a parked one got its surface. It holds no
    /// window then.
    Made(L),
    /// A window without a GPU surface waits: just made, given its GPU back, or its surface
    /// failed. It holds no other window then.
    Park(B),
    /// The live window and surface go: parked again, or a Wayland surface destroyed on hide.
    TakeLive,
    /// The parked window goes to be given a surface.
    TakeParked,
    /// `on_created` hears of the native window.
    Announce,
    /// The window's owners are released: the next window made is announced again.
    Release,
}

/// What leaves the overlay's hold, for the caller to keep or drop in its order.
#[derive(Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum SurfaceEffect<L = Live, B = Backing> {
    Live(L),
    Parked(B),
}

impl<L, B> Surface<L, B> {
    #[doc(hidden)] pub fn step(&mut self, event: SurfaceEvent<L, B>) -> Effects<SurfaceEffect<L, B>> {
        let announced = self.announced();
        match event {
            SurfaceEvent::Made(live) => {
                debug_assert!(matches!(self, Surface::None { .. }), "an overlay makes a window only while it holds none");
                *self = Surface::Live {
                    live,
                    announced,
                    #[cfg(target_os = "macos")]
                    copy_src: crate::window::MetalCopySrc::FramebufferOnly,
                };
            }
            SurfaceEvent::Park(backing) => {
                debug_assert!(matches!(self, Surface::None { .. }), "an overlay parks a window only while it holds none");
                *self = Surface::Parked { backing, announced };
            }
            SurfaceEvent::TakeLive if matches!(self, Surface::Live { .. }) => {
                let Surface::Live { live, .. } = std::mem::replace(self, Surface::None { announced }) else { unreachable!() };
                return Effects::one(SurfaceEffect::Live(live));
            }
            SurfaceEvent::TakeParked if matches!(self, Surface::Parked { .. }) => {
                let Surface::Parked { backing, .. } = std::mem::replace(self, Surface::None { announced }) else { unreachable!() };
                return Effects::one(SurfaceEffect::Parked(backing));
            }
            SurfaceEvent::TakeLive | SurfaceEvent::TakeParked => {}
            SurfaceEvent::Announce => match self {
                Surface::None { announced } | Surface::Parked { announced, .. } | Surface::Live { announced, .. } => *announced = true,
            },
            SurfaceEvent::Release => match std::mem::take(self) {
                Surface::Live { live, .. } => return Effects::one(SurfaceEffect::Live(live)),
                Surface::Parked { backing, .. } => return Effects::one(SurfaceEffect::Parked(backing)),
                Surface::None { .. } => {}
            },
        }
        Effects::none()
    }

    #[doc(hidden)] pub fn live(&self) -> Option<&L> {
        match self {
            Surface::Live { live, .. } => Some(live),
            _ => None,
        }
    }

    #[doc(hidden)] pub fn live_mut(&mut self) -> Option<&mut L> {
        match self {
            Surface::Live { live, .. } => Some(live),
            _ => None,
        }
    }

    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn copy_src(&self) -> Option<crate::window::MetalCopySrc> {
        match self {
            Surface::Live { copy_src, .. } => Some(*copy_src),
            _ => None,
        }
    }

    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn live_and_copy_src_mut(&mut self) -> Option<(&mut L, &mut crate::window::MetalCopySrc)> {
        match self {
            Surface::Live { live, copy_src, .. } => Some((live, copy_src)),
            _ => None,
        }
    }

    #[doc(hidden)] pub fn parked(&self) -> Option<&B> {
        match self {
            Surface::Parked { backing, .. } => Some(backing),
            _ => None,
        }
    }

    #[doc(hidden)] pub fn announced(&self) -> bool {
        match *self {
            Surface::None { announced } | Surface::Parked { announced, .. } | Surface::Live { announced, .. } => announced,
        }
    }

    #[doc(hidden)] pub fn announce(&mut self) { self.step(SurfaceEvent::Announce); }

    #[doc(hidden)] pub fn made(&mut self, live: L) { self.step(SurfaceEvent::Made(live)); }

    #[doc(hidden)] pub fn park(&mut self, backing: B) { self.step(SurfaceEvent::Park(backing)); }

    #[doc(hidden)] pub fn take_live(&mut self) -> Option<L> {
        match self.step(SurfaceEvent::TakeLive).into_iter().next() {
            Some(SurfaceEffect::Live(live)) => Some(live),
            _ => None,
        }
    }

    #[doc(hidden)] pub fn take_parked(&mut self) -> Option<B> {
        match self.step(SurfaceEvent::TakeParked).into_iter().next() {
            Some(SurfaceEffect::Parked(backing)) => Some(backing),
            _ => None,
        }
    }

    /// Everything it held: the next window made is announced again.
    #[doc(hidden)] pub fn release(&mut self) -> Option<SurfaceEffect<L, B>> {
        self.step(SurfaceEvent::Release).into_iter().next()
    }
}

impl Surface {
    /// The native window's backing, with a surface or parked.
    #[doc(hidden)] pub fn backing(&self) -> Option<&Backing> {
        match self {
            Surface::Live { live, .. } => Some(&live.backing),
            Surface::Parked { backing, .. } => Some(backing),
            Surface::None { .. } => None,
        }
    }
}

impl OverlayCore {
    #[doc(hidden)] pub fn rescale(&mut self, app: &mut dyn OverlayApp, gpu: &Gpu, scale: f32) {
        self.assert_no_live_frame_texture();
        let Some(live) = self.surface.live_mut() else { return };
        if (live.scale - scale).abs() < f32::EPSILON {
            #[cfg(target_os = "windows")]
            if let Some(w) = live.backing.window() {
                let hz = w
                    .current_monitor()
                    .and_then(|m| m.refresh_rate_millihertz())
                    .map(|mhz| mhz as f64 / 1000.0);
                let monitor = crate::platform::win32::vblank_clock::monitor_key_for_window(w);
                live.compositor_pace.on_display_changed(hz, monitor);
            }
            if (app.rt().window_scale() - scale).abs() > f32::EPSILON {
                app.rt_mut().set_viewport(self.at.size, scale);
                self.publish_screen_transform(app.rt());
                self.dirty = true;
            }
            return;
        }
        live.scale = scale;
        for effect in crate::window::frame_hold::step(&mut self.frame_hold, crate::window::FrameHoldEvent::Release) {
            match effect {
                crate::window::FrameHoldEffect::RequestRedraw => self.dirty = true,
            }
        }
        let max_dim = crate::window::max_surface_dim(Some(gpu));
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if let Backing::Layer(layer) = &mut live.backing {
            let layer_scale = layer.current_scale();
            layer.stage_scale_and_size(self.at.size, layer_scale);
            (live.config.width, live.config.height) = layer_scale.buffer_size(self.at.size, max_dim);
        } else {
            (live.config.width, live.config.height) = overlay_rescale_size(self.at.size, scale, max_dim);
        }
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        {
            (live.config.width, live.config.height) = overlay_rescale_size(self.at.size, scale, max_dim);
        }
        #[cfg(target_os = "macos")]
        if self.frame_latency.is_none()
            && let Some(latency) = live.backing.window().and_then(|w| crate::window::window_frame_latency_if_known(w))
        {
            live.config.desired_maximum_frame_latency = latency;
        }
        live.settle();
        // DX12 `configure` calls `ResizeBuffers` on the same swap chain, preserving its waitable
        // semaphore and count; on failure `surface_refused` -> `release` resets the slot.
        if let Err(error) = crate::window::configure(&live.surface, gpu, &live.config) {
            let msg = format!("could not resize its GPU surface: {error}");
            if self.is_terminal_gpu_policy() {
                self.latch_terminal_loss_latch(app, crate::render::loss_latch::GpuFailureKind::SurfaceFailed, msg);
            } else {
                self.surface_refused(app, msg);
            }
            return;
        }
        self.meter.configured();
        #[cfg(target_os = "macos")]
        {
            let _ = live.hidden_drawable.step(crate::window::HiddenDrawableEvent::Configured);
            live.hidden_drawable_drain.clear();
            crate::platform::macos::sync_contents_scale(&live.surface, scale);
        }
        #[cfg(target_os = "windows")]
        {
            let hz = live
                .backing
                .window()
                .and_then(|w| w.current_monitor())
                .and_then(|m| m.refresh_rate_millihertz())
                .map(|mhz| mhz as f64 / 1000.0);
            let monitor = live
                .backing
                .window()
                .map_or(
                    crate::platform::win32::vblank_clock::MonitorKey::PRIMARY,
                    |w| crate::platform::win32::vblank_clock::monitor_key_for_window(w),
                );
            live.compositor_pace.on_surface_reconfigured(hz, monitor);
        }
        live.reset_damage();
        if let Some(alpha) = &mut live.alpha {
            alpha.resize(&gpu.device, (live.config.width, live.config.height));
        }
        app.rt_mut().set_viewport(self.at.size, scale);
        self.publish_screen_transform(app.rt());
        self.dirty = true;
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        self.sync_window_backdrop(app.rt_mut(), false);
    }
}

/// Physical drawable size for a new overlay surface, each edge clamped to `1..=max_dim` (the
/// device's 2D texture limit, `window::max_surface_dim`) as a window's first surface is.
#[doc(hidden)] pub fn overlay_surface_size(size: (f32, f32), scale: f32, max_dim: u32) -> (u32, u32) {
    crate::window::drawable_size(None, ((size.0 * scale).round() as u32, (size.1 * scale).round() as u32), max_dim)
}

/// Physical drawable size for an overlay rescale, clamped to `1..=max_dim`.
#[doc(hidden)] pub fn overlay_rescale_size(size: (f32, f32), scale: f32, max_dim: u32) -> (u32, u32) {
    let max_dim = max_dim.max(1);
    let clamp = |v: f32| ((v * scale).round().max(1.0) as u32).clamp(1, max_dim);
    (clamp(size.0), clamp(size.1))
}

/// Records an overlay's settled GPU `RendererKind` and `RenderTier` from its attached adapter.
#[doc(hidden)] pub fn apply_attached_gpu_renderer(
    rt: &mut RuntimeCore,
    info: &rune_gpu::AdapterInfo,
) {
    rt.set_renderer_kind(crate::RendererKind::Gpu);
    rt.set_render_tier(Some(crate::render::render_tier_for_adapter(info)));
    if rune_gpu::present_policy::disables_spatial_nodes(info) {
        rt.set_spatial_nodes_enabled(false);
    }
    rt.set_gpu_adapter_info(Some(std::sync::Arc::new(info.clone())));
}

/// Records an overlay's settled Windows CPU layered `RendererKind` and `RenderTier`.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn apply_attached_cpu_renderer(rt: &mut RuntimeCore) {
    rt.set_renderer_kind(crate::RendererKind::Cpu);
    rt.set_render_tier(Some(crate::RenderTier::SoftwareCpu));
    rt.set_gpu_adapter_info(None);
}

/// Clears an overlay's settled `RenderTier` and custom element shader statuses once its native
/// surface or GPU renderer detaches, parks, fails, or closes.
#[doc(hidden)] pub fn clear_detached_render_tier(rt: &mut RuntimeCore) {
    rt.set_render_tier(None);
    rt.set_gpu_adapter_info(None);
    rt.reset_shader_statuses();
}

impl Drop for OverlayCore {
    fn drop(&mut self) {
        self.terminal_loss.disconnect_wake();
        // Only an overlay's own device detaches it: the latch is the app's, shared with a window
        // that may still be drawing, so an overlay with no device leaves it armed.
        if let Some(gpu) = self.gpu.as_ref() {
            self.terminal_loss.prepare_clean_gpu_drop(Some(gpu));
        }
        self.close_tokens();
        self.clear_screen_transform();
        self.drop_injected_pointers();
        *crate::sync::lock_unpoisoned(&self.shared.native) = Default::default();
        self.set_availability(Availability::Unavailable);
        self.release();
        // Drop the renderer before polling a shared device so finished work retires its
        // textures and buffers now without waiting on the UI thread.
        self.renderer.take();
        let shared = self.gpu.take().filter(|gpu| Arc::strong_count(gpu) > 1)
            .or_else(|| self.retire.take_gpu());
        if let Some(gpu) = shared && !gpu.is_lost() {
            rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::Poll).ok();
        }
    }
}

impl OverlayCore {
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn shrink_hidden_drawable(&mut self) {
        if self.shrink_hidden_drawable_internal(crate::window::HiddenDrawableEvent::Hide)
            && let Some(live) = self.surface.live_mut()
        {
            live.hidden_drawable_drain.record_busy_if_idle(crate::time::now());
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn shrink_hidden_drawable_internal(
        &mut self,
        event: crate::window::HiddenDrawableEvent,
    ) -> bool {
        let Some(live) = self.surface.live_mut() else { return false };
        let mut still_busy = live.hidden_drawable_drain.is_draining();
        for effect in live.hidden_drawable.step(event) {
            if effect == crate::window::HiddenDrawableEffect::Shrink {
                still_busy = crate::platform::macos::surface::release_hidden_drawable(&live.surface);
                if !still_busy {
                    live.hidden_drawable_drain.clear();
                }
            }
        }
        still_busy
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn arm_hidden_drawable_retire(&mut self, now: crate::time::Instant) {
        if self.retire.deadline().is_none() && let Some(gpu) = self.gpu.as_ref() {
            self.retire.retire_now(gpu, now);
        }
        let retire_armed = self.retire.deadline().is_some();
        let Some(live) = self.surface.live_mut() else { return };
        let shrunk = live.hidden_drawable == crate::window::HiddenDrawable::Shrunk;
        let surface = &live.surface;
        live.hidden_drawable_drain.schedule_after_busy(now, retire_armed, || {
            shrunk && crate::platform::macos::surface::release_hidden_drawable(surface)
        });
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn poll_hidden_drawable_drain(&mut self, now: crate::time::Instant, retired: bool) {
        if self.presence.drawing() {
            if let Some(live) = self.surface.live_mut() {
                live.hidden_drawable_drain.clear();
            }
            return;
        }
        let retry_needed = self.surface.live_mut().is_some_and(|live| {
            let due = retired || live.hidden_drawable_drain.is_due(now);
            if !live.hidden_drawable_drain.is_draining() || !due {
                return false;
            }
            if live.hidden_drawable != crate::window::HiddenDrawable::Shrunk {
                live.hidden_drawable_drain.clear();
                return false;
            }
            if crate::platform::macos::surface::release_hidden_drawable(&live.surface) {
                true
            } else {
                live.hidden_drawable_drain.clear();
                false
            }
        });
        if retry_needed {
            if self.retire.deadline().is_none() && let Some(gpu) = self.gpu.as_ref() {
                self.retire.retire_now(gpu, now);
            }
            if let Some(live) = self.surface.live_mut() {
                live.hidden_drawable_drain.record_busy(now);
            }
        }
    }

    #[inline]
    pub(crate) fn hidden_drawable_drain_deadline(&self) -> Option<crate::time::Instant> {
        #[cfg(target_os = "macos")]
        {
            self.surface.live().and_then(|l| l.hidden_drawable_drain.deadline())
        }
        #[cfg(not(target_os = "macos"))]
        {
            None
        }
    }

    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn restore_hidden_drawable(&mut self) {
        let _ = self.restore_hidden_drawable_internal();
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn restore_hidden_drawable_internal(&mut self) -> bool {
        let Some(live) = self.surface.live_mut() else { return false };
        live.hidden_drawable_drain.clear();
        let mut restored = false;
        for effect in live.hidden_drawable.step(crate::window::HiddenDrawableEvent::Wake) {
            if effect == crate::window::HiddenDrawableEffect::Restore {
                crate::platform::macos::surface::restore_hidden_drawable(
                    &live.surface,
                    live.config.width,
                    live.config.height,
                );
                restored = true;
            }
        }
        restored
    }

    /// Its surface refused a new configuration: the overlay hides and drops it, so wgpu never
    /// panics on its next drawable. The next show tries a new one.
    #[doc(hidden)] pub fn surface_refused(&mut self, app: &mut dyn OverlayApp, reason: String) {
        self.drain_tokens_none();
        self.hide(app);
        self.discard_after_presented_on_hide(app);
        self.fail_after_committed(app);
        self.release();
        clear_detached_render_tier(app.rt_mut());
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        app.rt_mut().clear_wayland_backdrop();
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        app.rt_mut().paint.set_windows_acrylic_materials(false);
        self.fail(app, reason);
    }

    /// Drops a Windows overlay swap chain whose waitable semaphore permanently lost a signal and
    /// immediately attaches a fresh swap chain + semaphore on the same backing window.
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn recreate_stalled_surface(&mut self, app: &mut dyn OverlayApp) {
        self.assert_no_live_frame_texture();
        let (window, scale) = {
            let Some(mut live) = self.surface.take_live() else { return };
            #[cfg(feature = "windows-system-material")]
            live.materials.teardown(live.handover.as_mut());
            live.compositor_pace.stop();
            live.slot.reset();
            let scale = live.scale;
            // Drop every owner of the old surface before leaving this block (including `a11y` so
            // its HWND subclass unhooks cleanly before `attach` installs the new one, and
            // `surface` before `handover`).
            let Live {
                #[cfg(feature = "windows-system-material")]
                materials,
                #[cfg(feature = "windows-system-material")]
                handover,
                alpha,
                surface,
                backing: Backing::Window(window),
                ..
            } = live;
            #[cfg(feature = "windows-system-material")]
            drop(materials);
            drop(alpha);
            drop(surface);
            #[cfg(feature = "windows-system-material")]
            drop(handover);
            (window, scale)
        };
        if let Some(fresh) = self.attach(app, Backing::Window(window.clone()), scale) {
            self.surface.made(fresh);
        } else {
            self.surface.park(Backing::Window(window));
        }
        self.sync_raw_handles();
    }

    /// Drops the surface and every native owner of its window; the next show makes new ones.
    #[doc(hidden)] pub fn release(&mut self) {
        self.assert_no_live_frame_texture();
        self.clear_a11y_focus();
        self.clear_raw_handles();
        self.cancel_pending_layer();
        // The surface must disappear before returning the adopted view or removing subclasses.
        // Keep winit's Window alive until after those native owners have unwound, too.
        let backing = match self.surface.release() {
            #[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(unused_mut))]
            Some(SurfaceEffect::Live(mut live)) => {
                // The present worker joins, and the display link stops, before the surface goes.
                #[cfg(target_os = "macos")]
                { live.present.take(); live.pacing.take(); }
                #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
                live.materials.teardown(live.handover.as_mut());
                // The compositor-clock subscription and swap-chain wait stop before the surface drops.
                #[cfg(target_os = "windows")]
                { live.compositor_pace.stop(); live.slot.reset(); }
                let Live {
                    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                    wayland_backdrop,
                    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                    wayland_present,
                    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                    native_views,
                    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
                    materials,
                    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
                    handover,
                    alpha, surface, backing, ..
                } = live;
                #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
                drop(materials);
                // Destroy per-surface Wayland proxies strictly before `backing`'s `wl_surface`.
                #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                drop((native_views, wayland_present, wayland_backdrop));
                drop(alpha);
                drop(surface);
                #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
                drop(handover);
                Some(backing)
            }
            Some(SurfaceEffect::Parked(backing)) => Some(backing),
            None => None,
        };
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            let window = backing.as_ref().and_then(Backing::window).map(std::sync::Arc::as_ref);
            self.drop_target.clear(window);
        }
        #[cfg(target_os = "macos")]
        self.panel.take();
        #[cfg(target_os = "windows")]
        {
            self.release_cpu();
            self.native.take();
            self.backdrop_tracker = Default::default();
        }
        self.files = Default::default();
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        {
            self.x11.take();
            self.x11_drag_window.take();
        }
        drop(backing);
        self.wayland_resize.step(super::sizing::WaylandResizeEvent::Reset);
        self.staged_layer_deadline = None;
        self.position_owner.step(input::PositionEvent::WindowReleased);
        self.pending_scale = None;
        self.clear_screen_transform();
        crate::sync::lock_unpoisoned(&self.shared.native).0 = None;
    }
}
