//! The winit 0.30 app menu for an accessory app becoming a regular app, and the standard
//! Edit and Window items. Creating a custom Rune menu uses the same root, so either
//! installation order composes.

#![allow(unsafe_code)]

use std::{cell::RefCell, collections::HashSet, ptr};

use super::standard::Equivalent;
use crate::Label;
use rune_objc::app_kit::{NSApplication, NSEventModifierFlags, NSMenu, NSMenuItem};
use rune_objc::foundation::{NSBundle, NSProcessInfo};
use rune_objc::{
    AnyObject, BOOL, NSInteger, NSString, Retained, Sel, class, from_objc_bool, msg_send,
    register_sel, sel,
};

thread_local! {
    /// The empty app menu of a menu bar `App::standard_menus` made, filled when the app
    /// first shows its Dock icon.
    static PENDING: RefCell<Option<Retained<NSMenu>>> = const { RefCell::new(None) };
    /// The app menu's standard About item hidden while a `MenuItem::about` replaces it.
    static HIDDEN_ABOUT: RefCell<Option<Retained<NSMenuItem>>> = const { RefCell::new(None) };
}

fn item_action(item: &NSMenuItem) -> Option<Sel> {
    // SAFETY: `item` is a live `NSMenuItem`; `-action` returns a nullable `SEL`.
    unsafe { msg_send![item, action] }
}

fn item_target(item: &NSMenuItem) -> Option<Retained<AnyObject>> {
    // SAFETY: `item` is a live `NSMenuItem`; `-target` returns a nullable `+0` `id`.
    let raw: *mut AnyObject = unsafe { msg_send![item, target] };
    // SAFETY: `raw` is null or a valid Objective-C object.
    unsafe { Retained::retain_raw(raw) }
}

fn item_is_hidden(item: &NSMenuItem) -> bool {
    // SAFETY: `item` is a live `NSMenuItem`; `-isHidden` returns `BOOL`.
    let ok: BOOL = unsafe { msg_send![item, isHidden] };
    from_objc_bool(ok)
}

fn item_modifier_mask(item: &NSMenuItem) -> NSEventModifierFlags {
    // SAFETY: `item` is a live `NSMenuItem`; `-keyEquivalentModifierMask` returns `NSUInteger`.
    unsafe { msg_send![item, keyEquivalentModifierMask] }
}

fn set_item_key_equivalent(item: &NSMenuItem, key: &str) {
    let ns_key = NSString::from_str(key);
    // SAFETY: `item` is a live `NSMenuItem`; `-setKeyEquivalent:` takes a non-null `NSString *`.
    unsafe {
        let (): () = msg_send![item, setKeyEquivalent: ns_key.as_objc_ptr()];
    }
}

fn menu_index_of_item(menu: &NSMenu, item: &NSMenuItem) -> NSInteger {
    // SAFETY: `menu` and `item` are live AppKit objects on the main thread.
    unsafe { msg_send![menu, indexOfItem: item.as_ptr()] }
}

fn app_services_menu(app: &NSApplication) -> Option<Retained<NSMenu>> {
    // SAFETY: `app` is a live `NSApplication` on the main thread; `-servicesMenu` returns a
    // nullable `+0` `NSMenu *`.
    let raw: *mut NSMenu = unsafe { msg_send![app, servicesMenu] };
    // SAFETY: `raw` is null or a valid `NSMenu *`.
    unsafe { Retained::retain_raw(raw) }
}

/// Preserve any existing menu, including an app-supplied empty menu. AppKit owns
/// the fallback for the app's lifetime; removing Rune's custom items leaves it alone.
#[doc(hidden)] pub fn ensure_objc(app: &NSApplication) -> Retained<NSMenu> {
    rune_host::app::ensure_host_hooks();
    if let Some(root) = app.main_menu() {
        return root;
    }
    let root = empty_root(app);
    let menu = PENDING.with(|p| p.borrow_mut().take()).expect("empty_root leaves its app menu");
    add_app_items(app, &menu);
    sync_standard_objc(app);
    root
}

/// `ensure` for an app showing its Dock icon: a standard-menus bar gets its app menu now.
#[doc(hidden)] pub fn promote_objc(app: &NSApplication) {
    rune_host::app::ensure_host_hooks();
    ensure_objc(app);
    if let Some(menu) = PENDING.with(|p| p.borrow_mut().take()) {
        add_app_items(app, &menu);
    }
    sync_standard_objc(app);
}

