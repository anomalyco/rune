//! Dragging a window between displays with different scaling. Windows sends `WM_DPICHANGED`
//! with a rect it worked out for the new scale, and expects the window to take it. winit sizes
//! the window itself, keeps the pointer's place along the title bar, then nudges the window
//! until most of it is on the new display. Mid-drag that nudge moves the window out from
//! under the pointer; the move loop puts it back under the pointer, mostly on the old display,
//! which changes the scale back, and the window grows and shrinks at the boundary instead of
//! crossing it (hex#1355). While the user moves or sizes the window, it takes Windows' rect
//! after winit has handled the message, so winit still learns the new scale. A window with a
//! custom frame (`frame`) lands on Windows' rect in winit's own move, so it needs no second.
//!
//! The move or size loop is also when a resize draws its frame at once (`in_size_move`), when a
//! demand-only `WM_TIMER` (`ModalTickState`) keeps animations, due timers, and DComp priming
//! running while the pointer is held still on a title bar or border, and when opt-in synchronized
//! drag resize (`RUNE_RESIZE_SYNC=1`) suppresses `WM_ERASEBKGND`, returns `WVR_VALIDRECTS` from
//! `WM_NCCALCSIZE`, and presents its copy-model swap chain inside `WM_PAINT`
//! (`BeginPaint`/`EndPaint`).

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use rune_win32::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use rune_win32::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT, UpdateWindow};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    IsWindow, KillTimer, SC_MOVE, SC_SIZE, SWP_NOACTIVATE, SWP_NOZORDER,
    SetTimer, SetWindowPos, WM_DPICHANGED, WM_ENTERSIZEMOVE, WM_ERASEBKGND, WM_EXITSIZEMOVE,
    WM_NCCALCSIZE, WM_PAINT, WM_SYSCOMMAND, WM_TIMER, WVR_VALIDRECTS,
};
use winit::platform::windows::{Win32Next, Win32ResizeModalHook, WindowExtWindows};

const _: () = {
    assert!(crate::window::win32_syscommand_is_size(SC_SIZE as usize));
    assert!(!crate::window::win32_syscommand_is_size(SC_MOVE as usize));
};

use super::nccalcsize::NcCalcSize;
use crate::machine::Effects;
use crate::time::Instant;

/// Timer ID for modal size-move loop ticks (animations, due timers, and DComp priming).
const MODAL_TICK_TIMER: usize = 0x5255_4e54;
/// Requested `WM_TIMER` cadence in milliseconds for continuous animation or DComp priming inside
/// Windows' modal size-move loop.
#[doc(hidden)] pub const MODAL_TICK_INTERVAL_MS: u32 = 8;
/// Maximum single `SetTimer` interval in milliseconds (Windows `USER_TIMER_MAXIMUM`).
#[doc(hidden)] pub const MODAL_TICK_MAX_MS: u32 = 0x7FFF_FFFF;
/// Tolerance when checking whether an already-armed scheduled timer will fire on time without
/// re-arming `SetTimer`.
const SCHEDULED_LATE_TOLERANCE: Duration = Duration::from_millis(2);

/// What frame cadence a window wants while inside Windows' modal size-move loop
/// (`WM_ENTERSIZEMOVE..WM_EXITSIZEMOVE`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum ModalDemand {
    /// Window is idle (no animations, no pending redraw, no due/scheduled timers, not priming).
    /// No `WM_TIMER` is armed.
    #[default]
    Idle,
    /// Window wants continuous frames (active animation, pending redraw, or DComp priming).
    /// Arms `WM_TIMER` at `MODAL_TICK_INTERVAL_MS`.
    Continuous,
    /// Window is resting between frames, with a scheduled wake/loop/timer/backoff deadline at
    /// `Instant` (for example a 60 Hz `Spinner`, 30 Hz shimmer, delayed transition, or caret
    /// blink). Arms `WM_TIMER` for the remaining time until `Instant`.
    At(Instant),
}

/// How `MODAL_TICK_TIMER` is currently armed while inside `WM_ENTERSIZEMOVE..WM_EXITSIZEMOVE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum TimerMode {
    /// Armed at `MODAL_TICK_INTERVAL_MS` for continuous motion or DComp priming.
    Continuous,
    /// Armed for a scheduled `deadline` with `interval_ms`, next expected to fire at `armed_until`.
    Scheduled { deadline: Instant, interval_ms: u32, armed_until: Instant },
}

