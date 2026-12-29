#![allow(unsafe_code)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use std::ptr;

use rune_objc::app_kit::{NSEvent, NSEventModifierFlags, NSEventType, NSMenu, NSView};
use rune_objc::{
    AnyObject, BOOL, NSPoint, NSRect, NSSize, Retained, Sel, class, from_objc_bool, msg_send, sel,
};

use super::{
    AnchorBounds, DismissedAnchor, LeftMouseDownInfo, MenuOutcome, MouseEventStamp, OwnedMenu,
    PENDING_DISMISS, Picks, Presentation, RepostDecision, Target, build, clear_pending_for_window,
    collect_ids, context_menu_event, on_local_left_mouse_down, peek_decision, presentation_for,
    run_menu, step_decision, will_suppress_left_mouse_down,
};
use crate::popup_menu::{PopupItem, PopupMenu, Session};

fn sample_menu() -> PopupMenu {
    PopupMenu::new()
        .item(PopupItem::new("copy", "Copy"))
        .separator()
        .submenu("More", PopupMenu::new().item(PopupItem::new("share", "Share")))
        .selected("copy")
}

fn make_owned(spec: &PopupMenu) -> OwnedMenu {
    let mut ids = Vec::new();
    collect_ids(spec, &mut ids);
    let target = Target::new(Picks { ids, picked: std::cell::RefCell::default() });
    let mut positioned = None;
    let menu = build(spec, &target, &mut 0, spec.positioned(), &mut positioned);
    OwnedMenu { menu, positioned, target }
}

fn all_items_cleared(menu: &NSMenu) -> bool {
    for i in 0..menu.number_of_items() {
        let Some(item) = menu.item_at_index(i) else { continue };
        if item.is_separator_item() { continue; }
        if let Some(submenu) = item.submenu() {
            if !all_items_cleared(&submenu) { return false; }
        } else {
            // SAFETY: main-thread `NSMenuItem`; `-target` and `-action` return nullable pointers/SEL.
            let (target, action): (*mut AnyObject, Option<Sel>) =
                unsafe { (msg_send![&item, target], msg_send![&item, action]) };
            if !target.is_null() || action.is_some() {
                return false;
            }
        }
    }
    true
}

fn sample_flipped_bounds() -> AnchorBounds {
    // View height 200, flipped anchor [40, 30, 80, 20] -> window x in [40, 120), y in (150, 170].
    AnchorBounds::from_corners(NSPoint::new(40.0, 170.0), NSPoint::new(120.0, 150.0), true)
        .expect("valid anchor bounds")
}

#[test]
fn anchor_bounds_half_open_matches_flipped_and_unflipped_views() {
    let flipped = sample_flipped_bounds();
    assert!(flipped.contains(80.0, 160.0), "interior point hits flipped anchor");
    assert!(flipped.contains(40.0, 170.0), "top-left corner hits flipped anchor");
    assert!(!flipped.contains(120.0, 160.0), "right edge belongs to adjacent control");
    assert!(!flipped.contains(80.0, 150.0), "bottom edge belongs to adjacent control");
    assert!(!flipped.contains(f64::NAN, 160.0), "non-finite x misses");
    assert!(!flipped.contains(80.0, f64::INFINITY), "non-finite y misses");

    let unflipped = AnchorBounds::from_corners(NSPoint::new(40.0, 30.0), NSPoint::new(120.0, 50.0), false)
        .expect("valid unflipped bounds");
    assert!(unflipped.contains(40.0, 30.0), "bottom-left corner hits unflipped anchor");
    assert!(!unflipped.contains(120.0, 40.0), "right edge excluded");
    assert!(!unflipped.contains(80.0, 50.0), "top edge excluded");

    assert!(AnchorBounds::from_corners(NSPoint::new(10.0, 10.0), NSPoint::new(10.0, 30.0), true).is_none());
    assert!(AnchorBounds::from_corners(NSPoint::new(10.0, 10.0), NSPoint::new(30.0, 10.0), true).is_none());
    assert!(AnchorBounds::from_corners(NSPoint::new(f64::NAN, 10.0), NSPoint::new(30.0, 30.0), true).is_none());
}

