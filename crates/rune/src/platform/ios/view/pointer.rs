//! UIKit `UIHoverGestureRecognizer` (iOS 13+) and `UIPointerInteraction` (iPadOS 13.4+) host for
//! `RuneView`.
//!
//! All UIKit classes and version-gated selectors (`zOffset`, `altitudeAngle`, `azimuthAngleInView:`,
//! `rollAngle`, `UIPointerInteraction`, `UIPointerRegion`, `UIPointerShape`, `UIPointerStyle`) are
//! resolved dynamically at runtime so older iOS versions never crash.
//!
//! [`PointerHost`] lives on `ViewCell` outside `cell.inner` so synchronous UIKit delegate callbacks
//! (`pointerInteraction:regionForRequest:defaultRegion:` / `styleForRegion:`) never double-borrow
//! `ViewCell`. Target/delegate objects hold only `Arc<WakeSlot>` (weak view reference), avoiding
//! retain cycles, and are detached from `RuneView` on `Event::Destroy` / `dealloc`.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::ffi::{CStr, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::{Arc, OnceLock};

use rune_objc::{
    AnyObject, BOOL, CGFloat, CGPoint, CGRect, CGSize, Class, NO, NSString, Retained, Sel, class,
    from_objc_bool, ivar_ptr_mut, lookup_class, msg_send, msg_send_super, sel,
};

use crate::platform::ios::display_link::WakeSlot;
use crate::platform::ios::host::objc::{
    add_boxed_ivars_slot, add_method, alloc_init_with_ivars, dealloc_boxed_ivars, lookup_protocol,
    read_boxed_ivars, read_nsstring_if_kind, responds_to, rune_subclass,
};
use crate::platform::ios::hover::{
    self, HoverGestureAction, PointerStyleKind, RawUiHoverTelemetry,
};
use crate::platform::ios::machine::Event;
use crate::platform::ios::touch;
use crate::runtime::PointerTarget;

use super::{query_pointer_target, step_view_retained};

/// UIKit `UIAxisNeither` (`0`).
const UI_AXIS_NEITHER: usize = 0;
/// UIKit `UIAxisVertical` (`1 << 1` = `2`).
const UI_AXIS_VERTICAL: usize = 2;

const DELEGATE_STATE_IVAR: &CStr = c"_runePointerState";

// ── UIHoverGestureRecognizer target ──────────────────────────────────────────────────────────

struct HoverTargetIvars {
    slot: Arc<WakeSlot>,
}

extern "C-unwind" fn hover_target_handle(
    this: *mut AnyObject,
    _cmd: Sel,
    recognizer: *mut AnyObject,
) {
    let caught = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `this` is a live `RuneIosHoverTarget` on UIKit's main thread.
        if let Some(ivars) = unsafe { read_boxed_ivars::<HoverTargetIvars>(this) } {
            ivars.handle_hover_inner(recognizer);
        }
    }));
    if caught.is_err() {
        rune_core::eprintln_lossy!("rune: RuneIosHoverTarget handleHover: panicked");
    }
}

fn hover_target_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    rune_subclass(&CLASS, c"RuneIosHoverTarget", c"NSObject", |builder| {
        add_boxed_ivars_slot(builder);
        // SAFETY: method signatures match UIKit gesture target-action and `NSObject.dealloc`.
        unsafe {
            add_method!(
                builder,
                sel!(handleHover:),
                c"v@:@",
                hover_target_handle => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject)
            );
            add_method!(
                builder,
                sel!(dealloc),
                c"v@:",
                dealloc_boxed_ivars::<HoverTargetIvars> => unsafe extern "C-unwind" fn(*mut AnyObject, Sel)
            );
        }
    })
}

fn new_hover_target(slot: Arc<WakeSlot>) -> Option<Retained<AnyObject>> {
    // SAFETY: `hover_target_class` registers `IVARS_SLOT` and `dealloc_boxed_ivars`.
    unsafe { alloc_init_with_ivars(hover_target_class(), HoverTargetIvars { slot }) }
}