/// Explicit state machine for one window's modal size-move loop and its demand-only `WM_TIMER`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ModalTickState {
    /// Outside `WM_ENTERSIZEMOVE..WM_EXITSIZEMOVE`. No `WM_TIMER` is armed; remembers the
    /// window's latest `demand` so `WM_ENTERSIZEMOVE` arms immediately without waiting for a
    /// size step or paint.
    Outside { demand: ModalDemand },
    /// Inside `WM_ENTERSIZEMOVE..WM_EXITSIZEMOVE`, currently idle with no `WM_TIMER` armed.
    InLoopIdle,
    /// Inside `WM_ENTERSIZEMOVE..WM_EXITSIZEMOVE` with `MODAL_TICK_TIMER` armed.
    InLoopArmed { mode: TimerMode },
}

impl Default for ModalTickState {
    fn default() -> Self {
        Self::Outside { demand: ModalDemand::Idle }
    }
}

impl ModalTickState {
    /// Whether this window is currently inside `WM_ENTERSIZEMOVE..WM_EXITSIZEMOVE`.
    #[doc(hidden)] pub const fn in_size_move(self) -> bool {
        matches!(self, Self::InLoopIdle | Self::InLoopArmed { .. })
    }
}

/// Input event fed into [`step_modal_tick`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ModalTickEvent {
    /// `WM_ENTERSIZEMOVE` entered the system modal size-move loop at `now`.
    EnterSizeMove { now: Instant },
    /// `WM_EXITSIZEMOVE` left the system modal size-move loop.
    ExitSizeMove,
    /// Host updated the window's redraw demand at `now`.
    SetDemand { demand: ModalDemand, now: Instant },
    /// `WM_TIMER` fired for `MODAL_TICK_TIMER` at `now`.
    TimerTick { now: Instant },
    /// Window is being destroyed (`WM_NCDESTROY`).
    Destroy,
}

/// Side effect requested by [`step_modal_tick`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ModalTickEffect {
    /// `SetTimer(hwnd, MODAL_TICK_TIMER, interval_ms, None)`.
    ArmTimer { interval_ms: u32 },
    /// `KillTimer(hwnd, MODAL_TICK_TIMER)`.
    DisarmTimer,
    /// Schedules an internal paint wake (`RDW_INTERNALPAINT`) so the modal loop delivers
    /// `WM_PAINT` -> `RedrawRequested` without marking the OS update region dirty.
    Invalidate,
}

fn scheduled_interval_ms(deadline: Instant, now: Instant) -> u32 {
    let remaining = deadline.saturating_duration_since(now);
    let millis = remaining.as_millis();
    let rounded = if remaining.subsec_nanos() % 1_000_000 != 0 {
        millis.saturating_add(1)
    } else {
        millis
    };
    rounded.clamp(u128::from(MODAL_TICK_INTERVAL_MS), u128::from(MODAL_TICK_MAX_MS)) as u32
}

fn arm_for_demand(demand: ModalDemand, now: Instant) -> (ModalTickState, Effects<ModalTickEffect>) {
    match demand {
        ModalDemand::Idle => (ModalTickState::InLoopIdle, Effects::none()),
        ModalDemand::Continuous => (
            ModalTickState::InLoopArmed { mode: TimerMode::Continuous },
            Effects::one(ModalTickEffect::ArmTimer { interval_ms: MODAL_TICK_INTERVAL_MS }),
        ),
        ModalDemand::At(deadline) => {
            let interval_ms = scheduled_interval_ms(deadline, now);
            let armed_until = now + Duration::from_millis(u64::from(interval_ms));
            (
                ModalTickState::InLoopArmed {
                    mode: TimerMode::Scheduled { deadline, interval_ms, armed_until },
                },
                Effects::one(ModalTickEffect::ArmTimer { interval_ms }),
            )
        }
    }
}

