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

use std::ffi::{CStr, c_char, c_void};
use std::mem;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use rune_core::fx::FxHashSet;
use rune_objc::app_kit::NSApplication;
use rune_objc::foundation::{NSArray, NSNumber, NSThread};
use rune_objc::runtime::{class_addMethod, class_getName, class_getSuperclass, object_getClass};
use rune_objc::{
    AnyObject, BOOL, Class, ClassBuilder, Imp, NO, NSString, RcBlock, Sel, YES, autoreleasepool,
    class, from_objc_bool, lookup_class, msg_send, msg_send_super, sel,
};

#[doc(hidden)] pub struct StaticNSString(#[doc(hidden)] pub NSString);

// SAFETY: `NSString::from_str` creates an immutable `CFString` held for the process lifetime in a
// `OnceLock`; immutable `NSString` instances are safe to share across threads.
unsafe impl Send for StaticNSString {}
// SAFETY: See `Send` impl above.
unsafe impl Sync for StaticNSString {}

#[macro_export]
#[doc(hidden)]
macro_rules! ns_string {
    ($s:expr) => {{
        static CELL: std::sync::OnceLock<$crate::a11y_host::macos::app::StaticNSString> =
            std::sync::OnceLock::new();
        CELL.get_or_init(|| {
            $crate::a11y_host::macos::app::StaticNSString(rune_objc::NSString::from_str($s))
        })
        .0
        .as_objc_ptr()
    }};
}
#[doc(hidden)]
#[allow(unused_imports)]
pub use crate::ns_string;

use crate::a11y::Shared;
use super::state::{AppAxAttr, AppAxRegistry, WindowRegistration};

#[link(name = "objc", kind = "dylib")]
unsafe extern "C" {
    #[doc(hidden)]
    pub fn class_getInstanceMethod(class: *const Class, selector: Sel) -> *const c_void;
    #[doc(hidden)]
    pub fn method_getImplementation(method: *const c_void) -> *const c_void;
    fn method_getTypeEncoding(method: *const c_void) -> *const c_char;
    fn method_setImplementation(method: *const c_void, imp: *const c_void) -> *const c_void;
    fn imp_implementationWithBlock(block: *const c_void) -> *const c_void;
    fn imp_removeBlock(imp: *const c_void) -> BOOL;
}

#[cfg(target_arch = "aarch64")]
#[doc(hidden)] pub const IS_SETTABLE_TYPES: &CStr = c"B@:@";
#[cfg(not(target_arch = "aarch64"))]
#[doc(hidden)] pub const IS_SETTABLE_TYPES: &CStr = c"c@:@";

/// Classes whose `NSAccessibility` informal-protocol methods Rune has already hooked.
static HOOKED: Mutex<Option<FxHashSet<usize>>> = Mutex::new(None);

/// Process-wide `NSApplication` accessibility activation registry.
static REGISTRY: OnceLock<Arc<AppAxRegistry>> = OnceLock::new();

/// Unique sentinel address identifying `NSWorkspace` assistive-tech KVO registrations.
static WORKSPACE_AT_KVO_CTX: u8 = 0;

/// Process-lifetime KVO observer retained for `NSWorkspace.voiceOverEnabled` and
/// `switchControlEnabled`; never unregistered so headless/test teardown cannot mismatch.
static WORKSPACE_AT_OBSERVER: OnceLock<usize> = OnceLock::new();

fn workspace_at_kvo_context() -> *mut c_void {
    (&raw const WORKSPACE_AT_KVO_CTX).cast_mut().cast()
}

fn global_registry() -> &'static Arc<AppAxRegistry> {
    REGISTRY.get_or_init(|| Arc::new(AppAxRegistry::new()))
}

unsafe extern "C-unwind" fn on_workspace_at_kvo(
    _: *mut AnyObject,
    _: Sel,
    _key: *mut AnyObject,
    _object: *mut AnyObject,
    _change: *mut AnyObject,
    context: *mut c_void,
) {
    if context != workspace_at_kvo_context() {
        return;
    }
    // A panic must not unwind across the Objective-C KVO boundary.
    drop(std::panic::catch_unwind(|| {
        if NSThread::is_main_thread() {
            on_workspace_display_options_changed();
        } else {
            crate::platform::main_queue::on_main(on_workspace_display_options_changed);
        }
    }));
}

