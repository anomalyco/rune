//! `RuneAccessibilityElement` (`UIAccessibilityElement` subclass) and
//! `RuneIosCustomActionTarget` (`UIAccessibilityCustomAction` target) for `RuneView`.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr;
use std::sync::{Arc, OnceLock};

use accesskit::NodeId;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, NSObject, Sel};
use objc2::{AnyThread, DefinedClass, define_class, msg_send, sel};
use objc2_core_foundation::{CGFloat, CGPoint, CGRect, CGSize};
use objc2_foundation::NSString;

use crate::a11y::ios::{IosElement, IosFrame};

use super::super::display_link::WakeSlot;
use super::{
    dispatch_a11y_activate, dispatch_a11y_custom_action, dispatch_a11y_decrement,
    dispatch_a11y_element_focused, dispatch_a11y_element_lost_focus, dispatch_a11y_escape,
    dispatch_a11y_increment, dispatch_a11y_magic_tap, dispatch_a11y_scroll,
    mark_magic_tap_declined_by_element, new_mutable_array, uikit_traits,
};

macro_rules! set_opt_str {
    ($obj:expr, $setter:ident, $val:expr) => {
        match $val {
            Some(s) => {
                let ns = NSString::from_str(s);
                let _: () = msg_send![$obj, $setter: &*ns];
            }
            None => {
                let nil: *const AnyObject = ptr::null();
                let _: () = msg_send![$obj, $setter: nil];
            }
        }
    };
}

#[inline]
fn cg_rect(frame: IosFrame) -> CGRect {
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

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "RuneIosCustomActionTarget"]
    #[ivars = CustomActionIvars]
    struct CustomActionTarget;

    impl CustomActionTarget {
        #[unsafe(method(performAction:))]
        fn perform_action(&self, _action: *mut AnyObject) -> Bool {
            let Some(view) = self.ivars().slot.upgrade() else {
                return Bool::NO;
            };
            // SAFETY: UIKit invokes `UIAccessibilityCustomAction` on the main thread with a
            // strongly retained live `RuneView`.
            let ok = unsafe {
                dispatch_a11y_custom_action(
                    Retained::as_ptr(&view).cast_mut(),
                    self.ivars().node_id,
                    self.ivars().action_id,
                )
            };
            if ok { Bool::YES } else { Bool::NO }
        }
    }
);

impl CustomActionTarget {
    fn new(slot: Arc<WakeSlot>, node_id: NodeId, action_id: i32) -> Retained<Self> {
        let this = Self::alloc().set_ivars(CustomActionIvars {
            slot,
            node_id,
            action_id,
        });
        // SAFETY: `NSObject`'s `init` initializes a freshly allocated instance.
        unsafe { msg_send![super(this), init] }
    }
}

struct ElementBridgeState {
    activatable: bool,
    adjustable: bool,
    /// Keeps weak-referenced `UIAccessibilityCustomAction` targets alive while owned by this element.
    custom_targets: Vec<Retained<CustomActionTarget>>,
}

struct ElementBridge {
    slot: Arc<WakeSlot>,
    node_id: NodeId,
    state: RefCell<ElementBridgeState>,
}

const BRIDGE_IVAR: &std::ffi::CStr = c"_runeA11yBridge";

