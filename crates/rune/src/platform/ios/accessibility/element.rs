//! `RuneAccessibilityElement` (`UIAccessibilityElement` subclass) and
//! `RuneIosCustomActionTarget` (`UIAccessibilityCustomAction` target) for `RuneView`.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr;
use std::sync::{Arc, OnceLock};

use rune_a11y::NodeId;
use rune_objc::foundation::{NSMutableArray, NSString};
use rune_objc::{
    AnyObject, BOOL, CGFloat, CGPoint, CGRect, CGSize, Class, NO, Retained, Sel, YES,
    ivar_ptr_mut, lookup_class, msg_send, msg_send_super, objc_bool, sel,
};

use crate::a11y::ios::{IosElement, IosFrame, IosTraits};
use crate::platform::ios::host::objc::{
    add_boxed_ivars_slot, add_method, alloc_init_with_ivars, dealloc_boxed_ivars, is_kind_of,
    read_boxed_ivars, responds_to, rune_subclass,
};

use super::super::display_link::WakeSlot;
use super::text_input::rune_text_a11y_element_class;
use super::{
    dispatch_a11y_activate, dispatch_a11y_custom_action, dispatch_a11y_decrement,
    dispatch_a11y_element_focused, dispatch_a11y_element_lost_focus, dispatch_a11y_escape,
    dispatch_a11y_increment, dispatch_a11y_magic_tap, dispatch_a11y_scroll,
    mark_magic_tap_declined_by_element,
};

#[link(name = "UIKit", kind = "framework")]
unsafe extern "C" {
    static UIAccessibilityTraitNone: u64;
    static UIAccessibilityTraitButton: u64;
    static UIAccessibilityTraitLink: u64;
    static UIAccessibilityTraitImage: u64;
    static UIAccessibilityTraitSelected: u64;
    static UIAccessibilityTraitStaticText: u64;
    static UIAccessibilityTraitNotEnabled: u64;
    static UIAccessibilityTraitUpdatesFrequently: u64;
    static UIAccessibilityTraitSearchField: u64;
    static UIAccessibilityTraitAdjustable: u64;
    static UIAccessibilityTraitHeader: u64;
    static UIAccessibilityTraitTabBar: u64;
    static UIAccessibilityTraitAllowsDirectInteraction: u64;
}

unsafe fn uikit_traits(traits: IosTraits) -> u64 {
    // SAFETY: immutable UIKit `UIAccessibilityTraits` global constant.
    let mut out = unsafe { UIAccessibilityTraitNone };
    if traits.contains(IosTraits::BUTTON) {
        // SAFETY: immutable UIKit `UIAccessibilityTraits` global constant.
        out |= unsafe { UIAccessibilityTraitButton };
    }
    if traits.contains(IosTraits::LINK) {
        // SAFETY: immutable UIKit `UIAccessibilityTraits` global constant.
        out |= unsafe { UIAccessibilityTraitLink };
    }
    if traits.contains(IosTraits::IMAGE) {
        // SAFETY: immutable UIKit `UIAccessibilityTraits` global constant.
        out |= unsafe { UIAccessibilityTraitImage };
    }
    if traits.contains(IosTraits::SELECTED) {
        // SAFETY: immutable UIKit `UIAccessibilityTraits` global constant.
        out |= unsafe { UIAccessibilityTraitSelected };
    }
    if traits.contains(IosTraits::STATIC_TEXT) {
        // SAFETY: immutable UIKit `UIAccessibilityTraits` global constant.
        out |= unsafe { UIAccessibilityTraitStaticText };
    }
    if traits.contains(IosTraits::NOT_ENABLED) {
        // SAFETY: immutable UIKit `UIAccessibilityTraits` global constant.
        out |= unsafe { UIAccessibilityTraitNotEnabled };
    }
    if traits.contains(IosTraits::UPDATES_FREQUENTLY) {
        // SAFETY: immutable UIKit `UIAccessibilityTraits` global constant.
        out |= unsafe { UIAccessibilityTraitUpdatesFrequently };
    }
    if traits.contains(IosTraits::SEARCH_FIELD) {
        // SAFETY: immutable UIKit `UIAccessibilityTraits` global constant.
        out |= unsafe { UIAccessibilityTraitSearchField };
    }
    if traits.contains(IosTraits::ADJUSTABLE) {
        // SAFETY: immutable UIKit `UIAccessibilityTraits` global constant.
        out |= unsafe { UIAccessibilityTraitAdjustable };
    }
    if traits.contains(IosTraits::HEADER) {
        // SAFETY: immutable UIKit `UIAccessibilityTraits` global constant.
        out |= unsafe { UIAccessibilityTraitHeader };
    }
    if traits.contains(IosTraits::TAB_BAR) {
        // SAFETY: immutable UIKit `UIAccessibilityTraits` global constant.
        out |= unsafe { UIAccessibilityTraitTabBar };
    }
    if traits.contains(IosTraits::ALLOWS_DIRECT_INTERACTION) {
        // SAFETY: immutable UIKit `UIAccessibilityTraits` global constant.
        out |= unsafe { UIAccessibilityTraitAllowsDirectInteraction };
    }
    out
}

