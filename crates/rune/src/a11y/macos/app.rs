//! `NSApplication` accessibility hooks for `AXManualAccessibility` and
//! `AXEnhancedUserInterface` on macOS.
//!
//! Many assistive and window-management clients (VoiceOver in certain launch orders,
//! Voice Control, Raycast, Rectangle, UI automation tools) request lazy accessibility
//! activation by setting `AXManualAccessibility = YES` or `AXEnhancedUserInterface = YES`
//! on the app's `NSApplication` element via `AXUIElementSetAttributeValue`, without first
//! querying any window's `NSView`.
//!
//! Rune hooks the four informal `NSAccessibility` methods (`accessibilityAttributeNames`,
//! `accessibilityIsAttributeSettable:`, `accessibilityAttributeValue:`, and
//! `accessibilitySetValue:forAttribute:`) directly on `NSApplication`'s own class (below
//! any `NSKVONotifying_` KVO subclass) once per class, without altering `NSApplication`'s
//! isa or mutating `NSObject`.

#![allow(unsafe_code)]

use std::collections::HashSet;
use std::ffi::{CStr, c_char, c_void};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject, Bool, Sel};
use objc2::{MainThreadMarker, class, msg_send, sel};
use objc2_app_kit::NSApplication;
use objc2_foundation::{NSArray, NSNumber, ns_string};

use super::super::Shared;
use super::state::{AppAxAttr, AppAxRegistry, WindowRegistration};

unsafe extern "C" {
    fn class_getInstanceMethod(class: *const AnyClass, selector: Sel) -> *const c_void;
    fn method_getImplementation(method: *const c_void) -> *const c_void;
    fn method_getTypeEncoding(method: *const c_void) -> *const c_char;
    fn method_setImplementation(method: *const c_void, imp: *const c_void) -> *const c_void;
    fn class_addMethod(
        class: *const AnyClass,
        selector: Sel,
        imp: *const c_void,
        types: *const c_char,
    ) -> Bool;
    fn imp_implementationWithBlock(block: *const c_void) -> *const c_void;
    fn imp_removeBlock(imp: *const c_void) -> Bool;
}

#[cfg(target_arch = "aarch64")]
const IS_SETTABLE_TYPES: &CStr = c"B@:@";
#[cfg(not(target_arch = "aarch64"))]
const IS_SETTABLE_TYPES: &CStr = c"c@:@";

/// Classes whose `NSAccessibility` informal-protocol methods Rune has already hooked.
static HOOKED: Mutex<Option<HashSet<usize>>> = Mutex::new(None);

/// Process-wide `NSApplication` accessibility activation registry.
static REGISTRY: OnceLock<Arc<AppAxRegistry>> = OnceLock::new();

fn global_registry() -> &'static Arc<AppAxRegistry> {
    REGISTRY.get_or_init(|| Arc::new(AppAxRegistry::new()))
}

/// Installs the `AXManualAccessibility` / `AXEnhancedUserInterface` hooks on
/// `NSApplication.sharedApplication`'s own class once per process on the main thread.
pub(crate) fn install() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let app = NSApplication::sharedApplication(mtm);
    // SAFETY: `app` is the live `NSApplication` singleton on the main thread.
    unsafe { install_on_object(&app, Arc::clone(global_registry()), workspace_at_active) };
}

/// Registers a mounted macOS window or overlay adapter with the app-level registry.
pub(super) fn register_window(shared: &Arc<Shared>) -> (WindowRegistration, Arc<AtomicBool>) {
    global_registry().register(shared)
}

/// Records a direct `NSView` accessibility query (`ActivationHandler::request_initial_tree`).
pub(super) fn note_direct_view_activation(direct_view_active: &AtomicBool) {
    global_registry().note_direct_view_activation(direct_view_active);
}

/// Re-evaluates deferred deactivation after `NSWorkspace` accessibility options change.
pub(super) fn on_workspace_display_options_changed() {
    global_registry().workspace_changed(workspace_at_active());
}

/// Whether app-level `AXManualAccessibility` / `AXEnhancedUserInterface` is already active
/// without initializing the registry or hooking `NSApplication`.
pub(super) fn app_ax_active() -> bool {
    REGISTRY.get().is_some_and(|registry| registry.is_active())
}