#[test]
fn dismissed_anchor_suppresses_reposted_left_mouse_down_once_and_passes_subsequent_clicks() {
    let bounds = sample_flipped_bounds();
    let open = Some(MouseEventStamp { window_number: 7, event_number: 42, timestamp: 100.0 });
    let dismissed = DismissedAnchor::new(7, bounds, 101.505, open, None);
    let mut slot = Some(dismissed);

    let repost = LeftMouseDownInfo {
        window_number: 7,
        x: 60.0,
        y: 160.0,
        timestamp: 101.500,
        event_number: 43,
    };
    assert_eq!(peek_decision(slot, repost), RepostDecision::Suppress);
    assert!(slot.is_some(), "peek must not disarm the pending suppression");
    assert_eq!(step_decision(&mut slot, repost), RepostDecision::Suppress);
    assert!(slot.is_none(), "suppression is strictly one-shot");
    assert_eq!(step_decision(&mut slot, repost), RepostDecision::Idle, "repeat after disarm passes through");

    // Distinct non-zero closing event number matches even if synthetic timestamp is 0.0.
    let close = Some(MouseEventStamp { window_number: 7, event_number: 99, timestamp: 0.0 });
    let mut exact_slot = Some(DismissedAnchor::new(7, bounds, 101.505, open, close));
    assert_eq!(
        step_decision(
            &mut exact_slot,
            LeftMouseDownInfo { window_number: 7, x: 60.0, y: 160.0, timestamp: 0.0, event_number: 99 },
        ),
        RepostDecision::Suppress,
    );

    // Stale opening event echoed as `currentEvent` on close must not become `closing_event_number`.
    let stale = DismissedAnchor::new(7, bounds, 101.505, open, open);
    assert_eq!(stale.closing_event_number, None);
    let mut stale_slot = Some(stale);
    assert_eq!(
        step_decision(
            &mut stale_slot,
            LeftMouseDownInfo { window_number: 7, x: 60.0, y: 160.0, timestamp: 0.0, event_number: 42 },
        ),
        RepostDecision::PassAndDisarm,
    );

    // Synthetic eventNumber == 0 never sets `closing_event_number`.
    let zero_num = Some(MouseEventStamp { window_number: 7, event_number: 0, timestamp: 101.5 });
    assert_eq!(DismissedAnchor::new(7, bounds, 101.505, None, zero_num).closing_event_number, None);
}

#[test]
fn dismissed_anchor_passes_and_disarms_on_outside_other_window_or_newer_click() {
    let bounds = sample_flipped_bounds();
    let dismissed = DismissedAnchor::new(7, bounds, 101.505, None, None);

    // Clicking another control/button/text field outside the anchor passes through immediately.
    let mut slot = Some(dismissed);
    let outside = LeftMouseDownInfo { window_number: 7, x: 180.0, y: 160.0, timestamp: 101.500, event_number: 44 };
    assert_eq!(step_decision(&mut slot, outside), RepostDecision::PassAndDisarm);
    assert!(slot.is_none());

    // Clicking identical coordinates in a different window passes through.
    let mut slot = Some(dismissed);
    let other_window = LeftMouseDownInfo { window_number: 8, x: 60.0, y: 160.0, timestamp: 101.500, event_number: 45 };
    assert_eq!(step_decision(&mut slot, other_window), RepostDecision::PassAndDisarm);
    assert!(slot.is_none());

    // A fresh click on the anchor right after Escape dismissal (timestamp > dismiss_uptime) reopens immediately.
    let mut slot = Some(dismissed);
    let fresh_click = LeftMouseDownInfo { window_number: 7, x: 60.0, y: 160.0, timestamp: 101.506, event_number: 46 };
    assert_eq!(step_decision(&mut slot, fresh_click), RepostDecision::PassAndDisarm);
    assert!(slot.is_none());

    // Zero or non-finite timestamps without a matching closing event number pass through.
    for bad_ts in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        let mut slot = Some(dismissed);
        let ev = LeftMouseDownInfo { window_number: 7, x: 60.0, y: 160.0, timestamp: bad_ts, event_number: 0 };
        assert_eq!(step_decision(&mut slot, ev), RepostDecision::PassAndDisarm);
        assert!(slot.is_none());
    }
}

#[test]
fn cancelled_session_still_clears_menu_and_submenu_targets() { crate::testing::on_main(); }