/// Lays `menu` and its submenus out the way the app's language reads
/// (`labels::set_direction`): right to left, their items align right, with checkmarks and
/// shortcuts on the other sides, as a menu in a right-to-left localization's.
#[doc(hidden)] pub fn set_layout_direction(menu: &NSMenu) {
    // NSUserInterfaceLayoutDirection: left to right 0, right to left 1.
    let direction: isize = if crate::labels::rtl() { 1 } else { 0 };
    // SAFETY: main-thread menus and items, indices bounded by the item count; the setter
    // (macOS 10.11 and later) takes an NSInteger.
    unsafe {
        let (): () = msg_send![menu, setUserInterfaceLayoutDirection: direction];
    }
    for i in 0..menu.number_of_items() {
        if let Some(submenu) = menu.item_at_index(i).and_then(|item| item.submenu()) {
            set_layout_direction(&submenu);
        }
    }
}

/// A menu bar whose first item is an empty app menu, waiting in `PENDING`.
#[doc(hidden)] pub fn empty_root(app: &NSApplication) -> Retained<NSMenu> {
    // SAFETY: caller holds `NSApplication` on the macOS main thread.
    let (root, top, menu) = unsafe { (NSMenu::new(), NSMenuItem::new(), NSMenu::new()) };
    top.set_submenu(Some(&menu));
    root.add_item(&top);
    app.set_main_menu(Some(&root));
    PENDING.with(|p| *p.borrow_mut() = Some(menu));
    root
}

/// winit's app menu items, appended after any custom items already in `menu`.
fn add_app_items(app: &NSApplication, menu: &NSMenu) {
    // SAFETY: caller holds `NSApplication` on the macOS main thread.
    let services = unsafe { NSMenu::new() };
    let services_item = item("", None, "");
    services_item.set_submenu(Some(&services));
    let hide_others = item("", Some(sel!(hideOtherApplications:)), "h");
    hide_others.set_key_equivalent_modifier_mask(
        NSEventModifierFlags::Option | NSEventModifierFlags::Command,
    );
    // SAFETY: caller holds `NSApplication` on the macOS main thread.
    let (sep1, sep2) = unsafe { (NSMenuItem::separator_item(), NSMenuItem::separator_item()) };
    for entry in [
        item("", Some(sel!(orderFrontStandardAboutPanel:)), ""),
        sep1,
        services_item,
        item("", Some(sel!(hide:)), "h"),
        hide_others,
        item("", Some(sel!(unhideAllApplications:)), ""),
        sep2,
        // Added without "q" so promoting an accessory app never disturbs an existing custom
        // ⌘Q item; `sync_standard` assigns "q" when no other item claims ⌘Q.
        item("", Some(sel!(terminate:)), ""),
    ] {
        entry.set_tag(APP_ITEM);
        menu.add_item(&entry);
    }
    app.set_services_menu(Some(&services));
    relabel_app_items(app, menu);
}

/// The app menu items `add_app_items` and `rune-window`'s `initialize_default_menu` made
/// (`APP_ITEM`), plus any untagged default app menu items (nil-target standard selectors and
/// `NSApp.servicesMenu`), titled with the app's labels (`rune::set_labels`). Matching by tag,
/// selector, and Services submenu rather than title covers `Hide Others`, `Show All`, `Services`,
/// and repeated language switches when a translated or bundled title no longer ends with the
/// process name.
fn relabel_app_items(app: &NSApplication, menu: &NSMenu) {
    let name = app_name();
    let services = app_services_menu(app);
    for entry in (0..menu.number_of_items()).filter_map(|i| menu.item_at_index(i)) {
        if entry.is_separator_item() {
            continue;
        }
        let tag = entry.tag();
        let is_tagged = tag == APP_ITEM;
        let by_action = if is_tagged || (tag == 0 && item_target(&entry).is_none()) {
            match item_action(&entry).and_then(|a| a.name().to_str().ok()) {
                Some("orderFrontStandardAboutPanel:") => Some(Label::About(&name)),
                Some("hide:") => Some(Label::Hide(&name)),
                Some("hideOtherApplications:") => Some(Label::HideOthers),
                Some("unhideAllApplications:") => Some(Label::ShowAll),
                Some("terminate:") => Some(Label::Quit(&name)),
                _ => None,
            }
        } else {
            None
        };
        let label = match by_action {
            Some(label) => label,
            None if entry.submenu().is_some_and(|sub| {
                is_tagged
                    || (tag == 0
                        && services.as_ref().is_some_and(|s| ptr::eq(s.as_ptr(), sub.as_ptr())))
            }) =>
            {
                Label::Services
            }
            None => continue,
        };
        entry.set_title(&NSString::from_str(&crate::labels::label(label)));
    }
}

