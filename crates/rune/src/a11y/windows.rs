//! UI Automation for a window: AccessKit's adapter answers the window's `WM_GETOBJECT`.
//! AccessKit's own subclassing adapter must exist before the window first shows; Rune's windows
//! open shown, so this subclasses with `SetWindowSubclass` instead, which works at any time.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use accesskit_windows::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, IsIconic, WA_INACTIVE, WM_ACTIVATE, WM_ACTIVATEAPP, WM_GETOBJECT,
    WM_KILLFOCUS, WM_NCDESTROY, WM_SETFOCUS, WM_SETTINGCHANGE, WM_SYSCOLORCHANGE, WM_THEMECHANGED,
};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::machine::Effects;

use super::{Actions, Activation, Inbox};

const SUBCLASS_ID: usize = 0x5255_4e41; // "RUNA"
/// Grace period after activation / most recent `WM_GETOBJECT` before checking whether a traversed
/// UIA client left no live listeners or COM references.
const IDLE_DEACTIVATE_GRACE: Duration = Duration::from_secs(10);
/// Shortened grace period for bare root-only `WM_GETOBJECT` probes (Windows Shell, Taskbar, Snap
/// Assist, PowerToys) that never traversed children, hit-tested, inspected non-root nodes, or
/// invoked actions/patterns.
const PROBE_DEACTIVATE_GRACE: Duration = Duration::from_secs(2);
/// Minimum spacing between lazy active-turn checks after the initial one-shot wake saw a live UIA
/// client or external COM reference, so `UiaClientsAreListening` never runs per frame and an idle
/// window with a real screen reader arms zero background timer wakes.
const IDLE_RECHECK_INTERVAL: Duration = Duration::from_secs(30);
/// Minimum spacing between root `OBJID_CLIENT` WinEvent broadcasts (`EVENT_OBJECT_REORDER` /
/// `EVENT_OBJECT_LOCATIONCHANGE`) at rest while AccessKit's own targeted UIA events continue
/// immediately.
const ROOT_WINEVENT_INTERVAL: Duration = Duration::from_millis(250);

/// Mode of the Windows UIA idle-deactivation probe.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum IdleProbe {
    /// Adapter is `Inactive`; no timer armed and no deactivation check needed.
    #[default]
    Inactive,
    /// Adapter was activated or refreshed via `WM_GETOBJECT` and holds a one-shot wake deadline at
    /// `due` so even an otherwise idle window releases a one-off probe's UIA tree.
    Armed { due: crate::time::Instant },
    /// A live UIA client or external COM reference remained when the one-shot wake fired. No
    /// background timer stays armed (`deadline() == None`); future active turns re-check lazily at
    /// most once per [`IDLE_RECHECK_INTERVAL`] starting at `next_check`.
    Listening { next_check: crate::time::Instant },
}

