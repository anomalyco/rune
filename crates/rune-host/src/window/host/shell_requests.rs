//! What handlers and updates ask of the window itself, carried out by `Host::shell`:
//! minimizing it and showing the title they set.

use winit::event_loop::ActiveEventLoop;

use super::Host;
use crate::window::driver_bridge::DriverBridge;
use crate::window::state::{Rest, RestEvent};
use crate::window::surface::Redraw;

/// Whether a [`crate::window::rest::step`] transition from `before` to `after` emitted a
/// [`crate::window::RestEffect`] that invoked an app rest or active-trim hook (`App::on_rest` or
/// `App::on_active_trim`).
///
/// Matches every transition in `rest::step`:
/// - `Drawing -> Idle`: `RestEffect::GiveBackUnused` (`App::on_rest`).
/// - `Drawing | Idle -> Rested`: `RestEffect::GiveBackAll` (`App::on_rest`).
/// - `Drawing { soft_due: prev, .. } -> Drawing { soft_due: next, .. }` with `prev != next`:
///   `RestEffect::TrimUnused` (`App::on_active_trim`).
/// - `Drew` transitions (`Rested | Idle -> Drawing`, or `Drawing -> Drawing` with unchanged
///   `soft_due`) and no-op `Woke` / `Unseen` transitions return `false`.
#[doc(hidden)] pub fn rest_hook_ran(before: Rest, after: Rest) -> bool {
    match (before, after) {
        (Rest::Drawing { .. }, Rest::Idle) | (Rest::Drawing { .. } | Rest::Idle, Rest::Rested) => true,
        (Rest::Drawing { soft_due: prev, .. }, Rest::Drawing { soft_due: next, .. }) => prev != next,
        _ => false,
    }
}

/// Whether a shown, drawable window already has a redraw queued after a rest or active-trim hook
/// ran, so pending `Tx` wakes can wait for that upcoming frame instead of being scheduled now.
///
/// An unseen transition (`Rest::Rested`, from `RestEffect::GiveBackAll`) never defers wakes,
/// even when a stale `Redraw::Asked` was queued before the window hid, minimized, or covered.
#[doc(hidden)] pub fn rest_frame_requested(rest: Rest, drawable: bool, redraw: Option<Redraw>) -> bool {
    rest != Rest::Rested && drawable && redraw.is_some_and(|r| !matches!(r, Redraw::Idle | Redraw::Satisfied))
}

/// Narrow host seam for [`flush_rest_side_effects_core`] so unit tests exercise the exact
/// production flush order without an OS event loop or GPU surface.
#[doc(hidden)] pub trait RestFlushTarget {
    fn flush_clipboard(&mut self);
    fn run_shell(&mut self);
    fn publish_visible(&mut self);
    fn is_ended(&self) -> bool;
    fn has_frame_requested(&self) -> bool;
    fn schedule_pending_wakes(&mut self);
}

/// Executes the post-rest `Tx` side-effect flush sequence in strict order:
/// 1. Flush clipboard writes, clears, and reads queued by `on_rest` / `on_active_trim` before
///    shell close or quit can tear down the window or exit the loop.
/// 2. Run `Host::shell` for latched window, close, quit, and dialog requests.
/// 3. Flush any follow-up clipboard requests queued synchronously by shell callbacks or a nested
///    `RestEvent::Unseen` transition triggered while hiding the window.
/// 4. Publish updated window visibility (`SharedCore::set_visible`).
/// 5. Return `true` without scheduling wakes if the host finished or the event loop began exiting.
/// 6. Otherwise, when no drawable redraw is already queued, schedule pending `Tx` wakes so
///    `Host::wake_deadline` reflects them without waiting for an unrelated event.
#[doc(hidden)] pub fn flush_rest_side_effects_core(target: &mut impl RestFlushTarget) -> bool {
    target.flush_clipboard();
    target.run_shell();
    target.flush_clipboard();
    target.publish_visible();
    if target.is_ended() {
        return true;
    }
    if !target.has_frame_requested() {
        target.schedule_pending_wakes();
    }
    false
}

fn minimize_ignored(what: &str) {
    if cfg!(debug_assertions) { eprintln!("rune: minimize ignored: {what} can't minimize"); }
}