/// The app's name in its menu items (About, Hide, Quit), as macOS shows it elsewhere (Dock, Force
/// Quit, the menu bar): the bundle's `CFBundleDisplayName`, else its `CFBundleName`, else the
/// process name, which for a bundled app is its executable's file name (`opencode-desktop`).
fn app_name() -> String {
    // SAFETY: `+[NSBundle mainBundle]` returns a nullable `+0` process singleton.
    let raw_bundle: *mut NSBundle = unsafe { msg_send![class!(NSBundle), mainBundle] };
    // SAFETY: `raw_bundle` is null or a live `NSBundle *`.
    if let Some(bundle) = unsafe { Retained::retain_raw(raw_bundle) } {
        for key in ["CFBundleDisplayName", "CFBundleName"] {
            if let Some(value) = bundle.object_for_info_dictionary_key(&NSString::from_str(key)) {
                // SAFETY: `value` is a live ObjC object; verify `NSString` before reading.
                let is_str: BOOL =
                    unsafe { msg_send![&value, isKindOfClass: ptr::from_ref(class!(NSString))] };
                if from_objc_bool(is_str) {
                    // SAFETY: verified `NSString` via `isKindOfClass:`.
                    let text = unsafe { NSString::read_ptr(value.as_ptr().cast_const()) };
                    if !text.trim().is_empty() {
                        return text;
                    }
                }
            }
        }
    }
    NSProcessInfo::process_info().process_name().to_string()
}

/// Retitles the menus and items Rune made with the app's current labels (`rune::set_labels`),
/// after its language changed.
#[doc(hidden)] pub fn relabel_objc(app: &NSApplication) {
    let Some(root) = app.main_menu() else { return };
    for (index, top) in (0..root.number_of_items()).filter_map(|i| root.item_at_index(i)).enumerate()
    {
        let Some(menu) = top.submenu() else { continue };
        if index == 0 {
            relabel_app_items(app, &menu);
        }
        if let Some(name) = identifier(&top) {
            let title = NSString::from_str(&crate::labels::label(Label::Menu(&name)));
            top.set_title(&title);
            menu.set_title(&title);
        }
        for entry in (0..menu.number_of_items())
            .filter_map(|i| menu.item_at_index(i))
            .filter(|i| i.tag() == STANDARD)
        {
            if let Some(standard) = item_action(&entry)
                .and_then(|a| a.name().to_str().ok())
                .and_then(super::standard::by_action)
            {
                entry.set_title(&NSString::from_str(&crate::labels::label(standard.label())));
            }
        }
        for entry in (0..menu.number_of_items())
            .filter_map(|i| menu.item_at_index(i))
            .filter(|i| i.tag() == SYSTEM && !i.is_separator_item())
        {
            if let Some(label) = item_action(&entry).and_then(|a| system_label(a.name().to_str().ok()?))
            {
                entry.set_title(&NSString::from_str(&crate::labels::label(label)));
            }
        }
    }
}

/// The name a top-level menu Rune made goes by (`MenuItem::menu`), else its title.
#[doc(hidden)] pub fn name(top: &NSMenuItem) -> String {
    identifier(top).unwrap_or_else(|| top.title().to_string())
}

/// Marks the identifier of a top-level menu Rune made, ahead of its name.
const NAMED: &str = "rune.menu.";

fn identifier(top: &NSMenuItem) -> Option<String> {
    // SAFETY: `NSMenuItem` implements `NSUserInterfaceItemIdentification`; `-identifier` returns
    // a nullable `+0` `NSString *`.
    let raw: *const AnyObject = unsafe { msg_send![top, identifier] };
    // SAFETY: `raw` is null or a live `NSString *`.
    let id = unsafe { NSString::retain_ptr(raw) }?;
    id.to_string().strip_prefix(NAMED).map(str::to_owned)
}

