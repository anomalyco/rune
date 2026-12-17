//! Explicit cross-platform state machine for Wayland `ext_session_lock_v1` session locks.
//!
//! Models the protocol lifecycle (`Idle` -> `Locking` -> `Locked` -> `Unlocking` / `Finished`),
//! per-output lock surface registration (at most one lock surface per `wl_output`, preventing the
//! fatal `duplicate_output` error), `configure(serial, width, height)` acks, output hotplug and
//! removal while locked, and the protocol's fail-closed security rules:
//!
//! - `ext_session_lock_v1.unlock_and_destroy` is emitted only once `locked` has been received
//!   (never while `Locking`, which would raise `invalid_unlock`).
//! - `ext_session_lock_v1.destroy` is emitted only when `finished` arrives before `locked`
//!   (never after `locked`, which would raise `invalid_destroy`).
//! - Dropping or closing a lock surface never unlocks or ends the session lock.
//! - `Unlocked` is emitted only after the post-`unlock_and_destroy` `wl_display.sync` completes.

use crate::machine::Effects;

/// Why attaching a lock surface to a `wl_output` was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[doc(hidden)] pub enum SurfaceReject {
    /// No active `Locking` or `Locked` session lock exists.
    NoActiveLock,
    /// This `wl_output` already has a lock surface on the active lock (`duplicate_output`).
    DuplicateOutput,
}

/// One output's `ext_session_lock_surface_v1` tracked under an active lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[doc(hidden)] pub struct SurfaceEntry {
    #[doc(hidden)] pub output_id: u32,
    #[doc(hidden)] pub surface_id: u64,
    #[doc(hidden)] pub configured: bool,
    #[doc(hidden)] pub last_serial: Option<u32>,
    #[doc(hidden)] pub size: Option<(u32, u32)>,
}

/// Explicit phase of a Wayland `ext_session_lock_v1` session lock.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[doc(hidden)] pub enum State {
    /// No lock is held or pending.
    #[default]
    Idle,
    /// `ext_session_lock_manager_v1.lock` was sent; waiting for `locked` or `finished`.
    /// Lock surfaces attach in this phase so their first frame lands before `locked`.
    Locking {
        lock_id: u64,
        surfaces: Vec<SurfaceEntry>,
    },
    /// The compositor confirmed `ext_session_lock_v1.locked`. Only an explicit `RequestUnlock`
    /// (or compositor `finished` / display failure) leaves this state.
    Locked {
        lock_id: u64,
        surfaces: Vec<SurfaceEntry>,
    },
    /// `ext_session_lock_v1.unlock_and_destroy` was sent; waiting for the follow-up
    /// `wl_display.sync` (`wl_callback.done`) before reporting `Unlocked`.
    Unlocking {
        lock_id: u64,
    },
    /// The compositor rejected or ended the lock (`ext_session_lock_v1.finished`).
    /// A subsequent `RequestLock` may start a fresh lock cycle.
    Finished {
        lock_id: u64,
        /// True when `finished` arrived before `locked` (compositor refused the lock).
        refused: bool,
    },
    /// The Wayland display connection failed fatally; the compositor keeps any held lock and this
    /// connection can no longer take or release locks.
    ConnectionLost,
}

/// Inputs to [`step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[doc(hidden)] pub enum Event {
    /// The application requested a new session lock with `lock_id`.
    RequestLock { lock_id: u64, supported: bool },
    /// The compositor sent `ext_session_lock_v1.locked`.
    CompositorLocked { lock_id: u64 },
    /// The compositor sent `ext_session_lock_v1.finished`.
    CompositorFinished { lock_id: u64 },
    /// The application explicitly called `unlock_session` or `SessionLockHandle::unlock`.
    RequestUnlock,
    /// The `wl_display.sync` callback sent after `unlock_and_destroy` answered `done`.
    UnlockSyncDone { lock_id: u64 },
    /// The Wayland display connection failed fatally.
    ConnectionFailed,
    /// A lock overlay requested an `ext_session_lock_surface_v1` for `output_id`.
    AttachSurface { output_id: u32, surface_id: u64 },
    /// The compositor sent `ext_session_lock_surface_v1.configure(serial, width, height)`.
    SurfaceConfigured { surface_id: u64, serial: u32, width: u32, height: u32 },
    /// A new `wl_output` global appeared while locking or locked.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    OutputAdded { output_id: u32 },
    /// `wl_registry.global_remove` removed `output_id`.
    OutputRemoved { output_id: u32 },
    /// A lock overlay hid, closed, or dropped its own surface without unlocking the session.
    SurfaceDropped { surface_id: u64 },
}

