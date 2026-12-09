//! AppKit pop-up menus. winit panics if its handler re-enters, and a menu's tracking loop run
//! inside a handler would hold every Rune frame until it closed. So the menu opens from a
//! run-loop block, after the handler returns: while it tracks, winit's observers (registered
//! for the common modes, which include the tracking mode) keep delivering redraws, display
//! ticks and wakes.

#![allow(unsafe_code)]

use std::{cell::{Cell, RefCell}, ptr::NonNull, rc::Rc, sync::Arc};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel, rc::Retained,
    runtime::{AnyClass, AnyObject}};
use objc2_app_kit::{NSApplication, NSEvent, NSEventMask, NSEventType, NSMenu, NSMenuItem, NSView};
use objc2_foundation::{NSObject, NSPoint, NSProcessInfo, NSString};
use winit::window::Window;

use super::{PopupEntry, PopupMenu, Session, Show};
use crate::runtime::Waker;

pub(super) const SUPPORTED: bool = true;

#[link(name = "Foundation", kind = "framework")]
unsafe extern "C" {
    // SAFETY: `NSDefaultRunLoopMode` is an immutable, non-null global `NSString * const`
    // exported by Foundation (toll-free bridged to `kCFRunLoopDefaultMode`).
    static NSDefaultRunLoopMode: &'static NSString;
}

/// The menu while it tracks, paired with its window number so cancellation clears any pending
/// repost suppression for that window.
pub(super) struct Tracking {
    menu: Retained<NSMenu>,
    window_number: isize,
}

/// Stops the menu's tracking.
pub(super) fn stop(tracking: Tracking) {
    clear_pending_for_window(tracking.window_number);
    tracking.menu.cancelTrackingWithoutAnimation();
}

/// winit's run-loop observers keep running while a menu tracks, so nothing asks for turns.
pub(super) fn start(_turn: Waker) {}

/// An element anchor rectangle projected into `NSWindow` bottom-left point coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
struct AnchorBounds {
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
    /// True when the originating `NSView` is flipped (`top` is `max_y`, `bottom` is `min_y`).
    y_flipped: bool,
}