/// Pure state transition for a window's modal size-move loop timer.
#[doc(hidden)] pub fn step_modal_tick(
    state: &mut ModalTickState,
    event: ModalTickEvent,
) -> Effects<ModalTickEffect> {
    match (*state, event) {
        (ModalTickState::Outside { demand }, ModalTickEvent::EnterSizeMove { now }) => {
            let (next, effects) = arm_for_demand(demand, now);
            *state = next;
            effects
        }
        (
            ModalTickState::InLoopIdle | ModalTickState::InLoopArmed { .. },
            ModalTickEvent::EnterSizeMove { .. },
        ) => Effects::none(),

        (ModalTickState::Outside { .. }, ModalTickEvent::SetDemand { demand, .. }) => {
            *state = ModalTickState::Outside { demand };
            Effects::none()
        }
        (ModalTickState::InLoopIdle, ModalTickEvent::SetDemand { demand, now }) => {
            let (next, effects) = arm_for_demand(demand, now);
            *state = next;
            effects
        }
        (ModalTickState::InLoopArmed { mode }, ModalTickEvent::SetDemand { demand, now }) => {
            match (mode, demand) {
                (_, ModalDemand::Idle) => {
                    *state = ModalTickState::InLoopIdle;
                    Effects::one(ModalTickEffect::DisarmTimer)
                }
                (TimerMode::Continuous, ModalDemand::Continuous) => Effects::none(),
                (TimerMode::Scheduled { .. }, ModalDemand::Continuous) => {
                    *state = ModalTickState::InLoopArmed { mode: TimerMode::Continuous };
                    Effects::one(ModalTickEffect::ArmTimer { interval_ms: MODAL_TICK_INTERVAL_MS })
                }
                (TimerMode::Continuous, ModalDemand::At(deadline)) => {
                    let (next, effects) = arm_for_demand(ModalDemand::At(deadline), now);
                    *state = next;
                    effects
                }
                (
                    TimerMode::Scheduled { interval_ms: old_interval, armed_until, .. },
                    ModalDemand::At(new_deadline),
                ) => {
                    let new_interval = scheduled_interval_ms(new_deadline, now);
                    let target_fire = now + Duration::from_millis(u64::from(new_interval));
                    let on_time = armed_until <= target_fire + SCHEDULED_LATE_TOLERANCE;
                    let not_too_early = armed_until + SCHEDULED_LATE_TOLERANCE >= new_deadline;
                    if on_time && not_too_early {
                        *state = ModalTickState::InLoopArmed {
                            mode: TimerMode::Scheduled {
                                deadline: new_deadline,
                                interval_ms: old_interval,
                                armed_until,
                            },
                        };
                        Effects::none()
                    } else {
                        *state = ModalTickState::InLoopArmed {
                            mode: TimerMode::Scheduled {
                                deadline: new_deadline,
                                interval_ms: new_interval,
                                armed_until: target_fire,
                            },
                        };
                        Effects::one(ModalTickEffect::ArmTimer { interval_ms: new_interval })
                    }
                }
            }
        }

        (ModalTickState::InLoopArmed { mode }, ModalTickEvent::TimerTick { now }) => {
            if let TimerMode::Scheduled { deadline, interval_ms, .. } = mode {
                // Windows `SetTimer` repeats automatically after firing; record when the next
                // repeating tick would arrive so an early fire or changed deadline re-arms cleanly.
                *state = ModalTickState::InLoopArmed {
                    mode: TimerMode::Scheduled {
                        deadline,
                        interval_ms,
                        armed_until: now + Duration::from_millis(u64::from(interval_ms)),
                    },
                };
            }
            Effects::one(ModalTickEffect::Invalidate)
        }
        (
            ModalTickState::Outside { .. } | ModalTickState::InLoopIdle,
            ModalTickEvent::TimerTick { .. },
        ) => Effects::one(ModalTickEffect::DisarmTimer),

        (ModalTickState::Outside { .. }, ModalTickEvent::ExitSizeMove) => Effects::none(),
        (ModalTickState::InLoopIdle, ModalTickEvent::ExitSizeMove) => {
            *state = ModalTickState::Outside { demand: ModalDemand::Idle };
            Effects::none()
        }
        (ModalTickState::InLoopArmed { mode }, ModalTickEvent::ExitSizeMove) => {
            let demand = match mode {
                TimerMode::Continuous => ModalDemand::Continuous,
                TimerMode::Scheduled { deadline, .. } => ModalDemand::At(deadline),
            };
            *state = ModalTickState::Outside { demand };
            Effects::one(ModalTickEffect::DisarmTimer)
        }

        (ModalTickState::InLoopArmed { .. }, ModalTickEvent::Destroy) => {
            *state = ModalTickState::Outside { demand: ModalDemand::Idle };
            Effects::one(ModalTickEffect::DisarmTimer)
        }
        (ModalTickState::Outside { .. } | ModalTickState::InLoopIdle, ModalTickEvent::Destroy) => {
            *state = ModalTickState::Outside { demand: ModalDemand::Idle };
            Effects::none()
        }
    }
}

#[doc(hidden)] pub use crate::window::Win32ResizeSyncSignal as ResizeSyncSignal;

struct ModalEntry {
    hwnd: usize,
    #[doc(hidden)] pub state: ModalTickState,
    pending_resize: bool,
    system_occluded: Cell<bool>,
    pending_occluded: Cell<Option<bool>>,
}

