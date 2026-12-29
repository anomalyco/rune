//! AppKit pop-up menus. winit panics if its handler re-enters, and a menu's tracking loop run
//! inside a handler would hold every Rune frame until it closed. So the menu opens from a
//! run-loop block, after the handler returns: while it tracks, winit's observers (registered
//! for the common modes, which include the tracking mode) keep delivering redraws, display
//! ticks and wakes.

#![allow(unsafe_code)]

use std::{
    cell::{Cell, RefCell, UnsafeCell},
    ffi::c_void,
    marker::{PhantomData, PhantomPinned},
    mem,
    ptr::{self, NonNull},
    rc::Rc,
    sync::{Arc, OnceLock},
};

use rune_objc::app_kit::{
    NSApplication, NSEvent, NSEventMask, NSEventModifierFlags, NSEventType, NSMenu, NSMenuItem,
    NSView,
};
use rune_objc::cf::kCFRunLoopDefaultMode;
use rune_objc::foundation::{NSProcessInfo, NSThread};
use rune_objc::{
    AnyObject, BOOL, Class, Imp, NSInteger, NSPoint, NSSize, NSString, ObjcObject, RcBlock,
    RefType, Retained, Sel, class, from_objc_bool, ivar_ptr_mut, lookup_class, msg_send,
    msg_send_super, register_once, sel,
};
use winit::window::Window;

use super::{PopupEntry, PopupMenu, Session, Show, format_title_with_badge};
use crate::runtime::Waker;

#[doc(hidden)] pub const SUPPORTED: bool = true;

/// The menu while it tracks, paired with its window number so cancellation clears any pending
/// repost suppression for that window.
#[doc(hidden)] pub struct Tracking {
    #[doc(hidden)] pub menu: Retained<NSMenu>,
    #[doc(hidden)] pub window_number: isize,
}

/// Stops the menu's tracking.
#[doc(hidden)] pub fn stop(tracking: Tracking) {
    clear_pending_for_window(tracking.window_number);
    tracking.menu.cancel_tracking_without_animation();
}

/// winit's run-loop observers keep running while a menu tracks, so nothing asks for turns.
#[doc(hidden)] pub fn start(_turn: Waker) {}

/// An element anchor rectangle projected into `NSWindow` bottom-left point coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct AnchorBounds {
    #[doc(hidden)] pub min_x: f64,
    #[doc(hidden)] pub min_y: f64,
    #[doc(hidden)] pub max_x: f64,
    #[doc(hidden)] pub max_y: f64,
    /// True when the originating `NSView` is flipped (`top` is `max_y`, `bottom` is `min_y`).
    #[doc(hidden)] pub y_flipped: bool,
}

impl AnchorBounds {
    #[doc(hidden)] pub fn from_corners(top_left: NSPoint, bottom_right: NSPoint, y_flipped: bool) -> Option<Self> {
        let coords = [top_left.x, top_left.y, bottom_right.x, bottom_right.y];
        if !coords.into_iter().all(f64::is_finite) {
            return None;
        }
        let (min_x, max_x) = (top_left.x.min(bottom_right.x), top_left.x.max(bottom_right.x));
        let (min_y, max_y) = (top_left.y.min(bottom_right.y), top_left.y.max(bottom_right.y));
        if max_x <= min_x || max_y <= min_y {
            return None;
        }
        Some(Self { min_x, min_y, max_x, max_y, y_flipped })
    }

    #[doc(hidden)] pub fn from_view_rect(view: &NSView, rect: [f32; 4]) -> Option<Self> {
        let [x, y, w, h] = rect;
        if ![x, y, w, h].into_iter().all(f32::is_finite) || w <= 0.0 || h <= 0.0 {
            return None;
        }
        let p0 = view.convert_point_to_view(NSPoint::new(f64::from(x), f64::from(y)), None);
        let p1 = view.convert_point_to_view(NSPoint::new(f64::from(x + w), f64::from(y + h)), None);
        Self::from_corners(p0, p1, view.is_flipped())
    }

    /// Half-open hit test matching Rune's view-space `[x, x + w) x [y, y + h)`.
    #[doc(hidden)] pub fn contains(self, x: f64, y: f64) -> bool {
        if !x.is_finite() || !y.is_finite() {
            return false;
        }
        let in_x = x >= self.min_x && x < self.max_x;
        let in_y = if self.y_flipped {
            y > self.min_y && y <= self.max_y
        } else {
            y >= self.min_y && y < self.max_y
        };
        in_x && in_y
    }
}