/// Wire and notification effects returned by [`step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[doc(hidden)] pub enum Effect {
    /// Send `ext_session_lock_manager_v1.lock` for `lock_id`.
    CreateLock { lock_id: u64 },
    /// Reject a duplicate `RequestLock` while another lock is active.
    RejectDuplicate,
    /// Reject `RequestLock` because session locking is unsupported here.
    EmitUnsupported,
    /// Deliver `SessionLockEvent::Locked`.
    EmitLocked,
    /// Deliver `SessionLockEvent::Finished`.
    EmitFinished,
    /// Deliver `SessionLockEvent::ConnectionLost`.
    EmitConnectionLost,
    /// Deliver `SessionLockEvent::Unlocked`.
    EmitUnlocked,
    /// Stop presenting to all lock surfaces of `lock_id` immediately.
    StopPresenting { lock_id: u64 },
    /// Send `ext_session_lock_v1.destroy()` for a lock that never received `locked`.
    DestroyUnheldLock { lock_id: u64 },
    /// Send `ext_session_lock_v1.unlock_and_destroy()` for a lock that received `locked`.
    UnlockAndDestroyLock { lock_id: u64 },
    /// Send `wl_display.sync` after `unlock_and_destroy` so `Unlocked` waits for compositor ack.
    SendUnlockSync { lock_id: u64 },
    /// Call `ext_session_lock_v1.get_lock_surface` for `(lock_id, output_id, surface_id)`.
    CreateLockSurface { lock_id: u64, output_id: u32, surface_id: u64 },
    /// Refuse attaching a lock surface (no active lock or duplicate output).
    RejectSurface { surface_id: u64, reason: SurfaceReject },
    /// Send `ext_session_lock_surface_v1.ack_configure(serial)` and record `(width, height)`.
    AckConfigure { surface_id: u64, serial: u32, width: u32, height: u32 },
    /// Detach the lock surface on removed `output_id` without failing the session lock.
    DetachOutputSurface { surface_id: u64, output_id: u32 },
}

impl State {
    /// True while a lock is `Locking`, `Locked`, or `Unlocking`.
    #[cfg_attr(
        not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn is_active(&self) -> bool {
        matches!(self, Self::Locking { .. } | Self::Locked { .. } | Self::Unlocking { .. })
    }

    /// True once the compositor has sent `locked` and before unlock or `finished`.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn is_locked(&self) -> bool {
        matches!(self, Self::Locked { .. })
    }

    /// True while `unlock_and_destroy` has been sent and `wl_display.sync` is still pending.
    #[cfg_attr(
        not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn is_unlocking(&self) -> bool {
        matches!(self, Self::Unlocking { .. })
    }

    /// Active lock identifier, if any.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn lock_id(&self) -> Option<u64> {
        match *self {
            Self::Locking { lock_id, .. }
            | Self::Locked { lock_id, .. }
            | Self::Unlocking { lock_id }
            | Self::Finished { lock_id, .. } => Some(lock_id),
            Self::Idle | Self::ConnectionLost => None,
        }
    }

    /// Surfaces currently attached to the active `Locking` or `Locked` session lock.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn surfaces(&self) -> &[SurfaceEntry] {
        match self {
            Self::Locking { surfaces, .. } | Self::Locked { surfaces, .. } => surfaces,
            Self::Idle | Self::Unlocking { .. } | Self::Finished { .. } | Self::ConnectionLost => &[],
        }
    }

    /// True when `output_id` already has an attached lock surface on the active lock.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn has_output(&self, output_id: u32) -> bool {
        self.surfaces().iter().any(|s| s.output_id == output_id)
    }

    /// Finds the tracked lock surface for `output_id`, if any.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn surface_for_output(&self, output_id: u32) -> Option<SurfaceEntry> {
        self.surfaces().iter().copied().find(|s| s.output_id == output_id)
    }
}

