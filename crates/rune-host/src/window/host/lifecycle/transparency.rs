//! Runtime window transparency switching (`Tx::set_window_transparent`,
//! `WindowHandle::set_transparent`) and automatic opaque-to-transparent promotion for supported
//! whole-window [`WindowBackdrop`](crate::WindowBackdrop) requests.

use super::*;
use crate::WindowBackdrop;
use crate::window::host::create::set_window_alpha;
use crate::window::surface::{
    alpha_pass, configure_checked, effective_srgb_blend_for_config,
    surface_config_with_present_mode,
};

/// Native desktop platform family deciding how a live window switches surface transparency.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum TransparencyPlatform {
    /// Windows (`WS_EX_NOREDIRECTIONBITMAP` is fixed at `CreateWindowExW` time -> recreate).
    Windows,
    /// Linux/Unix Wayland (surface alpha mode and opaque region update in place).
    Wayland,
    /// Linux/Unix X11 (24-bit vs 32-bit visual depth is fixed at `XCreateWindow` time -> recreate).
    X11,
    /// macOS AppKit / Metal (`NSWindow.isOpaque` and `CAMetalLayer.isOpaque` update in place).
    MacOs,
    /// Other platforms without live window transparency switching.
    Other,
}

impl TransparencyPlatform {
    /// Returns the compile-time/session platform family for a host (`wayland` from the active
    /// event loop).
    #[doc(hidden)] pub const fn current(wayland: bool) -> Self {
        if cfg!(target_os = "windows") {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(all(unix, not(target_os = "ios"), not(target_os = "android"))) {
            if wayland { Self::Wayland } else { Self::X11 }
        } else {
            Self::Other
        }
    }
}

/// How [`Host::set_window_transparent`] carries out a transparency toggle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum TransparencyStrategy {
    /// Already in the requested transparency state (or unsupported platform with a live window).
    NoOp,
    /// No live native window exists yet (or it was released while hidden): record the new option
    /// so the next native creation opens with it.
    UpdateOptionsOnly,
    /// A hidden native window exists on a platform (or CPU-only surface) that cannot reconfigure
    /// in place: release it (firing `on_window_released`, never `on_close`) so the next reveal
    /// creates a fresh window with the new transparency.
    DropHiddenWindow,
    /// Live native window with a GPU surface on macOS or Wayland: update `set_transparent` and
    /// reconfigure the swap-chain `CompositeAlphaMode` in place without recreating the window.
    ReconfigureInPlace,
    /// Live shown native window on Windows, X11, or a CPU-only surface: tear down the old native
    /// window (keeping the healthy GPU/renderer when possible, firing `on_window_released`, never
    /// `on_close`) and recreate it cloaked until its first frame lands.
    RecreateNative,
}

/// Pure policy deciding how to transition a window from `current` transparency to `target`.
#[doc(hidden)] pub const fn decide_transparency_transition(
    current: bool,
    target: bool,
    has_window: bool,
    shown: bool,
    has_live_gpu_surface: bool,
    platform: TransparencyPlatform,
) -> TransparencyStrategy {
    if current == target {
        return TransparencyStrategy::NoOp;
    }
    if matches!(platform, TransparencyPlatform::Other) {
        return TransparencyStrategy::NoOp;
    }
    if !has_window {
        return TransparencyStrategy::UpdateOptionsOnly;
    }
    let can_reconfigure_in_place = matches!(
        platform,
        TransparencyPlatform::Wayland | TransparencyPlatform::MacOs
    ) && has_live_gpu_surface;
    if can_reconfigure_in_place {
        TransparencyStrategy::ReconfigureInPlace
    } else if shown {
        TransparencyStrategy::RecreateNative
    } else {
        TransparencyStrategy::DropHiddenWindow
    }
}