/// Whether the menu bar is still the one winit installs for a regular app.
#[doc(hidden)] pub fn is_winit_default_objc(app: &NSApplication) -> bool {
    let Some(root) = app.main_menu() else { return false };
    let first = (root.number_of_items() > 0)
        .then(|| root.item_at_index(0))
        .flatten()
        .and_then(|i| i.submenu());
    let actions: Vec<Option<String>> = first
        .map(|m| {
            (0..m.number_of_items())
                .filter_map(|i| m.item_at_index(i))
                .map(|i| item_action(&i).map(|a| a.name().to_string_lossy().into_owned()))
                .collect()
        })
        .unwrap_or_default();
    let actions: Vec<Option<&str>> = actions.iter().map(Option::as_deref).collect();
    super::standard::is_winit_default(root.number_of_items() as usize, &actions)
}

/// Tags the items `add_standard` makes.
const STANDARD: isize = 0x5255_4e45;
/// Tags the app menu items `add_app_items` and `rune-window`'s `initialize_default_menu` make.
const APP_ITEM: isize = 0x5255_4e46;
/// Tags the Edit menu's system items `system_edit_items` makes.
const SYSTEM: isize = 0x5255_4e47;
/// Tags a custom `MenuItem::about` item replacing the app menu's standard About item.
#[doc(hidden)] pub const ABOUT_REPLACEMENT: isize = 0x5255_4e48;

/// The standard items, into menus of their titles (made if absent) in the menu bar, or in a
/// new one whose empty app menu waits for `promote`. An action a menu already has is skipped.
/// Never adds Quit.
#[doc(hidden)] pub fn add_standard_objc(app: &NSApplication) {
    let root = app.main_menu().unwrap_or_else(|| empty_root(app));
    // winit's default app menu names the process; the app's name is the bundle's.
    if let Some(first) = (root.number_of_items() > 0)
        .then(|| root.item_at_index(0))
        .flatten()
        .and_then(|i| i.submenu())
    {
        relabel_app_items(app, &first);
    }
    for standard in &super::standard::ITEMS {
        let menu = top(&root, standard.menu);
        let action = register_sel(&std::ffi::CString::new(standard.action).expect("selector"));
        if (0..menu.number_of_items())
            .filter_map(|i| menu.item_at_index(i))
            .any(|i| item_action(&i) == Some(action))
        {
            continue;
        }
        if standard.separator_before && menu.number_of_items() > 0 {
            // SAFETY: caller holds `NSApplication` on the macOS main thread.
            let sep = unsafe { NSMenuItem::separator_item() };
            menu.add_item(&sep);
        }
        let entry = item(
            &crate::labels::label(standard.label()),
            Some(action),
            &standard.key.to_string(),
        );
        let mut flags = NSEventModifierFlags::Command;
        if standard.shift {
            flags |= NSEventModifierFlags::Shift;
        }
        entry.set_key_equivalent_modifier_mask(flags);
        entry.set_tag(STANDARD);
        menu.add_item(&entry);
    }
    system_edit_items(&top(&root, "Edit"));
    system_window_items(&top(&root, "Window"));
    // AppKit's windows menu: it lists the app's windows and takes the items macOS adds there
    // (Fill, Center, Move & Resize, Full-Screen Tile), as Electron's `windowMenu` role does.
    if let Some(window) = (0..root.number_of_items())
        .filter_map(|i| root.item_at_index(i))
        .find(|i| name(i) == "Window")
        .and_then(|i| i.submenu())
    {
        app.set_windows_menu(Some(&window));
    }
    sync_standard_objc(app);
}

