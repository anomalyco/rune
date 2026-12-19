//! UI Automation for a window: `rune-a11y`'s adapter answers `WM_GETOBJECT`, focus, and theme
//! messages via `RuneWndProc`'s ordered `Win32A11yHook` slot (after `Win32NativeViewHook` and
//! ahead of `Win32ChromeHook`), with zero per-window Win32 subclasses.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use rune_a11y::windows::{HWND, LRESULT};
use rune_win32::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use rune_win32::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, IsIconic, WA_INACTIVE, WM_ACTIVATE, WM_ACTIVATEAPP, WM_GETOBJECT,
    WM_KILLFOCUS, WM_SETFOCUS, WM_SETTINGCHANGE, WM_SYSCOLORCHANGE, WM_THEMECHANGED,
};
use winit::platform::windows::{
    Win32A11yHook, Win32HookOutcome, WindowExtWindows, set_hwnd_a11y_hook,
};

use crate::machine::Effects;

use crate::a11y::{Actions, Activation, Inbox, Shared};
/// Query-silence duration before a traversed Windows UIA adapter without an active OS screen
/// reader (`SPI_GETSCREENREADER == FALSE`) enters [`IdleProbe::Dormant`].
#[doc(hidden)] pub const DORMANT_QUERY_SILENCE: Duration = rune_a11y::windows::Adapter::DORMANT_QUERY_SILENCE;
/// Grace period after activation / most recent `WM_GETOBJECT` before checking whether a traversed
/// UIA client left no live listeners or COM references.
#[doc(hidden)] pub const IDLE_DEACTIVATE_GRACE: Duration = Duration::from_secs(10);
/// Shortened grace period for bare root-only `WM_GETOBJECT` probes (Windows Shell, Taskbar, Snap
/// Assist, PowerToys) that never traversed children, hit-tested, inspected non-root nodes, or
/// invoked actions/patterns.
#[doc(hidden)] pub const PROBE_DEACTIVATE_GRACE: Duration = Duration::from_secs(2);
/// Minimum spacing between lazy active-turn checks after the initial one-shot wake saw a live UIA
/// client or external COM reference, so `UiaClientsAreListening` never runs per frame and an idle
/// window with a real screen reader arms zero background timer wakes.
#[doc(hidden)] pub const IDLE_RECHECK_INTERVAL: Duration = Duration::from_secs(30);
/// Minimum spacing between root `OBJID_CLIENT` WinEvent broadcasts (`EVENT_OBJECT_REORDER` /
/// `EVENT_OBJECT_LOCATIONCHANGE`) at rest while AccessKit's own targeted UIA events continue
/// immediately.
#[doc(hidden)] pub const ROOT_WINEVENT_INTERVAL: Duration = Duration::from_millis(250);

/// Mode of the Windows UIA idle-deactivation probe.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum IdleProbe {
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
    /// Adapter entered query-silence dormancy while keeping cached COM providers valid. No
    /// background timer stays armed (`deadline() == None`); an external COM query, `WM_GETOBJECT`,
    /// or `WM_SETTINGCHANGE` with `SPI_GETSCREENREADER == TRUE` wakes it.
    Dormant,
}