/// Identity of a `LeftMouseDown` event captured before or after modal menu tracking.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct MouseEventStamp {
    #[doc(hidden)] pub window_number: isize,
    #[doc(hidden)] pub event_number: isize,
    #[doc(hidden)] pub timestamp: f64,
}

/// Snapshot of an AppKit `NSEventType::LeftMouseDown` event for anchor-repost matching.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct LeftMouseDownInfo {
    #[doc(hidden)] pub window_number: isize,
    #[doc(hidden)] pub x: f64,
    #[doc(hidden)] pub y: f64,
    #[doc(hidden)] pub timestamp: f64,
    #[doc(hidden)] pub event_number: isize,
}

impl LeftMouseDownInfo {
    #[doc(hidden)] pub fn from_event(event: &NSEvent) -> Option<Self> {
        if event.event_type() != NSEventType::LeftMouseDown {
            return None;
        }
        let loc = event.location_in_window();
        // SAFETY: `event` is a live `NSEventType::LeftMouseDown` event; `-eventNumber` returns `NSInteger`.
        let event_number: NSInteger = unsafe { msg_send![event, eventNumber] };
        Some(Self {
            window_number: event.window_number(),
            x: loc.x,
            y: loc.y,
            timestamp: event.timestamp(),
            event_number,
        })
    }

    #[doc(hidden)] pub fn stamp(self) -> MouseEventStamp {
        MouseEventStamp {
            window_number: self.window_number,
            event_number: self.event_number,
            timestamp: self.timestamp,
        }
    }
}

/// One-shot suppression record for an element-anchored `NSMenu` dismissed without a pick.
/// AppKit reposts the closing `leftMouseDown` to the underlying view with its original timestamp
/// (and event number); matching those swallows only the repost over the anchor without a heuristic
/// timer lockout and delivers clicks outside the anchor normally.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct DismissedAnchor {
    #[doc(hidden)] pub window_number: isize,
    #[doc(hidden)] pub bounds: AnchorBounds,
    /// `NSProcessInfo.processInfo.systemUptime` read immediately when `popUpMenuPositioningItem`
    /// returned. The reposted closing click was stamped at or before this instant; any fresh click
    /// made after dismissal (such as after Escape) is stamped strictly after it.
    #[doc(hidden)] pub dismiss_uptime: f64,
    /// Non-zero `NSEvent.eventNumber` of `NSApp.currentEvent` on return when it is a distinct
    /// `LeftMouseDown` on the same window (not the click that opened the menu).
    #[doc(hidden)] pub closing_event_number: Option<isize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum RepostDecision {
    /// No pending dismissal exists; pass the event through untouched.
    Idle,
    /// Event is the dismissed menu's reposted anchor click; swallow it and disarm.
    Suppress,
    /// Event belongs to another control, another window, or a fresh click; pass through and disarm.
    PassAndDisarm,
}

impl DismissedAnchor {
    #[doc(hidden)] pub fn new(
        window_number: isize,
        bounds: AnchorBounds,
        dismiss_uptime: f64,
        open_event: Option<MouseEventStamp>,
        current_on_close: Option<MouseEventStamp>,
    ) -> Self {
        let closing_event_number = current_on_close
            .filter(|ev| ev.window_number == window_number && Some(*ev) != open_event)
            .map(|ev| ev.event_number)
            .filter(|&n| n != 0);
        Self { window_number, bounds, dismiss_uptime, closing_event_number }
    }

    #[doc(hidden)] pub fn matches(self, event: LeftMouseDownInfo) -> bool {
        if event.window_number != self.window_number || !self.bounds.contains(event.x, event.y) {
            return false;
        }
        let exact_event = self.closing_event_number.is_some_and(|n| event.event_number == n);
        let prior_timestamp = event.timestamp.is_finite()
            && event.timestamp > 0.0
            && self.dismiss_uptime.is_finite()
            && event.timestamp <= self.dismiss_uptime;
        exact_event || prior_timestamp
    }
}

#[doc(hidden)] pub fn peek_decision(slot: Option<DismissedAnchor>, event: LeftMouseDownInfo) -> RepostDecision {
    match slot {
        None => RepostDecision::Idle,
        Some(dismissed) if dismissed.matches(event) => RepostDecision::Suppress,
        Some(_) => RepostDecision::PassAndDisarm,
    }
}