/// The items AppKit puts at the end of an Edit menu the app has when it finishes launching,
/// which Rune's, made at the first window, misses: Start Dictation and Emoji & Symbols (⌃⌘Space),
/// after a separator, as in every Mac app's Edit menu. AppKit implements both actions. Skipped
/// when the menu already has one.
fn system_edit_items(edit: &NSMenu) {
    let has = |action: Sel| {
        (0..edit.number_of_items())
            .filter_map(|i| edit.item_at_index(i))
            .any(|i| item_action(&i) == Some(action))
    };
    if has(sel!(startDictation:)) || has(sel!(orderFrontCharacterPalette:)) {
        return;
    }
    let dictation = item(&crate::labels::label(Label::StartDictation), Some(sel!(startDictation:)), "");
    let emoji = item(
        &crate::labels::label(Label::EmojiAndSymbols),
        Some(sel!(orderFrontCharacterPalette:)),
        " ",
    );
    emoji.set_key_equivalent_modifier_mask(
        NSEventModifierFlags::Command | NSEventModifierFlags::Control,
    );
    // SAFETY: called on the macOS main thread.
    let sep = unsafe { NSMenuItem::separator_item() };
    for entry in [sep, dictation, emoji] {
        entry.set_tag(SYSTEM);
        edit.add_item(&entry);
    }
}

/// The Window menu's Zoom, after Minimize, and Bring All to Front at its end, as Electron's
/// `windowMenu` role and AppKit's template give a Mac app; AppKit puts its tiling items after
/// Zoom and its window list after the end. AppKit implements both actions. Each is skipped when
/// the menu already has it.
fn system_window_items(window: &NSMenu) {
    let items = || (0..window.number_of_items()).filter_map(|i| window.item_at_index(i));
    if !items().any(|i| item_action(&i) == Some(sel!(performZoom:))) {
        let zoom = item(&crate::labels::label(Label::Zoom), Some(sel!(performZoom:)), "");
        zoom.set_tag(SYSTEM);
        let after = items().position(|i| item_action(&i) == Some(sel!(performMiniaturize:))).map_or(0, |i| i + 1);
        // SAFETY: `after <= window.number_of_items()` and `zoom` belongs to no menu yet.
        unsafe { window.insert_item_at_index(&zoom, after as isize) };
    }
    if !items().any(|i| item_action(&i) == Some(sel!(arrangeInFront:))) {
        let front = item(&crate::labels::label(Label::BringAllToFront), Some(sel!(arrangeInFront:)), "");
        // SAFETY: called on the macOS main thread.
        let sep = unsafe { NSMenuItem::separator_item() };
        for entry in [sep, front] {
            entry.set_tag(SYSTEM);
            window.add_item(&entry);
        }
    }
}

/// The Edit menu's AutoFill submenu. AppKit adds it, after a separator of its own, at the end
/// of an Edit menu the app has as it finishes launching: one made with the first window in
/// `applicationWillFinishLaunching:`, not one made after the launch.
const AUTOFILL: &str = "_NSMenuItemAutoFillIdentifier";

fn is_autofill(item: &NSMenuItem) -> bool {
    // SAFETY: `NSMenuItem` implements `NSUserInterfaceItemIdentification`; `-identifier` returns
    // a nullable `+0` `NSString *`.
    let raw: *const AnyObject = unsafe { msg_send![item, identifier] };
    // SAFETY: `raw` is null or a live `NSString *`.
    unsafe { NSString::retain_ptr(raw) }.is_some_and(|id| id.to_string() == AUTOFILL)
}

/// Keeps the `system_edit_items` at the end of the Edit menu after the app added its own, and
/// AppKit's AutoFill with them, in the order of every Mac app's Edit menu: a separator,
/// AutoFill, Start Dictation, Emoji & Symbols. AppKit's own separator before AutoFill goes.
fn system_edit_last(edit: &NSMenu) {
    let items: Vec<_> = (0..edit.number_of_items()).filter_map(|i| edit.item_at_index(i)).collect();
    let mut last: Vec<_> = items.iter().filter(|i| i.tag() == SYSTEM).collect();
    if last.is_empty() {
        return;
    }
    let autofill = items.iter().position(|i| is_autofill(i));
    let stray = autofill
        .and_then(|at| at.checked_sub(1))
        .filter(|&at| items[at].is_separator_item() && items[at].tag() != SYSTEM);
    if let Some(at) = autofill {
        last.insert(last.iter().position(|i| i.is_separator_item()).map_or(0, |i| i + 1), &items[at]);
    }
    if stray.is_none()
        && items[items.len() - last.len()..]
            .iter()
            .zip(&last)
            .all(|(a, b)| ptr::eq(a.as_ptr(), b.as_ptr()))
    {
        return;
    }
    if let Some(at) = stray {
        edit.remove_item(&items[at]);
    }
    for entry in last {
        edit.remove_item(entry);
        edit.add_item(entry);
    }
}