impl HoverTargetIvars {
    fn handle_hover_inner(&self, recognizer: *mut AnyObject) {
        if recognizer.is_null() {
            return;
        }
        let Some(view) = self.slot.upgrade() else {
            return;
        };
        // SAFETY: UIKit invokes gesture targets on the main thread with a live recognizer.
        let raw_state: isize = unsafe { msg_send![recognizer, state] };
        match hover::gesture_action_from_raw(raw_state) {
            None => {}
            Some(HoverGestureAction::Leave) => {
                // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
                unsafe { step_view_retained(&view, Event::HoverLeave) };
            }
            Some(HoverGestureAction::Move) => {
                let view_ptr = view.as_ptr();
                // SAFETY: `recognizer` and `view_ptr` are live main-thread UIKit objects.
                let point: CGPoint =
                    unsafe { msg_send![recognizer, locationInView: view_ptr] };
                // SAFETY: `recognizer` is a live main-thread `UIHoverGestureRecognizer *`.
                let has_z = unsafe { responds_to(recognizer, sel!(zOffset)) };
                let z_offset = has_z.then(|| {
                    // SAFETY: selector verified above on live main-thread `recognizer`.
                    let z: CGFloat = unsafe { msg_send![recognizer, zOffset] };
                    z
                });
                // SAFETY: `recognizer` is a live main-thread `UIHoverGestureRecognizer *`.
                let has_alt = unsafe { responds_to(recognizer, sel!(altitudeAngle)) };
                let altitude_rad = has_alt.then(|| {
                    // SAFETY: selector verified above on live main-thread `recognizer`.
                    let a: CGFloat = unsafe { msg_send![recognizer, altitudeAngle] };
                    a
                });
                // SAFETY: `recognizer` is a live main-thread `UIHoverGestureRecognizer *`.
                let has_az = unsafe { responds_to(recognizer, sel!(azimuthAngleInView:)) };
                let azimuth_rad = has_az.then(|| {
                    // SAFETY: selector verified above on live main-thread `recognizer` and `view_ptr`.
                    let az: CGFloat =
                        unsafe { msg_send![recognizer, azimuthAngleInView: view_ptr] };
                    az
                });
                // SAFETY: `recognizer` is a live main-thread `UIHoverGestureRecognizer *`.
                let has_roll = unsafe { responds_to(recognizer, sel!(rollAngle)) };
                let roll_rad = has_roll.then(|| {
                    // SAFETY: selector verified above on live main-thread `recognizer`.
                    let r: CGFloat = unsafe { msg_send![recognizer, rollAngle] };
                    r
                });
                let telemetry = RawUiHoverTelemetry {
                    id: touch::touch_id_from_ptr(recognizer.addr()),
                    z_offset,
                    altitude_rad,
                    azimuth_rad,
                    roll_rad,
                };
                // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
                unsafe {
                    step_view_retained(
                        &view,
                        Event::Hover {
                            raw_state,
                            x: point.x as f32,
                            y: point.y as f32,
                            telemetry,
                        },
                    );
                }
            }
        }
    }
}

// ── UIPointerInteractionDelegate ─────────────────────────────────────────────────────────────

struct PointerDelegateState {
    slot: Arc<WakeSlot>,
    last_target: Cell<PointerTarget>,
    regions: RefCell<hover::PointerRegionRing>,
}

fn pointer_delegate_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    rune_subclass(&CLASS, c"RuneIosPointerDelegate", c"NSObject", |builder| {
        if let Some(proto) = lookup_protocol(c"UIPointerInteractionDelegate") {
            let _ = builder.add_protocol(proto);
        }
        // SAFETY: ivar and method encodings match `UIPointerInteractionDelegate` ABI.
        unsafe {
            builder.add_ivar::<*mut c_void>(DELEGATE_STATE_IVAR, c"^v");
            add_method!(builder, sel!(pointerInteraction:regionForRequest:defaultRegion:), c"@@:@@@", pi_region_for_request => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject, *mut AnyObject) -> *mut AnyObject);
            add_method!(builder, sel!(pointerInteraction:styleForRegion:), c"@@:@@", pi_style_for_region => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> *mut AnyObject);
            add_method!(builder, sel!(dealloc), c"v@:", pi_dealloc => extern "C-unwind" fn(*mut AnyObject, Sel));
        }
    })
}

