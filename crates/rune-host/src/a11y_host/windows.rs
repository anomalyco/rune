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
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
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

use super::worker::WorkerMailbox;
use crate::a11y::tree::TreeCommitTarget;
use crate::a11y::{Actions, Activation, Inbox, Shared};

mod focus;
mod idle;
mod probe;
mod worker;
#[doc(hidden)]
pub use focus::{FocusEffect, FocusEvent, HostFocus, NativeFocus, focus_event_for_message, step};
#[doc(hidden)]
pub use idle::{
    DORMANT_QUERY_SILENCE, IDLE_DEACTIVATE_GRACE, IDLE_RECHECK_INTERVAL, IdleProbe,
    IdleProbeEffect, IdleProbeEvent, PROBE_DEACTIVATE_GRACE, step_idle_probe,
};
#[doc(hidden)]
pub use probe::{
    handle_settings_change_with, handle_wm_getobject_with, try_deactivate_idle_or_dormant_with,
    try_deactivate_idle_with,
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
    /// Last host-focus state sent to the active worker (`0` = unset, `1` = false, `2` = true).
    last_worker_focus: AtomicU8,
    /// Optional logical host-focus override (`0` = follow Win32, `1` = false, `2` = true).
    focus_override: AtomicU8,
    /// Monotonic session token bumped on detach/respawn so detached workers cannot mutate new state.
    worker_session: AtomicU64,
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
        let (scroll_shared, batch_shared, wake_shared, text_wake) = (
            Arc::clone(&actions.0),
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
            .with_reactivate_handler(move || wake_shared.push(Inbox::activate))
            .with_text_pattern_handler(move || text_wake.wake());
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
            last_worker_focus: AtomicU8::new(0),
            focus_override: AtomicU8::new(0),
            worker_session: AtomicU64::new(0),
            worker_mailbox: Mutex::new(None),
        }
    }

    #[doc(hidden)] pub fn is_text_pattern_requested(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .adapter
            .is_text_pattern_requested()
    }

    fn attach_worker(&self, mailbox: Arc<WorkerMailbox>) {
        self.last_worker_focus.store(0, Ordering::Release);
        *self.worker_mailbox.lock().unwrap_or_else(|e| e.into_inner()) = Some(mailbox);
        self.worker_active.store(true, Ordering::Release);
    }

    fn detach_worker(&self) {
        self.worker_active.store(false, Ordering::Release);
        self.last_worker_focus.store(0, Ordering::Release);
        self.worker_session.fetch_add(1, Ordering::AcqRel);
        *self.worker_mailbox.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn begin_worker_session(&self) -> u64 {
        self.worker_session.fetch_add(1, Ordering::AcqRel) + 1
    }

    #[inline]
    pub(super) fn is_worker_session(&self, session_id: u64) -> bool {
        self.worker_session.load(Ordering::Acquire) == session_id
    }

    #[inline]
    fn effective_focus_with(
        &self,
        hwnd: isize,
        sample: &impl Fn(isize) -> NativeFocus,
    ) -> NativeFocus {
        match self.focus_override.load(Ordering::Acquire) {
            1 => NativeFocus { foreground: false, thread_focus: false },
            2 => NativeFocus { foreground: true, thread_focus: true },
            _ => sample(hwnd),
        }
    }

    #[inline]
    fn effective_focus(&self, hwnd: isize) -> NativeFocus {
        self.effective_focus_with(hwnd, &sample_focus)
    }

    fn try_send_host_focus(&self, focused: bool) -> bool {
        if !self.worker_active.load(Ordering::Acquire) {
            return false;
        }
        let Some(mailbox) = self
            .worker_mailbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        else {
            return false;
        };
        let encoded = if focused { 2 } else { 1 };
        if self.last_worker_focus.swap(encoded, Ordering::AcqRel) == encoded {
            return true;
        }
        if mailbox.push_host_focus(focused) {
            true
        } else {
            self.last_worker_focus.store(0, Ordering::Release);
            false
        }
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

#[doc(hidden)] pub fn set_focus_override_with(
    shared: &SharedState,
    hwnd: isize,
    override_focus: Option<bool>,
    sample: &impl Fn(isize) -> NativeFocus,
    raise: &mut impl FnMut(QueuedEvents),
) {
    let encoded = match override_focus {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    };
    if shared.focus_override.swap(encoded, Ordering::AcqRel) == encoded {
        return;
    }
    let eff_sample = |h| shared.effective_focus_with(h, sample);
    let effective = eff_sample(hwnd);
    if !shared.try_send_host_focus(effective.is_focused()) {
        apply_focus_event(shared, hwnd, FocusEvent::Reconcile(effective), &eff_sample, raise);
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
    if shared.focus_override.load(Ordering::Acquire) != 0 {
        return;
    }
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
    shutting_down: Option<&AtomicBool>,
) -> bool {
    use rune_win32::Win32::UI::Accessibility::NotifyWinEvent;
    use rune_win32::Win32::UI::WindowsAndMessaging::{CHILDID_SELF, OBJID_CLIENT};
    if shutting_down.is_some_and(|s| s.load(Ordering::Acquire)) {
        return false;
    }
    let (events, armed_due) = {
        let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
        notify_events_mut(changes, motion, now, &mut s)
    };
    for event in events.into_iter().flatten() {
        if shutting_down.is_some_and(|s| s.load(Ordering::Acquire)) {
            return false;
        }
        rune_a11y::windows::Adapter::with_uia_raise_guard(|| {
            // SAFETY: `hwnd` is a live window handle and all Rust locks have been released above.
            unsafe {
                NotifyWinEvent(event, hwnd as _, OBJID_CLIENT, CHILDID_SELF as i32);
            }
        });
    }
    armed_due
}

enum HookDetach {
    RuneWindow,
    Custom(Option<Box<dyn FnOnce()>>),
}

#[doc(hidden)] pub struct Adapter {
    #[doc(hidden)] pub hwnd: isize,
    #[doc(hidden)] pub shared: Arc<SharedState>,
    #[doc(hidden)] pub win_events: Arc<Mutex<RootWinEventState>>,
    detach: HookDetach,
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
                    let sample = |h| shared.effective_focus(h);
                    if shared.try_send_host_focus(sample(hwnd).is_focused()) {
                        shared.reconcile_pending.store(false, Ordering::Release);
                    } else {
                        flush_pending_focus(shared, hwnd, &sample, &mut raise_events);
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
                if shared.focus_override.load(Ordering::Acquire) == 0
                    && let Some(event) = focus_event_for_message(message, wparam, || sample_focus(hwnd))
                    && !shared.try_send_host_focus(event.is_focused())
                {
                    let sample = |h| shared.effective_focus(h);
                    apply_focus_event(shared, hwnd, event, &sample, &mut raise_events);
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
        Self::for_hwnd_inner(hwnd, activation, actions, |hook| {
            window
                .set_win32_a11y_hook(Some(hook))
                .then_some(HookDetach::RuneWindow)
        })
    }

    #[doc(hidden)] pub fn for_hwnd(
        hwnd: isize,
        activation: Activation,
        actions: Actions,
        install: impl FnOnce(Rc<dyn Win32A11yHook>) -> Option<Box<dyn FnOnce()>>,
    ) -> Option<Self> {
        if hwnd == 0 {
            return None;
        }
        Self::for_hwnd_inner(hwnd, activation, actions, |hook| {
            install(hook).map(|detach| HookDetach::Custom(Some(detach)))
        })
    }

    fn for_hwnd_inner(
        hwnd: isize,
        activation: Activation,
        actions: Actions,
        install: impl FnOnce(Rc<dyn Win32A11yHook>) -> Option<HookDetach>,
    ) -> Option<Self> {
        let shared = Arc::new(SharedState::new(hwnd, sample_focus(hwnd), activation, actions));
        let hook: Rc<dyn Win32A11yHook> = Rc::new(A11yHook(Arc::clone(&shared)));
        let detach = install(hook)?;
        Some(Adapter {
            hwnd,
            shared,
            win_events: Arc::new(Mutex::new(RootWinEventState::default())),
            detach,
        })
    }

    pub(crate) fn make_worker_target(&self, wake: crate::Waker) -> WinWorkerTarget {
        let session_id = self.shared.begin_worker_session();
        let context_gen = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .adapter
            .context_generation();
        WinWorkerTarget {
            hwnd: self.hwnd,
            shared: Arc::clone(&self.shared),
            win_events: Arc::clone(&self.win_events),
            tree: rune_a11y::SharedA11yTree::empty(),
            wake,
            applied_focus_seq: 0,
            session_id,
            context_gen,
        }
    }

    pub(super) fn attach_worker_mailbox(&self, mailbox: Arc<WorkerMailbox>) {
        self.shared.attach_worker(mailbox);
    }

    pub(super) fn detach_worker_mailbox(&self) {
        self.shared.detach_worker();
    }

    pub(super) fn mark_disconnected_for_shutdown(&self) {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .adapter
            .mark_disconnected_for_shutdown();
    }

    pub(super) fn sync_changed_focus_to_worker(&self) {
        self.shared.reconcile_pending.store(false, Ordering::Release);
        let focused = self.shared.effective_focus(self.hwnd).is_focused();
        let _ = self.shared.try_send_host_focus(focused);
    }

    pub(super) fn set_focus_override(&self, override_focus: Option<bool>) {
        set_focus_override_with(&self.shared, self.hwnd, override_focus, &sample_focus, &mut raise_events);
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
        let _ = emit_win_events_unlocked(self.hwnd, &self.win_events, changes, motion, now, None);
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

    #[doc(hidden)] pub fn is_text_pattern_requested(&self) -> bool {
        self.shared.is_text_pattern_requested()
    }

    #[doc(hidden)] pub fn idle_deadline(&self) -> Option<crate::time::Instant> {
        self.shared.state.try_lock().ok().and_then(|s| s.idle_probe.deadline())
    }

    #[doc(hidden)] pub fn try_deactivate_idle(&mut self, now: crate::time::Instant) -> bool {
        probe::try_deactivate_idle_probed(
            &self.shared,
            self.hwnd,
            now,
            rune_a11y::windows::Adapter::uia_clients_are_listening,
            super::system_screen_reader_active,
            &|h| self.shared.effective_focus(h),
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
        let sample = |h| self.shared.effective_focus(h);
        self.shared.reconcile_pending.store(false, Ordering::Release);
        apply_focus_event(
            &self.shared,
            self.hwnd,
            FocusEvent::Reconcile(sample(self.hwnd)),
            &sample,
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
        flush_pending_focus(&self.shared, self.hwnd, &sample, &mut raise_events);
    }

    fn commit_delta(
        &mut self,
        shared_tree: &mut rune_a11y::SharedA11yTree,
        apply: &mut dyn FnMut(&mut rune_a11y::A11yTree, &mut dyn rune_a11y::BridgeChangeHandler),
    ) {
        let sample = |h| self.shared.effective_focus(h);
        self.shared.reconcile_pending.store(false, Ordering::Release);
        apply_focus_event(
            &self.shared,
            self.hwnd,
            FocusEvent::Reconcile(sample(self.hwnd)),
            &sample,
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
        flush_pending_focus(&self.shared, self.hwnd, &sample, &mut raise_events);
    }
}

impl Drop for Adapter {
    fn drop(&mut self) {
        if !self.shared.destroyed.load(Ordering::Acquire) {
            match &mut self.detach {
                HookDetach::RuneWindow => {
                    let _ = set_hwnd_a11y_hook(self.hwnd, None);
                }
                HookDetach::Custom(detach) => {
                    if let Some(f) = detach.take() {
                        f();
                    }
                }
            }
        }
    }
}