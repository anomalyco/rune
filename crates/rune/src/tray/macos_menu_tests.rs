use std::cell::RefCell;
use std::ptr;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use rune_objc::app_kit::{NSEventModifierFlags, NSImage, NSMenu, NSMenuItem};
use rune_objc::cf::{CFRunLoopGetMain, CFRunLoopMode, CFRunLoopRef, CFRunLoopRunInMode, CFString};
use rune_objc::{AnyObject, BOOL, Retained, Sel, from_objc_bool, msg_send};

use super::super::super::{
    MAX_SUBMENU_DEPTH, MacClickAction, TrayEvent, TrayIcon, TrayItem, TraySpec,
};
use super::super::{
    Model, NEXT_ID, Native, StatusItemHost, accessibility_label, alloc_button_target,
    install_native, valid_thickness,
};
use super::{build_menu, clear_menu_targets, make_image, update_open_menu};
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

struct LiveTestHost {
    attached_menus: RefCell<Vec<Option<Retained<NSMenu>>>>,
    #[allow(clippy::type_complexity)]
    on_pop_up: RefCell<Option<Box<dyn Fn(&NSMenu)>>>,
}

impl LiveTestHost {
    fn new() -> Self {
        Self { attached_menus: RefCell::new(Vec::new()), on_pop_up: RefCell::new(None) }
    }
}

impl StatusItemHost for LiveTestHost {
    fn set_image(&self, _: &NSImage) {}
    fn set_title(&self, _: &str) {}
    fn set_tooltip(&self, _: Option<&str>) {}
    fn set_accessibility(&self, _: Option<&str>, _: Option<&str>) {}
    fn set_highlighted(&self, _: bool) {}
    fn screen_rect(&self) -> Option<[i32; 4]> { None }
    fn set_menu(&self, menu: Option<&NSMenu>) {
        let retained = menu.map(|m| {
            // SAFETY: `m` is a live `NSMenu` on the main thread.
            unsafe { Retained::retain_raw(ptr::from_ref(m).cast_mut()) }.expect("retain NSMenu")
        });
        self.attached_menus.borrow_mut().push(retained);
    }
    fn pop_up_menu(&self, menu: &NSMenu) {
        if let Some(cb) = self.on_pop_up.borrow().as_ref() {
            cb(menu);
        }
    }
    fn remove(&self) {}
}

#[test]
fn update_open_menu_patches_live_items_and_pick_validation() {
    crate::testing::on_main();
}

fn update_open_menu_patches_live_items_and_pick_validation_on_main(
    _mtm: crate::testing::MainThreadMarker,
) {
    let events: Arc<Mutex<Vec<TrayEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let seen = events.clone();
    let initial = vec![
        TrayItem::action("progress", "Progress 0%"),
        TrayItem::check("sync", "Syncing…", false).enabled(false),
        TrayItem::action("pause", "Pause").key_equivalent(mac_shortcut("mod+p")),
        TrayItem::submenu("Jobs", vec![TrayItem::action("job1", "Build 10%")]),
    ];
    let (menu, target) = build_menu(&initial, Arc::new(move |ev| seen.lock().unwrap().push(ev)));

    let updated = vec![
        TrayItem::action("progress", "Progress 50%"),
        TrayItem::check("sync", "Synced", true).enabled(true),
        TrayItem::action("pause", "Resume")
            .enabled(false)
            .key_equivalent(mac_shortcut("mod+r")),
        TrayItem::submenu("Jobs", vec![TrayItem::action("job1", "Build 90%")]),
    ];
    assert_eq!(update_open_menu(&target, &updated), 4);
    assert_eq!(update_open_menu(&target, &updated), 0);

    let progress = menu.item_at_index(0).unwrap();
    let sync = menu.item_at_index(1).unwrap();
    let pause = menu.item_at_index(2).unwrap();
    let job1 = menu.item_at_index(3).unwrap().submenu().unwrap().item_at_index(0).unwrap();

    assert_eq!(progress.title().to_string(), "Progress 50%");
    assert_eq!(sync.title().to_string(), "Synced");
    assert_eq!(sync.state(), 1);
    assert!(item_is_enabled(&sync));
    assert_eq!(pause.title().to_string(), "Resume");
    assert!(!item_is_enabled(&pause));
    assert_eq!(pause.key_equivalent().to_string(), "r");
    assert_eq!(item_modifier_mask(&pause), NSEventModifierFlags::Command);
    assert_eq!(job1.title().to_string(), "Build 90%");

    // Pick validation reflects updated enabled state: `sync` now fires, `pause` is suppressed.
    // SAFETY: `target` implements `runeTrayMenuPick:` on the main thread.
    unsafe {
        let (): () = msg_send![&target, runeTrayMenuPick: sync.as_ptr()];
        let (): () = msg_send![&target, runeTrayMenuPick: pause.as_ptr()];
    }
    assert_eq!(*events.lock().unwrap(), vec![TrayEvent::Menu("sync".into())]);
    clear_menu_targets(&menu);
}

#[test]
fn set_menu_updates_open_attached_and_popup_menus_live() {
    crate::testing::on_main();
}

