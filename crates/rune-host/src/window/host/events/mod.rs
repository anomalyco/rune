//! Events a host handles: resuming, input while hidden, the fn key, file drops, and user and
//! window events.

use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::window::{Theme, Window, WindowId};

use super::stepping::FrameMove;
use super::{Host, WindowApp};
use crate::window::DriverBridge;
use crate::app::Shared;
use crate::input::host_events;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
use crate::window::chrome::float_on_open;
use crate::window::chrome::{self, sync_chrome_core, sync_platform_core};
#[cfg(target_os = "macos")]
use crate::window::chrome::mac;
use crate::window::file_drop::{FileDrop, FileStep};
use crate::window::keys::map_mods;
use crate::window::shell_hooks::ShortcutsGuard;
use crate::window::state::{Cover, RestEvent, ResumeAction, resume_action};
#[cfg(not(target_os = "macos"))]
use crate::window::surface::RedrawEvent;
use crate::window::surface::Win;
use crate::window::{WakeEvent, gesture_step, pointer_button};


#[doc(hidden)] pub mod a11y;
mod files;
mod paint;
mod user;
#[doc(hidden)] pub mod window;
#[doc(hidden)] pub use a11y::A11yTurnState;
#[doc(hidden)] pub use window::window_key_fallback;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use paint::clear_quiet_on_expose;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use user::{note_validated_macos_slot_wake, note_wake_pacing, resolve_live_wake_touch};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use window::{clear_surface_cover_on_resize, is_windows_close_chord, resolve_window_key_fallback};

impl Host {
    #[doc(hidden)] pub fn resume(&mut self, event_loop: &ActiveEventLoop) {
        if self.started {
            return;
        }
        // Updates queued before launch (the link that launched the app) show in the first frame.
        self.app.drain_startup(&self.shortcuts, &mut self.menus);
        self.apply_tx_color_scheme();
        self.apply_tx_window_appearance(event_loop);
        self.apply_tx_resize_anchor();
        self.apply_tx_size_limits();
        self.apply_tx_aspect_ratio();
        self.apply_tx_keep_awake();
        self.apply_tx_inhibit_shortcuts();
        self.apply_tx_system_chrome();