impl ModalEntry {
    fn new(hwnd: usize, state: ModalTickState, pending_resize: bool, system_occluded: bool) -> Self {
        Self { hwnd, state, pending_resize, system_occluded: Cell::new(system_occluded), pending_occluded: Cell::new(system_occluded.then_some(true)) }
    }
}

struct SyncEntry {
    hwnd: usize,
    #[doc(hidden)] pub wake: Rc<dyn Fn()>,
    flags: crate::window::Win32ResizeSyncFlags,
}

struct ScopedPaint {
    hwnd: usize,
    /// Raw pointer to a stack-local `Option<&mut dyn FnMut()>` alive only for the synchronous
    /// `UpdateWindow` call in `run_in_paint`.
    run: *mut dyn FnMut(),
    ran: bool,
}

thread_local! {
    /// Per-HWND modal size-move loop and timer state for every subclassed window on this thread.
    static MODAL: RefCell<Vec<ModalEntry>> = const { RefCell::new(Vec::new()) };
    /// Per-HWND state for windows opted into `RUNE_RESIZE_SYNC`. Empty when opt-in is off.
    static SYNC: RefCell<Vec<SyncEntry>> = const { RefCell::new(Vec::new()) };
    /// Active synchronous `WM_PAINT` callback for `run_in_paint`.
    static PAINT_ACTION: RefCell<Option<ScopedPaint>> = const { RefCell::new(None) };
    /// Coalesced flag set when any tracked HWND latched a `system_occluded` flip.
    static ANY_OCCLUSION_PENDING: Cell<bool> = const { Cell::new(false) };
    /// UI-thread event-loop waker invoked once per batch when `system_occluded` flips.
    static OCCLUSION_WAKER: RefCell<Option<crate::Waker>> = const { RefCell::new(None) };
}

fn step_hwnd_modal(hwnd: HWND, event: ModalTickEvent) -> Effects<ModalTickEffect> {
    let key = hwnd.addr();
    MODAL.with(|list| {
        let mut list = list.borrow_mut();
        if let Some(entry) = list.iter_mut().find(|e| e.hwnd == key) {
            step_modal_tick(&mut entry.state, event)
        } else {
            let mut state = ModalTickState::default();
            let effects = step_modal_tick(&mut state, event);
            if !matches!(event, ModalTickEvent::Destroy) {
                list.push(ModalEntry::new(key, state, false, false));
            }
            effects
        }
    })
}

fn apply_modal_effects(hwnd: HWND, effects: Effects<ModalTickEffect>) {
    for effect in effects {
        // SAFETY: `IsWindow` is a read-only liveness query on a thread-owned HWND.
        if unsafe { IsWindow(hwnd) } == 0 {
            return;
        }
        match effect {
            ModalTickEffect::ArmTimer { interval_ms } => {
                // SAFETY: `hwnd` is a live window owned by this thread.
                unsafe { SetTimer(hwnd, MODAL_TICK_TIMER, interval_ms, None); }
            }
            ModalTickEffect::DisarmTimer => {
                // SAFETY: `hwnd` is a live window owned by this thread.
                unsafe { KillTimer(hwnd, MODAL_TICK_TIMER); }
            }
            ModalTickEffect::Invalidate => {
                super::paint_wake::request_internal_paint(hwnd);
            }
        }
    }
}

/// Makes `window` take the rect Windows suggests when its scale changes during a move or size,
/// and registers the `RuneWndProc` resize/modal hook.
#[doc(hidden)] pub fn follow_suggested_rect(window: &winit::window::Window) {
    let Some(hwnd) = super::hwnd(window) else { return };
    let key = hwnd.addr();
    let initial_occluded = super::occlusion::system_occluded_hwnd(hwnd);
    MODAL.with(|list| {
        let mut list = list.borrow_mut();
        if let Some(entry) = list.iter().find(|e| e.hwnd == key) {
            entry.system_occluded.set(initial_occluded);
            entry.pending_occluded.set(initial_occluded.then_some(true));
        } else {
            list.push(ModalEntry::new(key, ModalTickState::default(), false, initial_occluded));
        }
    });
    if initial_occluded { ANY_OCCLUSION_PENDING.with(|flag| flag.set(true)); }
    if window.set_win32_resize_modal_hook(Some(Rc::new(ResizeModalHook))) {
        super::paint_wake::register(hwnd);
    }
}