fn set_menu_updates_open_attached_and_popup_menus_live_on_main(
    _mtm: crate::testing::MainThreadMarker,
) {
    let icon = || TrayIcon::rgba(16, 16, vec![255; 16 * 16 * 4]);

    // 1. Attached menu (`menu_on_primary_click(true)`): `set_menu` updates while open and defers
    //    empty-menu detach until `menuDidClose:`.
    let spec = TraySpec::new("dev.rune.live-att", "Live", icon())
        .menu_on_primary_click(true)
        .menu(vec![
            TrayItem::action("progress", "Progress 0%"),
            TrayItem::check("sync", "Off", false).enabled(false),
        ]);
    let thickness = valid_thickness(22.0);
    let label = accessibility_label(&spec).to_owned();
    let image = make_image(&spec.icon, thickness, &label).unwrap();
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let model = Arc::new(Mutex::new(Model::from_spec(spec, thickness, label)));
    let target = alloc_button_target(id, model.clone(), Arc::new(|_| {}));
    let host = Rc::new(LiveTestHost::new());
    let host_dyn: Rc<dyn StatusItemHost> = host.clone();
    let native = install_native(id, model, target.clone(), host_dyn, &image);

    let attached = host.attached_menus.borrow()[0].clone().expect("attached menu");
    // SAFETY: invoking NSMenuDelegate selectors on the main-thread test target.
    unsafe {
        let (): () = msg_send![&target, menuNeedsUpdate: attached.as_ptr()];
        let (): () = msg_send![&target, menuWillOpen: attached.as_ptr()];
    }
    native.set_menu(vec![
        TrayItem::action("progress", "Progress 75%"),
        TrayItem::check("sync", "On", true).enabled(true),
    ]);
    assert_eq!(attached.item_at_index(0).unwrap().title().to_string(), "Progress 75%");
    let sync = attached.item_at_index(1).unwrap();
    assert_eq!(sync.title().to_string(), "On");
    assert_eq!(sync.state(), 1);
    assert!(item_is_enabled(&sync));

    // Emptying while open waits until `menuDidClose:` before detaching.
    native.set_menu(Vec::new());
    assert_eq!(host.attached_menus.borrow().len(), 1);
    // SAFETY: invoking NSMenuDelegate selector on the main-thread test target.
    unsafe { let (): () = msg_send![&target, menuDidClose: attached.as_ptr()]; }
    assert_eq!(host.attached_menus.borrow().len(), 2);
    assert!(host.attached_menus.borrow()[1].is_none());
    drop(native);

    // 2. Pop-up menu (`menu_on_primary_click(false)`): `set_menu` updates while `pop_up_menu` tracks.
    let pop_spec = TraySpec::new("dev.rune.live-pop", "LivePop", icon()).menu(vec![
        TrayItem::action("progress", "Progress 0%"),
        TrayItem::check("sync", "Idle", false).enabled(false),
    ]);
    let pop_label = accessibility_label(&pop_spec).to_owned();
    let pop_img = make_image(&pop_spec.icon, thickness, &pop_label).unwrap();
    let pop_id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let pop_model = Arc::new(Mutex::new(Model::from_spec(pop_spec, thickness, pop_label)));
    let pop_target = alloc_button_target(pop_id, pop_model.clone(), Arc::new(|_| {}));
    let pop_host = Rc::new(LiveTestHost::new());
    let pop_host_dyn: Rc<dyn StatusItemHost> = pop_host.clone();
    let pop_native = Rc::new(install_native(
        pop_id,
        pop_model,
        pop_target.clone(),
        pop_host_dyn,
        &pop_img,
    ));
    let native_in_cb: Rc<Native> = pop_native.clone();
    let observed = Rc::new(RefCell::new(None::<(String, isize, bool)>));
    let observed_cb = observed.clone();
    *pop_host.on_pop_up.borrow_mut() = Some(Box::new(move |menu: &NSMenu| {
        native_in_cb.set_menu(vec![
            TrayItem::action("progress", "Progress 100%"),
            TrayItem::check("sync", "Done", true).enabled(true),
        ]);
        let title = menu.item_at_index(0).unwrap().title().to_string();
        let sync = menu.item_at_index(1).unwrap();
        *observed_cb.borrow_mut() = Some((title, sync.state(), item_is_enabled(&sync)));
    }));
    pop_target.handle_click(MacClickAction::ShowMenu);
    assert_eq!(*observed.borrow(), Some(("Progress 100%".into(), 1, true)));
    *pop_host.on_pop_up.borrow_mut() = None;
    drop(pop_native);
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C-unwind" {
    fn CFRunLoopAddCommonMode(rl: CFRunLoopRef, mode: CFRunLoopMode);
}

#[test]
fn background_set_menu_updates_open_menu_in_event_tracking_run_loop_mode() {
    crate::testing::on_main();
}