unsafe fn state_ptr(obj: &AnyObject) -> *mut PointerDelegateState {
    // SAFETY: `_runePointerState` was registered as `*mut c_void` on `RuneIosPointerDelegate`.
    let Some(slot) =
        (unsafe { ivar_ptr_mut::<*mut c_void>(ptr::from_ref(obj).cast_mut(), DELEGATE_STATE_IVAR) })
    else {
        return ptr::null_mut();
    };
    // SAFETY: `slot` points to the initialized `*mut c_void` ivar.
    unsafe { slot.read() }.cast::<PointerDelegateState>()
}

unsafe fn set_state_ptr(obj: &AnyObject, value: *mut PointerDelegateState) {
    // SAFETY: `_runePointerState` was registered as `*mut c_void` on `RuneIosPointerDelegate`.
    if let Some(slot) =
        unsafe { ivar_ptr_mut::<*mut c_void>(ptr::from_ref(obj).cast_mut(), DELEGATE_STATE_IVAR) }
    {
        // SAFETY: `slot` points to the `*mut c_void` ivar.
        unsafe { slot.write(value.cast::<c_void>()) };
    }
}

#[inline]
fn to_cg_rect(rect: [f32; 4]) -> CGRect {
    CGRect {
        origin: CGPoint {
            x: rect[0] as CGFloat,
            y: rect[1] as CGFloat,
        },
        size: CGSize {
            width: rect[2] as CGFloat,
            height: rect[3] as CGFloat,
        },
    }
}

extern "C-unwind" fn pi_region_for_request(
    this: *mut AnyObject,
    _cmd: Sel,
    _interaction: *mut AnyObject,
    request: *mut AnyObject,
    _default_region: *mut AnyObject,
) -> *mut AnyObject {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        pi_region_for_request_inner(this, request)
    }))
    .unwrap_or_else(|_| {
        rune_core::eprintln_lossy!("rune: RuneIosPointerDelegate regionForRequest: panicked");
        ptr::null_mut()
    })
}

unsafe fn pi_region_for_request_inner(
    this: *mut AnyObject,
    request: *mut AnyObject,
) -> *mut AnyObject {
    if this.is_null() || request.is_null() {
        return ptr::null_mut();
    }
    // Retain `this` across `query_pointer_target` so a reentrant teardown cannot deallocate
    // `PointerDelegateState` before this callback returns.
    // SAFETY: UIKit invokes `UIPointerInteractionDelegate` on the main thread with a live delegate.
    let Some(_keep_delegate) = (unsafe { Retained::retain_raw(this) }) else {
        return ptr::null_mut();
    };
    // SAFETY: `this` is strongly retained by `_keep_delegate` on the main thread.
    let ptr = unsafe { state_ptr(&*this) };
    if ptr.is_null() {
        return ptr::null_mut();
    }
    let state = unsafe { &*ptr };
    let Some(view) = state.slot.upgrade() else {
        return ptr::null_mut();
    };
    // SAFETY: `request` is a live main-thread `UIPointerRegionRequest *`.
    if !unsafe { responds_to(request, sel!(location)) } {
        return ptr::null_mut();
    }
    let loc: CGPoint = unsafe { msg_send![request, location] };
    let location = (loc.x as f32, loc.y as f32);
    // SAFETY: `view` is strongly retained on the main thread and `query_pointer_target` guards
    // reentrancy through `EventPump`.
    let target = unsafe { query_pointer_target(&view, location.0, location.1) };
    if !state.slot.is_alive() {
        return ptr::null_mut();
    }
    state.last_target.set(target);
    let Some(rect) = hover::pointer_region_rect(target, location) else {
        return ptr::null_mut();
    };
    let Some(region_cls) = lookup_class(c"UIPointerRegion") else {
        return ptr::null_mut();
    };
    let has_ctor: BOOL =
        unsafe { msg_send![region_cls, respondsToSelector: sel!(regionWithRect:identifier:)] };
    if !from_objc_bool(has_ctor) {
        return ptr::null_mut();
    }
    let region_id = {
        let Ok(mut regions) = state.regions.try_borrow_mut() else {
            return ptr::null_mut();
        };
        regions.record(target, location)
    };
    let ident = NSString::from_str(&hover::format_region_identifier(region_id));
    let region: Option<Retained<AnyObject>> = unsafe {
        let raw: *mut AnyObject = msg_send![
            region_cls,
            regionWithRect: to_cg_rect(rect),
            identifier: ident.as_objc_ptr()
        ];
        Retained::retain_raw(raw)
    };
    region.map_or(ptr::null_mut(), Retained::autorelease)
}