#[doc(hidden)] pub fn step_decision(slot: &mut Option<DismissedAnchor>, event: LeftMouseDownInfo) -> RepostDecision {
    let decision = peek_decision(*slot, event);
    if decision != RepostDecision::Idle {
        *slot = None;
    }
    decision
}

thread_local! {
    #[doc(hidden)] pub static PENDING_DISMISS: Cell<Option<DismissedAnchor>> = const { Cell::new(None) };
    #[doc(hidden)] pub static MONITOR: RefCell<Option<Retained<AnyObject>>> = const { RefCell::new(None) };
}

#[doc(hidden)] pub fn current_left_mouse_down() -> Option<MouseEventStamp> {
    if !NSThread::is_main_thread() {
        return None;
    }
    // SAFETY: `NSThread::is_main_thread()` confirmed main-thread execution above.
    let event = unsafe { NSApplication::shared_application() }.current_event()?;
    LeftMouseDownInfo::from_event(&event).map(LeftMouseDownInfo::stamp)
}

/// Read-only check used by macOS overlay mouse monitors so they never record a phantom press for a
/// reposted `leftMouseDown` that our popup dismiss monitor is about to swallow.
#[doc(hidden)] pub fn will_suppress_left_mouse_down(event: &NSEvent) -> bool {
    if MONITOR.with(|m| m.borrow().is_none()) {
        return false;
    }
    let Some(info) = LeftMouseDownInfo::from_event(event) else { return false };
    PENDING_DISMISS.with(|slot| peek_decision(slot.get(), info) == RepostDecision::Suppress)
}

#[doc(hidden)] pub fn on_local_left_mouse_down(event: &NSEvent) -> bool {
    let Some(info) = LeftMouseDownInfo::from_event(event) else { return false };
    let decision = PENDING_DISMISS.with(|slot| {
        let mut current = slot.get();
        let decision = step_decision(&mut current, info);
        slot.set(current);
        decision
    });
    if decision != RepostDecision::Idle {
        schedule_unwatch();
    }
    decision == RepostDecision::Suppress
}

#[doc(hidden)] pub fn clear_pending_dismiss() {
    if PENDING_DISMISS.with(|slot| slot.replace(None).is_some()) {
        schedule_unwatch();
    }
}

#[doc(hidden)] pub fn clear_pending_for_window(window_number: isize) {
    let cleared = PENDING_DISMISS.with(|slot| {
        if slot.get().is_some_and(|d| d.window_number == window_number) {
            slot.set(None);
            true
        } else {
            false
        }
    });
    if cleared {
        schedule_unwatch();
    }
}

#[doc(hidden)] pub fn schedule_unwatch() {
    if MONITOR.with(|m| m.borrow().is_none()) {
        return;
    }
    crate::platform::macos::run_later("pop-up menu dismiss monitor", unwatch_if_idle);
}

#[doc(hidden)] pub fn unwatch_if_idle() {
    if PENDING_DISMISS.with(Cell::get).is_some() {
        return;
    }
    if let Some(token) = MONITOR.with(|m| m.borrow_mut().take()) {
        // SAFETY: `token` came from `NSEvent::add_local_monitor` on the main
        // thread and is removed once here after the monitor callback has returned.
        unsafe { NSEvent::remove_monitor(&token) };
    }
}

#[doc(hidden)] pub fn arm_dismiss_monitor(dismissed: DismissedAnchor) {
    let installed = MONITOR.with(|m| {
        if m.borrow().is_some() {
            return true;
        }
        let handler = RcBlock::new(|event: NonNull<NSEvent>| -> *mut NSEvent {
            let raw = event.as_ptr();
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // SAFETY: AppKit passes a live `NSEvent` pointer to the local monitor on main.
                let ev = unsafe { event.as_ref() };
                if on_local_left_mouse_down(ev) { ptr::null_mut() } else { raw }
            }))
            .unwrap_or_else(|_| {
                eprintln!("rune: pop-up menu dismiss monitor panicked");
                raw
            })
        });
        // SAFETY: Main thread; `handler` returns either the incoming `NSEvent` pointer or null,
        // and AppKit retains the block until `unwatch_if_idle` calls `NSEvent::remove_monitor`.
        let token = unsafe { NSEvent::add_local_monitor(NSEventMask::LeftMouseDown, &handler) };
        let ok = token.is_some();
        *m.borrow_mut() = token;
        ok
    });
    PENDING_DISMISS.with(|slot| slot.set(installed.then_some(dismissed)));
}