/// Updates the window's redraw demand for Windows' modal size-move loop.
///
/// Outside `WM_ENTERSIZEMOVE..WM_EXITSIZEMOVE`, this only records `demand` in memory with zero
/// Win32 calls. Inside the modal loop, it arms, adjusts, or kills `MODAL_TICK_TIMER` strictly on
/// state edges so rapid resize steps and continuous frames never reset an already-running timer
/// and idle windows never spin.
#[doc(hidden)] pub fn set_modal_tick_demand(hwnd: HWND, demand: ModalDemand) {
    let effects = step_hwnd_modal(hwnd, ModalTickEvent::SetDemand { demand, now: crate::time::now() });
    apply_modal_effects(hwnd, effects);
}

/// Records whether `hwnd` currently holds a staged surface resize waiting to flush, so
/// `WM_EXITSIZEMOVE` can issue one internal paint wake if a drag ends before the next compositor
/// tick flushes it (zero Win32 calls during drags or pure moves).
#[doc(hidden)] pub fn set_pending_surface_resize(hwnd: HWND, pending: bool) {
    let key = hwnd.addr();
    MODAL.with(|list| {
        let mut list = list.borrow_mut();
        if let Some(entry) = list.iter_mut().find(|e| e.hwnd == key) {
            entry.pending_resize = pending;
        } else if pending {
            list.push(ModalEntry::new(key, ModalTickState::default(), true, false));
        }
    });
}

#[doc(hidden)] pub fn take_pending_surface_resize(hwnd: HWND) -> bool {
    let key = hwnd.addr();
    MODAL.with(|list| {
        let mut list = list.borrow_mut();
        list.iter_mut()
            .find(|e| e.hwnd == key)
            .is_some_and(|entry| std::mem::replace(&mut entry.pending_resize, false))
    })
}

/// Registers the UI-thread event-loop waker called once per batch when any tracked HWND flips
/// between shell/session occluded and visible.
#[doc(hidden)] pub fn set_occlusion_waker(waker: crate::Waker) {
    OCCLUSION_WAKER.with(|slot| *slot.borrow_mut() = Some(waker));
}

/// Clears the registered occlusion waker and coalesced pending flag when the event loop exits.
#[doc(hidden)] pub fn clear_occlusion_waker() {
    OCCLUSION_WAKER.with(|slot| *slot.borrow_mut() = None);
    ANY_OCCLUSION_PENDING.with(|flag| flag.set(false));
}

/// Consumes the coalesced flag indicating at least one tracked HWND latched an occlusion edge.
#[doc(hidden)] pub fn take_any_system_occluded_pending() -> bool {
    ANY_OCCLUSION_PENDING.with(|flag| flag.replace(false))
}

/// Drains any latched shell/session occlusion transition recorded for `hwnd`.
#[doc(hidden)] pub fn take_system_occluded_change(hwnd: HWND) -> Option<bool> {
    let key = hwnd.addr();
    MODAL.with(|list| {
        list.borrow()
            .iter()
            .find(|e| e.hwnd == key)
            .and_then(|e| e.pending_occluded.take())
    })
}

/// Returns the last cached `system_occluded` bit for `hwnd` (zero OS calls).
pub(crate) fn cached_system_occluded(hwnd: HWND) -> bool {
    let key = hwnd.addr();
    MODAL.with(|list| list.borrow().iter().find(|e| e.hwnd == key).is_some_and(|e| e.system_occluded.get()))
}

/// Re-samples `system_occluded_hwnd` for `hwnd`, updating the cache and clearing any pending edge
/// when the live state is now visible (`false`). Returns the live value.
pub(crate) fn sync_system_occluded_now(hwnd: HWND) -> bool {
    let occluded = super::occlusion::system_occluded_hwnd(hwnd);
    let key = hwnd.addr();
    MODAL.with(|list| {
        if let Some(entry) = list.borrow().iter().find(|e| e.hwnd == key) {
            entry.system_occluded.set(occluded);
            if !occluded { entry.pending_occluded.set(None); }
        }
    });
    occluded
}

/// Re-samples `system_occluded_hwnd` for `hwnd` without waking the event loop, latching a pending
/// transition if it changed or diverges from `current_cover`.
#[doc(hidden)] pub fn refresh_system_occluded(hwnd: HWND, current_cover: bool) -> bool {
    let key = hwnd.addr();
    if !MODAL.with(|list| list.borrow().iter().any(|e| e.hwnd == key)) { return false; }
    let occluded = super::occlusion::system_occluded_hwnd(hwnd);
    let changed = MODAL.with(|list| {
        let list = list.borrow();
        let Some(entry) = list.iter().find(|e| e.hwnd == key) else { return false };
        let prev = entry.system_occluded.replace(occluded);
        if prev != occluded || occluded != current_cover {
            entry.pending_occluded.set(Some(occluded));
            true
        } else {
            entry.pending_occluded.set(None);
            false
        }
    });
    if changed { ANY_OCCLUSION_PENDING.with(|flag| flag.set(true)); }
    changed
}