/// AppKit menus require the main thread; `on_main` runs this body on it.
fn cancelled_session_still_clears_menu_and_submenu_targets_on_main(_mtm: crate::testing::MainThreadMarker) {
    let owned = make_owned(&sample_menu());
    let menu_ref = owned.menu.clone();
    assert!(!all_items_cleared(&menu_ref), "built menu items initially point at Target");

    let session = Session::default();
    assert!(session.cancel().is_none());
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_ref = wakes.clone();
    let dismissed = run_menu(owned, &session, Some(Arc::new(move || { wakes_ref.fetch_add(1, Ordering::SeqCst); })), |_, _, _| {
        panic!("cancelled session must return early without opening the menu");
    });

    assert!(dismissed.is_none());
    assert!(all_items_cleared(&menu_ref), "early return on !session.begin() must still clear targets on items and submenus");
    assert_eq!(wakes.load(Ordering::SeqCst), 0);
    assert!(session.take_answer().is_none());
}

#[test]
fn normal_and_unwinding_sessions_clear_targets_and_resolve_once() { crate::testing::on_main(); }

fn normal_and_unwinding_sessions_clear_targets_and_resolve_once_on_main(_mtm: crate::testing::MainThreadMarker) {
    // Normal path: targets stay wired while open runs, then clear before resolve/wake.
    let owned = make_owned(&sample_menu());
    let menu_ref = owned.menu.clone();
    let session = Session::default();
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_ref = wakes.clone();
    let dismissed = run_menu(owned, &session, Some(Arc::new(move || { wakes_ref.fetch_add(1, Ordering::SeqCst); })), |menu, positioned, _| {
        assert!(!all_items_cleared(menu), "targets remain wired while the menu tracks");
        assert!(positioned.is_some());
        MenuOutcome { picked: Some("copy".into()), dismissed: None }
    });
    assert!(dismissed.is_none());
    assert!(all_items_cleared(&menu_ref), "targets cleared after normal close");
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    assert_eq!(session.take_answer(), Some((Some("copy".into()), None)));

    // Unwind path: targets still clear if open panics.
    let owned = make_owned(&sample_menu());
    let menu_ref = owned.menu.clone();
    let session = Session::default();
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = run_menu(owned, &session, None, |_, _, _| panic!("boom"));
    }));
    assert!(res.is_err());
    assert!(all_items_cleared(&menu_ref), "targets must clear on unwind too");
}

#[test]
fn run_menu_returns_dismissed_anchor_only_when_resolved_unpicked() { crate::testing::on_main(); }

fn run_menu_returns_dismissed_anchor_only_when_resolved_unpicked_on_main(_mtm: crate::testing::MainThreadMarker) {
    let expected = DismissedAnchor::new(11, sample_flipped_bounds(), 50.0, None, None);

    // Dismissed while active -> returns anchor suppression and wakes once.
    let owned = make_owned(&sample_menu());
    let session = Session::default();
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_ref = wakes.clone();
    let got = run_menu(
        owned,
        &session,
        Some(Arc::new(move || { wakes_ref.fetch_add(1, Ordering::SeqCst); })),
        |_, _, _| MenuOutcome { picked: None, dismissed: Some(expected) },
    );
    assert_eq!(got, Some(expected));
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    assert_eq!(session.take_answer(), Some((None, None)));

    // Cancelled mid-tracking -> suppresses nothing and does not wake.
    let owned = make_owned(&sample_menu());
    let session = Session::default();
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_ref = wakes.clone();
    let got = run_menu(
        owned,
        &session,
        Some(Arc::new(move || { wakes_ref.fetch_add(1, Ordering::SeqCst); })),
        |_, _, _| {
            assert!(session.cancel().is_none());
            MenuOutcome { picked: None, dismissed: Some(expected) }
        },
    );
    assert_eq!(got, None, "cancelled menu must not arm repost suppression");
    assert_eq!(wakes.load(Ordering::SeqCst), 0);
}

#[test]
fn synthetic_nsevent_repost_info_and_local_handler_disarm_cleanly() { crate::testing::on_main(); }