impl IdleProbe {
    #[inline]
    #[doc(hidden)] pub fn deadline(&self) -> Option<crate::time::Instant> {
        match *self {
            Self::Armed { due } => Some(due),
            Self::Inactive | Self::Listening { .. } | Self::Dormant => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum IdleProbeEvent {
    GetObject { now: crate::time::Instant, traversed: bool },
    Turn { now: crate::time::Instant },
    Deactivated,
    StillActive { now: crate::time::Instant },
    RenewDormancy { now: crate::time::Instant, remaining: Duration },
    EnteredDormant,
    WokeFromDormant { now: crate::time::Instant },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum IdleProbeEffect {
    ProbeNow,
}

#[doc(hidden)] pub fn step_idle_probe(state: &mut IdleProbe, event: IdleProbeEvent) -> Effects<IdleProbeEffect> {
    match event {
        IdleProbeEvent::GetObject { now, traversed } => {
            let grace = if traversed { IDLE_DEACTIVATE_GRACE } else { PROBE_DEACTIVATE_GRACE };
            *state = IdleProbe::Armed { due: now + grace };
            Effects::none()
        }
        IdleProbeEvent::Deactivated => { *state = IdleProbe::Inactive; Effects::none() }
        IdleProbeEvent::StillActive { now } => {
            *state = IdleProbe::Listening { next_check: now + IDLE_RECHECK_INTERVAL };
            Effects::none()
        }
        IdleProbeEvent::RenewDormancy { now, remaining } => {
            *state = IdleProbe::Armed { due: now + remaining };
            Effects::none()
        }
        IdleProbeEvent::EnteredDormant => { *state = IdleProbe::Dormant; Effects::none() }
        IdleProbeEvent::WokeFromDormant { now } => {
            *state = IdleProbe::Armed { due: now + DORMANT_QUERY_SILENCE };
            Effects::none()
        }
        IdleProbeEvent::Turn { now } => match *state {
            IdleProbe::Inactive | IdleProbe::Dormant => Effects::none(),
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
#[doc(hidden)] pub struct NativeFocus {
    /// `GetForegroundWindow() == hwnd`.
    #[doc(hidden)] pub foreground: bool,
    /// `GetFocus() == hwnd`.
    #[doc(hidden)] pub thread_focus: bool,
}

impl NativeFocus {
    #[doc(hidden)] pub const fn from_handles(hwnd: isize, foreground: isize, focus: isize) -> Self {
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
#[doc(hidden)] pub enum HostFocus {
    Unfocused,
    Focused,
}

impl HostFocus {
    #[doc(hidden)] pub const fn from_native(native: NativeFocus) -> Self {
        if native.is_focused() { Self::Focused } else { Self::Unfocused }
    }

    const fn is_focused(self) -> bool {
        matches!(self, Self::Focused)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum FocusEvent {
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
#[doc(hidden)] pub enum FocusEffect {
    /// Tell `rune_a11y::windows::Adapter` the window's new host-focus state and raise any queued
    /// UIA focus-changed events after releasing the adapter borrow.
    UpdateAdapter(bool),
}

#[doc(hidden)] pub fn step(state: &mut HostFocus, event: FocusEvent) -> Effects<FocusEffect> {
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

#[doc(hidden)] pub fn focus_event_for_message(message: u32, wparam: usize, sample: impl FnOnce() -> NativeFocus) -> Option<FocusEvent> {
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

fn raise_events(events: rune_a11y::windows::QueuedEvents) {
    events.raise();
}

#[doc(hidden)] pub struct State {
    #[doc(hidden)] pub adapter: rune_a11y::windows::Adapter,
    #[doc(hidden)] pub activation: Activation,
    #[doc(hidden)] pub focus: HostFocus,
    #[doc(hidden)] pub idle_probe: IdleProbe,
}

#[doc(hidden)] pub struct SharedState {
    #[doc(hidden)] pub state: RefCell<State>,
    #[doc(hidden)] pub inbox: Arc<Shared>,
    /// A focus or activation message arrived while `state` was already borrowed; reconcile once
    /// the borrow ends.
    #[doc(hidden)] pub reconcile_pending: Cell<bool>,
    #[doc(hidden)] pub screen_reader_recheck: Cell<bool>,
    #[doc(hidden)] pub destroyed: Cell<bool>,
}

impl SharedState {
    #[doc(hidden)] pub fn new(hwnd: isize, native: NativeFocus, activation: Activation, actions: Actions) -> Self {
        let focus = HostFocus::from_native(native);
        let inbox = Arc::clone(&activation.0);
        let (scroll_shared, batch_shared, wake_shared) = (Arc::clone(&actions.0), Arc::clone(&actions.0), Arc::clone(&actions.0));
        let adapter = rune_a11y::windows::Adapter::new(hwnd as HWND, focus.is_focused(), actions)
            .with_scroll_offset_handler(move |offset| {
                scroll_shared.push(|i| {
                    i.push_partial_scroll_offset(offset.target_tree, offset.target_node, offset.x, offset.y);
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
            state: RefCell::new(State { adapter, activation, focus, idle_probe: IdleProbe::Inactive }),
            inbox,
            reconcile_pending: Cell::new(false),
            screen_reader_recheck: Cell::new(false),
            destroyed: Cell::new(false),
        }
    }
}

fn step_adapter_focus(state: &mut State, event: FocusEvent) -> Option<rune_a11y::windows::QueuedEvents> {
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
    raise: &mut impl FnMut(rune_a11y::windows::QueuedEvents),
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

#[doc(hidden)] pub fn flush_pending_focus(
    shared: &SharedState,
    hwnd: isize,
    sample: &impl Fn(isize) -> NativeFocus,
    raise: &mut impl FnMut(rune_a11y::windows::QueuedEvents),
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

#[doc(hidden)] pub fn handle_focus_message(
    shared: &SharedState,
    hwnd: isize,
    message: u32,
    wparam: usize,
    sample: &impl Fn(isize) -> NativeFocus,
    raise: &mut impl FnMut(rune_a11y::windows::QueuedEvents),
) {
    let Some(event) = focus_event_for_message(message, wparam, || sample(hwnd)) else { return };
    apply_focus_event(shared, hwnd, event, sample, raise);
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn update_with(
    shared: &SharedState,
    hwnd: isize,
    update: rune_a11y::TreeUpdate,
    sample: &impl Fn(isize) -> NativeFocus,
    raise: &mut impl FnMut(rune_a11y::windows::QueuedEvents),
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
        s.adapter.update_if_active(|| update)
    });
    if let Some(events) = events { raise(events); }
    flush_pending_focus(shared, hwnd, sample, raise);
}

#[doc(hidden)] pub fn try_deactivate_idle_with<F, D>(
    shared: &SharedState,
    hwnd: isize,
    now: crate::time::Instant,
    probe: F,
    sample: &impl Fn(isize) -> NativeFocus,
    raise: impl FnMut(rune_a11y::windows::QueuedEvents),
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
    mut raise: impl FnMut(rune_a11y::windows::QueuedEvents),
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
    let outcome = match shared.state.try_borrow_mut() {
        Ok(mut s) if s.idle_probe == IdleProbe::Dormant => {
            if !s.adapter.is_active() {
                let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::Deactivated);
                Outcome::None
            } else if !s.adapter.is_dormant() {
                let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::WokeFromDormant { now });
                Outcome::None
            } else if shared.screen_reader_recheck.replace(false)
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
            for IdleProbeEffect::ProbeNow in step_idle_probe(&mut s.idle_probe, IdleProbeEvent::Turn { now }) {
                should_probe = true;
            }
            if !should_probe { return false; }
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
                match s.adapter.try_enter_dormant_at(now, sr_active, DORMANT_QUERY_SILENCE, |latch| {
                    inbox.enqueue(|i| if latch() { i.deactivate(); });
                }) {
                    Ok(true) => {
                        let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::EnteredDormant);
                        Outcome::Sleep(inbox)
                    }
                    Ok(false) => {
                        let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::StillActive { now });
                        Outcome::None
                    }
                    Err(remaining) => {
                        let remaining = remaining.min(IDLE_DEACTIVATE_GRACE);
                        let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::RenewDormancy { now, remaining });
                        Outcome::None
                    }
                }
            }
        }
        Err(_) => return false,
    };
    match outcome {
        Outcome::None => false,
        Outcome::Wake(inbox) => { inbox.wake(); false }
        Outcome::Sleep(inbox) => { inbox.wake(); true }
        Outcome::Disconnect(inbox, disconnect) => {
            // Push `Inbox::deactivate` before disconnecting UIA providers so a re-entrant `WM_GETOBJECT`
            // arriving during `UiaDisconnectProvider` upgrades `Deactivate -> Reactivate` cleanly.
            inbox.push(Inbox::deactivate);
            // All `RefCell` and `Context` locks are released before calling `UiaDisconnectProvider`.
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

#[doc(hidden)] pub fn notify_events(
    changes: crate::a11y::tree::Changes,
    motion: bool,
    now: crate::time::Instant,
    state: &Cell<RootWinEventState>,
    mut emit: impl FnMut(u32),
) {
    use rune_win32::Win32::UI::WindowsAndMessaging::{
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

#[doc(hidden)] pub struct Adapter {
    #[doc(hidden)] pub hwnd: isize,
    #[doc(hidden)] pub shared: Rc<SharedState>,
    #[doc(hidden)] pub win_events: Cell<RootWinEventState>,
}

#[doc(hidden)] pub fn handle_wm_getobject_with<F: FnOnce() -> bool>(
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
    })
}