extern "C-unwind" fn pi_style_for_region(
    this: *mut AnyObject,
    _cmd: Sel,
    _interaction: *mut AnyObject,
    region: *mut AnyObject,
) -> *mut AnyObject {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        pi_style_for_region_inner(this, region)
    }))
    .unwrap_or_else(|_| {
        rune_core::eprintln_lossy!("rune: RuneIosPointerDelegate styleForRegion: panicked");
        ptr::null_mut()
    })
}

unsafe fn pi_style_for_region_inner(
    this: *mut AnyObject,
    region: *mut AnyObject,
) -> *mut AnyObject {
    if this.is_null() || region.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: UIKit invokes `UIPointerInteractionDelegate` on the main thread with live objects.
    let ptr = unsafe { state_ptr(&*this) };
    if ptr.is_null() {
        return ptr::null_mut();
    }
    let state = unsafe { &*ptr };
    if !state.slot.is_alive() {
        return ptr::null_mut();
    }
    // SAFETY: `region` is a live main-thread `UIPointerRegion *`.
    if !unsafe { responds_to(region, sel!(identifier)) } {
        return ptr::null_mut();
    }
    let ident: *mut AnyObject = unsafe { msg_send![region, identifier] };
    // SAFETY: `region` is live for the duration of this callback; `identifier` is nil or a live
    // `id<NSObject>` retained by `region`.
    let Some(ident_str) = (unsafe { ident.as_ref().and_then(|obj| read_nsstring_if_kind(obj)) })
    else {
        return ptr::null_mut();
    };
    let Some(region_id) = hover::parse_region_identifier(&ident_str) else {
        return ptr::null_mut();
    };
    let entry = {
        let Ok(regions) = state.regions.try_borrow() else {
            return ptr::null_mut();
        };
        regions.lookup(region_id)
    };
    let Some((target, location)) = entry else {
        return ptr::null_mut();
    };
    // SAFETY: main-thread UIKit `UIPointerStyle` / `UIPointerShape` construction.
    let style = unsafe { build_pointer_style(target, location) };
    style.map_or(ptr::null_mut(), Retained::autorelease)
}

extern "C-unwind" fn pi_dealloc(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    let state_caught = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `dealloc` runs once before superclass teardown.
        unsafe {
            let ptr = state_ptr(&*this);
            if !ptr.is_null() {
                set_state_ptr(&*this, ptr::null_mut());
                drop(Box::from_raw(ptr));
            }
        }
    }));
    if state_caught.is_err() {
        rune_core::eprintln_lossy!("rune: RuneIosPointerDelegate dealloc state drop panicked");
    }
    let super_caught = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `dealloc` finishes with superclass teardown.
        unsafe {
            let () = msg_send_super![this, class!(NSObject), dealloc];
        }
    }));
    if super_caught.is_err() {
        rune_core::eprintln_lossy!("rune: RuneIosPointerDelegate super dealloc panicked");
    }
}