fn rune_a11y_element_class() -> &'static AnyClass {
    static CLASS: OnceLock<&'static AnyClass> = OnceLock::new();
    CLASS.get_or_init(|| {
        let Some(superclass) = AnyClass::get(c"UIAccessibilityElement") else {
            panic!("rune: UIKit UIAccessibilityElement class unavailable on iOS");
        };
        let Some(mut builder) = ClassBuilder::new(c"RuneAccessibilityElement", superclass) else {
            return AnyClass::get(c"RuneAccessibilityElement").unwrap_or(superclass);
        };
        builder.add_ivar::<*mut c_void>(BRIDGE_IVAR);
        // SAFETY: all selector signatures match UIKit's `UIAccessibility` / `UIAccessibilityAction`
        // / `UIAccessibilityFocus` Objective-C ABI contracts.
        unsafe {
            builder.add_method(
                sel!(isAccessibilityElement),
                elem_is_accessibility_element as extern "C" fn(*mut AnyObject, Sel) -> Bool,
            );
            builder.add_method(
                sel!(accessibilityActivate),
                elem_activate as extern "C" fn(*mut AnyObject, Sel) -> Bool,
            );
            builder.add_method(
                sel!(accessibilityIncrement),
                elem_increment as extern "C" fn(*mut AnyObject, Sel),
            );
            builder.add_method(
                sel!(accessibilityDecrement),
                elem_decrement as extern "C" fn(*mut AnyObject, Sel),
            );
            builder.add_method(
                sel!(accessibilityScroll:),
                elem_scroll as extern "C" fn(*mut AnyObject, Sel, isize) -> Bool,
            );
            builder.add_method(
                sel!(accessibilityPerformEscape),
                elem_perform_escape as extern "C" fn(*mut AnyObject, Sel) -> Bool,
            );
            builder.add_method(
                sel!(accessibilityPerformMagicTap),
                elem_perform_magic_tap as extern "C" fn(*mut AnyObject, Sel) -> Bool,
            );
            builder.add_method(
                sel!(accessibilityElementDidBecomeFocused),
                elem_did_become_focused as extern "C" fn(*mut AnyObject, Sel),
            );
            builder.add_method(
                sel!(accessibilityElementDidLoseFocus),
                elem_did_lose_focus as extern "C" fn(*mut AnyObject, Sel),
            );
            builder.add_method(
                sel!(dealloc),
                elem_dealloc as extern "C" fn(*mut AnyObject, Sel),
            );
        }
        builder.register()
    })
}

unsafe fn bridge_ptr(obj: &AnyObject) -> *mut ElementBridge {
    let Some(ivar) = obj.class().instance_variable(BRIDGE_IVAR) else {
        return ptr::null_mut();
    };
    // SAFETY: `_runeA11yBridge` was registered as `*mut c_void` on `RuneAccessibilityElement`.
    let raw: *mut c_void = unsafe { *ivar.load::<*mut c_void>(obj) };
    raw.cast::<ElementBridge>()
}

unsafe fn set_bridge_ptr(obj: &mut AnyObject, ptr: *mut ElementBridge) {
    if let Some(ivar) = obj.class().instance_variable(BRIDGE_IVAR) {
        // SAFETY: `_runeA11yBridge` was registered as `*mut c_void` on `RuneAccessibilityElement`.
        unsafe { *ivar.load_mut::<*mut c_void>(obj) = ptr.cast::<c_void>() };
    }
}

extern "C" fn elem_is_accessibility_element(_this: *mut AnyObject, _cmd: Sel) -> Bool {
    Bool::YES
}

extern "C" fn elem_activate(this: *mut AnyObject, _cmd: Sel) -> Bool {
    if this.is_null() {
        return Bool::NO;
    }
    // SAFETY: UIKit invokes `accessibilityActivate` on a live element on the main thread.
    let bridge = unsafe { bridge_ptr(&*this) };
    if bridge.is_null() {
        return Bool::NO;
    }
    // SAFETY: `bridge` lives until `elem_dealloc`.
    let (view, node_id, activatable) = unsafe {
        let b = &*bridge;
        let activatable = b.state.borrow().activatable;
        (b.slot.upgrade(), b.node_id, activatable)
    };
    let Some(view) = view else {
        return Bool::NO;
    };
    if !activatable {
        return Bool::NO;
    }
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let ok = unsafe { dispatch_a11y_activate(Retained::as_ptr(&view).cast_mut(), node_id) };
    if ok { Bool::YES } else { Bool::NO }
}

extern "C" fn elem_increment(this: *mut AnyObject, _cmd: Sel) {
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
        unsafe { dispatch_a11y_increment(Retained::as_ptr(&view).cast_mut(), node_id) };
    }
}

