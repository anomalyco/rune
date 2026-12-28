//! Runtime Objective-C class registration and `IMP` trampolines for [`PlatformNode`]
//! (`RuneA11yNode`, subclassing `NSAccessibilityElement`).

#![allow(unsafe_code)]

use std::ffi::{CStr, c_void};
use std::mem;
use std::ptr;
use std::sync::OnceLock;

use rune_objc::app_kit::NSAccessibilityOrientation;
use rune_objc::foundation::NSThread;
use rune_objc::{
    AnyObject, BOOL, Class, Imp, NO, NSInteger, NSPoint, NSRange, NSRect, Sel, class,
    from_objc_bool, ivar_offset, msg_send_super, objc_bool, register_once, sel,
};

use super::{PlatformNode, PlatformNodeIvars};

const IVAR_NAME: &CStr = c"_rune_ivars";
const CLASS_NAME: &CStr = c"RuneA11yNode";

#[cfg(target_arch = "aarch64")]
pub(super) const BOOL_ENC_RET: &CStr = c"B@:";
#[cfg(not(target_arch = "aarch64"))]
pub(super) const BOOL_ENC_RET: &CStr = c"c@:";

#[cfg(target_arch = "aarch64")]
const BOOL_ENC_ARG: &CStr = c"v@:B";
#[cfg(not(target_arch = "aarch64"))]
const BOOL_ENC_ARG: &CStr = c"v@:c";

#[cfg(target_arch = "aarch64")]
const BOOL_ENC_SEL: &CStr = c"B@::";
#[cfg(not(target_arch = "aarch64"))]
const BOOL_ENC_SEL: &CStr = c"c@::";

static RAW_CLASS: OnceLock<&'static Class> = OnceLock::new();
static CLASS_AND_OFFSET: OnceLock<(&'static Class, isize)> = OnceLock::new();

#[inline]
unsafe fn node_ref<'a>(this: *mut AnyObject) -> Option<&'a PlatformNode> {
    if this.is_null() {
        return None;
    }
    // SAFETY: Caller receives a live `RuneA11yNode` instance from `objc_msgSend`.
    Some(unsafe { &*this.cast::<PlatformNode>() })
}

#[link(name = "System", kind = "dylib")]
unsafe extern "C" {
    static _dispatch_main_q: u8;
    fn dispatch_async_f(
        queue: *const u8,
        context: *mut c_void,
        work: extern "C" fn(*mut c_void),
    );
}

/// Drops a boxed ivar struct on the main thread so non-atomic `Rc`/`Weak<Context>` refcounts
/// never race when VoiceOver or AppKit releases the final Objective-C reference off-thread.
///
/// Off the main thread, ownership of `raw` transfers directly to libdispatch's main queue via
/// `dispatch_async_f` with zero extra heap allocation.
///
/// # Safety
///
/// `raw` must be a non-null pointer produced by `Box::into_raw` with unique ownership transferred
/// to this call, and its payload must be valid to drop on the macOS main thread.
pub(super) unsafe fn drop_ivars_on_main<T: 'static>(raw: *mut T) {
    extern "C" fn drop_boxed<T: 'static>(ptr: *mut c_void) {
        // SAFETY: `ptr` is the uniquely owned `Box<T>` pointer handed to `dispatch_async_f`,
        // now running exactly once on the main thread.
        let boxed = unsafe { Box::from_raw(ptr.cast::<T>()) };
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(boxed))).is_err() {
            eprintln!("rune-a11y: panic while dropping macOS accessibility ivars on main queue");
        }
    }

    if NSThread::is_main_thread() {
        // SAFETY: Caller transferred unique ownership of `raw`, and we are on the main thread.
        unsafe { drop(Box::from_raw(raw)) };
    } else {
        // SAFETY: `_dispatch_main_q` is libdispatch's process-lifetime main queue; `drop_boxed`
        // adopts and frees `raw` exactly once on the main thread.
        unsafe {
            dispatch_async_f(
                &raw const _dispatch_main_q,
                raw.cast::<c_void>(),
                drop_boxed::<T>,
            );
        }
    }
}

