//! UIKit `UIMenuBuilder` / `UIMenuSystem` / `UIMenu` / `UIKeyCommand` / `UICommand` adapter
//! for iOS and iPadOS.
//!
//! Every Objective-C class and selector lookup is guarded with `AnyClass::get(...)` and
//! `respondsToSelector:` / `instancesRespondToSelector:`, and every `extern "C"` callback is
//! wrapped in `std::panic::catch_unwind` so panics never unwind across Objective-C FFI.

#![allow(unsafe_code)]

use std::ptr;

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, ClassBuilder, Sel};
use objc2::{MainThreadMarker, msg_send, sel};
use objc2_foundation::NSString;

use super::{
    CommandToken, EntryPlan, TopMenuPlan, UI_MENU_ID_ABOUT, UI_MENU_ID_APPLICATION,
    UI_MENU_ID_EDIT, UI_MENU_ID_FILE, UI_MENU_ID_HELP, UI_MENU_ID_ROOT, UI_MENU_ID_WINDOW,
    UI_MENU_OPTIONS_DISPLAY_INLINE, can_perform_token, key_input, resolve_token, snapshot_active,
    validate_token,
};

struct UiClasses {
    menu: &'static AnyClass,
    cmd: &'static AnyClass,
    key_cmd: Option<&'static AnyClass>,
    array: &'static AnyClass,
    has_key_cmd_factory: bool,
}

impl UiClasses {
    /// Looks up the required UIKit menu classes and verifies their factory selectors.
    ///
    /// # Safety
    /// Must be called on UIKit's main thread.
    unsafe fn load() -> Option<Self> {
        let menu = AnyClass::get(c"UIMenu")?;
        let cmd = AnyClass::get(c"UICommand")?;
        let array = AnyClass::get(c"NSMutableArray")?;
        // SAFETY: checking class selector availability on verified Objective-C classes on the main thread.
        let (has_menu_factory, has_cmd_factory) = unsafe {
            let m: bool = msg_send![
                menu,
                respondsToSelector: sel!(menuWithTitle:image:identifier:options:children:)
            ];
            let c: bool = msg_send![
                cmd,
                respondsToSelector: sel!(commandWithTitle:image:action:propertyList:)
            ];
            (m, c)
        };
        if !has_menu_factory || !has_cmd_factory {
            return None;
        }
        let key_cmd = AnyClass::get(c"UIKeyCommand");
        let has_key_cmd_factory = key_cmd.is_some_and(|cls| {
            // SAFETY: checking class selector availability on verified `UIKeyCommand` class.
            unsafe {
                msg_send![
                    cls,
                    respondsToSelector: sel!(commandWithTitle:image:action:input:modifierFlags:propertyList:)
                ]
            }
        });
        Some(Self {
            menu,
            cmd,
            key_cmd,
            array,
            has_key_cmd_factory,
        })
    }
}

/// Schedules a rebuild of `UIMenuSystem.mainSystem` on the UIKit main thread when `UIApplication`
/// and `UIMenuSystem` are live.
pub(crate) fn request_rebuild() {
    if MainThreadMarker::new().is_none() {
        return;
    }
    let Some(app_cls) = AnyClass::get(c"UIApplication") else {
        return;
    };
    // SAFETY: main thread; checking `UIApplication.sharedApplication` before touching `UIMenuSystem`.
    let app: *mut AnyObject = unsafe {
        let has_shared: bool = msg_send![app_cls, respondsToSelector: sel!(sharedApplication)];
        if !has_shared {
            return;
        }
        msg_send![app_cls, sharedApplication]
    };
    if app.is_null() {
        return;
    }
    let Some(sys_cls) = AnyClass::get(c"UIMenuSystem") else {
        return;
    };
    // SAFETY: main thread with a live `UIApplication`; every selector is guarded before send.
    unsafe {
        let has_main: bool = msg_send![sys_cls, respondsToSelector: sel!(mainSystem)];
        if !has_main {
            return;
        }
        let main_system: *mut AnyObject = msg_send![sys_cls, mainSystem];
        if main_system.is_null() {
            return;
        }
        let has_rebuild: bool = msg_send![main_system, respondsToSelector: sel!(setNeedsRebuild)];
        if has_rebuild {
            let _: () = msg_send![main_system, setNeedsRebuild];
        }
    }
}

