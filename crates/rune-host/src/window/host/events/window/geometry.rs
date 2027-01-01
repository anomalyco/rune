//! Window geometry: a move, a resize and a scale change, and the surface and viewport they set.

use super::*;

/// Clears a speculative surface-occluded cover and its retry backoff once a non-minimized window
/// receives a non-zero resize, so the first restored frame draws immediately without waiting out
/// `OCCLUDED_RETRY`. Leaves explicit OS/compositor covers (`Cover::System`, `Cover::Windows`)
/// untouched.
#[doc(hidden)] pub fn clear_surface_cover_on_resize(
    life: &mut crate::window::state::Life,
    backoff: &mut crate::window::surface::Backoff,
    size: (u32, u32),
    minimized: bool,
) -> bool {
    if size.0 > 0 && size.1 > 0 && !minimized && life.covered_by(Cover::Surface) {
        life.cover(Cover::Surface, false);
        let _ = backoff.step(crate::window::surface::BackoffEvent::Uncovered);
        true
    } else {
        false
    }
}

/// Returns whether a stale `Cover::System` on macOS (for example after a missed or delayed
/// `windowDidChangeOcclusionState:` on Space return or lid wake) should be cleared because the OS
/// reports the window is ordered in (`isVisible`), not occluded, and not minimized. Leaves non-`Shown` life states and other
/// cover bits untouched.
#[cfg(any(target_os = "macos", test))]
#[inline]
pub(crate) fn should_clear_stale_system_cover(
    life: crate::window::state::Life,
    natively_occluded: bool,
    minimized: bool,
) -> bool {
    life.shown() && life.covered_by(Cover::System) && !natively_occluded && !minimized
}

/// Reconciles a delivered macOS `WindowEvent::Occluded` against live AppKit state so a stale
/// re-entrantly deferred `Occluded(true)` cannot re-cover a window that is already visible and
/// unminimized, while still honoring `Occluded(true)` during `windowDidMiniaturize:` before
/// `occlusionState` clears.
#[cfg(any(target_os = "macos", test))]
#[inline]
pub(crate) const fn resolve_macos_occluded(
    reported_occluded: bool,
    natively_occluded: bool,
    minimized: bool,
) -> bool {
    reported_occluded && (natively_occluded || minimized)
}

/// Reconciles a queued macOS `ScaleFactorChanged` scale against a live `(logical_size, scale)`
/// snapshot from the `NSWindow` (or adopting `NSPanel`) so a live physical size is never divided
/// by a stale queued scale factor after a rapid `1x ↔ 2x` display transition or `apply_placement`.
#[cfg(any(target_os = "macos", test))]
#[inline]
pub(crate) fn resolve_macos_scale_change(
    event_scale: f64,
    fallback_inner: (u32, u32),
    live_metrics: Option<((f64, f64), f64)>,
) -> ((u32, u32), f32) {
    if let Some(((w, h), live_scale)) = live_metrics
        && w.is_finite()
        && h.is_finite()
        && live_scale.is_finite()
        && live_scale > 0.0
    {
        let phys = winit::dpi::LogicalSize::new(w.max(0.0), h.max(0.0))
            .to_physical::<u32>(live_scale);
        return ((phys.width, phys.height), live_scale as f32);
    }
    (fallback_inner, event_scale as f32)
}

/// Reconciles a macOS `WindowEvent::Resized` physical `reported` size against the live `NSWindow`
/// `(logical_size, scale)` snapshot so a deferred `Resized` captured before a `1x ↔ 2x` display
/// transition is never divided by the new display's scale factor. Preserves zero-sized events.
#[cfg(any(target_os = "macos", test))]
#[inline]
pub(crate) fn resolve_macos_resize(
    reported: (u32, u32),
    fallback_scale: f32,
    live_metrics: Option<((f64, f64), f64)>,
) -> ((u32, u32), f32) {
    if reported.0 == 0 || reported.1 == 0 {
        return (reported, fallback_scale);
    }
    if let Some(((w, h), live_scale)) = live_metrics
        && w.is_finite()
        && h.is_finite()
        && w > 0.0
        && h > 0.0
        && live_scale.is_finite()
        && live_scale > 0.0
    {
        let phys = winit::dpi::LogicalSize::new(w, h).to_physical::<u32>(live_scale);
        if phys.width > 0 && phys.height > 0 {
            return ((phys.width, phys.height), live_scale as f32);
        }
    }
    (reported, fallback_scale)
}

#[cfg(target_os = "macos")]
fn sample_macos_inner_size_and_scale(
    window: &winit::window::Window,
    fallback_scale: f64,
) -> (winit::dpi::PhysicalSize<u32>, f32) {
    let live = crate::platform::macos::geometry::current_content_metrics(window);
    let fallback = live.map_or_else(
        || {
            let inner = window.inner_size();
            (inner.width, inner.height)
        },
        |_| (0, 0),
    );
    let ((width, height), scale) = resolve_macos_scale_change(fallback_scale, fallback, live);
    (winit::dpi::PhysicalSize::new(width, height), scale)
}