unsafe extern "C-unwind" fn dealloc_platform_node(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    let (_, offset) = class_and_offset();
    // SAFETY: `_rune_ivars` is a declared `*mut PlatformNodeIvars` ivar initialized by
    // `PlatformNode::new` (or zero-initialized to null by `alloc`). Replacing the slot with null
    // before releasing prevents use-after-free if `super dealloc` calls back into `self`.
    unsafe {
        let slot = this
            .cast::<u8>()
            .offset(offset)
            .cast::<*mut PlatformNodeIvars>();
        let raw = ptr::replace(slot, ptr::null_mut());
        if !raw.is_null() {
            #[cfg(test)]
            if (*raw).owner_thread == std::thread::current().id() {
                drop(Box::from_raw(raw));
            } else {
                drop_ivars_on_main(raw);
            }
            #[cfg(not(test))]
            drop_ivars_on_main(raw);
        }
        let (): () = msg_send_super![this, class!(NSAccessibilityElement), dealloc];
    }
}

macro_rules! add_imp {
    ($b:expr, $sel:expr, $sig:ty, $imp:expr, $enc:expr) => {{
        // SAFETY: Caller verifies `$imp` matches `$sig` and Objective-C type encoding `$enc`.
        let added = unsafe { $b.add_method($sel, mem::transmute::<$sig, Imp>($imp), $enc) };
        debug_assert!(added);
    }};
}

macro_rules! add_opt_retained {
    ($b:expr, $sel:expr, $method:ident) => {{
        unsafe extern "C-unwind" fn imp(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
            // SAFETY: `this` is a live `RuneA11yNode` instance dispatched by `objc_msgSend`.
            let Some(node) = (unsafe { node_ref(this) }) else {
                return ptr::null_mut();
            };
            node.$method()
                .map_or_else(ptr::null_mut, |r| r.autorelease().cast::<AnyObject>())
        }
        add_imp!(
            $b,
            $sel,
            unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject,
            imp,
            c"@@:"
        );
    }};
}

macro_rules! add_retained {
    ($b:expr, $sel:expr, $method:ident) => {{
        unsafe extern "C-unwind" fn imp(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
            // SAFETY: `this` is a live `RuneA11yNode` instance dispatched by `objc_msgSend`.
            let Some(node) = (unsafe { node_ref(this) }) else {
                return ptr::null_mut();
            };
            node.$method().autorelease().cast::<AnyObject>()
        }
        add_imp!(
            $b,
            $sel,
            unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject,
            imp,
            c"@@:"
        );
    }};
}

macro_rules! add_static_id {
    ($b:expr, $sel:expr, $method:ident) => {{
        unsafe extern "C-unwind" fn imp(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
            // SAFETY: `this` is a live `RuneA11yNode` instance dispatched by `objc_msgSend`.
            let Some(node) = (unsafe { node_ref(this) }) else {
                return ptr::null_mut();
            };
            node.$method().cast_mut()
        }
        add_imp!(
            $b,
            $sel,
            unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject,
            imp,
            c"@@:"
        );
    }};
}

macro_rules! add_opt_static_id {
    ($b:expr, $sel:expr, $method:ident) => {{
        unsafe extern "C-unwind" fn imp(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
            // SAFETY: `this` is a live `RuneA11yNode` instance dispatched by `objc_msgSend`.
            let Some(node) = (unsafe { node_ref(this) }) else {
                return ptr::null_mut();
            };
            node.$method()
                .map_or_else(ptr::null_mut, |p| p.cast_mut())
        }
        add_imp!(
            $b,
            $sel,
            unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject,
            imp,
            c"@@:"
        );
    }};
}

macro_rules! add_opt_nsstr {
    ($b:expr, $sel:expr, $method:ident) => {{
        unsafe extern "C-unwind" fn imp(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
            // SAFETY: `this` is a live `RuneA11yNode` instance dispatched by `objc_msgSend`.
            let Some(node) = (unsafe { node_ref(this) }) else {
                return ptr::null_mut();
            };
            node.$method()
                .map_or_else(ptr::null_mut, |s| s.into_retained().autorelease())
        }
        add_imp!(
            $b,
            $sel,
            unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject,
            imp,
            c"@@:"
        );
    }};
}

macro_rules! add_bool_ret {
    ($b:expr, $sel:expr, $method:ident) => {{
        unsafe extern "C-unwind" fn imp(this: *mut AnyObject, _cmd: Sel) -> BOOL {
            // SAFETY: `this` is a live `RuneA11yNode` instance dispatched by `objc_msgSend`.
            let Some(node) = (unsafe { node_ref(this) }) else {
                return NO;
            };
            objc_bool(node.$method())
        }
        add_imp!(
            $b,
            $sel,
            unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL,
            imp,
            BOOL_ENC_RET
        );
    }};
}

