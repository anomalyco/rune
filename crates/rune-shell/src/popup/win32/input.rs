//! Single-threaded Win32 popup event mailbox (`Win32EventInbox`), panic-safe popup `WndProc`,
//! panic-safe parent window subclass procedure, and Win32 pointer/wheel/keyboard translation.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

use rune_win32::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use rune_win32::Win32::Graphics::Gdi::ScreenToClient;
use rune_win32::Win32::UI::Controls::WM_MOUSELEAVE;
use rune_win32::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetKeyState, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT,
    TrackMouseEvent, VK_BACK, VK_CAPITAL, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE,
    VK_HOME, VK_LEFT, VK_LWIN, VK_MENU, VK_NEXT, VK_NUMLOCK, VK_PRIOR, VK_RETURN, VK_RIGHT,
    VK_RWIN, VK_SCROLL, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};
use rune_win32::Win32::UI::WindowsAndMessaging::{

    DefWindowProcW, GWLP_USERDATA, GetWindowLongPtrW, HTTRANSPARENT, MA_NOACTIVATE,
    SPI_GETWHEELSCROLLCHARS, SPI_GETWHEELSCROLLLINES, SetWindowLongPtrW, SystemParametersInfoW,
    WA_INACTIVE, WM_ACTIVATE, WM_CAPTURECHANGED, WM_CHAR, WM_DESTROY, WM_DPICHANGED,
    WM_ENTERSIZEMOVE, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDBLCLK, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEHWHEEL, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_MOVE, WM_NCDESTROY, WM_NCHITTEST, WM_NCLBUTTONDOWN, WM_NCMBUTTONDOWN,
    WM_NCRBUTTONDOWN, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SIZE, WM_SYSKEYDOWN,
    WM_XBUTTONDBLCLK, WM_XBUTTONDOWN, WM_XBUTTONUP,
};

use crate::input::host_events::{CompactOptF32, WheelInput, WheelSourceKind};
use crate::popup::{PopupAnchorRect, PopupId, PopupInputKind, sanitize_scale_factor};
use crate::{GesturePhase, Key, KeyEvent, KeyModifierState, Mods, PhysicalKeyCode, PointerButton};

use winit::platform::windows::{Win32A11yHook, Win32HookOutcome, Win32PopupParentHook};

use super::geometry::{dpi_to_scale, physical_client_to_logical};
use super::machine::{HoverTrackEffect, HoverTrackEvent, HoverTrackState, step_hover_track};

const SIZE_MINIMIZED: usize = 1;
const WHEEL_DELTA: f32 = 120.0;
const MK_LBUTTON_BIT: usize = 0x0001;
const MK_RBUTTON_BIT: usize = 0x0002;
const MK_SHIFT_BIT: usize = 0x0004;
const MK_CONTROL_BIT: usize = 0x0008;
const MK_MBUTTON_BIT: usize = 0x0010;
const MK_XBUTTON1_BIT: usize = 0x0020;
const MK_XBUTTON2_BIT: usize = 0x0040;
const ALL_MOUSE_BUTTONS_MASK: usize =
    MK_LBUTTON_BIT | MK_RBUTTON_BIT | MK_MBUTTON_BIT | MK_XBUTTON1_BIT | MK_XBUTTON2_BIT;
const XBUTTON1_ID: u16 = 1;
const XBUTTON2_ID: u16 = 2;
const MAX_WIN32_EVENTS: usize = 512;

/// Internal Win32 backend events pushed by popup `WndProc` and the parent subclass into the
/// single-threaded [`Win32EventInbox`].
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub enum Win32Event {
    Configured {
        id: PopupId,
        serial: u32,
        rect: PopupAnchorRect,
    },
    Repositioned {
        id: PopupId,
        token: u32,
    },
    PreferredScale {
        id: PopupId,
        scale_factor: f32,
    },
    PointerEnter {
        id: PopupId,
        x: f32,
        y: f32,
    },
    PointerMotion {
        id: PopupId,
        x: f32,
        y: f32,
    },
    PointerLeave {
        id: PopupId,
    },
    PointerButton {
        id: PopupId,
        seat: u32,
        serial: u32,
        button: PointerButton,
        pressed: bool,
        x: f32,
        y: f32,
    },
    PointerWheel {
        id: PopupId,
        x: f32,
        y: f32,
        wheel: WheelInput,
    },
    KeyboardFocus {
        id: PopupId,
        focused: bool,
    },
    KeyboardKey {
        id: PopupId,
        seat: u32,
        serial: u32,
        physical: Option<PhysicalKeyCode>,
        logical: Option<KeyEvent>,
        text: Option<String>,
        mods: Mods,
        modifier_state: KeyModifierState,
        pressed: bool,
        repeat: bool,
    },
    FileDrop { id: PopupId, step: Box<crate::window::FileStep> },
    OutsidePointerPress,
    ParentMoved,
    ParentMinimized,
    ParentDeactivated,
    ParentClosed,
    ExternalHwndDestroyed {
        id: PopupId,
    },
}