/// Returns `true` when `builder.system` is `UIMenuSystem.mainSystem`.
///
/// # Safety
/// `builder` must be non-null and a live `id<UIMenuBuilder>` on the main thread.
unsafe fn is_main_menu_system(builder: *mut AnyObject) -> bool {
    let Some(sys_cls) = AnyClass::get(c"UIMenuSystem") else {
        return false;
    };
    // SAFETY: main thread; `builder` is a live `UIMenuBuilder` and selectors are checked first.
    unsafe {
        let has_system: bool = msg_send![builder, respondsToSelector: sel!(system)];
        let has_main: bool = msg_send![sys_cls, respondsToSelector: sel!(mainSystem)];
        if !has_system || !has_main {
            return false;
        }
        let system: *mut AnyObject = msg_send![builder, system];
        let main_system: *mut AnyObject = msg_send![sys_cls, mainSystem];
        if system.is_null() || main_system.is_null() {
            return false;
        }
        if ptr::eq(system, main_system) {
            return true;
        }
        let has_eq: bool = msg_send![system, respondsToSelector: sel!(isEqual:)];
        has_eq && msg_send![system, isEqual: main_system]
    }
}

/// Allocates an `NSMutableArray` with initial `capacity`.
///
/// # Safety
/// Must be called on the main thread with a valid `NSMutableArray` class.
unsafe fn new_mutable_array(array_cls: &'static AnyClass, capacity: usize) -> Option<Retained<AnyObject>> {
    // SAFETY: `NSMutableArray` `alloc`/`initWithCapacity:` returns a +1 owned instance or nil.
    unsafe {
        let alloc: *mut AnyObject = msg_send![array_cls, alloc];
        if alloc.is_null() {
            return None;
        }
        let raw: *mut AnyObject = msg_send![alloc, initWithCapacity: capacity];
        Retained::from_raw(raw)
    }
}

/// Constructs a `UIMenu` with optional identifier and `UIMenuOptions`.
///
/// # Safety
/// Must be called on the main thread with valid `UIMenu` class and `children` `NSArray`.
unsafe fn make_ui_menu(
    classes: &UiClasses,
    title: &str,
    identifier: Option<&str>,
    options: usize,
    children: &AnyObject,
) -> Option<Retained<AnyObject>> {
    let ns_title = NSString::from_str(title);
    let ns_ident = identifier.map(NSString::from_str);
    let ident_ptr: *const AnyObject = ns_ident
        .as_ref()
        .map_or(ptr::null(), |s| (&**s as *const NSString).cast::<AnyObject>());
    // SAFETY: `UIMenu` class and factory selector were verified in `UiClasses::load`.
    unsafe {
        msg_send![
            classes.menu,
            menuWithTitle: &*ns_title,
            image: ptr::null::<AnyObject>(),
            identifier: ident_ptr,
            options: options,
            children: children
        ]
    }
}