/// Whether `Host::on_focus_prologue` on macOS should arm one bounded `OCCLUDED_RETRY` probe after
/// `Focused(true)` could not immediately clear `Cover::System` (for example while
/// `NSWindow.isMiniaturized` stays true mid-deminiaturize or before `occlusionState` updates).
/// `Host::draw_inner` probes once without re-arming when still covered, so a genuinely occluded
/// window never spins an idle timer.
#[cfg(any(target_os = "macos", test))]
#[inline]
pub(crate) fn should_arm_macos_focus_cover_probe(
    recovered: bool,
    launcher: bool,
    life: crate::window::state::Life,
    has_backoff: bool,
) -> bool {
    !recovered && !launcher && life.covered_by(Cover::System) && !has_backoff
}

/// Chooses the `BackoffEvent` for `Host::set_cover` on macOS: a repeated `Cover::System` update
/// (`on == true` while already covered by `Cover::System`) preserves a pending one-shot focus
/// recovery probe deadline via `BackoffEvent::Revealed` (still resetting the occluded retry wait),
/// while first cover, uncover, and non-`Cover::System` transitions clear any pending deadline via
/// `BackoffEvent::Uncovered`.
#[cfg(any(target_os = "macos", test))]
#[inline]
pub(crate) const fn macos_cover_backoff_event(
    cover: Cover,
    on: bool,
    was_system_covered: bool,
    now_system_covered: bool,
) -> crate::window::surface::BackoffEvent {
    if matches!(cover, Cover::System) && on && was_system_covered && now_system_covered {
        crate::window::surface::BackoffEvent::Revealed
    } else {
        crate::window::surface::BackoffEvent::Uncovered
    }
}

/// Action to take at the end of macOS [`Host::on_resized`] once the surface and runtime viewport
/// have been updated for a non-zero resize.
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum MacResizeDraw {
    /// Interactive edge drag (`-[NSWindow inLiveResize] == YES`): draw synchronously with the
    /// live-resize transaction owner (`PresentFlag::live`), cleared on
    /// `NSWindowDidEndLiveResizeNotification`.
    LiveResize,
    /// Non-live-resize frame change (such as macOS zoom / un-zoom `-[NSWindow zoom:]` or
    /// programmatic `setFrame:display:animate:YES`): draw synchronously inside a scoped
    /// `PresentFlag::sync_resize` Core Animation transaction that restores async presentation
    /// immediately after the draw.
    SyncTransaction,
    /// Defer painting to the normal redraw path (`request_redraw`), used when the window is not
    /// ready/visible, minimized, zero-sized, re-entering an active draw, running Rune's own
    /// `FrameMove::Moving` animation, or opted out via `ResizeSync::Off`.
    RequestRedraw,
}

/// Pure policy inputs for [`macos_resize_draw_action`].
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct MacResizeDrawInputs {
    /// Physical size reported by `WindowEvent::Resized`.
    pub size: (u32, u32),
    /// Whether `-[NSWindow inLiveResize]` is currently `YES`.
    pub in_live_resize: bool,
    /// Whether the host is already inside `draw` or a synchronous resize draw (re-entrancy guard).
    pub reentrant: bool,
    /// Whether this window has shown and is past its initial launch frame setup.
    pub shown: bool,
    /// Whether the window is currently uncovered (`Life::uncovered()`).
    pub uncovered: bool,
    /// Whether AppKit reports the window as miniaturized (`NSWindow.isMiniaturized`).
    pub minimized: bool,
    /// Whether Rune's own `FrameMove::Moving` spring animation is actively stepping the window frame.
    pub frame_moving: bool,
    /// Effective [`crate::ResizeSync`] policy for this window (after `RUNE_RESIZE_SYNC` override).
    pub resize_sync: crate::ResizeSync,
}

/// Decides whether macOS `Host::on_resized` should draw synchronously inside the active Core
/// Animation transaction or defer to `request_redraw`.
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const fn macos_resize_draw_action(
    inputs: MacResizeDrawInputs,
) -> MacResizeDraw {
    if inputs.reentrant
        || inputs.size.0 == 0
        || inputs.size.1 == 0
        || !inputs.shown
        || !inputs.uncovered
        || inputs.minimized
    {
        return MacResizeDraw::RequestRedraw;
    }
    if inputs.in_live_resize {
        return MacResizeDraw::LiveResize;
    }
    if !inputs.frame_moving && inputs.resize_sync.allows_macos_sync_redraw() {
        MacResizeDraw::SyncTransaction
    } else {
        MacResizeDraw::RequestRedraw
    }
}

/// Host seam driven by [`SyncResizeGuard`] so production macOS [`Host`] and unit tests share
/// identical re-entrancy and transaction-restoration RAII semantics.
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub trait SyncResizeHost {
    fn sync_resize_busy(&self) -> bool;
    fn set_sync_resize_busy(&mut self, busy: bool);
    fn set_sync_resize_transaction(&mut self, on: bool);
}

/// Scoped RAII guard for a single synchronous non-live-resize frame inside AppKit's active Core
/// Animation transaction.
///
/// Rejects re-entrant entry, enables `PresentFlag::sync_resize` before drawing, and
/// unconditionally clears both `PresentFlag::sync_resize` and the re-entrancy flag on drop
/// (including early return or panic unwind) so steady-state async Metal presentation never leaks.
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub struct SyncResizeGuard<'a, H: SyncResizeHost> {
    #[doc(hidden)] pub host: &'a mut H,
}

#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
impl<'a, H: SyncResizeHost> SyncResizeGuard<'a, H> {
    #[doc(hidden)] pub fn enter(host: &'a mut H) -> Option<Self> {
        if host.sync_resize_busy() {
            return None;
        }
        host.set_sync_resize_busy(true);
        host.set_sync_resize_transaction(true);
        Some(Self { host })
    }
}

