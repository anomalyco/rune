//! The open window: its surface, native handles, pacing and first-frame state.

use std::sync::Arc;
use std::time::Duration;

use winit::window::Window;

use super::*;
use crate::render::Gpu;
use crate::window::state::FirstFrame;
#[cfg(target_os = "windows")]
use crate::window::win32::covered_draw::CoveredDraw;

mod presentation;

/// How long `on_ready` waits for a first frame that never comes, as when the window opens
/// hidden or its drawable never arrives. A covered or occluded window doesn't wait for it.
pub(in crate::window) const READY_FALLBACK: Duration = Duration::from_secs(1);

pub(in crate::window) use super::retries::{SURFACE_TRIES, SurfaceRetries, SurfaceStep};
#[cfg(test)]
pub(in crate::window) use super::retries::SURFACE_BACKOFF;

/// The open window. Fields drop in order: what's native to the OS, then the surface before its
/// window. On Windows, `Drop` tears down `a11y`, swap-chain waits/tracking, video layers, `alpha`,
/// and `surface` first so the DXGI swap chain drops before `native`'s DirectComposition `Handover`
/// and `window` (`HWND`).
pub(in crate::window) struct Win {
    /// The OS accessibility adapter, which goes before the window it answers for.
    pub(in crate::window) a11y: Option<crate::a11y::Adapter>,
    #[cfg_attr(not(any(target_os = "macos", all(unix, not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    pub(in crate::window) native: Native,
    pub(in crate::window) first_frame: FirstFrame,
    /// The surface it draws into. None only while `Host::reattach` replaces it: the old surface
    /// has to go before the new one is made (a DX12 surface takes the window's one
    /// DirectComposition target, `Dx12SwapchainKind::DxgiFromVisual`) and before the device it
    /// drew with.
    pub(in crate::window) surface: Option<wgpu::Surface<'static>>,
    pub(in crate::window) config: wgpu::SurfaceConfiguration,
    /// Whether the surface's last configuration took. False after a refused one, and for a lost
    /// device: no drawable can be taken from it (`acquire`), and its next frame replaces the
    /// surface and the device it drew with (`Host::reattach`).
    pub(in crate::window) surface_ok: bool,
    /// Monotonic swap-chain configuration generation (`0` when no GPU surface is attached).
    /// Stored directly on `Win` so moving `wgpu::Surface` into `Win` preserves its generation.
    pub(in crate::window) swap_generation: u64,
    /// How many times in a row a frame tried to replace that surface and device, and the wait
    /// between tries (`SurfaceRetries`).
    pub(in crate::window) surface_retries: SurfaceRetries,
    pub(in crate::window) window: Arc<Window>,
    /// When to redraw after a frame that had no drawable, or the next frame of motion when no
    /// display link paces it (macOS) (`Backoff`).
    pub(in crate::window) backoff: Backoff,
    /// When a hidden launcher renders the changes it hasn't yet.
    pub(in crate::window) hidden_pace: HiddenPace,
    pub(in crate::window) cursor: crate::cursor::os::OsCursor,
    pub(in crate::window) pointer_grab: crate::window::pointer_lock::WindowPointerGrab,
    pub(in crate::window) alpha: Option<crate::render::surface_alpha::AlphaSurface>,
    /// The pass that fades the content outside the arcs a Wayland client-side frame leaves its
    /// bottom corners (`surface::corners`), once a surface here composites alpha.
    pub(in crate::window) corners: Option<crate::render::csd_corners::CsdCorners>,
    /// The frame a due timer asked for, until the window draws it, and whether only it asked
    /// (`TimerFrame`).
    pub(in crate::window) timer_frame: TimerFrame,
    /// Whether only its loops asked for the next frame (`LoopFrame`).
    pub(in crate::window) loop_frame: LoopFrame,
    /// What its last frames changed, so the next redraws only that (`damage`).
    pub(in crate::window) damage: damage::Damage,
    /// The last frame presented, while the window rests.
    pub(in crate::window) presented: Option<Presented>,
    /// A frame asked for while other windows covered it, still to draw (`CoveredDraw`).
    #[cfg(target_os = "windows")]
    pub(in crate::window) covered_draw: CoveredDraw,
    /// Its next frame (`redraw`).
    pub(in crate::window) redraw: std::cell::Cell<Redraw>,
}

#[cfg(target_os = "macos")]
impl Drop for Win {
    fn drop(&mut self) {
        // Cancel any pending off-thread Metal completion wake and invalidate the surface
        // generation before native views/observers and the surface drop.
        self.native.slot_wake.detach_surface(self.surface.as_ref());
    }
}