extern "C" fn elem_decrement(this: *mut AnyObject, _cmd: Sel) {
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
        unsafe { dispatch_a11y_decrement(Retained::as_ptr(&view).cast_mut(), node_id) };
    }
}

extern "C" fn elem_scroll(this: *mut AnyObject, _cmd: Sel, direction: isize) -> Bool {
    if this.is_null() {
        return Bool::NO;
    }
    // SAFETY: UIKit invokes `accessibilityScroll:` on a live element on the main thread.
    let bridge = unsafe { bridge_ptr(&*this) };
    if bridge.is_null() {
        return Bool::NO;
    }
    // SAFETY: `bridge` lives until `elem_dealloc`.
    let (view, node_id) = unsafe {
        let b = &*bridge;
        (b.slot.upgrade(), b.node_id)
    };
    let Some(view) = view else {
        return Bool::NO;
    };
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let ok =
        unsafe { dispatch_a11y_scroll(Retained::as_ptr(&view).cast_mut(), Some(node_id), direction) };
    if ok { Bool::YES } else { Bool::NO }
}

extern "C" fn elem_perform_escape(this: *mut AnyObject, _cmd: Sel) -> Bool {
    if this.is_null() {
        return Bool::NO;
    }
    // SAFETY: UIKit invokes `accessibilityPerformEscape` on a live element on the main thread.
    let bridge = unsafe { bridge_ptr(&*this) };
    if bridge.is_null() {
        return Bool::NO;
    }
    // SAFETY: `bridge` lives until `elem_dealloc`.
    let Some(view) = (unsafe { (*bridge).slot.upgrade() }) else {
        return Bool::NO;
    };
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let ok = unsafe { dispatch_a11y_escape(&view) };
    if ok { Bool::YES } else { Bool::NO }
}

extern "C" fn elem_perform_magic_tap(this: *mut AnyObject, _cmd: Sel) -> Bool {
    let mut declined_view: Option<Retained<AnyObject>> = None;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if this.is_null() {
            return Bool::NO;
        }
        // SAFETY: UIKit invokes `accessibilityPerformMagicTap` on a live element on the main
        // thread.
        let bridge = unsafe { bridge_ptr(&*this) };
        if bridge.is_null() {
            return Bool::NO;
        }
        // SAFETY: `bridge` lives until `elem_dealloc`.
        let (view, node_id) = unsafe {
            let b = &*bridge;
            (b.slot.upgrade(), b.node_id)
        };
        let Some(view) = view else {
            return Bool::NO;
        };
        let view = declined_view.insert(view);
        // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
        let ok = unsafe { dispatch_a11y_magic_tap(view, Some(node_id)) };
        declined_view = None;
        if ok { Bool::YES } else { Bool::NO }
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
                    eprintln!("rune: failed to mark declined iOS magic tap after element panic");
                }
            }
            Bool::NO
        }
    }
}

extern "C" fn elem_did_become_focused(this: *mut AnyObject, _cmd: Sel) {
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
        unsafe { dispatch_a11y_element_focused(Retained::as_ptr(&view).cast_mut(), node_id) };
    }
}

extern "C" fn elem_did_lose_focus(this: *mut AnyObject, _cmd: Sel) {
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
        unsafe { dispatch_a11y_element_lost_focus(Retained::as_ptr(&view).cast_mut(), node_id) };
    }
}

extern "C" fn elem_dealloc(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    // SAFETY: `dealloc` runs once before superclass teardown.
    unsafe {
        let bridge = bridge_ptr(&*this);
        if !bridge.is_null() {
            set_bridge_ptr(&mut *this, ptr::null_mut());
            let _ = Box::from_raw(bridge);
        }
        if let Some(superclass) = AnyClass::get(c"UIAccessibilityElement") {
            let _: () = msg_send![super(&*this, superclass), dealloc];
        }
    }
}