fn synthetic_nsevent_repost_info_and_local_handler_disarm_cleanly_on_main(_mtm: crate::testing::MainThreadMarker) {
    let mk = |ty: NSEventType, x: f64, y: f64, time: f64, win: isize, num: isize| -> Retained<NSEvent> {
        let pressure: f32 = if ty == NSEventType::LeftMouseDown { 1.0 } else { 0.0 };
        // SAFETY: all 9 arguments match `+[NSEvent mouseEventWithType:...]` ABI; returns `+0` or null.
        let raw: *mut NSEvent = unsafe {
            msg_send![
                class!(NSEvent),
                mouseEventWithType: ty,
                location: NSPoint::new(x, y),
                modifierFlags: NSEventModifierFlags::empty(),
                timestamp: time,
                windowNumber: win,
                context: ptr::null::<AnyObject>(),
                eventNumber: num,
                clickCount: 1isize,
                pressure: pressure
            ]
        };
        // SAFETY: `raw` is null or a live `NSEvent *`.
        unsafe { Retained::retain_raw(raw) }.expect("synthetic NSEvent")
    };

    let up = mk(NSEventType::LeftMouseUp, 60.0, 160.0, 10.0, 7, 1);
    let right = mk(NSEventType::RightMouseDown, 60.0, 160.0, 10.0, 7, 2);
    let down_anchor = mk(NSEventType::LeftMouseDown, 60.0, 160.0, 10.0, 7, 3);
    let down_outside = mk(NSEventType::LeftMouseDown, 180.0, 160.0, 10.0, 7, 4);

    assert!(LeftMouseDownInfo::from_event(&up).is_none());
    assert!(LeftMouseDownInfo::from_event(&right).is_none());
    let info = LeftMouseDownInfo::from_event(&down_anchor).expect("LeftMouseDown extracted");
    assert_eq!(info, LeftMouseDownInfo { window_number: 7, x: 60.0, y: 160.0, timestamp: 10.0, event_number: 3 });

    let dismissed = DismissedAnchor::new(7, sample_flipped_bounds(), 10.05, None, None);
    PENDING_DISMISS.with(|slot| slot.set(Some(dismissed)));

    // Without an active local monitor, the overlay read-only guard stays false so no press is dropped.
    assert!(!will_suppress_left_mouse_down(&down_anchor));

    // Non-LeftMouseDown events pass through without disarming PENDING_DISMISS.
    assert!(!on_local_left_mouse_down(&up));
    assert!(!on_local_left_mouse_down(&right));
    assert_eq!(PENDING_DISMISS.with(std::cell::Cell::get), Some(dismissed));

    // Reposted click inside anchor is swallowed once and disarms.
    assert!(on_local_left_mouse_down(&down_anchor));
    assert_eq!(PENDING_DISMISS.with(std::cell::Cell::get), None);
    assert!(!on_local_left_mouse_down(&down_anchor), "already disarmed");

    // Reposted click outside anchor passes through and disarms.
    PENDING_DISMISS.with(|slot| slot.set(Some(dismissed)));
    assert!(!on_local_left_mouse_down(&down_outside));
    assert_eq!(PENDING_DISMISS.with(std::cell::Cell::get), None);

    // Per-window cancellation only clears matching window entries.
    PENDING_DISMISS.with(|slot| slot.set(Some(dismissed)));
    clear_pending_for_window(99);
    assert_eq!(PENDING_DISMISS.with(std::cell::Cell::get), Some(dismissed));
    clear_pending_for_window(7);
    assert_eq!(PENDING_DISMISS.with(std::cell::Cell::get), None);

    // Real headless NSView coordinate projection and degenerate rect rejection.
    // SAFETY: `on_main` runs this body on the macOS main thread.
    let view = unsafe {
        NSView::with_frame(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(200.0, 120.0)))
    };
    let projected = AnchorBounds::from_view_rect(&view, [20.0, 10.0, 50.0, 24.0]).expect("valid rect");
    assert!(projected.contains(20.0, 10.0));
    assert!(!projected.contains(70.0, 10.0));
    assert!(AnchorBounds::from_view_rect(&view, [20.0, 10.0, 0.0, 24.0]).is_none());
    assert!(AnchorBounds::from_view_rect(&view, [f32::NAN, 10.0, 50.0, 24.0]).is_none());
}

#[test]
fn symbol_items_request_visible_image() { crate::testing::on_main(); }