#[cfg(target_os = "windows")]
impl Drop for Win {
    fn drop(&mut self) {
        // Detach hosted native view HWNDs back to their parking window while `window` is still
        // live, then release the accessibility adapter, swap-chain waits/tracking, video layers,
        // and GPU surfaces before `native` (which owns the DirectComposition `Handover`) and
        // `window` (`HWND`) drop.
        self.native.native_views.detach_all();
        self.a11y.take();
        self.native.slot.reset();
        self.native.dxgi_present.reset();
        #[cfg(feature = "media")]
        self.native.video_layers.release(None);
        self.alpha.take();
        self.surface.take();
    }
}

/// Maps `WindowHandle::flash(on)` to winit's non-focus-stealing attention hint on non-Windows
/// platforms (`Informational` for `true`, `None` to clear).
#[cfg(any(not(target_os = "windows"), test))]
pub(in crate::window) const fn user_attention_for_flash(
    on: bool,
) -> Option<winit::window::UserAttentionType> {
    if on { Some(winit::window::UserAttentionType::Informational) } else { None }
}

impl Win {
    /// Current swap-chain configuration generation (`0` when no GPU surface is attached).
    #[inline]
    pub(in crate::window) fn swap_generation(&self) -> u64 {
        if self.surface.is_some() { self.swap_generation } else { 0 }
    }

    /// Advances `swap_generation` after a GPU surface is attached or reconfigured.
    #[inline]
    pub(in crate::window) fn bump_swap_generation(&mut self) -> u64 {
        let next = super::configure::next_generation();
        self.swap_generation = next;
        next
    }

    /// Windows: its next frame waits for room in the swap chain, and comes when there is (`slot`).
    pub(in crate::window) fn waits_for_slot(&self) -> bool {
        #[cfg(target_os = "windows")]
        return self.native.slot.waiting();
        #[cfg(not(target_os = "windows"))]
        false
    }

    /// Asks for a frame: now, or at the turn's end while the window paints (`Redraw`).
    #[cfg_attr(feature = "frame-profile", track_caller)]
    pub(in crate::window) fn request_redraw(&self) { self.redraw_step(RedrawEvent::Ask(crate::time::now())); }

    /// Advances `Redraw`, enforcing opt-in desktop `FrameCap` pacing on Windows and Linux.
    pub(in crate::window) fn advance_redraw(&self, event: RedrawEvent) -> (Redraw, RedrawEffect) {
        #[cfg(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        { self.advance_redraw_capped(event) }
        #[cfg(not(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))))]
        { self.redraw.get().step(event) }
    }

    #[cfg_attr(feature = "frame-profile", track_caller)]
    pub(in crate::window) fn redraw_step(&self, event: RedrawEvent) {
        let (next, effect) = self.advance_redraw(event);
        self.redraw.set(next);
        #[cfg(feature = "frame-profile")]
        if matches!(event, RedrawEvent::Ask(_)) || effect != RedrawEffect::None { crate::frame::live_log::asked(std::panic::Location::caller()); }
        if effect == RedrawEffect::Request { self.window.request_redraw(); }
    }

