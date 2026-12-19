//! UI Automation for a window: `rune-a11y`'s adapter answers `WM_GETOBJECT`, focus, and theme
//! messages via `RuneWndProc`'s ordered `Win32A11yHook` slot (after `Win32NativeViewHook` and
//! ahead of `Win32ChromeHook`), with zero per-window Win32 subclasses.
//!
//! All tree commits, `QueuedEvents::raise()`, and root `NotifyWinEvent` broadcasts execute on the
//! lazy MTA `"rune-a11y"` worker thread (`WinWorkerTarget`), dropping [`SharedState::state`] and
//! [`rune_a11y::SharedA11yTree`] strictly before any Win32/UIA FFI call.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune_a11y::windows::{HWND, LRESULT, QueuedEvents};
use rune_win32::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use rune_win32::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, IsIconic, WM_ACTIVATE, WM_ACTIVATEAPP, WM_GETOBJECT, WM_KILLFOCUS,
    WM_SETFOCUS, WM_SETTINGCHANGE, WM_SYSCOLORCHANGE, WM_THEMECHANGED,
};
use winit::platform::windows::{
    Win32A11yHook, Win32HookOutcome, WindowExtWindows, set_hwnd_a11y_hook,
};

use super::worker::{UrgentA11yOp, WorkerMailbox};
use crate::a11y::tree::TreeCommitTarget;
use crate::a11y::{Actions, Activation, Inbox, Shared};

mod focus;
mod idle;
mod worker;
#[doc(hidden)]
pub use focus::{FocusEffect, FocusEvent, HostFocus, NativeFocus, focus_event_for_message, step};
#[doc(hidden)]
pub use idle::{
    DORMANT_QUERY_SILENCE, IDLE_DEACTIVATE_GRACE, IDLE_RECHECK_INTERVAL, IdleProbe,
    IdleProbeEffect, IdleProbeEvent, PROBE_DEACTIVATE_GRACE, step_idle_probe,
};
pub(crate) use worker::WinWorkerTarget;

/// Minimum spacing between root `OBJID_CLIENT` WinEvent broadcasts (`EVENT_OBJECT_REORDER` /
/// `EVENT_OBJECT_LOCATIONCHANGE`) at rest while AccessKit's own targeted UIA events continue
/// immediately.
#[doc(hidden)] pub const ROOT_WINEVENT_INTERVAL: Duration = Duration::from_millis(250);

fn sample_focus(hwnd: isize) -> NativeFocus {
    // SAFETY: reads foreground and thread-local focus handles; `hwnd` belongs to this thread.
    unsafe { NativeFocus::from_handles(hwnd, GetForegroundWindow() as isize, GetFocus() as isize) }
}

fn raise_events(events: QueuedEvents) {
    events.raise();
}

/// Thread-safe core shared between `WndProc` (UI thread) and the lazy MTA `"rune-a11y"` worker.
#[doc(hidden)] pub struct WinAdapterCore {
    #[doc(hidden)] pub adapter: rune_a11y::windows::Adapter,
    #[doc(hidden)] pub activation: Activation,
    #[doc(hidden)] pub focus: HostFocus,
    #[doc(hidden)] pub idle_probe: IdleProbe,
}

#[doc(hidden)] pub type State = WinAdapterCore;

#[doc(hidden)] pub struct SharedState {
    #[doc(hidden)] pub state: Mutex<WinAdapterCore>,
    #[doc(hidden)] pub inbox: Arc<Shared>,
    /// A focus or activation message arrived while `state` was already locked; reconcile once
    /// the lock ends.
    #[doc(hidden)] pub reconcile_pending: AtomicBool,
    #[doc(hidden)] pub screen_reader_recheck: AtomicBool,
    #[doc(hidden)] pub destroyed: AtomicBool,
    /// Fast-path flag indicating whether `worker_mailbox` holds an active `"rune-a11y"` mailbox.
    worker_active: AtomicBool,
    worker_mailbox: Mutex<Option<Arc<WorkerMailbox>>>,
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<SharedState>();
};