#[derive(Clone, Copy)]
struct LivePopupEntry {
    id: PopupId,
    grabbed: bool,
    dismiss_on_escape: bool,
}

/// Shared UI-thread mailbox between `Win32PopupBackend`, each popup's `WndProc`, and the parent
/// window subclass. Never held across any Win32 API call or waker invocation.
#[doc(hidden)] pub struct Win32EventInbox {
    events: RefCell<VecDeque<Win32Event>>,
    waker: RefCell<Option<Rc<dyn Fn()>>>,
    next_serial: Cell<u32>,
    latest_press_serial: Cell<Option<(u32, u32, PopupInputKind)>>,
    live_popups: RefCell<Vec<LivePopupEntry>>,
}

impl Win32EventInbox {
    #[doc(hidden)] pub fn new() -> Rc<Self> {
        Rc::new(Self {
            events: RefCell::new(VecDeque::new()),
            waker: RefCell::new(None),
            next_serial: Cell::new(1),
            latest_press_serial: Cell::new(None),
            live_popups: RefCell::new(Vec::new()),
        })
    }

    #[doc(hidden)] pub fn set_waker(&self, waker: Option<Rc<dyn Fn()>>) {
        if let Ok(mut slot) = self.waker.try_borrow_mut() {
            *slot = waker;
        }
    }

    #[doc(hidden)] pub fn next_input_serial(&self, kind: PopupInputKind) -> u32 {
        let s = self.next_serial.get();
        self.next_serial.set(s.wrapping_add(1).max(1));
        self.latest_press_serial.set(Some((1, s, kind)));
        s
    }

    #[doc(hidden)] pub fn latest_press_serial(&self) -> Option<(u32, u32, PopupInputKind)> {
        self.latest_press_serial.get()
    }

    #[doc(hidden)] pub fn register_live_popup(&self, id: PopupId, grabbed: bool, dismiss_on_escape: bool) {
        if let Ok(mut live) = self.live_popups.try_borrow_mut() {
            if let Some(slot) = live.iter_mut().find(|e| e.id == id) {
                slot.grabbed = grabbed;
                slot.dismiss_on_escape = dismiss_on_escape;
            } else {
                live.push(LivePopupEntry {
                    id,
                    grabbed,
                    dismiss_on_escape,
                });
            }
        }
    }

    #[doc(hidden)] pub fn unregister_live_popup(&self, id: PopupId) {
        if let Ok(mut live) = self.live_popups.try_borrow_mut() {
            live.retain(|e| e.id != id);
        }
    }

    #[doc(hidden)] pub fn clear_live_popups(&self) {
        if let Ok(mut live) = self.live_popups.try_borrow_mut() {
            live.clear();
        }
    }

    fn topmost_popup(&self, pred: impl Fn(&LivePopupEntry) -> bool) -> Option<PopupId> {
        self.live_popups
            .try_borrow()
            .ok()
            .and_then(|live| live.iter().rev().find_map(|e| pred(e).then_some(e.id)))
    }

    fn topmost_grabbed_popup(&self) -> Option<PopupId> {
        self.topmost_popup(|e| e.grabbed)
    }

    #[doc(hidden)] pub fn push(&self, event: Win32Event) {
        if let Ok(mut q) = self.events.try_borrow_mut() {
            if q.len() >= MAX_WIN32_EVENTS {
                q.pop_front();
            }
            q.push_back(event);
        }
    }

    pub(super) fn push_file_drop(&self, id: PopupId, step: crate::window::FileStep) -> bool {
        use crate::window::FileStep;
        let Ok(mut q) = self.events.try_borrow_mut() else { return false; };
        if matches!(step, FileStep::Move(_) | FileStep::MoveWith { .. })
            && matches!(q.back(), Some(Win32Event::FileDrop { id: prev_id, step: prev })
                if *prev_id == id && matches!(**prev, FileStep::Move(_) | FileStep::MoveWith { .. }))
        {
            q.pop_back();
        }
        if q.len() >= MAX_WIN32_EVENTS { q.pop_front(); }
        q.push_back(Win32Event::FileDrop { id, step: Box::new(step) });
        true
    }

    #[doc(hidden)] pub fn push_and_wake(&self, event: Win32Event) {
        self.push(event);
        self.wake();
    }

    fn push_if_live(&self, event: Win32Event) {
        if self
            .live_popups
            .try_borrow()
            .is_ok_and(|live| !live.is_empty())
        {
            if matches!(event, Win32Event::ParentMoved)
                && self
                    .events
                    .try_borrow()
                    .is_ok_and(|q| matches!(q.back(), Some(Win32Event::ParentMoved)))
            {
                self.wake();
                return;
            }
            self.push_and_wake(event);
        }
    }

    #[doc(hidden)] pub fn wake(&self) {
        let waker = self.waker.try_borrow().ok().and_then(|w| w.clone());
        if let Some(w) = waker {
            w();
        }
    }

    #[doc(hidden)] pub fn drain(&self) -> Vec<Win32Event> {
        let Ok(mut q) = self.events.try_borrow_mut() else {
            return Vec::new();
        };
        if q.is_empty() {
            return Vec::new();
        }
        let out: Vec<Win32Event> = q.drain(..).collect();
        if q.capacity() > 64 {
            q.shrink_to(16);
        }
        out
    }
}