/// Drops an already-queued reposted `leftMouseDown` over `dismissed`'s anchor before
/// `[NSApp sendEvent:]` runs, or arms a one-shot local monitor when no `leftMouseDown` is queued
/// yet so a deferred repost is still swallowed while clicks elsewhere pass through untouched.
#[doc(hidden)] pub fn suppress_or_arm_repost(dismissed: DismissedAnchor) {
    if !NSThread::is_main_thread() {
        return;
    }
    // SAFETY: `NSThread::is_main_thread()` confirmed main-thread execution above.
    let app = unsafe { NSApplication::shared_application() };
    // SAFETY: `kCFRunLoopDefaultMode` is an immutable CoreFoundation `CFStringRef` global
    // toll-free bridged to `NSDefaultRunLoopMode`.
    let mode = unsafe { NSString::retain_ptr(kCFRunLoopDefaultMode.cast::<AnyObject>()) }
        .expect("kCFRunLoopDefaultMode");
    if let Some(queued) =
        app.next_event_matching_mask(NSEventMask::LeftMouseDown, None, &mode, false)
    {
        if LeftMouseDownInfo::from_event(&queued).is_some_and(|info| dismissed.matches(info)) {
            drop(app.next_event_matching_mask(NSEventMask::LeftMouseDown, None, &mode, true));
        }
        clear_pending_dismiss();
        return;
    }
    arm_dismiss_monitor(dismissed);
}

/// Every item's id, by tag, and the one picked.
#[doc(hidden)] pub struct Picks {
    #[doc(hidden)] pub ids: Vec<String>,
    #[doc(hidden)] pub picked: RefCell<Option<String>>,
}

#[repr(C)]
#[doc(hidden)] pub struct Target {
    #[doc(hidden)] pub _priv: [u8; 0],
    #[doc(hidden)] pub _opaque: UnsafeCell<PhantomData<(*const UnsafeCell<()>, PhantomPinned)>>,
}

// SAFETY: `Target` is a `#[repr(C)]` align-1 zero-sized opaque Objective-C wrapper.
unsafe impl RefType for Target {}
// SAFETY: `Target` represents a live instance of `RunePopupMenuTarget`.
unsafe impl ObjcObject for Target {}

impl Target {
    #[doc(hidden)] pub fn class() -> &'static Class {
        static CLS: OnceLock<&'static Class> = OnceLock::new();
        register_once(&CLS, class!(NSObject), c"RunePopupMenuTarget", |builder| {
            // SAFETY: `_state` holds a `Box<Picks>` raw pointer (`^v`), zero-initialized by `alloc`
            // and reclaimed once in `dealloc`.
            assert!(unsafe { builder.add_ivar::<*mut c_void>(c"_state", c"^v") });
            // SAFETY: function pointer signatures match their Objective-C selector encodings.
            unsafe {
                let pick = mem::transmute::<
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject),
                    Imp,
                >(target_pick);
                let dealloc = mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel), Imp>(
                    target_dealloc,
                );
                assert!(builder.add_method(sel!(runePopupPick:), pick, c"v@:@"));
                assert!(builder.add_method(sel!(dealloc), dealloc, c"v@:"));
            }
        })
    }

    #[doc(hidden)] pub fn new(picks: Picks) -> Retained<Self> {
        let cls = Self::class();
        // SAFETY: `cls` is a registered `NSObject` subclass; `alloc`/`init` returns `+1` or null.
        let raw: *mut AnyObject = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, init]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        let target: Retained<Self> = unsafe { Retained::from_retained(raw.cast::<Self>()) }
            .expect("RunePopupMenuTarget alloc/init returned NULL");
        let boxed = Box::into_raw(Box::new(picks)).cast::<c_void>();
        // SAFETY: `_state` is a registered `*mut c_void` ivar, initially null; `dealloc` frees it once.
        unsafe {
            let slot = ivar_ptr_mut::<*mut c_void>(target.as_ptr().cast::<AnyObject>(), c"_state")
                .expect("missing _state ivar");
            ptr::write(slot, boxed);
        }
        target
    }

    #[doc(hidden)] pub fn ivars(&self) -> &Picks {
        // SAFETY: `_state` is written once in `new` before `self` is exposed and remains immutable
        // until `dealloc` runs after the final release.
        unsafe {
            let slot = ivar_ptr_mut::<*mut c_void>(ptr::from_ref(self).cast_mut().cast(), c"_state")
                .expect("missing _state ivar");
            let raw = ptr::read(slot);
            assert!(!raw.is_null(), "RunePopupMenuTarget _state was null");
            &*raw.cast::<Picks>()
        }
    }

    #[doc(hidden)] pub fn as_any_object(&self) -> &AnyObject {
        // SAFETY: `Self` and `AnyObject` are both align-1 zero-sized opaque Objective-C wrappers.
        unsafe { &*ptr::from_ref(self).cast::<AnyObject>() }
    }
}