fn system_label(action: &str) -> Option<Label<'static>> {
    match action {
        "startDictation:" => Some(Label::StartDictation),
        "orderFrontCharacterPalette:" => Some(Label::EmojiAndSymbols),
        "performZoom:" => Some(Label::Zoom),
        "arrangeInFront:" => Some(Label::BringAllToFront),
        _ => None,
    }
}

/// Adds an app's own items in `add`: AppKit drops the key equivalent of an item added while
/// the menu bar already has it, so the standard items let go of theirs first and take back
/// only those no other item claims (`sync_standard`).
#[doc(hidden)] pub fn adding_objc<R>(app: &NSApplication, add: impl FnOnce() -> R) -> R {
    set_standard_keys(app, |_| false);
    let added = add();
    sync_standard_objc(app);
    added
}

/// Hides the app menu's standard About item while a `MenuItem::about` (`ABOUT_REPLACEMENT`)
/// sits in the app menu, and restores the item Rune hid once that replacement leaves.
fn sync_about(app: &NSApplication) {
    let app_menu = app
        .main_menu()
        .filter(|root| root.number_of_items() > 0)
        .and_then(|root| root.item_at_index(0))
        .and_then(|top| top.submenu());
    let has_replacement = app_menu.as_ref().is_some_and(|menu| {
        (0..menu.number_of_items())
            .filter_map(|i| menu.item_at_index(i))
            .any(|i| i.tag() == ABOUT_REPLACEMENT)
    });
    if has_replacement {
        let standard_about = app_menu.as_ref().and_then(|menu| {
            (0..menu.number_of_items()).filter_map(|i| menu.item_at_index(i)).find(|i| {
                i.tag() != ABOUT_REPLACEMENT
                    && item_target(i).is_none()
                    && item_action(i) == Some(sel!(orderFrontStandardAboutPanel:))
            })
        });
        HIDDEN_ABOUT.with(|slot| {
            let mut slot = slot.borrow_mut();
            if let Some(found) = standard_about {
                if slot.as_ref().is_some_and(|old| !ptr::eq(old.as_ptr(), found.as_ptr()))
                    && let Some(old) = slot.take()
                {
                    old.set_hidden(false);
                }
                if slot.is_none() && !item_is_hidden(&found) {
                    found.set_hidden(true);
                    *slot = Some(found);
                }
            } else if let Some(old) = slot.take() {
                old.set_hidden(false);
            }
        });
    } else {
        HIDDEN_ABOUT.with(|slot| {
            if let Some(hidden) = slot.borrow_mut().take() {
                hidden.set_hidden(false);
            }
        });
    }
}

/// After the menu bar's items change: hides or restores the standard About item, keeps Edit's
/// system items last, and restores each yieldable standard item's (and built-in Quit's) key
/// equivalent unless another item in the menu bar claims it, so an app's own item (Close Tab
/// ⌘W, custom ⌘Q) wins whichever was added first.
#[doc(hidden)] pub fn sync_standard_objc(app: &NSApplication) {
    super::standard_macos::disarm_repeat();
    sync_about(app);
    if let Some(edit) = app
        .main_menu()
        .and_then(|root| {
            (0..root.number_of_items()).filter_map(|i| root.item_at_index(i)).find(|i| name(i) == "Edit")
        })
        .and_then(|i| i.submenu())
    {
        system_edit_last(&edit);
    }
    let mut claimed = HashSet::new();
    if let Some(root) = app.main_menu() {
        for i in 0..root.number_of_items() {
            if let Some(sub) = root.item_at_index(i).and_then(|top| top.submenu()) {
                claims(&sub, i == 0, &mut claimed);
            }
        }
    }
    set_standard_keys(app, |equivalent| !claimed.contains(equivalent));
}