/// Per-install state shared between [`ParentSubclassGuard`](super::window::ParentSubclassGuard)
/// and [`ParentHook`]. Tracks `installed` so `Drop` never detaches a recycled `HWND`.
#[doc(hidden)] pub struct ParentSubclassState {
    #[doc(hidden)] pub installed: Cell<bool>,
    #[doc(hidden)] pub inbox: Rc<Win32EventInbox>,
}

/// `RuneWndProc` popup parent hook forwarding parent window events into [`Win32EventInbox`].
#[doc(hidden)] pub struct ParentHook(#[doc(hidden)] pub Rc<ParentSubclassState>);

impl Win32PopupParentHook for ParentHook {
    fn on_parent_message(
        &self,
        _hwnd: isize,
        message: u32,
        wparam: usize,
        lparam: isize,
    ) -> Win32HookOutcome {
        match catch_unwind(AssertUnwindSafe(|| {
            handle_parent_message(message, wparam, lparam, &self.0.inbox)
        })) {
            Ok(Some(reply)) => Win32HookOutcome::Handled(reply),
            Ok(None) | Err(_) => Win32HookOutcome::Pass,
        }
    }

    fn on_ncdestroy(&self, _hwnd: isize) {
        self.0.installed.set(false);
    }
}

/// Per-popup `GWLP_USERDATA` payload owned by the popup `HWND` until `WM_NCDESTROY`.
#[doc(hidden)] pub struct PopupWindowData {
    #[doc(hidden)] pub id: PopupId,
    #[doc(hidden)] pub passive: bool,
    #[doc(hidden)] pub scale: Cell<f32>,
    hover: Cell<HoverTrackState>,
    closing: Cell<bool>,
    destroyed: Cell<bool>,
    a11y_hook: RefCell<Option<Rc<dyn Win32A11yHook>>>,
    pub(super) drop_target: super::drop_target::PopupDropSlot,
    inbox: Rc<Win32EventInbox>,
}