impl SharedState {
    #[doc(hidden)] pub fn new(
        hwnd: isize,
        native: NativeFocus,
        activation: Activation,
        actions: Actions,
    ) -> Self {
        let focus = HostFocus::from_native(native);
        let inbox = Arc::clone(&activation.0);
        let (scroll_shared, batch_shared, wake_shared) = (
            Arc::clone(&actions.0),
            Arc::clone(&actions.0),
            Arc::clone(&actions.0),
        );
        let adapter = rune_a11y::windows::Adapter::new(hwnd as HWND, focus.is_focused(), actions)
            .with_scroll_offset_handler(move |offset| {
                scroll_shared.push(|i| {
                    i.push_partial_scroll_offset(
                        offset.target_tree,
                        offset.target_node,
                        offset.x,
                        offset.y,
                    );
                });
            })
            .with_action_batch_handler(move |requests| {
                batch_shared.push(|i| {
                    for request in requests {
                        i.push_action(request);
                    }
                });
            })
            .with_reactivate_handler(move || wake_shared.push(Inbox::activate));
        Self {
            state: Mutex::new(WinAdapterCore {
                adapter,
                activation,
                focus,
                idle_probe: IdleProbe::Inactive,
            }),
            inbox,
            reconcile_pending: AtomicBool::new(false),
            screen_reader_recheck: AtomicBool::new(false),
            destroyed: AtomicBool::new(false),
            worker_active: AtomicBool::new(false),
            worker_mailbox: Mutex::new(None),
        }
    }

    fn attach_worker(&self, mailbox: Arc<WorkerMailbox>) {
        *self.worker_mailbox.lock().unwrap_or_else(|e| e.into_inner()) = Some(mailbox);
        self.worker_active.store(true, Ordering::Release);
    }

    fn detach_worker(&self) {
        self.worker_active.store(false, Ordering::Release);
        *self.worker_mailbox.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn try_send_host_focus(&self, focused: bool) -> bool {
        if !self.worker_active.load(Ordering::Acquire) {
            return false;
        }
        let mailbox = self
            .worker_mailbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        mailbox.is_some_and(|mb| mb.push_urgent(UrgentA11yOp::HostFocus(focused)))
    }
}

fn step_adapter_focus(state: &mut WinAdapterCore, event: FocusEvent) -> Option<QueuedEvents> {
    let mut queued = None;
    for effect in step(&mut state.focus, event) {
        match effect {
            FocusEffect::UpdateAdapter(focused) => {
                queued = state.adapter.update_window_focus_state(focused);
            }
        }
    }
    queued
}

pub(super) fn apply_host_focus_bool(state: &mut WinAdapterCore, focused: bool) -> Option<QueuedEvents> {
    let next = HostFocus::from_bool(focused);
    if state.focus == next {
        return None;
    }
    state.focus = next;
    state.adapter.update_window_focus_state(focused)
}

fn apply_focus_event(
    shared: &SharedState,
    hwnd: isize,
    event: FocusEvent,
    sample: &impl Fn(isize) -> NativeFocus,
    raise: &mut impl FnMut(QueuedEvents),
) {
    let events = match shared.state.try_lock() {
        Ok(mut s) => step_adapter_focus(&mut s, event),
        Err(_) => {
            shared.reconcile_pending.store(true, Ordering::Release);
            return;
        }
    };
    if let Some(events) = events {
        raise(events);
    }
    flush_pending_focus(shared, hwnd, sample, raise);
}

#[doc(hidden)] pub fn flush_pending_focus(
    shared: &SharedState,
    hwnd: isize,
    sample: &impl Fn(isize) -> NativeFocus,
    raise: &mut impl FnMut(QueuedEvents),
) {
    while shared.reconcile_pending.swap(false, Ordering::AcqRel) {
        let native = sample(hwnd);
        let events = match shared.state.try_lock() {
            Ok(mut s) => step_adapter_focus(&mut s, FocusEvent::Reconcile(native)),
            Err(_) => {
                shared.reconcile_pending.store(true, Ordering::Release);
                return;
            }
        };
        if let Some(events) = events {
            raise(events);
        }
    }
}