macro_rules! add_bool_arg {
    ($b:expr, $sel:expr, $method:ident) => {{
        unsafe extern "C-unwind" fn imp(this: *mut AnyObject, _cmd: Sel, value: BOOL) {
            // SAFETY: `this` is a live `RuneA11yNode` instance dispatched by `objc_msgSend`.
            if let Some(node) = unsafe { node_ref(this) } {
                node.$method(from_objc_bool(value));
            }
        }
        add_imp!(
            $b,
            $sel,
            unsafe extern "C-unwind" fn(*mut AnyObject, Sel, BOOL),
            imp,
            BOOL_ENC_ARG
        );
    }};
}

macro_rules! add_isize_ret {
    ($b:expr, $sel:expr, $method:ident) => {{
        unsafe extern "C-unwind" fn imp(this: *mut AnyObject, _cmd: Sel) -> NSInteger {
            // SAFETY: `this` is a live `RuneA11yNode` instance dispatched by `objc_msgSend`.
            let Some(node) = (unsafe { node_ref(this) }) else {
                return 0;
            };
            node.$method()
        }
        add_imp!(
            $b,
            $sel,
            unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> NSInteger,
            imp,
            c"q@:"
        );
    }};
}

macro_rules! add_range_ret {
    ($b:expr, $sel:expr, $method:ident) => {{
        unsafe extern "C-unwind" fn imp(this: *mut AnyObject, _cmd: Sel) -> NSRange {
            // SAFETY: `this` is a live `RuneA11yNode` instance dispatched by `objc_msgSend`.
            let Some(node) = (unsafe { node_ref(this) }) else {
                return NSRange::new(0, 0);
            };
            node.$method()
        }
        add_imp!(
            $b,
            $sel,
            unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> NSRange,
            imp,
            c"{_NSRange=QQ}@:"
        );
    }};
}

macro_rules! add_isize_to_range {
    ($b:expr, $sel:expr, $method:ident) => {{
        unsafe extern "C-unwind" fn imp(
            this: *mut AnyObject,
            _cmd: Sel,
            index: NSInteger,
        ) -> NSRange {
            // SAFETY: `this` is a live `RuneA11yNode` instance dispatched by `objc_msgSend`.
            let Some(node) = (unsafe { node_ref(this) }) else {
                return NSRange::new(0, 0);
            };
            node.$method(index)
        }
        add_imp!(
            $b,
            $sel,
            unsafe extern "C-unwind" fn(*mut AnyObject, Sel, NSInteger) -> NSRange,
            imp,
            c"{_NSRange=QQ}@:q"
        );
    }};
}

unsafe extern "C-unwind" fn imp_frame(this: *mut AnyObject, _cmd: Sel) -> NSRect {
    // SAFETY: `this` is a live `RuneA11yNode` instance dispatched by `objc_msgSend`.
    let Some(node) = (unsafe { node_ref(this) }) else {
        return NSRect::default();
    };
    node.frame()
}

unsafe extern "C-unwind" fn imp_frame_for_range(
    this: *mut AnyObject,
    _cmd: Sel,
    range: NSRange,
) -> NSRect {
    // SAFETY: `this` is a live `RuneA11yNode` instance dispatched by `objc_msgSend`.
    let Some(node) = (unsafe { node_ref(this) }) else {
        return NSRect::default();
    };
    node.text_frame_for_range(range)
}

unsafe extern "C-unwind" fn imp_orientation(
    this: *mut AnyObject,
    _cmd: Sel,
) -> NSAccessibilityOrientation {
    // SAFETY: `this` is a live `RuneA11yNode` instance dispatched by `objc_msgSend`.
    let Some(node) = (unsafe { node_ref(this) }) else {
        return NSAccessibilityOrientation::Unknown;
    };
    node.orientation()
}

unsafe extern "C-unwind" fn imp_set_value(this: *mut AnyObject, _cmd: Sel, value: *const AnyObject) {
    // SAFETY: `this` is a live `RuneA11yNode` instance dispatched by `objc_msgSend`.
    if let Some(node) = unsafe { node_ref(this) } {
        // SAFETY: `value` is null or a valid Objective-C object alive for the duration of this call.
        let value = unsafe { value.as_ref() };
        node.set_value(value);
    }
}