impl PopupWindowData {
    #[doc(hidden)] pub fn new(
        id: PopupId,
        passive: bool,
        scale: f32,
        inbox: Rc<Win32EventInbox>,
    ) -> Rc<Self> {
        Rc::new(Self {
            id,
            passive,
            scale: Cell::new(sanitize_scale_factor(scale)),
            hover: Cell::new(HoverTrackState::Outside),
            closing: Cell::new(false),
            destroyed: Cell::new(false),
            a11y_hook: RefCell::new(None),
            drop_target: super::drop_target::PopupDropSlot::default(),
            inbox,
        })
    }

    #[doc(hidden)] pub fn mark_closing(&self) { self.closing.set(true); }
    pub(super) fn is_closing(&self) -> bool { self.closing.get() }
    #[doc(hidden)] pub fn is_destroyed(&self) -> bool { self.destroyed.get() }
    pub(super) fn inbox(&self) -> &Win32EventInbox { &self.inbox }
    #[doc(hidden)] pub fn drop_target_key(&self) -> Option<(isize, u64)> { self.drop_target.key() }
    #[doc(hidden)] pub fn clear_drop_target(&self) { self.drop_target.clear(); }

    #[doc(hidden)] pub fn set_scale(&self, scale: f32) {
        self.scale.set(sanitize_scale_factor(scale));
    }

    fn set_a11y_hook(&self, hook: Option<Rc<dyn Win32A11yHook>>) {
        let prev = self.a11y_hook.borrow_mut().take();
        *self.a11y_hook.borrow_mut() = hook;
        drop(prev);
    }

    fn cloned_a11y_hook(&self) -> Option<Rc<dyn Win32A11yHook>> {
        self.a11y_hook.try_borrow().ok()?.as_ref().map(Rc::clone)
    }

    fn step_hover(&self, event: HoverTrackEvent) -> crate::machine::Effects<HoverTrackEffect> {
        let mut hover = self.hover.get();
        let effects = step_hover_track(&mut hover, event);
        self.hover.set(hover);
        effects
    }
}

fn unpack_lparam_point(lparam: LPARAM) -> (i32, i32) {
    (lparam as i16 as i32, (lparam >> 16) as i16 as i32)
}

fn unpack_client_point(lparam: LPARAM, scale: f32) -> (f32, f32) {
    let (x, y) = unpack_lparam_point(lparam);
    physical_client_to_logical(x, y, scale)
}

fn decode_xbutton(wparam: WPARAM) -> PointerButton {
    match ((wparam >> 16) & 0xFFFF) as u16 {
        XBUTTON1_ID => PointerButton::Back,
        XBUTTON2_ID => PointerButton::Forward,
        other => PointerButton::Other(other),
    }
}

#[allow(unsafe_code)]
fn current_key_modifiers() -> (Mods, KeyModifierState) {
    // SAFETY: `GetKeyState` is a read-only thread message-state query.
    let (shift, ctrl, alt, logo, caps, num, scroll) = unsafe {
        (
            GetKeyState(VK_SHIFT as i32) < 0,
            GetKeyState(VK_CONTROL as i32) < 0,
            GetKeyState(VK_MENU as i32) < 0,
            GetKeyState(VK_LWIN as i32) < 0 || GetKeyState(VK_RWIN as i32) < 0,
            (GetKeyState(VK_CAPITAL as i32) & 1) != 0,
            (GetKeyState(VK_NUMLOCK as i32) & 1) != 0,
            (GetKeyState(VK_SCROLL as i32) & 1) != 0,
        )
    };
    let mods = Mods {
        shift,
        cmd: ctrl,
        alt,
        ctrl,
        logo,
    };
    let state = KeyModifierState::default()
        .with_caps_lock(caps)
        .with_num_lock(num)
        .with_scroll_lock(scroll);
    (mods, state)
}

fn translate_vk(
    vk: u16,
    mods: Mods,
) -> (Option<PhysicalKeyCode>, Option<KeyEvent>, Option<String>) {
    let (phys, key, text) = match vk {
        VK_ESCAPE => (PhysicalKeyCode::Escape, Key::Escape, None),
        VK_UP => (PhysicalKeyCode::ArrowUp, Key::Up, None),
        VK_DOWN => (PhysicalKeyCode::ArrowDown, Key::Down, None),
        VK_LEFT => (PhysicalKeyCode::ArrowLeft, Key::Left, None),
        VK_RIGHT => (PhysicalKeyCode::ArrowRight, Key::Right, None),
        VK_RETURN => (PhysicalKeyCode::Enter, Key::Enter, None),
        VK_SPACE => (
            PhysicalKeyCode::Space,
            Key::Text(" ".into()),
            Some(" ".into()),
        ),
        VK_TAB => (PhysicalKeyCode::Tab, Key::Tab, None),
        VK_HOME => (PhysicalKeyCode::Home, Key::Home, None),
        VK_END => (PhysicalKeyCode::End, Key::End, None),
        VK_PRIOR => (PhysicalKeyCode::PageUp, Key::PageUp, None),
        VK_NEXT => (PhysicalKeyCode::PageDown, Key::PageDown, None),
        VK_BACK => (PhysicalKeyCode::Backspace, Key::Backspace, None),
        VK_DELETE => (PhysicalKeyCode::Delete, Key::Delete, None),
        _ => return (None, None, None),
    };
    (Some(phys), Some(KeyEvent { key, mods }), text)
}