/// Advances the `ext_session_lock_v1` state machine by one event and returns its effects.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn step(state: &mut State, event: Event) -> Effects<Effect> {
    match (std::mem::take(state), event) {
        (State::Idle | State::Finished { .. }, Event::RequestLock { lock_id, supported }) => {
            if !supported {
                *state = State::Idle;
                Effects::one(Effect::EmitUnsupported)
            } else {
                *state = State::Locking { lock_id, surfaces: Vec::new() };
                Effects::one(Effect::CreateLock { lock_id })
            }
        }
        (State::ConnectionLost, Event::RequestLock { .. }) => {
            *state = State::ConnectionLost;
            Effects::one(Effect::EmitConnectionLost)
        }
        (cur @ (State::Locking { .. } | State::Locked { .. } | State::Unlocking { .. }), Event::RequestLock { .. }) => {
            *state = cur;
            Effects::one(Effect::RejectDuplicate)
        }
        (State::Locking { lock_id, surfaces }, Event::CompositorLocked { lock_id: ev_id }) if lock_id == ev_id => {
            *state = State::Locked { lock_id, surfaces };
            Effects::one(Effect::EmitLocked)
        }
        (State::Locking { lock_id, .. }, Event::CompositorFinished { lock_id: ev_id }) if lock_id == ev_id => {
            *state = State::Finished { lock_id, refused: true };
            let mut effects = Effects::two(
                Effect::StopPresenting { lock_id },
                Effect::DestroyUnheldLock { lock_id },
            );
            effects.push(Effect::EmitFinished);
            effects
        }
        (State::Locked { lock_id, .. }, Event::CompositorFinished { lock_id: ev_id }) if lock_id == ev_id => {
            // Per ext-session-lock-v1: once `locked` has been received, `destroy` is a protocol
            // error (`invalid_destroy`); the client must destroy via `unlock_and_destroy`.
            *state = State::Finished { lock_id, refused: false };
            let mut effects = Effects::two(
                Effect::StopPresenting { lock_id },
                Effect::UnlockAndDestroyLock { lock_id },
            );
            effects.push(Effect::EmitFinished);
            effects
        }
        (State::Locked { lock_id, .. }, Event::RequestUnlock) => {
            *state = State::Unlocking { lock_id };
            let mut effects = Effects::two(
                Effect::StopPresenting { lock_id },
                Effect::UnlockAndDestroyLock { lock_id },
            );
            effects.push(Effect::SendUnlockSync { lock_id });
            effects
        }
        (State::Unlocking { lock_id }, Event::UnlockSyncDone { lock_id: ev_id }) if lock_id == ev_id => {
            *state = State::Idle;
            Effects::one(Effect::EmitUnlocked)
        }
        (
            State::Locking { lock_id, .. } | State::Locked { lock_id, .. } | State::Unlocking { lock_id },
            Event::ConnectionFailed,
        ) => {
            *state = State::ConnectionLost;
            Effects::two(Effect::StopPresenting { lock_id }, Effect::EmitConnectionLost)
        }
        (State::Idle | State::Finished { .. } | State::ConnectionLost, Event::ConnectionFailed) => {
            *state = State::ConnectionLost;
            Effects::none()
        }
        (State::Locking { lock_id, mut surfaces }, Event::AttachSurface { output_id, surface_id }) => {
            let effect = attach_entry(&mut surfaces, lock_id, output_id, surface_id);
            *state = State::Locking { lock_id, surfaces };
            Effects::one(effect)
        }
        (State::Locked { lock_id, mut surfaces }, Event::AttachSurface { output_id, surface_id }) => {
            let effect = attach_entry(&mut surfaces, lock_id, output_id, surface_id);
            *state = State::Locked { lock_id, surfaces };
            Effects::one(effect)
        }
        (
            cur @ (State::Idle | State::Unlocking { .. } | State::Finished { .. } | State::ConnectionLost),
            Event::AttachSurface { surface_id, .. },
        ) => {
            *state = cur;
            Effects::one(Effect::RejectSurface { surface_id, reason: SurfaceReject::NoActiveLock })
        }
        (
            State::Locking { lock_id, mut surfaces },
            Event::SurfaceConfigured { surface_id, serial, width, height },
        ) => {
            let effects = configure_entry(&mut surfaces, surface_id, serial, width, height);
            *state = State::Locking { lock_id, surfaces };
            effects
        }
        (
            State::Locked { lock_id, mut surfaces },
            Event::SurfaceConfigured { surface_id, serial, width, height },
        ) => {
            let effects = configure_entry(&mut surfaces, surface_id, serial, width, height);
            *state = State::Locked { lock_id, surfaces };
            effects
        }
        (State::Locking { lock_id, mut surfaces }, Event::OutputRemoved { output_id }) => {
            let effects = remove_output_entry(&mut surfaces, output_id);
            *state = State::Locking { lock_id, surfaces };
            effects
        }
        (State::Locked { lock_id, mut surfaces }, Event::OutputRemoved { output_id }) => {
            let effects = remove_output_entry(&mut surfaces, output_id);
            *state = State::Locked { lock_id, surfaces };
            effects
        }
        (State::Locking { lock_id, mut surfaces }, Event::SurfaceDropped { surface_id }) => {
            surfaces.retain(|s| s.surface_id != surface_id);
            *state = State::Locking { lock_id, surfaces };
            Effects::none()
        }
        (State::Locked { lock_id, mut surfaces }, Event::SurfaceDropped { surface_id }) => {
            // Dropping a lock surface never unlocks or terminates a held session lock.
            surfaces.retain(|s| s.surface_id != surface_id);
            *state = State::Locked { lock_id, surfaces };
            Effects::none()
        }
        (cur, Event::OutputAdded { .. }) => {
            *state = cur;
            Effects::none()
        }
        (cur, _) => {
            *state = cur;
            Effects::none()
        }
    }
}