#[doc(hidden)] pub fn handle_focus_message(
    shared: &SharedState,
    hwnd: isize,
    message: u32,
    wparam: usize,
    sample: &impl Fn(isize) -> NativeFocus,
    raise: &mut impl FnMut(QueuedEvents),
) {
    let Some(event) = focus_event_for_message(message, wparam, || sample(hwnd)) else {
        return;
    };
    apply_focus_event(shared, hwnd, event, sample, raise);
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn update_with(
    shared: &SharedState,
    hwnd: isize,
    update: rune_a11y::TreeUpdate,
    sample: &impl Fn(isize) -> NativeFocus,
    raise: &mut impl FnMut(QueuedEvents),
) {
    shared.reconcile_pending.store(false, Ordering::Release);
    apply_focus_event(shared, hwnd, FocusEvent::Reconcile(sample(hwnd)), sample, raise);
    let events = shared.state.try_lock().ok().and_then(|mut s| {
        if update.tree.is_none() && s.adapter.is_placeholder() {
            return None;
        }
        s.adapter.update_if_active(|| update)
    });
    if let Some(events) = events {
        raise(events);
    }
    flush_pending_focus(shared, hwnd, sample, raise);
}

#[doc(hidden)] pub fn try_deactivate_idle_with<F, D>(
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

#[doc(hidden)] pub fn try_deactivate_idle_or_dormant_with<F, D, S>(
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
    enum Outcome<D> {
        None,
        Disconnect(Arc<Shared>, D),
        Sleep(Arc<Shared>),
        Wake(Arc<Shared>),
    }
    let outcome = match shared.state.try_lock() {
        Ok(mut s) if s.idle_probe == IdleProbe::Dormant => {
            if !s.adapter.is_active() {
                let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::Deactivated);
                Outcome::None
            } else if !s.adapter.is_dormant() {
                let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::WokeFromDormant { now });
                Outcome::None
            } else if shared.screen_reader_recheck.swap(false, Ordering::AcqRel)
                && screen_reader()
                && s.adapter.wake_from_dormant()
            {
                let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::StillActive { now });
                let inbox = s.activation.0.clone();
                inbox.enqueue(Inbox::activate);
                Outcome::Wake(inbox)
            } else {
                Outcome::None
            }
        }
        Ok(mut s) => {
            let mut should_probe = false;
            for IdleProbeEffect::ProbeNow in
                step_idle_probe(&mut s.idle_probe, IdleProbeEvent::Turn { now })
            {
                should_probe = true;
            }
            if !should_probe {
                return false;
            }
            if !s.adapter.is_active() {
                let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::Deactivated);
                return false;
            }
            if let Some(disconnect) = probe(&mut s.adapter) {
                let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::Deactivated);
                Outcome::Disconnect(s.activation.0.clone(), disconnect)
            } else {
                let inbox = s.activation.0.clone();
                let sr_active = s.adapter.has_tree_traversed() && screen_reader();
                // Latch `dormant = true` and enqueue `Deactivate` under the inbox lock so no MTA
                // query can observe `dormant == true` and enqueue `Activate` ahead of `Deactivate`.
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
                        Outcome::Sleep(inbox)
                    }
                    Ok(false) => {
                        let _ =
                            step_idle_probe(&mut s.idle_probe, IdleProbeEvent::StillActive { now });
                        Outcome::None
                    }
                    Err(remaining) => {
                        let remaining = remaining.min(IDLE_DEACTIVATE_GRACE);
                        let _ = step_idle_probe(
                            &mut s.idle_probe,
                            IdleProbeEvent::RenewDormancy { now, remaining },
                        );
                        Outcome::None
                    }
                }
            }
        }
        Err(_) => return false,
    };
    match outcome {
        Outcome::None => false,
        Outcome::Wake(inbox) => {
            inbox.wake();
            false
        }
        Outcome::Sleep(inbox) => {
            inbox.wake();
            true
        }
        Outcome::Disconnect(inbox, disconnect) => {
            // Push `Inbox::deactivate` before disconnecting UIA providers so a re-entrant
            // `WM_GETOBJECT` arriving during `UiaDisconnectProvider` upgrades
            // `Deactivate -> Reactivate` cleanly.
            inbox.push(Inbox::deactivate);
            // All `Mutex` and `Context` locks are released before calling `UiaDisconnectProvider`.
            disconnect();
            flush_pending_focus(shared, hwnd, sample, &mut raise);
            true
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct RootWinEventState {
    #[doc(hidden)] pub pending_reorder: bool,
    #[doc(hidden)] pub pending_moved: bool,
    #[doc(hidden)] pub last_reorder: Option<crate::time::Instant>,
    #[doc(hidden)] pub last_moved: Option<crate::time::Instant>,
    /// Wake deadline for a root WinEvent debounced at rest (never set during active motion).
    #[doc(hidden)] pub flush_due: Option<crate::time::Instant>,
}

fn notify_events_mut(
    changes: crate::a11y::tree::Changes,
    motion: bool,
    now: crate::time::Instant,
    s: &mut RootWinEventState,
) -> ([Option<u32>; 2], bool) {
    use rune_win32::Win32::UI::WindowsAndMessaging::{
        EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_REORDER,
    };
    let prev_due = s.flush_due;
    s.pending_reorder |= changes.structure;
    s.pending_moved |= changes.moved;
    let mut emit = [None, None];
    let mut count = 0usize;
    if motion {
        s.flush_due = None;
        return (emit, false);
    }
    let mut next_due: Option<crate::time::Instant> = None;
    let mut record_due = |due: crate::time::Instant| {
        next_due = Some(next_due.map_or(due, |prev| prev.min(due)));
    };
    if s.pending_reorder {
        match s.last_reorder {
            Some(last) if now < last + ROOT_WINEVENT_INTERVAL => {
                record_due(last + ROOT_WINEVENT_INTERVAL);
            }
            _ => {
                s.pending_reorder = false;
                s.last_reorder = Some(now);
                emit[count] = Some(EVENT_OBJECT_REORDER);
                count += 1;
            }
        }
    }
    if s.pending_moved {
        match s.last_moved {
            Some(last) if now < last + ROOT_WINEVENT_INTERVAL => {
                record_due(last + ROOT_WINEVENT_INTERVAL);
            }
            _ => {
                s.pending_moved = false;
                s.last_moved = Some(now);
                emit[count] = Some(EVENT_OBJECT_LOCATIONCHANGE);
            }
        }
    }
    s.flush_due = next_due;
    (emit, prev_due.is_none() && s.flush_due.is_some())
}

#[doc(hidden)] pub fn notify_events(
    changes: crate::a11y::tree::Changes,
    motion: bool,
    now: crate::time::Instant,
    state: &Cell<RootWinEventState>,
    mut emit: impl FnMut(u32),
) {
    let mut s = state.get();
    let (events, _) = notify_events_mut(changes, motion, now, &mut s);
    state.set(s);
    for ev in events.into_iter().flatten() {
        emit(ev);
    }
}

pub(super) fn emit_win_events_unlocked(
    hwnd: isize,
    state: &Mutex<RootWinEventState>,
    changes: crate::a11y::tree::Changes,
    motion: bool,
    now: crate::time::Instant,
) -> bool {
    use rune_win32::Win32::UI::Accessibility::NotifyWinEvent;
    use rune_win32::Win32::UI::WindowsAndMessaging::{CHILDID_SELF, OBJID_CLIENT};
    let (events, armed_due) = {
        let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
        notify_events_mut(changes, motion, now, &mut s)
    };
    for event in events.into_iter().flatten() {
        rune_a11y::windows::Adapter::with_uia_raise_guard(|| {
            // SAFETY: `hwnd` is a live window handle and all Rust locks have been released above.
            unsafe {
                NotifyWinEvent(event, hwnd as _, OBJID_CLIENT, CHILDID_SELF as i32);
            }
        });
    }
    armed_due
}

#[doc(hidden)] pub struct Adapter {
    #[doc(hidden)] pub hwnd: isize,
    #[doc(hidden)] pub shared: Arc<SharedState>,
    #[doc(hidden)] pub win_events: Arc<Mutex<RootWinEventState>>,
}