impl<H: SyncResizeHost> Drop for SyncResizeGuard<'_, H> {
    fn drop(&mut self) {
        self.host.set_sync_resize_transaction(false);
        self.host.set_sync_resize_busy(false);
    }
}

#[cfg(target_os = "macos")]
impl SyncResizeHost for Host {
    fn sync_resize_busy(&self) -> bool {
        self.in_draw || self.in_sync_resize_draw
    }

    fn set_sync_resize_busy(&mut self, busy: bool) {
        self.in_sync_resize_draw = busy;
    }

    fn set_sync_resize_transaction(&mut self, on: bool) {
        if let Some(w) = self.win.as_mut() {
            w.set_sync_resize_transaction(on);
        }
    }
}

impl Host {
    /// Draws one synchronous resize/scale frame inside AppKit's active Core Animation transaction
    /// (`PresentFlag::sync_resize`), guarded against re-entrancy and restoring async Metal
    /// presentation on drop unless another `PresentFlag` owner still requires transactions.
    /// Returns `false` if skipped due to re-entrancy.
    #[cfg(target_os = "macos")]
    fn draw_in_sync_resize_transaction(&mut self) -> bool {
        let Some(guard) = SyncResizeGuard::enter(self) else {
            return false;
        };
        guard.host.draw(true);
        true
    }

    /// Evaluates [`macos_resize_draw_action`] and executes the selected synchronous draw
    /// (`LiveResize` or `SyncTransaction`) for `on_moved`, `on_resized`, and
    /// `on_scale_factor_changed`, honoring `ResizeSync::Off`, visibility, launch, minimization,
    /// zero-size, `FrameMove::Moving`, and re-entrancy guards uniformly. Returns `true` when a
    /// synchronous draw ran (and `shell` was flushed), or `false` when the caller should defer to
    /// `request_redraw()`.
    #[cfg(target_os = "macos")]
    fn run_macos_resize_draw(
        &mut self,
        event_loop: &ActiveEventLoop,
        size: (u32, u32),
        minimized: bool,
        cancel_moving_on_live_resize: bool,
    ) -> bool {
        let Some(in_live_resize) = self
            .win
            .as_ref()
            .map(|l| crate::platform::macos::in_live_resize(&l.window))
        else {
            return false;
        };
        match macos_resize_draw_action(MacResizeDrawInputs {
            size,
            in_live_resize,
            reentrant: self.in_draw || self.in_sync_resize_draw,
            shown: self.shown && self.life.shown() && !self.ime_waits,
            uncovered: self.life.uncovered(),
            minimized,
            frame_moving: FrameMove::moving(&self.frame_move),
            resize_sync: self.resize_sync.effective(),
        }) {
            MacResizeDraw::LiveResize => {
                if cancel_moving_on_live_resize
                    && FrameMove::take_moving(&mut self.frame_move).is_some()
                    && let Some(l) = self.win.as_mut()
                {
                    l.present_with_transaction(false);
                }
                self.draw(true);
                self.shell(event_loop);
                true
            }
            MacResizeDraw::SyncTransaction => {
                if self.draw_in_sync_resize_transaction() {
                    self.shell(event_loop);
                    true
                } else {
                    false
                }
            }
            MacResizeDraw::RequestRedraw => false,
        }
    }