fn set_standard_keys(app: &NSApplication, keep: impl Fn(&Equivalent) -> bool) {
    let Some(root) = app.main_menu() else { return };
    for (index, menu) in
        (0..root.number_of_items()).filter_map(|i| root.item_at_index(i)?.submenu().map(|m| (i, m)))
    {
        let in_app_menu = index == 0;
        for entry in (0..menu.number_of_items()).filter_map(|i| menu.item_at_index(i)) {
            let action = item_action(&entry);
            let action_name = action.as_ref().and_then(|a| a.name().to_str().ok());
            let Some(equivalent) = super::standard::yieldable_equivalent(
                in_app_menu,
                entry.tag() == STANDARD,
                item_target(&entry).is_some(),
                action_name,
            ) else {
                continue;
            };
            set_item_key_equivalent(&entry, if keep(&equivalent) { &equivalent.key } else { "" });
        }
    }
}

/// The key equivalents of every item except the yieldable standard items and the app menu's
/// built-in nil-target `terminate:` item, submenus included.
fn claims(menu: &NSMenu, in_app_menu: bool, out: &mut HashSet<Equivalent>) {
    for entry in (0..menu.number_of_items()).filter_map(|i| menu.item_at_index(i)) {
        let action = item_action(&entry);
        let action_name = action.as_ref().and_then(|a| a.name().to_str().ok());
        let yields = super::standard::yieldable_equivalent(
            in_app_menu,
            entry.tag() == STANDARD,
            item_target(&entry).is_some(),
            action_name,
        )
        .is_some();
        if !yields {
            let flags = item_modifier_mask(&entry);
            let has = |f| flags.contains(f);
            out.extend(Equivalent::new(
                &entry.key_equivalent().to_string(),
                has(NSEventModifierFlags::Command),
                has(NSEventModifierFlags::Shift),
                has(NSEventModifierFlags::Option),
                has(NSEventModifierFlags::Control),
            ));
        }
        if let Some(sub) = entry.submenu() {
            claims(&sub, false, out);
        }
    }
}

/// A new top-level menu named `name` in the Mac order (`standard::top_index`): File before the
/// standard Edit, the app's other menus before Window, Help last. Its title is the app's label
/// for the name (`Label::Menu`).
#[doc(hidden)] pub fn add_top_objc(root: &NSMenu, name: &str) -> (Retained<NSMenuItem>, Retained<NSMenu>) {
    let tops: Vec<String> = (0..root.number_of_items())
        .filter_map(|i| root.item_at_index(i))
        .map(|i| self::name(&i))
        .collect();
    let title = NSString::from_str(&crate::labels::label(Label::Menu(name)));
    // SAFETY: called on the macOS main thread.
    let (menu, entry) = unsafe { (NSMenu::new(), NSMenuItem::new()) };
    menu.set_title(&title);
    entry.set_title(&title);
    let ident = NSString::from_str(&format!("{NAMED}{name}"));
    // SAFETY: `NSMenuItem` implements `NSUserInterfaceItemIdentification`; `-setIdentifier:`
    // takes a nullable `NSString *`.
    unsafe {
        let (): () = msg_send![&entry, setIdentifier: ident.as_objc_ptr()];
    }
    entry.set_submenu(Some(&menu));
    let index = super::standard::top_index(name, &tops) as isize;
    // SAFETY: `index <= root.number_of_items()` and `entry` belongs to no menu yet.
    unsafe { root.insert_item_at_index(&entry, index) };
    (entry, menu)
}

/// Removes a top-level menu its maker no longer uses, unless other items (the standard ones)
/// still live in it.
#[doc(hidden)] pub fn remove_top_if_empty_objc(root: &NSMenu, top: &NSMenuItem) {
    if top.submenu().is_none_or(|m| m.number_of_items() == 0) && menu_index_of_item(root, top) >= 0 {
        root.remove_item(top);
    }
}

fn top(root: &NSMenu, name: &str) -> Retained<NSMenu> {
    let existing = (0..root.number_of_items())
        .filter_map(|i| root.item_at_index(i))
        .find(|i| self::name(i) == name)
        .and_then(|i| i.submenu());
    existing.unwrap_or_else(|| add_top_objc(root, name).1)
}

fn item(title: &str, action: Option<Sel>, key: &str) -> Retained<NSMenuItem> {
    // SAFETY: Standard `NSMenuItem` initializer on the main thread; nil target lets
    // AppKit route the action. `NSMenuItem` defaults to Command for its key equivalent.
    unsafe {
        NSMenuItem::with_title_action_key_equivalent(
            &NSString::from_str(title),
            action,
            &NSString::from_str(key),
        )
    }
}