/// Whether a runtime `set_window_backdrop(requested)` call should change window transparency.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum BackdropTransparencyAction {
    /// Leave transparency untouched (`WindowBackdrop::None`, already transparent, no live window,
    /// or `requested` is unsupported by the OS/compositor).
    Keep,
    /// Automatically switch the opaque window to transparent because `requested` is active and
    /// supported by the OS/compositor.
    SwitchToTransparent,
    /// The window is currently drawing on a `CpuFirst` surface waiting for background GPU
    /// handover; defer the support check until handover completes.
    DeferUntilGpuHandover,
}

/// Pure policy deciding whether `set_window_backdrop(requested)` promotes an opaque window to
/// transparent.
///
/// Passing [`WindowBackdrop::None`] always returns [`BackdropTransparencyAction::Keep`] so apps
/// toggling a material off and back on never trigger an unwanted native window recreation; apps
/// call `set_window_transparent(false)` / `WindowHandle::set_transparent(false)` explicitly to
/// return to opaque (and restore Windows `ResizeSync`).
#[doc(hidden)] pub const fn decide_backdrop_transparency_action(
    requested: WindowBackdrop,
    currently_transparent: bool,
    has_window: bool,
    backdrop_supported: bool,
    awaiting_gpu_handover: bool,
) -> BackdropTransparencyAction {
    if !requested.is_active() || currently_transparent || !has_window {
        return BackdropTransparencyAction::Keep;
    }
    if backdrop_supported {
        BackdropTransparencyAction::SwitchToTransparent
    } else if awaiting_gpu_handover {
        BackdropTransparencyAction::DeferUntilGpuHandover
    } else {
        BackdropTransparencyAction::Keep
    }
}

/// Coalesced execution plan when a single turn emits `Tx::set_window_transparent`,
/// `Tx::set_window_backdrop`, or both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum TxAppearancePlan {
    /// Neither request was emitted in this turn.
    None,
    /// Only `Tx::set_window_transparent(transparent)` was emitted.
    TransparentOnly(bool),
    /// Only `Tx::set_window_backdrop(backdrop)` was emitted.
    BackdropOnly(WindowBackdrop),
    /// Both were emitted in the same turn: store `backdrop` first, then apply `transparent` so a
    /// native recreation or in-place reconfigure runs at most once with the final backdrop already
    /// latched, and sync the backdrop even if transparency was a no-op.
    StoreBackdropThenTransparent { backdrop: WindowBackdrop, transparent: bool },
}

/// Combines same-turn `Tx::set_window_transparent` and `Tx::set_window_backdrop` requests so a
/// single turn performs at most one native transparency transition.
#[doc(hidden)] pub const fn plan_tx_appearance(
    transparent: Option<bool>,
    backdrop: Option<WindowBackdrop>,
) -> TxAppearancePlan {
    match (transparent, backdrop) {
        (None, None) => TxAppearancePlan::None,
        (Some(t), None) => TxAppearancePlan::TransparentOnly(t),
        (None, Some(b)) => TxAppearancePlan::BackdropOnly(b),
        (Some(transparent), Some(backdrop)) => {
            TxAppearancePlan::StoreBackdropThenTransparent { backdrop, transparent }
        }
    }
}

