//! Wake events: what a WakeEvent does to a host, and the app-wide wake behind it.

use super::*;

/// Updates pending frame pacing flags before dispatching a `WakeEvent`.
///
/// `DisplayTick` draws the timer's own frame, `FrameSlot` defers its quiet-timer decision until
/// `Slot::came_back` resolves the wait outcome, and `Flash` only updates OS user-attention hints
/// without mutating app state or requesting a redraw.
#[doc(hidden)] pub fn note_wake_pacing(
    event: &WakeEvent,
    timer_frame: &mut crate::window::surface::TimerFrame,
    loop_frame: &mut crate::window::surface::LoopFrame,
) {
    if !matches!(
        event,
        WakeEvent::DisplayTick(_) | WakeEvent::FrameSlot(_, _) | WakeEvent::Flash(_, _)
    ) {
        timer_frame.no_longer_quiet();
    }
    // App wakes decide after draining/polling whether they changed anything.
    // Whole-window opacity updates step natively without invalidating the scene,
    // so they leave `LoopFrame` untouched while still clearing `TimerFrame` quiet.
    if !matches!(
        event,
        WakeEvent::App(_)
            | WakeEvent::DisplayTick(_)
            | WakeEvent::FrameSlot(_, _)
            | WakeEvent::Flash(_, _)
            | WakeEvent::Opacity(_, _)
            | WakeEvent::BindOpacity(_, _)
    ) {
        loop_frame.touched();
    }
}

/// Marks a validated macOS `FrameSlot` retry non-quiet before redraw while keeping `LoopFrame`
/// untouched. Stale macOS `FrameSlot` wakes return before touching pacing flags.
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn note_validated_macos_slot_wake(
    timer_frame: &mut crate::window::surface::TimerFrame,
) {
    timer_frame.no_longer_quiet();
}

/// Restores the pre-wake `LoopFrame` touch after an opacity-only `WakeEvent::Live`, promoting
/// to `TouchKind::Other` whenever runtime live state or async font fallbacks are pending.
#[inline]
#[doc(hidden)] pub const fn resolve_live_wake_touch(
    prev: crate::window::surface::TouchKind,
    rt_live_pending: bool,
) -> crate::window::surface::TouchKind {
    if rt_live_pending {
        crate::window::surface::TouchKind::Other
    } else {
        prev
    }
}