unsafe extern "C-unwind" fn imp_line_for_index(
    this: *mut AnyObject,
    _cmd: Sel,
    index: NSInteger,
) -> NSInteger {
    // SAFETY: `this` is a live `RuneA11yNode` instance dispatched by `objc_msgSend`.
    let Some(node) = (unsafe { node_ref(this) }) else {
        return 0;
    };
    node.text_line_for_index(index)
}

unsafe extern "C-unwind" fn imp_range_for_position(
    this: *mut AnyObject,
    _cmd: Sel,
    point: NSPoint,
) -> NSRange {
    // SAFETY: `this` is a live `RuneA11yNode` instance dispatched by `objc_msgSend`.
    let Some(node) = (unsafe { node_ref(this) }) else {
        return NSRange::new(0, 0);
    };
    node.text_range_for_position(point)
}

unsafe extern "C-unwind" fn imp_string_for_range(
    this: *mut AnyObject,
    _cmd: Sel,
    range: NSRange,
) -> *mut AnyObject {
    // SAFETY: `this` is a live `RuneA11yNode` instance dispatched by `objc_msgSend`.
    let Some(node) = (unsafe { node_ref(this) }) else {
        return ptr::null_mut();
    };
    node.text_string_for_range(range)
        .map_or_else(ptr::null_mut, |s| s.into_retained().autorelease())
}

unsafe extern "C-unwind" fn imp_attributed_string_for_range(
    this: *mut AnyObject,
    _cmd: Sel,
    range: NSRange,
) -> *mut AnyObject {
    // SAFETY: `this` is a live `RuneA11yNode` instance dispatched by `objc_msgSend`.
    let Some(node) = (unsafe { node_ref(this) }) else {
        return ptr::null_mut();
    };
    node.text_attributed_string_for_range(range)
        .map_or_else(ptr::null_mut, |r| r.autorelease().cast::<AnyObject>())
}

unsafe extern "C-unwind" fn imp_set_selected_text(
    this: *mut AnyObject,
    _cmd: Sel,
    value: *const AnyObject,
) {
    // SAFETY: `this` is a live `RuneA11yNode` instance dispatched by `objc_msgSend`.
    if let Some(node) = unsafe { node_ref(this) } {
        // SAFETY: `value` is null or a valid Objective-C object alive for the duration of this call.
        let value = unsafe { value.as_ref() };
        node.text_set_selected_text(value);
    }
}

unsafe extern "C-unwind" fn imp_set_selected_text_range(
    this: *mut AnyObject,
    _cmd: Sel,
    range: NSRange,
) {
    // SAFETY: `this` is a live `RuneA11yNode` instance dispatched by `objc_msgSend`.
    if let Some(node) = unsafe { node_ref(this) } {
        node.text_set_selected_text_range(range);
    }
}

unsafe extern "C-unwind" fn imp_attribute_value(
    this: *mut AnyObject,
    _cmd: Sel,
    attr: *const AnyObject,
) -> *mut AnyObject {
    // SAFETY: `this` is a live `RuneA11yNode` instance dispatched by `objc_msgSend`.
    let Some(node) = (unsafe { node_ref(this) }) else {
        return ptr::null_mut();
    };
    node.accessibility_attribute_value(attr)
        .map_or_else(ptr::null_mut, |r| r.autorelease().cast::<AnyObject>())
}

unsafe extern "C-unwind" fn imp_perform_action(
    this: *mut AnyObject,
    _cmd: Sel,
    action: *const AnyObject,
) {
    // SAFETY: `this` is a live `RuneA11yNode` instance dispatched by `objc_msgSend`.
    if let Some(node) = unsafe { node_ref(this) } {
        node.actions_perform(action);
    }
}

unsafe extern "C-unwind" fn imp_is_selector_allowed(
    this: *mut AnyObject,
    _cmd: Sel,
    selector: Option<Sel>,
) -> BOOL {
    let Some(selector) = selector else {
        return NO;
    };
    // SAFETY: `this` is a live `RuneA11yNode` instance dispatched by `objc_msgSend`.
    let Some(node) = (unsafe { node_ref(this) }) else {
        return NO;
    };
    objc_bool(node.is_selector_allowed(selector))
}