/// Builds an iPadOS `UIPointerStyle` for `target` at `location`, or `None` for the system default.
///
/// For `Cursor::Pointer`, uses `UIPointerStyle.styleWithShape:constrainedAxes:` paired with
/// `UIPointerShape.shapeWithRoundedRect:cornerRadius:` rather than a `UITargetedPreview` lift
/// effect on `RuneView`, because `RuneView` is a single `CAMetalLayer` canvas (lifting `RuneView`
/// would lift the entire screen and throws if the view is momentarily detached from a window).
unsafe fn build_pointer_style(
    target: PointerTarget,
    location: (f32, f32),
) -> Option<Retained<AnyObject>> {
    let style_cls = lookup_class(c"UIPointerStyle")?;
    match hover::pointer_style_for_target(target, location) {
        PointerStyleKind::SystemDefault => None,
        PointerStyleKind::Hidden => {
            let has_hidden: BOOL =
                unsafe { msg_send![style_cls, respondsToSelector: sel!(hiddenPointerStyle)] };
            if !from_objc_bool(has_hidden) {
                return None;
            }
            // SAFETY: selector verified above; retains the autoreleased `UIPointerStyle *`.
            unsafe {
                let raw: *mut AnyObject = msg_send![style_cls, hiddenPointerStyle];
                Retained::retain_raw(raw)
            }
        }
        PointerStyleKind::Beam { preferred_length } => {
            let shape_cls = lookup_class(c"UIPointerShape")?;
            // SAFETY: `shape_cls` is the loaded `UIPointerShape` class.
            let has_beam: BOOL = unsafe {
                msg_send![
                    shape_cls,
                    respondsToSelector: sel!(beamWithPreferredLength:axis:)
                ]
            };
            // SAFETY: `style_cls` is the loaded `UIPointerStyle` class.
            let has_style: BOOL = unsafe {
                msg_send![
                    style_cls,
                    respondsToSelector: sel!(styleWithShape:constrainedAxes:)
                ]
            };
            if !from_objc_bool(has_beam) || !from_objc_bool(has_style) {
                return None;
            }
            // SAFETY: selector verified above; retains the autoreleased `UIPointerShape *`.
            let shape: Option<Retained<AnyObject>> = unsafe {
                let raw: *mut AnyObject = msg_send![
                    shape_cls,
                    beamWithPreferredLength: preferred_length as CGFloat,
                    axis: UI_AXIS_VERTICAL
                ];
                Retained::retain_raw(raw)
            };
            let shape = shape?;
            // SAFETY: selector verified above; retains the autoreleased `UIPointerStyle *`.
            unsafe {
                let raw: *mut AnyObject = msg_send![
                    style_cls,
                    styleWithShape: shape.as_ptr(),
                    constrainedAxes: UI_AXIS_NEITHER
                ];
                Retained::retain_raw(raw)
            }
        }
        PointerStyleKind::RoundedRect {
            rect,
            corner_radius,
        } => {
            let shape_cls = lookup_class(c"UIPointerShape")?;
            // SAFETY: `shape_cls` is the loaded `UIPointerShape` class.
            let has_rounded: BOOL = unsafe {
                msg_send![
                    shape_cls,
                    respondsToSelector: sel!(shapeWithRoundedRect:cornerRadius:)
                ]
            };
            // SAFETY: `style_cls` is the loaded `UIPointerStyle` class.
            let has_style: BOOL = unsafe {
                msg_send![
                    style_cls,
                    respondsToSelector: sel!(styleWithShape:constrainedAxes:)
                ]
            };
            if !from_objc_bool(has_rounded) || !from_objc_bool(has_style) {
                return None;
            }
            // SAFETY: selector verified above; retains the autoreleased `UIPointerShape *`.
            let shape: Option<Retained<AnyObject>> = unsafe {
                let raw: *mut AnyObject = msg_send![
                    shape_cls,
                    shapeWithRoundedRect: to_cg_rect(rect),
                    cornerRadius: corner_radius as CGFloat
                ];
                Retained::retain_raw(raw)
            };
            let shape = shape?;
            // SAFETY: selector verified above; retains the autoreleased `UIPointerStyle *`.
            unsafe {
                let raw: *mut AnyObject = msg_send![
                    style_cls,
                    styleWithShape: shape.as_ptr(),
                    constrainedAxes: UI_AXIS_NEITHER
                ];
                Retained::retain_raw(raw)
            }
        }
    }
}