/// Whether app-level `AXEnhancedUserInterface` (or a deferred `NSWorkspace` AT hold) is
/// active, without initializing the registry or hooking `NSApplication`. Returns `false` when
/// only `AXManualAccessibility` is set.
pub(super) fn enhanced_ui_active() -> bool {
    REGISTRY.get().is_some_and(|registry| registry.screen_reader_active())
}

/// Probes `NSWorkspace.sharedWorkspace` for an active system assistive client
/// (VoiceOver or Switch Control, macOS 10.13+).
pub(super) fn workspace_at_active() -> bool {
    // SAFETY: `NSWorkspace.sharedWorkspace` is a process-lifetime AppKit singleton;
    // both BOOL getters are guarded with `respondsToSelector:`.
    unsafe {
        let workspace: *mut AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
        if workspace.is_null() {
            return false;
        }
        let vo_ok: Bool = msg_send![workspace, respondsToSelector: sel!(isVoiceOverEnabled)];
        if vo_ok.as_bool() {
            let vo: Bool = msg_send![workspace, isVoiceOverEnabled];
            if vo.as_bool() {
                return true;
            }
        }
        let sc_ok: Bool = msg_send![workspace, respondsToSelector: sel!(isSwitchControlEnabled)];
        if sc_ok.as_bool() {
            let sc: Bool = msg_send![workspace, isSwitchControlEnabled];
            if sc.as_bool() {
                return true;
            }
        }
        false
    }
}

/// The object's own class, below any KVO subclass (`NSKVONotifying_`).
fn own_class(object: &AnyObject) -> Option<&'static AnyClass> {
    std::iter::successors(Some(object.class()), |c| c.superclass())
        .find(|c| !c.name().to_bytes().starts_with(b"NSKVONotifying_"))
}

/// Classifies an Objective-C `NSAccessibilityAttributeName` without sending `isEqualToString:`
/// to null or non-string pointers.
unsafe fn classify_attr(attribute: *mut AnyObject) -> Option<AppAxAttr> {
    if attribute.is_null() {
        return None;
    }
    // SAFETY: `attribute` is checked non-null and guaranteed by the caller to be a valid ObjC object.
    let responds: Bool = unsafe { msg_send![attribute, respondsToSelector: sel!(isEqualToString:)] };
    if !responds.as_bool() {
        return None;
    }
    // SAFETY: `attribute` responds to `isEqualToString:`; `ns_string!` produces static `NSString`s.
    unsafe {
        let is_manual: Bool =
            msg_send![attribute, isEqualToString: ns_string!("AXManualAccessibility")];
        if is_manual.as_bool() {
            return Some(AppAxAttr::ManualAccessibility);
        }
        let is_enhanced: Bool =
            msg_send![attribute, isEqualToString: ns_string!("AXEnhancedUserInterface")];
        if is_enhanced.as_bool() {
            return Some(AppAxAttr::EnhancedUserInterface);
        }
    }
    None
}

/// Parses a boolean value sent to `accessibilitySetValue:forAttribute:`.
/// `nil` clears the attribute (`Some(false)`); values implementing `boolValue` (`NSNumber`,
/// `CFBoolean`, `NSString`) yield their boolean value; unsupported objects return `None`.
unsafe fn parse_ax_bool(value: *mut AnyObject) -> Option<bool> {
    if value.is_null() {
        return Some(false);
    }
    // SAFETY: `value` is checked non-null and guaranteed by the caller to be a valid ObjC object.
    let responds: Bool = unsafe { msg_send![value, respondsToSelector: sel!(boolValue)] };
    if !responds.as_bool() {
        return None;
    }
    // SAFETY: `value` responds to `boolValue` returning an ObjC `BOOL`.
    let flag: Bool = unsafe { msg_send![value, boolValue] };
    Some(flag.as_bool())
}