fn new_mutable_array(capacity: usize) -> Option<Retained<AnyObject>> {
    let arr = NSMutableArray::with_capacity(capacity);
    // SAFETY: `NSMutableArray` is a subclass of `NSObject` / valid `AnyObject`.
    Some(unsafe { arr.cast::<AnyObject>() })
}

macro_rules! set_opt_str {
    ($obj:expr, $setter:ident, $val:expr) => {
        match $val {
            Some(s) => {
                let ns = NSString::from_str(s);
                let _: () = msg_send![$obj, $setter: ns.as_objc_ptr()];
            }
            None => {
                let nil: *const AnyObject = ptr::null();
                let _: () = msg_send![$obj, $setter: nil];
            }
        }
    };
}

#[inline]
pub(super) fn cg_rect(frame: IosFrame) -> CGRect {
    CGRect {
        origin: CGPoint {
            x: frame.x as CGFloat,
            y: frame.y as CGFloat,
        },
        size: CGSize {
            width: frame.width as CGFloat,
            height: frame.height as CGFloat,
        },
    }
}

struct CustomActionIvars {
    slot: Arc<WakeSlot>,
    node_id: NodeId,
    action_id: i32,
}

extern "C-unwind" fn custom_action_perform(
    this: *mut AnyObject,
    _cmd: Sel,
    _action: *mut AnyObject,
) -> BOOL {
    // SAFETY: `this` is a live `RuneIosCustomActionTarget` on UIKit's main thread.
    let Some(ivars) = (unsafe { read_boxed_ivars::<CustomActionIvars>(this) }) else {
        return NO;
    };
    let Some(view) = ivars.slot.upgrade() else {
        return NO;
    };
    // SAFETY: UIKit invokes `UIAccessibilityCustomAction` on the main thread with a
    // strongly retained live `RuneView`.
    objc_bool(unsafe { dispatch_a11y_custom_action(view.as_ptr(), ivars.node_id, ivars.action_id) })
}

fn custom_action_target_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    rune_subclass(&CLASS, c"RuneIosCustomActionTarget", c"NSObject", |builder| {
        add_boxed_ivars_slot(builder);
        // SAFETY: method signatures match `UIAccessibilityCustomAction` target and `NSObject.dealloc`.
        unsafe {
            add_method!(
                builder,
                sel!(performAction:),
                c"B@:@",
                custom_action_perform => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> BOOL
            );
            add_method!(
                builder,
                sel!(dealloc),
                c"v@:",
                dealloc_boxed_ivars::<CustomActionIvars> => unsafe extern "C-unwind" fn(*mut AnyObject, Sel)
            );
        }
    })
}

fn new_custom_action_target(
    slot: Arc<WakeSlot>,
    node_id: NodeId,
    action_id: i32,
) -> Option<Retained<AnyObject>> {
    // SAFETY: `custom_action_target_class` registers `IVARS_SLOT` and `dealloc_boxed_ivars`.
    unsafe {
        alloc_init_with_ivars(
            custom_action_target_class(),
            CustomActionIvars {
                slot,
                node_id,
                action_id,
            },
        )
    }
}

