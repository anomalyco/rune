//! Lock-free-probe Windows UI Automation lifecycle handlers (`WM_GETOBJECT`,
//! `WM_SETTINGCHANGE`, and idle deactivation / dormancy transitions).
//!
//! Every native Win32/UIA probe (`IsIconic`, `UiaClientsAreListening`, `SystemParametersInfoW`),
//! `UiaDisconnectProvider` call, `Inbox::wake`, and `QueuedEvents::raise` executes strictly
//! outside [`SharedState::state`].

#![forbid(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::Ordering;

use rune_a11y::windows::{LRESULT, QueuedEvents};
use rune_win32::Win32::UI::WindowsAndMessaging::WM_SETTINGCHANGE;

use super::{
    DORMANT_QUERY_SILENCE, IDLE_DEACTIVATE_GRACE, IdleProbe, IdleProbeEvent, NativeFocus,
    SharedState, WinAdapterCore, flush_pending_focus, step_idle_probe,
};
use crate::a11y::{Inbox, Shared};

#[inline]
fn is_idle_due(mut probe: IdleProbe, now: crate::time::Instant) -> bool {
    step_idle_probe(&mut probe, IdleProbeEvent::Turn { now })
        .into_iter()
        .next()
        .is_some()
}

fn finish_dormancy(
    s: &mut WinAdapterCore,
    now: crate::time::Instant,
    sr_active: bool,
) -> Option<Arc<Shared>> {
    let inbox = s.activation.0.clone();
    // Latch `dormant = true` and enqueue `Deactivate` under the inbox lock so no MTA query can
    // observe `dormant == true` and enqueue `Activate` ahead of `Deactivate`.
    match s
        .adapter
        .try_enter_dormant_at(now, sr_active, DORMANT_QUERY_SILENCE, |latch| {
            inbox.enqueue(|i| {
                if latch() {
                    i.deactivate();
                }
            });
        }) {
        Ok(true) => {
            let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::EnteredDormant);
            Some(inbox)
        }
        Ok(false) => {
            let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::StillActive { now });
            None
        }
        Err(remaining) => {
            let remaining = remaining.min(IDLE_DEACTIVATE_GRACE);
            let _ = step_idle_probe(
                &mut s.idle_probe,
                IdleProbeEvent::RenewDormancy { now, remaining },
            );
            None
        }
    }
}

fn check_dormant_wake(
    shared: &SharedState,
    now: crate::time::Instant,
    sr: bool,
) {
    let wake_inbox = match shared.state.try_lock() {
        Ok(mut s) if s.idle_probe == IdleProbe::Dormant => {
            shared.screen_reader_recheck.store(false, Ordering::Release);
            if !s.adapter.is_active() {
                let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::Deactivated);
                None
            } else if !s.adapter.is_dormant() {
                let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::WokeFromDormant { now });
                None
            } else if sr && s.adapter.wake_from_dormant() {
                let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::StillActive { now });
                let inbox = s.activation.0.clone();
                inbox.enqueue(Inbox::activate);
                Some(inbox)
            } else {
                None
            }
        }
        _ => None,
    };
    if let Some(inbox) = wake_inbox {
        inbox.wake();
    }
}

enum ProbeStep {
    Done,
    WakeDormant,
    Disconnect(Arc<Shared>),
    Sleep(Arc<Shared>),
    NeedScreenReader,
}

trait IdleProbeOps {
    fn probe(&mut self, adapter: &mut rune_a11y::windows::Adapter) -> bool;
    fn disconnect(&mut self);
    fn screen_reader(&mut self) -> bool;
}

struct IdleProbeSlot<F, D, S> {
    probe: Option<F>,
    disconnect: Option<D>,
    screen_reader: Option<S>,
}

impl<F, D, S> IdleProbeOps for IdleProbeSlot<F, D, S>
where
    F: FnOnce(&mut rune_a11y::windows::Adapter) -> Option<D>,
    D: FnOnce(),
    S: FnOnce() -> bool,
{
    fn probe(&mut self, adapter: &mut rune_a11y::windows::Adapter) -> bool {
        self.disconnect = self.probe.take().and_then(|f| f(adapter));
        self.disconnect.is_some()
    }

    fn disconnect(&mut self) {
        if let Some(d) = self.disconnect.take() {
            d();
        }
    }

    fn screen_reader(&mut self) -> bool {
        self.screen_reader.take().is_some_and(|f| f())
    }
}