#[doc(hidden)] pub fn handle_settings_change_with(
    shared: &SharedState,
    message: u32,
    now: crate::time::Instant,
    screen_reader: impl FnOnce() -> bool,
) -> bool {
    let mut wake_dormant = false;
    let inbox = match shared.state.try_borrow_mut() {
        Ok(mut s) => {
            if message == WM_SETTINGCHANGE {
                shared.screen_reader_recheck.set(false);
                wake_dormant = s.adapter.is_dormant() && screen_reader() && s.adapter.wake_from_dormant();
                if wake_dormant {
                    let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::StillActive { now });
                }
            }
            let inbox = s.activation.0.clone();
            inbox.enqueue(|i| { i.settings = true; if wake_dormant { i.activate(); } });
            Some(inbox)
        }
        Err(_) => {
            if message == WM_SETTINGCHANGE {
                shared.screen_reader_recheck.set(true);
                Some(Arc::clone(&shared.inbox))
            } else {
                None
            }
        }
    };
    if let Some(inbox) = inbox { inbox.wake(); }
    wake_dormant
}

struct A11yHook(Rc<SharedState>);

impl Win32A11yHook for A11yHook {
    fn on_message(&self, hwnd: isize, message: u32, wparam: usize, lparam: isize) -> Win32HookOutcome {
        let shared = &self.0;
        match message {
            WM_GETOBJECT => {
                flush_pending_focus(shared, hwnd, &sample_focus, &mut raise_events);
                let result = handle_wm_getobject_with(
                    shared,
                    wparam,
                    lparam,
                    move || {
                        // SAFETY: `IsIconic` is a read-only Win32 query on this thread's live `HWND`.
                        unsafe { IsIconic(hwnd as rune_win32::Win32::Foundation::HWND) != 0 }
                    },
                    crate::time::now(),
                );
                flush_pending_focus(shared, hwnd, &sample_focus, &mut raise_events);
                if let Some(result) = result {
                    let result: LRESULT = result.into();
                    flush_pending_focus(shared, hwnd, &sample_focus, &mut raise_events);
                    return Win32HookOutcome::Handled(result);
                }
            }
            WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED => {
                let _ = handle_settings_change_with(shared, message, crate::time::now(), super::system_screen_reader_active);
            }
            WM_SETFOCUS | WM_KILLFOCUS | WM_ACTIVATEAPP | WM_ACTIVATE => {
                handle_focus_message(shared, hwnd, message, wparam, &sample_focus, &mut raise_events);
            }
            _ => {}
        }
        Win32HookOutcome::Pass
    }

