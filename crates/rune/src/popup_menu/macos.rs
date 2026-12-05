//! AppKit pop-up menus. winit panics if its handler re-enters, and a menu's tracking loop run
//! inside a handler would hold every Rune frame until it closed. So the menu opens from a
//! run-loop block, after the handler returns: while it tracks, winit's observers (registered
//! for the common modes, which include the tracking mode) keep delivering redraws, display
//! ticks and wakes.

#![allow(unsafe_code)]

use std::{cell::RefCell, rc::Rc, sync::Arc};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel, rc::Retained,
    runtime::{AnyClass, AnyObject}};
use objc2_app_kit::{NSMenu, NSMenuItem};
use objc2_foundation::{NSObject, NSPoint, NSString};
use winit::window::Window;

use super::{PopupEntry, PopupMenu, Session, Show};
use crate::runtime::Waker;

pub(super) const SUPPORTED: bool = true;

/// The menu while it tracks, to cancel it.
pub(super) type Tracking = Retained<NSMenu>;

/// Stops the menu's tracking.
pub(super) fn stop(menu: Tracking) {
    menu.cancelTrackingWithoutAnimation();
}

/// winit's run-loop observers keep running while a menu tracks, so nothing asks for turns.
pub(super) fn start(_turn: Waker) {}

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
            let tag = sender.tag();
            if let Some(id) = usize::try_from(tag).ok().and_then(|i| self.ivars().ids.get(i)) {
                *self.ivars().picked.borrow_mut() = Some(id.clone());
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
    crate::platform::macos::run_later("pop-up menu", move || {
        run_menu(owned, &session, wake, |menu, positioned, target| {
            // A close or hide in the same turn as the request, after the host handed it over.
            if !view.window().is_some_and(|w| w.isVisible()) { return None; }
            session.tracking(Some(menu.clone()));
            // winit's view is flipped, so `at` is in window points from the top-left, the
            // coordinates Rune lays out in; AppKit maps them through the view to the screen at
            // its backing scale.
            let chose = menu.popUpMenuPositioningItem_atLocation_inView(positioned, at, Some(&view));
            session.tracking(None);
            let picked = target.ivars().picked.borrow_mut().take();
            if chose && picked.is_none() { eprintln!("rune: pop-up menu reported a pick without its action"); }
            picked
        });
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

fn run_menu(
    owned: OwnedMenu,
    session: &Session,
    wake: Option<Waker>,
    open: impl FnOnce(&Retained<NSMenu>, Option<&NSMenuItem>, &Target) -> Option<String>,
) {
    if !session.begin() { return; }
    let picked = open(&owned.menu, owned.positioned.as_deref(), &owned.target);
    drop(owned);
    if session.resolve(picked, None) && let Some(wake) = wake { wake(); }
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

/// `NSMenuItemImageVisibilityVisible` (`NSMenuItem.h`, macOS 27.0+).
///
/// On macOS 27+, AppKit defaults `NSMenuItem.preferredImageVisibility` to `.automatic` (`0`),
/// which hides menu item images unless `.visible` (`1`) is requested.
const MENU_ITEM_IMAGE_VISIBILITY_VISIBLE: isize = 1;

/// Attaches `image` to `item` and requests visible presentation when `item` responds to macOS 27's
/// `setPreferredImageVisibility:`. Earlier macOS versions skip the selector safely.
///
/// # Safety
/// `item` must be a live Objective-C object whose `setImage:` accepts an `NSImage*` (or compatible
/// object reference) and whose optional `setPreferredImageVisibility:` takes `NSInteger` (`isize`).
unsafe fn attach_symbol_image(item: &AnyObject, image: &AnyObject) {
    // SAFETY: caller upholds `item`'s selector contracts; `respondsToSelector:` guards the
    // macOS 27+ property setter so macOS 26 and earlier never receive an unrecognized selector.
    unsafe {
        let _: () = msg_send![item, setImage: image];
        let responds: bool = msg_send![item, respondsToSelector: sel!(setPreferredImageVisibility:)];
        if responds {
            let _: () = msg_send![item, setPreferredImageVisibility: MENU_ITEM_IMAGE_VISIBILITY_VISIBLE];
        }
    }
}

/// An SF Symbol image, on macOS 11 and later.
fn set_symbol(item: &NSMenuItem, name: &str) {
    let Some(class) = AnyClass::get(c"NSImage") else { return };
    let selector = sel!(imageWithSystemSymbolName:accessibilityDescription:);
    if class.class_method(selector).is_none() { return; }
    // SAFETY: the class responds to this selector, which takes (NSString*, NSString* nullable)
    // and returns an autoreleased NSImage* or nil; `NSMenuItem`'s `setImage:` retains it, and
    // on macOS 27+ its `setPreferredImageVisibility:` takes `NSInteger` (`isize`).
    unsafe {
        let image: Option<Retained<AnyObject>> = msg_send![class, imageWithSystemSymbolName: &*NSString::from_str(name),
            accessibilityDescription: std::ptr::null::<NSString>()];
        if let Some(image) = image {
            attach_symbol_image(item, &image);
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