fn complete_dormancy_with_sr(
    shared: &SharedState,
    now: crate::time::Instant,
    sr_active: bool,
) -> bool {
    let sleep_inbox = match shared.state.try_lock() {
        Ok(mut s) => {
            if !is_idle_due(s.idle_probe, now) {
                None
            } else if !s.adapter.is_active() {
                let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::Deactivated);
                None
            } else {
                finish_dormancy(&mut s, now, sr_active)
            }
        }
        Err(_) => None,
    };
    if let Some(inbox) = sleep_inbox {
        inbox.wake();
        true
    } else {
        false
    }
}

fn run_disconnect(
    shared: &SharedState,
    hwnd: isize,
    inbox: Arc<Shared>,
    disconnect: &mut dyn FnMut(),
    sample: &dyn Fn(isize) -> NativeFocus,
    mut raise: &mut dyn FnMut(QueuedEvents),
) -> bool {
    // Push `Inbox::deactivate` before disconnecting UIA providers so a re-entrant `WM_GETOBJECT`
    // arriving during `UiaDisconnectProvider` upgrades `Deactivate -> Reactivate` cleanly.
    inbox.push(Inbox::deactivate);
    // All `Mutex` and `Context` locks are released before calling `UiaDisconnectProvider`.
    disconnect();
    flush_pending_focus(shared, hwnd, &sample, &mut raise);
    true
}

/// Production idle-deactivation and dormancy check calling `clients_listening` and `screen_reader`
/// strictly outside [`SharedState::state`].
pub(super) fn try_deactivate_idle_probed<C, S>(
    shared: &SharedState,
    hwnd: isize,
    now: crate::time::Instant,
    clients_listening: C,
    screen_reader: S,
    sample: &impl Fn(isize) -> NativeFocus,
    mut raise: impl FnMut(QueuedEvents),
) -> bool
where
    C: FnOnce() -> bool,
    S: FnOnce() -> bool,
{
    let mut clients_listening = Some(clients_listening);
    let mut screen_reader = Some(screen_reader);
    try_deactivate_idle_probed_dyn(
        shared,
        hwnd,
        now,
        &mut || clients_listening.take().is_some_and(|f| f()),
        &mut || screen_reader.take().is_some_and(|f| f()),
        sample,
        &mut raise,
    )
}

#[inline(never)]
fn try_deactivate_idle_probed_dyn(
    shared: &SharedState,
    hwnd: isize,
    now: crate::time::Instant,
    clients_listening: &mut dyn FnMut() -> bool,
    screen_reader: &mut dyn FnMut() -> bool,
    sample: &dyn Fn(isize) -> NativeFocus,
    raise: &mut dyn FnMut(QueuedEvents),
) -> bool {
    enum Phase1 {
        Done,
        WakeDormant,
        Proceed { need_clients: bool },
    }
    let phase1 = match shared.state.try_lock() {
        Ok(mut s) if s.idle_probe == IdleProbe::Dormant => {
            if !s.adapter.is_active() {
                let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::Deactivated);
                Phase1::Done
            } else if !s.adapter.is_dormant() {
                let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::WokeFromDormant { now });
                Phase1::Done
            } else if shared.screen_reader_recheck.load(Ordering::Acquire) {
                Phase1::WakeDormant
            } else {
                Phase1::Done
            }
        }
        Ok(mut s) => {
            if !is_idle_due(s.idle_probe, now) {
                Phase1::Done
            } else if !s.adapter.is_active() {
                let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::Deactivated);
                Phase1::Done
            } else {
                Phase1::Proceed {
                    need_clients: s.adapter.is_idle_elapsed(now, IDLE_DEACTIVATE_GRACE),
                }
            }
        }
        Err(_) => Phase1::Done,
    };
    let clients = match phase1 {
        Phase1::Done => return false,
        Phase1::WakeDormant => {
            check_dormant_wake(shared, now, screen_reader());
            return false;
        }
        Phase1::Proceed { need_clients } => !need_clients || clients_listening(),
    };
    let mut pending = None;
    let step = match shared.state.try_lock() {
        Ok(mut s) => {
            if !is_idle_due(s.idle_probe, now) {
                ProbeStep::Done
            } else if !s.adapter.is_active() {
                let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::Deactivated);
                ProbeStep::Done
            } else if let Some(disconnect) =
                s.adapter
                    .try_deactivate_idle_at(now, IDLE_DEACTIVATE_GRACE, clients)
            {
                let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::Deactivated);
                pending = Some(disconnect);
                ProbeStep::Disconnect(s.activation.0.clone())
            } else if s.adapter.has_tree_traversed() {
                ProbeStep::NeedScreenReader
            } else if let Some(inbox) = finish_dormancy(&mut s, now, false) {
                ProbeStep::Sleep(inbox)
            } else {
                ProbeStep::Done
            }
        }
        Err(_) => ProbeStep::Done,
    };
    match step {
        ProbeStep::Done | ProbeStep::WakeDormant => false,
        ProbeStep::Sleep(inbox) => {
            inbox.wake();
            true
        }
        ProbeStep::Disconnect(inbox) => run_disconnect(
            shared,
            hwnd,
            inbox,
            &mut || {
                if let Some(d) = pending.take() {
                    d();
                }
            },
            sample,
            raise,
        ),
        ProbeStep::NeedScreenReader => complete_dormancy_with_sr(shared, now, screen_reader()),
    }
}