        if let Some(scheme) = self.shared.take_color_scheme() {
            self.set_app_color_scheme(scheme);
        }
        match resume_action(self.launcher(), self.open_at_start, self.options.visible, self.wayland) {
            ResumeAction::Launcher { reveal } => {
                self.create(event_loop, None, false);
                if !self.life.finished() && reveal { self.reveal_launcher(event_loop); }
            }
            ResumeAction::Open => {
                let token = self.take_startup_activation_token();
                self.open(event_loop, token);
            }
            ResumeAction::Defer => {}
        }
        self.started = true;
        if !self.life.finished() { self.drain(event_loop, false); }
    }

    /// A hidden window delivers queued input without drawing, such as the releases of the
    /// modifier keys held when it hid, rather than when it next shows. A shown window's
    /// redraw delivers it, as does a hidden launcher's.
    #[doc(hidden)] pub fn hidden_input(&mut self, event_loop: &ActiveEventLoop) {
        if self.poll_gpu_loss() { return; }
        if !self.started || self.life.finished() || self.win.as_ref().is_some_and(|_| self.life.shown() || self.launcher()) { return; }
        if !(self.app.rt().has_input_waiting() || self.app.rt().keys_queued() || self.app.rt().drag_ends_pending()) { return; }
        self.app.hidden_wake();
        let _ = self.app.rt_mut().take_hold_frame();
        self.clipboard.flush_core(self.app.rt_mut());
        self.shell(event_loop);
    }

    /// Drains queued keyboard input immediately without acquiring, encoding, or presenting a
    /// drawable when [`KeyboardDispatch::Immediate`](crate::KeyboardDispatch::Immediate) is
    /// active for this window. Visual presentation still waits for normal frame pacing.
    #[doc(hidden)] pub fn dispatch_immediate_keyboard(&mut self, event_loop: &ActiveEventLoop) -> bool {
        self.keyboard_dispatch.effective().is_immediate() && self.run_immediate_dispatch(event_loop)
    }

    /// Drains queued pointer press/release input immediately without acquiring, encoding, or
    /// presenting a drawable when [`PointerDispatch::Immediate`](crate::PointerDispatch::Immediate)
    /// is active for this window. Visual presentation still waits for normal frame pacing.
    #[doc(hidden)] pub fn dispatch_immediate_pointer(&mut self, event_loop: &ActiveEventLoop) -> bool {
        self.pointer_dispatch.effective().is_immediate() && self.run_immediate_dispatch(event_loop)
    }

    #[doc(hidden)] pub fn run_immediate_dispatch(&mut self, event_loop: &ActiveEventLoop) -> bool {
        if self.poll_gpu_loss() || !self.started || self.life.finished() {
            return false;
        }
        if !self.app.rt().has_input_waiting() {
            return false;
        }
        let now = crate::time::now();
        let compositing = self.app.compositor_animating();
        let can_hold = self.can_hold_frame(compositing, now);
        let _ = self.app.rt_mut().take_hold_frame();
        if !self.app.immediate_input_step(true, &mut self.clock, now, compositing) {
            return false;
        }
        let asked_hold = self.app.rt_mut().take_hold_frame();
        // Clear resting-frame caches so the next paced draw presents the updated frame and
        // cannot take quiet-timer, loop-only, macOS satisfied-paint, or stale handover skips.
        self.idle = false;
        if let Some(l) = self.win.as_mut() {
            if let Some(action) = self.app.rt_mut().take_titlebar_action()
                && l.run_titlebar_action(self.app.rt_mut(), action)
            {
                finish_host_titlebar_action(&mut *self.app, action);
            }
            if let Some(edge) = self.app.rt_mut().take_window_resize_drag()
                && l.drag_resize_window(edge)
            {
                cancel_os_grab_pointer(&mut *self.app);
            }
            crate::window::Presented::invalidate(&mut l.presented);
            l.timer_frame.no_longer_quiet();
            l.loop_frame.touched();
            #[cfg(target_os = "windows")]
            if let crate::window::win32::handover::SurfaceMode::HandingOver { done, readback, paused, since, .. } = &mut l.native.mode
                && crate::window::win32::handover::waiting::should_pause_handover(true, false, false, done.is_some())
            {
                if !*paused { crate::marks::mark("gpu.window.paused"); }
                (*done, *readback, *paused, *since) = (None, None, true, now);
            }
            if self.life.shown() {
                let menu_scheme = match self.args.theme.as_deref() {
                    Some("light") => crate::ColorScheme::Light,
                    Some("dark") => crate::ColorScheme::Dark,
                    _ => self.color_scheme.effective_for_window(crate::window::app_color_scheme()),
                };
                sync_platform_core(
                    l,
                    self.app.rt_mut(),
                    &mut self.secure_input,
                    &mut self.ime,
                    self.ime_waits,
                    &self.clipboard,
                    menu_scheme,
                );
                crate::haptics::flush_live(self.app.rt_mut(), self.life.uncovered() && !l.minimized());
                if self.app.rt_mut().take_urgent_frame() && !l.backing_off(now) {
                    l.admit_urgent_frame();
                }
            } else {
                self.clipboard.flush_core(self.app.rt_mut());
                crate::haptics::flush_live(self.app.rt_mut(), false);
            }
        } else {
            self.clipboard.flush_core(self.app.rt_mut());
            crate::haptics::flush_live(self.app.rt_mut(), false);
        }
        #[cfg(target_os = "windows")]
        self.sync_windows_input_pane_focus();
        self.start_pending_drag_out();
        self.shell(event_loop);
        if !self.life.finished() && !event_loop.exiting() && !self.gpu_loss_failed() {
            let can_hold = can_hold && self.post_shell_can_hold(now);
            let _ = self.arm_or_redraw_frame_hold(asked_hold, can_hold, now);
        } else {
            self.reset_frame_hold();
        }
        true
    }
}

/// Runs the updates queued before launch with `run`, as the host `shortcuts` guards, as every
/// later drain does, so an activation queued before launch runs in its place among them.
#[doc(hidden)] pub fn startup_updates<S: 'static>(shared: &Shared<S>, shortcuts: &ShortcutsGuard, run: impl FnMut(crate::app::Update<S>)) {
    let _receiving = shortcuts.receiving();
    shared.take_updates().into_iter().for_each(run);
}

/// Cancels all active touchscreen contacts before cancelling pointer capture when an OS-level grab
/// (window drag, resize, or system window menu) takes over, so `RuntimeCore::touching()` cannot
/// stay stuck `true` and suppress subsequent mouse input.
#[doc(hidden)] pub fn cancel_os_grab_pointer(app: &mut dyn WindowApp) {
    if app.rt().touching() {
        app.driver(|rt, driver| rt.cancel_touch(driver));
    }
    app.rt_mut().cancel_pointer();
}