#[doc(hidden)] pub fn handle_wm_getobject_with<F: FnOnce() -> bool>(
    shared: &SharedState,
    wparam: usize,
    lparam: isize,
    is_iconic: F,
    now: crate::time::Instant,
) -> Option<impl Into<LRESULT> + use<F>> {
    // Held strictly around provider lookup/placeholder creation and dropped before the caller
    // converts the return value via `UiaReturnRawElementProvider`.
    let mut s = shared.state.lock().unwrap_or_else(|e| e.into_inner());
    let s = &mut *s;
    if !s.adapter.is_active() && is_iconic() {
        return None;
    }
    let was_active = s.adapter.is_active();
    let res = s.adapter.handle_wm_getobject(wparam, lparam, &mut s.activation);
    if res.is_some()
        && !s.adapter.is_dormant()
        && (!was_active || !rune_a11y::windows::Adapter::in_uia_raise())
    {
        let traversed = s.adapter.has_tree_traversed();
        let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::GetObject { now, traversed });
    }
    res
}

#[doc(hidden)] pub fn handle_settings_change_with(
    shared: &SharedState,
    message: u32,
    now: crate::time::Instant,
    screen_reader: impl FnOnce() -> bool,
) -> bool {
    let mut wake_dormant = false;
    let inbox = match shared.state.try_lock() {
        Ok(mut s) => {
            if message == WM_SETTINGCHANGE {
                shared.screen_reader_recheck.store(false, Ordering::Release);
                wake_dormant =
                    s.adapter.is_dormant() && screen_reader() && s.adapter.wake_from_dormant();
                if wake_dormant {
                    let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::StillActive { now });
                }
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
            if message == WM_SETTINGCHANGE {
                shared.screen_reader_recheck.store(true, Ordering::Release);
                Some(Arc::clone(&shared.inbox))
            } else {
                None
            }
        }
    };
    if let Some(inbox) = inbox {
        inbox.wake();
    }
    wake_dormant
}