#[derive(Clone)]
enum OrigSlot {
    /// `class` itself defined the selector; `Arc<AtomicUsize>` holds its replaced IMP.
    Replaced(Arc<AtomicUsize>),
    /// `class` inherited the selector from `parent`; forward via `msg_send![super(...), ...]`.
    Inherited(&'static AnyClass),
    /// Neither `class` nor its superclasses implemented the selector.
    None,
}

unsafe fn call_orig_attr_names(this: *mut AnyObject, slot: &OrigSlot) -> *mut AnyObject {
    if this.is_null() {
        return std::ptr::null_mut();
    }
    match slot {
        OrigSlot::Replaced(orig) => {
            let addr = orig.load(Ordering::Acquire);
            if addr == 0 {
                return std::ptr::null_mut();
            }
            // SAFETY: `addr` is the original IMP for `-(NSArray *)accessibilityAttributeNames`.
            let imp = unsafe {
                std::mem::transmute::<usize, unsafe extern "C" fn(*mut AnyObject, Sel) -> *mut AnyObject>(addr)
            };
            // SAFETY: `this` is a valid ObjC object and `imp` matches the selector ABI.
            unsafe { imp(this, sel!(accessibilityAttributeNames)) }
        }
        OrigSlot::Inherited(parent) => {
            // SAFETY: `this` is a live instance of a subclass of `parent`, which implements the selector.
            unsafe { msg_send![super(&*this, *parent), accessibilityAttributeNames] }
        }
        OrigSlot::None => std::ptr::null_mut(),
    }
}

unsafe fn call_orig_is_settable(
    this: *mut AnyObject,
    attribute: *mut AnyObject,
    slot: &OrigSlot,
) -> Bool {
    if this.is_null() {
        return Bool::NO;
    }
    match slot {
        OrigSlot::Replaced(orig) => {
            let addr = orig.load(Ordering::Acquire);
            if addr == 0 {
                return Bool::NO;
            }
            // SAFETY: `addr` is the original IMP for `-(BOOL)accessibilityIsAttributeSettable:`.
            let imp = unsafe {
                std::mem::transmute::<
                    usize,
                    unsafe extern "C" fn(*mut AnyObject, Sel, *mut AnyObject) -> Bool,
                >(addr)
            };
            // SAFETY: `this` and `attribute` are passed verbatim from AppKit with matching ABI.
            unsafe { imp(this, sel!(accessibilityIsAttributeSettable:), attribute) }
        }
        OrigSlot::Inherited(parent) => {
            // SAFETY: `this` is a live instance of a subclass of `parent`, which implements the selector.
            unsafe { msg_send![super(&*this, *parent), accessibilityIsAttributeSettable: attribute] }
        }
        OrigSlot::None => Bool::NO,
    }
}

unsafe fn call_orig_attr_value(
    this: *mut AnyObject,
    attribute: *mut AnyObject,
    slot: &OrigSlot,
) -> *mut AnyObject {
    if this.is_null() {
        return std::ptr::null_mut();
    }
    match slot {
        OrigSlot::Replaced(orig) => {
            let addr = orig.load(Ordering::Acquire);
            if addr == 0 {
                return std::ptr::null_mut();
            }
            // SAFETY: `addr` is the original IMP for `-(id)accessibilityAttributeValue:`.
            let imp = unsafe {
                std::mem::transmute::<
                    usize,
                    unsafe extern "C" fn(*mut AnyObject, Sel, *mut AnyObject) -> *mut AnyObject,
                >(addr)
            };
            // SAFETY: `this` and `attribute` are passed verbatim from AppKit with matching ABI.
            unsafe { imp(this, sel!(accessibilityAttributeValue:), attribute) }
        }
        OrigSlot::Inherited(parent) => {
            // SAFETY: `this` is a live instance of a subclass of `parent`, which implements the selector.
            unsafe { msg_send![super(&*this, *parent), accessibilityAttributeValue: attribute] }
        }
        OrigSlot::None => std::ptr::null_mut(),
    }
}

unsafe fn call_orig_set_value(
    this: *mut AnyObject,
    value: *mut AnyObject,
    attribute: *mut AnyObject,
    slot: &OrigSlot,
) {
    if this.is_null() {
        return;
    }
    match slot {
        OrigSlot::Replaced(orig) => {
            let addr = orig.load(Ordering::Acquire);
            if addr == 0 {
                return;
            }
            // SAFETY: `addr` is the original IMP for `-(void)accessibilitySetValue:forAttribute:`.
            let imp = unsafe {
                std::mem::transmute::<
                    usize,
                    unsafe extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject),
                >(addr)
            };
            // SAFETY: `this`, `value`, and `attribute` match the selector ABI.
            unsafe { imp(this, sel!(accessibilitySetValue:forAttribute:), value, attribute) };
        }
        OrigSlot::Inherited(parent) => {
            // SAFETY: `this` is a live instance of a subclass of `parent`, which implements the selector.
            unsafe {
                let _: () = msg_send![
                    super(&*this, *parent),
                    accessibilitySetValue: value,
                    forAttribute: attribute
                ];
            }
        }
        OrigSlot::None => {}
    }
}