/// Samples `system_occluded_hwnd` for a tracked `hwnd`, latching and waking the loop on flips.
pub(crate) fn sample_system_occluded(hwnd: HWND) -> bool {
    let key = hwnd.addr();
    if !MODAL.with(|list| list.borrow().iter().any(|e| e.hwnd == key)) { return false; }
    let occluded = super::occlusion::system_occluded_hwnd(hwnd);
    let changed = MODAL.with(|list| {
        let list = list.borrow();
        let Some(entry) = list.iter().find(|e| e.hwnd == key) else { return false };
        if entry.system_occluded.replace(occluded) == occluded { return false; }
        entry.pending_occluded.set(Some(occluded));
        true
    });
    if changed {
        if !occluded { super::paint_wake::request_internal_paint(hwnd); }
        if !ANY_OCCLUSION_PENDING.with(|flag| flag.replace(true)) {
            let wake = OCCLUSION_WAKER.with(|slot| slot.borrow().clone());
            if let Some(wake) = wake {
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| wake())).is_err() {
                    ANY_OCCLUSION_PENDING.with(|flag| flag.set(false));
                }
            } else {
                ANY_OCCLUSION_PENDING.with(|flag| flag.set(false));
            }
        }
    }
    changed
}

/// Registers `wake` to fire when `WM_ENTERSIZEMOVE` (inside `WM_SYSCOMMAND(SC_SIZE)`) or
/// `WM_EXITSIZEMOVE` arrives on `window` (only called when `ResizeSync` is enabled for an
/// opaque app window).
#[doc(hidden)] pub fn register_resize_sync(window: &winit::window::Window, wake: impl Fn() + 'static) {
    let Some(hwnd) = super::hwnd(window) else { return };
    let key = hwnd.addr();
    let wake: Rc<dyn Fn()> = Rc::new(wake);
    SYNC.with(|list| {
        let mut list = list.borrow_mut();
        if let Some(entry) = list.iter_mut().find(|e| e.hwnd == key) {
            entry.wake = wake;
        } else {
            list.push(SyncEntry {
                hwnd: key,
                wake,
                flags: crate::window::Win32ResizeSyncFlags::default(),
            });
        }
    });
}

/// Toggles `WVR_VALIDRECTS` and `WM_ERASEBKGND` suppression for `hwnd` during an active drag.
#[doc(hidden)] pub fn set_resize_sync_active(hwnd: HWND, active: bool) {
    let key = hwnd.addr();
    SYNC.with(|list| {
        let mut list = list.borrow_mut();
        if let Some(entry) = list.iter_mut().find(|e| e.hwnd == key) {
            entry.flags.active = active;
        }
    });
}

/// Drains pending `WM_ENTERSIZEMOVE` / `WM_EXITSIZEMOVE` / `WM_NCDESTROY` flags for `hwnd`.
#[doc(hidden)] pub fn take_resize_sync_signal(hwnd: HWND) -> ResizeSyncSignal {
    let key = hwnd.addr();
    SYNC.with(|list| {
        let mut list = list.borrow_mut();
        let Some(entry) = list.iter_mut().find(|e| e.hwnd == key) else {
            return ResizeSyncSignal::default();
        };
        entry.flags.take()
    })
}

/// Whether `hwnd` is actively in synchronized drag resize and wants `WVR_VALIDRECTS` + erase
/// suppression. Always `false` when `RUNE_RESIZE_SYNC` is off.
#[doc(hidden)] pub fn wants_valid_rects(hwnd: HWND) -> bool {
    let key = hwnd.addr();
    SYNC.with(|list| list.borrow().iter().any(|e| e.hwnd == key && e.flags.active))
}