    fn on_ncdestroy(&self, _hwnd: isize) {
        self.0.destroyed.set(true);
    }
}

impl Adapter {
    #[doc(hidden)] pub fn new(window: &winit::window::Window, activation: Activation, actions: Actions) -> Option<Self> {
        let hwnd = window.win32_hwnd()?;
        let shared = Rc::new(SharedState::new(hwnd, sample_focus(hwnd), activation, actions));
        let hook: Rc<dyn Win32A11yHook> = Rc::new(A11yHook(Rc::clone(&shared)));
        if !window.set_win32_a11y_hook(Some(hook)) {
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
    #[doc(hidden)] pub fn notify(&self, changes: crate::a11y::tree::Changes, motion: bool, now: crate::time::Instant) {
        use rune_win32::Win32::UI::Accessibility::NotifyWinEvent;
        use rune_win32::Win32::UI::WindowsAndMessaging::{CHILDID_SELF, OBJID_CLIENT};
        notify_events(changes, motion, now, &self.win_events, |event| {
            rune_a11y::windows::Adapter::with_uia_raise_guard(|| {
                // SAFETY: plain notifications about a live window this thread owns.
                unsafe { NotifyWinEvent(event, self.hwnd as _, OBJID_CLIENT, CHILDID_SELF as i32); }
            });
        });
    }

    #[doc(hidden)] pub fn flush_pending_events(&self, now: crate::time::Instant) {
        let s = self.win_events.get();
        if !s.pending_reorder && !s.pending_moved {
            return;
        }
        self.notify(crate::a11y::tree::Changes::default(), false, now);
    }

    /// Clears any rest-debounce timer while motion is active without dropping latched
    /// `pending_reorder` / `pending_moved` flags, so `Host::wake_deadline` never spins on an
    /// overdue root WinEvent deadline mid-motion.
    #[doc(hidden)] pub fn defer_pending_events_for_motion(&self) {
        let mut s = self.win_events.get();
        if s.flush_due.is_some() {
            s.flush_due = None;
            self.win_events.set(s);
        }
    }

    #[doc(hidden)] pub fn pending_win_event_deadline(&self) -> Option<crate::time::Instant> {
        self.win_events.get().flush_due
    }

    #[doc(hidden)] pub fn clear_pending_events(&self) {
        self.win_events.set(RootWinEventState::default());
    }

    #[doc(hidden)] pub fn idle_deadline(&self) -> Option<crate::time::Instant> {
        self.shared.state.try_borrow().ok().and_then(|s| s.idle_probe.deadline())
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

impl crate::a11y::tree::TreeCommitTarget for Adapter {
    fn commit_full(
        &mut self,
        shared_tree: &mut rune_a11y::SharedA11yTree,
        apply_reset: &mut dyn FnMut(&mut rune_a11y::A11yTree),
        apply_diff: &mut dyn FnMut(&mut rune_a11y::A11yTree, &mut dyn rune_a11y::BridgeChangeHandler),
    ) {
        self.shared.reconcile_pending.set(false);
        apply_focus_event(
            &self.shared,
            self.hwnd,
            FocusEvent::Reconcile(sample_focus(self.hwnd)),
            &sample_focus,
            &mut raise_events,
        );
        let events = match self.shared.state.try_borrow_mut() {
            Ok(mut s) => s
                .adapter
                .commit_shared_full(shared_tree, apply_reset, apply_diff),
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
        self.shared.reconcile_pending.set(false);
        apply_focus_event(
            &self.shared,
            self.hwnd,
            FocusEvent::Reconcile(sample_focus(self.hwnd)),
            &sample_focus,
            &mut raise_events,
        );
        let events = match self.shared.state.try_borrow_mut() {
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
        if !self.shared.destroyed.get() {
            let _ = set_hwnd_a11y_hook(self.hwnd, None);
        }
    }
}