/// Hooks `selector` on `class` without modifying any superclass. If `class` defines
/// `selector` directly, its IMP is swapped; if inherited, a new method is added to `class`.
unsafe fn install_selector(
    class: &'static AnyClass,
    selector: Sel,
    fallback_types: &'static CStr,
    build_imp: impl FnOnce(OrigSlot) -> *const c_void,
) -> Option<OrigSlot> {
    // SAFETY: `class` is a registered ObjC class and installation is serialized by `HOOKED`.
    unsafe {
        let method = class_getInstanceMethod(class, selector);
        if method.is_null() {
            let slot = OrigSlot::None;
            let imp = build_imp(slot.clone());
            if imp.is_null() {
                return None;
            }
            if class_addMethod(class, selector, imp, fallback_types.as_ptr()).as_bool() {
                return Some(slot);
            }
            let _removed = imp_removeBlock(imp);
            return None;
        }
        let parent = class.superclass();
        let parent_method = parent.map_or(std::ptr::null(), |p| class_getInstanceMethod(p, selector));
        if method != parent_method {
            let original = Arc::new(AtomicUsize::new(method_getImplementation(method) as usize));
            let slot = OrigSlot::Replaced(Arc::clone(&original));
            let imp = build_imp(slot.clone());
            if imp.is_null() {
                return None;
            }
            let prev = method_setImplementation(method, imp);
            original.store(prev as usize, Ordering::Release);
            Some(slot)
        } else if let Some(parent) = parent {
            let raw_types = method_getTypeEncoding(method);
            let types = if raw_types.is_null() { fallback_types.as_ptr() } else { raw_types };
            let slot = OrigSlot::Inherited(parent);
            let imp = build_imp(slot.clone());
            if imp.is_null() {
                return None;
            }
            if class_addMethod(class, selector, imp, types).as_bool() {
                Some(slot)
            } else {
                let _removed = imp_removeBlock(imp);
                None
            }
        } else {
            None
        }
    }
}

/// Seeds `registry` if `object` already had `AXEnhancedUserInterface` or `AXManualAccessibility`
/// set to `YES` before Rune installed its hooks, checking `accessibilityAttributeNames` first
/// so AppKit never raises `NSAccessibilityException` for an unrecognized attribute.
unsafe fn seed_existing_attributes(
    object: &AnyObject,
    registry: &AppAxRegistry,
    workspace_at_probe: fn() -> bool,
    attr_names_orig: &OrigSlot,
    attr_value_orig: &OrigSlot,
) {
    autoreleasepool(|_| {
        let this = (object as *const AnyObject).cast_mut();
        // SAFETY: `this` is a valid ObjC object; `attr_names_orig` is its original implementation.
        let names = unsafe { call_orig_attr_names(this, attr_names_orig) };
        if names.is_null() {
            return;
        }
        for (attr, ns_name) in [
            (AppAxAttr::EnhancedUserInterface, ns_string!("AXEnhancedUserInterface")),
            (AppAxAttr::ManualAccessibility, ns_string!("AXManualAccessibility")),
        ] {
            // SAFETY: `names` is an `NSArray` returned by `accessibilityAttributeNames`; `ns_name` is static.
            let present: Bool = unsafe { msg_send![names, containsObject: ns_name] };
            if !present.as_bool() {
                continue;
            }
            let attr_ptr = (ns_name as *const objc2_foundation::NSString)
                .cast::<AnyObject>()
                .cast_mut();
            // SAFETY: `ns_name` was confirmed present in `names`, so `accessibilityAttributeValue:` will not throw.
            let value = unsafe { call_orig_attr_value(this, attr_ptr, attr_value_orig) };
            // SAFETY: `value` is either null or a live autoreleased ObjC object returned above.
            if unsafe { parse_ax_bool(value) } == Some(true) {
                registry.set_attr(attr, true, workspace_at_probe());
            }
        }
    });
}