struct A11yHook(Arc<SharedState>);

impl Win32A11yHook for A11yHook {
    fn on_message(
        &self,
        hwnd: isize,
        message: u32,
        wparam: usize,
        lparam: isize,
    ) -> Win32HookOutcome {
        let shared = &self.0;
        match message {
            WM_GETOBJECT => {
                let result = handle_wm_getobject_with(
                    shared,
                    wparam,
                    lparam,
                    move || {
                        // SAFETY: `IsIconic` is a read-only Win32 query on this thread's live `HWND`.
                        unsafe { IsIconic(hwnd as HWND) != 0 }
                    },
                    crate::time::now(),
                );
                if shared.reconcile_pending.load(Ordering::Acquire) {
                    if shared.try_send_host_focus(sample_focus(hwnd).is_focused()) {
                        shared.reconcile_pending.store(false, Ordering::Release);
                    } else {
                        flush_pending_focus(shared, hwnd, &sample_focus, &mut raise_events);
                    }
                }
                if let Some(result) = result {
                    // `SharedState::state` mutex is dropped before `UiaReturnRawElementProvider`.
                    let result: LRESULT = result.into();
                    return Win32HookOutcome::Handled(result);
                }
            }
            WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED => {
                let _ = handle_settings_change_with(
                    shared,
                    message,
                    crate::time::now(),
                    super::system_screen_reader_active,
                );
            }
            WM_SETFOCUS | WM_KILLFOCUS | WM_ACTIVATEAPP | WM_ACTIVATE => {
                if let Some(event) = focus_event_for_message(message, wparam, || sample_focus(hwnd))
                    && !shared.try_send_host_focus(event.is_focused())
                {
                    apply_focus_event(shared, hwnd, event, &sample_focus, &mut raise_events);
                }
            }
            _ => {}
        }
        Win32HookOutcome::Pass
    }

    fn on_ncdestroy(&self, _hwnd: isize) {
        self.0.destroyed.store(true, Ordering::Release);
    }
}

