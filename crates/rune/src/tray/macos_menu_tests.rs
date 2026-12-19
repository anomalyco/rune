use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rune_objc::app_kit::{NSEventModifierFlags, NSImage, NSMenu, NSMenuItem};
use rune_objc::cf::{
    CFRunLoop, CFRunLoopGetMain, CFRunLoopRef, CFRunLoopWakeUp, kCFRunLoopCommonModes,
};
use rune_objc::foundation::{NSNotification, NSNotificationCenter, NSThread};
use rune_objc::{AnyObject, BOOL, NSString, RcBlock, Retained, Sel, from_objc_bool, msg_send};

use super::super::super::menu_diff::snapshot_menu;
use super::super::super::{MAX_SUBMENU_DEPTH, MacClickAction, TrayEvent, TrayIcon, TrayItem, TraySpec};
use super::super::registry::ITEMS;
use super::super::{
    DEFAULT_BAR_THICKNESS, Model, NEXT_ID, Native, StatusItemHost, alloc_button_target,
    install_native,
};
use super::{build_menu, clear_menu_targets, make_image, reconcile_menu};
use crate::{KeyPlatform, Shortcut};

fn mac_shortcut(accel: &str) -> Shortcut {
    Shortcut::parse_on(accel, KeyPlatform::Mac).unwrap()
}

fn item_is_enabled(item: &NSMenuItem) -> bool {
    // SAFETY: main-thread `NSMenuItem`; `-isEnabled` returns `BOOL`.
    let ok: BOOL = unsafe { msg_send![item, isEnabled] };
    from_objc_bool(ok)
}

fn item_modifier_mask(item: &NSMenuItem) -> NSEventModifierFlags {
    // SAFETY: main-thread `NSMenuItem`; `-keyEquivalentModifierMask` returns `NSUInteger`.
    unsafe { msg_send![item, keyEquivalentModifierMask] }
}

fn menu_autoenables(menu: &NSMenu) -> bool {
    // SAFETY: main-thread `NSMenu`; `-autoenablesItems` returns `BOOL`.
    let ok: BOOL = unsafe { msg_send![menu, autoenablesItems] };
    from_objc_bool(ok)
}