fn attach_entry(surfaces: &mut Vec<SurfaceEntry>, lock_id: u64, output_id: u32, surface_id: u64) -> Effect {
    if surfaces.iter().any(|s| s.output_id == output_id) {
        return Effect::RejectSurface { surface_id, reason: SurfaceReject::DuplicateOutput };
    }
    surfaces.push(SurfaceEntry {
        output_id,
        surface_id,
        configured: false,
        last_serial: None,
        size: None,
    });
    Effect::CreateLockSurface { lock_id, output_id, surface_id }
}

fn configure_entry(
    surfaces: &mut [SurfaceEntry],
    surface_id: u64,
    serial: u32,
    width: u32,
    height: u32,
) -> Effects<Effect> {
    if width == 0 || height == 0 {
        return Effects::none();
    }
    let Some(entry) = surfaces.iter_mut().find(|s| s.surface_id == surface_id) else {
        return Effects::none();
    };
    if entry.last_serial == Some(serial) {
        return Effects::none();
    }
    entry.configured = true;
    entry.last_serial = Some(serial);
    entry.size = Some((width, height));
    Effects::one(Effect::AckConfigure { surface_id, serial, width, height })
}

fn remove_output_entry(surfaces: &mut Vec<SurfaceEntry>, output_id: u32) -> Effects<Effect> {
    let Some(pos) = surfaces.iter().position(|s| s.output_id == output_id) else {
        return Effects::none();
    };
    let removed = surfaces.remove(pos);
    Effects::one(Effect::DetachOutputSurface { surface_id: removed.surface_id, output_id })
}