impl IdleProbe {
    #[inline]
    fn deadline(&self) -> Option<crate::time::Instant> {
        match *self {
            Self::Armed { due } => Some(due),
            Self::Inactive | Self::Listening { .. } => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IdleProbeEvent {
    GetObject { now: crate::time::Instant, traversed: bool },
    Turn { now: crate::time::Instant },
    Deactivated,
    StillActive { now: crate::time::Instant },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IdleProbeEffect {
    ProbeNow,
}

fn step_idle_probe(state: &mut IdleProbe, event: IdleProbeEvent) -> Effects<IdleProbeEffect> {
    match event {
        IdleProbeEvent::GetObject { now, traversed } => {
            let grace = if traversed { IDLE_DEACTIVATE_GRACE } else { PROBE_DEACTIVATE_GRACE };
            *state = IdleProbe::Armed { due: now + grace };
            Effects::none()
        }
        IdleProbeEvent::Deactivated => {
            *state = IdleProbe::Inactive;
            Effects::none()
        }
        IdleProbeEvent::StillActive { now } => {
            *state = IdleProbe::Listening { next_check: now + IDLE_RECHECK_INTERVAL };
            Effects::none()
        }
        IdleProbeEvent::Turn { now } => match *state {
            IdleProbe::Inactive => Effects::none(),
            IdleProbe::Armed { due } if now >= due => Effects::one(IdleProbeEffect::ProbeNow),
            IdleProbe::Listening { next_check } if now >= next_check => {
                Effects::one(IdleProbeEffect::ProbeNow)
            }
            IdleProbe::Armed { .. } | IdleProbe::Listening { .. } => Effects::none(),
        },
    }
}

/// A live reading of Win32's foreground window and owner-thread keyboard focus for one window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NativeFocus {
    /// `GetForegroundWindow() == hwnd`.
    foreground: bool,
    /// `GetFocus() == hwnd`.
    thread_focus: bool,
}

impl NativeFocus {
    const fn from_handles(hwnd: isize, foreground: isize, focus: isize) -> Self {
        Self {
            foreground: hwnd != 0 && foreground == hwnd,
            thread_focus: hwnd != 0 && focus == hwnd,
        }
    }

    const fn is_focused(self) -> bool {
        self.foreground && self.thread_focus
    }
}

/// Whether UI Automation sees this window as holding keyboard focus.
///
/// On Windows, keyboard focus belongs to a window only when it is both the desktop's foreground
/// window (`GetForegroundWindow`) and its owner thread's keyboard-focus window (`GetFocus`). A
/// window opened behind another process can retain thread focus without owning the foreground,
/// and later gain the foreground through `WM_ACTIVATEAPP` without another `WM_SETFOCUS`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HostFocus {
    Unfocused,
    Focused,
}

impl HostFocus {
    const fn from_native(native: NativeFocus) -> Self {
        if native.is_focused() { Self::Focused } else { Self::Unfocused }
    }

    const fn is_focused(self) -> bool {
        matches!(self, Self::Focused)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FocusEvent {
    /// `WM_SETFOCUS`: this window gained keyboard focus on its owner thread's input queue.
    SetFocus(NativeFocus),
    /// `WM_KILLFOCUS`: this window is losing keyboard focus.
    KillFocus,
    /// `WM_ACTIVATEAPP` (`wparam != 0`): this process is gaining foreground activation.
    ActivateApp(NativeFocus),
    /// `WM_ACTIVATEAPP` (`wparam == 0`): another process is taking foreground activation.
    DeactivateApp,
    /// `WM_ACTIVATE` (`WA_ACTIVE` / `WA_CLICKACTIVE`, not minimized): this window is activating.
    Activate(NativeFocus),
    /// `WM_ACTIVATE` (`WA_INACTIVE` or minimized): this window is deactivating.
    Deactivate,
    /// Reconcile against live Win32 state (before a tree update, or after a nested message could
    /// not borrow the adapter).
    Reconcile(NativeFocus),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FocusEffect {
    /// Tell `accesskit_windows::Adapter` the window's new host-focus state and raise any queued
    /// UIA focus-changed events after releasing the adapter borrow.
    UpdateAdapter(bool),
}

fn step(state: &mut HostFocus, event: FocusEvent) -> Effects<FocusEffect> {
    let next = match event {
        FocusEvent::KillFocus | FocusEvent::DeactivateApp | FocusEvent::Deactivate => HostFocus::Unfocused,
        FocusEvent::SetFocus(native)
        | FocusEvent::ActivateApp(native)
        | FocusEvent::Activate(native)
        | FocusEvent::Reconcile(native) => HostFocus::from_native(native),
    };
    if *state == next { return Effects::none(); }
    *state = next;
    Effects::one(FocusEffect::UpdateAdapter(next.is_focused()))
}

fn focus_event_for_message(message: u32, wparam: usize, sample: impl FnOnce() -> NativeFocus) -> Option<FocusEvent> {
    match message {
        WM_SETFOCUS => Some(FocusEvent::SetFocus(sample())),
        WM_KILLFOCUS => Some(FocusEvent::KillFocus),
        WM_ACTIVATEAPP => Some(if wparam != 0 { FocusEvent::ActivateApp(sample()) } else { FocusEvent::DeactivateApp }),
        WM_ACTIVATE => {
            let active = (wparam & 0xFFFF) as u32 != WA_INACTIVE && ((wparam >> 16) & 0xFFFF) == 0;
            Some(if active { FocusEvent::Activate(sample()) } else { FocusEvent::Deactivate })
        }
        _ => None,
    }
}

fn sample_focus(hwnd: isize) -> NativeFocus {
    // SAFETY: reads foreground and thread-local focus handles; `hwnd` belongs to this thread.
    unsafe { NativeFocus::from_handles(hwnd, GetForegroundWindow() as isize, GetFocus() as isize) }
}

fn raise_events(events: accesskit_windows::QueuedEvents) {
    events.raise();
}

struct State {
    adapter: accesskit_windows::Adapter,
    activation: rune_a11y::ak_compat::CompatActivation<Activation>,
    focus: HostFocus,
    idle_probe: IdleProbe,
}

struct SharedState {
    state: RefCell<State>,
    /// A focus or activation message arrived while `state` was already borrowed; reconcile once
    /// the borrow ends.
    reconcile_pending: Cell<bool>,
}

impl SharedState {
    fn new(hwnd: isize, native: NativeFocus, activation: Activation, actions: Actions) -> Self {
        let focus = HostFocus::from_native(native);
        let scroll_shared = std::sync::Arc::clone(&actions.0);
        let batch_shared = std::sync::Arc::clone(&actions.0);
        let adapter = accesskit_windows::Adapter::new(
            HWND(hwnd as *mut _),
            focus.is_focused(),
            rune_a11y::ak_compat::CompatActions(actions),
        )
            .with_scroll_offset_handler(move |offset| {
                scroll_shared.push(|i| {
                    i.push_partial_scroll_offset(
                        rune_a11y::ak_compat::from_ak_tree_id(offset.target_tree),
                        rune_a11y::ak_compat::from_ak_node_id(offset.target_node),
                        offset.x,
                        offset.y,
                    );
                });
            })
            .with_action_batch_handler(move |requests| {
                batch_shared.push(|i| {
                    for request in requests {
                        i.push_action(rune_a11y::ak_compat::from_ak_action_request(request));
                    }
                });
            });
        Self {
            state: RefCell::new(State {
                adapter,
                activation: rune_a11y::ak_compat::CompatActivation(activation),
                focus,
                idle_probe: IdleProbe::Inactive,
            }),
            reconcile_pending: Cell::new(false),
        }
    }
}

fn step_adapter_focus(state: &mut State, event: FocusEvent) -> Option<accesskit_windows::QueuedEvents> {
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
    raise: &mut impl FnMut(accesskit_windows::QueuedEvents),
) {
    let events = match shared.state.try_borrow_mut() {
        Ok(mut s) => step_adapter_focus(&mut s, event),
        Err(_) => {
            shared.reconcile_pending.set(true);
            return;
        }
    };
    if let Some(events) = events { raise(events); }
    flush_pending_focus(shared, hwnd, sample, raise);
}

fn flush_pending_focus(
    shared: &SharedState,
    hwnd: isize,
    sample: &impl Fn(isize) -> NativeFocus,
    raise: &mut impl FnMut(accesskit_windows::QueuedEvents),
) {
    while shared.reconcile_pending.replace(false) {
        let native = sample(hwnd);
        let events = match shared.state.try_borrow_mut() {
            Ok(mut s) => step_adapter_focus(&mut s, FocusEvent::Reconcile(native)),
            Err(_) => {
                shared.reconcile_pending.set(true);
                return;
            }
        };
        if let Some(events) = events { raise(events); }
    }
}

fn handle_focus_message(
    shared: &SharedState,
    hwnd: isize,
    message: u32,
    wparam: usize,
    sample: &impl Fn(isize) -> NativeFocus,
    raise: &mut impl FnMut(accesskit_windows::QueuedEvents),
) {
    let Some(event) = focus_event_for_message(message, wparam, || sample(hwnd)) else { return };
    apply_focus_event(shared, hwnd, event, sample, raise);
}

fn update_with(
    shared: &SharedState,
    hwnd: isize,
    update: rune_a11y::TreeUpdate,
    sample: &impl Fn(isize) -> NativeFocus,
    raise: &mut impl FnMut(accesskit_windows::QueuedEvents),
) {
    // Reconcile host focus against live Win32 state before delivering the tree update so a
    // missed or nested focus message cannot leave AccessKit's host-focus flag stale.
    shared.reconcile_pending.set(false);
    apply_focus_event(shared, hwnd, FocusEvent::Reconcile(sample(hwnd)), sample, raise);
    // Raised after the borrow ends: raising may bring a nested WM_GETOBJECT or focus message.
    // Refuse to feed an incremental delta (`tree: None`) to a fresh `Placeholder` (for example,
    // after a re-entrant `WM_GETOBJECT` during idle disconnect before `Asked::Reactivate` runs).
    let events = shared.state.try_borrow_mut().ok().and_then(|mut s| {
        if update.tree.is_none() && s.adapter.is_placeholder() {
            return None;
        }
        s.adapter.update_if_active(|| rune_a11y::ak_compat::to_ak_tree_update(update))
    });
    if let Some(events) = events { raise(events); }
    flush_pending_focus(shared, hwnd, sample, raise);
}

fn try_deactivate_idle_with<F, D>(
    shared: &SharedState,
    hwnd: isize,
    now: crate::time::Instant,
    probe: F,
    sample: &impl Fn(isize) -> NativeFocus,
    mut raise: impl FnMut(accesskit_windows::QueuedEvents),
) -> bool
where
    F: FnOnce(&mut accesskit_windows::Adapter) -> Option<D>,
    D: FnOnce(),
{
    let deactivated = match shared.state.try_borrow_mut() {
        Ok(mut s) => {
            let mut should_probe = false;
            for IdleProbeEffect::ProbeNow in step_idle_probe(&mut s.idle_probe, IdleProbeEvent::Turn { now }) {
                should_probe = true;
            }
            if !should_probe {
                return false;
            }
            if !s.adapter.is_active() {
                let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::Deactivated);
                return false;
            }
            match probe(&mut s.adapter) {
                Some(disconnect) => {
                    let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::Deactivated);
                    Some((s.activation.0.0.clone(), disconnect))
                }
                None => {
                    let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::StillActive { now });
                    None
                }
            }
        }
        Err(_) => return false,
    };
    let Some((inbox, disconnect)) = deactivated else {
        return false;
    };
    // Push `Inbox::deactivate` before disconnecting UIA providers so a re-entrant `WM_GETOBJECT`
    // arriving during `UiaDisconnectProvider` upgrades `Deactivate -> Reactivate` cleanly.
    inbox.push(Inbox::deactivate);
    // All `RefCell` and `Context` locks are released before calling `UiaDisconnectProvider`.
    disconnect();
    flush_pending_focus(shared, hwnd, sample, &mut raise);
    true
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RootWinEventState {
    pending_reorder: bool,
    pending_moved: bool,
    last_reorder: Option<crate::time::Instant>,
    last_moved: Option<crate::time::Instant>,
    /// Wake deadline for a root WinEvent debounced at rest (never set during active motion).
    flush_due: Option<crate::time::Instant>,
}

fn notify_events(
    changes: super::tree::Changes,
    motion: bool,
    now: crate::time::Instant,
    state: &Cell<RootWinEventState>,
    mut emit: impl FnMut(u32),
) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_REORDER,
    };
    let mut s = state.get();
    s.pending_reorder |= changes.structure;
    s.pending_moved |= changes.moved;
    if motion {
        s.flush_due = None;
        state.set(s);
        return;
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
                emit(EVENT_OBJECT_REORDER);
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
                emit(EVENT_OBJECT_LOCATIONCHANGE);
            }
        }
    }
    s.flush_due = next_due;
    state.set(s);
}