pub(super) unsafe fn allocate_element(
    container: &AnyObject,
    slot: &Arc<WakeSlot>,
    node_id: NodeId,
) -> Option<Retained<AnyObject>> {
    let cls = rune_a11y_element_class();
    // SAFETY: `initWithAccessibilityContainer:` returns a +1 owned `RuneAccessibilityElement`.
    let element: Retained<AnyObject> = unsafe {
        let allocated: *mut AnyObject = msg_send![cls, alloc];
        let raw: *mut AnyObject = msg_send![allocated, initWithAccessibilityContainer: container];
        Retained::from_raw(raw)?
    };
    let bridge = Box::into_raw(Box::new(ElementBridge {
        slot: Arc::clone(slot),
        node_id,
        state: RefCell::new(ElementBridgeState {
            activatable: false,
            adjustable: false,
            custom_targets: Vec::new(),
        }),
    }));
    let elem_ptr = Retained::as_ptr(&element).cast_mut();
    // SAFETY: `element` is freshly allocated and exclusively owned here.
    unsafe { set_bridge_ptr(&mut *elem_ptr, bridge) };
    Some(element)
}

pub(super) unsafe fn configure_element(
    element: &AnyObject,
    slot: &Arc<WakeSlot>,
    desc: &IosElement,
) {
    // SAFETY: `element` is a live `RuneAccessibilityElement` on the UIKit main thread.
    unsafe {
        let _: () = msg_send![element, setIsAccessibilityElement: Bool::YES];
        set_opt_str!(element, setAccessibilityLabel, desc.label.as_deref());
        set_opt_str!(element, setAccessibilityValue, desc.value.as_deref());
        set_opt_str!(element, setAccessibilityHint, desc.hint.as_deref());
        set_opt_str!(element, setAccessibilityIdentifier, desc.identifier.as_deref());
        let traits = uikit_traits(desc.traits);
        let _: () = msg_send![element, setAccessibilityTraits: traits];
        let frame = cg_rect(desc.frame);
        let _: () = msg_send![element, setAccessibilityFrameInContainerSpace: frame];

        let has_user_input_labels: bool =
            msg_send![element, respondsToSelector: sel!(setAccessibilityUserInputLabels:)];
        if has_user_input_labels {
            if desc.user_input_labels.is_empty() {
                let nil: *const AnyObject = ptr::null();
                let _: () = msg_send![element, setAccessibilityUserInputLabels: nil];
            } else if let Some(arr) = new_mutable_array(desc.user_input_labels.len()) {
                for label in &desc.user_input_labels {
                    let ns = NSString::from_str(label);
                    let _: () = msg_send![&*arr, addObject: &*ns];
                }
                let _: () = msg_send![element, setAccessibilityUserInputLabels: &*arr];
            }
        }

        let mut custom_targets = Vec::with_capacity(desc.custom_actions.len());
        if desc.custom_actions.is_empty() {
            let nil: *const AnyObject = ptr::null();
            let _: () = msg_send![element, setAccessibilityCustomActions: nil];
        } else if let (Some(action_cls), Some(actions_arr)) = (
            AnyClass::get(c"UIAccessibilityCustomAction"),
            new_mutable_array(desc.custom_actions.len()),
        ) {
            for action in &desc.custom_actions {
                let target = CustomActionTarget::new(Arc::clone(slot), desc.node_id, action.id);
                let ns_name = NSString::from_str(&action.name);
                let allocated: *mut AnyObject = msg_send![action_cls, alloc];
                let raw: *mut AnyObject = msg_send![
                    allocated,
                    initWithName: &*ns_name,
                    target: &*target,
                    selector: sel!(performAction:)
                ];
                if let Some(ca) = Retained::from_raw(raw) {
                    let _: () = msg_send![&*actions_arr, addObject: &*ca];
                    custom_targets.push(target);
                }
            }
            let _: () = msg_send![element, setAccessibilityCustomActions: &*actions_arr];
        }

        let bridge = bridge_ptr(element);
        if !bridge.is_null() {
            let mut st = (*bridge).state.borrow_mut();
            st.activatable = desc.activatable;
            st.adjustable = desc.adjustable;
            st.custom_targets = custom_targets;
        }
    }
}