#[doc(hidden)]
pub fn try_deactivate_idle_with<F, D>(
    shared: &SharedState,
    hwnd: isize,
    now: crate::time::Instant,
    probe: F,
    sample: &impl Fn(isize) -> NativeFocus,
    raise: impl FnMut(QueuedEvents),
) -> bool
where
    F: FnOnce(&mut rune_a11y::windows::Adapter) -> Option<D>,
    D: FnOnce(),
{
    try_deactivate_idle_or_dormant_with(shared, hwnd, now, probe, || true, sample, raise)
}

#[doc(hidden)]
pub fn try_deactivate_idle_or_dormant_with<F, D, S>(
    shared: &SharedState,
    hwnd: isize,
    now: crate::time::Instant,
    probe: F,
    screen_reader: S,
    sample: &impl Fn(isize) -> NativeFocus,
    mut raise: impl FnMut(QueuedEvents),
) -> bool
where
    F: FnOnce(&mut rune_a11y::windows::Adapter) -> Option<D>,
    D: FnOnce(),
    S: FnOnce() -> bool,
{
    let mut ops = IdleProbeSlot {
        probe: Some(probe),
        disconnect: None,
        screen_reader: Some(screen_reader),
    };
    try_deactivate_idle_or_dormant_dyn(shared, hwnd, now, &mut ops, sample, &mut raise)
}

#[inline(never)]
fn try_deactivate_idle_or_dormant_dyn(
    shared: &SharedState,
    hwnd: isize,
    now: crate::time::Instant,
    ops: &mut dyn IdleProbeOps,
    sample: &dyn Fn(isize) -> NativeFocus,
    raise: &mut dyn FnMut(QueuedEvents),
) -> bool {
    let step = match shared.state.try_lock() {
        Ok(mut s) if s.idle_probe == IdleProbe::Dormant => {
            if !s.adapter.is_active() {
                let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::Deactivated);
                ProbeStep::Done
            } else if !s.adapter.is_dormant() {
                let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::WokeFromDormant { now });
                ProbeStep::Done
            } else if shared.screen_reader_recheck.load(Ordering::Acquire) {
                ProbeStep::WakeDormant
            } else {
                ProbeStep::Done
            }
        }
        Ok(mut s) => {
            if !is_idle_due(s.idle_probe, now) {
                ProbeStep::Done
            } else if !s.adapter.is_active() {
                let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::Deactivated);
                ProbeStep::Done
            } else if ops.probe(&mut s.adapter) {
                let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::Deactivated);
                ProbeStep::Disconnect(s.activation.0.clone())
            } else if s.adapter.has_tree_traversed() {
                ProbeStep::NeedScreenReader
            } else if let Some(inbox) = finish_dormancy(&mut s, now, false) {
                ProbeStep::Sleep(inbox)
            } else {
                ProbeStep::Done
            }
        }
        Err(_) => ProbeStep::Done,
    };
    match step {
        ProbeStep::Done => false,
        ProbeStep::WakeDormant => {
            check_dormant_wake(shared, now, ops.screen_reader());
            false
        }
        ProbeStep::Sleep(inbox) => {
            inbox.wake();
            true
        }
        ProbeStep::Disconnect(inbox) => {
            run_disconnect(shared, hwnd, inbox, &mut || ops.disconnect(), sample, raise)
        }
        ProbeStep::NeedScreenReader => complete_dormancy_with_sr(shared, now, ops.screen_reader()),
    }
}

struct DeferredActivation {
    enqueued: bool,
}

impl rune_a11y::ActivationHandler for DeferredActivation {
    fn request_initial_tree(&mut self) -> Option<rune_a11y::TreeUpdate> {
        self.enqueued = true;
        None
    }
}