pub(super) struct ElementBridgeState {
    activatable: bool,
    adjustable: bool,
    pub(super) secure_text_entry: bool,
    pub(super) editable: bool,
    pub(super) focused: bool,
    pub(super) has_text: bool,
    /// Keeps weak-referenced `UIAccessibilityCustomAction` targets alive while owned by this element.
    custom_targets: Vec<Retained<AnyObject>>,
}

pub(super) struct ElementBridge {
    pub(super) slot: Arc<WakeSlot>,
    pub(super) node_id: NodeId,
    pub(super) state: RefCell<ElementBridgeState>,
}

const BRIDGE_IVAR: &std::ffi::CStr = c"_runeA11yBridge";

pub(super) fn rune_a11y_element_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    rune_subclass(&CLASS, c"RuneAccessibilityElement", c"UIAccessibilityElement", |builder| {
        // SAFETY: all ivar/selector signatures match UIKit's `UIAccessibility` ABI contracts.
        unsafe {
            builder.add_ivar::<*mut c_void>(BRIDGE_IVAR, c"^v");
            add_method!(builder, sel!(isAccessibilityElement), c"B@:", elem_is_accessibility_element => extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL);
            add_method!(builder, sel!(accessibilityActivate), c"B@:", elem_activate => extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL);
            add_method!(builder, sel!(accessibilityIncrement), c"v@:", elem_increment => extern "C-unwind" fn(*mut AnyObject, Sel));
            add_method!(builder, sel!(accessibilityDecrement), c"v@:", elem_decrement => extern "C-unwind" fn(*mut AnyObject, Sel));
            add_method!(builder, sel!(accessibilityScroll:), c"B@:q", elem_scroll => extern "C-unwind" fn(*mut AnyObject, Sel, isize) -> BOOL);
            add_method!(builder, sel!(accessibilityPerformEscape), c"B@:", elem_perform_escape => extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL);
            add_method!(builder, sel!(accessibilityPerformMagicTap), c"B@:", elem_perform_magic_tap => extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL);
            add_method!(builder, sel!(accessibilityElementDidBecomeFocused), c"v@:", elem_did_become_focused => extern "C-unwind" fn(*mut AnyObject, Sel));
            add_method!(builder, sel!(accessibilityElementDidLoseFocus), c"v@:", elem_did_lose_focus => extern "C-unwind" fn(*mut AnyObject, Sel));
            add_method!(builder, sel!(dealloc), c"v@:", elem_dealloc => extern "C-unwind" fn(*mut AnyObject, Sel));
        }
    })
}

pub(super) unsafe fn bridge_ptr(obj: &AnyObject) -> *mut ElementBridge {
    // SAFETY: `_runeA11yBridge` was registered as `*mut c_void` on `RuneAccessibilityElement`.
    let Some(slot) =
        (unsafe { ivar_ptr_mut::<*mut c_void>(ptr::from_ref(obj).cast_mut(), BRIDGE_IVAR) })
    else {
        return ptr::null_mut();
    };
    // SAFETY: `slot` points to the initialized `*mut c_void` ivar.
    unsafe { slot.read() }.cast::<ElementBridge>()
}

unsafe fn set_bridge_ptr(obj: &AnyObject, value: *mut ElementBridge) {
    // SAFETY: `_runeA11yBridge` was registered as `*mut c_void` on `RuneAccessibilityElement`.
    if let Some(slot) =
        unsafe { ivar_ptr_mut::<*mut c_void>(ptr::from_ref(obj).cast_mut(), BRIDGE_IVAR) }
    {
        // SAFETY: `slot` points to the `*mut c_void` ivar.
        unsafe { slot.write(value.cast::<c_void>()) };
    }
}

extern "C-unwind" fn elem_is_accessibility_element(_this: *mut AnyObject, _cmd: Sel) -> BOOL {
    YES
}

