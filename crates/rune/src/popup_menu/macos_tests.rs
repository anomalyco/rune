use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained, runtime::AnyObject, sel};
use objc2_app_kit::{NSMenu, NSMenuItem};
use objc2_foundation::NSObject;

use super::{
    MENU_ITEM_IMAGE_VISIBILITY_VISIBLE, OwnedMenu, Picks, Target, attach_symbol_image, build,
    collect_ids, run_menu,
};
use crate::popup_menu::{PopupItem, PopupMenu, Session};

fn sample_menu() -> PopupMenu {
    PopupMenu::new()
        .item(PopupItem::new("copy", "Copy"))
        .separator()
        .submenu("More", PopupMenu::new().item(PopupItem::new("share", "Share")))
        .selected("copy")
}

#[allow(unsafe_code)]
fn make_owned(mtm: MainThreadMarker, spec: &PopupMenu) -> OwnedMenu {
    let mut ids = Vec::new();
    collect_ids(spec, &mut ids);
    // SAFETY: NSObject initialization follows set_ivars, on the main thread.
    let target: objc2::rc::Retained<Target> = unsafe {
        objc2::msg_send![super(mtm.alloc().set_ivars(Picks { ids, picked: std::cell::RefCell::default() })), init]
    };
    let mut positioned = None;
    let menu = build(mtm, spec, &target, &mut 0, spec.positioned(), &mut positioned);
    OwnedMenu { menu, positioned, target }
}

fn all_items_cleared(menu: &NSMenu) -> bool {
    for i in 0..menu.numberOfItems() {
        let Some(item) = menu.itemAtIndex(i) else { continue };
        if item.isSeparatorItem() { continue; }
        if let Some(submenu) = item.submenu() {
            if !all_items_cleared(&submenu) { return false; }
        } else if item.target().is_some() || item.action().is_some() {
            return false;
        }
    }
    true
}

#[test]
fn cancelled_session_still_clears_menu_and_submenu_targets() { crate::testing::on_main(); }

/// AppKit menus require the main thread; `on_main` runs this body on it.
fn cancelled_session_still_clears_menu_and_submenu_targets_on_main(mtm: MainThreadMarker) {
    let owned = make_owned(mtm, &sample_menu());
    let menu_ref = owned.menu.clone();
    assert!(!all_items_cleared(&menu_ref), "built menu items initially point at Target");

    let session = Session::default();
    assert!(session.cancel().is_none());
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_ref = wakes.clone();
    run_menu(owned, &session, Some(Arc::new(move || { wakes_ref.fetch_add(1, Ordering::SeqCst); })), |_, _, _| {
        panic!("cancelled session must return early without opening the menu");
    });

    assert!(all_items_cleared(&menu_ref), "early return on !session.begin() must still clear targets on items and submenus");
    assert_eq!(wakes.load(Ordering::SeqCst), 0);
    assert!(session.take_answer().is_none());
}

#[test]
fn normal_and_unwinding_sessions_clear_targets_and_resolve_once() { crate::testing::on_main(); }

fn normal_and_unwinding_sessions_clear_targets_and_resolve_once_on_main(mtm: MainThreadMarker) {
    // Normal path: targets stay wired while open runs, then clear before resolve/wake.
    let owned = make_owned(mtm, &sample_menu());
    let menu_ref = owned.menu.clone();
    let session = Session::default();
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_ref = wakes.clone();
    run_menu(owned, &session, Some(Arc::new(move || { wakes_ref.fetch_add(1, Ordering::SeqCst); })), |menu, positioned, _| {
        assert!(!all_items_cleared(menu), "targets remain wired while the menu tracks");
        assert!(positioned.is_some());
        Some("copy".into())
    });
    assert!(all_items_cleared(&menu_ref), "targets cleared after normal close");
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    assert_eq!(session.take_answer(), Some((Some("copy".into()), None)));

    // Unwind path: targets still clear if open panics.
    let owned = make_owned(mtm, &sample_menu());
    let menu_ref = owned.menu.clone();
    let session = Session::default();
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_menu(owned, &session, None, |_, _, _| panic!("boom"));
    }));
    assert!(res.is_err());
    assert!(all_items_cleared(&menu_ref), "targets must clear on unwind too");
}

#[derive(Default)]
struct RecordedCalls {
    image_ptr: Cell<usize>,
    visibility: Cell<Option<isize>>,
    order: RefCell<Vec<&'static str>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RuneTestModernMenuItem"]
    #[ivars = RecordedCalls]
    struct ModernMenuItem;

    impl ModernMenuItem {
        #[unsafe(method(setImage:))]
        fn set_image(&self, image: &AnyObject) {
            self.ivars().image_ptr.set(image as *const AnyObject as usize);
            self.ivars().order.borrow_mut().push("setImage:");
        }

        #[unsafe(method(setPreferredImageVisibility:))]
        fn set_preferred_image_visibility(&self, visibility: isize) {
            self.ivars().visibility.set(Some(visibility));
            self.ivars().order.borrow_mut().push("setPreferredImageVisibility:");
        }
    }
);

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RuneTestLegacyMenuItem"]
    #[ivars = RecordedCalls]
    struct LegacyMenuItem;

    impl LegacyMenuItem {
        #[unsafe(method(setImage:))]
        fn set_image(&self, image: &AnyObject) {
            self.ivars().image_ptr.set(image as *const AnyObject as usize);
            self.ivars().order.borrow_mut().push("setImage:");
        }
    }
);