/// Runs `f` synchronously inside `WM_PAINT` (`BeginPaint`/`EndPaint`) for `hwnd` by invalidating
/// the client area and calling `UpdateWindow`. Returns `true` if `WM_PAINT` ran `f`.
#[doc(hidden)] pub fn run_in_paint(hwnd: HWND, mut f: impl FnMut()) -> bool {
    struct ResetGuard;
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            PAINT_ACTION.with(|slot| {
                if let Ok(mut slot) = slot.try_borrow_mut() {
                    *slot = None;
                }
            });
        }
    }
    let raw_local: *mut (dyn FnMut() + '_) = std::ptr::from_mut::<dyn FnMut()>(&mut f);
    // SAFETY: `_guard` is armed before installing `raw` in `PAINT_ACTION`, clearing the slot on
    // return or unwind before `f` leaves scope.
    let raw: *mut (dyn FnMut() + 'static) = unsafe { std::mem::transmute(raw_local) };
    let _guard = ResetGuard;
    PAINT_ACTION.with(|slot| {
        *slot.borrow_mut() = Some(ScopedPaint { hwnd: hwnd.addr(), run: raw, ran: false });
    });
    // SAFETY: `hwnd` is a live window owned by this thread; `InvalidateRect` + `UpdateWindow`
    // dispatches `WM_PAINT` synchronously on this stack before `_guard` drops.
    unsafe {
        InvalidateRect(hwnd, std::ptr::null(), 0);
        UpdateWindow(hwnd);
    }
    PAINT_ACTION.with(|slot| slot.borrow().as_ref().is_some_and(|p| p.ran))
}

/// Whether the user is moving or sizing `window` by its frame (`WM_ENTERSIZEMOVE` until
/// `WM_EXITSIZEMOVE`), in the system's modal loop.
#[doc(hidden)] pub fn in_size_move(window: &winit::window::Window) -> bool {
    super::hwnd(window).is_some_and(moving)
}

fn moving(hwnd: HWND) -> bool {
    let key = hwnd.addr();
    MODAL.with(|list| list.borrow().iter().any(|e| e.hwnd == key && e.state.in_size_move()))
}

struct ResizeModalHook;

