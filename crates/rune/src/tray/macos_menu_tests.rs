use std::sync::{Arc, Mutex};

use objc2::{MainThreadMarker, msg_send, rc::Retained};
use objc2_app_kit::{NSEventModifierFlags, NSMenu};

use super::{build_menu, clear_menu_targets};
use super::super::super::{MAX_SUBMENU_DEPTH, TrayEvent, TrayItem};
use crate::{KeyPlatform, Shortcut};

fn mac_shortcut(accel: &str) -> Shortcut {
    Shortcut::parse_on(accel, KeyPlatform::Mac).unwrap()
}

fn all_targets_cleared(root: &NSMenu) -> bool {
    let mut stack: Vec<Retained<NSMenu>> = vec![Retained::from(root)];
    while let Some(menu) = stack.pop() {
        for i in 0..menu.numberOfItems() {
            let Some(item) = menu.itemAtIndex(i) else { continue };
            if item.isSeparatorItem() {
                continue;
            }
            if let Some(sub) = item.submenu() {
                stack.push(sub);
            }
            if item.target().is_some() || item.action().is_some() {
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

fn macos_submenus_key_equivalents_dispatch_and_recursive_clear_on_main(mtm: MainThreadMarker) {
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

    let (menu, target) = build_menu(mtm, &items, Arc::new(move |ev| seen.lock().unwrap().push(ev)));
    assert_eq!(menu.numberOfItems(), 6);

    // Top-level Preferences… -> ⌘,
    let prefs = menu.itemAtIndex(0).unwrap();
    assert_eq!(prefs.title().to_string(), "Preferences…");
    assert_eq!(prefs.keyEquivalent().to_string(), ",");
    assert_eq!(prefs.keyEquivalentModifierMask(), NSEventModifierFlags::Command);

    // Nested submenu Recent -> doc1 (⇧⌘O), separator, More -> pin (⌃⌥P, checked).
    let recent_item = menu.itemAtIndex(1).unwrap();
    assert_eq!(recent_item.title().to_string(), "Recent");
    assert!(recent_item.isEnabled());
    let recent_sub = recent_item.submenu().expect("Recent submenu");
    assert_eq!(recent_sub.title().to_string(), "Recent");
    assert_eq!(recent_sub.numberOfItems(), 3);
    assert!(!recent_sub.autoenablesItems());

    let doc1 = recent_sub.itemAtIndex(0).unwrap();
    assert_eq!(doc1.keyEquivalent().to_string(), "o");
    assert_eq!(
        doc1.keyEquivalentModifierMask(),
        NSEventModifierFlags::Command | NSEventModifierFlags::Shift
    );
    assert!(recent_sub.itemAtIndex(1).unwrap().isSeparatorItem());

    let more_sub = recent_sub.itemAtIndex(2).unwrap().submenu().expect("More submenu");
    assert_eq!(more_sub.numberOfItems(), 1);
    let pin = more_sub.itemAtIndex(0).unwrap();
    assert_eq!(pin.state(), 1);
    assert_eq!(pin.keyEquivalent().to_string(), "p");
    assert_eq!(
        pin.keyEquivalentModifierMask(),
        NSEventModifierFlags::Control | NSEventModifierFlags::Option
    );

    // Empty submenu has 0 children and stays enabled.
    let empty_item = menu.itemAtIndex(2).unwrap();
    assert!(empty_item.isEnabled());
    assert_eq!(empty_item.submenu().expect("Empty submenu").numberOfItems(), 0);

    // Disabled submenu marks both header and descendants disabled and suppresses picks.
    let locked_item = menu.itemAtIndex(3).unwrap();
    assert!(!locked_item.isEnabled());
    let secret = locked_item.submenu().expect("Locked submenu").itemAtIndex(0).unwrap();
    assert!(!secret.isEnabled());

    // Plain item has empty keyEquivalent and empty modifier mask.
    let plain = menu.itemAtIndex(4).unwrap();
    assert_eq!(plain.keyEquivalent().to_string(), "");
    assert_eq!(plain.keyEquivalentModifierMask(), NSEventModifierFlags::empty());

    // Quit -> ⌘Q.
    let quit = menu.itemAtIndex(5).unwrap();
    assert_eq!(quit.keyEquivalent().to_string(), "q");
    assert_eq!(quit.keyEquivalentModifierMask(), NSEventModifierFlags::Command);

    // Dispatch picks across nested submenus and disabled submenu.
    // SAFETY: `target` implements `runeTrayMenuPick:` on the main thread.
    unsafe {
        let _: () = msg_send![&*target, runeTrayMenuPick: &*doc1];
        let _: () = msg_send![&*target, runeTrayMenuPick: &*pin];
        let _: () = msg_send![&*target, runeTrayMenuPick: &*secret];
        let _: () = msg_send![&*target, runeTrayMenuPick: &*quit];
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

fn macos_submenu_depth_is_bounded_at_max_submenu_depth_on_main(mtm: MainThreadMarker) {
    let mut current = TrayItem::action("deep", "Deep");
    for level in (0..(MAX_SUBMENU_DEPTH + 4)).rev() {
        current = TrayItem::submenu(format!("L{level}"), vec![current]);
    }
    let (menu, _target) = build_menu(mtm, &[current], Arc::new(|_| {}));

    let mut cursor = menu.clone();
    let mut levels = 0usize;
    while cursor.numberOfItems() > 0 {
        let item = cursor.itemAtIndex(0).unwrap();
        let Some(sub) = item.submenu() else {
            panic!("deep leaf must not be emitted past MAX_SUBMENU_DEPTH");
        };
        levels += 1;
        cursor = sub;
    }
    assert_eq!(levels, MAX_SUBMENU_DEPTH + 1);
    assert_eq!(cursor.numberOfItems(), 0);
    clear_menu_targets(&menu);
}

crate::testing::register_main_thread_tests! {
    macos_submenus_key_equivalents_dispatch_and_recursive_clear => macos_submenus_key_equivalents_dispatch_and_recursive_clear_on_main,
    macos_submenu_depth_is_bounded_at_max_submenu_depth => macos_submenu_depth_is_bounded_at_max_submenu_depth_on_main,
}