/// Builds a `UIMenuElement` (`UIKeyCommand`, `UICommand`, or nested `UIMenu`) from `entry`.
///
/// # Safety
/// Must be called on the main thread with verified UIKit classes.
unsafe fn build_entry(
    entry: &EntryPlan,
    generation: u64,
    classes: &UiClasses,
) -> Option<Retained<AnyObject>> {
    match entry {
        EntryPlan::Command {
            command_id,
            title,
            key,
            wants_priority_over_system,
            validation,
        } => {
            let ns_title = NSString::from_str(title);
            let token_str = CommandToken {
                generation,
                command_id: *command_id,
            }
            .encode();
            let ns_token = NSString::from_str(&token_str);
            let (cmd, is_key_cmd) = if let (Some(key_eq), Some(key_cls)) =
                (key.as_ref(), classes.key_cmd.filter(|_| classes.has_key_cmd_factory))
            {
                let ns_input = key_input::resolve(&key_eq.input);
                // SAFETY: `UIKeyCommand` class and factory selector verified in `UiClasses::load`.
                let created: Option<Retained<AnyObject>> = unsafe {
                    msg_send![
                        key_cls,
                        commandWithTitle: &*ns_title,
                        image: ptr::null::<AnyObject>(),
                        action: sel!(runeMenuCommand:),
                        input: ns_input.as_ns_string(),
                        modifierFlags: key_eq.modifier_flags,
                        propertyList: &*ns_token
                    ]
                };
                (created, true)
            } else {
                // SAFETY: `UICommand` class and factory selector verified in `UiClasses::load`.
                let created: Option<Retained<AnyObject>> = unsafe {
                    msg_send![
                        classes.cmd,
                        commandWithTitle: &*ns_title,
                        image: ptr::null::<AnyObject>(),
                        action: sel!(runeMenuCommand:),
                        propertyList: &*ns_token
                    ]
                };
                (created, false)
            };
            let cmd = cmd?;
            // SAFETY: `cmd` is a freshly created `UICommand`/`UIKeyCommand`; setters are guarded.
            unsafe {
                if is_key_cmd {
                    let has_priority: bool = msg_send![
                        &*cmd,
                        respondsToSelector: sel!(setWantsPriorityOverSystemBehavior:)
                    ];
                    if has_priority {
                        let _: () = msg_send![
                            &*cmd,
                            setWantsPriorityOverSystemBehavior: *wants_priority_over_system
                        ];
                    }
                }
                let has_attrs: bool = msg_send![&*cmd, respondsToSelector: sel!(setAttributes:)];
                if has_attrs {
                    let _: () = msg_send![&*cmd, setAttributes: validation.uikit_attributes()];
                }
                let has_state: bool = msg_send![&*cmd, respondsToSelector: sel!(setState:)];
                if has_state {
                    let _: () = msg_send![&*cmd, setState: validation.uikit_state()];
                }
            }
            Some(cmd)
        }
        EntryPlan::Submenu { title, sections } => {
            // SAFETY: main thread with verified `UiClasses`.
            let children = unsafe { build_sections_array(sections, generation, classes) }?;
            // SAFETY: main thread with verified `UiClasses` and live `children` array.
            unsafe { make_ui_menu(classes, title, None, 0, &children) }
        }
    }
}

/// Builds an `NSArray<UIMenuElement *>` for `entries`.
///
/// # Safety
/// Must be called on the main thread with verified UIKit classes.
unsafe fn build_entries_array(
    entries: &[EntryPlan],
    generation: u64,
    classes: &UiClasses,
) -> Option<Retained<AnyObject>> {
    // SAFETY: main thread with verified `NSMutableArray`.
    let arr = unsafe { new_mutable_array(classes.array, entries.len()) }?;
    for entry in entries {
        // SAFETY: main thread with verified `UiClasses`.
        if let Some(elem) = unsafe { build_entry(entry, generation, classes) } {
            // SAFETY: `arr` is a live `NSMutableArray` and `elem` is a live `UIMenuElement`.
            let _: () = unsafe { msg_send![&*arr, addObject: &*elem] };
        }
    }
    Some(arr)
}

/// Builds an `NSArray<UIMenuElement *>` from separator-delimited `sections`: a single section
/// flattens directly into the array, while multiple sections become inline `UIMenu` groups so
/// UIKit draws native horizontal separators between them.
///
/// # Safety
/// Must be called on the main thread with verified UIKit classes.
unsafe fn build_sections_array(
    sections: &[Vec<EntryPlan>],
    generation: u64,
    classes: &UiClasses,
) -> Option<Retained<AnyObject>> {
    if sections.len() <= 1 {
        let entries = sections.first().map_or(&[][..], Vec::as_slice);
        // SAFETY: main thread with verified `UiClasses`.
        return unsafe { build_entries_array(entries, generation, classes) };
    }
    // SAFETY: main thread with verified `NSMutableArray`.
    let arr = unsafe { new_mutable_array(classes.array, sections.len()) }?;
    for section in sections {
        // SAFETY: main thread with verified `UiClasses`.
        let Some(children) = (unsafe { build_entries_array(section, generation, classes) }) else {
            continue;
        };
        // SAFETY: main thread with verified `UiClasses` and live `children`.
        if let Some(inline) = unsafe {
            make_ui_menu(classes, "", None, UI_MENU_OPTIONS_DISPLAY_INLINE, &children)
        } {
            // SAFETY: `arr` is a live `NSMutableArray` and `inline` is a live `UIMenu`.
            let _: () = unsafe { msg_send![&*arr, addObject: &*inline] };
        }
    }
    Some(arr)
}