// ── Host lifecycle & deferred invalidation ───────────────────────────────────────────────────

/// Deferred UIKit pointer-interaction updates collected while `cell.inner` is borrowed and flushed
/// after releasing `cell.inner`.
#[derive(Default)]
pub(super) struct PendingPointerUi {
    pub(super) sync_target: Option<PointerTarget>,
    pub(super) teardown: bool,
}

impl PendingPointerUi {
    pub(super) fn is_empty(&self) -> bool {
        self.sync_target.is_none() && !self.teardown
    }
}

/// Owns `RuneView`'s `UIHoverGestureRecognizer` and `UIPointerInteraction` outside `cell.inner`.
#[derive(Default)]
pub(super) struct PointerHost {
    hover_recognizer: Option<Retained<AnyObject>>,
    hover_target: Option<Retained<AnyObject>>,
    pointer_interaction: Option<Retained<AnyObject>>,
    pointer_delegate: Option<Retained<AnyObject>>,
    last_target: PointerTarget,
}

impl PointerHost {
    /// Attaches `UIHoverGestureRecognizer` (iOS 13+) and `UIPointerInteraction` (iPadOS 13.4+)
    /// to `view` when supported by the running UIKit runtime.
    ///
    /// # Safety
    /// Must be called on UIKit's main thread with a live `RuneView`.
    pub(super) unsafe fn attach(view: &AnyObject, slot: Arc<WakeSlot>) -> Self {
        let (hover_recognizer, hover_target) =
            unsafe { attach_hover_recognizer(view, Arc::clone(&slot)) };
        let (pointer_interaction, pointer_delegate) =
            unsafe { attach_pointer_interaction(view, slot) };
        Self {
            hover_recognizer,
            hover_target,
            pointer_interaction,
            pointer_delegate,
            last_target: PointerTarget::default(),
        }
    }
}

unsafe fn attach_hover_recognizer(
    view: &AnyObject,
    slot: Arc<WakeSlot>,
) -> (Option<Retained<AnyObject>>, Option<Retained<AnyObject>>) {
    let Some(cls) = lookup_class(c"UIHoverGestureRecognizer") else {
        return (None, None);
    };
    // SAFETY: `view` is a live main-thread `RuneView`.
    if !unsafe { responds_to(ptr::from_ref(view), sel!(addGestureRecognizer:)) } {
        return (None, None);
    }
    let Some(target) = new_hover_target(slot) else {
        return (None, None);
    };
    // SAFETY: `UIHoverGestureRecognizer.alloc.initWithTarget:action:` returns a +1 instance.
    let recognizer: Option<Retained<AnyObject>> = unsafe {
        let alloc: *mut AnyObject = msg_send![cls, alloc];
        let raw: *mut AnyObject =
            msg_send![alloc, initWithTarget: target.as_ptr(), action: sel!(handleHover:)];
        Retained::from_retained(raw)
    };
    let Some(recognizer) = recognizer else {
        return (None, None);
    };
    unsafe {
        if responds_to(recognizer.as_ptr(), sel!(setCancelsTouchesInView:)) {
            let () = msg_send![&*recognizer, setCancelsTouchesInView: NO];
        }
        let () = msg_send![view, addGestureRecognizer: recognizer.as_ptr()];
    }
    (Some(recognizer), Some(target))
}

