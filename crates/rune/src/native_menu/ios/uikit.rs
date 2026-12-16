//! UIKit `UIMenuBuilder` / `UIMenuSystem` / `UIMenu` / `UIKeyCommand` / `UICommand` adapter
//! for iOS and iPadOS.
//!
//! Every Objective-C class and selector lookup is guarded with `lookup_class(...)` and
//! `respondsToSelector:` / `instancesRespondToSelector:`, and every `extern "C"` callback is
//! wrapped in `std::panic::catch_unwind` so panics never unwind across Objective-C FFI.

#![allow(unsafe_code)]

use std::ptr;

use rune_objc::foundation::NSThread;
use rune_objc::{
    AnyObject, BOOL, Class, NSString, Retained, Sel, from_objc_bool, lookup_class, msg_send,
    msg_send_super, objc_bool, sel,
};

use super::{
    CommandToken, EntryPlan, TopMenuPlan, UI_MENU_ID_ABOUT, UI_MENU_ID_APPLICATION,
    UI_MENU_ID_EDIT, UI_MENU_ID_FILE, UI_MENU_ID_HELP, UI_MENU_ID_ROOT, UI_MENU_ID_WINDOW,
    UI_MENU_OPTIONS_DISPLAY_INLINE, can_perform_token, key_input, resolve_token, snapshot_active,
    validate_token,
};

/// Returns `true` when `obj` (instance or class) responds to `selector`.
///
/// # Safety
/// `obj` must be a valid non-null Objective-C object or class pointer.
#[inline]
unsafe fn responds_to(obj: *const AnyObject, selector: Sel) -> bool {
    // SAFETY: caller guarantees `obj` is a valid non-null Objective-C object or class.
    let ok: BOOL = unsafe { msg_send![obj, respondsToSelector: selector] };
    from_objc_bool(ok)
}

#[inline]
fn class_ptr(cls: &Class) -> *const AnyObject {
    ptr::from_ref(cls).cast::<AnyObject>()
}

struct UiClasses {
    menu: &'static Class,
    cmd: &'static Class,
    key_cmd: Option<&'static Class>,
    array: &'static Class,
    has_key_cmd_factory: bool,
}

impl UiClasses {
    /// Looks up the required UIKit menu classes and verifies their factory selectors.
    ///
    /// # Safety
    /// Must be called on UIKit's main thread.
    unsafe fn load() -> Option<Self> {
        let menu = lookup_class(c"UIMenu")?;
        let cmd = lookup_class(c"UICommand")?;
        let array = lookup_class(c"NSMutableArray")?;
        // SAFETY: checking class selector availability on verified Objective-C classes on the main thread.
        let (has_menu_factory, has_cmd_factory) = unsafe {
            let m = responds_to(
                class_ptr(menu),
                sel!(menuWithTitle:image:identifier:options:children:),
            );
            let c = responds_to(
                class_ptr(cmd),
                sel!(commandWithTitle:image:action:propertyList:),
            );
            (m, c)
        };
        if !has_menu_factory || !has_cmd_factory {
            return None;
        }
        let key_cmd = lookup_class(c"UIKeyCommand");
        let has_key_cmd_factory = key_cmd.is_some_and(|cls| {
            // SAFETY: checking class selector availability on verified `UIKeyCommand` class.
            unsafe {
                responds_to(
                    class_ptr(cls),
                    sel!(commandWithTitle:image:action:input:modifierFlags:propertyList:),
                )
            }
        });
        Some(Self { menu, cmd, key_cmd, array, has_key_cmd_factory })
    }
}

/// Schedules a rebuild of `UIMenuSystem.mainSystem` on the UIKit main thread when `UIApplication`
/// and `UIMenuSystem` are live.
pub(crate) fn request_rebuild() {
    if !NSThread::is_main_thread() {
        return;
    }
    let Some(app_cls) = lookup_class(c"UIApplication") else {
        return;
    };
    // SAFETY: main thread; checking `UIApplication.sharedApplication` before touching `UIMenuSystem`.
    let app: *mut AnyObject = unsafe {
        if !responds_to(class_ptr(app_cls), sel!(sharedApplication)) {
            return;
        }
        msg_send![app_cls, sharedApplication]
    };
    if app.is_null() {
        return;
    }
    let Some(sys_cls) = lookup_class(c"UIMenuSystem") else {
        return;
    };
    // SAFETY: main thread with a live `UIApplication`; every selector is guarded before send.
    unsafe {
        if !responds_to(class_ptr(sys_cls), sel!(mainSystem)) {
            return;
        }
        let main_system: *mut AnyObject = msg_send![sys_cls, mainSystem];
        if main_system.is_null() {
            return;
        }
        if responds_to(main_system.cast_const(), sel!(setNeedsRebuild)) {
            let (): () = msg_send![main_system, setNeedsRebuild];
        }
    }
}

