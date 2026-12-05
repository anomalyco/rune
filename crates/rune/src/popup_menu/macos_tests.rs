use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use objc2::MainThreadMarker;
use objc2_app_kit::NSMenu;

use super::{OwnedMenu, Picks, Target, build, collect_ids, run_menu};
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

#[test]
fn symbol_items_request_visible_image() { crate::testing::on_main(); }

#[allow(unsafe_code)]
fn symbol_items_request_visible_image_on_main(mtm: MainThreadMarker) {
    let spec = PopupMenu::new()
        .item(PopupItem::new("plain", "Plain"))
        .item(PopupItem::new("folder", "Folder").symbol("folder"))
        .submenu("More", PopupMenu::new().item(PopupItem::new("copy", "Copy").symbol("doc.on.doc")));
    let owned = make_owned(mtm, &spec);
    let plain = owned.menu.itemAtIndex(0).expect("plain item");
    let folder = owned.menu.itemAtIndex(1).expect("folder item");
    let sub_item = owned.menu.itemAtIndex(2).expect("submenu item");
    let sub_copy = sub_item.submenu().expect("submenu").itemAtIndex(0).expect("submenu copy item");

    // SAFETY: `image` returns an optional `NSImage` on any macOS version; `respondsToSelector:`
    // guards the macOS 27+ `preferredImageVisibility` getter, which returns an `NSInteger`.
    unsafe {
        let plain_img: Option<objc2::rc::Retained<objc2::runtime::AnyObject>> = objc2::msg_send![&*plain, image];
        let folder_img: Option<objc2::rc::Retained<objc2::runtime::AnyObject>> = objc2::msg_send![&*folder, image];
        let sub_copy_img: Option<objc2::rc::Retained<objc2::runtime::AnyObject>> = objc2::msg_send![&*sub_copy, image];
        assert!(plain_img.is_none(), "item without symbol has no image");
        assert!(folder_img.is_some(), "top-level symbol item gets an NSImage");
        assert!(sub_copy_img.is_some(), "submenu symbol item gets an NSImage");

        let has_visibility: bool = objc2::msg_send![&*folder, respondsToSelector: objc2::sel!(preferredImageVisibility)];
        if has_visibility {
            let plain_vis: isize = objc2::msg_send![&*plain, preferredImageVisibility];
            let folder_vis: isize = objc2::msg_send![&*folder, preferredImageVisibility];
            let sub_copy_vis: isize = objc2::msg_send![&*sub_copy, preferredImageVisibility];
            assert_eq!(plain_vis, 0, "item without symbol keeps default automatic visibility");
            assert_eq!(folder_vis, super::IMAGE_VISIBILITY_VISIBLE, "top-level symbol item requests visible image");
            assert_eq!(sub_copy_vis, super::IMAGE_VISIBILITY_VISIBLE, "submenu symbol item requests visible image");
        }
    }
}

crate::testing::register_main_thread_tests! {
    cancelled_session_still_clears_menu_and_submenu_targets => cancelled_session_still_clears_menu_and_submenu_targets_on_main,
    normal_and_unwinding_sessions_clear_targets_and_resolve_once => normal_and_unwinding_sessions_clear_targets_and_resolve_once_on_main,
    symbol_items_request_visible_image => symbol_items_request_visible_image_on_main,
}