#[test]
fn attach_symbol_image_sets_visibility_only_when_selector_exists() { crate::testing::on_main(); }

#[allow(unsafe_code)]
fn attach_symbol_image_sets_visibility_only_when_selector_exists_on_main(mtm: MainThreadMarker) {
    let fake_image = NSObject::new();
    let fake_image_obj: &AnyObject = &fake_image;
    let expected_ptr = fake_image_obj as *const AnyObject as usize;

    // SAFETY: `NSObject` initialization follows `set_ivars`, on the main thread.
    let modern: Retained<ModernMenuItem> = unsafe {
        msg_send![super(mtm.alloc::<ModernMenuItem>().set_ivars(RecordedCalls::default())), init]
    };
    // SAFETY: `ModernMenuItem` implements `setImage:` and `setPreferredImageVisibility:`.
    unsafe { attach_symbol_image(&modern, fake_image_obj) };
    assert_eq!(modern.ivars().image_ptr.get(), expected_ptr);
    assert_eq!(modern.ivars().visibility.get(), Some(MENU_ITEM_IMAGE_VISIBILITY_VISIBLE));
    assert_eq!(modern.ivars().order.borrow().as_slice(), &["setImage:", "setPreferredImageVisibility:"]);

    // SAFETY: `NSObject` initialization follows `set_ivars`, on the main thread.
    let legacy: Retained<LegacyMenuItem> = unsafe {
        msg_send![super(mtm.alloc::<LegacyMenuItem>().set_ivars(RecordedCalls::default())), init]
    };
    // SAFETY: `LegacyMenuItem` implements `setImage:` and omits `setPreferredImageVisibility:`.
    unsafe { attach_symbol_image(&legacy, fake_image_obj) };
    assert_eq!(legacy.ivars().image_ptr.get(), expected_ptr);
    assert_eq!(legacy.ivars().visibility.get(), None);
    assert_eq!(legacy.ivars().order.borrow().as_slice(), &["setImage:"]);
}

#[test]
fn symbol_items_attach_image_and_request_visibility_when_supported() { crate::testing::on_main(); }

#[allow(unsafe_code)]
fn symbol_items_attach_image_and_request_visibility_when_supported_on_main(mtm: MainThreadMarker) {
    let spec = PopupMenu::new()
        .item(PopupItem::new("open", "Open").symbol("folder"))
        .item(PopupItem::new("plain", "Plain"))
        .item(PopupItem::new("missing", "Missing").symbol("rune.nonexistent.symbol.3852"))
        .submenu("More", PopupMenu::new().item(PopupItem::new("sub", "Sub").symbol("doc")));
    let owned = make_owned(mtm, &spec);

    let item_image = |item: &NSMenuItem| -> Option<Retained<AnyObject>> {
        // SAFETY: `item` is a live main-thread `NSMenuItem`; `image` returns `NSImage*` or nil.
        unsafe { msg_send![item, image] }
    };
    let item_visibility = |item: &NSMenuItem| -> Option<isize> {
        // SAFETY: `respondsToSelector:` guards macOS 27's `preferredImageVisibility` getter.
        unsafe {
            let responds: bool = msg_send![item, respondsToSelector: sel!(preferredImageVisibility)];
            if responds {
                let vis: isize = msg_send![item, preferredImageVisibility];
                Some(vis)
            } else {
                None
            }
        }
    };

    let open = owned.menu.itemAtIndex(0).expect("open item");
    let plain = owned.menu.itemAtIndex(1).expect("plain item");
    let missing = owned.menu.itemAtIndex(2).expect("missing item");
    let more = owned.menu.itemAtIndex(3).expect("more submenu item");
    let submenu = more.submenu().expect("more submenu");
    let sub = submenu.itemAtIndex(0).expect("sub item");

    assert!(item_image(&open).is_some(), "top-level symbol item resolves SF Symbol");
    assert!(item_image(&sub).is_some(), "submenu symbol item resolves SF Symbol");
    assert!(item_image(&plain).is_none(), "item without symbol has no image");
    assert!(item_image(&missing).is_none(), "unknown symbol name leaves image unset");

    if let Some(vis) = item_visibility(&open) {
        assert_eq!(vis, MENU_ITEM_IMAGE_VISIBILITY_VISIBLE, "macOS 27+ top-level symbol requests .visible");
        assert_eq!(
            item_visibility(&sub),
            Some(MENU_ITEM_IMAGE_VISIBILITY_VISIBLE),
            "macOS 27+ submenu symbol requests .visible",
        );
        assert_eq!(item_visibility(&plain), Some(0), "item without symbol keeps .automatic");
        assert_eq!(item_visibility(&missing), Some(0), "unresolved symbol keeps .automatic");
    }
}

crate::testing::register_main_thread_tests! {
    cancelled_session_still_clears_menu_and_submenu_targets => cancelled_session_still_clears_menu_and_submenu_targets_on_main,
    normal_and_unwinding_sessions_clear_targets_and_resolve_once => normal_and_unwinding_sessions_clear_targets_and_resolve_once_on_main,
    attach_symbol_image_sets_visibility_only_when_selector_exists => attach_symbol_image_sets_visibility_only_when_selector_exists_on_main,
    symbol_items_attach_image_and_request_visibility_when_supported => symbol_items_attach_image_and_request_visibility_when_supported_on_main,
}