impl Host {
    #[doc(hidden)] pub fn handle_user_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        event: WakeEvent,
    ) {
        if !self.started {
            if matches!(event, WakeEvent::App(_)) {
                self.app_woken.clear();
            }
            return;
        }
        if self.poll_gpu_loss() {
            match crate::window::host::gpu_loss::classify_latched_wake_event(&event) {
                crate::window::host::gpu_loss::LatchedWakeAction::DrainApp => {
                    self.app_woken.clear();
                    self.drain(event_loop, true);
                }
                crate::window::host::gpu_loss::LatchedWakeAction::CloseOrHide => {
                    if let WakeEvent::Window(_, req) = event {
                        self.window_request(event_loop, req);
                        self.shell(event_loop);
                    }
                }
                crate::window::host::gpu_loss::LatchedWakeAction::NonGpuShell => match event {
                    WakeEvent::Focus(_) => self.focus(event_loop),
                    WakeEvent::Flash(_, attention) => self.flash(attention),
                    WakeEvent::Position(_, position) => self.set_position(event_loop, position),
                    WakeEvent::LogicalPosition(_, position) => {
                        self.set_logical_position(event_loop, position)
                    }
                    WakeEvent::OuterFrame(_, position, size) => {
                        self.set_outer_frame(event_loop, position, size)
                    }
                    WakeEvent::Zoom(_) => self.zoom(),
                    WakeEvent::Place(_, place) => self.place(event_loop, *place),
                    WakeEvent::Level(_, on) => self.set_always_on_top(event_loop, on),
                    WakeEvent::ExcludeFromCapture(_, exclude) => {
                        self.set_exclude_from_capture(exclude)
                    }
                    WakeEvent::ClickThrough(_, click_through) => {
                        self.set_click_through(click_through)
                    }
                    WakeEvent::CollectionBehavior(_, behavior) => {
                        self.set_collection_behavior(behavior)
                    }
                    WakeEvent::ColorScheme(_, scheme) => self.set_color_scheme(scheme),
                    WakeEvent::ResizeAnchor(_, anchor) => self.set_resize_anchor(anchor),
                    WakeEvent::SizeLimits(_, limits) => self.set_size_limits(limits),
                    WakeEvent::AspectRatio(_, ratio) => self.set_aspect_ratio(ratio),
                    WakeEvent::KeepAwake(_, keep_awake) => self.set_keep_awake(keep_awake),
            WakeEvent::InhibitShortcuts(_, inhibit) => self.set_inhibit_shortcuts(inhibit),
                    WakeEvent::SystemChrome(_, chrome) => self.set_system_chrome(chrome),
                    WakeEvent::Opacity(_, req) => self.set_window_opacity_immediate(req),

                    _ => {}
                },
                crate::window::host::gpu_loss::LatchedWakeAction::Drop => {}
            }
            return;
        }
        #[cfg(target_os = "macos")]
        if let WakeEvent::FrameSlot(_, ticket) = event {
            // An off-thread Metal completion wake fired once a contended in-flight frame retired
            // its drawable. Validate the monotonic ticket BEFORE touching `timer_frame` or
            // `loop_frame` so stale wakes are pure no-ops.
            let Some(retry) = self
                .win
                .as_mut()
                .and_then(|w| w.native.slot_wake.take_wake(ticket))
            else {
                return;
            };
            if self.life.finished() || event_loop.exiting() || !self.life.uncovered() {
                return;
            }
            if self.can_skip_host_draw_for_metal_pose_lease() {
                self.drain_frame_presented();
                return;
            }
            if let Some(w) = self.win.as_mut() {
                note_validated_macos_slot_wake(&mut w.timer_frame);
                if !w.paced() && w.backoff.deadline().is_some() {
                    w.backoff_step(crate::window::surface::BackoffEvent::Lapsed);
                }
                w.native.slot_wake.stage_active_retry(retry);
            }
            self.redraw();
            if let Some(w) = self.win.as_mut() {
                w.native.slot_wake.clear_active_retry();
            }
            self.shell(event_loop);
            return;
        }
        let prev_touch = self.win.as_ref().map(|w| w.loop_frame.touch);
        if let Some(w) = &mut self.win {
            note_wake_pacing(&event, &mut w.timer_frame, &mut w.loop_frame);
        }
        match event {
            WakeEvent::App(_) => {
                self.app_woken.clear();
                super::super::render::poll_subtree_captures(self);
                #[cfg(any(
                    target_os = "macos",
                    all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
                ))]
                let wake_redraw = self.drain_native_view_focus();
                #[cfg(target_os = "windows")]
                let wake_redraw = self.drain_native_view_focus()
                    | self
                        .win
                        .as_mut()
                        .is_some_and(Win::take_cpu_present_failed_wake);
                #[cfg(any(
                    target_os = "macos",
                    target_os = "windows",
                    all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
                ))]
                if wake_redraw {
                    self.reset_frame_hold();
                    if let Some(w) = self.win.as_mut() {
                        crate::window::Presented::invalidate(&mut w.presented);
                        w.timer_frame.no_longer_quiet();
                        w.loop_frame.touched();
                        w.request_redraw();
                    }
                }
                self.drain(event_loop, true);
            }
            // `Windows::user_event` coalesces and defers `DisplayTick` to `about_to_wait` so
            // same-turn input and wake events land in the current tick before drawing here.
            WakeEvent::DisplayTick(_) => {
                #[cfg(target_os = "macos")]
                if self.can_skip_host_draw_for_metal_pose_lease() {
                    self.drain_frame_presented();
                    return;
                }
                #[cfg(target_os = "macos")]
                self.sync_macos_full_screen_if_changed();
                #[cfg(target_os = "macos")]
                let fallback_draw = self.win.as_mut().is_some_and(|w| {
                    crate::platform::display_link::DisplayLink::refresh_stale_slot(
                        &mut w.native.pacing,
                        &w.window,
                    )
                });
                #[cfg(target_os = "windows")]
                let fallback_draw = self
                    .win
                    .as_mut()
                    .is_some_and(Win::poll_compositor_clock_fallback);
                #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                let fallback_draw = false;
                if fallback_draw || self.win.as_ref().is_some_and(Win::paced) {
                    #[cfg(target_os = "windows")]
                    let dm_keep_polling = self.flush_direct_manipulation();
                    self.redraw_display_tick();
                    self.shell(event_loop);
                    #[cfg(target_os = "windows")]
                    if dm_keep_polling
                        && let Some(w) = &self.win
                        && !w.waits_for_slot()
                        && !w.paced()
                    {
                        w.request_redraw();
                    }
                } else {
                    #[cfg(target_os = "macos")]
                    if let Some(w) = &mut self.win {
                        w.stop_expired_pacing();
                    }
                }
            }
            WakeEvent::Live(_) => {
                let opacity_wake = self.handle_opacity_live_wake();
                let rt_live = self.app.rt().live_pending()
                    || self.app.rt().text.async_fallbacks_ready();
                if let (Some(prev), Some(w)) = (prev_touch, self.win.as_mut()) {
                    w.loop_frame.touch = resolve_live_wake_touch(prev, rt_live);
                }
                let rt_wake = rt_live && self.life.uncovered();
                if (opacity_wake || rt_wake) && self.win.is_some() {
                    self.reset_frame_hold();
                    if let Some(w) = self.win.as_ref() {
                        w.request_redraw();
                    }
                }
            }
            WakeEvent::Window(_, request) => {
                self.window_request(event_loop, request);
                self.shell(event_loop);
            }
            WakeEvent::Focus(_) => self.focus(event_loop),
            WakeEvent::Flash(_, attention) => self.flash(attention),
            WakeEvent::Position(_, position) => self.set_position(event_loop, position),
            WakeEvent::LogicalPosition(_, position) => {
                self.set_logical_position(event_loop, position)
            }
            WakeEvent::OuterFrame(_, position, size) => {
                #[cfg(target_os = "macos")]
                self.revoke_metal_pose_lease();
                self.set_outer_frame(event_loop, position, size);
            }
            WakeEvent::Zoom(_) => {
                #[cfg(target_os = "macos")]
                self.revoke_metal_pose_lease();
                self.zoom();
            }
            WakeEvent::Place(_, place) => {
                #[cfg(target_os = "macos")]
                self.revoke_metal_pose_lease();
                self.place(event_loop, *place);
            }
            WakeEvent::Level(_, on) => self.set_always_on_top(event_loop, on),
            WakeEvent::ExcludeFromCapture(_, exclude) => self.set_exclude_from_capture(exclude),
            WakeEvent::ClickThrough(_, click_through) => self.set_click_through(click_through),
            WakeEvent::CollectionBehavior(_, behavior) => self.set_collection_behavior(behavior),
            WakeEvent::ColorScheme(_, scheme) => self.set_color_scheme(scheme),
            WakeEvent::WindowBackdrop(_, backdrop) => {
                #[cfg(target_os = "macos")]
                self.revoke_metal_pose_lease();
                self.set_window_backdrop(event_loop, backdrop);
            }
            WakeEvent::WindowTransparent(_, transparent) => {
                #[cfg(target_os = "macos")]
                self.revoke_metal_pose_lease();
                self.set_window_transparent(event_loop, transparent);
            }
            WakeEvent::ResizeAnchor(_, anchor) => self.set_resize_anchor(anchor),
            WakeEvent::SizeLimits(_, limits) => self.set_size_limits(limits),
            WakeEvent::AspectRatio(_, ratio) => self.set_aspect_ratio(ratio),
            WakeEvent::KeepAwake(_, keep_awake) => self.set_keep_awake(keep_awake),
            WakeEvent::InhibitShortcuts(_, inhibit) => self.set_inhibit_shortcuts(inhibit),
            WakeEvent::SystemChrome(_, chrome) => self.set_system_chrome(chrome),
            WakeEvent::Opacity(_, req) => self.queue_opacity_request(req),
            WakeEvent::BindOpacity(_, bound) => self.bind_window_opacity(*bound),

            WakeEvent::Frame(_, mut request) => {
                let rt = self.app.rt_mut();
                request.spring = request.resolve_handle_spring(rt.reduced_motion);
                rt.host.window_frame =
                    Some(rt.host.window_frame.unwrap_or_default().merge(request));
                if self.shown_win().is_some() {
                    self.reset_frame_hold();
                    if let Some(w) = self.shown_win() {
                        w.request_redraw();
                    }
                }
                self.shell(event_loop);
            }
            WakeEvent::A11y(_) => self.a11y_receive(event_loop),
            #[cfg(target_os = "windows")]
            WakeEvent::FrameSlot(_, ticket) => {
                // The frame that waited for room in the swap chain draws when signalled, or
                // re-checks swap-chain and GPU liveness after a timeout (keeping backpressure
                // while still full). When a wait times out while user input is still queued (such
                // as Escape closing a modal menu behind a slow WARP or saturated-GPU frame), drain
                // the input with a zero-draw step so app state, focus, and UI Automation update in
                // this turn without queueing extra GPU frames.
                let Some(outcome) = self.win.as_mut().map(|w| {
                    let outcome = w.native.slot.came_back(ticket);
                    outcome.apply_quiet_timer(&mut w.timer_frame);
                    // Probe is the sole entry to SlotState::Probing. A failed wait resets
                    // the slot to Free. Both require a real present to reestablish the baseline.
                    use crate::window::win32::slot::CameBack;
                    if matches!(
                        outcome,
                        CameBack::Probe | CameBack::Failed | CameBack::RecreateSurface
                    ) {
                        crate::window::Presented::invalidate(&mut w.presented);
                        w.loop_frame.touched();
                    }
                    if outcome.is_compositor_signal() {
                        let _ = w.note_settle_pace_compositor_feedback();
                    }
                    outcome
                }) else {
                    return;
                };
                if outcome == crate::window::win32::slot::CameBack::RecreateSurface {
                    let _ = self.recreate_surface_same_device();
                }
                if outcome.should_drain_input() && self.run_immediate_dispatch(event_loop) {
                    // Never park a pending slot liveness re-check behind `Tx::hold_frame`.
                    self.reset_frame_hold();
                }
                if outcome.should_redraw()
                    && !self.life.finished()
                    && !event_loop.exiting()
                    && let Some(w) = &self.win
                {
                    w.request_redraw();
                }
            }
            #[cfg(not(target_os = "windows"))]
            WakeEvent::FrameSlot(_, _) => {}
            #[cfg(any(target_os = "windows", target_os = "linux"))]
            WakeEvent::GpuReady(_) => {
                self.gpu_ready();
                self.flush_pending_backdrop_transparency(event_loop);
            }
            #[cfg(not(any(target_os = "windows", target_os = "linux")))]
            WakeEvent::GpuReady(_) => {}
            #[cfg(target_os = "windows")]
            WakeEvent::ResizeSync(_) => self.handle_resize_sync_wake(),
            #[cfg(not(target_os = "windows"))]
            WakeEvent::ResizeSync(_) => {}
            #[cfg(target_os = "windows")]
            WakeEvent::Paste(_) => {
                let n = self
                    .win
                    .as_ref()
                    .map_or(0, |w| crate::platform::win32::wm_paste::take(&w.window));
                if n > 0 && self.life.shown() && !self.native_handle.is_concealed() {
                    let _ = self.run_immediate_dispatch(event_loop);
                    if self.life.shown() && !self.native_handle.is_concealed() {
                        self.app.driver(|rt, app| {
                            for _ in 0..n {
                                rt.perform_edit_action(app, crate::runtime::EditAction::Paste);
                            }
                        });
                        self.clipboard.flush_core(self.app.rt_mut());
                    }
                }
            }
            #[cfg(not(target_os = "windows"))]
            WakeEvent::Paste(_) => {}
            #[cfg(target_os = "macos")]
            WakeEvent::EdrChanged(_) => self.handle_edr_changed_wake(),
            #[cfg(not(target_os = "macos"))]
            WakeEvent::EdrChanged(_) => {}
            #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
            WakeEvent::MaterialPolicyChanged => {}
            #[cfg(target_os = "windows")]
            WakeEvent::SessionRevalidate => {}
            #[cfg(all(debug_assertions, not(target_os = "android")))]
            WakeEvent::SaveDevState(_) | WakeEvent::SaveDevStateAndExit => {}
            #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
            WakeEvent::InspectSocket => {}
            WakeEvent::Reopen
            | WakeEvent::Turn
            | WakeEvent::Quit(_)
            | WakeEvent::QuitRequest
            | WakeEvent::QuitCleanup
            | WakeEvent::FileDrop
            | WakeEvent::LayerPending
            | WakeEvent::SessionLock
            | WakeEvent::AppColorScheme
            | WakeEvent::DisplaysChanged
            | WakeEvent::ActiveSpaceChanged
            | WakeEvent::Power(_)
            | WakeEvent::ClipboardChange
            | WakeEvent::DesktopPointer
            | WakeEvent::MemoryWarning
            | WakeEvent::NetworkStatus(..)
            | WakeEvent::ClockChange(_) => {}
        }
    }

    /// Drains inbound focus events (`Entered`, `Refused`, `ClickedIn`, `TabbedOut`) emitted by
    /// hosted `El::native_view` containers, applies them to `RuntimeCore`, and immediately
    /// schedules any resulting deferred `Enter` / `Reclaim` responder command.
    #[cfg(any(
        target_os = "macos",
        target_os = "windows",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
    ))]
    #[doc(hidden)] pub fn drain_native_view_focus(&mut self) -> bool {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if let Some(w) = self.win.as_mut() {
            w.native.native_views.poll();
        }
        let events = self
            .win
            .as_ref()
            .map(|w| w.native.native_views.take_focus_events())
            .unwrap_or_default();
        if events.is_empty() {
            return false;
        }
        let changed = self
            .app
            .driver(|rt, app| rt.apply_native_view_focus_events(app, events));
        if let Some(cmd) = self.app.rt_mut().take_native_view_focus_command()
            && let Some(w) = self.win.as_ref()
        {
            w.native.native_views.schedule_focus(cmd);
        }
        changed
    }

    /// Drains any pending Linux native-view focus commands/events and schedules a redraw if focus
    /// or focus-ring visibility changed.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn poll_native_view_focus_and_redraw(&mut self) {
        if self.drain_native_view_focus() {
            self.reset_frame_hold();
            if let Some(w) = self.win.as_mut() {
                crate::window::Presented::invalidate(&mut w.presented);
                w.timer_frame.no_longer_quiet();
                w.loop_frame.touched();
                w.request_redraw();
            }
        }
    }
}