#[doc(hidden)] pub unsafe extern "C-unwind" fn target_pick(this: *mut AnyObject, _cmd: Sel, sender: *mut AnyObject) {
    if this.is_null() || sender.is_null() {
        return;
    }
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: AppKit invokes `runePopupPick:` on a live `RunePopupMenuTarget` with a live `NSMenuItem`.
        let (target, sender) =
            unsafe { (&*this.cast::<Target>(), &*sender.cast::<NSMenuItem>()) };
        let tag = sender.tag();
        if let Some(id) = usize::try_from(tag).ok().and_then(|i| target.ivars().ids.get(i)) {
            *target.ivars().picked.borrow_mut() = Some(id.clone());
        }
    }))
    .is_err()
    {
        eprintln!("rune: pop-up menu target panicked");
    }
}

#[doc(hidden)] pub unsafe extern "C-unwind" fn target_dealloc(this: *mut AnyObject, _cmd: Sel) {
    // SAFETY: `dealloc` runs once on a `RunePopupMenuTarget` whose retain count reached zero;
    // null the ivar before dropping `Picks`, then forward to `-[NSObject dealloc]`.
    unsafe {
        if let Some(slot) = ivar_ptr_mut::<*mut c_void>(this, c"_state") {
            let raw = ptr::replace(slot, ptr::null_mut());
            if !raw.is_null() {
                drop(Box::from_raw(raw.cast::<Picks>()));
            }
        }
        let (): () = msg_send_super![this, class!(NSObject), dealloc];
    }
}

/// How AppKit presents an `NSMenu` for a [`Show`] request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Presentation {
    /// Point-anchored context menu (`+[NSMenu popUpContextMenu:withEvent:forView:]`).
    Context,
    /// Element-anchored or item-positioned menu (`-[NSMenu popUpMenuPositioningItem:atLocation:inView:]`).
    Positioned,
}

#[doc(hidden)] pub fn presentation_for(has_element: bool, has_positioned: bool) -> Presentation {
    if !has_element && !has_positioned { Presentation::Context } else { Presentation::Positioned }
}

/// Builds a synthetic `RightMouseDown` event in `NSWindow` coordinates for
/// `+[NSMenu popUpContextMenu:withEvent:forView:]`.
#[doc(hidden)] pub fn context_menu_event(
    view: &NSView,
    at_in_view: NSPoint,
    window_number: isize,
) -> Option<Retained<NSEvent>> {
    if window_number <= 0 || !at_in_view.x.is_finite() || !at_in_view.y.is_finite() {
        return None;
    }
    let location = view.convert_point_to_view(at_in_view, None);
    if !location.x.is_finite() || !location.y.is_finite() {
        return None;
    }
    let now = NSProcessInfo::process_info().system_uptime();
    NSEvent::mouse_event(
        NSEventType::RightMouseDown, location, NSEventModifierFlags::empty(),
        now, window_number, None, 0, 1, 1.0,
    )
}