extern "C-unwind" fn elem_activate(this: *mut AnyObject, _cmd: Sel) -> BOOL {
    if this.is_null() {
        return NO;
    }
    // SAFETY: UIKit invokes `accessibilityActivate` on a live element on the main thread.
    let bridge = unsafe { bridge_ptr(&*this) };
    if bridge.is_null() {
        return NO;
    }
    // SAFETY: `bridge` lives until `elem_dealloc`.
    let (view, node_id, activatable) = unsafe {
        let b = &*bridge;
        let activatable = b.state.borrow().activatable;
        (b.slot.upgrade(), b.node_id, activatable)
    };
    let Some(view) = view else {
        return NO;
    };
    if !activatable {
        return NO;
    }
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    objc_bool(unsafe { dispatch_a11y_activate(view.as_ptr(), node_id) })
}

extern "C-unwind" fn elem_increment(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    // SAFETY: UIKit invokes `accessibilityIncrement` on a live element on the main thread.
    let bridge = unsafe { bridge_ptr(&*this) };
    if bridge.is_null() {
        return;
    }
    // SAFETY: `bridge` lives until `elem_dealloc`.
    let (view, node_id, adjustable) = unsafe {
        let b = &*bridge;
        let adjustable = b.state.borrow().adjustable;
        (b.slot.upgrade(), b.node_id, adjustable)
    };
    if adjustable && let Some(view) = view {
        // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
        unsafe { dispatch_a11y_increment(view.as_ptr(), node_id) };
    }
}

extern "C-unwind" fn elem_decrement(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    // SAFETY: UIKit invokes `accessibilityDecrement` on a live element on the main thread.
    let bridge = unsafe { bridge_ptr(&*this) };
    if bridge.is_null() {
        return;
    }
    // SAFETY: `bridge` lives until `elem_dealloc`.
    let (view, node_id, adjustable) = unsafe {
        let b = &*bridge;
        let adjustable = b.state.borrow().adjustable;
        (b.slot.upgrade(), b.node_id, adjustable)
    };
    if adjustable && let Some(view) = view {
        // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
        unsafe { dispatch_a11y_decrement(view.as_ptr(), node_id) };
    }
}

extern "C-unwind" fn elem_scroll(this: *mut AnyObject, _cmd: Sel, direction: isize) -> BOOL {
    if this.is_null() {
        return NO;
    }
    // SAFETY: UIKit invokes `accessibilityScroll:` on a live element on the main thread.
    let bridge = unsafe { bridge_ptr(&*this) };
    if bridge.is_null() {
        return NO;
    }
    // SAFETY: `bridge` lives until `elem_dealloc`.
    let (view, node_id) = unsafe {
        let b = &*bridge;
        (b.slot.upgrade(), b.node_id)
    };
    let Some(view) = view else {
        return NO;
    };
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    objc_bool(unsafe { dispatch_a11y_scroll(view.as_ptr(), Some(node_id), direction) })
}

extern "C-unwind" fn elem_perform_escape(this: *mut AnyObject, _cmd: Sel) -> BOOL {
    if this.is_null() {
        return NO;
    }
    // SAFETY: UIKit invokes `accessibilityPerformEscape` on a live element on the main thread.
    let bridge = unsafe { bridge_ptr(&*this) };
    if bridge.is_null() {
        return NO;
    }
    // SAFETY: `bridge` lives until `elem_dealloc`.
    let Some(view) = (unsafe { (*bridge).slot.upgrade() }) else {
        return NO;
    };
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    objc_bool(unsafe { dispatch_a11y_escape(&view) })
}