impl Host {
    /// Applies any pending `Tx::set_window_transparent` and `Tx::set_window_backdrop` requests
    /// latched in the current turn, coalescing same-turn pairs into a single transition.
    #[doc(hidden)] pub fn apply_tx_window_appearance(&mut self, event_loop: &ActiveEventLoop) {
        let (transparent, backdrop) = {
            let host = &mut self.app.rt_mut().host;
            (host.window_transparent_request.take(), host.window_backdrop_request.take())
        };
        let plan = plan_tx_appearance(transparent, backdrop);
        if !matches!(plan, TxAppearancePlan::None) {
            self.revoke_stall_present();
        }
        match plan {
            TxAppearancePlan::None => {}
            TxAppearancePlan::TransparentOnly(on) => self.set_window_transparent(event_loop, on),
            TxAppearancePlan::BackdropOnly(b) => self.set_window_backdrop(event_loop, b),
            TxAppearancePlan::StoreBackdropThenTransparent { backdrop, transparent } => {
                let was_transparent = self.options.transparent;
                self.window_backdrop = backdrop;
                self.set_window_transparent(event_loop, transparent);
                if self.options.transparent == was_transparent {
                    self.sync_window_backdrop(false);
                }
            }
        }
    }

    /// Lifts overdue first-frame cloaks (Windows `DWMWA_CLOAK`, X11 deferred map) and ticks
    /// pending `CpuFirst` GPU handover plus any deferred backdrop auto-transparency promotion.
    #[doc(hidden)] pub fn watch_turn_cloaks_and_handover(
        &mut self,
        event_loop: &ActiveEventLoop,
        now: crate::time::Instant,
    ) {
        #[cfg(target_os = "windows")]
        if let Some(w) = &self.win {
            w.native.cloak.lift_if_due(&w.window, now, self.native_handle.is_concealed());
        }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        if let Some(w) = &self.win {
            w.lift_x11_cloak_if_due(now);
        }
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        {
            self.watch_handover(now);
            self.flush_pending_backdrop_transparency(event_loop);
        }
        #[cfg(not(any(target_os = "windows", target_os = "linux", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))))]
        let _ = (event_loop, now);
    }

    /// Evaluates whether a deferred `set_window_backdrop` auto-transparency request can now
    /// complete after a Windows or Linux `CpuFirst` background GPU handover finishes (or stops).
    #[cfg_attr(not(any(target_os = "windows", target_os = "linux")), allow(dead_code))]
    #[doc(hidden)] pub fn flush_pending_backdrop_transparency(
        &mut self,
        event_loop: &ActiveEventLoop,
    ) {
        if !self.backdrop_wants_transparent {
            return;
        }
        let requested = self.window_backdrop;
        if self.awaiting_gpu_handover_for_backdrop(requested) {
            return;
        }
        self.backdrop_wants_transparent = false;
        if self.life.finished() || self.poll_gpu_loss() || self.options.transparent {
            return;
        }
        if !requested.is_active() || self.win.is_none() {
            return;
        }
        self.sync_window_backdrop(false);
        if self.app.rt().window_backdrop_supported(requested) {
            self.set_window_transparent(event_loop, true);
        }
    }

    /// Whether this host is currently painting on a `CpuFirst` surface while a background GPU
    /// handover that could plausibly support `requested` is still pending or in flight.
    #[doc(hidden)] pub fn awaiting_gpu_handover_for_backdrop(&self, requested: WindowBackdrop) -> bool {
        if !requested.is_active() {
            return false;
        }
        #[cfg(target_os = "windows")]
        {
            use crate::platform::win32::backdrop::MIN_BACKDROP_BUILD;
            use crate::window::win32::handover::{GpuJob, SurfaceMode};
            if self.effective_cpu_first() == crate::CpuFirst::Only {
                return false;
            }
            if !matches!(
                requested,
                WindowBackdrop::Mica | WindowBackdrop::MicaAlt | WindowBackdrop::Acrylic
            ) {
                return false;
            }
            let os_ok = crate::platform::win32::dark_mode::windows_build()
                .is_some_and(|b| b >= MIN_BACKDROP_BUILD)
                && matches!(
                    crate::render::Gpu::dx12_swapchain_kind(),
                    rune_gpu::Dx12SwapchainKind::DxgiFromVisual
                );
            if !os_ok {
                return false;
            }
            self.win.as_ref().is_some_and(|w| {
                matches!(
                    w.native.mode,
                    SurfaceMode::Cpu { job: GpuJob::Waiting { .. } | GpuJob::Building { .. }, .. }
                        | SurfaceMode::HandingOver { .. }
                )
            })
        }
        #[cfg(target_os = "linux")]
        {
            use crate::window::linux::handover::{GpuJob, SurfaceMode};
            if !self.wayland
                || requested != WindowBackdrop::Blur
                || self.effective_cpu_first() == crate::CpuFirst::Only
            {
                return false;
            }
            self.win.as_ref().is_some_and(|w| {
                matches!(
                    w.native.mode,
                    SurfaceMode::Cpu { job: GpuJob::Waiting { .. } | GpuJob::Building { .. }, .. }
                )
            })
        }
        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        {
            let _ = requested;
            false
        }
    }

    /// Switches this window's native surface transparency to `transparent`.
    ///
    /// Explicit transparency requests always clear any deferred backdrop auto-promotion flag.
    #[doc(hidden)] pub fn set_window_transparent(
        &mut self,
        event_loop: &ActiveEventLoop,
        transparent: bool,
    ) {
        self.backdrop_wants_transparent = false;
        if self.life.finished() || self.poll_gpu_loss() {
            return;
        }
        let has_window = self.win.is_some();
        let shown = self.life.shown();
        let has_live_gpu_surface =
            self.gpu.is_some() && self.win.as_ref().is_some_and(|w| w.surface.is_some());
        let strategy = decide_transparency_transition(
            self.options.transparent,
            transparent,
            has_window,
            shown,
            has_live_gpu_surface,
            TransparencyPlatform::current(self.wayland),
        );
        match strategy {
            TransparencyStrategy::NoOp => {}
            TransparencyStrategy::UpdateOptionsOnly => {
                self.options.transparent = transparent;
                self.app.rt_mut().set_transparent(transparent);
            }
            TransparencyStrategy::DropHiddenWindow => {
                self.options.transparent = transparent;
                self.teardown_native_window_keeping_gpu(false);
                self.app.rt_mut().set_transparent(transparent);
                self.clear_backdrop_runtime_state();
            }
            TransparencyStrategy::ReconfigureInPlace => {
                self.reconfigure_transparency_in_place(transparent);
            }
            TransparencyStrategy::RecreateNative => {
                self.recreate_for_transparency(event_loop, transparent);
            }
        }
    }

    /// Reconfigures surface alpha mode and window transparency hint in place on platforms that
    /// support it (Linux Wayland and macOS GPU surfaces).
    fn reconfigure_transparency_in_place(&mut self, transparent: bool) {
        let was_transparent = self.options.transparent;
        let srgb_blend = self.app.rt().srgb_blend();
        let wide_color = self.wide_color;
        let wide_color_blend = self.wide_color_blend;
        let vsync = self.vsync;
        let present_mode = self.present_mode;
        let wayland = self.wayland;
        let key = self.native_handle.key().to_owned();
        let Some(client_frame) = self.win.as_ref().map(|w| self.client_frame(&w.window)) else {
            return;
        };
        let actual_transparent = {
            let (Some((gpu, _)), Some(w)) = (self.gpu.as_ref(), self.win.as_mut()) else {
                return;
            };
            let Some(surface) = w.surface.as_ref() else {
                return;
            };

            let mut next_config = w.config.clone();
            if next_config.width > 0 && next_config.height > 0 {
                let Some((_, translucent)) = surface_config_with_present_mode(
                    surface,
                    &gpu.adapter,
                    (next_config.width, next_config.height),
                    srgb_blend,
                    wayland,
                    wide_color,
                    wide_color_blend,
                    vsync,
                    present_mode,
                    next_config.desired_maximum_frame_latency,
                ) else {
                    return;
                };
                next_config.alpha_mode = rune_gpu::CompositeAlphaMode::Opaque;
                set_window_alpha(&mut next_config, gpu, transparent, client_frame, translucent);
            } else if !transparent && !client_frame {
                next_config.alpha_mode = rune_gpu::CompositeAlphaMode::Opaque;
            }

            let defer_wayland_transparent = should_defer_wayland_transparent(
                wayland,
                was_transparent,
                transparent,
                w.is_panel(),
                w.config.alpha_mode,
                next_config.alpha_mode,
                (next_config.width, next_config.height),
            );
            if !w.is_panel() && !defer_wayland_transparent {
                w.window.set_transparent(transparent);
                #[cfg(target_os = "macos")]
                w.native.background_color.reset();
            }
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            if !defer_wayland_transparent {
                w.native.wayland_pending_transparent = false;
            }

            let mut configure_ok = true;
            if next_config.alpha_mode != w.config.alpha_mode
                && next_config.width > 0
                && next_config.height > 0
            {
                if let Err(err) = configure_checked(surface, gpu, &next_config) {
                    if !w.is_panel() && !defer_wayland_transparent {
                        w.window.set_transparent(was_transparent);
                        #[cfg(target_os = "macos")]
                        w.native.background_color.reset();
                    }
                    eprintln!("rune: could not switch transparency for {key}: {}", err.message);
                    rune_core::diagnostic::emit(
                        rune_core::diagnostic::DiagnosticSubsystem::Surface,
                        rune_core::diagnostic::DiagnosticSeverity::Degraded,
                        rune_core::diagnostic::DiagnosticCode::SurfaceTransparencyUnavailable,
                        Some(key.as_str()),
                        format!("could not switch transparency: {}", err.message),
                    );
                    configure_ok = false;
                } else {
                    w.config.alpha_mode = next_config.alpha_mode;
                    w.bump_swap_generation();
                }
            }

            if configure_ok {
                #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                {
                    w.native.wayland_under_alpha.reset();
                    if defer_wayland_transparent {
                        w.native.wayland_pending_transparent = true;
                    }
                }
                let effective_srgb = effective_srgb_blend_for_config(&w.config, srgb_blend);
                let target_format = w.composition_target_format(effective_srgb);
                w.alpha = alpha_pass(gpu, transparent, &w.config, target_format);
                w.damage.reset();
                w.presented = None;
                Some(transparent && w.config.alpha_mode != rune_gpu::CompositeAlphaMode::Opaque)
            } else {
                None
            }
        };
        let Some(actual_transparent) = actual_transparent else {
            #[cfg(target_os = "macos")]
            self.sync_macos_window_background();
            return;
        };
        if transparent && !actual_transparent {
            eprintln!("transparency unavailable for {key}; using an opaque window");
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Surface,
                rune_core::diagnostic::DiagnosticSeverity::Degraded,
                rune_core::diagnostic::DiagnosticCode::SurfaceTransparencyUnavailable,
                Some(key.as_str()),
                "transparency unavailable; using an opaque window",
            );
        }
        self.options.transparent = transparent;
        self.app.rt_mut().set_transparent(actual_transparent);
        self.sync_window_backdrop(false);
        #[cfg(target_os = "macos")]
        self.sync_macos_window_background();
        if self.life.shown() && let Some(w) = &self.win {
            w.request_redraw();
        }
    }

    /// Recreates the live native window under the same [`WindowHandle`](crate::WindowHandle) with
    /// `transparent`, keeping the healthy `(Arc<Gpu>, Renderer)` alive across the swap.
    ///
    /// Fires `on_window_released` then `on_window` with no `on_close`, holds the replacement
    /// cloaked until its first frame (Windows `DWMWA_CLOAK` with DWM transitions suppressed; X11
    /// deferred map until first present), and preserves placement, maximized/full-screen/minimized
    /// state, window focus, and in-view keyboard focus.
    fn recreate_for_transparency(&mut self, event_loop: &ActiveEventLoop, transparent: bool) {
        self.record_live_window_state();
        let was_minimized = self.win.as_ref().is_some_and(Win::is_minimized_native);
        let had_focus = !was_minimized && self.win.as_ref().is_some_and(|w| w.window.has_focus());
        let was_concealed = self.native_handle.is_concealed();
        let old_gpu_ptr = self.gpu.as_ref().map(|(gpu, _)| std::sync::Arc::as_ptr(gpu).addr());

        self.teardown_native_window_keeping_gpu(true);
        self.options.transparent = transparent;
        if !transparent {
            self.app.rt_mut().set_transparent(false);
        }

        self.recreating_for_transparency = true;
        let result = self.try_create_with_fallback(event_loop, None, had_focus);
        self.recreating_for_transparency = false;
        self.finish_create(result);

        let new_gpu_ptr = self.gpu.as_ref().map(|(gpu, _)| std::sync::Arc::as_ptr(gpu).addr());
        if old_gpu_ptr.is_some() && new_gpu_ptr != old_gpu_ptr {
            let rt = self.app.rt_mut();
            rt.invalidate_text_atlas();
            rt.images.invalidate();
        }

        if let Some(w) = &self.win {
            if was_minimized {
                w.window.set_minimized(true);
            }
            if was_concealed && !self.native_handle.set_concealed(true) {
                eprintln!("rune: could not restore concealed state for {}", self.native_handle.key());
            }
        } else {
            self.clear_backdrop_runtime_state();
        }
        self.publish();
    }

    /// Drops the live native window and surface while keeping `self.gpu`, the text atlas, images,
    /// app state, and in-view keyboard focus intact. Fires `on_window_released` once; never runs
    /// `on_close`.
    #[doc(hidden)] pub fn teardown_native_window_keeping_gpu(&mut self, was_shown: bool) {
        self.idle_inhibit.release(); self.release_shortcuts_inhibit();
        self.reset_frame_hold();
        self.assert_no_live_frame_texture();
        if was_shown {
            self.rest_step(RestEvent::Unseen);
            self.recover_wake.disconnect();
            self.life.hide(crate::platform::reopen::stamp);
            self.shared.set_visible(false);
            self.app.rt_mut().minimize_step(MinimizeEvent::Lost);
            self.land_frame();
            self.land_opacity();
        }
        self.native_handle.clear_minimized_state();
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            if let Some(w) = &self.win {
                crate::platform::wayland::pointer::clear_window_focus(&w.window);
            }
            self.cancel_wayland_activation();
            self.flush_wayland_external_links(None);
        }
        // Clear held physical keys and tracked native focus so a key pressed on the old window
        // cannot stick and the replacement window's initial pre-focus blur cannot close it,
        // without disturbing in-view element keyboard focus (`kbd.focus`).
        self.app.keys_lost();
        self.app.rt_mut().reset_window_focus();
        if let Some(w) = &mut self.win {
            w.first_frame.hide();
        }
        #[cfg(target_os = "windows")]
        self.look_stale();
        self.secure_input.set(false);
        self.ime.clear();
        if let Some(w) = &self.win {
            w.window.set_ime_allowed(false);
        }
        self.app.set_live_visible(false);
        self.app.rt_mut().cancel_timer_frame();
        self.app.popup_cancel(&mut self.popup);
        self.app.file_dialog_cancel(&mut self.file_dialog);
        self.app.share_cancel();
        self.app.auth_session_cancel();
        self.app.user_presence_cancel();
        self.app.payment_cancel();
        self.app.frame_capture_cancel(crate::CaptureError::WindowClosed);
        self.cancel_window_after_presented();
        self.app.rt_mut().cancel_pointer();
        self.files = FileDrop::default();
        if let Some(w) = &mut self.win {
            w.apply_pointer_lock_core(self.app.rt_mut(), false);
            w.reset_cursor_core(self.app.rt());
        }
        self.mods = ModifiersState::empty();
        self.revoke_stall_present();
        if let Some(w) = &self.win {
            w.hide();
        }
        // Release the native hook while the old window handle is still valid (1:1 with on_window),
        // matching `Host::release_inner` immediately before dropping `self.win`.
        self.notify_window_released();
        #[cfg(target_os = "windows")]
        self.on_resize_sync_event(crate::window::win32::resize_sync::Event::Destroy);
        #[cfg(target_os = "windows")]
        if let Some(w) = self.win.as_mut() {
            let native = &mut w.native;
            native.native_views.clear_under_visuals(native.mode.handover());
            native.under_alpha.reset();
        }
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        if let Some(w) = self.win.as_mut() {
            let native = &mut w.native;
            native.materials.teardown(native.mode.handover_mut());
        }
        self.reset_frame_presented();
        #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
        {
            self.menus.detach_window();
            self.app.rt_mut().set_has_native_menubar(false);
        }
        self.win = None;
        #[cfg(target_os = "macos")]
        self.app.rt_mut().paint.set_native_materials(false);
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        self.app.rt_mut().paint.set_windows_acrylic_materials(false);
        self.clear_native_handle();
    }

    #[doc(hidden)] pub fn clear_backdrop_runtime_state(&mut self) {
        let rt = self.app.rt_mut();
        rt.set_window_backdrop(WindowBackdrop::None);
        #[cfg(any(
            target_os = "windows",
            all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
        ))]
        {
            rt.set_window_backdrop_supported_mask(0);
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            rt.set_wayland_blur_materials(false);
            rt.set_backdrop_opaque_fallback(false);
        }
    }
}