impl Adapter {
    #[doc(hidden)] pub fn new(
        window: &winit::window::Window,
        activation: Activation,
        actions: Actions,
    ) -> Option<Self> {
        let hwnd = window.win32_hwnd()?;
        let shared = Arc::new(SharedState::new(hwnd, sample_focus(hwnd), activation, actions));
        let hook: Rc<dyn Win32A11yHook> = Rc::new(A11yHook(Arc::clone(&shared)));
        if !window.set_win32_a11y_hook(Some(hook)) {
            return None;
        }
        Some(Adapter {
            hwnd,
            shared,
            win_events: Arc::new(Mutex::new(RootWinEventState::default())),
        })
    }

    pub(crate) fn make_worker_target(&self, wake: crate::Waker) -> WinWorkerTarget {
        WinWorkerTarget {
            hwnd: self.hwnd,
            shared: Arc::clone(&self.shared),
            win_events: Arc::clone(&self.win_events),
            tree: rune_a11y::SharedA11yTree::empty(),
            wake,
        }
    }

    pub(super) fn attach_worker_mailbox(&self, mailbox: Arc<WorkerMailbox>) {
        self.shared.attach_worker(mailbox);
    }

    pub(super) fn detach_worker_mailbox(&self) {
        self.shared.detach_worker();
    }

    pub(super) fn take_focus_for_batch(&self) -> bool {
        self.shared.reconcile_pending.store(false, Ordering::Release);
        sample_focus(self.hwnd).is_focused()
    }

    pub(super) fn has_pending_win_events(&self) -> bool {
        let s = self.win_events.lock().unwrap_or_else(|e| e.into_inner());
        s.pending_reorder || s.pending_moved
    }

    #[doc(hidden)] pub fn notify(
        &self,
        changes: crate::a11y::tree::Changes,
        motion: bool,
        now: crate::time::Instant,
    ) {
        let _ = emit_win_events_unlocked(self.hwnd, &self.win_events, changes, motion, now);
    }

    #[doc(hidden)] pub fn flush_pending_events(&self, now: crate::time::Instant) {
        if !self.has_pending_win_events() {
            return;
        }
        self.notify(crate::a11y::tree::Changes::default(), false, now);
    }

    #[doc(hidden)] pub fn defer_pending_events_for_motion(&self) {
        let mut s = self.win_events.lock().unwrap_or_else(|e| e.into_inner());
        s.flush_due = None;
    }

    #[doc(hidden)] pub fn pending_win_event_deadline(&self) -> Option<crate::time::Instant> {
        self.win_events.lock().unwrap_or_else(|e| e.into_inner()).flush_due
    }

    #[doc(hidden)] pub fn clear_pending_events(&self) {
        *self.win_events.lock().unwrap_or_else(|e| e.into_inner()) = RootWinEventState::default();
    }

    #[doc(hidden)] pub fn idle_deadline(&self) -> Option<crate::time::Instant> {
        self.shared.state.try_lock().ok().and_then(|s| s.idle_probe.deadline())
    }

    #[doc(hidden)] pub fn try_deactivate_idle(&mut self, now: crate::time::Instant) -> bool {
        try_deactivate_idle_or_dormant_with(
            &self.shared,
            self.hwnd,
            now,
            |adapter| adapter.try_deactivate_idle(IDLE_DEACTIVATE_GRACE),
            super::system_screen_reader_active,
            &sample_focus,
            raise_events,
        )
    }
}

impl TreeCommitTarget for Adapter {
    fn commit_full(
        &mut self,
        shared_tree: &mut rune_a11y::SharedA11yTree,
        apply_reset: &mut dyn FnMut(&mut rune_a11y::A11yTree),
        apply_diff: &mut dyn FnMut(&mut rune_a11y::A11yTree, &mut dyn rune_a11y::BridgeChangeHandler),
    ) {
        self.shared.reconcile_pending.store(false, Ordering::Release);
        apply_focus_event(
            &self.shared,
            self.hwnd,
            FocusEvent::Reconcile(sample_focus(self.hwnd)),
            &sample_focus,
            &mut raise_events,
        );
        let events = match self.shared.state.try_lock() {
            Ok(mut s) => s.adapter.commit_shared_full(shared_tree, apply_reset, apply_diff),
            Err(_) => {
                apply_reset(&mut shared_tree.write());
                None
            }
        };
        if let Some(events) = events {
            raise_events(events);
        }
        flush_pending_focus(&self.shared, self.hwnd, &sample_focus, &mut raise_events);
    }

    fn commit_delta(
        &mut self,
        shared_tree: &mut rune_a11y::SharedA11yTree,
        apply: &mut dyn FnMut(&mut rune_a11y::A11yTree, &mut dyn rune_a11y::BridgeChangeHandler),
    ) {
        self.shared.reconcile_pending.store(false, Ordering::Release);
        apply_focus_event(
            &self.shared,
            self.hwnd,
            FocusEvent::Reconcile(sample_focus(self.hwnd)),
            &sample_focus,
            &mut raise_events,
        );
        let events = match self.shared.state.try_lock() {
            Ok(mut s) => s.adapter.commit_shared_delta(shared_tree, apply),
            Err(_) => {
                apply(&mut shared_tree.write(), &mut rune_a11y::NoopChangeHandler);
                None
            }
        };
        if let Some(events) = events {
            raise_events(events);
        }
        flush_pending_focus(&self.shared, self.hwnd, &sample_focus, &mut raise_events);
    }
}

impl Drop for Adapter {
    fn drop(&mut self) {
        if !self.shared.destroyed.load(Ordering::Acquire) {
            let _ = set_hwnd_a11y_hook(self.hwnd, None);
        }
    }
}