    #[doc(hidden)] pub fn on_moved(
        &mut self,
        #[cfg_attr(not(target_os = "macos"), allow(unused_variables))] event_loop: &ActiveEventLoop,
        #[cfg_attr(not(target_os = "windows"), allow(unused_variables))] display_changed: bool,
    ) {
        #[cfg(target_os = "macos")]
        let pending_latency = self.stage_display_frame_latency();
        #[cfg(target_os = "macos")]
        if self.win.as_ref().is_some_and(|l| (l.window.scale_factor() as f32 - self.app.rt().window_scale()).abs() > f32::EPSILON) { self.revoke_stall_present(); }
        #[cfg(target_os = "macos")]
        let mut resized = false;
        let Some(l) = self.win.as_mut() else { return };
        let gpu = self.gpu.as_ref().map(|(gpu, _)| &**gpu);
        let app = &mut *self.app;
        let scale = l.window.scale_factor() as f32;
        let (chrome, titlebar) = (self.chrome, self.titlebar);
        #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
        let recorded_minimized = if self.life.shown() {
            let live = l.live_state(self.wayland);
            let live_minimized = live.minimized;
            self.reopen.record_live(
                live,
                crate::window::state::reopen::use_physical_size(self.wayland),
                self.placement.is_none() && !self.wayland,
                !app.rt().host.fit_height(),
            );
            Some(live_minimized)
        } else {
            None
        };
        let scale_changed = (scale - app.rt().window_scale()).abs() > f32::EPSILON;
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if !self.wayland && !scale_changed && chrome::sync_wm_state_core(app.rt_mut(), l) {
            if l.native.own_frame {
                chrome::sync_chrome_without_wm_query(app.rt_mut(), l, chrome, titlebar);
            }
            l.request_redraw();
        }
        // winit queues `ScaleFactorChanged` in `kCFRunLoopDefaultMode`, which waits
        // until a window drag ends; resize the surface and draw synchronously inside the
        // current Core Animation transaction when a drag crosses displays so the new
        // `contentsScale` and new-scale drawable land together with no flash.
        if scale_changed {
            l.damage.reset();
            #[cfg(target_os = "macos")]
            let (size, scale) = sample_macos_inner_size_and_scale(&l.window, f64::from(scale));
            #[cfg(not(target_os = "macos"))]
            let size = l.window.inner_size();
            if size.width > 0 && size.height > 0 {
                let (did_resize, (target_w, target_h)) = l.resize_or_stage_surface(gpu, size, cfg!(not(target_os = "windows")) && !self.wayland, &mut self.meter);
                #[cfg(target_os = "macos")]
                { resized = did_resize; }
                #[cfg(not(target_os = "macos"))]
                let _did_resize = did_resize;
                #[cfg(target_os = "macos")]
                if let Some(surface) = &l.surface {
                    crate::platform::macos::sync_contents_scale(surface, scale);
                } else if let Some(cpu) = l.native.mode.cpu() {
                    cpu.frames.set_scale(f64::from(scale));
                }
                let rt = app.rt_mut();
                rt.set_viewport((target_w as f32 / scale, target_h as f32 / scale), scale);
                sync_chrome_core(rt, l, chrome, titlebar);
                #[cfg(target_os = "macos")]
                if !self.run_macos_resize_draw(
                    event_loop,
                    (size.width, size.height),
                    recorded_minimized.unwrap_or(false),
                    false,
                ) && let Some(l) = self.win.as_ref()
                {
                    l.request_redraw();
                }
                #[cfg(not(target_os = "macos"))]
                l.request_redraw();
            }
        }
        #[cfg(target_os = "macos")]
        if let Some(next) = pending_latency && !resized {
            self.apply_frame_latency(next);
        }
        #[cfg(target_os = "windows")]
        {
            if display_changed || scale_changed {
                self.sync_subpixel_order();
            }
            if self.sync_windows_input_pane_inset()
                && let Some(l) = self.win.as_ref()
            {
                l.request_redraw();
            }
            if let Some(l) = self.win.as_mut() {
                l.native.tooltip.reposition(&l.window);
            }
        }
        self.note_edr_screen_change();
    }

    #[doc(hidden)] pub fn on_resized(
        &mut self,
        #[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(unused_variables))]
        event_loop: &ActiveEventLoop,
        size: winit::dpi::PhysicalSize<u32>,
        #[cfg_attr(not(target_os = "windows"), allow(unused_variables))] display_changed: bool,
    ) {
        self.revoke_stall_present();
        let Some(l) = self.win.as_mut() else { return };
        let app = &mut *self.app;
        #[cfg(target_os = "macos")]
        let (size, scale) = {
            let live = crate::platform::macos::geometry::current_content_metrics(&l.window);
            let fallback_scale = live.map_or_else(|| l.window.scale_factor() as f32, |(_, s)| s as f32);
            let ((width, height), scale) =
                resolve_macos_resize((size.width, size.height), fallback_scale, live);
            (winit::dpi::PhysicalSize::new(width, height), scale)
        };
        #[cfg(not(target_os = "macos"))]
        let scale = l.window.scale_factor() as f32;
        let (chrome, titlebar) = (self.chrome, self.titlebar);
        sync_chrome_core(app.rt_mut(), l, chrome, titlebar);
        let recorded_minimized = if self.life.shown() {
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            let known_inner = (!self.wayland).then_some(size);
            #[cfg(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
            let known_inner = None;
            let live = l.live_state_with_inner(self.wayland, known_inner);
            let live_minimized = live.minimized;
            self.reopen.record_live(
                live,
                crate::window::state::reopen::use_physical_size(self.wayland),
                self.placement.is_none() && !self.wayland,
                !app.rt().host.fit_height(),
            );
            Some(live_minimized)
        } else {
            None
        };
        #[cfg(target_os = "windows")]
        let maximize_changed = {
            let maximized = l.is_maximized();
            let changed = maximized != l.native.last_maximized;
            l.native.last_maximized = maximized;
            changed
        };
        let minimized = if cfg!(target_os = "macos") {
            false
        } else {
            recorded_minimized.unwrap_or_else(|| l.minimized())
        };
        clear_surface_cover_on_resize(&mut self.life, &mut l.backoff, (size.width, size.height), minimized);
        #[cfg(target_os = "macos")]
        let stale_system_cover_cleared = if size.width > 0 && size.height > 0 {
            self.recover_stale_macos_system_cover()
        } else {
            false
        };
        #[cfg(not(target_os = "macos"))]
        let stale_system_cover_cleared = false;
        let Some(l) = self.win.as_mut() else { return };
        let app = &mut *self.app;
        let was_live = app.rt().live_visible();
        let now_live = self.life.uncovered() && size.width > 0 && size.height > 0 && !minimized;
        app.set_live_visible(now_live);
        #[cfg(target_os = "windows")]
        if !now_live {
            let hidden_size = minimized || size.width == 0 || size.height == 0;
            app.rt_mut().set_draws_while_covered(
                crate::window::win32::look::win_draws_while_covered(self.life, l, hidden_size),
            );
        }
        // Restored where no occlusion event says so (Windows): as uncovering does, the
        // first frame paints the settled state of what changed meanwhile.
        let restored = !was_live && app.rt().live_visible();
        if restored {
            l.damage.reset();
            #[cfg(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
            l.arm_frame_cap_urgent();
            app.rt_mut().settle_reveal();
        }
        if size.width == 0 || size.height == 0 {
            #[cfg(target_os = "windows")]
            {
                l.native.tooltip.hide();
                l.native.look = crate::window::win32::look::Look::Due;
            }
            self.secure_input.set(false);
            #[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), target_os = "windows"))]
            l.clear_pending_surface_resize();
            l.stop_pacing();
            l.presented = None;
            app.rt_mut().cancel_timer_frame();
            self.idle = true;
            self.reset_frame_hold();
            self.on_shortcuts_inhibit_minimized(true);
            #[cfg(target_os = "windows")]
            self.on_resize_sync_event(crate::window::win32::resize_sync::Event::Hide);
            #[cfg(target_os = "windows")]
            {
                self.cancel_direct_manipulation();
                self.reset_windows_input_pane_inset();
            }
            if self.release_gpu_minimized.is_some() {
                self.note_window_minimized(crate::time::now());
            }
            return;
        }
        #[cfg(target_os = "windows")]
        {
            if let Some(dm) = l.native.direct_manipulation.as_ref() {
                dm.resize(size.width, size.height);
            }
            l.native.tooltip.reposition(&l.window);
        }
        let origin_moved = sync_screen_origin_core(app.rt_mut(), &l.window);
        self.on_shortcuts_inhibit_minimized(minimized);
        #[cfg(target_os = "windows")]
        let kb_inset_changed = self.sync_windows_input_pane_inset();
        #[cfg(not(target_os = "windows"))]
        let kb_inset_changed = false;
        if self.release_gpu_minimized.is_some() {
            if minimized {
                self.note_window_minimized(crate::time::now());
            } else {
                self.note_window_restored();
            }
        }
        #[cfg(target_os = "windows")]
        if maximize_changed {
            self.sync_window_backdrop(true);
        }
        // Right/bottom edge drags across monitors emit `Resized` with `SWP_NOMOVE` (no `Moved`),
        // so refresh subpixel order and EDR before drawing once the monitor transition is observed.
        #[cfg(target_os = "windows")]
        if display_changed {
            self.sync_subpixel_order();
            self.note_edr_screen_change();
        }
        #[cfg(target_os = "windows")]
        if self.try_handle_drag_resize(size, scale, event_loop) {
            return;
        }
        #[cfg(target_os = "windows")]
        let resize_sync_enabled = self.resize_sync_enabled();
        let Some(l) = self.win.as_mut() else { return };
        #[cfg(target_os = "windows")]
        let defer_configure = !l.native.mode.cpu_draws()
            && (!resize_sync_enabled || !l.native.resize_sync.is_dragging());
        #[cfg(not(target_os = "windows"))]
        let defer_configure = !self.wayland;
        let gpu = self.gpu.as_ref().map(|(gpu, _)| &**gpu);
        let app = &mut *self.app;
        // A frame Rune moved itself has its drawable and viewport already. On X11 and Windows,
        // defer `Surface::configure` until `WindowFrame::acquire` so resize bursts coalesce to one
        // swap-chain reconfigure per admitted frame.
        let (resized, (target_w, target_h)) = l.resize_or_stage_surface(gpu, size, defer_configure, &mut self.meter);
        #[cfg(target_os = "macos")]
        if (scale - app.rt().window_scale()).abs() > f32::EPSILON {
            if let Some(surface) = &l.surface {
                crate::platform::macos::sync_contents_scale(surface, scale);
            } else if let Some(cpu) = l.native.mode.cpu() {
                cpu.frames.set_scale(f64::from(scale));
            }
        }
        let viewport = (target_w as f32 / scale, target_h as f32 / scale);
        if !resized && viewport == app.rt().window_viewport() && scale == app.rt().window_scale() {
            if restored || stale_system_cover_cleared || origin_moved || kb_inset_changed || app.rt().stale() || self.frame_hold.is_holding() {
                l.request_redraw();
                let _ = crate::window::frame_hold::step(&mut self.frame_hold, crate::window::FrameHoldEvent::Reset);
            }
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            if self.wayland && self.options.transparent {
                self.sync_window_backdrop(false);
            }
            return;
        }
        let asked = FrameMove::take_jump(&mut self.frame_move, viewport);
        if asked { app.rt_mut().step_viewport(viewport, scale) } else { app.rt_mut().set_viewport(viewport, scale) }
        // Interactive edge drags (`inLiveResize`) and AppKit frame animations (such as zoom /
        // un-zoom via `-[NSWindow zoom:]` / `setFrame:display:animate:YES`, where `inLiveResize`
        // is `NO`) commit the new window frame when this event returns; deferring to
        // `request_redraw` stalls until the modal animation loop exits, leaving the old drawable
        // cropped or exposing an unpainted strip.
        #[cfg(target_os = "macos")]
        if self.run_macos_resize_draw(
            event_loop,
            (size.width, size.height),
            recorded_minimized.unwrap_or(false),
            true,
        ) {
            return;
        }
        // Windows sizes the window in its own loop: draw on the first `WM_SIZE` in each
        // compositor/vblank tick and coalesce subsequent events in the same tick onto the next
        // `DisplayTick` (or `Slot` / `modal_tick` fallback when unpaced).
        #[cfg(target_os = "windows")]
        if crate::platform::win32::in_size_move(&l.window) {
            self.draw(true);
            self.shell(event_loop);
            return;
        }
        if let Some(l) = self.win.as_ref() {
            l.request_redraw();
        }
        let _ = crate::window::frame_hold::step(&mut self.frame_hold, crate::window::FrameHoldEvent::Reset);
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.wayland && self.options.transparent {
            self.sync_window_backdrop(false);
        }
    }

    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
    #[doc(hidden)] pub fn on_scale_factor_changed(&mut self, event_loop: &ActiveEventLoop, scale_factor: f64) {
        self.revoke_stall_present();
        #[cfg(target_os = "linux")]
        if !self.wayland {
            crate::platform::text_scale::refresh_x11_dpi();
            if self.app.rt_mut().set_system_text_scale(crate::platform::text_scale::cached())
                && let Some(l) = &self.win
            {
                l.request_redraw();
            }
        }
        #[cfg(target_os = "macos")]
        let pending_latency = self.stage_display_frame_latency();
        #[cfg(target_os = "macos")]
        let mut surface_resized = false;
        let Some(l) = self.win.as_mut() else { return };
        let gpu = self.gpu.as_ref().map(|(gpu, _)| &**gpu);
        let app = &mut *self.app;
        let (chrome, titlebar) = (self.chrome, self.titlebar);
        #[cfg(target_os = "macos")]
        if let Some(shadow) = &l.native.shadow { shadow.redraw(); }
        #[cfg(target_os = "windows")]
        l.native.tooltip.invalidate_full();
        #[cfg(target_os = "macos")]
        let (size, scale) = sample_macos_inner_size_and_scale(&l.window, scale_factor);
        #[cfg(not(target_os = "macos"))]
        let (size, scale) = (l.window.inner_size(), scale_factor as f32);
        // Still the old scale's size for a normal window: Windows resizes it after this
        // event. A maximised or full-screen window is not resized by winit and already
        // carries the new monitor's size from the preceding `Resized`.
        #[cfg(target_os = "windows")]
        let size = {
            let (width, height) = crate::window::frame::scale_change_size(
                (size.width, size.height),
                f64::from(app.rt().window_scale()),
                scale_factor,
                l.is_maximized(),
                l.is_full_screen(),
            );
            winit::dpi::PhysicalSize::new(width, height)
        };
        if size.width > 0 && size.height > 0 {
            let (resized, (target_w, target_h)) = l.resize_or_stage_surface(gpu, size, cfg!(not(target_os = "windows")) && !self.wayland, &mut self.meter);
            #[cfg(target_os = "macos")]
            { surface_resized = resized; }
            #[cfg(target_os = "macos")]
            if let Some(surface) = &l.surface {
                crate::platform::macos::sync_contents_scale(surface, scale);
            } else if let Some(cpu) = l.native.mode.cpu() {
                cpu.frames.set_scale(f64::from(scale));
            }
            let viewport = (target_w as f32 / scale, target_h as f32 / scale);
            let rt = app.rt_mut();
            if reset_damage_if_scale_changed(
                &mut l.damage,
                resized,
                viewport,
                rt.window_viewport(),
                scale,
                rt.window_scale(),
            ) {
                rt.set_viewport(viewport, scale);
                sync_chrome_core(rt, l, chrome, titlebar);
                #[cfg(target_os = "macos")]
                {
                    let mac_minimized = self.life.shown() && l.is_minimized_native();
                    if !self.run_macos_resize_draw(
                        event_loop,
                        (size.width, size.height),
                        mac_minimized,
                        false,
                    ) {
                        if let Some(l) = self.win.as_ref() {
                            l.request_redraw();
                        }
                        let _ = crate::window::frame_hold::step(
                            &mut self.frame_hold,
                            crate::window::FrameHoldEvent::Reset,
                        );
                    }
                }
                #[cfg(not(target_os = "macos"))]
                {
                    #[cfg(any(target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android"))))]
                    l.arm_frame_cap_urgent();
                    l.request_redraw();
                    let _ = crate::window::frame_hold::step(&mut self.frame_hold, crate::window::FrameHoldEvent::Reset);
                }
            } else if self.frame_hold.is_holding() {
                l.request_redraw();
                let _ = crate::window::frame_hold::step(&mut self.frame_hold, crate::window::FrameHoldEvent::Reset);
            }
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            if self.wayland && self.options.transparent {
                self.sync_window_backdrop(false);
            }
        }
        #[cfg(target_os = "macos")]
        if let Some(next) = pending_latency && !surface_resized {
            self.apply_frame_latency(next);
        }
        #[cfg(any(target_os = "windows", all(unix, not(target_vendor = "apple"), not(target_os = "android"))))]
        self.sync_subpixel_order();
        #[cfg(target_os = "windows")]
        if self.sync_windows_input_pane_inset()
            && let Some(l) = self.win.as_ref()
        {
            l.request_redraw();
        }
        self.note_edr_screen_change();
    }
}