fn watch_workspace_at() {
    if WORKSPACE_AT_OBSERVER.get().is_some() || !NSThread::is_main_thread() {
        return;
    }
    let workspace = shared_workspace();
    if workspace.is_null() {
        return;
    }
    let mut installed = false;
    WORKSPACE_AT_OBSERVER.get_or_init(|| {
        const NAME: &CStr = c"RuneWorkspaceAtKvoObserver";
        let class = lookup_class(NAME).or_else(|| {
            let mut builder = ClassBuilder::new(class!(NSObject), NAME)?;
            // SAFETY: `on_workspace_at_kvo` matches
            // `observeValueForKeyPath:ofObject:change:context:` (three objects, a pointer, void).
            let imp = unsafe {
                mem::transmute::<
                    unsafe extern "C-unwind" fn(
                        *mut AnyObject,
                        Sel,
                        *mut AnyObject,
                        *mut AnyObject,
                        *mut AnyObject,
                        *mut c_void,
                    ),
                    Imp,
                >(on_workspace_at_kvo)
            };
            // SAFETY: `v@:@@@^v` matches the registered function pointer and KVO selector ABI.
            unsafe {
                builder.add_method(
                    sel!(observeValueForKeyPath:ofObject:change:context:),
                    imp,
                    c"v@:@@@^v",
                );
            }
            Some(builder.register())
        });
        let Some(class) = class else { return 0 };
        // SAFETY: `+new` on an `NSObject` subclass; the `+1` reference is kept for the process.
        let observer: *mut AnyObject = unsafe { msg_send![class, new] };
        if observer.is_null() {
            return 0;
        }
        let context = workspace_at_kvo_context();
        autoreleasepool(|| {
            for (getter, key_path) in [
                (sel!(isVoiceOverEnabled), "voiceOverEnabled"),
                (sel!(isSwitchControlEnabled), "switchControlEnabled"),
            ] {
                // SAFETY: `workspace` is the live `NSWorkspace` singleton on the main thread;
                // both properties are documented KVO-compliant (macOS 10.13+), and `observer`
                // and `context` live for the process, so the observer is never removed or freed.
                unsafe {
                    let ok: BOOL = msg_send![workspace, respondsToSelector: getter];
                    if !from_objc_bool(ok) {
                        continue;
                    }
                    let key = NSString::from_str(key_path);
                    let (): () = msg_send![
                        workspace,
                        addObserver: observer,
                        forKeyPath: key.as_objc_ptr(),
                        options: 0usize,
                        context: context
                    ];
                }
            }
        });
        installed = true;
        observer as usize
    });
    if installed {
        // Seed `voiceover_active` after attaching KVO so a process launched with VoiceOver
        // already on still emits a `true -> false` wake when VoiceOver turns off.
        on_workspace_display_options_changed();
    }
}

/// Installs the `AXManualAccessibility` / `AXEnhancedUserInterface` hooks on
/// `NSApplication.sharedApplication`'s own class and the once-per-process `NSWorkspace` KVO
/// observer for `voiceOverEnabled` / `switchControlEnabled` on the main thread.
#[doc(hidden)] pub fn install() {
    if !NSThread::is_main_thread() {
        return;
    }
    // SAFETY: `NSThread::is_main_thread()` returned `true` above.
    let app = unsafe { NSApplication::shared_application() };
    // SAFETY: `app` is the live `NSApplication` singleton on the main thread.
    unsafe {
        install_on_object(
            app.as_any_object(),
            Arc::clone(global_registry()),
            workspace_at_active,
        );
    }
    watch_workspace_at();
}

/// Registers a mounted macOS window or overlay adapter with the app-level registry.
#[doc(hidden)] pub fn register_window(shared: &Arc<Shared>) -> (WindowRegistration, Arc<AtomicBool>) {
    global_registry().register(shared)
}

/// Records a direct `NSView` accessibility query (`ActivationHandler::request_initial_tree`).
#[doc(hidden)] pub fn note_direct_view_activation(direct_view_active: &AtomicBool) {
    global_registry().note_direct_view_activation(direct_view_active);
}

/// Re-evaluates deferred deactivation and wakes registered windows when VoiceOver toggles
/// after `NSWorkspace` accessibility options or KVO state change.
#[doc(hidden)] pub fn on_workspace_display_options_changed() {
    let voiceover = voiceover_active();
    global_registry().workspace_changed(voiceover || switch_control_active(), voiceover);
}