extern "C-unwind" fn elem_perform_magic_tap(this: *mut AnyObject, _cmd: Sel) -> BOOL {
    let mut declined_view: Option<Retained<AnyObject>> = None;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if this.is_null() {
            return NO;
        }
        // SAFETY: UIKit invokes `accessibilityPerformMagicTap` on a live element on the main
        // thread.
        let bridge = unsafe { bridge_ptr(&*this) };
        if bridge.is_null() {
            return NO;
        }
        // SAFETY: `bridge` lives until `elem_dealloc`.
        let (view, node_id) = unsafe {
            let b = &*bridge;
            (b.slot.upgrade(), b.node_id)
        };
        let Some(view) = view else {
            return NO;
        };
        let view = declined_view.insert(view);
        // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
        let ok = unsafe { dispatch_a11y_magic_tap(view, Some(node_id)) };
        declined_view = None;
        objc_bool(ok)
    }));
    match result {
        Ok(handled) => handled,
        Err(_panic) => {
            if let Some(view) = declined_view {
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread;
                    // route a caught element panic through the same decline deduplication path
                    // as a normal `false` return so UIKit's responder-chain fallback to
                    // `RuneView` does not re-invoke the handler.
                    unsafe { mark_magic_tap_declined_by_element(&view) };
                }))
                .is_err()
                {
                    rune_core::eprintln_lossy!("rune: failed to mark declined iOS magic tap after element panic");
                }
            }
            NO
        }
    }
}

extern "C-unwind" fn elem_did_become_focused(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    // SAFETY: UIKit invokes `accessibilityElementDidBecomeFocused` on a live element on the main thread.
    let bridge = unsafe { bridge_ptr(&*this) };
    if bridge.is_null() {
        return;
    }
    // SAFETY: `bridge` lives until `elem_dealloc`.
    let (view, node_id) = unsafe {
        let b = &*bridge;
        (b.slot.upgrade(), b.node_id)
    };
    if let Some(view) = view {
        // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
        unsafe { dispatch_a11y_element_focused(view.as_ptr(), node_id) };
    }
}

extern "C-unwind" fn elem_did_lose_focus(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    // SAFETY: UIKit invokes `accessibilityElementDidLoseFocus` on a live element on the main
    // thread.
    let bridge = unsafe { bridge_ptr(&*this) };
    if bridge.is_null() {
        return;
    }
    // SAFETY: `bridge` lives until `elem_dealloc`.
    let (view, node_id) = unsafe {
        let b = &*bridge;
        (b.slot.upgrade(), b.node_id)
    };
    if let Some(view) = view {
        // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
        unsafe { dispatch_a11y_element_lost_focus(view.as_ptr(), node_id) };
    }
}

extern "C-unwind" fn elem_dealloc(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    // SAFETY: `dealloc` runs once before superclass teardown.
    unsafe {
        let bridge = bridge_ptr(&*this);
        if !bridge.is_null() {
            set_bridge_ptr(&*this, ptr::null_mut());
            let _ = Box::from_raw(bridge);
        }
        if let Some(superclass) = lookup_class(c"UIAccessibilityElement") {
            let _: () = msg_send_super![this, superclass, dealloc];
        }
    }
}

/// Clears cached focus and editability flags when an element is retired from `elements_by_node`
/// or its host view deactivates/drops so a UIKit-retained stale handle never acts as focused.
pub(super) unsafe fn retire_element(element: &AnyObject) {
    // SAFETY: `element` is a live `RuneAccessibilityElement` on the UIKit main thread.
    let bridge = unsafe { bridge_ptr(element) };
    if !bridge.is_null()
        // SAFETY: `bridge` lives until `elem_dealloc`.
        && let Ok(mut st) = unsafe { (*bridge).state.try_borrow_mut() }
    {
        st.focused = false;
        st.editable = false;
    }
}

pub(super) unsafe fn matches_kind(element: &AnyObject, desc: &IosElement) -> bool {
    let text_cls = rune_text_a11y_element_class();
    // SAFETY: `element` is a live `RuneAccessibilityElement` on the UIKit main thread.
    (unsafe { is_kind_of(element, text_cls) }) == desc.traits.contains(IosTraits::TEXT_ENTRY)
}