pub(super) struct Adapter {
    hwnd: isize,
    shared: Rc<SharedState>,
    win_events: Cell<RootWinEventState>,
}

fn handle_wm_getobject_with<F: FnOnce() -> bool>(
    shared: &SharedState,
    wparam: usize,
    lparam: isize,
    is_iconic: F,
    now: crate::time::Instant,
) -> Option<impl Into<LRESULT> + use<F>> {
    shared.state.try_borrow_mut().ok().and_then(|mut s| {
        let s = &mut *s;
        if !s.adapter.is_active() && is_iconic() {
            return None;
        }
        let res = s.adapter.handle_wm_getobject(WPARAM(wparam), LPARAM(lparam), &mut s.activation);
        if res.is_some() {
            let traversed = s.adapter.has_tree_traversed();
            let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::GetObject { now, traversed });
        }
        res
    })
}

unsafe extern "system" fn subclass(hwnd: windows_sys::Win32::Foundation::HWND, message: u32, wparam: usize, lparam: isize, _: usize, data: usize) -> isize {
    let ptr = data as *const SharedState;
    if message == WM_NCDESTROY {
        // SAFETY: removes this subclass; if it was still installed, reclaims the ref `new` gave it.
        unsafe {
            if RemoveWindowSubclass(hwnd, Some(subclass), SUBCLASS_ID) != 0 {
                drop(Rc::from_raw(ptr));
            }
            return DefSubclassProc(hwnd, message, wparam, lparam);
        }
    }
    // Hold a strong ref across UIA callbacks and `DefSubclassProc` so dropping `Adapter`
    // re-entrantly cannot free `SharedState` while this frame is still on the stack.
    // SAFETY: `ptr` is the live `Rc<SharedState>` owned by the subclass until removal.
    let shared: Rc<SharedState> = unsafe {
        Rc::increment_strong_count(ptr);
        Rc::from_raw(ptr)
    };
    match message {
        WM_GETOBJECT => {
            flush_pending_focus(&shared, hwnd as isize, &sample_focus, &mut raise_events);
            // The answer calls into UIA (`UiaReturnRawElementProvider`), which may send a nested
            // `WM_GETOBJECT` or focus message: drop the `RefCell` borrow before converting it.
            // Ignore `WM_GETOBJECT` probes while the window is minimized and inactive so taskbar /
            // shell probes cannot wake `Placeholder` or build an `A11yTree`.
            let result = handle_wm_getobject_with(
                &shared,
                wparam,
                lparam,
                move || {
                    // SAFETY: `IsIconic` is a read-only Win32 query on this thread's live `HWND`.
                    unsafe { IsIconic(hwnd) != 0 }
                },
                crate::time::now(),
            );
            flush_pending_focus(&shared, hwnd as isize, &sample_focus, &mut raise_events);
            if let Some(result) = result {
                let result: LRESULT = result.into();
                flush_pending_focus(&shared, hwnd as isize, &sample_focus, &mut raise_events);
                return result.0;
            }
        }
        // Reduced motion, a contrast theme or the system colours changed: the runtime reads them
        // again, without waiting for the window's next activation.
        WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED => {
            if let Ok(s) = shared.state.try_borrow() { s.activation.0.0.push(|i| i.settings = true); }
        }
        WM_SETFOCUS | WM_KILLFOCUS | WM_ACTIVATEAPP | WM_ACTIVATE => {
            handle_focus_message(&shared, hwnd as isize, message, wparam, &sample_focus, &mut raise_events);
        }
        _ => {}
    }
    // SAFETY: forwarding the message this subclass received.
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

impl Adapter {
    pub(super) fn new(window: &winit::window::Window, activation: Activation, actions: Actions) -> Option<Self> {
        let RawWindowHandle::Win32(h) = window.window_handle().ok()?.as_raw() else { return None };
        let hwnd = h.hwnd.get();
        let shared = Rc::new(SharedState::new(hwnd, sample_focus(hwnd), activation, actions));
        let data = Rc::into_raw(shared.clone());
        // SAFETY: `data` is reclaimed exactly once, either by `Drop` or by `WM_NCDESTROY`,
        // whichever succeeds in removing the subclass.
        let ok = unsafe { SetWindowSubclass(hwnd as _, Some(subclass), SUBCLASS_ID, data as usize) };
        if ok == 0 {
            // SAFETY: `SetWindowSubclass` failed so the subclass never took ownership of `data`;
            // reclaim the `Rc` ref created by `Rc::into_raw` above.
            unsafe { drop(Rc::from_raw(data)); }
            return None;
        }
        Some(Adapter { hwnd, shared, win_events: Cell::new(RootWinEventState::default()) })
    }

    /// Announces what UIA events from AccessKit don't: children added, removed or reordered
    /// (`EVENT_OBJECT_REORDER`) and boxes moved by a scroll/animation
    /// (`EVENT_OBJECT_LOCATIONCHANGE`), on the window's client object, as Win32 controls do.
    /// While `motion` is true, both structure and location changes latch and flush once on settle;
    /// at rest, root `OBJID_CLIENT` broadcasts are debounced to [`ROOT_WINEVENT_INTERVAL`] while
    /// AccessKit's targeted UIA focus/property events continue immediately.
    pub(super) fn notify(&self, changes: super::tree::Changes, motion: bool, now: crate::time::Instant) {
        use windows_sys::Win32::UI::Accessibility::NotifyWinEvent;
        use windows_sys::Win32::UI::WindowsAndMessaging::{CHILDID_SELF, OBJID_CLIENT};
        notify_events(changes, motion, now, &self.win_events, |event| {
            // SAFETY: plain notifications about a live window this thread owns.
            unsafe {
                NotifyWinEvent(event, self.hwnd as _, OBJID_CLIENT, CHILDID_SELF as i32);
            }
        });
    }

    pub(super) fn flush_pending_events(&self, now: crate::time::Instant) {
        let s = self.win_events.get();
        if !s.pending_reorder && !s.pending_moved {
            return;
        }
        self.notify(super::tree::Changes::default(), false, now);
    }

    /// Clears any rest-debounce timer while motion is active without dropping latched
    /// `pending_reorder` / `pending_moved` flags, so `Host::wake_deadline` never spins on an
    /// overdue root WinEvent deadline mid-motion.
    pub(super) fn defer_pending_events_for_motion(&self) {
        let mut s = self.win_events.get();
        if s.flush_due.is_some() {
            s.flush_due = None;
            self.win_events.set(s);
        }
    }

    pub(super) fn pending_win_event_deadline(&self) -> Option<crate::time::Instant> {
        self.win_events.get().flush_due
    }

    pub(super) fn clear_pending_events(&self) {
        self.win_events.set(RootWinEventState::default());
    }

    pub(super) fn update(&mut self, update: rune_a11y::TreeUpdate) {
        update_with(&self.shared, self.hwnd, update, &sample_focus, &mut raise_events);
    }

    pub(super) fn idle_deadline(&self) -> Option<crate::time::Instant> {
        self.shared.state.try_borrow().ok().and_then(|s| s.idle_probe.deadline())
    }

    pub(super) fn try_deactivate_idle(&mut self, now: crate::time::Instant) -> bool {
        try_deactivate_idle_with(
            &self.shared,
            self.hwnd,
            now,
            |adapter| adapter.try_deactivate_idle(IDLE_DEACTIVATE_GRACE),
            &sample_focus,
            raise_events,
        )
    }
}

impl Drop for Adapter {
    fn drop(&mut self) {
        // SAFETY: removes the callback installed in `new`; if it was still installed (not already
        // removed by `WM_NCDESTROY`), reclaims the `Rc` ref owned by the subclass.
        unsafe {
            if RemoveWindowSubclass(self.hwnd as _, Some(subclass), SUBCLASS_ID) != 0 {
                drop(Rc::from_raw(Rc::as_ptr(&self.shared)));
            }
        }
    }
}

#[cfg(test)]
#[path = "windows_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "windows_pacing_tests.rs"]
mod pacing_tests;