/// Whether app-level `AXManualAccessibility` / `AXEnhancedUserInterface` is already active
/// without initializing the registry or hooking `NSApplication`.
#[doc(hidden)] pub fn app_ax_active() -> bool {
    REGISTRY.get().is_some_and(|registry| registry.is_active())
}

fn shared_workspace() -> *mut AnyObject {
    if lookup_class(c"NSWorkspace").is_none() {
        return ptr::null_mut();
    }
    // SAFETY: `NSWorkspace` class was confirmed present above; `sharedWorkspace` returns the
    // process-lifetime AppKit singleton or null.
    unsafe { msg_send![class!(NSWorkspace), sharedWorkspace] }
}

/// Probes `NSWorkspace.sharedWorkspace.isVoiceOverEnabled` (macOS 10.13+).
#[doc(hidden)] pub fn voiceover_active() -> bool {
    let workspace = shared_workspace();
    if workspace.is_null() {
        return false;
    }
    // SAFETY: `workspace` is the live `NSWorkspace` singleton; `isVoiceOverEnabled` is guarded
    // with `respondsToSelector:`.
    unsafe {
        let ok: BOOL = msg_send![workspace, respondsToSelector: sel!(isVoiceOverEnabled)];
        if !from_objc_bool(ok) {
            return false;
        }
        let vo: BOOL = msg_send![workspace, isVoiceOverEnabled];
        from_objc_bool(vo)
    }
}

fn switch_control_active() -> bool {
    let workspace = shared_workspace();
    if workspace.is_null() {
        return false;
    }
    // SAFETY: `workspace` is the live `NSWorkspace` singleton; `isSwitchControlEnabled` is
    // guarded with `respondsToSelector:`.
    unsafe {
        let ok: BOOL = msg_send![workspace, respondsToSelector: sel!(isSwitchControlEnabled)];
        if !from_objc_bool(ok) {
            return false;
        }
        let sc: BOOL = msg_send![workspace, isSwitchControlEnabled];
        from_objc_bool(sc)
    }
}

/// Probes `NSWorkspace.sharedWorkspace` for an active system assistive client
/// (VoiceOver or Switch Control, macOS 10.13+).
#[doc(hidden)] pub fn workspace_at_active() -> bool {
    voiceover_active() || switch_control_active()
}

#[doc(hidden)] pub fn class_name(cls: &'static Class) -> &'static CStr {
    // SAFETY: `cls` is a registered Objective-C class; `class_getName` returns a process-lifetime
    // NUL-terminated C string.
    unsafe { CStr::from_ptr(class_getName(ptr::from_ref(cls))) }
}

fn superclass(cls: &'static Class) -> Option<&'static Class> {
    // SAFETY: `cls` is a registered Objective-C class; `class_getSuperclass` returns null (for
    // root classes) or a process-lifetime superclass pointer.
    unsafe { class_getSuperclass(ptr::from_ref(cls)).as_ref() }
}

#[doc(hidden)] pub fn object_class(object: &AnyObject) -> Option<&'static Class> {
    // SAFETY: `object` is a live Objective-C instance; `object_getClass` returns a
    // process-lifetime class pointer (or null).
    unsafe { object_getClass(ptr::from_ref(object)).as_ref() }
}

/// The object's own class, below any KVO subclass (`NSKVONotifying_`).
fn own_class(object: &AnyObject) -> Option<&'static Class> {
    std::iter::successors(object_class(object), |&c| superclass(c))
        .find(|&c| !class_name(c).to_bytes().starts_with(b"NSKVONotifying_"))
}