/// Returns `true` when `builder.system` is `UIMenuSystem.mainSystem`.
///
/// # Safety
/// `builder` must be non-null and a live `id<UIMenuBuilder>` on the main thread.
unsafe fn is_main_menu_system(builder: *mut AnyObject) -> bool {
    let Some(sys_cls) = lookup_class(c"UIMenuSystem") else {
        return false;
    };
    // SAFETY: main thread; `builder` is a live `UIMenuBuilder` and selectors are checked first.
    unsafe {
        if !responds_to(builder.cast_const(), sel!(system))
            || !responds_to(class_ptr(sys_cls), sel!(mainSystem))
        {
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
        if !responds_to(system.cast_const(), sel!(isEqual:)) {
            return false;
        }
        let eq: BOOL = msg_send![system, isEqual: main_system];
        from_objc_bool(eq)
    }
}

/// Allocates an `NSMutableArray` with initial `capacity`.
///
/// # Safety
/// Must be called on the main thread with a valid `NSMutableArray` class.
unsafe fn new_mutable_array(
    array_cls: &'static Class,
    capacity: usize,
) -> Option<Retained<AnyObject>> {
    // SAFETY: `NSMutableArray` `alloc`/`initWithCapacity:` returns a `+1` owned instance or nil.
    unsafe {
        let alloc: *mut AnyObject = msg_send![array_cls, alloc];
        if alloc.is_null() {
            return None;
        }
        let raw: *mut AnyObject = msg_send![alloc, initWithCapacity: capacity];
        Retained::from_retained(raw)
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
    let ident_ptr: *const AnyObject = ns_ident.as_ref().map_or(ptr::null(), NSString::as_objc_ptr);
    // SAFETY: `UIMenu` class and factory selector were verified in `UiClasses::load`.
    // `menuWithTitle:image:identifier:options:children:` returns a `+0` autoreleased `UIMenu *` or nil.
    let raw: *mut AnyObject = unsafe {
        msg_send![
            classes.menu,
            menuWithTitle: ns_title.as_objc_ptr(),
            image: ptr::null::<AnyObject>(),
            identifier: ident_ptr,
            options: options,
            children: ptr::from_ref(children)
        ]
    };
    // SAFETY: `raw` is null or a valid `UIMenu *`.
    unsafe { Retained::retain_raw(raw) }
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
            let token_str = CommandToken { generation, command_id: *command_id }.encode();
            let ns_token = NSString::from_str(&token_str);
            let (raw, is_key_cmd) = if let (Some(key_eq), Some(key_cls)) =
                (key.as_ref(), classes.key_cmd.filter(|_| classes.has_key_cmd_factory))
            {
                let ns_input = key_input::resolve(&key_eq.input);
                // SAFETY: `UIKeyCommand` class and factory selector verified in `UiClasses::load`;
                // returns a `+0` autoreleased `UIKeyCommand *` or nil.
                let created: *mut AnyObject = unsafe {
                    msg_send![
                        key_cls,
                        commandWithTitle: ns_title.as_objc_ptr(),
                        image: ptr::null::<AnyObject>(),
                        action: sel!(runeMenuCommand:),
                        input: ns_input.as_objc_ptr(),
                        modifierFlags: key_eq.modifier_flags,
                        propertyList: ns_token.as_objc_ptr()
                    ]
                };
                (created, true)
            } else {
                // SAFETY: `UICommand` class and factory selector verified in `UiClasses::load`;
                // returns a `+0` autoreleased `UICommand *` or nil.
                let created: *mut AnyObject = unsafe {
                    msg_send![
                        classes.cmd,
                        commandWithTitle: ns_title.as_objc_ptr(),
                        image: ptr::null::<AnyObject>(),
                        action: sel!(runeMenuCommand:),
                        propertyList: ns_token.as_objc_ptr()
                    ]
                };
                (created, false)
            };
            // SAFETY: `raw` is null or a valid `+0` `UICommand`/`UIKeyCommand`.
            let cmd = unsafe { Retained::retain_raw(raw) }?;
            let cmd_ptr = cmd.as_ptr().cast_const();
            // SAFETY: `cmd` is a freshly created `UICommand`/`UIKeyCommand`; setters are guarded.
            unsafe {
                if is_key_cmd && responds_to(cmd_ptr, sel!(setWantsPriorityOverSystemBehavior:)) {
                    let (): () = msg_send![
                        &cmd,
                        setWantsPriorityOverSystemBehavior: objc_bool(*wants_priority_over_system)
                    ];
                }
                if responds_to(cmd_ptr, sel!(setAttributes:)) {
                    let (): () = msg_send![&cmd, setAttributes: validation.uikit_attributes()];
                }
                if responds_to(cmd_ptr, sel!(setState:)) {
                    let (): () = msg_send![&cmd, setState: validation.uikit_state()];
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
            let (): () = unsafe { msg_send![&arr, addObject: elem.as_ptr()] };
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
        if let Some(inline) =
            unsafe { make_ui_menu(classes, "", None, UI_MENU_OPTIONS_DISPLAY_INLINE, &children) }
        {
            // SAFETY: `arr` is a live `NSMutableArray` and `inline` is a live `UIMenu`.
            let (): () = unsafe { msg_send![&arr, addObject: inline.as_ptr()] };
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
        if !responds_to(builder.cast_const(), sel!(menuForIdentifier:)) {
            return false;
        }
        let ident = NSString::from_str(identifier);
        let menu: *mut AnyObject = msg_send![builder, menuForIdentifier: ident.as_objc_ptr()];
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
        if !responds_to(builder.cast_const(), sel!(replaceMenuForIdentifier:withMenu:)) {
            return false;
        }
        let ident = NSString::from_str(identifier);
        let (): () = msg_send![
            builder,
            replaceMenuForIdentifier: ident.as_objc_ptr(),
            withMenu: ptr::from_ref(menu)
        ];
        true
    }
}

macro_rules! define_builder_insert {
    ($fn_name:ident, $s1:ident, $s2:ident) => {
        unsafe fn $fn_name(builder: *mut AnyObject, id: &str, menu: &AnyObject) -> bool {
            // SAFETY: guarded selector check on live `UIMenuBuilder`.
            unsafe {
                if !responds_to(builder.cast_const(), sel!($s1:$s2:)) {
                    return false;
                }
                let ident = NSString::from_str(id);
                let (): () =
                    msg_send![builder, $s1: ptr::from_ref(menu), $s2: ident.as_objc_ptr()];
                true
            }
        }
    };
}

define_builder_insert!(builder_insert_sibling_after, insertSiblingMenu, afterMenuForIdentifier);
define_builder_insert!(builder_insert_sibling_before, insertSiblingMenu, beforeMenuForIdentifier);
define_builder_insert!(builder_insert_child_start, insertChildMenu, atStartOfMenuForIdentifier);
define_builder_insert!(builder_insert_child_end, insertChildMenu, atEndOfMenuForIdentifier);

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

// TODO(rune-objc): remove bridge once platform::ios migrates
/// Populates `UIMenuSystem.mainSystem` from Rune's active menu plan inside `buildMenuWithBuilder:`.
///
/// # Safety
/// `builder` must be null or a live `id<UIMenuBuilder>` passed by UIKit on the main thread.
pub(crate) unsafe fn build_menu_with_builder(builder: *mut objc2::runtime::AnyObject) {
    let builder = builder.cast::<AnyObject>();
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
            let (): () = unsafe { msg_send![&arr, addObject: elem.as_ptr()] };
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
        let existing_sys =
            top.system_identifier.filter(|sys_id| unsafe { builder_has_menu(builder, sys_id) });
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
        if !responds_to(sender.cast_const(), sel!(action))
            || !responds_to(sender.cast_const(), sel!(propertyList))
        {
            return None;
        }
        let action: Option<Sel> = msg_send![sender, action];
        if action != Some(sel!(runeMenuCommand:)) {
            return None;
        }
        let plist: *mut AnyObject = msg_send![sender, propertyList];
        if plist.is_null() {
            return None;
        }
        let ns_string_cls = lookup_class(c"NSString")?;
        let is_str: BOOL = msg_send![plist, isKindOfClass: ptr::from_ref(ns_string_cls)];
        if !from_objc_bool(is_str) {
            return None;
        }
        let raw = NSString::read_ptr(plist.cast_const());
        CommandToken::decode(&raw)
    }
}

unsafe fn handle_validate_command_inner(command: *mut AnyObject) -> bool {
    // SAFETY: caller passes null or a live main-thread `UICommand *`.
    let Some(token) = (unsafe { extract_rune_token(command) }) else {
        return false;
    };
    let validation = validate_token(token);
    // SAFETY: `command` is a non-null live `UICommand *`; every selector is guarded before send.
    unsafe {
        if responds_to(command.cast_const(), sel!(setAttributes:)) {
            let current: usize = if responds_to(command.cast_const(), sel!(attributes)) {
                msg_send![command, attributes]
            } else {
                0
            };
            let next = validation.apply_attributes(current);
            let (): () = msg_send![command, setAttributes: next];
        }
        if responds_to(command.cast_const(), sel!(setState:)) {
            let (): () = msg_send![command, setState: validation.uikit_state()];
        }
    }
    true
}

// TODO(rune-objc): remove bridge once platform::ios migrates
/// Updates `command`'s `attributes` (`UIMenuElementAttributesDisabled`) and `state`
/// (`UIMenuElementStateOn`/`Off`) from Rune's live menu store when `command` is a Rune command.
/// Returns `true` if `command` belonged to Rune.
///
/// # Safety
/// `command` must be null or a live `UICommand *` passed by UIKit on the main thread.
pub(crate) unsafe fn handle_validate_command(command: *mut objc2::runtime::AnyObject) -> bool {
    // SAFETY: caller passes null or a live main-thread `UICommand *`; pointer cast preserves `+0`.
    unsafe { handle_validate_command_inner(command.cast::<AnyObject>()) }
}

unsafe fn handle_perform_command_inner(sender: *mut AnyObject) {
    // SAFETY: caller passes null or a live main-thread Objective-C object.
    let Some(token) = (unsafe { extract_rune_token(sender) }) else {
        return;
    };
    if let Some((sink, id)) = resolve_token(token) {
        sink(&id);
    }
}

// TODO(rune-objc): remove bridge once platform::ios migrates
/// Dispatches a selected Rune `UICommand` / `UIKeyCommand` into the active `App`'s action sink.
///
/// # Safety
/// `sender` must be null or a live Objective-C object passed by UIKit on the main thread.
pub(crate) unsafe fn handle_perform_command(sender: *mut objc2::runtime::AnyObject) {
    // SAFETY: caller passes null or a live main-thread Objective-C object; pointer cast preserves `+0`.
    unsafe { handle_perform_command_inner(sender.cast::<AnyObject>()) };
}

// TODO(rune-objc): remove bridge once platform::ios migrates
/// Answers `canPerformAction:@selector(runeMenuCommand:) withSender:` for both `RuneView` and
/// `RuneIosAppDelegate`.
///
/// # Safety
/// `sender` must be null or a live Objective-C object passed by UIKit on the main thread.
pub(crate) unsafe fn can_perform_menu_command(sender: *mut objc2::runtime::AnyObject) -> bool {
    let sender = sender.cast::<AnyObject>();
    let has_plist = !sender.is_null() && {
        // SAFETY: `sender` is a non-null live main-thread Objective-C object.
        unsafe { responds_to(sender.cast_const(), sel!(propertyList)) }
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

// TODO(rune-objc): remove bridge once platform::ios migrates
/// Registers `validateCommand:` and `runeMenuCommand:` on `RuneView` so commands validate and
/// dispatch directly on the first responder (supporting both standalone and embedded `RuneView`).
///
/// # Safety
/// Must be called once while constructing `RuneView`'s `UIView` subclass.
pub(crate) unsafe fn register_view_methods(builder: &mut objc2::runtime::ClassBuilder) {
    // SAFETY: method signatures match UIKit's `UIResponder` ABI contracts.
    unsafe {
        builder.add_method(
            objc2::sel!(validateCommand:),
            view_validate_command
                as extern "C" fn(
                    *mut objc2::runtime::AnyObject,
                    objc2::runtime::Sel,
                    *mut objc2::runtime::AnyObject,
                ),
        );
        builder.add_method(
            objc2::sel!(runeMenuCommand:),
            view_perform_menu_command
                as extern "C" fn(
                    *mut objc2::runtime::AnyObject,
                    objc2::runtime::Sel,
                    *mut objc2::runtime::AnyObject,
                ),
        );
    }
}

extern "C" fn view_validate_command(
    this: *mut objc2::runtime::AnyObject,
    _cmd: objc2::runtime::Sel,
    command: *mut objc2::runtime::AnyObject,
) {
    let this = this.cast::<AnyObject>();
    let command = command.cast::<AnyObject>();
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if this.is_null() || command.is_null() {
            return;
        }
        // SAFETY: `this` is a live `RuneView` on the main thread; check superclass support first.
        unsafe {
            if let Some(superclass) = lookup_class(c"UIView") {
                let has_super: BOOL =
                    msg_send![superclass, instancesRespondToSelector: sel!(validateCommand:)];
                if from_objc_bool(has_super) {
                    let (): () = msg_send_super![this, superclass, validateCommand: command];
                }
            }
            let _handled = handle_validate_command_inner(command);
        }
    }))
    .is_err()
    {
        eprintln!("rune: iOS menu validateCommand callback panicked");
    }
}

extern "C" fn view_perform_menu_command(
    _this: *mut objc2::runtime::AnyObject,
    _cmd: objc2::runtime::Sel,
    sender: *mut objc2::runtime::AnyObject,
) {
    let sender = sender.cast::<AnyObject>();
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: UIKit delivers `runeMenuCommand:` on the main thread with a live `UICommand *`.
        unsafe { handle_perform_command_inner(sender) };
    }))
    .is_err()
    {
        eprintln!("rune: iOS menu command callback panicked");
    }
}