#[allow(unsafe_code)]
fn win32_wheel_input(wparam: WPARAM, horizontal: bool) -> WheelInput {
    let raw_delta = ((wparam >> 16) as i16) as f32 / WHEEL_DELTA;
    let shift = (wparam & MK_SHIFT_BIT) != 0;
    let ctrl = (wparam & MK_CONTROL_BIT) != 0;
    // SAFETY: `GetKeyState` is a read-only thread message-state query.
    let alt = unsafe { GetKeyState(VK_MENU as i32) < 0 };
    let mods = Mods {
        shift,
        cmd: ctrl,
        alt,
        ctrl,
        logo: false,
    };

    let (setting, default_count): (u32, u32) = if horizontal {
        (SPI_GETWHEELSCROLLCHARS, 1)
    } else {
        (SPI_GETWHEELSCROLLLINES, 3)
    };
    let mut count = default_count;
    // SAFETY: `SystemParametersInfoW` writes one `u32` into `count`.
    if unsafe { SystemParametersInfoW(setting, 0, (&raw mut count).cast(), 0) } == 0 {
        count = default_count;
    }

    const POINTS_PER_LINE: f32 = 100.0 / 3.0;
    let page = !horizontal && count == u32::MAX;
    let pts_per_notch = if page { 3.0 } else { count as f32 } * POINTS_PER_LINE;
    let (lines_x, lines_y) = if horizontal {
        (-raw_delta, 0.0)
    } else {
        (0.0, raw_delta)
    };
    let swap_shift = !horizontal && shift && !ctrl && lines_x == 0.0 && lines_y != 0.0;
    let (dx, dy, unrouted_dy) = if swap_shift {
        let v = lines_y * pts_per_notch;
        (v, 0.0, Some(v))
    } else {
        (lines_x * pts_per_notch, lines_y * pts_per_notch, None)
    };

    WheelInput {
        dx: if dx == 0.0 { 0.0 } else { dx },
        dy: if dy == 0.0 { 0.0 } else { dy },
        ticks: CompactOptF32::some(if lines_y == 0.0 { 0.0 } else { lines_y }),
        ticks_x: CompactOptF32::some(if lines_x == 0.0 { 0.0 } else { lines_x }),
        unrouted_dy,
        page,
        mods,
        phase: GesturePhase::Moved,
        cancelled: false,
        precise: false,
        notch: raw_delta.fract() == 0.0,
        pinch: true,
        source: WheelSourceKind::Unknown,
    }
}