/// Opens `show` over `window` once the current winit handler returns. The answer lands in
/// `session` and `wake` brings the host to read it. False when the window has no AppKit view.
/// A session cancelled before then never opens; one whose window was hidden by then answers
/// `None`.
#[doc(hidden)] pub fn show(
    window: &Arc<Window>,
    show: Show,
    _dark: bool,
    session: Rc<Session>,
    wake: Option<Waker>,
) -> bool {
    if !NSThread::is_main_thread() {
        return false;
    }
    let Some(view) = crate::platform::macos::content_view(window) else { return false };
    let mut ids = Vec::new();
    collect_ids(&show.menu, &mut ids);
    let target = Target::new(Picks { ids, picked: RefCell::default() });
    let mut positioned = None;
    let menu = build(&show.menu, &target, &mut 0, show.positioned.as_deref(), &mut positioned);
    let owned = OwnedMenu { menu, positioned, target };
    let min_width = show.min_width.max(0.0) as f64;
    // SAFETY: main-thread `NSMenu`; `-setMinimumWidth:` takes `CGFloat` (`f64`).
    unsafe {
        let (): () = msg_send![&owned.menu, setMinimumWidth: min_width];
    }
    // AppKit puts the menu's (or its positioned item's) top left at the point. Right to left it
    // opens leftward from a point and lines up with its anchor's right edge, as a right-to-left
    // localization's menus do.
    let x = match (crate::labels::rtl(), show.element) {
        (false, _) => show.at.0 as f64,
        (true, Some([x, _, w, _])) => {
            // SAFETY: main-thread `NSMenu`; `-size` returns `NSSize`.
            let size: NSSize = unsafe { msg_send![&owned.menu, size] };
            (x + w) as f64 - size.width
        }
        (true, None) => {
            // SAFETY: main-thread `NSMenu`; `-size` returns `NSSize`.
            let size: NSSize = unsafe { msg_send![&owned.menu, size] };
            show.at.0 as f64 - size.width
        }
    };
    let at = NSPoint::new(x, show.at.1 as f64);
    let raw_at = NSPoint::new(f64::from(show.at.0), f64::from(show.at.1));
    let anchor_element = show.element;
    let presentation = presentation_for(anchor_element.is_some(), owned.positioned.is_some());
    crate::platform::macos::run_later("pop-up menu", move || {
        if !NSThread::is_main_thread() {
            return;
        }
        let dismissed = run_menu(owned, &session, wake, |menu, positioned, target| {
            // A close or hide in the same turn as the request, after the host handed it over.
            let Some(win) = view.window().filter(|w| w.is_visible()) else {
                return MenuOutcome { picked: None, dismissed: None };
            };
            let window_number = win.window_number();
            clear_pending_dismiss();
            let open_event = current_left_mouse_down();
            session.tracking(Some(Tracking { menu: menu.clone(), window_number }));
            // Unpositioned point anchors are context menus: `popUpContextMenu` shifts them up
            // near the bottom edge, flips them left near the right edge, and avoids highlighting
            // the first item. Element-anchored and item-positioned menus keep `popUpMenu`.
            let chose = if presentation == Presentation::Context
                && let Some(event) = context_menu_event(&view, raw_at, window_number)
            {
                menu.pop_up_context_menu(&event, &view);
                false
            } else {
                menu.pop_up_menu(positioned, at, Some(&view))
            };
            session.tracking(None);
            let picked = target.ivars().picked.borrow_mut().take();
            if chose && picked.is_none() {
                eprintln!("rune: pop-up menu reported a pick without its action");
            }
            let dismissed = if !chose
                && picked.is_none()
                && let Some(element) = anchor_element
                && let Some(win) = view.window().filter(|w| w.is_visible())
                && win.window_number() > 0
                && let Some(bounds) = AnchorBounds::from_view_rect(&view, element)
            {
                let dismiss_uptime = NSProcessInfo::process_info().system_uptime();
                let current_on_close = current_left_mouse_down();
                Some(DismissedAnchor::new(
                    win.window_number(),
                    bounds,
                    dismiss_uptime,
                    open_event,
                    current_on_close,
                ))
            } else {
                None
            };
            MenuOutcome { picked, dismissed }
        });
        if let Some(dismissed) = dismissed {
            suppress_or_arm_repost(dismissed);
        }
    });
    true
}

/// Keeps `target` alive while `menu`'s items point at it, and clears every item's target and
/// action before either object drops — including on early return when the session was cancelled,
/// during unwind, or if a deferred run-loop block drops without running.
#[doc(hidden)] pub struct OwnedMenu {
    #[doc(hidden)] pub menu: Retained<NSMenu>,
    #[doc(hidden)] pub positioned: Option<Retained<NSMenuItem>>,
    #[doc(hidden)] pub target: Retained<Target>,
}