pub(super) fn class_and_offset() -> (&'static Class, isize) {
    *CLASS_AND_OFFSET.get_or_init(|| {
        let cls = register_once(
            &RAW_CLASS,
            class!(NSAccessibilityElement),
            CLASS_NAME,
            |b| {
                // SAFETY: `^v` matches a single opaque raw pointer `*mut PlatformNodeIvars`.
                let added = unsafe { b.add_ivar::<*mut PlatformNodeIvars>(IVAR_NAME, c"^v") };
                debug_assert!(added);

                add_imp!(
                    b,
                    sel!(dealloc),
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel),
                    dealloc_platform_node,
                    c"v@:"
                );

                add_opt_retained!(b, sel!(accessibilityParent), parent);
                add_opt_retained!(b, sel!(accessibilityWindow), window);
                add_opt_retained!(b, sel!(accessibilityTopLevelUIElement), top_level);
                add_opt_retained!(b, sel!(accessibilityChildren), children);
                add_opt_retained!(
                    b,
                    sel!(accessibilityChildrenInNavigationOrder),
                    children_in_navigation_order
                );
                add_opt_retained!(b, sel!(accessibilitySelectedChildren), selected_children);
                add_imp!(
                    b,
                    sel!(accessibilityFrame),
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> NSRect,
                    imp_frame,
                    c"{CGRect={CGPoint=dd}{CGSize=dd}}@:"
                );
                add_static_id!(b, sel!(accessibilityRole), role);
                add_opt_static_id!(b, sel!(accessibilitySubrole), sub_role);
                add_opt_nsstr!(b, sel!(accessibilityRoleDescription), role_description);
                add_opt_nsstr!(b, sel!(accessibilityIdentifier), identifier);
                add_opt_nsstr!(b, sel!(accessibilityTitle), title);
                add_opt_nsstr!(b, sel!(accessibilityHelp), description);
                add_opt_nsstr!(b, sel!(accessibilityPlaceholderValue), placeholder);
                add_opt_retained!(b, sel!(accessibilityValue), value);
                add_imp!(
                    b,
                    sel!(setAccessibilityValue:),
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *const AnyObject),
                    imp_set_value,
                    c"v@:@"
                );
                add_opt_retained!(b, sel!(accessibilityMinValue), min_value);
                add_opt_retained!(b, sel!(accessibilityMaxValue), max_value);
                add_opt_retained!(b, sel!(accessibilityURL), url);
                add_imp!(
                    b,
                    sel!(accessibilityOrientation),
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> NSAccessibilityOrientation,
                    imp_orientation,
                    c"q@:"
                );
                add_bool_ret!(b, sel!(isAccessibilityElement), is_accessibility_element);
                add_bool_ret!(b, sel!(isAccessibilityFocused), is_focused);
                add_bool_ret!(b, sel!(isAccessibilityEnabled), is_enabled);
                add_bool_arg!(b, sel!(setAccessibilityFocused:), set_focused);
                add_bool_ret!(b, sel!(accessibilityPerformPress), press);
                add_bool_ret!(b, sel!(accessibilityPerformIncrement), increment);
                add_bool_ret!(b, sel!(accessibilityPerformDecrement), decrement);
                add_bool_ret!(
                    b,
                    sel!(accessibilityNotifiesWhenDestroyed),
                    notifies_when_destroyed
                );

                // Text and attributed-string selectors.
                add_isize_ret!(b, sel!(accessibilityNumberOfCharacters), text_number_of_characters);
                add_opt_nsstr!(b, sel!(accessibilitySelectedText), text_selected_text);
                add_imp!(
                    b,
                    sel!(setAccessibilitySelectedText:),
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *const AnyObject),
                    imp_set_selected_text,
                    c"v@:@"
                );
                add_range_ret!(b, sel!(accessibilitySelectedTextRange), text_selected_text_range);
                add_range_ret!(
                    b,
                    sel!(accessibilityVisibleCharacterRange),
                    text_visible_character_range
                );
                add_isize_ret!(
                    b,
                    sel!(accessibilityInsertionPointLineNumber),
                    text_insertion_point_line_number
                );
                add_isize_to_range!(b, sel!(accessibilityRangeForLine:), text_range_for_line);
                add_imp!(
                    b,
                    sel!(accessibilityRangeForPosition:),
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, NSPoint) -> NSRange,
                    imp_range_for_position,
                    c"{_NSRange=QQ}@:{CGPoint=dd}"
                );
                add_imp!(
                    b,
                    sel!(accessibilityStringForRange:),
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, NSRange) -> *mut AnyObject,
                    imp_string_for_range,
                    c"@@:{_NSRange=QQ}"
                );
                add_imp!(
                    b,
                    sel!(accessibilityAttributedStringForRange:),
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, NSRange) -> *mut AnyObject,
                    imp_attributed_string_for_range,
                    c"@@:{_NSRange=QQ}"
                );
                add_imp!(
                    b,
                    sel!(accessibilityFrameForRange:),
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, NSRange) -> NSRect,
                    imp_frame_for_range,
                    c"{CGRect={CGPoint=dd}{CGSize=dd}}@:{_NSRange=QQ}"
                );
                add_imp!(
                    b,
                    sel!(accessibilityLineForIndex:),
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, NSInteger) -> NSInteger,
                    imp_line_for_index,
                    c"q@:q"
                );
                add_isize_to_range!(b, sel!(accessibilityRangeForIndex:), text_range_for_index);
                add_isize_to_range!(
                    b,
                    sel!(accessibilityStyleRangeForIndex:),
                    text_style_range_for_index
                );
                add_imp!(
                    b,
                    sel!(setAccessibilitySelectedTextRange:),
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, NSRange),
                    imp_set_selected_text_range,
                    c"v@:{_NSRange=QQ}"
                );

                add_bool_ret!(b, sel!(isAccessibilityRequired), is_required);
                add_bool_ret!(b, sel!(isAccessibilitySelected), is_selected);
                add_bool_arg!(b, sel!(setAccessibilitySelected:), set_selected);
                add_opt_retained!(
                    b,
                    sel!(accessibilityAttributeNames),
                    accessibility_attribute_names
                );
                add_imp!(
                    b,
                    sel!(accessibilityAttributeValue:),
                    unsafe extern "C-unwind" fn(
                        *mut AnyObject,
                        Sel,
                        *const AnyObject,
                    ) -> *mut AnyObject,
                    imp_attribute_value,
                    c"@@:@"
                );
                add_range_ret!(b, sel!(accessibilityRowIndexRange), row_index_range);
                add_range_ret!(b, sel!(accessibilityColumnIndexRange), column_index_range);
                add_opt_retained!(
                    b,
                    sel!(accessibilityColumnHeaderUIElements),
                    column_header_ui_elements
                );
                add_opt_retained!(
                    b,
                    sel!(accessibilityRowHeaderUIElements),
                    row_header_ui_elements
                );
                add_opt_retained!(b, sel!(accessibilityHeader), header);
                add_isize_ret!(b, sel!(accessibilityIndex), row_index);
                add_isize_ret!(b, sel!(accessibilityDisclosureLevel), disclosure_level);
                add_bool_ret!(b, sel!(isAccessibilityDisclosed), is_disclosed);
                add_bool_arg!(b, sel!(setAccessibilityDisclosed:), set_disclosed);
                add_opt_retained!(b, sel!(accessibilityDisclosedRows), disclosed_rows);
                add_opt_retained!(b, sel!(accessibilityDisclosedByRow), disclosed_by_row);
                add_bool_ret!(b, sel!(isAccessibilityExpanded), is_expanded);
                add_opt_retained!(b, sel!(accessibilityRows), rows);
                add_opt_retained!(b, sel!(accessibilityVisibleRows), visible_rows);
                add_opt_retained!(b, sel!(accessibilitySelectedRows), selected_rows);
                add_bool_ret!(b, sel!(accessibilityPerformPick), pick);
                add_opt_retained!(b, sel!(accessibilityLinkedUIElements), linked_ui_elements);
                add_opt_retained!(b, sel!(accessibilityTabs), tabs);
                add_opt_retained!(b, sel!(accessibilityPreviousContents), previous_contents);
                add_opt_retained!(b, sel!(accessibilityNextContents), next_contents);
                add_bool_ret!(b, sel!(isAccessibilityModal), is_modal);
                add_opt_retained!(b, sel!(accessibilityCustomActions), actions_custom_actions);
                add_retained!(b, sel!(accessibilityActionNames), actions_names);
                add_imp!(
                    b,
                    sel!(accessibilityPerformAction:),
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *const AnyObject),
                    imp_perform_action,
                    c"v@:@"
                );
                add_imp!(
                    b,
                    sel!(isAccessibilitySelectorAllowed:),
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, Option<Sel>) -> BOOL,
                    imp_is_selector_allowed,
                    BOOL_ENC_SEL
                );
            },
        );
        let offset = ivar_offset(cls, IVAR_NAME).expect("RuneA11yNode missing _rune_ivars ivar");
        (cls, offset)
    })
}