/// Classifies an Objective-C `NSAccessibilityAttributeName` without sending `isEqualToString:`
/// to null or non-string pointers.
unsafe fn classify_attr(attribute: *mut AnyObject) -> Option<AppAxAttr> {
    if attribute.is_null() {
        return None;
    }
    // SAFETY: `attribute` is checked non-null and guaranteed by the caller to be a valid ObjC object.
    let responds: BOOL =
        unsafe { msg_send![attribute, respondsToSelector: sel!(isEqualToString:)] };
    if !from_objc_bool(responds) {
        return None;
    }
    // SAFETY: `attribute` responds to `isEqualToString:`; `ns_string!` produces static `NSString`s.
    unsafe {
        let is_manual: BOOL =
            msg_send![attribute, isEqualToString: ns_string!("AXManualAccessibility")];
        if from_objc_bool(is_manual) {
            return Some(AppAxAttr::ManualAccessibility);
        }
        let is_enhanced: BOOL =
            msg_send![attribute, isEqualToString: ns_string!("AXEnhancedUserInterface")];
        if from_objc_bool(is_enhanced) {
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
    let responds: BOOL = unsafe { msg_send![value, respondsToSelector: sel!(boolValue)] };
    if !from_objc_bool(responds) {
        return None;
    }
    // SAFETY: `value` responds to `boolValue` returning an ObjC `BOOL`.
    let flag: BOOL = unsafe { msg_send![value, boolValue] };
    Some(from_objc_bool(flag))
}

#[derive(Clone)]
enum OrigSlot {
    /// `class` itself defined the selector; `Arc<AtomicUsize>` holds its replaced IMP.
    Replaced(Arc<AtomicUsize>),
    /// `class` inherited the selector from `parent`; forward via `msg_send_super!`.
    Inherited(&'static Class),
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
                std::mem::transmute::<usize, unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject>(addr)
            };
            // SAFETY: `this` is a valid ObjC object and `imp` matches the selector ABI.
            unsafe { imp(this, sel!(accessibilityAttributeNames)) }
        }
        OrigSlot::Inherited(parent) => {
            // SAFETY: `this` is a live instance of a subclass of `parent`, which implements the selector.
            unsafe { msg_send_super![this, *parent, accessibilityAttributeNames] }
        }
        OrigSlot::None => ptr::null_mut(),
    }
}