impl AnchorBounds {
    fn from_corners(top_left: NSPoint, bottom_right: NSPoint, y_flipped: bool) -> Option<Self> {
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

    fn from_view_rect(view: &NSView, rect: [f32; 4]) -> Option<Self> {
        let [x, y, w, h] = rect;
        if ![x, y, w, h].into_iter().all(f32::is_finite) || w <= 0.0 || h <= 0.0 {
            return None;
        }
        let p0 = view.convertPoint_toView(NSPoint::new(f64::from(x), f64::from(y)), None);
        let p1 = view.convertPoint_toView(NSPoint::new(f64::from(x + w), f64::from(y + h)), None);
        Self::from_corners(p0, p1, view.isFlipped())
    }

    /// Half-open hit test matching Rune's view-space `[x, x + w) x [y, y + h)`.
    fn contains(self, x: f64, y: f64) -> bool {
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
struct MouseEventStamp {
    window_number: isize,
    event_number: isize,
    timestamp: f64,
}

/// Snapshot of an AppKit `NSEventType::LeftMouseDown` event for anchor-repost matching.
#[derive(Clone, Copy, Debug, PartialEq)]
struct LeftMouseDownInfo {
    window_number: isize,
    x: f64,
    y: f64,
    timestamp: f64,
    event_number: isize,
}

impl LeftMouseDownInfo {
    fn from_event(event: &NSEvent) -> Option<Self> {
        if event.r#type() != NSEventType::LeftMouseDown {
            return None;
        }
        let loc = event.locationInWindow();
        Some(Self {
            window_number: event.windowNumber(),
            x: loc.x,
            y: loc.y,
            timestamp: event.timestamp(),
            event_number: event.eventNumber(),
        })
    }

    fn stamp(self) -> MouseEventStamp {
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
struct DismissedAnchor {
    window_number: isize,
    bounds: AnchorBounds,
    /// `NSProcessInfo.processInfo.systemUptime` read immediately when `popUpMenuPositioningItem`
    /// returned. The reposted closing click was stamped at or before this instant; any fresh click
    /// made after dismissal (such as after Escape) is stamped strictly after it.
    dismiss_uptime: f64,
    /// Non-zero `NSEvent.eventNumber` of `NSApp.currentEvent` on return when it is a distinct
    /// `LeftMouseDown` on the same window (not the click that opened the menu).
    closing_event_number: Option<isize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RepostDecision {
    /// No pending dismissal exists; pass the event through untouched.
    Idle,
    /// Event is the dismissed menu's reposted anchor click; swallow it and disarm.
    Suppress,
    /// Event belongs to another control, another window, or a fresh click; pass through and disarm.
    PassAndDisarm,
}

impl DismissedAnchor {
    fn new(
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

    fn matches(self, event: LeftMouseDownInfo) -> bool {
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

fn peek_decision(slot: Option<DismissedAnchor>, event: LeftMouseDownInfo) -> RepostDecision {
    match slot {
        None => RepostDecision::Idle,
        Some(dismissed) if dismissed.matches(event) => RepostDecision::Suppress,
        Some(_) => RepostDecision::PassAndDisarm,
    }
}

fn step_decision(slot: &mut Option<DismissedAnchor>, event: LeftMouseDownInfo) -> RepostDecision {
    let decision = peek_decision(*slot, event);
    if decision != RepostDecision::Idle {
        *slot = None;
    }
    decision
}

thread_local! {
    static PENDING_DISMISS: Cell<Option<DismissedAnchor>> = const { Cell::new(None) };
    static MONITOR: RefCell<Option<Retained<AnyObject>>> = const { RefCell::new(None) };
}

fn current_left_mouse_down(mtm: MainThreadMarker) -> Option<MouseEventStamp> {
    let event = NSApplication::sharedApplication(mtm).currentEvent()?;
    LeftMouseDownInfo::from_event(&event).map(LeftMouseDownInfo::stamp)
}

/// Read-only check used by macOS overlay mouse monitors so they never record a phantom press for a
/// reposted `leftMouseDown` that our popup dismiss monitor is about to swallow.
pub(crate) fn will_suppress_left_mouse_down(event: &NSEvent) -> bool {
    if MONITOR.with(|m| m.borrow().is_none()) {
        return false;
    }
    let Some(info) = LeftMouseDownInfo::from_event(event) else { return false };
    PENDING_DISMISS.with(|slot| peek_decision(slot.get(), info) == RepostDecision::Suppress)
}

fn on_local_left_mouse_down(event: &NSEvent) -> bool {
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

fn clear_pending_dismiss() {
    if PENDING_DISMISS.with(|slot| slot.replace(None).is_some()) {
        schedule_unwatch();
    }
}

fn clear_pending_for_window(window_number: isize) {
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

fn schedule_unwatch() {
    if MONITOR.with(|m| m.borrow().is_none()) {
        return;
    }
    crate::platform::macos::run_later("pop-up menu dismiss monitor", unwatch_if_idle);
}

fn unwatch_if_idle() {
    if PENDING_DISMISS.with(Cell::get).is_some() {
        return;
    }
    if let Some(token) = MONITOR.with(|m| m.borrow_mut().take()) {
        // SAFETY: `token` came from `addLocalMonitorForEventsMatchingMask_handler` on the main
        // thread and is removed once here after the monitor callback has returned.
        unsafe { NSEvent::removeMonitor(&token) };
    }
}

fn arm_dismiss_monitor(dismissed: DismissedAnchor) {
    let installed = MONITOR.with(|m| {
        if m.borrow().is_some() {
            return true;
        }
        let handler = block2::RcBlock::new(|event: NonNull<NSEvent>| -> *mut NSEvent {
            let raw = event.as_ptr();
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // SAFETY: AppKit passes a live `NSEvent` pointer to the local monitor on main.
                let ev = unsafe { event.as_ref() };
                if on_local_left_mouse_down(ev) { std::ptr::null_mut() } else { raw }
            }))
            .unwrap_or_else(|_| {
                eprintln!("rune: pop-up menu dismiss monitor panicked");
                raw
            })
        });
        // SAFETY: Main thread; `handler` returns either the incoming `NSEvent` pointer or null,
        // and AppKit retains the block until `unwatch_if_idle` calls `NSEvent::removeMonitor`.
        let token = unsafe {
            NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::LeftMouseDown, &handler)
        };
        let ok = token.is_some();
        *m.borrow_mut() = token;
        ok
    });
    PENDING_DISMISS.with(|slot| slot.set(installed.then_some(dismissed)));
}

/// Drops an already-queued reposted `leftMouseDown` over `dismissed`'s anchor before
/// `[NSApp sendEvent:]` runs, or arms a one-shot local monitor when no `leftMouseDown` is queued
/// yet so a deferred repost is still swallowed while clicks elsewhere pass through untouched.
fn suppress_or_arm_repost(mtm: MainThreadMarker, dismissed: DismissedAnchor) {
    let app = NSApplication::sharedApplication(mtm);
    // SAFETY: `NSDefaultRunLoopMode` is an immutable Foundation global `NSString` constant.
    let mode = unsafe { NSDefaultRunLoopMode };
    if let Some(queued) = app.nextEventMatchingMask_untilDate_inMode_dequeue(
        NSEventMask::LeftMouseDown,
        None,
        mode,
        false,
    ) {
        if LeftMouseDownInfo::from_event(&queued).is_some_and(|info| dismissed.matches(info)) {
            drop(app.nextEventMatchingMask_untilDate_inMode_dequeue(
                NSEventMask::LeftMouseDown,
                None,
                mode,
                true,
            ));
        }
        clear_pending_dismiss();
        return;
    }
    arm_dismiss_monitor(dismissed);
}

/// Every item's id, by tag, and the one picked.
struct Picks { ids: Vec<String>, picked: RefCell<Option<String>> }

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RunePopupMenuTarget"]
    #[ivars = Picks]
    struct Target;

    impl Target {
        #[unsafe(method(runePopupPick:))]
        fn pick(&self, sender: &NSMenuItem) {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let tag = sender.tag();
                if let Some(id) = usize::try_from(tag).ok().and_then(|i| self.ivars().ids.get(i)) {
                    *self.ivars().picked.borrow_mut() = Some(id.clone());
                }
            }))
            .is_err()
            {
                eprintln!("rune: pop-up menu target panicked");
            }
        }
    }
);

/// Opens `show` over `window` once the current winit handler returns. The answer lands in
/// `session` and `wake` brings the host to read it. False when the window has no AppKit view.
/// A session cancelled before then never opens; one whose window was hidden by then answers
/// `None`.
pub(super) fn show(window: &Arc<Window>, show: Show, _dark: bool, session: Rc<Session>, wake: Option<Waker>) -> bool {
    let Some(mtm) = MainThreadMarker::new() else { return false };
    let Some(view) = crate::platform::macos::content_view(window) else { return false };
    let mut ids = Vec::new();
    collect_ids(&show.menu, &mut ids);
    // SAFETY: NSObject initialization follows set_ivars, on the main thread.
    let target: Retained<Target> = unsafe { msg_send![super(mtm.alloc().set_ivars(Picks { ids, picked: RefCell::default() })), init] };
    let mut positioned = None;
    let menu = build(mtm, &show.menu, &target, &mut 0, show.positioned.as_deref(), &mut positioned);
    let owned = OwnedMenu { menu, positioned, target };
    owned.menu.setMinimumWidth(show.min_width.max(0.0) as f64);
    // AppKit puts the menu's (or its positioned item's) top left at the point. Right to left it
    // opens leftward from a point and lines up with its anchor's right edge, as a right-to-left
    // localization's menus do.
    let x = match (crate::labels::rtl(), show.element) {
        (false, _) => show.at.0 as f64,
        (true, Some([x, _, w, _])) => (x + w) as f64 - owned.menu.size().width,
        (true, None) => show.at.0 as f64 - owned.menu.size().width,
    };
    let at = NSPoint::new(x, show.at.1 as f64);
    let anchor_element = show.element;
    crate::platform::macos::run_later("pop-up menu", move || {
        let Some(mtm) = MainThreadMarker::new() else { return };
        let dismissed = run_menu(owned, &session, wake, |menu, positioned, target| {
            // A close or hide in the same turn as the request, after the host handed it over.
            let Some(win) = view.window().filter(|w| w.isVisible()) else {
                return MenuOutcome { picked: None, dismissed: None };
            };
            let window_number = win.windowNumber();
            clear_pending_dismiss();
            let open_event = current_left_mouse_down(mtm);
            session.tracking(Some(Tracking { menu: menu.clone(), window_number }));
            // winit's view is flipped, so `at` is in window points from the top-left, the
            // coordinates Rune lays out in; AppKit maps them through the view to the screen at
            // its backing scale.
            let chose = menu.popUpMenuPositioningItem_atLocation_inView(positioned, at, Some(&view));
            session.tracking(None);
            let picked = target.ivars().picked.borrow_mut().take();
            if chose && picked.is_none() { eprintln!("rune: pop-up menu reported a pick without its action"); }
            let dismissed = if !chose
                && picked.is_none()
                && let Some(element) = anchor_element
                && let Some(win) = view.window().filter(|w| w.isVisible())
                && win.windowNumber() > 0
                && let Some(bounds) = AnchorBounds::from_view_rect(&view, element)
            {
                let dismiss_uptime = NSProcessInfo::processInfo().systemUptime();
                let current_on_close = current_left_mouse_down(mtm);
                Some(DismissedAnchor::new(
                    win.windowNumber(),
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
            suppress_or_arm_repost(mtm, dismissed);
        }
    });
    true
}

/// Keeps `target` alive while `menu`'s items point at it, and clears every item's target and
/// action before either object drops — including on early return when the session was cancelled,
/// during unwind, or if a deferred run-loop block drops without running.
struct OwnedMenu {
    menu: Retained<NSMenu>,
    positioned: Option<Retained<NSMenuItem>>,
    target: Retained<Target>,
}

impl Drop for OwnedMenu {
    fn drop(&mut self) {
        if MainThreadMarker::new().is_some() {
            clear_targets(&self.menu);
        }
    }
}

struct MenuOutcome {
    picked: Option<String>,
    dismissed: Option<DismissedAnchor>,
}

fn run_menu(
    owned: OwnedMenu,
    session: &Session,
    wake: Option<Waker>,
    open: impl FnOnce(&Retained<NSMenu>, Option<&NSMenuItem>, &Target) -> MenuOutcome,
) -> Option<DismissedAnchor> {
    if !session.begin() { return None; }
    let outcome = open(&owned.menu, owned.positioned.as_deref(), &owned.target);
    drop(owned);
    if session.resolve(outcome.picked, None) {
        if let Some(wake) = wake { wake(); }
        outcome.dismissed
    } else {
        None
    }
}

fn collect_ids(menu: &PopupMenu, ids: &mut Vec<String>) {
    for entry in &menu.entries {
        match entry {
            PopupEntry::Item(item) => ids.push(item.id.clone()),
            PopupEntry::Submenu { menu, .. } => collect_ids(menu, ids),
            PopupEntry::Separator => {}
        }
    }
}

/// Builds the menu in `collect_ids` order, so an item's tag indexes its id.
fn build(mtm: MainThreadMarker, menu: &PopupMenu, target: &Target, tag: &mut isize, positioned: Option<&str>,
    found: &mut Option<Retained<NSMenuItem>>) -> Retained<NSMenu> {
    let ns_menu = NSMenu::new(mtm);
    let object: &AnyObject = target;
    // SAFETY: main-thread AppKit objects this function owns. Items don't retain their target;
    // `show` keeps it alive until the menu closes and clears it then.
    unsafe {
        ns_menu.setAutoenablesItems(false);
        crate::native_menu::set_layout_direction(&ns_menu);
        for entry in &menu.entries {
            match entry {
                PopupEntry::Item(item) => {
                    let ns_item = NSMenuItem::initWithTitle_action_keyEquivalent(mtm.alloc(),
                        &NSString::from_str(&item.title), Some(sel!(runePopupPick:)), &NSString::from_str(""));
                    ns_item.setTarget(Some(object));
                    ns_item.setTag(*tag);
                    *tag += 1;
                    ns_item.setEnabled(item.enabled);
                    ns_item.setState(if item.checked { 1 } else { 0 });
                    crate::native_menu::set_key_equivalent(&ns_item, item.key_equivalent.as_ref());
                    if let Some(symbol) = &item.symbol { set_symbol(&ns_item, symbol); }
                    if positioned == Some(item.id.as_str()) { *found = Some(ns_item.clone()); }
                    ns_menu.addItem(&ns_item);
                }
                PopupEntry::Separator => ns_menu.addItem(&NSMenuItem::separatorItem(mtm)),
                PopupEntry::Submenu { title, menu, enabled } => {
                    let title = NSString::from_str(title);
                    let submenu = build(mtm, menu, target, tag, None, found);
                    submenu.setTitle(&title);
                    let ns_item = NSMenuItem::new(mtm);
                    ns_item.setTitle(&title);
                    ns_item.setSubmenu(Some(&submenu));
                    ns_item.setEnabled(*enabled);
                    ns_menu.addItem(&ns_item);
                }
            }
        }
    }
    ns_menu
}

/// `NSMenuItemImageVisibilityVisible` from macOS 27's `NSMenuItem.h` (`NS_ENUM(NSInteger, ...)`).
const IMAGE_VISIBILITY_VISIBLE: isize = 1;

/// An SF Symbol image, on macOS 11 and later.
fn set_symbol(item: &NSMenuItem, name: &str) {
    let Some(class) = AnyClass::get(c"NSImage") else { return };
    let selector = sel!(imageWithSystemSymbolName:accessibilityDescription:);
    if class.class_method(selector).is_none() { return; }
    // SAFETY: the class responds to this selector, which takes (NSString*, NSString* nullable)
    // and returns an autoreleased NSImage* or nil; `setImage:` retains it. On macOS 27+,
    // `respondsToSelector:` guards `setPreferredImageVisibility:`, which takes an `NSInteger`.
    unsafe {
        let image: Option<Retained<AnyObject>> = msg_send![class, imageWithSystemSymbolName: &*NSString::from_str(name),
            accessibilityDescription: std::ptr::null::<NSString>()];
        let Some(image) = image else { return };
        let _: () = msg_send![item, setImage: &*image];
        // From macOS 27, AppKit hides menu item images under the default `.automatic` visibility.
        let set_visibility = sel!(setPreferredImageVisibility:);
        let supports_visibility: bool = msg_send![item, respondsToSelector: set_visibility];
        if supports_visibility {
            let _: () = msg_send![item, setPreferredImageVisibility: IMAGE_VISIBILITY_VISIBLE];
        }
    }
}

/// AppKit may keep a closed menu's items alive (autoreleased) after the target is gone.
fn clear_targets(menu: &NSMenu) {
    for i in 0..menu.numberOfItems() {
        let Some(item) = menu.itemAtIndex(i) else { continue };
        // SAFETY: main-thread items of a menu this module built; shared with `native_menu::macos`.
        unsafe { crate::native_menu::macos::clear_item_targets(&item) };
    }
}

#[cfg(test)]
#[path = "macos_tests.rs"]
mod tests;
