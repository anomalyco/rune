use std::sync::{Arc, Mutex};

use rune_objc::app_kit::{NSEventModifierFlags, NSMenu, NSMenuItem};
use rune_objc::{AnyObject, BOOL, Retained, Sel, from_objc_bool, msg_send};

use super::super::super::{MAX_SUBMENU_DEPTH, TrayEvent, TrayItem};
use super::{build_menu, clear_menu_targets};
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

// TODO(rune-objc): remove MainThreadMarker parameter once testing::register_main_thread_tests migrates
fn macos_submenus_key_equivalents_dispatch_and_recursive_clear_on_main(
    _mtm: objc2::MainThreadMarker,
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

fn macos_submenu_depth_is_bounded_at_max_submenu_depth_on_main(_mtm: objc2::MainThreadMarker) {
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

crate::testing::register_main_thread_tests! {
    macos_submenus_key_equivalents_dispatch_and_recursive_clear => macos_submenus_key_equivalents_dispatch_and_recursive_clear_on_main,
    macos_submenu_depth_is_bounded_at_max_submenu_depth => macos_submenu_depth_is_bounded_at_max_submenu_depth_on_main,
}