/// Resets `damage` and returns `true` only when `ScaleFactorChanged` actually changed the
/// surface size, logical viewport, or scale factor. Winit's initial macOS launch callback
/// (`scale_factor != 1.0`) when Frame 1 already rendered at that scale is an O(1) no-op.
#[inline]
#[doc(hidden)] pub fn reset_damage_if_scale_changed(
    damage: &mut crate::window::surface::damage::Damage,
    resized: bool,
    viewport: (f32, f32),
    current_viewport: (f32, f32),
    scale: f32,
    current_scale: f32,
) -> bool {
    if resized || viewport != current_viewport || scale != current_scale {
        damage.reset();
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::{
        macos_cover_backoff_event, resolve_macos_occluded, resolve_macos_resize,
        resolve_macos_scale_change, should_arm_macos_focus_cover_probe,
        should_clear_stale_system_cover,
    };
    use crate::window::state::{Cover, Life};
    use crate::window::surface::{Backoff, BackoffEvent, pacing::OCCLUDED_RETRY};

    #[test]
    fn stale_system_cover_clears_only_when_shown_visible_and_not_minimized() {
        assert!(!should_clear_stale_system_cover(Life::Unopened, false, false));

        let mut life = Life::Unopened;
        life.show();
        assert!(!should_clear_stale_system_cover(life, false, false));

        // Cover::Surface alone does not match stale Cover::System recovery.
        life.cover(Cover::Surface, true);
        assert!(!should_clear_stale_system_cover(life, false, false));

        // Stale Cover::System (with or without Cover::Surface) clears only when OS says visible and unminimized.
        life.cover(Cover::System, true);
        assert!(!should_clear_stale_system_cover(life, true, false));
        assert!(!should_clear_stale_system_cover(life, false, true));
        assert!(!should_clear_stale_system_cover(life, true, true));
        assert!(should_clear_stale_system_cover(life, false, false));

        // Clearing mirrors recover_stale_macos_system_cover on non-zero resize / Focused(true).
        life.cover(Cover::Surface, false);
        assert!(life.cover(Cover::System, false));
        assert!(life.uncovered());

        // Hidden and finished states never trigger recovery.
        let mut hidden = Life::Unopened;
        hidden.show();
        hidden.hide(|| 1);
        assert!(!should_clear_stale_system_cover(hidden, false, false));
        let mut finished = life;
        finished.finish();
        assert!(!should_clear_stale_system_cover(finished, false, false));
    }

    #[test]
    fn resolve_macos_occluded_rejects_stale_true_when_visible_and_unminimized() {
        // Stale deferred Occluded(true) after restore completed must not re-cover the window.
        assert!(!resolve_macos_occluded(true, false, false));
        // Genuine occlusion or windowDidMiniaturize: (even before occlusionState drops) stays true.
        assert!(resolve_macos_occluded(true, true, false));
        assert!(resolve_macos_occluded(true, false, true));
        assert!(resolve_macos_occluded(true, true, true));
        // Uncover always passes through, including while isMiniaturized lingers on deminiaturize.
        for occluded in [false, true] {
            for minimized in [false, true] {
                assert!(!resolve_macos_occluded(false, occluded, minimized));
            }
        }
    }

    #[test]
    fn macos_focus_cover_probe_arms_once_for_unrecovered_system_cover() {
        let mut life = Life::Unopened;
        life.show();
        assert!(!should_arm_macos_focus_cover_probe(false, false, life, false));

        life.cover(Cover::Surface, true);
        assert!(!should_arm_macos_focus_cover_probe(false, false, life, false));

        life.cover(Cover::System, true);
        assert!(should_arm_macos_focus_cover_probe(false, false, life, false));
        assert!(!should_arm_macos_focus_cover_probe(true, false, life, false));
        assert!(!should_arm_macos_focus_cover_probe(false, true, life, false));
        assert!(!should_arm_macos_focus_cover_probe(false, false, life, true));

        let mut hidden = life;
        hidden.hide(|| 1);
        assert!(!should_arm_macos_focus_cover_probe(false, false, hidden, false));
        let mut finished = life;
        finished.finish();
        assert!(!should_arm_macos_focus_cover_probe(false, false, finished, false));
    }

    #[test]
    fn repeated_system_cover_preserves_macos_focus_probe_until_uncovered() {
        let mut life = Life::Unopened;
        life.show();
        let now = crate::time::now();
        let mut backoff = Backoff::default();

        // First Cover::System clears any prior backoff deadline.
        let _ = backoff.step(BackoffEvent::At(now + OCCLUDED_RETRY));
        let was_sys = life.covered_by(Cover::System);
        life.cover(Cover::System, true);
        let _ = backoff.step(macos_cover_backoff_event(Cover::System, true, was_sys, life.covered_by(Cover::System)));
        assert_eq!(backoff.deadline(), None);

        // Focused(true) arms the one-shot probe; a repeated Occluded(true) preserves it.
        let due = now + OCCLUDED_RETRY;
        let _ = backoff.step(BackoffEvent::At(due));
        let was_sys = life.covered_by(Cover::System);
        life.cover(Cover::System, true);
        let _ = backoff.step(macos_cover_backoff_event(Cover::System, true, was_sys, life.covered_by(Cover::System)));
        assert_eq!(backoff.deadline(), Some(due));

        // Transitioning uncovered (or applying a non-System cover) clears the probe deadline.
        let mut surface_backoff = backoff;
        let _ = surface_backoff.step(macos_cover_backoff_event(Cover::Surface, true, true, true));
        assert_eq!(surface_backoff.deadline(), None);

        let was_sys = life.covered_by(Cover::System);
        life.cover(Cover::System, false);
        let _ = backoff.step(macos_cover_backoff_event(Cover::System, false, was_sys, life.covered_by(Cover::System)));
        assert_eq!(backoff.deadline(), None);
    }

    #[test]
    fn resolve_macos_scale_change_preserves_logical_size_across_1x_and_2x() {
        let viewport = |((w, h), scale): ((u32, u32), f32)| (w as f32 / scale, h as f32 / scale);

        // Normal 2x -> 1x and 1x -> 2x transitions keep the 680x125pt panel size.
        let to_1x = resolve_macos_scale_change(1.0, (1360, 250), Some(((680.0, 125.0), 1.0)));
        assert_eq!(to_1x, ((680, 125), 1.0));
        assert_eq!(viewport(to_1x), (680.0, 125.0));

        let to_2x = resolve_macos_scale_change(2.0, (680, 125), Some(((680.0, 125.0), 2.0)));
        assert_eq!(to_2x, ((1360, 250), 2.0));
        assert_eq!(viewport(to_2x), (680.0, 125.0));

        // Stale queued 1x event after the window is already back on 2x must not double to 1360pt.
        let stale_1x = resolve_macos_scale_change(1.0, (1360, 250), Some(((680.0, 125.0), 2.0)));
        assert_eq!(stale_1x, ((1360, 250), 2.0));
        assert_eq!(viewport(stale_1x), (680.0, 125.0));

        // Stale queued 2x event after the window is already back on 1x must not halve to 340pt.
        let stale_2x = resolve_macos_scale_change(2.0, (680, 125), Some(((680.0, 125.0), 1.0)));
        assert_eq!(stale_2x, ((680, 125), 1.0));
        assert_eq!(viewport(stale_2x), (680.0, 125.0));

        // Missing or invalid live metrics fall back cleanly.
        assert_eq!(resolve_macos_scale_change(2.0, (1360, 250), None), ((1360, 250), 2.0));
        assert_eq!(
            resolve_macos_scale_change(2.0, (1360, 250), Some(((680.0, 125.0), 0.0))),
            ((1360, 250), 2.0),
        );
        assert_eq!(
            resolve_macos_scale_change(1.0, (680, 125), Some(((f64::NAN, 125.0), 2.0))),
            ((680, 125), 1.0),
        );
    }

    #[test]
    fn resolve_macos_resize_ignores_stale_scale_physical_size_in_both_directions() {
        let viewport = |((w, h), scale): ((u32, u32), f32)| (w as f32 / scale, h as f32 / scale);

        // Stale 1x Resized(680, 125) delivered on a 2x display must not halve to 340pt.
        let on_2x = resolve_macos_resize((680, 125), 2.0, Some(((680.0, 125.0), 2.0)));
        assert_eq!(on_2x, ((1360, 250), 2.0));
        assert_eq!(viewport(on_2x), (680.0, 125.0));

        // Stale 2x Resized(1360, 250) delivered on a 1x display must not double to 1360pt.
        let on_1x = resolve_macos_resize((1360, 250), 1.0, Some(((680.0, 125.0), 1.0)));
        assert_eq!(on_1x, ((680, 125), 1.0));
        assert_eq!(viewport(on_1x), (680.0, 125.0));

        // Repeated 2x <-> 1x plug/unplug cycles feeding viewport back as the panel's logical frame
        // never drift (680 -> 340 -> 170).
        let mut logical = (680.0_f64, 125.0_f64);
        for (stale_scale, live_scale) in [(1.0, 2.0), (2.0, 1.0), (1.0, 2.0), (2.0, 1.0)] {
            let stale_phys = (
                (logical.0 * stale_scale).round() as u32,
                (logical.1 * stale_scale).round() as u32,
            );
            let live_phys = (
                (logical.0 * live_scale).round() as u32,
                (logical.1 * live_scale).round() as u32,
            );
            let after_scale =
                resolve_macos_scale_change(stale_scale, live_phys, Some((logical, live_scale)));
            let vp_scale = viewport(after_scale);
            assert_eq!(vp_scale, (680.0, 125.0));
            let after_resize = resolve_macos_resize(
                stale_phys,
                live_scale as f32,
                Some((logical, live_scale)),
            );
            let vp_resize = viewport(after_resize);
            assert_eq!(vp_resize, (680.0, 125.0));
            logical = (f64::from(vp_resize.0), f64::from(vp_resize.1));
        }

        // Genuine resize at the same scale (such as fit_content_height) still applies.
        let grown = resolve_macos_resize((1360, 480), 2.0, Some(((680.0, 240.0), 2.0)));
        assert_eq!(grown, ((1360, 480), 2.0));
        assert_eq!(viewport(grown), (680.0, 240.0));

        // Zero-sized events stay zero; missing or invalid live metrics fall back to reported.
        assert_eq!(
            resolve_macos_resize((0, 0), 2.0, Some(((680.0, 125.0), 2.0))),
            ((0, 0), 2.0),
        );
        assert_eq!(
            resolve_macos_resize((680, 0), 2.0, Some(((680.0, 125.0), 2.0))),
            ((680, 0), 2.0),
        );
        assert_eq!(resolve_macos_resize((680, 125), 1.0, None), ((680, 125), 1.0));
        assert_eq!(
            resolve_macos_resize((680, 125), 1.0, Some(((0.0, 125.0), 2.0))),
            ((680, 125), 1.0),
        );
        assert_eq!(
            resolve_macos_resize((680, 125), 1.0, Some(((680.0, 125.0), -1.0))),
            ((680, 125), 1.0),
        );
    }
}
