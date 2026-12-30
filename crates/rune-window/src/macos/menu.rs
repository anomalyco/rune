//! Default macOS Application menu (`About`, `Services`, `Hide`, `Hide Others`, `Show All`, `Quit`).

#![allow(unsafe_code)]

use rune_objc::app_kit::{NSApplication, NSEventModifierFlags, NSMenu, NSMenuItem};
use rune_objc::foundation::NSProcessInfo;
use rune_objc::{NSString, Retained, Sel, sel};

use super::MainThreadMarker;

/// Matches `rune_shell::native_menu::default_macos::APP_ITEM` (`"RUNF"`) so Rune can relabel every
/// default app menu item (including `Services`, even when AppKit keeps an earlier `servicesMenu`
/// registered in the same process).
const APP_ITEM_TAG: isize = 0x5255_4e46;

/// Hook registered for [`crate::platform::macos::install_default_menu`].
pub(crate) fn install_default_menu_hook() {
    if MainThreadMarker::new().is_some() {
        // SAFETY: `MainThreadMarker::new()` confirmed main-thread execution above.
        let app = unsafe { NSApplication::shared_application() };
        initialize_default_menu(&app);
    }
}

/// Installs the standard 8-item macOS Application menu (`About`, `Services`, `Hide`, `Hide Others`,
/// `Show All`, `Quit`) on `app`.
pub(crate) fn initialize_default_menu(app: &NSApplication) {
    // SAFETY: Caller runs on the AppKit main thread.
    let (menubar, app_menu_item, app_menu, services_menu, sep_first, sep_second) = unsafe {
        (
            NSMenu::new(),
            NSMenuItem::new(),
            NSMenu::new(),
            NSMenu::new(),
            NSMenuItem::separator_item(),
            NSMenuItem::separator_item(),
        )
    };
    menubar.add_item(&app_menu_item);

    let process_name = NSProcessInfo::process_info().process_name();
    let about_title = NSString::from_str("About ").string_by_appending(&process_name);
    let about_item =
        make_menu_item(&about_title, Some(sel!(orderFrontStandardAboutPanel:)), "", None);

    let services_title = NSString::from_str("Services");
    let services_item = make_menu_item(&services_title, None, "", None);
    services_item.set_submenu(Some(&services_menu));

    let hide_title = NSString::from_str("Hide ").string_by_appending(&process_name);
    let hide_item = make_menu_item(&hide_title, Some(sel!(hide:)), "h", None);

    let hide_others_title = NSString::from_str("Hide Others");
    let hide_others_item = make_menu_item(
        &hide_others_title,
        Some(sel!(hideOtherApplications:)),
        "h",
        Some(NSEventModifierFlags::Option | NSEventModifierFlags::Command),
    );

    let show_all_title = NSString::from_str("Show All");
    let show_all_item =
        make_menu_item(&show_all_title, Some(sel!(unhideAllApplications:)), "", None);

    let quit_title = NSString::from_str("Quit ").string_by_appending(&process_name);
    let quit_item = make_menu_item(&quit_title, Some(sel!(terminate:)), "q", None);

    for entry in [
        &about_item,
        &sep_first,
        &services_item,
        &hide_item,
        &hide_others_item,
        &show_all_item,
        &sep_second,
        &quit_item,
    ] {
        entry.set_tag(APP_ITEM_TAG);
        app_menu.add_item(entry);
    }
    app_menu_item.set_submenu(Some(&app_menu));

    app.set_services_menu(Some(&services_menu));
    app.set_main_menu(Some(&menubar));
}

fn make_menu_item(
    title: &NSString,
    selector: Option<Sel>,
    key: &str,
    masks: Option<NSEventModifierFlags>,
) -> Retained<NSMenuItem> {
    let key_ns = NSString::from_str(key);
    // SAFETY: `NSMenuItem` designated initializer on the main thread with valid title/key strings.
    let item = unsafe { NSMenuItem::with_title_action_key_equivalent(title, selector, &key_ns) };
    if let Some(masks) = masks {
        item.set_key_equivalent_modifier_mask(masks);
    }
    item
}