fn all_targets_cleared(root: &NSMenu) -> bool {
    // SAFETY: `root` is a valid live `NSMenu`.
    let retained = unsafe { Retained::retain_raw(root.as_ptr()) }.expect("retain NSMenu");
    let mut stack: Vec<Retained<NSMenu>> = vec![retained];
    while let Some(menu) = stack.pop() {
        for i in 0..menu.number_of_items() {
            let Some(item) = menu.item_at_index(i) else { continue };
            if item.is_separator_item() {
                continue;
            }
            if let Some(sub) = item.submenu() {
                stack.push(sub);
            }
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

#[test]
fn macos_submenus_key_equivalents_dispatch_and_recursive_clear() {
    crate::testing::on_main();
}

fn macos_submenus_key_equivalents_dispatch_and_recursive_clear_on_main(
    _mtm: crate::testing::MainThreadMarker,
) {
    let events: Arc<Mutex<Vec<TrayEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let seen = events.clone();
    let items = vec![
        TrayItem::action("prefs", "Preferences…").key_equivalent(mac_shortcut("mod+comma")),
        TrayItem::submenu(
            "Recent",
            vec![
                TrayItem::action("doc1", "Alpha.md").key_equivalent(mac_shortcut("mod+shift+o")),
                TrayItem::Separator,
                TrayItem::submenu(
                    "More",
                    vec![
                        TrayItem::check("pin", "Pin", true)
                            .key_equivalent(mac_shortcut("ctrl+alt+p")),
                    ],
                ),
            ],
        ),
        TrayItem::submenu("Empty", Vec::new()),
        TrayItem::submenu("Locked", vec![TrayItem::action("secret", "Secret")]).enabled(false),
        TrayItem::action("plain", "Plain"),
        TrayItem::action("quit", "Quit").key_equivalent(mac_shortcut("mod+q")),
    ];

    let (menu, target) = build_menu(&items, Arc::new(move |ev| seen.lock().unwrap().push(ev)));
    assert_eq!(menu.number_of_items(), 6);

    // Top-level Preferences… -> ⌘,
    let prefs = menu.item_at_index(0).unwrap();
    assert_eq!(prefs.title().to_string(), "Preferences…");
    assert_eq!(prefs.key_equivalent().to_string(), ",");
    assert_eq!(item_modifier_mask(&prefs), NSEventModifierFlags::Command);

    // Nested submenu Recent -> doc1 (⇧⌘O), separator, More -> pin (⌃⌥P, checked).
    let recent_item = menu.item_at_index(1).unwrap();
    assert_eq!(recent_item.title().to_string(), "Recent");
    assert!(item_is_enabled(&recent_item));
    let recent_sub = recent_item.submenu().expect("Recent submenu");
    assert_eq!(recent_sub.title().to_string(), "Recent");
    assert_eq!(recent_sub.number_of_items(), 3);
    assert!(!menu_autoenables(&recent_sub));

    let doc1 = recent_sub.item_at_index(0).unwrap();
    assert_eq!(doc1.key_equivalent().to_string(), "o");
    assert_eq!(
        item_modifier_mask(&doc1),
        NSEventModifierFlags::Command | NSEventModifierFlags::Shift
    );
    assert!(recent_sub.item_at_index(1).unwrap().is_separator_item());

    let more_sub = recent_sub.item_at_index(2).unwrap().submenu().expect("More submenu");
    assert_eq!(more_sub.number_of_items(), 1);
    let pin = more_sub.item_at_index(0).unwrap();
    assert_eq!(pin.state(), 1);
    assert_eq!(pin.key_equivalent().to_string(), "p");
    assert_eq!(
        item_modifier_mask(&pin),
        NSEventModifierFlags::Control | NSEventModifierFlags::Option
    );

    // Empty submenu has 0 children and stays enabled.
    let empty_item = menu.item_at_index(2).unwrap();
    assert!(item_is_enabled(&empty_item));
    assert_eq!(empty_item.submenu().expect("Empty submenu").number_of_items(), 0);

    // Disabled submenu marks both header and descendants disabled and suppresses picks.
    let locked_item = menu.item_at_index(3).unwrap();
    assert!(!item_is_enabled(&locked_item));
    let secret = locked_item.submenu().expect("Locked submenu").item_at_index(0).unwrap();
    assert!(!item_is_enabled(&secret));

    // Plain item has empty keyEquivalent and empty modifier mask.
    let plain = menu.item_at_index(4).unwrap();
    assert_eq!(plain.key_equivalent().to_string(), "");
    assert_eq!(item_modifier_mask(&plain), NSEventModifierFlags::empty());

    // Quit -> ⌘Q.
    let quit = menu.item_at_index(5).unwrap();
    assert_eq!(quit.key_equivalent().to_string(), "q");
    assert_eq!(item_modifier_mask(&quit), NSEventModifierFlags::Command);

    // Dispatch picks across nested submenus and disabled submenu.
    // SAFETY: `target` implements `runeTrayMenuPick:` on the main thread.
    unsafe {
        let (): () = msg_send![&target, runeTrayMenuPick: doc1.as_ptr()];
        let (): () = msg_send![&target, runeTrayMenuPick: pin.as_ptr()];
        let (): () = msg_send![&target, runeTrayMenuPick: secret.as_ptr()];
        let (): () = msg_send![&target, runeTrayMenuPick: quit.as_ptr()];
    }
    assert_eq!(
        *events.lock().unwrap(),
        vec![
            TrayEvent::Menu("doc1".into()),
            TrayEvent::Menu("pin".into()),
            TrayEvent::Menu("quit".into()),
        ]
    );

    // clear_menu_targets detaches target/action on root AND deeply nested submenu items.
    assert!(!all_targets_cleared(&menu));
    clear_menu_targets(&menu);
    assert!(all_targets_cleared(&menu));
}

#[test]
fn macos_submenu_depth_is_bounded_at_max_submenu_depth() {
    crate::testing::on_main();
}

fn macos_submenu_depth_is_bounded_at_max_submenu_depth_on_main(_mtm: crate::testing::MainThreadMarker) {
    let mut current = TrayItem::action("deep", "Deep");
    for level in (0..(MAX_SUBMENU_DEPTH + 4)).rev() {
        current = TrayItem::submenu(format!("L{level}"), vec![current]);
    }
    let (menu, _target) = build_menu(&[current], Arc::new(|_| {}));

    let mut cursor = menu.clone();
    let mut levels = 0usize;
    while cursor.number_of_items() > 0 {
        let item = cursor.item_at_index(0).unwrap();
        let Some(sub) = item.submenu() else {
            panic!("deep leaf must not be emitted past MAX_SUBMENU_DEPTH");
        };
        levels += 1;
        cursor = sub;
    }
    assert_eq!(levels, MAX_SUBMENU_DEPTH + 1);
    assert_eq!(cursor.number_of_items(), 0);
    clear_menu_targets(&menu);
}

fn item_has_no_target(item: &NSMenuItem) -> bool {
    // SAFETY: main-thread `NSMenuItem`; `-target` and `-action` return nullable pointer/SEL.
    let (target, action): (*mut AnyObject, Option<Sel>) =
        unsafe { (msg_send![item, target], msg_send![item, action]) };
    target.is_null() && action.is_none()
}

#[test]
fn reconcile_menu_updates_in_place_replaces_kinds_and_empties_cleanly() {
    crate::testing::on_main();
}

fn reconcile_menu_updates_in_place_replaces_kinds_and_empties_cleanly_on_main(
    _mtm: crate::testing::MainThreadMarker,
) {
    let events: Arc<Mutex<Vec<TrayEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let initial = vec![
        TrayItem::action("prog", "Progress 0%").key_equivalent(mac_shortcut("mod+p")),
        TrayItem::check("mute", "Mute", false),
        TrayItem::Separator,
        TrayItem::submenu("More", vec![TrayItem::action("a", "Alpha")]),
        TrayItem::action("quit", "Quit"),
    ];
    let (menu, target) = build_menu(&initial, Arc::new(move |ev| sink.lock().unwrap().push(ev)));
    let nodes = snapshot_menu(&initial);
    let prog_ptr = menu.item_at_index(0).unwrap().as_ptr();
    let mute_ptr = menu.item_at_index(1).unwrap().as_ptr();
    let sep_ptr = menu.item_at_index(2).unwrap().as_ptr();
    let sub_ptr = menu.item_at_index(3).unwrap().as_ptr();
    let alpha_ptr = menu.item_at_index(3).unwrap().submenu().unwrap().item_at_index(0).unwrap().as_ptr();
    let quit_ptr = menu.item_at_index(4).unwrap().as_ptr();

    // Identical reconcile is a no-op and preserves every item pointer.
    let nodes = reconcile_menu(&menu, &nodes, &initial, &target);
    assert_eq!(menu.number_of_items(), 5);
    assert!(ptr::eq(menu.item_at_index(0).unwrap().as_ptr(), prog_ptr));

    // Same-kind updates modify items and nested submenus in place.
    let updated = vec![
        TrayItem::action("prog", "Progress 50%"),
        TrayItem::check("mute", "Mute", true).enabled(false),
        TrayItem::Separator,
        TrayItem::submenu(
            "Extra",
            vec![TrayItem::action("a", "Beta"), TrayItem::action("g", "Gamma")],
        ),
        TrayItem::action("quit", "Quit").key_equivalent(mac_shortcut("mod+q")),
    ];
    let nodes = reconcile_menu(&menu, &nodes, &updated, &target);
    let prog = menu.item_at_index(0).unwrap();
    let mute = menu.item_at_index(1).unwrap();
    let sub_item = menu.item_at_index(3).unwrap();
    let sub = sub_item.submenu().unwrap();
    let beta = sub.item_at_index(0).unwrap();
    let quit = menu.item_at_index(4).unwrap();
    assert!(ptr::eq(prog.as_ptr(), prog_ptr));
    assert!(ptr::eq(mute.as_ptr(), mute_ptr));
    assert!(ptr::eq(menu.item_at_index(2).unwrap().as_ptr(), sep_ptr));
    assert!(ptr::eq(sub_item.as_ptr(), sub_ptr));
    assert!(ptr::eq(beta.as_ptr(), alpha_ptr));
    assert!(ptr::eq(quit.as_ptr(), quit_ptr));
    assert_eq!(prog.title().to_string(), "Progress 50%");
    assert_eq!(prog.key_equivalent().to_string(), "");
    assert_eq!(mute.state(), 1);
    assert!(!item_is_enabled(&mute));
    assert_eq!(sub_item.title().to_string(), "Extra");
    assert_eq!(sub.title().to_string(), "Extra");
    assert_eq!(sub.number_of_items(), 2);
    assert_eq!(beta.title().to_string(), "Beta");
    assert_eq!(quit.key_equivalent().to_string(), "q");
    assert_eq!(item_modifier_mask(&quit), NSEventModifierFlags::Command);

    // Kind swap replaces items, clears old targets, shifts tags, and shrinks trailing entries.
    let swapped = vec![
        TrayItem::check("prog", "Done", true),
        TrayItem::check("mute", "Mute", true).enabled(false),
        TrayItem::action("new", "New"),
        TrayItem::submenu("Extra", vec![TrayItem::action("a", "Beta")]),
    ];
    let nodes = reconcile_menu(&menu, &nodes, &swapped, &target);
    assert_eq!(menu.number_of_items(), 4);
    assert!(item_has_no_target(&prog));
    assert!(item_has_no_target(&quit));
    let done = menu.item_at_index(0).unwrap();
    let new_item = menu.item_at_index(2).unwrap();
    assert!(!ptr::eq(done.as_ptr(), prog_ptr));
    assert_eq!(done.state(), 1);
    assert!(!new_item.is_separator_item());
    // SAFETY: `target` implements `runeTrayMenuPick:` on the main thread.
    unsafe {
        let (): () = msg_send![&target, runeTrayMenuPick: new_item.as_ptr()];
        let (): () = msg_send![&target, runeTrayMenuPick: mute.as_ptr()];
        let (): () = msg_send![&target, runeTrayMenuPick: beta.as_ptr()];
    }
    assert_eq!(*events.lock().unwrap(), vec![TrayEvent::Menu("new".into()), TrayEvent::Menu("a".into())]);

    // ID-only change keeps the same NSMenuItem instance and updates dispatched id.
    let renamed_id = vec![
        TrayItem::check("prog2", "Done", true),
        TrayItem::check("mute", "Mute", true).enabled(false),
        TrayItem::action("new", "New"),
        TrayItem::submenu("Extra", vec![TrayItem::action("a", "Beta")]),
    ];
    let nodes = reconcile_menu(&menu, &nodes, &renamed_id, &target);
    assert!(ptr::eq(menu.item_at_index(0).unwrap().as_ptr(), done.as_ptr()));
    // SAFETY: `target` implements `runeTrayMenuPick:` on the main thread.
    unsafe {
        let (): () = msg_send![&target, runeTrayMenuPick: done.as_ptr()];
    }
    assert_eq!(events.lock().unwrap().last(), Some(&TrayEvent::Menu("prog2".into())));

    // Emptying removes all items cleanly and clears detached targets.
    let _ = reconcile_menu(&menu, &nodes, &[], &target);
    assert_eq!(menu.number_of_items(), 0);
    assert!(item_has_no_target(&new_item));
    assert!(item_has_no_target(&beta));
}

#[link(name = "CoreFoundation", kind = "framework")]
// SAFETY: CoreFoundation exports `CFRunLoopPerformBlock` (macOS 10.6+) with this exact ABI.
unsafe extern "C-unwind" {
    fn CFRunLoopPerformBlock(run_loop: CFRunLoopRef, mode: *const c_void, block: *const c_void);
}

fn drain_main_common_modes() {
    let done = Arc::new(AtomicBool::new(false));
    let flag = done.clone();
    let block = RcBlock::new(move || {
        flag.store(true, Ordering::Release);
    });
    // SAFETY: `CFRunLoopGetMain`, `kCFRunLoopCommonModes`, `CFRunLoopPerformBlock`, and
    // `CFRunLoopWakeUp` are thread-safe CoreFoundation APIs whose main run loop and mode constant
    // live for the process lifetime; `CFRunLoopPerformBlock` copies `block`.
    unsafe {
        let run_loop = CFRunLoopGetMain();
        CFRunLoopPerformBlock(run_loop, kCFRunLoopCommonModes.cast(), block.as_raw());
        CFRunLoopWakeUp(run_loop);
    }
    // `kCFRunLoopCommonModes` is a pseudo-mode that cannot be passed to `CFRunLoopRunInMode`;
    // `kCFRunLoopDefaultMode` is in the main run loop's common modes and drains them in FIFO order.
    let _ = CFRunLoop::run_default_mode(0.0, false);
    for _ in 0..100 {
        if done.load(Ordering::Acquire) {
            return;
        }
        let _ = CFRunLoop::run_default_mode(0.005, false);
    }
    assert!(done.load(Ordering::Acquire), "main run loop did not drain common-mode block");
}

fn menu_has_no_delegate(menu: &NSMenu) -> bool {
    // SAFETY: main-thread `NSMenu`; `-delegate` returns nullable `+0` `id`.
    let raw: *mut AnyObject = unsafe { msg_send![menu, delegate] };
    raw.is_null()
}

struct ObserverGuard {
    token: Retained<AnyObject>,
}

impl Drop for ObserverGuard {
    fn drop(&mut self) {
        NSNotificationCenter::default_center().remove_observer(&self.token);
    }
}

struct LiveTestHost {
    attached: RefCell<Option<Retained<NSMenu>>>,
    on_pop_up: RefCell<Option<Box<dyn Fn(&NSMenu)>>>,
    removed: Cell<bool>,
}

impl StatusItemHost for LiveTestHost {
    fn set_image(&self, _image: &NSImage) {}
    fn set_title(&self, _title: &str) {}
    fn set_tooltip(&self, _tooltip: Option<&str>) {}
    fn set_accessibility(&self, _identifier: Option<&str>, _label: Option<&str>) {}
    fn set_highlighted(&self, _highlighted: bool) {}
    fn screen_rect(&self) -> Option<[i32; 4]> {
        None
    }
    fn set_menu(&self, menu: Option<&NSMenu>) {
        // SAFETY: `menu`, when `Some`, is a live main-thread `NSMenu`.
        let retained = menu.and_then(|m| unsafe { Retained::retain_raw(ptr::from_ref(m).cast_mut()) });
        *self.attached.borrow_mut() = retained;
    }
    fn pop_up_menu(&self, menu: &NSMenu) {
        if let Some(cb) = self.on_pop_up.borrow().as_ref() {
            cb(menu);
        }
    }
    fn remove(&self) {
        self.removed.set(true);
    }
}

fn test_tray(
    spec: TraySpec,
    on_event: impl Fn(TrayEvent) + Send + Sync + 'static,
) -> (Native, Rc<LiveTestHost>, Retained<super::super::ButtonTarget>) {
    let image = make_image(&spec.icon, DEFAULT_BAR_THICKNESS, "Live").unwrap();
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let model = Arc::new(Mutex::new(Model::from_spec(spec, DEFAULT_BAR_THICKNESS, "Live".into())));
    let target = alloc_button_target(id, model.clone(), Arc::new(on_event));
    let host = Rc::new(LiveTestHost {
        attached: RefCell::new(None),
        on_pop_up: RefCell::new(None),
        removed: Cell::new(false),
    });
    let native = install_native(id, model, target.clone(), host.clone(), &image);
    (native, host, target)
}

#[test]
fn set_menu_updates_open_attached_and_popup_menus_live() {
    crate::testing::on_main();
}

fn set_menu_updates_open_attached_and_popup_menus_live_on_main(
    _mtm: crate::testing::MainThreadMarker,
) {
    let icon = || TrayIcon::rgba(16, 16, vec![255; 16 * 16 * 4]);

    // Attached menu (menu_on_primary_click): updates in place while open without re-emitting MenuOpened.
    let events: Arc<Mutex<Vec<TrayEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let spec = TraySpec::new("dev.rune.live-att", "Live", icon())
        .menu_on_primary_click(true)
        .menu(vec![TrayItem::action("p", "Progress 0%")]);
    let (native, host, target) = test_tray(spec, move |ev| sink.lock().unwrap().push(ev));
    let menu = host.attached.borrow().clone().expect("attached menu");
    // SAFETY: invoking NSMenuDelegate selectors on main-thread test target.
    unsafe {
        let (): () = msg_send![&target, menuNeedsUpdate: menu.as_ptr()];
        let (): () = msg_send![&target, menuWillOpen: menu.as_ptr()];
    }
    let item0_ptr = menu.item_at_index(0).unwrap().as_ptr();
    native.set_menu(vec![TrayItem::action("p", "Progress 50%")]);
    assert!(ptr::eq(menu.item_at_index(0).unwrap().as_ptr(), item0_ptr));
    assert_eq!(menu.item_at_index(0).unwrap().title().to_string(), "Progress 50%");
    assert_eq!(*events.lock().unwrap(), vec![TrayEvent::MenuOpened]);
    // Closed updates defer until reopen, and menuWillOpen: schedules catch-up asynchronously
    // rather than mutating NSMenu synchronously.
    // SAFETY: invoking NSMenuDelegate selectors on main-thread test target.
    unsafe {
        let (): () = msg_send![&target, menuDidClose: menu.as_ptr()];
    }
    native.set_menu(vec![TrayItem::action("p", "Progress 75%")]);
    assert_eq!(menu.item_at_index(0).unwrap().title().to_string(), "Progress 50%");
    // SAFETY: invoking NSMenuDelegate selectors on main-thread test target.
    unsafe {
        let (): () = msg_send![&target, menuWillOpen: menu.as_ptr()];
    }
    assert_eq!(menu.item_at_index(0).unwrap().title().to_string(), "Progress 50%");
    drain_main_common_modes();
    assert!(ptr::eq(menu.item_at_index(0).unwrap().as_ptr(), item0_ptr));
    assert_eq!(menu.item_at_index(0).unwrap().title().to_string(), "Progress 75%");
    // Main-thread set_menu while in_will_open is active also defers to the main run loop.
    target.ivars().in_will_open.set(true);
    native.set_menu(vec![TrayItem::action("p", "Progress 90%")]);
    assert_eq!(menu.item_at_index(0).unwrap().title().to_string(), "Progress 75%");
    target.ivars().in_will_open.set(false);
    drain_main_common_modes();
    assert!(ptr::eq(menu.item_at_index(0).unwrap().as_ptr(), item0_ptr));
    assert_eq!(menu.item_at_index(0).unwrap().title().to_string(), "Progress 90%");
    // Clearing while open empties the displayed menu and detaches.
    native.set_menu(Vec::new());
    assert_eq!(menu.number_of_items(), 0);
    assert!(host.attached.borrow().is_none());
    drop(native);

    // Pop-up menu (menu_on_primary_click = false): updates in place while tracking, including
    // from inside a menu item's own pick callback and when emptied/repopulated.
    let slot: Arc<Mutex<Option<Native>>> = Arc::new(Mutex::new(None));
    let cb_slot = slot.clone();
    let pop_spec = TraySpec::new("dev.rune.live-pop", "Live", icon())
        .menu(vec![TrayItem::action("pick", "Progress 0%")]);
    let (pop_native, pop_host, pop_target) = test_tray(pop_spec, move |ev| {
        if ev == TrayEvent::Menu("pick".into())
            && let Some(n) = cb_slot.lock().unwrap().as_ref()
        {
            n.set_menu(vec![TrayItem::action("after", "After Pick")]);
        }
    });
    *slot.lock().unwrap() = Some(pop_native);
    let pop_slot = slot.clone();
    let ran = Arc::new(AtomicBool::new(false));
    let ran_cb = ran.clone();
    *pop_host.on_pop_up.borrow_mut() = Some(Box::new(move |menu: &NSMenu| {
        ran_cb.store(true, Ordering::SeqCst);
        let item0_ptr = menu.item_at_index(0).unwrap().as_ptr();
        pop_slot
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .set_menu(vec![TrayItem::action("pick", "Progress 40%")]);
        let item0 = menu.item_at_index(0).unwrap();
        assert!(ptr::eq(item0.as_ptr(), item0_ptr));
        assert_eq!(item0.title().to_string(), "Progress 40%");
        // SAFETY: `item0` is a live main-thread `NSMenuItem` whose target is `MenuTarget`.
        let item_target = unsafe {
            let raw: *mut AnyObject = msg_send![&item0, target];
            Retained::retain_raw(raw).expect("item target")
        };
        // SAFETY: `item_target` implements `runeTrayMenuPick:` on the main thread.
        unsafe {
            let (): () = msg_send![&item_target, runeTrayMenuPick: item0.as_ptr()];
        }
        assert_eq!(menu.item_at_index(0).unwrap().title().to_string(), "After Pick");
        pop_slot.lock().unwrap().as_ref().unwrap().set_menu(Vec::new());
        assert_eq!(menu.number_of_items(), 0);
        pop_slot
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .set_menu(vec![TrayItem::action("back", "Back")]);
        assert_eq!(menu.number_of_items(), 1);
        assert_eq!(menu.item_at_index(0).unwrap().title().to_string(), "Back");
    }));
    pop_target.handle_click(MacClickAction::ShowMenu);
    assert!(ran.load(Ordering::SeqCst));
    let native = slot.lock().unwrap().take();
    drop(native);
}

#[test]
fn drop_before_scheduled_set_menu_block_is_noop() {
    crate::testing::on_main();
}

fn drop_before_scheduled_set_menu_block_is_noop_on_main(_mtm: crate::testing::MainThreadMarker) {
    let icon = || TrayIcon::rgba(16, 16, vec![255; 16 * 16 * 4]);

    // Background `set_menu` while open schedules a `kCFRunLoopCommonModes` block; dropping the
    // tray before pumping the run loop must leave the block a safe no-op.
    let spec = TraySpec::new("dev.rune.drop-bg", "Drop", icon())
        .menu_on_primary_click(true)
        .menu(vec![TrayItem::action("p", "Initial")]);
    let (native, host, target) = test_tray(spec, |_| {});
    let menu = host.attached.borrow().clone().expect("attached menu");
    // SAFETY: invoking NSMenuDelegate selectors on main-thread test target.
    unsafe {
        let (): () = msg_send![&target, menuNeedsUpdate: menu.as_ptr()];
        let (): () = msg_send![&target, menuWillOpen: menu.as_ptr()];
    }
    std::thread::scope(|scope| {
        scope.spawn(|| {
            assert!(!NSThread::is_main_thread());
            native.set_menu(vec![TrayItem::action("p", "After Drop")]);
        });
    });
    assert_eq!(menu.item_at_index(0).unwrap().title().to_string(), "Initial");
    drop(target);
    drop(native);
    drain_main_common_modes();
    assert!(host.removed.get());
    assert!(menu_has_no_delegate(&menu));
    assert!(all_targets_cleared(&menu));
    assert_eq!(menu.item_at_index(0).unwrap().title().to_string(), "Initial");

    // `menuWillOpen:` also schedules a `kCFRunLoopCommonModes` block when reopening a stale menu;
    // dropping the tray before pumping must likewise be a safe no-op.
    let spec2 = TraySpec::new("dev.rune.drop-open", "Drop", icon())
        .menu_on_primary_click(true)
        .menu(vec![TrayItem::action("p", "Initial")]);
    let (native2, host2, target2) = test_tray(spec2, |_| {});
    let menu2 = host2.attached.borrow().clone().expect("attached menu");
    // SAFETY: invoking NSMenuDelegate selector on main-thread test target.
    unsafe {
        let (): () = msg_send![&target2, menuNeedsUpdate: menu2.as_ptr()];
    }
    native2.set_menu(vec![TrayItem::action("p", "Pending Open")]);
    // SAFETY: invoking NSMenuDelegate selector on main-thread test target.
    unsafe {
        let (): () = msg_send![&target2, menuWillOpen: menu2.as_ptr()];
    }
    assert_eq!(menu2.item_at_index(0).unwrap().title().to_string(), "Initial");
    drop(target2);
    drop(native2);
    drain_main_common_modes();
    assert!(host2.removed.get());
    assert!(menu_has_no_delegate(&menu2));
    assert!(all_targets_cleared(&menu2));
    assert_eq!(menu2.item_at_index(0).unwrap().title().to_string(), "Initial");
}

#[test]
fn reentrant_set_menu_during_reconcile_serializes_to_latest_model() {
    crate::testing::on_main();
}

fn reentrant_set_menu_during_reconcile_serializes_to_latest_model_on_main(
    _mtm: crate::testing::MainThreadMarker,
) {
    let icon = TrayIcon::rgba(16, 16, vec![255; 16 * 16 * 4]);
    let events: Arc<Mutex<Vec<TrayEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let spec = TraySpec::new("dev.rune.reentrant", "Live", icon)
        .menu_on_primary_click(true)
        .menu(vec![TrayItem::action("a", "A")]);
    let (native, host, target) = test_tray(spec, move |ev| sink.lock().unwrap().push(ev));
    let id = native.id;
    let menu = host.attached.borrow().clone().expect("attached menu");
    // SAFETY: invoking NSMenuDelegate selectors on main-thread test target.
    unsafe {
        let (): () = msg_send![&target, menuNeedsUpdate: menu.as_ptr()];
        let (): () = msg_send![&target, menuWillOpen: menu.as_ptr()];
    }
    let item0_ptr = menu.item_at_index(0).unwrap().as_ptr();
    let native = Arc::new(native);
    let slot: Arc<Mutex<Option<Arc<Native>>>> = Arc::new(Mutex::new(Some(Arc::clone(&native))));

    let fired = Arc::new(AtomicBool::new(false));
    let saw_reconciling = Arc::new(AtomicBool::new(false));
    let saw_pending = Arc::new(AtomicBool::new(false));
    let saw_snapshot_len = Arc::new(AtomicUsize::new(0));
    let saw_snapshot_after = Arc::new(AtomicUsize::new(0));
    let (slot_cb, fired_cb, rec_cb, pend_cb, snap_cb, snap_after_cb) = (
        slot.clone(),
        fired.clone(),
        saw_reconciling.clone(),
        saw_pending.clone(),
        saw_snapshot_len.clone(),
        saw_snapshot_after.clone(),
    );
    let block = RcBlock::new(move |_: NonNull<NSNotification>| {
        if !NSThread::is_main_thread() || fired_cb.swap(true, Ordering::SeqCst) {
            return;
        }
        let (reconciling, snapshot_len) = ITEMS.with(|map| {
            let map = map.borrow();
            let live = map.get(&id).expect("live tray during reconcile");
            let ivars = live.target.ivars();
            (
                ivars.reconciling.get(),
                ivars.attached_menu.borrow().as_ref().map_or(0, |m| m.nodes.len()),
            )
        });
        rec_cb.store(reconciling, Ordering::SeqCst);
        snap_cb.store(snapshot_len, Ordering::SeqCst);
        let handle = slot_cb.lock().unwrap().clone();
        if let Some(handle) = handle {
            handle.set_menu(vec![
                TrayItem::action("a", "A-final"),
                TrayItem::action("c", "C-final"),
            ]);
        }
        let (pending, after_len) = ITEMS.with(|map| {
            let map = map.borrow();
            let live = map.get(&id).expect("live tray after reentrant set_menu");
            let ivars = live.target.ivars();
            (
                ivars.pending_reconcile.get(),
                ivars.attached_menu.borrow().as_ref().map_or(0, |m| m.nodes.len()),
            )
        });
        pend_cb.store(pending, Ordering::SeqCst);
        snap_after_cb.store(after_len, Ordering::SeqCst);
    });
    let name = NSString::from_str("NSMenuDidAddItemNotification");
    // SAFETY: `NSMenu` and `AnyObject` are both align-1 zero-sized opaque Objective-C wrappers.
    let menu_obj: &AnyObject = unsafe { &*menu.as_ptr().cast::<AnyObject>() };
    let center = NSNotificationCenter::default_center();
    // SAFETY: `block` captures only `'static + Send + Sync` state, observes synchronous delivery
    // (`queue: None`) scoped to `menu_obj`, and `observer` unregisters the token on drop.
    let observer = ObserverGuard {
        token: unsafe { center.add_observer_for_name(Some(&name), Some(menu_obj), None, &block) },
    };

    native.set_menu(vec![TrayItem::action("a", "A-mid"), TrayItem::action("b", "B-mid")]);
    drop(observer);

    assert!(fired.load(Ordering::SeqCst), "expected NSMenuDidAddItemNotification during reconcile");
    assert!(saw_reconciling.load(Ordering::SeqCst));
    assert_eq!(saw_snapshot_len.load(Ordering::SeqCst), 1);
    assert!(saw_pending.load(Ordering::SeqCst));
    assert_eq!(saw_snapshot_after.load(Ordering::SeqCst), 1);
    assert!(!target.ivars().reconciling.get());
    assert!(!target.ivars().pending_reconcile.get());
    assert!(!target.ivars().in_will_open.get());
    assert_eq!(menu.number_of_items(), 2);
    assert!(ptr::eq(menu.item_at_index(0).unwrap().as_ptr(), item0_ptr));
    assert_eq!(menu.item_at_index(0).unwrap().title().to_string(), "A-final");
    let item1 = menu.item_at_index(1).unwrap();
    assert_eq!(item1.title().to_string(), "C-final");
    // SAFETY: `item1` is a live main-thread `NSMenuItem` whose target is `MenuTarget`.
    let item1_target = unsafe {
        let raw: *mut AnyObject = msg_send![&item1, target];
        Retained::retain_raw(raw).expect("item1 target")
    };
    // SAFETY: `item1_target` implements `runeTrayMenuPick:` on the main thread.
    unsafe {
        let (): () = msg_send![&item1_target, runeTrayMenuPick: item1.as_ptr()];
    }
    assert_eq!(
        *events.lock().unwrap(),
        vec![TrayEvent::MenuOpened, TrayEvent::Menu("c".into())]
    );
    slot.lock().unwrap().take();
    drop(native);
    assert!(host.removed.get());
}

crate::testing::register_main_thread_tests! {
    macos_submenus_key_equivalents_dispatch_and_recursive_clear => macos_submenus_key_equivalents_dispatch_and_recursive_clear_on_main,
    macos_submenu_depth_is_bounded_at_max_submenu_depth => macos_submenu_depth_is_bounded_at_max_submenu_depth_on_main,
    reconcile_menu_updates_in_place_replaces_kinds_and_empties_cleanly => reconcile_menu_updates_in_place_replaces_kinds_and_empties_cleanly_on_main,
    set_menu_updates_open_attached_and_popup_menus_live => set_menu_updates_open_attached_and_popup_menus_live_on_main,
    drop_before_scheduled_set_menu_block_is_noop => drop_before_scheduled_set_menu_block_is_noop_on_main,
    reentrant_set_menu_during_reconcile_serializes_to_latest_model => reentrant_set_menu_during_reconcile_serializes_to_latest_model_on_main,
}