fn symbol_items_request_visible_image_on_main(_mtm: crate::testing::MainThreadMarker) {
    let spec = PopupMenu::new()
        .item(PopupItem::new("plain", "Plain"))
        .item(PopupItem::new("folder", "Folder").symbol("folder"))
        .submenu("More", PopupMenu::new().item(PopupItem::new("copy", "Copy").symbol("doc.on.doc")));
    let owned = make_owned(&spec);
    let plain = owned.menu.item_at_index(0).expect("plain item");
    let folder = owned.menu.item_at_index(1).expect("folder item");
    let sub_item = owned.menu.item_at_index(2).expect("submenu item");
    let sub_copy = sub_item.submenu().expect("submenu").item_at_index(0).expect("submenu copy item");

    // SAFETY: `image` returns a nullable `NSImage *` on any macOS version; `respondsToSelector:`
    // guards the macOS 27+ `preferredImageVisibility` getter, which returns an `NSInteger`.
    unsafe {
        let plain_img: *mut AnyObject = msg_send![&plain, image];
        let folder_img: *mut AnyObject = msg_send![&folder, image];
        let sub_copy_img: *mut AnyObject = msg_send![&sub_copy, image];
        assert!(plain_img.is_null(), "item without symbol has no image");
        assert!(!folder_img.is_null(), "top-level symbol item gets an NSImage");
        assert!(!sub_copy_img.is_null(), "submenu symbol item gets an NSImage");

        let has_visibility: BOOL = msg_send![&folder, respondsToSelector: sel!(preferredImageVisibility)];
        if from_objc_bool(has_visibility) {
            let plain_vis: isize = msg_send![&plain, preferredImageVisibility];
            let folder_vis: isize = msg_send![&folder, preferredImageVisibility];
            let sub_copy_vis: isize = msg_send![&sub_copy, preferredImageVisibility];
            assert_eq!(plain_vis, 0, "item without symbol keeps default automatic visibility");
            assert_eq!(folder_vis, super::IMAGE_VISIBILITY_VISIBLE, "top-level symbol item requests visible image");
            assert_eq!(sub_copy_vis, super::IMAGE_VISIBILITY_VISIBLE, "submenu symbol item requests visible image");
        }
    }
}

#[test]
fn badge_items_attach_native_badge_or_fallback_title() { crate::testing::on_main(); }

fn badge_items_attach_native_badge_or_fallback_title_on_main(_mtm: crate::testing::MainThreadMarker) {
    let spec = PopupMenu::new()
        .item(PopupItem::new("plain", "Plain"))
        .item(PopupItem::new("empty", "Empty").badge(""))
        .item(PopupItem::new("host", "prod-db").badge("offline"));
    let owned = make_owned(&spec);
    let plain = owned.menu.item_at_index(0).expect("plain item");
    let empty = owned.menu.item_at_index(1).expect("empty badge item");
    let host = owned.menu.item_at_index(2).expect("badged item");

    assert_eq!(plain.title().to_string(), "Plain");
    assert_eq!(empty.title().to_string(), "Empty");
    // SAFETY: `respondsToSelector:` guards macOS 14+ `NSMenuItem.badge` and
    // `NSMenuItemBadge.stringValue` on live AppKit instances.
    unsafe {
        let has_badge: BOOL = msg_send![&host, respondsToSelector: sel!(badge)];
        if from_objc_bool(has_badge) && rune_objc::lookup_class(c"NSMenuItemBadge").is_some() {
            let plain_badge: *mut AnyObject = msg_send![&plain, badge];
            let empty_badge: *mut AnyObject = msg_send![&empty, badge];
            let host_badge: *mut AnyObject = msg_send![&host, badge];
            assert!(plain_badge.is_null(), "item without badge has no NSMenuItemBadge");
            assert!(empty_badge.is_null(), "empty badge does not attach an NSMenuItemBadge");
            assert!(!host_badge.is_null(), "badged item attaches an NSMenuItemBadge");
            let raw_str: *const AnyObject = msg_send![host_badge, stringValue];
            let badge_str = rune_objc::NSString::retain_ptr(raw_str).expect("badge stringValue");
            assert_eq!(badge_str.to_string(), "offline");
            assert_eq!(host.title().to_string(), "prod-db");
        } else {
            assert_eq!(host.title().to_string(), "prod-db (offline)");
        }
    }
}

#[test]
fn presentation_uses_context_menu_only_for_unpositioned_point_anchors() {
    assert_eq!(presentation_for(false, false), Presentation::Context);
    assert_eq!(presentation_for(true, false), Presentation::Positioned);
    assert_eq!(presentation_for(true, true), Presentation::Positioned);
    assert_eq!(presentation_for(false, true), Presentation::Positioned);
}

unsafe extern "C-unwind" fn test_view_is_flipped(_this: *mut AnyObject, _cmd: Sel) -> BOOL {
    rune_objc::objc_bool(true)
}