#[allow(unsafe_code)]
fn handle_popup_message(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    data: &PopupWindowData,
) -> Option<LRESULT> {
    if let Some(hook) = data.cloned_a11y_hook()
        && let Win32HookOutcome::Handled(reply) =
            hook.on_message(hwnd as isize, message, wparam, lparam)
    {
        return Some(reply);
    }
    match message {
        WM_NCHITTEST if data.passive => Some(HTTRANSPARENT as LRESULT),

        WM_MOUSEACTIVATE => Some(MA_NOACTIVATE as LRESULT),

        WM_MOUSEMOVE => {
            let (x, y) = unpack_client_point(lparam, data.scale.get());
            for effect in data.step_hover(HoverTrackEvent::Move { x, y }) {
                match effect {
                    HoverTrackEffect::ArmTrackMouseLeave => {
                        let mut tme = TRACKMOUSEEVENT {
                            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: hwnd,
                            dwHoverTime: 0,
                        };
                        // SAFETY: `tme` is a valid aligned `TRACKMOUSEEVENT` for this live `hwnd`.
                        unsafe {
                            TrackMouseEvent(&mut tme);
                        }
                    }
                    HoverTrackEffect::EmitEnter { x, y } => {
                        data.inbox
                            .push_and_wake(Win32Event::PointerEnter { id: data.id, x, y });
                    }
                    HoverTrackEffect::EmitMotion { x, y } => {
                        data.inbox
                            .push_and_wake(Win32Event::PointerMotion { id: data.id, x, y });
                    }
                    HoverTrackEffect::EmitLeave => {}
                }
            }
            Some(0)
        }

        WM_MOUSELEAVE => {
            for effect in data.step_hover(HoverTrackEvent::Leave) {
                if matches!(effect, HoverTrackEffect::EmitLeave) {
                    data.inbox
                        .push_and_wake(Win32Event::PointerLeave { id: data.id });
                }
            }
            Some(0)
        }

        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONDBLCLK
        | WM_RBUTTONUP | WM_MBUTTONDOWN | WM_MBUTTONDBLCLK | WM_MBUTTONUP | WM_XBUTTONDOWN
        | WM_XBUTTONDBLCLK | WM_XBUTTONUP => {
            let (button, pressed) = match message {
                WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => (PointerButton::Primary, true),
                WM_LBUTTONUP => (PointerButton::Primary, false),
                WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => (PointerButton::Secondary, true),
                WM_RBUTTONUP => (PointerButton::Secondary, false),
                WM_MBUTTONDOWN | WM_MBUTTONDBLCLK => (PointerButton::Middle, true),
                WM_MBUTTONUP => (PointerButton::Middle, false),
                WM_XBUTTONDOWN | WM_XBUTTONDBLCLK => (decode_xbutton(wparam), true),
                _ => (decode_xbutton(wparam), false),
            };
            // SAFETY: `SetCapture`/`ReleaseCapture` keep drag-releases paired without activating;
            // only release capture once all mouse buttons are up (`wparam` bitmask is clear).
            unsafe {
                if pressed {
                    SetCapture(hwnd);
                } else if (wparam & ALL_MOUSE_BUTTONS_MASK) == 0 && GetCapture() == hwnd {
                    ReleaseCapture();
                }
            }
            let (x, y) = unpack_client_point(lparam, data.scale.get());
            let serial = if pressed {
                data.inbox.next_input_serial(PopupInputKind::Pointer)
            } else {
                0
            };
            data.inbox.push_and_wake(Win32Event::PointerButton {
                id: data.id,
                seat: 1,
                serial,
                button,
                pressed,
                x,
                y,
            });
            let is_x = matches!(message, WM_XBUTTONDOWN | WM_XBUTTONDBLCLK | WM_XBUTTONUP);
            Some(if is_x { 1 } else { 0 })
        }

        WM_CAPTURECHANGED => Some(0),

        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            let (px, py) = unpack_lparam_point(lparam);
            let mut pt = POINT { x: px, y: py };
            // SAFETY: `WM_MOUSEWHEEL`/`WM_MOUSEHWHEEL` deliver screen coordinates; `ScreenToClient`
            // converts them to this popup's client coordinates.
            unsafe {
                ScreenToClient(hwnd, &mut pt);
            }
            let (x, y) = physical_client_to_logical(pt.x, pt.y, data.scale.get());
            let wheel = win32_wheel_input(wparam, message == WM_MOUSEHWHEEL);
            data.inbox.push_and_wake(Win32Event::PointerWheel {
                id: data.id,
                x,
                y,
                wheel,
            });
            Some(0)
        }

        WM_DPICHANGED => {
            let new_dpi = (wparam & 0xFFFF) as u32;
            let scale_factor = dpi_to_scale(new_dpi, data.scale.get());
            data.scale.set(scale_factor);
            data.inbox.push_and_wake(Win32Event::PreferredScale {
                id: data.id,
                scale_factor,
            });
            Some(0)
        }

        super::drop_target::WM_POPUP_DROP_WAKE => {
            data.drop_target.on_wake(&data.inbox);
            Some(0)
        }

        WM_DESTROY => {
            data.destroyed.set(true);
            data.clear_drop_target();
            if !data.closing.get() {
                data.inbox
                    .push_and_wake(Win32Event::ExternalHwndDestroyed { id: data.id });
            }
            None
        }

        _ => None,
    }
}

/// Attaches a UI Automation adapter to a live popup `HWND` via `data`'s `Win32A11yHook` slot.
pub(super) fn create_popup_a11y_adapter(
    hwnd: HWND,
    data: &Rc<PopupWindowData>,
    wake: crate::Waker,
) -> Option<crate::a11y_host::Adapter> {
    if hwnd.is_null() || data.is_destroyed() {
        return None;
    }
    let data = Rc::clone(data);
    crate::a11y_host::Adapter::for_win32_hwnd(hwnd as isize, wake, move |hook| {
        data.set_a11y_hook(Some(hook));
        let weak = Rc::downgrade(&data);
        Some(Box::new(move || {
            if let Some(data) = weak.upgrade() {
                data.set_a11y_hook(None);
            }
        }))
    })
}