/// Whether a shown window is allowed to carry out a minimize request.
///
/// Panels, launchers, and click-through overlays never minimize. Decorated windows minimize
/// whenever `WindowButtons::MINIMIZE` is enabled. Borderless windows minimize on Windows and
/// Linux when resizable and `WindowButtons::MINIMIZE` is enabled, so apps drawing their own
/// frame can minimize; macOS AppKit cannot miniaturize borderless `NSWindow`s, and
/// non-resizable borderless windows (HUDs, pop-ups, launchers) remain rejected.
#[doc(hidden)] pub fn can_minimize(
    is_macos: bool,
    is_panel: bool,
    click_through: bool,
    borderless: bool,
    resizable: bool,
    has_minimize_button: bool,
) -> Result<(), &'static str> {
    if is_panel { return Err("a panel"); }
    if click_through { return Err("an overlay"); }
    if !has_minimize_button { return Err("a window without a minimize button"); }
    if borderless && (is_macos || !resizable) {
        return Err("a window without a minimize button");
    }
    Ok(())
}

impl Host {
    /// `Tx::minimize` and `AppHandle::minimize`: miniaturize on macOS, `set_minimized`
    /// elsewhere. A hidden window, a panel or launcher, a click-through overlay, a non-resizable
    /// borderless window, a macOS borderless window, and a window without a minimize button
    /// ignore it.
    #[doc(hidden)] pub fn minimize(&mut self) {
        let Some(w) = self.win.as_mut().filter(|_| self.life.shown()) else { return minimize_ignored("a hidden window") };
        let is_panel = w.is_panel() || self.macos_window.launcher;
        let has_minimize_button = w.window.enabled_buttons().contains(winit::window::WindowButtons::MINIMIZE);
        let click_through = self.native_handle.resolve_click_through(self.options.click_through);
        self.options.click_through = click_through;
        if let Err(reason) = can_minimize(
            cfg!(target_os = "macos"),
            is_panel,
            click_through,
            self.options.borderless,
            self.options.resizable,
            has_minimize_button,
        ) {
            return minimize_ignored(reason);
        }
        #[cfg(target_os = "macos")]
        { w.native.prime.stop(); }
        w.window.set_minimized(true);
        self.revoke_stall_present();
        self.on_shortcuts_inhibit_minimized(true);
        self.placement_watch.mark_dirty();
        if self.release_gpu_minimized.is_some() && self.is_minimized_now() {
            self.note_window_minimized(crate::time::now());
        }
        #[cfg(target_os = "macos")]
        if self.is_minimized_now() {
            self.note_hidden_surface_away(crate::time::now());
        }
    }

    /// `Tx::set_title`: shows a title set since the window last showed one, hidden or covered
    /// as it may be. A window created later opens with the current title (`try_create`).
    #[doc(hidden)] pub fn show_title(&mut self) {
        if let Some(title) = self.app.rt_mut().host.window_title.take_change() && let Some(w) = &self.win { w.window.set_title(title); }
    }

    /// `Tx::set_color_scheme`: applies a per-window color scheme set since the shell last
    /// checked, retaining it on `Host` across native window recreation.
    #[doc(hidden)] pub fn apply_tx_color_scheme(&mut self) {
        if let Some(scheme) = self.app.rt_mut().host.window_color_scheme.take() {
            self.set_color_scheme(scheme);
        }
    }


    /// `Tx::set_resize_anchor`: applies a per-window resize anchor requested since the shell or
    /// frame request last checked, retaining it on `Host` across native window recreation.
    #[doc(hidden)] pub fn apply_tx_resize_anchor(&mut self) {
        if let Some(anchor) = self.app.rt_mut().host.window_resize_anchor.take() {
            self.set_resize_anchor(anchor);
        }
    }

    /// `Tx::set_window_size_limits`: applies per-window content size limits requested since the
    /// shell or frame request last checked, retaining them on `Host` across native recreation.
    #[doc(hidden)] pub fn apply_tx_size_limits(&mut self) {
        if let Some(limits) = self.app.rt_mut().host.window_size_limits.take() {
            self.set_size_limits(limits);
        }
    }

    /// `Tx::set_window_aspect_ratio`: applies a per-window content aspect ratio requested
    /// since the shell last checked, retaining it on `Host` across native window recreation.
    #[doc(hidden)] pub fn apply_tx_aspect_ratio(&mut self) {
        if let Some(ratio) = self.app.rt_mut().host.window_aspect_ratio.take() {
            self.set_aspect_ratio(ratio);
        }
    }

    /// `Tx::set_keep_awake`: applies a per-window keep-awake toggle requested since the shell
    /// last checked, retaining it across native window recreation.
    #[doc(hidden)] pub fn apply_tx_keep_awake(&mut self) {
        if let Some(keep_awake) = self.app.rt_mut().host.window_keep_awake.take() {
            self.set_keep_awake(keep_awake);
        }
    }

    fn sync_shortcuts_inhibit_runtime_status(&mut self, status: crate::ShortcutsInhibitStatus) {
        if self.app.rt_mut().sync_shortcuts_inhibit_status(status)
            && let Some(w) = self.win.as_ref().filter(|_| self.life.shown())
        {
            w.request_redraw();
        }
    }

    /// `WindowHandle::set_inhibit_shortcuts` and `Tx::set_inhibit_shortcuts`.
    #[doc(hidden)] pub fn set_inhibit_shortcuts(&mut self, inhibit: bool) {
        self.native_handle.set_inhibit_shortcuts_state(inhibit);
        self.app.rt_mut().set_inhibit_shortcuts(inhibit);
        let shown = self.life.shown() && !self.life.finished() && !self.gpu_loss_failed();
        let window = self.win.as_ref().filter(|_| shown).map(|w| &*w.window);
        let status = self.shortcuts_inhibit.set_requested(inhibit, window, self.wayland);
        self.sync_shortcuts_inhibit_runtime_status(status);
    }

    #[doc(hidden)] pub fn apply_tx_inhibit_shortcuts(&mut self) {
        if let Some(inhibit) = self.app.rt_mut().host.window_inhibit_shortcuts.take() {
            self.set_inhibit_shortcuts(inhibit);
        }
    }

    #[doc(hidden)] pub fn sync_shortcuts_inhibit_visibility(&mut self) {
        let shown = self.life.shown() && !self.life.finished() && !self.gpu_loss_failed();
        let minimized = self.win.as_ref().is_some_and(|w| w.minimized());
        let focused = shown && !minimized && self.win.as_ref().is_some_and(|w| w.window.has_focus());
        let window = self.win.as_ref().filter(|_| shown).map(|w| &*w.window);
        let _ = self.shortcuts_inhibit.set_minimized(minimized, window, self.wayland);
        let _ = self.shortcuts_inhibit.set_visible(shown, window, self.wayland);
        let status = self.shortcuts_inhibit.set_focused(focused, window, self.wayland);
        self.sync_shortcuts_inhibit_runtime_status(status);
    }

    #[doc(hidden)] pub fn on_shortcuts_inhibit_focus(&mut self, focused: bool) {
        let shown = self.life.shown() && !self.life.finished() && !self.gpu_loss_failed();
        let minimized = !focused && self.win.as_ref().is_some_and(|w| w.minimized());
        let window = self.win.as_ref().filter(|_| shown && !minimized).map(|w| &*w.window);
        if focused && shown {
            // Restoration on macOS can emit `Focused(true)` without a `Resized` event; clear
            // any prior minimized latch before re-acquiring on focus.
            let _ = self.shortcuts_inhibit.set_minimized(false, window, self.wayland);
        }
        let status = self.shortcuts_inhibit.set_focused(focused && shown && !minimized, window, self.wayland);
        self.sync_shortcuts_inhibit_runtime_status(status);
    }

    #[doc(hidden)] pub fn on_shortcuts_inhibit_minimized(&mut self, minimized: bool) {
        let shown = self.life.shown() && !self.life.finished() && !self.gpu_loss_failed();
        let window = self.win.as_ref().filter(|_| shown).map(|w| &*w.window);
        let status = self.shortcuts_inhibit.set_minimized(minimized, window, self.wayland);
        self.sync_shortcuts_inhibit_runtime_status(status);
    }

    #[doc(hidden)] pub fn release_shortcuts_inhibit(&mut self) {
        let status = self.shortcuts_inhibit.close();
        self.sync_shortcuts_inhibit_runtime_status(status);
    }

    #[doc(hidden)] pub fn poll_shortcuts_inhibit(&mut self, event_loop: Option<&ActiveEventLoop>) {
        let (status, keys) = self.shortcuts_inhibit.poll();
        self.sync_shortcuts_inhibit_runtime_status(status);
        if keys.is_empty() || self.poll_gpu_loss() {
            return;
        }
        self.note_input_now();
        let mut redraw = false;
        for key in keys {
            let logical = key.logical.map(|k| crate::KeyEvent { key: k, mods: key.mods });
            redraw |= self.app.physical_with_modifier(
                crate::PhysicalInput::Key {
                    key: key.physical,
                    mods: key.mods,
                    pressed: key.pressed,
                    repeat: key.repeat,
                    text: None,
                    consumed_mods: crate::Mods::NONE,
                },
                logical,
                key.logical_modifier,
            );
        }
        if crate::window::should_redraw_after_polled_keys(redraw, event_loop, |el| self.dispatch_immediate_keyboard(el)) {
            self.reset_frame_hold();
            if let Some(l) = &self.win {
                l.request_redraw();
            }
        }
    }

    /// `WindowHandle::set_system_chrome`: updates runtime and handle state as a desktop no-op.
    #[doc(hidden)] pub fn set_system_chrome(&mut self, chrome: crate::SystemChrome) {
        self.native_handle.set_system_chrome_state(chrome);
        if self.app.rt_mut().set_system_chrome(chrome)
            && let Some(w) = self.win.as_ref().filter(|_| self.life.shown())
        {
            w.request_redraw();
        }
        _ = self.app.rt_mut().host.system_chrome.take_change();
    }

    /// `Tx::set_system_chrome`: drains pending mobile system chrome changes and syncs `WindowHandle`.
    #[doc(hidden)] pub fn apply_tx_system_chrome(&mut self) {
        if let Some(chrome) = self.app.rt_mut().host.system_chrome.take_change().copied() {
            self.native_handle.set_system_chrome_state(chrome);
        }
    }

    /// `Tx::set_represented_file` and `Tx::set_document_edited`: applies macOS document state
    /// changes set since the shell last checked. Retained in `HostState` across native window
    /// recreation; no-op off macOS.
    #[doc(hidden)] pub fn apply_tx_macos_document(&mut self) {
        if self.win.is_none() { return; }
        let represented_change = self.app.rt_mut().host.represented_file.take_change().cloned();
        let edited_change = self.app.rt_mut().host.document_edited.take_change().copied();
        let _ = self.app.rt_mut().host.standard_undo_state.take_change();
        #[cfg(target_os = "macos")]
        {
            let mut text_history = None;
            let mut view_stale = false;
            self.app.with_driver(&mut |rt, driver| {
                // Check inside `with_driver` so shared-state windows sync peer revisions first.
                // Skip calling the focused field's `on_edit` accessor while the committed view is
                // out of date; the next frame's post-redraw `shell()` call refreshes it.
                view_stale = rt.committed_view_stale();
                if !view_stale {
                    text_history = rt.focused_edit_history(driver);
                }
            });
            if let Some(w) = &self.win {
                if let Some(path) = represented_change {
                    let fallback_title = self.app.rt().host.window_title.current().unwrap_or(&self.geometry.title);
                    crate::platform::macos::document::set_represented_file(
                        &w.window,
                        path.as_deref(),
                        self.macos_window.title_from_file,
                        Some(fallback_title),
                    );
                }
                if let Some(edited) = edited_change {
                    crate::platform::macos::document::set_document_edited(&w.window, edited);
                }
                let win_undo = self.app.rt().host.standard_undo_state.current().and_then(Option::as_ref);
                if view_stale {
                    crate::platform::macos::document::sync_standard_undo_window_override(
                        &w.window,
                        win_undo,
                    );
                } else {
                    crate::platform::macos::document::sync_standard_undo_state(
                        &w.window,
                        text_history,
                        win_undo,
                    );
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (represented_change, edited_change);
    }

    /// Flushes clipboard, shell, visibility, and pending `Tx` wake side effects after a rest or
    /// active-trim hook ran. Returns `true` if shell dispatch finished the host or began exiting
    /// the event loop.
    #[doc(hidden)] pub fn flush_rest_side_effects(&mut self, event_loop: &ActiveEventLoop) -> bool {
        struct HostRestFlush<'a, 'b> {
            host: &'a mut Host,
            event_loop: &'b ActiveEventLoop,
        }
        impl RestFlushTarget for HostRestFlush<'_, '_> {
            fn flush_clipboard(&mut self) { self.host.clipboard.flush_core(self.host.app.rt_mut()); }
            fn run_shell(&mut self) { self.host.shell(self.event_loop); }
            fn publish_visible(&mut self) { self.host.publish(); }
            fn is_ended(&self) -> bool {
                self.host.life.finished() || self.event_loop.exiting() || crate::quit::cleanup::has_pending_quit()
            }
            fn has_frame_requested(&self) -> bool { self.host.rest_frame_requested(crate::time::now()) }
            fn schedule_pending_wakes(&mut self) { self.host.app.rt_mut().schedule_pending_wakes(); }
        }
        flush_rest_side_effects_core(&mut HostRestFlush { host: self, event_loop })
    }

    /// Flushes `Tx` side effects if `self.rest` transitioned through a rest or active-trim hook
    /// since `before`. Returns `true` if shell dispatch finished the host or began exiting.
    #[doc(hidden)] pub fn flush_rest_if_ran(&mut self, event_loop: &ActiveEventLoop, before: Rest) -> bool {
        rest_hook_ran(before, self.rest) && self.flush_rest_side_effects(event_loop)
    }

    /// Runs [`Self::rest_step`] and flushes `Tx` side effects when a rest or active-trim hook ran.
    /// Returns `true` if shell dispatch finished the host or began exiting.
    #[doc(hidden)] pub fn rest_step_and_flush(&mut self, event_loop: &ActiveEventLoop, event: RestEvent) -> bool {
        let before = self.rest;
        self.rest_step(event);
        self.flush_rest_if_ran(event_loop, before)
    }

    /// Handles a desktop OS network reachability update inside the window's turn scope.
    #[doc(hidden)] pub fn network_status_changed_in_turn(&mut self, event_loop: &ActiveEventLoop, status: crate::NetworkStatus, watch_gen: u64) {
        if !self.started || self.life.finished() || self.poll_gpu_loss() {
            return;
        }
        if !self.app.apply_network_watch_snapshot(status, watch_gen) {
            return;
        }
        self.drain(event_loop, false);
        self.publish();
    }

    /// Handles a desktop OS keyboard input source / IME update inside the window's turn scope.
    #[doc(hidden)] pub fn input_source_changed_in_turn(&mut self, event_loop: &ActiveEventLoop, source: &crate::InputSource, watch_gen: u64) {
        if !self.started || self.life.finished() || self.poll_gpu_loss() {
            return;
        }
        if !self.app.apply_input_source_watch_snapshot(source, watch_gen) {
            return;
        }
        self.drain(event_loop, false);
        self.publish();
    }

    /// Handles a desktop OS memory-pressure warning inside the window's turn scope: trims Rune's
    /// own caches (dropping images too when unseen), invokes `App::on_rest` and
    /// `App::on_memory_warning` in order, trims renderer pools / heap, and flushes any `Tx` side
    /// effects queued by those hooks.
    #[doc(hidden)] pub fn memory_warning_in_turn(&mut self, event_loop: &ActiveEventLoop) {
        if !self.started || self.life.finished() || self.poll_gpu_loss() {
            return;
        }
        let all = !self.life.shown()
            || !self.life.uncovered()
            || self.shown_win().is_none_or(|w| w.minimized());
        self.give_back_with_warning(all, true);
        self.flush_rest_side_effects(event_loop);
    }

    /// Delivers a desktop OS wall-clock, time-zone, or sleep/wake notification inside this host's
    /// turn scope, re-evaluating wall-clock deadlines and draining any resulting state changes.
    #[doc(hidden)] pub fn clock_change_in_turn(
        &mut self,
        event_loop: &ActiveEventLoop,
        kind: crate::ClockChangeKind,
    ) {
        if !self.started || self.life.finished() || self.poll_gpu_loss() {
            return;
        }
        self.app.with_driver(&mut |core, driver| {
            core.notify_clock_change_with_driver(driver, kind);
        });
        self.drain(event_loop, false);
        self.publish();
    }

    /// Windows: runs [`Self::look`] and flushes `Tx` side effects if covering the window invoked
    /// `App::on_rest`. Returns `true` if shell dispatch finished the host or began exiting.
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn look_and_flush_rest(&mut self, event_loop: &ActiveEventLoop) -> bool {
        let before = self.rest;
        self.look();
        self.flush_rest_if_ran(event_loop, before)
    }

    #[doc(hidden)] pub fn rest_frame_requested(&self, now: crate::time::Instant) -> bool {
        let shown = self.shown_win();
        let drawable = shown.is_some_and(|w| self.life.uncovered() && !w.minimized() && !w.backing_off(now));
        rest_frame_requested(self.rest, drawable, shown.map(|w| w.redraw.get()))
    }
}