/// Cancels active touch and pointer state for an OS-level grab and immediately pushes the updated
/// OS cursor onto `win`.
#[doc(hidden)] pub fn finish_os_grab(app: &mut dyn WindowApp, win: &mut Win) {
    cancel_os_grab_pointer(app);
    let focused = win.window.has_focus();
    win.apply_cursor_core(app.rt(), focused);
}

/// Releases host-side pointer and touch state after an OS window drag starts so a swallowed
/// button-up or touch-end cannot leave contacts, buttons, or captures stuck. Cancels touch and
/// pointer outright when any touch contact or element pointer interaction is active; on a bare
/// mouse titlebar drag, releases via `release_off_plane(Primary)` so `buttons_down` and hover
/// clear while keeping `TitlebarPress::Armed(Pair)` intact for double-click zoom. Leaves
/// `TitlebarAction::DoubleClick` untouched. Returns `true` when `action` was
/// `TitlebarAction::Drag`.
#[doc(hidden)] pub fn finish_host_titlebar_action(
    app: &mut dyn WindowApp,
    action: crate::runtime::TitlebarAction,
) -> bool {
    if action != crate::runtime::TitlebarAction::Drag {
        return false;
    }
    if app.rt().touching() || app.rt().has_active_pointer_interaction() {
        cancel_os_grab_pointer(app);
    } else if app.rt().any_button_down() {
        let _ = app.release_off_plane(crate::PointerButton::Primary);
    }
    true
}

/// Logical-point deadzone for pure-hover subpixel jitter while a viewport is actively scrolling
/// (e.g. slight finger drift during a two-finger trackpad scroll). Ignores sub-half-point jitter
/// so it neither cancels scroll hover-hold nor downgrades `TouchKind::WheelOnly` (`PoseOnly`
/// retained scrolling) to `TouchKind::Other`.
const SCROLL_HOVER_DEADZONE: f32 = 0.5;

thread_local! {
    /// Latest subpixel view-space hover point suppressed by [`is_subpixel_scroll_hover_jitter`]
    /// for a given `RuntimeCore::residency_window_id()`, applied before mouse button targeting so
    /// clicks across a 1-px border never use the pre-jitter coordinate.
    static SUPPRESSED_SCROLL_HOVER: std::cell::Cell<Option<(u64, f32, f32)>> =
        const { std::cell::Cell::new(None) };
}

#[doc(hidden)] pub fn clear_suppressed_scroll_hover(window_id: u64) {
    SUPPRESSED_SCROLL_HOVER.with(|c| {
        if c.get().is_some_and(|(id, _, _)| id == window_id) {
            c.set(None);
        }
    });
}

#[doc(hidden)] pub fn take_suppressed_scroll_hover(window_id: u64) -> Option<(f32, f32)> {
    SUPPRESSED_SCROLL_HOVER.with(|c| {
        let (id, x, y) = c.get()?;
        if id == window_id {
            c.set(None);
            Some((x, y))
        } else {
            None
        }
    })
}

#[inline]
fn is_small_hover_displacement(prev: Option<(f32, f32)>, x: f32, y: f32) -> bool {
    let Some((px, py)) = prev else {
        return false;
    };
    (x - px).abs() < SCROLL_HOVER_DEADZONE && (y - py).abs() < SCROLL_HOVER_DEADZONE
}

#[cfg(any(test, feature = "test-hooks"))]
#[inline]
fn is_subpixel_scroll_hover_jitter_at(
    active_scroll: bool,
    active_pointer_interaction: bool,
    any_button_down: bool,
    pointer_left: bool,
    prev: Option<(f32, f32)>,
    x: f32,
    y: f32,
) -> bool {
    is_small_hover_displacement(prev, x, y)
        && !active_pointer_interaction
        && !any_button_down
        && !pointer_left
        && active_scroll
}

#[inline]
#[doc(hidden)]
pub fn is_subpixel_scroll_hover_jitter(rt: &crate::runtime::RuntimeCore, x: f32, y: f32) -> bool {
    // Check small displacement first so ordinary pointer movement never scans scroll viewports.
    if !is_small_hover_displacement(rt.pointer(), x, y) {
        return false;
    }
    !rt.has_active_pointer_interaction()
        && !rt.any_button_down()
        && !rt.pointer_left()
        && !rt.scoped_pointer_telemetry().is_some_and(|t| t.kind == crate::PointerKind::Pen)
        && (rt.wheel_gesture_active()
            || rt.a11y_scroll_active()
            || rt.scroll.has_active_wheel_ease())
}