#[doc(hidden)]
pub fn handle_wm_getobject_with<F: FnOnce() -> bool>(
    shared: &SharedState,
    wparam: usize,
    lparam: isize,
    is_iconic: F,
    now: crate::time::Instant,
) -> Option<impl Into<LRESULT> + use<F>> {
    let mut is_iconic = Some(is_iconic);
    handle_wm_getobject_dyn(
        shared,
        wparam,
        lparam,
        &mut || is_iconic.take().is_some_and(|f| f()),
        now,
    )
}

#[inline(never)]
fn handle_wm_getobject_dyn(
    shared: &SharedState,
    wparam: usize,
    lparam: isize,
    is_iconic: &mut dyn FnMut() -> bool,
    now: crate::time::Instant,
) -> Option<impl Into<LRESULT> + use<>> {
    let mut checked_iconic = false;
    loop {
        let (res, wake_inbox) = {
            // Held strictly around provider lookup/placeholder creation (never across `is_iconic`,
            // worker tree commits, `Shared::wake` / `PostMessageW`, or `UiaReturnRawElementProvider`).
            let mut guard = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.adapter.is_active() && !checked_iconic {
                checked_iconic = true;
                drop(guard);
                if is_iconic() {
                    return None;
                }
                continue;
            }
            let s = &mut *guard;
            let was_active = s.adapter.is_active();
            let mut need_wake = false;
            if was_active
                && s.adapter.is_dormant()
                && !rune_a11y::windows::Adapter::in_uia_raise()
                && rune_a11y::windows::Adapter::is_wm_getobject_target(lparam)
                && s.adapter.wake_from_dormant()
            {
                s.activation.0.enqueue(Inbox::activate);
                need_wake = true;
            }
            let mut activation = DeferredActivation { enqueued: false };
            let res = s
                .adapter
                .handle_wm_getobject(wparam, lparam, &mut activation);
            if activation.enqueued {
                s.activation.0.enqueue(Inbox::activate);
                need_wake = true;
            }
            if res.is_some()
                && !s.adapter.is_dormant()
                && (!was_active || !rune_a11y::windows::Adapter::in_uia_raise())
            {
                let traversed = s.adapter.has_tree_traversed();
                let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::GetObject { now, traversed });
            }
            (res, need_wake.then(|| Arc::clone(&s.activation.0)))
        };
        // `SharedState::state` is dropped strictly before waking the host (`PostMessageW`).
        if let Some(inbox) = wake_inbox {
            inbox.wake();
        }
        return res;
    }
}

#[doc(hidden)]
pub fn handle_settings_change_with(
    shared: &SharedState,
    message: u32,
    now: crate::time::Instant,
    screen_reader: impl FnOnce() -> bool,
) -> bool {
    let mut screen_reader = Some(screen_reader);
    handle_settings_change_dyn(shared, message, now, &mut || {
        screen_reader.take().is_some_and(|f| f())
    })
}

#[inline(never)]
fn handle_settings_change_dyn(
    shared: &SharedState,
    message: u32,
    now: crate::time::Instant,
    screen_reader: &mut dyn FnMut() -> bool,
) -> bool {
    match shared.state.try_lock() {
        Ok(s) if message == WM_SETTINGCHANGE && s.adapter.is_dormant() => {}
        Ok(s) => {
            if message == WM_SETTINGCHANGE {
                shared.screen_reader_recheck.store(false, Ordering::Release);
            }
            let inbox = s.activation.0.clone();
            inbox.enqueue(|i| i.settings = true);
            drop(s);
            inbox.wake();
            return false;
        }
        Err(_) => {
            if message == WM_SETTINGCHANGE {
                shared.screen_reader_recheck.store(true, Ordering::Release);
                shared.inbox.wake();
            }
            return false;
        }
    }
    let sr = screen_reader();
    let mut wake_dormant = false;
    let inbox = match shared.state.try_lock() {
        Ok(mut s) => {
            shared.screen_reader_recheck.store(false, Ordering::Release);
            wake_dormant = sr && s.adapter.is_dormant() && s.adapter.wake_from_dormant();
            if wake_dormant {
                let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::StillActive { now });
            }
            let inbox = s.activation.0.clone();
            inbox.enqueue(|i| {
                i.settings = true;
                if wake_dormant {
                    i.activate();
                }
            });
            Some(inbox)
        }
        Err(_) => {
            shared.screen_reader_recheck.store(true, Ordering::Release);
            Some(Arc::clone(&shared.inbox))
        }
    };
    if let Some(inbox) = inbox {
        inbox.wake();
    }
    wake_dormant
}