impl Win32ResizeModalHook for ResizeModalHook {
    fn around_message(
        &self,
        raw_hwnd: isize,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        next: &mut Win32Next<'_>,
    ) -> LRESULT {
        let hwnd = raw_hwnd as HWND;
        let key = hwnd.addr();
        match message {
            WM_SYSCOMMAND if crate::window::win32_syscommand_is_size(wparam) => {
                struct SizeCommandGuard(usize);
                impl Drop for SizeCommandGuard {
                    fn drop(&mut self) {
                        SYNC.with(|list| {
                            let mut list = list.borrow_mut();
                            if let Some(entry) = list.iter_mut().find(|e| e.hwnd == self.0) {
                                entry.flags.pop_size_command();
                            }
                        });
                    }
                }
                let tracked = SYNC.with(|list| {
                    let mut list = list.borrow_mut();
                    let Some(entry) = list.iter_mut().find(|e| e.hwnd == key) else {
                        return false;
                    };
                    entry.flags.push_size_command();
                    true
                });
                let _guard = tracked.then_some(SizeCommandGuard(key));
                return next.call();
            }
            WM_ENTERSIZEMOVE => {
                let effects = step_hwnd_modal(hwnd, ModalTickEvent::EnterSizeMove { now: crate::time::now() });
                let wake = SYNC.with(|list| {
                    list.borrow_mut().iter_mut().find(|e| e.hwnd == key).and_then(|entry| {
                        entry.flags.on_enter_size_move().then(|| entry.wake.clone())
                    })
                });
                apply_modal_effects(hwnd, effects);
                if let Some(wake) = wake
                    && std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| wake())).is_err()
                {
                    eprintln!("rune: resize-sync wake callback panicked");
                }
            }
            WM_EXITSIZEMOVE => {
                let effects = step_hwnd_modal(hwnd, ModalTickEvent::ExitSizeMove);
                let flush_pending_resize = take_pending_surface_resize(hwnd);
                let wake = SYNC.with(|list| {
                    list.borrow_mut().iter_mut().find(|e| e.hwnd == key).map(|entry| {
                        entry.flags.on_exit_size_move();
                        entry.wake.clone()
                    })
                });
                apply_modal_effects(hwnd, effects);
                // SAFETY: `IsWindow` is a read-only liveness query on a thread-owned HWND.
                if flush_pending_resize && unsafe { IsWindow(hwnd) } != 0 {
                    super::paint_wake::request_internal_paint(hwnd);
                }
                if let Some(wake) = wake
                    && std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| wake())).is_err()
                {
                    eprintln!("rune: resize-sync wake callback panicked");
                }
            }
            WM_TIMER if wparam == MODAL_TICK_TIMER => {
                let effects = step_hwnd_modal(hwnd, ModalTickEvent::TimerTick { now: crate::time::now() });
                apply_modal_effects(hwnd, effects);
                return 0;
            }
            // Standard-frame windows (`!frame::installed`): return `WVR_VALIDRECTS` while drag-sync
            // is active. Custom-frame windows apply the same helper inside `frame::procedure`.
            WM_NCCALCSIZE if wparam != 0 && wants_valid_rects(hwnd) && !super::frame::installed(hwnd) => {
                if lparam == 0 { return 0; }
                // SAFETY: with `wparam != 0` and `lparam != 0`, `lparam` is the OS's
                // `NCCALCSIZE_PARAMS *`, live for this dispatch; `params` holds it raw, so no
                // reference to it crosses `next`.
                let params = unsafe { NcCalcSize::from_lparam(lparam) };
                let old_client = params.rect(2);
                next.call();
                params.set_valid_rects(params.rect(0), old_client);
                return WVR_VALIDRECTS as LRESULT;
            }
            // Suppress GDI background erase during active synchronized drag resize.
            WM_ERASEBKGND if wants_valid_rects(hwnd) => return 1,
            WM_PAINT => {
                let action = PAINT_ACTION.with(|slot| {
                    let mut slot = slot.borrow_mut();
                    if let Some(p) = slot.as_mut().filter(|p| p.hwnd == key && !p.ran) {
                        p.ran = true;
                        Some(p.run)
                    } else {
                        None
                    }
                });
                if let Some(run) = action {
                    let _wake = super::paint_wake::enter_scoped_paint(hwnd);
                    struct PaintGuard(HWND, PAINTSTRUCT);
                    impl Drop for PaintGuard {
                        fn drop(&mut self) {
                            // SAFETY: balances the `BeginPaint` called on `self.0` with `self.1`.
                            unsafe { EndPaint(self.0, &self.1); }
                        }
                    }
                    // SAFETY: `hwnd` is live on this thread; `run` is the live closure on the caller's
                    // `run_in_paint` stack frame, invoked at most once before `PaintGuard` calls `EndPaint`.
                    unsafe {
                        let mut guard = PaintGuard(hwnd, std::mem::zeroed());
                        BeginPaint(hwnd, &mut guard.1);
                        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (*run)())).is_err() {
                            eprintln!("rune: WM_PAINT callback panicked");
                        }
                    }
                    return 0;
                }
                let _wake = super::paint_wake::enter_wm_paint(hwnd);
                let real_expose = super::paint_wake::repaint_owed(hwnd);
                let result = next.call();
                if real_expose {
                    let _ = sample_system_occluded(hwnd);
                }
                return result;
            }
            // SAFETY: when `lparam != 0`, `WM_DPICHANGED`'s `lparam` carries the OS-provided suggested `RECT *`.
            WM_DPICHANGED if moving(hwnd) && !super::frame::installed(hwnd) => unsafe {
                if lparam == 0 { return 0; }
                let suggested = std::ptr::with_exposed_provenance::<RECT>(lparam as usize).read();
                let result = next.call();
                if IsWindow(hwnd) != 0 {
                    let RECT { left, top, right, bottom } = suggested;
                    SetWindowPos(hwnd, std::ptr::null_mut(), left, top, right - left, bottom - top, SWP_NOZORDER | SWP_NOACTIVATE);
                }
                return result;
            },
            _ => {}
        }
        let result = next.call();
        if super::occlusion::is_occlusion_edge_message(message) {
            let _ = sample_system_occluded(hwnd);
        }
        result
    }

    fn on_ncdestroy(&self, raw_hwnd: isize) {
        let hwnd = raw_hwnd as HWND;
        let key = hwnd.addr();
        let effects = MODAL.with(|list| {
            let mut list = list.borrow_mut();
            let effects = if let Some(pos) = list.iter().position(|e| e.hwnd == key) {
                let mut entry = list.swap_remove(pos);
                step_modal_tick(&mut entry.state, ModalTickEvent::Destroy)
            } else {
                Effects::none()
            };
            ANY_OCCLUSION_PENDING.with(|flag| {
                flag.set(list.iter().any(|e| e.pending_occluded.get().is_some()));
            });
            effects
        });
        SYNC.with(|list| list.borrow_mut().retain(|e| e.hwnd != key));
        PAINT_ACTION.with(|slot| {
            if slot.borrow().as_ref().is_some_and(|p| p.hwnd == key) {
                *slot.borrow_mut() = None;
            }
        });
        apply_modal_effects(hwnd, effects);
        super::paint_wake::unregister(hwnd);
    }
}