    /// Matches the drawable to the window's size; false when it already did or when the reported
    /// size is zero or exceeds the texture limit (keeping the previous drawable until a valid size
    /// arrives). A surface that refuses the new size is marked so its next frame replaces it
    /// (`Host::reattach`) rather than drawing into a surface wgpu has no presentation for.
    pub(in crate::window) fn resize_surface(
        &mut self,
        gpu: Option<&Gpu>,
        size: winit::dpi::PhysicalSize<u32>,
        meter: &mut crate::frame::surface_stats::SurfaceMeter,
    ) -> bool {
        let max_dim = super::max_surface_dim(gpu);
        let (width, height) = super::drawable_size(Some((self.config.width, self.config.height)), (size.width, size.height), max_dim);
        #[cfg(x11)]
        if size.width > 0 && size.height > 0 && size.width <= max_dim && size.height <= max_dim {
            self.native.x11_pending_resize.clear();
        }
        if (self.config.width, self.config.height) == (width, height) { return false; }
        self.config.width = width;
        self.config.height = height;
        self.damage.reset();
        #[cfg(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        {
            self.arm_frame_cap_urgent();
            self.on_settle_pace_display_changed();
        }
        // No surface: `Host::reattach` is between the old one and the new, and takes this size
        // from the window itself; or the CPU renderer draws it, whose buffer follows this size.
        let (Some(surface), Some(gpu)) = (&self.surface, gpu) else { return true };
        let configured = super::configure(surface, gpu, &self.config);
        // DX12 `configure` calls `ResizeBuffers` on the same swap chain, preserving its waitable
        // semaphore and count; only a failed configure drops the swap chain.
        #[cfg(target_os = "windows")]
        self.native.slot.reconfigured(configured.is_ok());
        #[cfg(target_os = "macos")]
        if configured.is_ok() { self.note_surface_configured(); }
        if let Err(error) = configured {
            let msg = format!("a window's surface refused its new size: {error}");
            eprintln!("rune: {msg}");
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Surface,
                rune_core::diagnostic::DiagnosticSeverity::Error,
                rune_core::diagnostic::DiagnosticCode::SurfaceConfigureFailed,
                meter.name(),
                &msg,
            );
            self.surface_ok = false;
        } else {
            rune_core::diagnostic::reset_code_for_window(
                rune_core::diagnostic::DiagnosticCode::SurfaceConfigureFailed,
                meter.name(),
            );
            self.bump_swap_generation();
            meter.configured();
            if let Some(alpha) = &mut self.alpha { alpha.resize(&gpu.device, (width, height)); }
            #[cfg(target_os = "macos")]
            if let Some(shadow) = &self.native.shadow { shadow.redraw(); }
        }
        true
    }

    pub(in crate::window) fn focus(&self) {
        #[cfg(target_os = "macos")]
        if let Some(panel) = &self.native.panel { panel.request_keys(); return; }
        self.window.focus_window();
    }

    /// Requests (`true`) or clears (`false`) non-focus-stealing user attention without raising,
    /// unminimizing, or requesting keyboard focus.
    pub(in crate::window) fn flash(&self, on: bool) {
        #[cfg(target_os = "windows")]
        if crate::platform::win32::is_live_window(&self.window) {
            crate::platform::win32::taskbar::flash(&self.window, on);
        }
        #[cfg(not(target_os = "windows"))]
        self.window.request_user_attention(user_attention_for_flash(on));
    }

    /// Whether this window is backed by an adopted macOS `NSPanel`.
    pub(in crate::window) fn is_panel(&self) -> bool {
        #[cfg(target_os = "macos")]
        return self.native.panel.is_some();
        #[cfg(not(target_os = "macos"))]
        false
    }

    /// Whether the native window is currently minimized. Adopted macOS panels never minimize,
    /// avoiding a `isMiniaturized` query on winit's hidden source `NSWindow`.
    pub(in crate::window) fn is_minimized_native(&self) -> bool {
        !self.is_panel() && self.window.is_minimized() == Some(true)
    }

    /// Whether the native window is currently maximized. Adopted macOS panels never maximize,
    /// avoiding winit's borderless `is_zoomed` style-mask mutation on the hidden source `NSWindow`.
    pub(in crate::window) fn is_maximized(&self) -> bool {
        if self.is_panel() { return false; }
        #[cfg(target_os = "macos")]
        { crate::window::chrome::mac::is_maximized(&self.window) }
        #[cfg(not(target_os = "macos"))]
        { self.window.is_maximized() }
    }

    /// Reconciles the macOS full-screen watch against the live window's winit and AppKit flags.
    #[cfg(target_os = "macos")]
    pub(in crate::window) fn sync_full_screen(&self) {
        if self.is_panel() { return; }
        let winit_full_screen = self.window.fullscreen().is_some();
        let style_mask_full_screen = crate::window::chrome::mac::style_mask_full_screen(&self.window);
        self.native.full_screen.sync(winit_full_screen, style_mask_full_screen);
    }

    /// Current macOS full-screen transition phase. Adopted panels always stay `Windowed`.
    #[cfg(target_os = "macos")]
    pub(in crate::window) fn full_screen_state(&self) -> crate::window::chrome::full_screen::State {
        if self.is_panel() { return crate::window::chrome::full_screen::State::Windowed; }
        self.native.full_screen.state()
    }

    /// Whether the native window is currently full screen. Adopted macOS panels never enter
    /// full screen. On macOS this reads the window's transition watch so full-screen state flips
    /// at AppKit's `WillEnter` / `WillExit` notifications instead of waiting for winit's `DidExit`.
    pub(in crate::window) fn is_full_screen(&self) -> bool {
        #[cfg(target_os = "macos")]
        { crate::window::chrome::full_screen::window_is_full_screen(self.native.full_screen.state(), self.is_panel()) }
        #[cfg(not(target_os = "macos"))]
        { !self.is_panel() && self.window.fullscreen().is_some() }
    }

    /// Carries out a titlebar action (`Drag` or `DoubleClick`) on the window's live native
    /// target. Adopted macOS panels drag the `NSPanel` directly and ignore `DoubleClick` so
    /// neither `miniaturize:` nor `zoom:` (nor winit's borderless `setStyleMask:` / frame
    /// fallback) can reach winit's hidden source `NSWindow`.
    pub(in crate::window) fn titlebar_action(&self, action: crate::runtime::TitlebarAction) {
        match crate::window::chrome::titlebar_target(action, self.is_panel()) {
            crate::window::chrome::TitlebarTarget::DragPanel => {
                #[cfg(target_os = "macos")]
                if let Some(panel) = &self.native.panel { panel.drag_window(); }
            }
            crate::window::chrome::TitlebarTarget::DragWindow => {
                self.window.drag_window().ok();
            }
            crate::window::chrome::TitlebarTarget::DoubleClickWindow => {
                crate::window::chrome::titlebar_double_click(&self.window);
            }
            crate::window::chrome::TitlebarTarget::Ignore => {}
        }
    }

    /// Carries out a titlebar action while fencing `TitlebarAction::DoubleClick` in `rt`'s press
    /// machine so clicks whose native timestamps precede the end of a blocking toggle (macOS
    /// `NSWindow::zoom:`) are dropped instead of replaying queued drags and zooms.
    pub(in crate::window) fn run_titlebar_action(
        &self,
        rt: &mut crate::runtime::RuntimeCore,
        action: crate::runtime::TitlebarAction,
    ) {
        rt.run_titlebar_action_with(action, |a| self.titlebar_action(a));
    }

    /// Maximizes or restores this window. Adopted macOS panels ignore it.
    pub(in crate::window) fn toggle_maximized(&self) {
        if self.is_panel() { return; }
        crate::window::chrome::toggle_maximized(&self.window);
    }

    /// Triggers macOS standard window zoom (`performZoom:` / `zoom:`), or toggles maximized state
    /// on other desktop platforms. Adopted macOS panels ignore it.
    pub(in crate::window) fn zoom(&self) -> bool {
        if self.is_panel() { return false; }
        #[cfg(target_os = "macos")]
        { crate::window::chrome::mac::zoom(&self.window) }
        #[cfg(not(target_os = "macos"))]
        { crate::window::chrome::toggle_maximized(&self.window); true }
    }

    /// Restores a maximized window before applying an explicit outer frame on non-macOS/non-Win32
    /// desktop platforms.
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    pub(in crate::window) fn unmaximize(&self) {
        if self.is_maximized() { self.window.set_maximized(false); }
    }

    /// Sets this window's full-screen state (`true` to enter, `false` to exit). Adopted macOS
    /// panels ignore it.
    pub(in crate::window) fn set_full_screen(&self, full_screen: bool) {
        if self.is_panel() { return; }
        #[cfg(target_os = "windows")]
        let changing = full_screen != self.is_full_screen();
        #[cfg(target_os = "windows")]
        if changing {
            // Cloak with DWM transitions disabled until the resized frame lands so DWM never
            // composes the classic frame, a transition ghost, or a stale-size swap chain.
            self.native.cloak.hold_transition(&self.window, crate::time::now() + READY_FALLBACK);
        }
        crate::window::chrome::set_full_screen(&self.window, full_screen);
        #[cfg(target_os = "windows")]
        if changing {
            self.request_redraw();
        }
    }

    /// Takes this window full screen or brings it back. Adopted macOS panels ignore it.
    pub(in crate::window) fn toggle_full_screen(&self) {
        #[cfg(target_os = "macos")]
        {
            if let Some(target) = crate::window::chrome::full_screen::toggle_target(self.native.full_screen.state(), self.is_panel()) {
                self.set_full_screen(target);
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            if self.is_panel() { return; }
            self.set_full_screen(!self.is_full_screen());
        }
    }

    /// Starts an interactive OS/compositor window resize from `edge`, returning whether the
    /// platform accepted the resize request. Ignored on macOS and on adopted panels.
    pub(in crate::window) fn drag_resize_window(&self, edge: crate::ResizeEdge) -> bool {
        if self.is_panel() { return false; }
        #[cfg(not(target_os = "macos"))]
        {
            self.window.drag_resize_window(edge.into()).is_ok()
        }
        #[cfg(target_os = "macos")]
        {
            let _ = edge;
            false
        }
    }
}

#[cfg(test)]
#[path = "win_tests.rs"]
mod tests;