unsafe fn attach_pointer_interaction(
    view: &AnyObject,
    slot: Arc<WakeSlot>,
) -> (Option<Retained<AnyObject>>, Option<Retained<AnyObject>>) {
    let Some(cls) = lookup_class(c"UIPointerInteraction") else {
        return (None, None);
    };
    // SAFETY: `view` is a live main-thread `RuneView`.
    if !unsafe { responds_to(ptr::from_ref(view), sel!(addInteraction:)) } {
        return (None, None);
    }
    let del_cls = pointer_delegate_class();
    // SAFETY: `RuneIosPointerDelegate` inherits `NSObject.new`, returning a +1 instance or nil.
    let raw_del: *mut AnyObject = unsafe { msg_send![del_cls, new] };
    // SAFETY: `raw_del` is null or a +1 owned instance from `+new`.
    let Some(delegate) = (unsafe { Retained::from_retained(raw_del) }) else {
        return (None, None);
    };
    let state = Box::into_raw(Box::new(PointerDelegateState {
        slot,
        last_target: Cell::new(PointerTarget::default()),
        regions: RefCell::new(hover::PointerRegionRing::default()),
    }));
    // SAFETY: `delegate` is a freshly allocated `RuneIosPointerDelegate`.
    unsafe { set_state_ptr(&delegate, state) };
    // SAFETY: `UIPointerInteraction.alloc.initWithDelegate:` returns a +1 instance.
    let interaction: Option<Retained<AnyObject>> = unsafe {
        let alloc: *mut AnyObject = msg_send![cls, alloc];
        let raw: *mut AnyObject = msg_send![alloc, initWithDelegate: delegate.as_ptr()];
        Retained::from_retained(raw)
    };
    let Some(interaction) = interaction else {
        return (None, None);
    };
    unsafe {
        let () = msg_send![view, addInteraction: interaction.as_ptr()];
    }
    (Some(interaction), Some(delegate))
}

/// Flushes deferred `UIPointerInteraction` invalidation or teardown AFTER `cell.inner` has been
/// released so synchronous UIKit delegate callbacks never double-borrow `ViewCell`.
///
/// # Safety
/// Must be called on UIKit's main thread with a live `RuneView` and unborrowed `cell.inner`.
pub(super) unsafe fn flush_ui(
    host_cell: &RefCell<PointerHost>,
    view: &AnyObject,
    pending: PendingPointerUi,
    alive: bool,
) {
    if pending.is_empty() {
        return;
    }
    if pending.teardown {
        let detached = {
            let Ok(mut host) = host_cell.try_borrow_mut() else {
                return;
            };
            host.last_target = PointerTarget::default();
            (
                host.hover_recognizer.take(),
                host.hover_target.take(),
                host.pointer_interaction.take(),
                host.pointer_delegate.take(),
            )
        };
        let (hover_recognizer, hover_target, pointer_interaction, pointer_delegate) = detached;
        if let Some(recognizer) = hover_recognizer {
            unsafe {
                if let Some(ref target) = hover_target
                    && responds_to(recognizer.as_ptr(), sel!(removeTarget:action:))
                {
                    let () = msg_send![
                        &*recognizer,
                        removeTarget: target.as_ptr(),
                        action: sel!(handleHover:)
                    ];
                }
                if responds_to(ptr::from_ref(view), sel!(removeGestureRecognizer:)) {
                    let () = msg_send![view, removeGestureRecognizer: recognizer.as_ptr()];
                }
            }
        }
        drop(hover_target);
        if let Some(interaction) = pointer_interaction {
            unsafe {
                if responds_to(ptr::from_ref(view), sel!(removeInteraction:)) {
                    let () = msg_send![view, removeInteraction: interaction.as_ptr()];
                }
            }
        }
        drop(pointer_delegate);
        return;
    }
    if !alive {
        return;
    }
    let Some(next_target) = pending.sync_target else {
        return;
    };
    let interaction_to_invalidate = {
        let Ok(mut host) = host_cell.try_borrow_mut() else {
            return;
        };
        let current = host
            .pointer_delegate
            .as_ref()
            .and_then(|del| {
                let ptr = unsafe { state_ptr(&**del) };
                (!ptr.is_null()).then(|| unsafe { (*ptr).last_target.get() })
            })
            .unwrap_or(host.last_target);
        host.last_target = next_target;
        if hover::pointer_target_changed(&current, &next_target) {
            host.pointer_interaction.as_ref().map(Retained::clone)
        } else {
            None
        }
    };
    if let Some(interaction) = interaction_to_invalidate {
        unsafe {
            if responds_to(interaction.as_ptr(), sel!(invalidate)) {
                let () = msg_send![&*interaction, invalidate];
            }
        }
    }
}