fn flipped_test_view(frame: NSRect) -> Retained<NSView> {
    static CLS: std::sync::OnceLock<&'static rune_objc::Class> = std::sync::OnceLock::new();
    let cls = rune_objc::register_once(&CLS, class!(NSView), c"RunePopupMenuFlippedTestView", |builder| {
        let types = if cfg!(target_arch = "aarch64") { c"B@:" } else { c"c@:" };
        // SAFETY: `test_view_is_flipped` matches `-[NSView isFlipped]` ABI on arm64 and x86_64.
        unsafe {
            let imp = std::mem::transmute::<
                unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL,
                rune_objc::Imp,
            >(test_view_is_flipped);
            assert!(builder.add_method(sel!(isFlipped), imp, types));
        }
    });
    // SAFETY: main-thread `NSView` subclass `alloc`/`initWithFrame:` returns `+1` or null.
    let raw: *mut NSView = unsafe {
        let alloc: *mut AnyObject = msg_send![cls, alloc];
        msg_send![alloc, initWithFrame: frame]
    };
    // SAFETY: `raw` is `+1` retained per the `init` method family.
    unsafe { Retained::from_retained(raw) }.expect("flipped test NSView")
}

#[test]
fn context_menu_event_converts_view_points_and_rejects_invalid_inputs() {
    crate::testing::on_main();
}

fn context_menu_event_converts_view_points_and_rejects_invalid_inputs_on_main(
    _mtm: crate::testing::MainThreadMarker,
) {
    let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(200.0, 120.0));
    // SAFETY: `on_main` runs this body on the macOS main thread.
    let root = unsafe { NSView::with_frame(frame) };
    let unflipped = context_menu_event(&root, NSPoint::new(40.0, 30.0), 7)
        .expect("valid unflipped context menu event");
    assert_eq!(unflipped.event_type(), NSEventType::RightMouseDown);
    assert_eq!(unflipped.window_number(), 7);
    assert_eq!(unflipped.location_in_window(), NSPoint::new(40.0, 30.0));
    assert_eq!(unflipped.click_count(), Some(1));
    assert_eq!(unflipped.modifier_flags(), NSEventModifierFlags::empty());
    assert!(unflipped.timestamp() > 0.0);

    // Flipped view inside an unflipped root converts top-left y=30 to bottom-left y=90.
    let flipped = flipped_test_view(frame);
    // SAFETY: both `root` and `flipped` are live main-thread `NSView` instances.
    unsafe {
        let (): () = msg_send![&root, addSubview: flipped.as_objc_ptr()];
    }
    assert!(flipped.is_flipped());
    let flipped_ev = context_menu_event(&flipped, NSPoint::new(40.0, 30.0), 7)
        .expect("valid flipped context menu event");
    assert_eq!(flipped_ev.location_in_window(), NSPoint::new(40.0, 90.0));

    // Reject non-positive window numbers and non-finite coordinates.
    assert!(context_menu_event(&root, NSPoint::new(40.0, 30.0), 0).is_none());
    assert!(context_menu_event(&root, NSPoint::new(40.0, 30.0), -1).is_none());
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(context_menu_event(&root, NSPoint::new(bad, 30.0), 7).is_none());
        assert!(context_menu_event(&root, NSPoint::new(40.0, bad), 7).is_none());
    }

    // `NSEvent::mouse_event` rejects non-mouse event kinds.
    for non_mouse in [NSEventType::KeyDown, NSEventType::ApplicationDefined] {
        assert!(
            NSEvent::mouse_event(
                non_mouse,
                NSPoint::new(10.0, 10.0),
                NSEventModifierFlags::empty(),
                1.0,
                7,
                None,
                0,
                1,
                0.0,
            )
            .is_none()
        );
    }
}

crate::testing::register_main_thread_tests! {
    cancelled_session_still_clears_menu_and_submenu_targets => cancelled_session_still_clears_menu_and_submenu_targets_on_main,
    normal_and_unwinding_sessions_clear_targets_and_resolve_once => normal_and_unwinding_sessions_clear_targets_and_resolve_once_on_main,
    run_menu_returns_dismissed_anchor_only_when_resolved_unpicked => run_menu_returns_dismissed_anchor_only_when_resolved_unpicked_on_main,
    synthetic_nsevent_repost_info_and_local_handler_disarm_cleanly => synthetic_nsevent_repost_info_and_local_handler_disarm_cleanly_on_main,
    symbol_items_request_visible_image => symbol_items_request_visible_image_on_main,
    badge_items_attach_native_badge_or_fallback_title => badge_items_attach_native_badge_or_fallback_title_on_main,
    context_menu_event_converts_view_points_and_rejects_invalid_inputs => context_menu_event_converts_view_points_and_rejects_invalid_inputs_on_main,
}