impl Drop for OwnedMenu {
    fn drop(&mut self) {
        if NSThread::is_main_thread() {
            clear_targets(&self.menu);
        }
    }
}

#[doc(hidden)] pub struct MenuOutcome {
    #[doc(hidden)] pub picked: Option<String>,
    #[doc(hidden)] pub dismissed: Option<DismissedAnchor>,
}

#[doc(hidden)] pub fn run_menu(
    owned: OwnedMenu,
    session: &Session,
    wake: Option<Waker>,
    open: impl FnOnce(&Retained<NSMenu>, Option<&NSMenuItem>, &Target) -> MenuOutcome,
) -> Option<DismissedAnchor> {
    if !session.begin() {
        return None;
    }
    let outcome = open(&owned.menu, owned.positioned.as_deref(), &owned.target);
    drop(owned);
    if session.resolve(outcome.picked, None) {
        if let Some(wake) = wake {
            wake();
        }
        outcome.dismissed
    } else {
        None
    }
}

#[doc(hidden)] pub fn collect_ids(menu: &PopupMenu, ids: &mut Vec<String>) {
    for entry in &menu.entries {
        match entry {
            PopupEntry::Item(item) => ids.push(item.id.clone()),
            PopupEntry::Submenu { menu, .. } => collect_ids(menu, ids),
            PopupEntry::Separator => {}
            _ => {}
        }
    }
}

/// Builds the menu in `collect_ids` order, so an item's tag indexes its id.
#[doc(hidden)] pub fn build(
    menu: &PopupMenu,
    target: &Target,
    tag: &mut isize,
    positioned: Option<&str>,
    found: &mut Option<Retained<NSMenuItem>>,
) -> Retained<NSMenu> {
    // SAFETY: caller guarantees main-thread execution.
    let ns_menu = unsafe { NSMenu::new() };
    let object = target.as_any_object();
    ns_menu.set_autoenables_items(false);
    crate::native_menu::set_layout_direction(&ns_menu);
    for entry in &menu.entries {
        match entry {
            PopupEntry::Item(item) => {
                // SAFETY: main-thread `NSMenuItem`; `show` keeps `target` alive until the menu
                // closes and clears every target in `OwnedMenu::drop`.
                let ns_item = unsafe {
                    NSMenuItem::with_title_action_key_equivalent(
                        &NSString::from_str(&item.title),
                        Some(sel!(runePopupPick:)),
                        &NSString::from_str(""),
                    )
                };
                // SAFETY: `object` implements `runePopupPick:` and outlives this item binding.
                unsafe { ns_item.set_target(Some(object)) };
                ns_item.set_tag(*tag);
                *tag += 1;
                ns_item.set_enabled(item.enabled);
                ns_item.set_state(if item.checked { 1 } else { 0 });
                crate::native_menu::set_key_equivalent(&ns_item, item.key_equivalent.as_ref());
                if let Some(symbol) = &item.symbol {
                    set_symbol(&ns_item, symbol);
                }
                if let Some(badge) = item.badge_text()
                    && !set_badge(&ns_item, badge)
                {
                    let fallback = format_title_with_badge(&item.title, Some(badge));
                    ns_item.set_title(&NSString::from_str(&fallback));
                }
                if positioned == Some(item.id.as_str()) {
                    *found = Some(ns_item.clone());
                }
                ns_menu.add_item(&ns_item);
            }
            PopupEntry::Separator => {
                // SAFETY: caller guarantees main-thread execution.
                let sep = unsafe { NSMenuItem::separator_item() };
                ns_menu.add_item(&sep);
            }
            PopupEntry::Submenu { title, menu, enabled } => {
                let ns_title = NSString::from_str(title);
                let submenu = build(menu, target, tag, None, found);
                submenu.set_title(&ns_title);
                // SAFETY: caller guarantees main-thread execution.
                let ns_item = unsafe { NSMenuItem::new() };
                ns_item.set_title(&ns_title);
                ns_item.set_submenu(Some(&submenu));
                ns_item.set_enabled(*enabled);
                if let Some(badge) = menu.badge_text()
                    && !set_badge(&ns_item, badge)
                {
                    let fallback = format_title_with_badge(title, Some(badge));
                    ns_item.set_title(&NSString::from_str(&fallback));
                }
                ns_menu.add_item(&ns_item);
            }
            _ => {}
        }
    }
    ns_menu
}