unsafe fn call_orig_is_settable(
    this: *mut AnyObject,
    attribute: *mut AnyObject,
    slot: &OrigSlot,
) -> BOOL {
    if this.is_null() {
        return NO;
    }
    match slot {
        OrigSlot::Replaced(orig) => {
            let addr = orig.load(Ordering::Acquire);
            if addr == 0 {
                return NO;
            }
            // SAFETY: `addr` is the original IMP for `-(BOOL)accessibilityIsAttributeSettable:`.
            let imp = unsafe {
                std::mem::transmute::<
                    usize,
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> BOOL,
                >(addr)
            };
            // SAFETY: `this` and `attribute` are passed verbatim from AppKit with matching ABI.
            unsafe { imp(this, sel!(accessibilityIsAttributeSettable:), attribute) }
        }
        OrigSlot::Inherited(parent) => {
            // SAFETY: `this` is a live instance of a subclass of `parent`, which implements the selector.
            unsafe { msg_send_super![this, *parent, accessibilityIsAttributeSettable: attribute] }
        }
        OrigSlot::None => NO,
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
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> *mut AnyObject,
                >(addr)
            };
            // SAFETY: `this` and `attribute` are passed verbatim from AppKit with matching ABI.
            unsafe { imp(this, sel!(accessibilityAttributeValue:), attribute) }
        }
        OrigSlot::Inherited(parent) => {
            // SAFETY: `this` is a live instance of a subclass of `parent`, which implements the selector.
            unsafe { msg_send_super![this, *parent, accessibilityAttributeValue: attribute] }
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
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject),
                >(addr)
            };
            // SAFETY: `this`, `value`, and `attribute` match the selector ABI.
            unsafe { imp(this, sel!(accessibilitySetValue:forAttribute:), value, attribute) };
        }
        OrigSlot::Inherited(parent) => {
            // SAFETY: `this` is a live instance of a subclass of `parent`, which implements the selector.
            unsafe {
                let (): () = msg_send_super![
                    this,
                    *parent,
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
    class: &'static Class,
    selector: Sel,
    fallback_types: &'static CStr,
    build_imp: impl FnOnce(OrigSlot) -> *const c_void,
) -> Option<OrigSlot> {
    // SAFETY: `class` is a registered ObjC class and installation is serialized by `HOOKED`.
    unsafe {
        let method = class_getInstanceMethod(ptr::from_ref(class), selector);
        if method.is_null() {
            let slot = OrigSlot::None;
            let imp = build_imp(slot.clone());
            if imp.is_null() {
                return None;
            }
            let imp_fn = std::mem::transmute::<*const c_void, Imp>(imp);
            if from_objc_bool(class_addMethod(
                ptr::from_ref(class).cast_mut(),
                selector,
                imp_fn,
                fallback_types.as_ptr(),
            )) {
                return Some(slot);
            }
            let _removed = imp_removeBlock(imp);
            return None;
        }
        let parent = superclass(class);
        let parent_method =
            parent.map_or(ptr::null(), |p| class_getInstanceMethod(ptr::from_ref(p), selector));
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
            let imp_fn = std::mem::transmute::<*const c_void, Imp>(imp);
            if from_objc_bool(class_addMethod(
                ptr::from_ref(class).cast_mut(),
                selector,
                imp_fn,
                types,
            )) {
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
    autoreleasepool(|| {
        let this = ptr::from_ref(object).cast_mut();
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
            let present: BOOL = unsafe { msg_send![names, containsObject: ns_name] };
            if !from_objc_bool(present) {
                continue;
            }
            let attr_ptr = ns_name.cast_mut();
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
#[doc(hidden)] pub unsafe fn install_on_object(
    object: &AnyObject,
    registry: Arc<AppAxRegistry>,
    workspace_at_probe: fn() -> bool,
) {
    let Some(class) = own_class(object) else { return };
    let key = ptr::from_ref(class) as usize;
    let seeded_slots = {
        let mut guard = HOOKED.lock().unwrap_or_else(|e| e.into_inner());
        let hooked = guard.get_or_insert_with(FxHashSet::default);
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
                    let block = RcBlock::new(
                        move |this: *mut AnyObject, attribute: *mut AnyObject| -> BOOL {
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                // SAFETY: `attribute` is passed by AppKit as an ObjC object or nil.
                                if classify_attr(attribute).is_some() {
                                    return YES;
                                }
                                // SAFETY: `this` and `attribute` match the original selector ABI.
                                call_orig_is_settable(this, attribute, &orig)
                            }))
                            .unwrap_or(NO)
                        },
                    );
                    // SAFETY: `block` is a valid ObjC block whose signature matches this selector's IMP ABI.
                    imp_implementationWithBlock(block.as_ptr().cast())
                },
            )
        };

        // 2. `-(NSArray *)accessibilityAttributeNames`
        // SAFETY: `class` is registered and `block` matches `id (^)(id)` for this selector.
        let attr_names_orig = unsafe {
            install_selector(class, sel!(accessibilityAttributeNames), c"@@:", |orig| {
                let block = RcBlock::new(move |this: *mut AnyObject| -> *mut AnyObject {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        // SAFETY: `this` is passed by AppKit for `accessibilityAttributeNames`.
                        let base = call_orig_attr_names(this, &orig);
                        let manual = ns_string!("AXManualAccessibility");
                        let enhanced = ns_string!("AXEnhancedUserInterface");
                        if base.is_null() {
                            let arr = NSArray::from_ptrs(&[manual, enhanced]);
                            return arr.autorelease().cast::<AnyObject>();
                        }
                        // SAFETY: `base` is a non-null `NSArray`; `arrayByAddingObject:` returns an autoreleased array.
                        let mut out = base;
                        let has_manual: BOOL = msg_send![out, containsObject: manual];
                        if !from_objc_bool(has_manual) {
                            out = msg_send![out, arrayByAddingObject: manual];
                        }
                        let has_enhanced: BOOL = msg_send![out, containsObject: enhanced];
                        if !from_objc_bool(has_enhanced) {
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
                imp_implementationWithBlock(block.as_ptr().cast())
            })
        };

        // 3. `-(id)accessibilityAttributeValue:(NSString *)attribute`
        let val_registry = Arc::clone(&registry);
        // SAFETY: `class` is registered and `block` matches `id (^)(id, id)` for this selector.
        let attr_value_orig = unsafe {
            install_selector(class, sel!(accessibilityAttributeValue:), c"@@:@", |orig| {
                let block = RcBlock::new(
                    move |this: *mut AnyObject, attribute: *mut AnyObject| -> *mut AnyObject {
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            // SAFETY: `attribute` is passed by AppKit as an ObjC object or nil.
                            if let Some(attr) = classify_attr(attribute) {
                                let num = NSNumber::new_bool(val_registry.attr_value(attr));
                                return num.autorelease().cast::<AnyObject>();
                            }
                            // SAFETY: `this` and `attribute` match the original selector ABI.
                            call_orig_attr_value(this, attribute, &orig)
                        }))
                        .unwrap_or(ptr::null_mut())
                    },
                );
                // SAFETY: `block` is a valid ObjC block whose signature matches this selector's IMP ABI.
                imp_implementationWithBlock(block.as_ptr().cast())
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
                    let block = RcBlock::new(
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
                                    if from_objc_bool(orig_settable) {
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
                    imp_implementationWithBlock(block.as_ptr().cast())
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