#[allow(unsafe_code)]
#[doc(hidden)] pub unsafe extern "system" fn popup_wnd_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: `GetWindowLongPtrW` reads our `GWLP_USERDATA` pointer (null before attachment or
    // after `WM_NCDESTROY`).
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const PopupWindowData;
    if !ptr.is_null() {
        if message == WM_NCDESTROY {
            // SAFETY: clears `GWLP_USERDATA`, marks `destroyed`, and reclaims the single `Rc`
            // owned by `hwnd` inside `catch_unwind` so a panic never unwinds across Win32 FFI.
            drop(catch_unwind(AssertUnwindSafe(|| unsafe {
                let data = Rc::from_raw(ptr);
                data.destroyed.set(true);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                data.clear_drop_target();
                let hook = data.a11y_hook.borrow_mut().take();
                if let Some(hook) = hook {
                    hook.on_ncdestroy(hwnd as isize);
                }
                drop(data);
            })));
        } else if let Some(reply) = catch_unwind(AssertUnwindSafe(|| {
            // Hold a strong reference across message handling so re-entrant teardown never frees `data`.
            // SAFETY: `ptr` is non-null and valid until `WM_NCDESTROY` runs above.
            let data: Rc<PopupWindowData> = unsafe {
                Rc::increment_strong_count(ptr);
                Rc::from_raw(ptr)
            };
            handle_popup_message(hwnd, message, wparam, lparam, &data)
        }))
        .ok()
        .flatten()
        {
            return reply;
        }
    }
    // SAFETY: forward unhandled messages to the default Win32 procedure.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

fn handle_parent_message(
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    inbox: &Win32EventInbox,
) -> Option<LRESULT> {
    match message {
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN | WM_RBUTTONDBLCLK | WM_MBUTTONDOWN
        | WM_MBUTTONDBLCLK | WM_XBUTTONDOWN | WM_XBUTTONDBLCLK => {
            inbox.next_input_serial(PopupInputKind::Pointer);
            inbox.push_if_live(Win32Event::OutsidePointerPress);
        }
        WM_NCLBUTTONDOWN | WM_NCRBUTTONDOWN | WM_NCMBUTTONDOWN => {
            inbox.push_if_live(Win32Event::OutsidePointerPress);
        }
        WM_MOVE | WM_ENTERSIZEMOVE => inbox.push_if_live(Win32Event::ParentMoved),
        WM_SIZE if wparam == SIZE_MINIMIZED => inbox.push_if_live(Win32Event::ParentMinimized),
        WM_ACTIVATE if (wparam & 0xFFFF) == WA_INACTIVE as usize => {
            inbox.push_if_live(Win32Event::ParentDeactivated);
        }
        WM_DESTROY => inbox.push_if_live(Win32Event::ParentClosed),
        WM_SYSKEYDOWN => {
            // Capture fresh input serial without swallowing OS system chords (`Alt+Space`,
            // `Alt+F4`, etc.).
            if ((lparam >> 30) & 1) == 0 {
                inbox.next_input_serial(PopupInputKind::Keyboard);
            }
        }
        WM_KEYDOWN | WM_KEYUP => {
            let pressed = message == WM_KEYDOWN;
            let repeat = pressed && ((lparam >> 30) & 1) != 0;
            let fresh_press = pressed && !repeat;
            let serial = if fresh_press {
                inbox.next_input_serial(PopupInputKind::Keyboard)
            } else {
                0
            };
            let vk = (wparam & 0xFFFF) as u16;
            let target = inbox.topmost_grabbed_popup().or_else(|| {
                (fresh_press && vk == VK_ESCAPE)
                    .then(|| inbox.topmost_popup(|e| e.dismiss_on_escape))
                    .flatten()
            });
            if let Some(target_id) = target {
                let (mods, modifier_state) = current_key_modifiers();
                let (physical, logical, text) = translate_vk(vk, mods);
                if physical.is_some() || logical.is_some() {
                    inbox.push_and_wake(Win32Event::KeyboardKey {
                        id: target_id,
                        seat: 1,
                        serial,
                        physical,
                        logical,
                        text,
                        mods,
                        modifier_state,
                        pressed,
                        repeat,
                    });
                    return Some(0);
                }
            }
        }
        WM_CHAR => {
            if inbox.topmost_grabbed_popup().is_some()
                && matches!(wparam as u32, 0x08 | 0x09 | 0x0D | 0x1B | 0x20)
            {
                return Some(0);
            }
        }
        _ => {}
    }
    None
}