fn background_set_menu_updates_open_menu_in_event_tracking_run_loop_mode_on_main(
    _mtm: crate::testing::MainThreadMarker,
) {
    let tracking = CFString::from_str("NSEventTrackingRunLoopMode");
    // Register `NSEventTrackingRunLoopMode` as a common mode on the main run loop (matching
    // AppKit's menu tracking setup without requiring a live WindowServer session).
    // SAFETY: main thread; `CFRunLoopGetMain()` and `tracking` are valid CoreFoundation objects.
    unsafe { CFRunLoopAddCommonMode(CFRunLoopGetMain(), tracking.as_ptr()) };

    let icon = TrayIcon::rgba(16, 16, vec![255; 16 * 16 * 4]);
    let spec = TraySpec::new("dev.rune.bg-live", "Live", icon)
        .menu_on_primary_click(true)
        .menu(vec![
            TrayItem::action("progress", "Progress 0%"),
            TrayItem::check("sync", "Off", false).enabled(false),
        ]);
    let thickness = valid_thickness(22.0);
    let label = accessibility_label(&spec).to_owned();
    let image = make_image(&spec.icon, thickness, &label).unwrap();
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let model = Arc::new(Mutex::new(Model::from_spec(spec, thickness, label)));
    let target = alloc_button_target(id, model.clone(), Arc::new(|_| {}));
    let host = Rc::new(LiveTestHost::new());
    let host_dyn: Rc<dyn StatusItemHost> = host.clone();
    let native = Arc::new(install_native(id, model, target.clone(), host_dyn, &image));

    let attached = host.attached_menus.borrow()[0].clone().expect("attached menu");
    // SAFETY: invoking NSMenuDelegate selectors on the main-thread test target.
    unsafe {
        let (): () = msg_send![&target, menuNeedsUpdate: attached.as_ptr()];
        let (): () = msg_send![&target, menuWillOpen: attached.as_ptr()];
    }

    // Spawn a background thread so `set_menu` hops through `main_queue::on_main`. Joining
    // ensures the job is queued before pumping tracking mode.
    let bg = native.clone();
    std::thread::spawn(move || {
        bg.set_menu(vec![
            TrayItem::action("progress", "Progress 42%"),
            TrayItem::check("sync", "On", true).enabled(true),
        ]);
    })
    .join()
    .unwrap();
    assert_eq!(attached.item_at_index(0).unwrap().title().to_string(), "Progress 0%");

    // Pump ONLY `NSEventTrackingRunLoopMode` (not default mode) and verify the main-queue update
    // runs during menu tracking.
    // SAFETY: main thread; `tracking` is a valid `CFRunLoopMode` with bounded timeout.
    unsafe {
        let _ = CFRunLoopRunInMode(tracking.as_ptr(), 0.2, 0);
    }
    assert_eq!(attached.item_at_index(0).unwrap().title().to_string(), "Progress 42%");
    let sync = attached.item_at_index(1).unwrap();
    assert_eq!(sync.title().to_string(), "On");
    assert_eq!(sync.state(), 1);
    assert!(item_is_enabled(&sync));

    // Coalesced background burst before pumping still delivers the latest value in tracking mode.
    let bg = native.clone();
    std::thread::spawn(move || {
        bg.set_menu(vec![TrayItem::action("progress", "Progress 60%")]);
        bg.set_menu(vec![TrayItem::action("progress", "Progress 99%")]);
    })
    .join()
    .unwrap();
    // SAFETY: main thread; `tracking` is a valid `CFRunLoopMode` with bounded timeout.
    unsafe {
        let _ = CFRunLoopRunInMode(tracking.as_ptr(), 0.2, 0);
    }
    assert_eq!(attached.item_at_index(0).unwrap().title().to_string(), "Progress 99%");

    // An empty refill while tracking drops the stale `MenuTarget` and resets `applied_gen`.
    native.set_menu(Vec::new());
    // SAFETY: invoking NSMenuDelegate selector on the main-thread test target.
    unsafe { let (): () = msg_send![&target, menuNeedsUpdate: attached.as_ptr()]; }
    assert_eq!(attached.number_of_items(), 0);
    assert!(target.ivars().attached_menu.borrow().as_ref().is_some_and(|(_, t)| t.is_none()));
    assert_eq!(target.ivars().applied_gen.get(), None);

    // SAFETY: invoking NSMenuDelegate selector on the main-thread test target.
    unsafe { let (): () = msg_send![&target, menuDidClose: attached.as_ptr()]; }
    drop(native);
}

crate::testing::register_main_thread_tests! {
    macos_submenus_key_equivalents_dispatch_and_recursive_clear => macos_submenus_key_equivalents_dispatch_and_recursive_clear_on_main,
    macos_submenu_depth_is_bounded_at_max_submenu_depth => macos_submenu_depth_is_bounded_at_max_submenu_depth_on_main,
    update_open_menu_patches_live_items_and_pick_validation => update_open_menu_patches_live_items_and_pick_validation_on_main,
    set_menu_updates_open_attached_and_popup_menus_live => set_menu_updates_open_attached_and_popup_menus_live_on_main,
    background_set_menu_updates_open_menu_in_event_tracking_run_loop_mode => background_set_menu_updates_open_menu_in_event_tracking_run_loop_mode_on_main,
}