/// Hooks `AXManualAccessibility` and `AXEnhancedUserInterface` on `object`'s own class (below
/// any KVO subclass) once per class. Exposed to `app_tests.rs` so unit tests can exercise real
/// ObjC method dispatch on isolated `NSObject` subclasses without mutating global `NSApplication`.
pub(super) unsafe fn install_on_object(
    object: &AnyObject,
    registry: Arc<AppAxRegistry>,
    workspace_at_probe: fn() -> bool,
) {
    let Some(class) = own_class(object) else { return };
    let key = class as *const AnyClass as usize;
    let seeded_slots = {
        let mut guard = HOOKED.lock().unwrap_or_else(|e| e.into_inner());
        let hooked = guard.get_or_insert_with(HashSet::new);
        if hooked.contains(&key) {
            return;
        }

        // 1. `-(BOOL)accessibilityIsAttributeSettable:(NSString *)attribute`
        // SAFETY: `class` is registered and `block` matches `BOOL (^)(id, id)` for this selector.
        let is_settable_orig = unsafe {
            install_selector(
                class,
                sel!(accessibilityIsAttributeSettable:),
                IS_SETTABLE_TYPES,
                |orig| {
                    let block = block2::RcBlock::new(
                        move |this: *mut AnyObject, attribute: *mut AnyObject| -> Bool {
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                // SAFETY: `attribute` is passed by AppKit as an ObjC object or nil.
                                if classify_attr(attribute).is_some() {
                                    return Bool::YES;
                                }
                                // SAFETY: `this` and `attribute` match the original selector ABI.
                                call_orig_is_settable(this, attribute, &orig)
                            }))
                            .unwrap_or(Bool::NO)
                        },
                    );
                    // SAFETY: `block` is a valid ObjC block whose signature matches this selector's IMP ABI.
                    imp_implementationWithBlock(block2::RcBlock::as_ptr(&block).cast())
                },
            )
        };

        // 2. `-(NSArray *)accessibilityAttributeNames`
        // SAFETY: `class` is registered and `block` matches `id (^)(id)` for this selector.
        let attr_names_orig = unsafe {
            install_selector(class, sel!(accessibilityAttributeNames), c"@@:", |orig| {
                let block = block2::RcBlock::new(move |this: *mut AnyObject| -> *mut AnyObject {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        // SAFETY: `this` is passed by AppKit for `accessibilityAttributeNames`.
                        let base = call_orig_attr_names(this, &orig);
                        let manual = ns_string!("AXManualAccessibility");
                        let enhanced = ns_string!("AXEnhancedUserInterface");
                        if base.is_null() {
                            let arr = NSArray::from_slice(&[manual, enhanced]);
                            return Retained::autorelease_return(arr).cast::<AnyObject>();
                        }
                        // SAFETY: `base` is a non-null `NSArray`; `arrayByAddingObject:` returns an autoreleased array.
                        let mut out = base;
                        let has_manual: Bool = msg_send![out, containsObject: manual];
                        if !has_manual.as_bool() {
                            out = msg_send![out, arrayByAddingObject: manual];
                        }
                        let has_enhanced: Bool = msg_send![out, containsObject: enhanced];
                        if !has_enhanced.as_bool() {
                            out = msg_send![out, arrayByAddingObject: enhanced];
                        }
                        out
                    }))
                    .unwrap_or_else(|_| {
                        // SAFETY: panic fallback forwards directly to the original implementation.
                        call_orig_attr_names(this, &orig)
                    })
                });
                // SAFETY: `block` is a valid ObjC block whose signature matches this selector's IMP ABI.
                imp_implementationWithBlock(block2::RcBlock::as_ptr(&block).cast())
            })
        };

        // 3. `-(id)accessibilityAttributeValue:(NSString *)attribute`
        let val_registry = Arc::clone(&registry);
        // SAFETY: `class` is registered and `block` matches `id (^)(id, id)` for this selector.
        let attr_value_orig = unsafe {
            install_selector(class, sel!(accessibilityAttributeValue:), c"@@:@", |orig| {
                let block = block2::RcBlock::new(
                    move |this: *mut AnyObject, attribute: *mut AnyObject| -> *mut AnyObject {
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            // SAFETY: `attribute` is passed by AppKit as an ObjC object or nil.
                            if let Some(attr) = classify_attr(attribute) {
                                let num = NSNumber::new_bool(val_registry.attr_value(attr));
                                return Retained::autorelease_return(num).cast::<AnyObject>();
                            }
                            // SAFETY: `this` and `attribute` match the original selector ABI.
                            call_orig_attr_value(this, attribute, &orig)
                        }))
                        .unwrap_or(std::ptr::null_mut())
                    },
                );
                // SAFETY: `block` is a valid ObjC block whose signature matches this selector's IMP ABI.
                imp_implementationWithBlock(block2::RcBlock::as_ptr(&block).cast())
            })
        };

        // 4. `-(void)accessibilitySetValue:(id)value forAttribute:(NSString *)attribute`
        let set_registry = Arc::clone(&registry);
        let orig_settable_for_set = is_settable_orig.clone().unwrap_or(OrigSlot::None);
        // SAFETY: `class` is registered and `block` matches `void (^)(id, id, id)` for this selector.
        let set_value_orig = unsafe {
            install_selector(
                class,
                sel!(accessibilitySetValue:forAttribute:),
                c"v@:@@",
                |orig| {
                    let block = block2::RcBlock::new(
                        move |this: *mut AnyObject, value: *mut AnyObject, attribute: *mut AnyObject| {
                            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                // SAFETY: `attribute` is passed by AppKit as an ObjC object or nil.
                                if let Some(attr) = classify_attr(attribute) {
                                    // SAFETY: `value` is passed by AppKit as an ObjC object or nil.
                                    if let Some(enabled) = parse_ax_bool(value) {
                                        set_registry.set_attr(attr, enabled, workspace_at_probe());
                                    }
                                    // Forward to original only when original reports the attribute
                                    // settable (e.g. AppKit's own `AXEnhancedUserInterface`), so
                                    // `AXManualAccessibility` never triggers `NSAccessibilityException`.
                                    // SAFETY: `this` and `attribute` match the original selector ABI.
                                    let orig_settable =
                                        call_orig_is_settable(this, attribute, &orig_settable_for_set);
                                    if orig_settable.as_bool() {
                                        // SAFETY: `this`, `value`, and `attribute` match the original ABI.
                                        call_orig_set_value(this, value, attribute, &orig);
                                    }
                                    return;
                                }
                                // SAFETY: `this`, `value`, and `attribute` match the original ABI.
                                call_orig_set_value(this, value, attribute, &orig);
                            }))
                            .is_err()
                            {
                                eprintln!("rune: macOS NSApplication accessibility hook panicked");
                            }
                        },
                    );
                    // SAFETY: `block` is a valid ObjC block whose signature matches this selector's IMP ABI.
                    imp_implementationWithBlock(block2::RcBlock::as_ptr(&block).cast())
                },
            )
        };

        if is_settable_orig.is_some()
            || attr_names_orig.is_some()
            || attr_value_orig.is_some()
            || set_value_orig.is_some()
        {
            hooked.insert(key);
        }
        (attr_names_orig, attr_value_orig)
    };

    if let (Some(names_orig), Some(val_orig)) = seeded_slots {
        // SAFETY: `HOOKED` lock is released; `object` is a live ObjC instance on the caller's thread.
        unsafe { seed_existing_attributes(object, &registry, workspace_at_probe, &names_orig, &val_orig) };
    }
}

#[cfg(test)]
#[path = "app_tests.rs"]
mod tests;