/// Returns `true` when `builder` contains a menu with `identifier`.
///
/// # Safety
/// `builder` must be a live `id<UIMenuBuilder>` on the main thread.
unsafe fn builder_has_menu(builder: *mut AnyObject, identifier: &str) -> bool {
    // SAFETY: guarded selector check on live `UIMenuBuilder`.
    unsafe {
        let has_sel: bool = msg_send![builder, respondsToSelector: sel!(menuForIdentifier:)];
        if !has_sel {
            return false;
        }
        let ident = NSString::from_str(identifier);
        let menu: *mut AnyObject = msg_send![builder, menuForIdentifier: &*ident];
        !menu.is_null()
    }
}

/// Inserts `menu` into `builder` using the chosen `UIMenuBuilder` selector when supported.
///
/// # Safety
/// `builder` and `menu` must be live UIKit objects on the main thread.
unsafe fn builder_replace(builder: *mut AnyObject, identifier: &str, menu: &AnyObject) -> bool {
    // SAFETY: guarded selector check on live `UIMenuBuilder`.
    unsafe {
        let has_sel: bool =
            msg_send![builder, respondsToSelector: sel!(replaceMenuForIdentifier:withMenu:)];
        if !has_sel {
            return false;
        }
        let ident = NSString::from_str(identifier);
        let _: () = msg_send![builder, replaceMenuForIdentifier: &*ident, withMenu: menu];
        true
    }
}

unsafe fn builder_insert_sibling_after(
    builder: *mut AnyObject,
    sibling_id: &str,
    menu: &AnyObject,
) -> bool {
    // SAFETY: guarded selector check on live `UIMenuBuilder`.
    unsafe {
        let has_sel: bool = msg_send![
            builder,
            respondsToSelector: sel!(insertSiblingMenu:afterMenuForIdentifier:)
        ];
        if !has_sel {
            return false;
        }
        let ident = NSString::from_str(sibling_id);
        let _: () = msg_send![builder, insertSiblingMenu: menu, afterMenuForIdentifier: &*ident];
        true
    }
}

unsafe fn builder_insert_sibling_before(
    builder: *mut AnyObject,
    sibling_id: &str,
    menu: &AnyObject,
) -> bool {
    // SAFETY: guarded selector check on live `UIMenuBuilder`.
    unsafe {
        let has_sel: bool = msg_send![
            builder,
            respondsToSelector: sel!(insertSiblingMenu:beforeMenuForIdentifier:)
        ];
        if !has_sel {
            return false;
        }
        let ident = NSString::from_str(sibling_id);
        let _: () = msg_send![builder, insertSiblingMenu: menu, beforeMenuForIdentifier: &*ident];
        true
    }
}

unsafe fn builder_insert_child_start(
    builder: *mut AnyObject,
    parent_id: &str,
    menu: &AnyObject,
) -> bool {
    // SAFETY: guarded selector check on live `UIMenuBuilder`.
    unsafe {
        let has_sel: bool = msg_send![
            builder,
            respondsToSelector: sel!(insertChildMenu:atStartOfMenuForIdentifier:)
        ];
        if !has_sel {
            return false;
        }
        let ident = NSString::from_str(parent_id);
        let _: () = msg_send![builder, insertChildMenu: menu, atStartOfMenuForIdentifier: &*ident];
        true
    }
}

unsafe fn builder_insert_child_end(
    builder: *mut AnyObject,
    parent_id: &str,
    menu: &AnyObject,
) -> bool {
    // SAFETY: guarded selector check on live `UIMenuBuilder`.
    unsafe {
        let has_sel: bool = msg_send![
            builder,
            respondsToSelector: sel!(insertChildMenu:atEndOfMenuForIdentifier:)
        ];
        if !has_sel {
            return false;
        }
        let ident = NSString::from_str(parent_id);
        let _: () = msg_send![builder, insertChildMenu: menu, atEndOfMenuForIdentifier: &*ident];
        true
    }
}