/// Applies a pointer move in view points, returning whether the host must request a redraw and
/// any OS drag-out session the move armed. Leaves `timer_frame` quiet and `loop_frame` untouched
/// when the move changed nothing the next frame would run or paint.
#[doc(hidden)] pub fn cursor_moved_core(
    app: &mut dyn WindowApp,
    timer_frame: &mut crate::window::surface::TimerFrame,
    loop_frame: &mut crate::window::surface::LoopFrame,
    x: f32,
    y: f32,
) -> (bool, Option<rune_transfer::drag_out::DragOutStart>) {
    let window_id = app.rt().residency_window_id();
    if is_subpixel_scroll_hover_jitter(app.rt(), x, y) {
        SUPPRESSED_SCROLL_HOVER.with(|c| c.set(Some((window_id, x, y))));
        return (false, None);
    }
    clear_suppressed_scroll_hover(window_id);
    let changed = app.observe_pointer(x, y);
    let drag_out = app.rt_mut().take_drag_out();
    let redraw = changed || drag_out.is_some();
    if redraw {
        timer_frame.no_longer_quiet();
        loop_frame.touched();
    }
    (redraw, drag_out)
}

/// Maps a physical-pixel pointer move through the window app's pointer map (or default
/// `input_scale`), leaving hover quietly when the point maps off-plane (`None`).
#[doc(hidden)] pub fn cursor_moved_physical_core(
    app: &mut dyn WindowApp,
    timer_frame: &mut crate::window::surface::TimerFrame,
    loop_frame: &mut crate::window::surface::LoopFrame,
    px: f64,
    py: f64,
) -> (bool, Option<rune_transfer::drag_out::DragOutStart>) {
    let Some((x, y)) = app.map_physical_point(px, py) else {
        clear_suppressed_scroll_hover(app.rt().residency_window_id());
        let redraw = app.rt_mut().observe_pointer_leave();
        if redraw {
            timer_frame.no_longer_quiet();
            loop_frame.touched();
        }
        return (redraw, None);
    };
    cursor_moved_core(app, timer_frame, loop_frame, x, y)
}

#[cfg(test)]
mod tests {
    use super::{
        SUPPRESSED_SCROLL_HOVER, clear_suppressed_scroll_hover, is_subpixel_scroll_hover_jitter_at,
        take_suppressed_scroll_hover,
    };

    #[test]
    fn subpixel_scroll_hover_jitter_suppressed_only_during_pure_hover_scroll() {
        assert!(is_subpixel_scroll_hover_jitter_at(true, false, false, false, Some((100.0, 200.0)), 100.2, 199.8));
        assert!(!is_subpixel_scroll_hover_jitter_at(true, false, false, false, Some((100.0, 200.0)), 100.5, 200.0));
        assert!(!is_subpixel_scroll_hover_jitter_at(false, false, false, false, Some((100.0, 200.0)), 100.1, 200.1));
        assert!(!is_subpixel_scroll_hover_jitter_at(true, true, false, false, Some((100.0, 200.0)), 100.1, 200.1));
        assert!(!is_subpixel_scroll_hover_jitter_at(true, false, true, false, Some((100.0, 200.0)), 100.1, 200.1));
        assert!(!is_subpixel_scroll_hover_jitter_at(true, false, false, true, Some((100.0, 200.0)), 100.1, 200.1));
        assert!(!is_subpixel_scroll_hover_jitter_at(true, false, false, false, None, 100.1, 200.1));
        assert!(!is_subpixel_scroll_hover_jitter_at(true, false, false, false, Some((100.0, 200.0)), f32::NAN, 200.0));
    }

    #[test]
    fn suppressed_scroll_hover_tracks_per_window_and_clears_on_take() {
        SUPPRESSED_SCROLL_HOVER.with(|c| c.set(Some((42, 100.3, 200.1))));
        assert_eq!(take_suppressed_scroll_hover(99), None);
        assert_eq!(take_suppressed_scroll_hover(42), Some((100.3, 200.1)));
        assert_eq!(take_suppressed_scroll_hover(42), None);

        SUPPRESSED_SCROLL_HOVER.with(|c| c.set(Some((42, 10.2, 20.4))));
        clear_suppressed_scroll_hover(99);
        assert_eq!(take_suppressed_scroll_hover(42), Some((10.2, 20.4)));
    }
}
