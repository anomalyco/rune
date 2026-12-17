//! Event-loop controller driving [`crate::session_lock`] requests through
//! [`crate::platform::session_lock_machine`] and (on Wayland) [`crate::platform::session_lock`].

use std::sync::Arc;

use winit::event_loop::{ActiveEventLoop, EventLoopProxy};

use super::WakeEvent;
use super::shell_hooks::{self, HandleState, HubCommand, OnSessionLockEvent, SessionLockEvent};
use crate::platform::session_lock_machine::{self, Effect, Event, State};

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
use crate::platform::session_lock::{SessionLockWire, UNLOCK_SYNC_EXIT_TIMEOUT, WireOutcome};

/// Owned by [`super::Windows`]; processes session-lock requests on the UI thread.
#[derive(Default)]
#[doc(hidden)] pub struct SessionLockController {
    /// Callback and handle for the currently active lock cycle.
    #[doc(hidden)] pub active: Option<(OnSessionLockEvent, Arc<HandleState>)>,
    /// Cross-platform fallback state machine used when no Wayland wire driver is attached.
    #[cfg_attr(
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fallback_state: State,
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub wire: Option<SessionLockWire>,
}

impl SessionLockController {
    /// Connects the global session-lock hub to this event loop, probes Wayland support, and
    /// drains any lock requests queued before `App::run`.
    #[doc(hidden)] pub fn resumed(&mut self, event_loop: &ActiveEventLoop, proxy: &EventLoopProxy<WakeEvent>) {
        let wake_proxy = proxy.clone();
        shell_hooks::session_lock_connect(Arc::new(move || {
            wake_proxy.send_event(WakeEvent::SessionLock).ok();
        }));
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            use winit::raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
            if let Ok(display) = event_loop.display_handle()
                && let RawDisplayHandle::Wayland(wayland) = display.as_raw()
            {
                self.wire = SessionLockWire::new(wayland);
                if self.wire.is_none() {
                    let _ = session_lock_machine::step(&mut self.fallback_state, Event::ConnectionFailed);
                }
            }
            let supported = self.wire.as_ref().is_some_and(SessionLockWire::is_supported);
            shell_hooks::session_lock_set_supported(supported);
        }
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        {
            let _ = event_loop;
            shell_hooks::session_lock_set_supported(false);
        }
        self.poll(event_loop);
    }

    /// Drains pending `lock_session` / `unlock_session` commands and dispatches Wayland events.
    #[doc(hidden)] pub fn poll(&mut self, _event_loop: &ActiveEventLoop) {
        self.poll_commands(shell_hooks::session_lock_drain());
    }

    /// Dispatches Wayland events and processes `commands` in order.
    #[doc(hidden)] pub fn poll_commands(&mut self, commands: impl IntoIterator<Item = HubCommand>) {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if let Some(wire) = self.wire.as_mut() {
            let outcomes = wire.dispatch();
            self.deliver_wire_outcomes(outcomes, None);
        }
        for command in commands {
            self.handle_command(command);
        }
    }

    #[doc(hidden)] pub fn handle_command(&mut self, command: HubCommand) {
        match command {
            HubCommand::Lock { on_event, handle } => {
                #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                if let Some(wire) = self.wire.as_mut() {
                    let mut on_event = on_event;
                    let had_active = self.active.is_some();
                    let outcomes = wire.request_lock();
                    if outcomes.iter().any(|o| matches!(o, WireOutcome::Duplicate(_))) {
                        for outcome in outcomes {
                            if let WireOutcome::Duplicate(reason) = outcome {
                                on_event(SessionLockEvent::Unsupported(reason));
                            }
                        }
                        return;
                    }
                    if !had_active {
                        self.active = Some((on_event, handle));
                        self.deliver_wire_outcomes(outcomes, None);
                    } else {
                        let lost_connection = outcomes
                            .iter()
                            .any(|o| matches!(o, WireOutcome::Active(SessionLockEvent::ConnectionLost)));
                        self.deliver_wire_outcomes(outcomes, Some(&mut on_event));
                        if lost_connection {
                            on_event(SessionLockEvent::ConnectionLost);
                        }
                    }
                    return;
                }
                // Non-Wayland (Windows, macOS, X11, Android) or Wayland display lost before connect.
                self.handle_fallback_lock(on_event, handle);
            }
            HubCommand::Unlock { target } => {
                if let Some(ref want) = target
                    && !self.active.as_ref().is_some_and(|(_, cur)| Arc::ptr_eq(cur, want))
                {
                    // Stale `SessionLockHandle` from a previous lock cycle: ignore.
                    return;
                }
                #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                if let Some(wire) = self.wire.as_mut() {
                    let outcomes = wire.request_unlock();
                    self.deliver_wire_outcomes(outcomes, None);
                    return;
                }
                let _ = session_lock_machine::step(&mut self.fallback_state, Event::RequestUnlock);
            }
        }
    }

    fn handle_fallback_lock(&mut self, mut on_event: OnSessionLockEvent, _handle: Arc<HandleState>) {
        for effect in session_lock_machine::step(
            &mut self.fallback_state,
            Event::RequestLock { lock_id: 1, supported: false },
        ) {
            match effect {
                Effect::EmitUnsupported => {
                    on_event(SessionLockEvent::Unsupported("session lock requires Wayland (ext_session_lock_v1)".into()));
                }
                Effect::EmitConnectionLost => {
                    on_event(SessionLockEvent::ConnectionLost);
                }
                _ => {}
            }
        }
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn deliver_wire_outcomes(
        &mut self,
        outcomes: Vec<WireOutcome>,
        mut extra_cb: Option<&mut OnSessionLockEvent>,
    ) {
        for outcome in outcomes {
            match outcome {
                WireOutcome::Duplicate(reason) => {
                    if let Some(cb) = extra_cb.as_deref_mut() {
                        cb(SessionLockEvent::Unsupported(reason));
                    }
                }
                WireOutcome::Active(event) => {
                    let ended = matches!(
                        event,
                        SessionLockEvent::Unlocked
                            | SessionLockEvent::Finished
                            | SessionLockEvent::ConnectionLost
                            | SessionLockEvent::Unsupported(_)
                    );
                    if matches!(event, SessionLockEvent::ConnectionLost) {
                        shell_hooks::session_lock_set_supported(false);
                    }
                    if let Some((ref mut cb, ref handle)) = self.active {
                        match &event {
                            SessionLockEvent::Locked => handle.set_locked(true),
                            SessionLockEvent::Unlocked
                            | SessionLockEvent::Finished
                            | SessionLockEvent::ConnectionLost
                            | SessionLockEvent::Unsupported(_) => handle.set_locked(false),
                        }
                        cb(event);
                    }
                    if ended {
                        self.active = None;
                    }
                }
            }
        }
    }

    /// Whether winit should wake on Wayland display reads for this session lock.
    #[doc(hidden)] pub fn needs_wayland_wake(&self) -> bool {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            self.wire.as_ref().is_some_and(SessionLockWire::needs_wayland_wake)
        }
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        {
            false
        }
    }

    /// Syscall-free check for already-buffered Wayland events on the session-lock queue.
    #[doc(hidden)] pub fn has_pending_wayland_events(&self) -> bool {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            self.wire.as_ref().is_some_and(SessionLockWire::has_pending_events)
        }
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        {
            false
        }
    }

    /// Called during `Windows::exiting`: waits for any in-flight `unlock_and_destroy` +
    /// `wl_display.sync` roundtrip so the compositor definitely unlocks before exit, while
    /// leaving any still-locked session untouched on the wire (fail-closed).
    #[doc(hidden)] pub fn exiting(&mut self) {
        // Drain any last-turn `unlock_session()` queued right before `quit()`.
        for command in shell_hooks::session_lock_drain() {
            if matches!(command, HubCommand::Unlock { .. }) {
                self.handle_command(command);
            }
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if let Some(wire) = self.wire.as_mut()
            && wire.is_unlocking()
        {
            let outcomes = wire.wait_for_unlock_sync(UNLOCK_SYNC_EXIT_TIMEOUT);
            self.deliver_wire_outcomes(outcomes, None);
        }
        shell_hooks::session_lock_disconnect();
    }

    /// Marks any attached Wayland `SessionLockWire` and its `Arc<SharedGlobals>` dead without
    /// calling into `libwayland-client` or consulting `DisplayPool`.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn mark_display_dead(&mut self) {
        if let Some(wire) = self.wire.as_mut() {
            wire.mark_dead();
        }
    }

    /// Drops the Wayland `SessionLockWire` (and its `Arc<SharedGlobals>` handle) while winit's
    /// `wl_display` is still open so neither proxy drop can run after `run_app` disconnects it.
    /// Fail-closed: dropping while locked sends neither `unlock_and_destroy` nor `destroy`.
    #[doc(hidden)] pub fn release_wayland(&mut self) {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            self.wire = None;
        }
    }

    /// Post-`run_app` safety net: marks any still-attached `SessionLockWire` and its
    /// `Arc<SharedGlobals>` dead directly (independent of `DisplayPool` and display pointer lookup)
    /// and releases the wire with zero `libwayland-client` calls once winit has closed `wl_display`.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn forget_wayland(&mut self) {
        if let Some(mut wire) = self.wire.take() {
            wire.mark_dead();
            drop(wire);
        }
    }
}