/// Inserts a top-level named menu into `builder` when no matching system menu already exists.
///
/// # Safety
/// `builder` must be a live `id<UIMenuBuilder>` on the main thread.
unsafe fn insert_new_top_menu(
    builder: *mut AnyObject,
    top: &TopMenuPlan,
    top_idx: usize,
    generation: u64,
    classes: &UiClasses,
) {
    // SAFETY: main thread with verified `UiClasses`.
    let Some(children) = (unsafe { build_sections_array(&top.sections, generation, classes) })
    else {
        return;
    };
    let custom_id = format!("com.rune.menu.top.{top_idx}");
    let ident = top.system_identifier.unwrap_or(custom_id.as_str());
    // SAFETY: main thread with verified `UiClasses` and live `children`.
    let Some(menu) = (unsafe { make_ui_menu(classes, &top.title, Some(ident), 0, &children) })
    else {
        return;
    };
    // SAFETY: main thread with live `UIMenuBuilder` and `UIMenu`; every target is checked first.
    unsafe {
        if top.system_identifier == Some(UI_MENU_ID_FILE) {
            if builder_has_menu(builder, UI_MENU_ID_APPLICATION)
                && builder_insert_sibling_after(builder, UI_MENU_ID_APPLICATION, &menu)
            {
                return;
            }
            if builder_has_menu(builder, UI_MENU_ID_EDIT)
                && builder_insert_sibling_before(builder, UI_MENU_ID_EDIT, &menu)
            {
                return;
            }
        } else if top.system_identifier == Some(UI_MENU_ID_HELP) {
            if builder_has_menu(builder, UI_MENU_ID_ROOT) {
                let _inserted = builder_insert_child_end(builder, UI_MENU_ID_ROOT, &menu);
            }
            return;
        }
        if builder_has_menu(builder, UI_MENU_ID_WINDOW)
            && builder_insert_sibling_before(builder, UI_MENU_ID_WINDOW, &menu)
        {
            return;
        }
        if builder_has_menu(builder, UI_MENU_ID_HELP)
            && builder_insert_sibling_before(builder, UI_MENU_ID_HELP, &menu)
        {
            return;
        }
        if builder_has_menu(builder, UI_MENU_ID_ROOT) {
            let _inserted = builder_insert_child_end(builder, UI_MENU_ID_ROOT, &menu);
        }
    }
}