pub(super) unsafe fn allocate_element(
    container: &AnyObject,
    slot: &Arc<WakeSlot>,
    node_id: NodeId,
    is_text_entry: bool,
) -> Option<Retained<AnyObject>> {
    let cls = if is_text_entry {
        rune_text_a11y_element_class()
    } else {
        rune_a11y_element_class()
    };
    // SAFETY: `initWithAccessibilityContainer:` returns a +1 owned `RuneAccessibilityElement`
    // (or `RuneTextAccessibilityElement` subclass).
    let element: Retained<AnyObject> = unsafe {
        let allocated: *mut AnyObject = msg_send![cls, alloc];
        let raw: *mut AnyObject =
            msg_send![allocated, initWithAccessibilityContainer: ptr::from_ref(container)];
        Retained::from_retained(raw)?
    };
    let bridge = Box::into_raw(Box::new(ElementBridge {
        slot: Arc::clone(slot),
        node_id,
        state: RefCell::new(ElementBridgeState {
            activatable: false,
            adjustable: false,
            secure_text_entry: false,
            editable: false,
            focused: false,
            has_text: false,
            custom_targets: Vec::new(),
        }),
    }));
    // SAFETY: `element` is freshly allocated and exclusively owned here.
    unsafe { set_bridge_ptr(&element, bridge) };
    Some(element)
}

pub(super) unsafe fn configure_element(
    element: &AnyObject,
    slot: &Arc<WakeSlot>,
    desc: &IosElement,
) {
    // SAFETY: `element` is a live `RuneAccessibilityElement` on the UIKit main thread.
    unsafe {
        let _: () = msg_send![element, setIsAccessibilityElement: YES];
        set_opt_str!(element, setAccessibilityLabel, desc.label.as_deref());
        set_opt_str!(element, setAccessibilityValue, desc.value.as_deref());
        set_opt_str!(element, setAccessibilityHint, desc.hint.as_deref());
        set_opt_str!(element, setAccessibilityIdentifier, desc.identifier.as_deref());
        let traits = uikit_traits(desc.traits);
        let _: () = msg_send![element, setAccessibilityTraits: traits];
        let frame = cg_rect(desc.frame);
        let _: () = msg_send![element, setAccessibilityFrameInContainerSpace: frame];

        if responds_to(ptr::from_ref(element), sel!(setAccessibilityUserInputLabels:)) {
            if desc.user_input_labels.is_empty() {
                let nil: *const AnyObject = ptr::null();
                let _: () = msg_send![element, setAccessibilityUserInputLabels: nil];
            } else if let Some(arr) = new_mutable_array(desc.user_input_labels.len()) {
                for label in &desc.user_input_labels {
                    let ns = NSString::from_str(label);
                    let _: () = msg_send![&*arr, addObject: ns.as_objc_ptr()];
                }
                let _: () = msg_send![element, setAccessibilityUserInputLabels: arr.as_ptr()];
            }
        }

        let mut custom_targets = Vec::with_capacity(desc.custom_actions.len());
        if desc.custom_actions.is_empty() {
            let nil: *const AnyObject = ptr::null();
            let _: () = msg_send![element, setAccessibilityCustomActions: nil];
        } else if let (Some(action_cls), Some(actions_arr)) = (
            lookup_class(c"UIAccessibilityCustomAction"),
            new_mutable_array(desc.custom_actions.len()),
        ) {
            for action in &desc.custom_actions {
                let Some(target) =
                    new_custom_action_target(Arc::clone(slot), desc.node_id, action.id)
                else {
                    continue;
                };
                let ns_name = NSString::from_str(&action.name);
                let allocated: *mut AnyObject = msg_send![action_cls, alloc];
                let raw: *mut AnyObject = msg_send![
                    allocated,
                    initWithName: ns_name.as_objc_ptr(),
                    target: target.as_ptr(),
                    selector: sel!(performAction:)
                ];
                if let Some(ca) = Retained::from_retained(raw) {
                    let _: () = msg_send![&*actions_arr, addObject: ca.as_ptr()];
                    custom_targets.push(target);
                }
            }
            let _: () = msg_send![element, setAccessibilityCustomActions: actions_arr.as_ptr()];
        }

        let bridge = bridge_ptr(element);
        if !bridge.is_null() {
            let mut st = (*bridge).state.borrow_mut();
            st.activatable = desc.activatable;
            st.adjustable = desc.adjustable;
            st.secure_text_entry = desc.traits.contains(IosTraits::SECURE_TEXT_FIELD);
            st.editable = desc.editable;
            st.focused = desc.focused;
            st.has_text = desc.value.as_deref().is_some_and(|s| !s.is_empty());
            st.custom_targets = custom_targets;
        }
    }
}