/// Whether switching a live window's transparency should defer clearing the `wl_surface` opaque
/// region until after the first alpha-format buffer is presented.
///
/// On wlroots (e.g. sway 1.12 / wlroots 0.20.2), clearing the opaque region in the same
/// `wl_surface.commit` as the swapchain's first alpha buffer recomputes scene visibility while
/// the node still holds the previous opaque buffer, leaving everything behind the window culled
/// until a move or resize (#12140).
#[inline]
pub(crate) fn should_defer_wayland_transparent(
    wayland: bool,
    was_transparent: bool,
    transparent: bool,
    is_panel: bool,
    prev_alpha: rune_gpu::CompositeAlphaMode,
    next_alpha: rune_gpu::CompositeAlphaMode,
    size: (u32, u32),
) -> bool {
    wayland
        && !was_transparent
        && transparent
        && !is_panel
        && prev_alpha == rune_gpu::CompositeAlphaMode::Opaque
        && next_alpha != rune_gpu::CompositeAlphaMode::Opaque
        && size.0 > 0
        && size.1 > 0
}

#[cfg(test)]
mod wayland_defer_tests {
    use super::should_defer_wayland_transparent;
    use rune_gpu::CompositeAlphaMode as Alpha;

    #[test]
    fn defers_only_wayland_opaque_to_alpha_transition_on_sized_window() {
        assert!(should_defer_wayland_transparent(true, false, true, false, Alpha::Opaque, Alpha::PreMultiplied, (800, 600)));
        assert!(!should_defer_wayland_transparent(false, false, true, false, Alpha::Opaque, Alpha::PreMultiplied, (800, 600)));
        assert!(!should_defer_wayland_transparent(true, true, true, false, Alpha::Opaque, Alpha::PreMultiplied, (800, 600)));
        assert!(!should_defer_wayland_transparent(true, true, false, false, Alpha::PreMultiplied, Alpha::Opaque, (800, 600)));
        assert!(!should_defer_wayland_transparent(true, false, true, true, Alpha::Opaque, Alpha::PreMultiplied, (800, 600)));
        assert!(!should_defer_wayland_transparent(true, false, true, false, Alpha::Opaque, Alpha::Opaque, (800, 600)));
        assert!(!should_defer_wayland_transparent(true, false, true, false, Alpha::PreMultiplied, Alpha::PreMultiplied, (800, 600)));
        assert!(!should_defer_wayland_transparent(true, false, true, false, Alpha::Opaque, Alpha::PreMultiplied, (0, 600)));
    }
}