/// Populates `UIMenuSystem.mainSystem` from Rune's active menu plan inside `buildMenuWithBuilder:`.
///
/// # Safety
/// `builder` must be null or a live `id<UIMenuBuilder>` passed by UIKit on the main thread.
pub(crate) unsafe fn build_menu_with_builder(builder: *mut AnyObject) {
    if builder.is_null() {
        return;
    }
    // SAFETY: `builder` is a live `UIMenuBuilder` on the main thread.
    if !unsafe { is_main_menu_system(builder) } {
        return;
    }
    let Some((generation, plan)) = snapshot_active() else {
        return;
    };
    // SAFETY: main thread UIKit class lookup.
    let Some(classes) = (unsafe { UiClasses::load() }) else {
        return;
    };

    // 1. Custom About replacement item in `UIMenuApplication`.
    if let Some(about) = &plan.about {
        // SAFETY: main thread with verified `UiClasses`.
        if let Some(arr) = unsafe { new_mutable_array(classes.array, 1) }
            && let Some(elem) = unsafe { build_entry(about, generation, &classes) }
        {
            // SAFETY: `arr` is a live `NSMutableArray` and `elem` is a live `UIMenuElement`.
            let _: () = unsafe { msg_send![&*arr, addObject: &*elem] };
            // SAFETY: main thread with verified `UiClasses`.
            if let Some(about_menu) = unsafe {
                make_ui_menu(
                    &classes,
                    "",
                    Some(UI_MENU_ID_ABOUT),
                    UI_MENU_OPTIONS_DISPLAY_INLINE,
                    &arr,
                )
            } {
                // SAFETY: `builder` is a live `UIMenuBuilder` on the main thread.
                unsafe {
                    if builder_has_menu(builder, UI_MENU_ID_ABOUT) {
                        let _replaced = builder_replace(builder, UI_MENU_ID_ABOUT, &about_menu);
                    } else if builder_has_menu(builder, UI_MENU_ID_APPLICATION) {
                        let _inserted =
                            builder_insert_child_start(builder, UI_MENU_ID_APPLICATION, &about_menu);
                    }
                }
            }
        }
    }

    // 2. Remaining `Location::App` items after About in `UIMenuApplication`.
    if !plan.app_sections.is_empty() {
        // SAFETY: main thread with verified `UiClasses`.
        if let Some(children) =
            unsafe { build_sections_array(&plan.app_sections, generation, &classes) }
            && let Some(app_menu) = unsafe {
                make_ui_menu(
                    &classes,
                    "",
                    Some("com.rune.menu.app.custom"),
                    UI_MENU_OPTIONS_DISPLAY_INLINE,
                    &children,
                )
            }
        {
            // SAFETY: `builder` is a live `UIMenuBuilder` on the main thread.
            unsafe {
                if builder_has_menu(builder, UI_MENU_ID_ABOUT)
                    && builder_insert_sibling_after(builder, UI_MENU_ID_ABOUT, &app_menu)
                {
                    // Inserted cleanly after the About group.
                } else if builder_has_menu(builder, UI_MENU_ID_APPLICATION) {
                    let _inserted =
                        builder_insert_child_start(builder, UI_MENU_ID_APPLICATION, &app_menu);
                } else if builder_has_menu(builder, UI_MENU_ID_ROOT) {
                    let _inserted = builder_insert_child_start(builder, UI_MENU_ID_ROOT, &app_menu);
                }
            }
        }
    }

    // 3. Named top-level menus (`Location::Named`): merge into existing system menus when present,
    //    otherwise insert new top-level `UIMenu`s in canonical bar order.
    for (top_idx, top) in plan.tops.iter().enumerate() {
        // SAFETY: `builder` is a live `UIMenuBuilder` on the main thread.
        let existing_sys = top
            .system_identifier
            .filter(|sys_id| unsafe { builder_has_menu(builder, sys_id) });
        if let Some(sys_id) = existing_sys {
            for (sec_idx, section) in top.sections.iter().enumerate() {
                // SAFETY: main thread with verified `UiClasses`.
                let Some(children) =
                    (unsafe { build_entries_array(section, generation, &classes) })
                else {
                    continue;
                };
                let sec_ident = format!("com.rune.menu.inline.{top_idx}.{sec_idx}");
                // SAFETY: main thread with verified `UiClasses` and live `children`.
                if let Some(inline) = unsafe {
                    make_ui_menu(
                        &classes,
                        "",
                        Some(&sec_ident),
                        UI_MENU_OPTIONS_DISPLAY_INLINE,
                        &children,
                    )
                } {
                    // SAFETY: `builder` is a live `UIMenuBuilder` on the main thread.
                    let _inserted = unsafe { builder_insert_child_end(builder, sys_id, &inline) };
                }
            }
        } else {
            // SAFETY: `builder` is a live `UIMenuBuilder` on the main thread.
            unsafe { insert_new_top_menu(builder, top, top_idx, generation, &classes) };
        }
    }
}

/// Extracts Rune's [`CommandToken`] from a `UICommand` / `UIKeyCommand` targeting
/// `runeMenuCommand:`, or `None` for any non-Rune sender.
///
/// # Safety
/// `sender` must be null or a live Objective-C object on the main thread.
unsafe fn extract_rune_token(sender: *mut AnyObject) -> Option<CommandToken> {
    if sender.is_null() {
        return None;
    }
    // SAFETY: guarded selector checks on a live main-thread Objective-C object.
    unsafe {
        let has_action: bool = msg_send![sender, respondsToSelector: sel!(action)];
        let has_plist: bool = msg_send![sender, respondsToSelector: sel!(propertyList)];
        if !has_action || !has_plist {
            return None;
        }
        let action: Option<Sel> = msg_send![sender, action];
        if action != Some(sel!(runeMenuCommand:)) {
            return None;
        }
        let plist: *mut AnyObject = msg_send![sender, propertyList];
        let raw = plist
            .as_ref()
            .and_then(|obj| obj.downcast_ref::<NSString>())
            .map(ToString::to_string)?;
        CommandToken::decode(&raw)
    }
}