/// `NSMenuItemImageVisibilityVisible` from macOS 27's `NSMenuItem.h` (`NS_ENUM(NSInteger, ...)`).
#[doc(hidden)] pub const IMAGE_VISIBILITY_VISIBLE: isize = 1;

/// An SF Symbol image, on macOS 11 and later.
#[doc(hidden)] pub fn set_symbol(item: &NSMenuItem, name: &str) {
    let Some(class) = lookup_class(c"NSImage") else { return };
    let selector = sel!(imageWithSystemSymbolName:accessibilityDescription:);
    // SAFETY: `class` is the live `NSImage` class; `-respondsToSelector:` checks class methods.
    let supports_symbol: BOOL = unsafe { msg_send![class, respondsToSelector: selector] };
    if !from_objc_bool(supports_symbol) {
        return;
    }
    let ns_name = NSString::from_str(name);
    // SAFETY: the class responds to this selector, which takes (NSString*, NSString* nullable)
    // and returns a `+0` autoreleased `NSImage*` or nil; `setImage:` retains it.
    let raw: *mut AnyObject = unsafe {
        msg_send![
            class,
            imageWithSystemSymbolName: ns_name.as_objc_ptr(),
            accessibilityDescription: ptr::null::<AnyObject>()
        ]
    };
    // SAFETY: `raw` is null or a live `NSImage *`.
    let Some(image) = (unsafe { Retained::retain_raw(raw) }) else { return };
    // SAFETY: `item` is a live `NSMenuItem` and `image` is a live `NSImage *`.
    unsafe {
        let (): () = msg_send![item, setImage: image.as_ptr()];
        // From macOS 27, AppKit hides menu item images under the default `.automatic` visibility.
        let set_visibility = sel!(setPreferredImageVisibility:);
        let supports_visibility: BOOL = msg_send![item, respondsToSelector: set_visibility];
        if from_objc_bool(supports_visibility) {
            let (): () = msg_send![item, setPreferredImageVisibility: IMAGE_VISIBILITY_VISIBLE];
        }
    }
}

/// Attaches a native `NSMenuItemBadge` on macOS 14 and later, returning `false` on older macOS
/// (or when AppKit returns `nil`) so callers fall back to `"title (badge)"`.
#[doc(hidden)] pub fn set_badge(item: &NSMenuItem, text: &str) -> bool {
    let Some(class) = lookup_class(c"NSMenuItemBadge") else { return false };
    let init_sel = sel!(initWithString:);
    let set_sel = sel!(setBadge:);
    // SAFETY: `class` is the live `NSMenuItemBadge` class and `item` is a live `NSMenuItem`;
    // both runtime checks guard macOS 14+ availability before invoking either selector.
    let supported = unsafe {
        let has_init: BOOL = msg_send![class, instancesRespondToSelector: init_sel];
        let has_set: BOOL = msg_send![item, respondsToSelector: set_sel];
        from_objc_bool(has_init) && from_objc_bool(has_set)
    };
    if !supported {
        return false;
    }
    let ns_text = NSString::from_str(text);
    // SAFETY: `NSMenuItemBadge` instances respond to `initWithString:` (taking `NSString *` and
    // returning a `+1` retained instance or nil); guard null `alloc` before sending `initWithString:`.
    let raw: *mut AnyObject = unsafe {
        let alloc: *mut AnyObject = msg_send![class, alloc];
        if alloc.is_null() {
            return false;
        }
        msg_send![alloc, initWithString: ns_text.as_objc_ptr()]
    };
    // SAFETY: `raw` is null or a `+1` retained `NSMenuItemBadge *` per the `init` method family.
    let Some(badge) = (unsafe { Retained::from_retained(raw) }) else { return false };
    // SAFETY: `item` is a live `NSMenuItem` verified to respond to `setBadge:` (`@NSCopying`).
    unsafe {
        let (): () = msg_send![item, setBadge: badge.as_ptr()];
    }
    true
}

/// AppKit may keep a closed menu's items alive (autoreleased) after the target is gone.
#[doc(hidden)] pub fn clear_targets(menu: &NSMenu) {
    for i in 0..menu.number_of_items() {
        let Some(item) = menu.item_at_index(i) else { continue };
        // SAFETY: main-thread items of a menu this module built; shared with `native_menu::macos`.
        unsafe { crate::native_menu::macos::clear_item_targets(&item) };
    }
}