/// Updates `command`'s `attributes` (`UIMenuElementAttributesDisabled`) and `state`
/// (`UIMenuElementStateOn`/`Off`) from Rune's live menu store when `command` is a Rune command.
/// Returns `true` if `command` belonged to Rune.
///
/// # Safety
/// `command` must be null or a live `UICommand *` passed by UIKit on the main thread.
pub(crate) unsafe fn handle_validate_command(command: *mut AnyObject) -> bool {
    // SAFETY: caller passes null or a live main-thread `UICommand *`.
    let Some(token) = (unsafe { extract_rune_token(command) }) else {
        return false;
    };
    let validation = validate_token(token);
    // SAFETY: `command` is a non-null live `UICommand *`; every selector is guarded before send.
    unsafe {
        let has_set_attrs: bool = msg_send![command, respondsToSelector: sel!(setAttributes:)];
        if has_set_attrs {
            let has_attrs: bool = msg_send![command, respondsToSelector: sel!(attributes)];
            let current: usize = if has_attrs {
                msg_send![command, attributes]
            } else {
                0
            };
            let next = validation.apply_attributes(current);
            let _: () = msg_send![command, setAttributes: next];
        }
        let has_set_state: bool = msg_send![command, respondsToSelector: sel!(setState:)];
        if has_set_state {
            let _: () = msg_send![command, setState: validation.uikit_state()];
        }
    }
    true
}

/// Dispatches a selected Rune `UICommand` / `UIKeyCommand` into the active `App`'s action sink.
///
/// # Safety
/// `sender` must be null or a live Objective-C object passed by UIKit on the main thread.
pub(crate) unsafe fn handle_perform_command(sender: *mut AnyObject) {
    // SAFETY: caller passes null or a live main-thread Objective-C object.
    let Some(token) = (unsafe { extract_rune_token(sender) }) else {
        return;
    };
    if let Some((sink, id)) = resolve_token(token) {
        sink(&id);
    }
}

/// Answers `canPerformAction:@selector(runeMenuCommand:) withSender:` for both `RuneView` and
/// `RuneIosAppDelegate`.
///
/// # Safety
/// `sender` must be null or a live Objective-C object passed by UIKit on the main thread.
pub(crate) unsafe fn can_perform_menu_command(sender: *mut AnyObject) -> bool {
    let has_plist = !sender.is_null() && {
        // SAFETY: `sender` is a non-null live main-thread Objective-C object.
        let ok: bool = unsafe { msg_send![sender, respondsToSelector: sel!(propertyList)] };
        ok
    };
    let token = if has_plist {
        // SAFETY: `sender` is a live main-thread object responding to `propertyList`.
        unsafe { extract_rune_token(sender) }
    } else {
        None
    };
    if has_plist && token.is_none() {
        return false;
    }
    can_perform_token(token)
}

/// Registers `validateCommand:` and `runeMenuCommand:` on `RuneView` so commands validate and
/// dispatch directly on the first responder (supporting both standalone and embedded `RuneView`).
///
/// # Safety
/// Must be called once while constructing `RuneView`'s `UIView` subclass.
pub(crate) unsafe fn register_view_methods(builder: &mut ClassBuilder) {
    // SAFETY: method signatures match UIKit's `UIResponder` ABI contracts.
    unsafe {
        builder.add_method(
            sel!(validateCommand:),
            view_validate_command as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject),
        );
        builder.add_method(
            sel!(runeMenuCommand:),
            view_perform_menu_command as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject),
        );
    }
}

extern "C" fn view_validate_command(this: *mut AnyObject, _cmd: Sel, command: *mut AnyObject) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if this.is_null() || command.is_null() {
            return;
        }
        // SAFETY: `this` is a live `RuneView` on the main thread; check superclass support first.
        unsafe {
            if let Some(superclass) = AnyClass::get(c"UIView") {
                let has_super: bool =
                    msg_send![superclass, instancesRespondToSelector: sel!(validateCommand:)];
                if has_super {
                    let _: () = msg_send![super(&*this, superclass), validateCommand: command];
                }
            }
            let _handled = handle_validate_command(command);
        }
    }))
    .is_err()
    {
        eprintln!("rune: iOS menu validateCommand callback panicked");
    }
}

extern "C" fn view_perform_menu_command(_this: *mut AnyObject, _cmd: Sel, sender: *mut AnyObject) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: UIKit delivers `runeMenuCommand:` on the main thread with a live `UICommand *`.
        unsafe { handle_perform_command(sender) };
    }))
    .is_err()
    {
        eprintln!("rune: iOS menu command callback panicked");
    }
}