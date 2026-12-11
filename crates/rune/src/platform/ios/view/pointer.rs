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

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, AnyProtocol, NSObject, Sel};
use objc2::{AnyThread, DefinedClass, define_class, msg_send, sel};
use objc2_core_foundation::{CGFloat, CGPoint, CGRect, CGSize};
use objc2_foundation::NSString;

use crate::platform::ios::display_link::WakeSlot;
use crate::platform::ios::host::objc::rune_subclass;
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

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "RuneIosHoverTarget"]
    #[ivars = HoverTargetIvars]
    struct HoverTarget;

    impl HoverTarget {
        #[unsafe(method(handleHover:))]
        fn handle_hover(&self, recognizer: *mut AnyObject) {
            let caught = catch_unwind(AssertUnwindSafe(|| {
                self.handle_hover_inner(recognizer);
            }));
            if caught.is_err() {
                eprintln!("rune: RuneIosHoverTarget handleHover: panicked");
            }
        }
    }
);

impl HoverTarget {
    fn new(slot: Arc<WakeSlot>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(HoverTargetIvars { slot });
        // SAFETY: `NSObject`'s `init` initializes a freshly allocated instance.
        unsafe { msg_send![super(this), init] }
    }

    fn handle_hover_inner(&self, recognizer: *mut AnyObject) {
        if recognizer.is_null() {
            return;
        }
        let Some(view) = self.ivars().slot.upgrade() else {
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
                let view_ptr = Retained::as_ptr(&view).cast_mut();
                // SAFETY: `recognizer` and `view_ptr` are live main-thread UIKit objects.
                let point: CGPoint =
                    unsafe { msg_send![recognizer, locationInView: view_ptr] };
                let has_z: bool =
                    unsafe { msg_send![recognizer, respondsToSelector: sel!(zOffset)] };
                let z_offset = has_z.then(|| {
                    let z: CGFloat = unsafe { msg_send![recognizer, zOffset] };
                    z
                });
                let has_alt: bool =
                    unsafe { msg_send![recognizer, respondsToSelector: sel!(altitudeAngle)] };
                let altitude_rad = has_alt.then(|| {
                    let a: CGFloat = unsafe { msg_send![recognizer, altitudeAngle] };
                    a
                });
                let has_az: bool = unsafe {
                    msg_send![recognizer, respondsToSelector: sel!(azimuthAngleInView:)]
                };
                let azimuth_rad = has_az.then(|| {
                    let az: CGFloat =
                        unsafe { msg_send![recognizer, azimuthAngleInView: view_ptr] };
                    az
                });
                let has_roll: bool =
                    unsafe { msg_send![recognizer, respondsToSelector: sel!(rollAngle)] };
                let roll_rad = has_roll.then(|| {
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

fn pointer_delegate_class() -> &'static AnyClass {
    static CLASS: OnceLock<&'static AnyClass> = OnceLock::new();
    rune_subclass(&CLASS, c"RuneIosPointerDelegate", c"NSObject", |builder| {
        builder.add_ivar::<*mut c_void>(DELEGATE_STATE_IVAR);
        if let Some(proto) = AnyProtocol::get(c"UIPointerInteractionDelegate") {
            if !builder.add_protocol(proto) {
                // Protocol already conformed on this class.
            }
        }
        // SAFETY: method encodings and signatures match `UIPointerInteractionDelegate` ABI.
        unsafe {
            builder.add_method(
                sel!(pointerInteraction:regionForRequest:defaultRegion:),
                pi_region_for_request
                    as extern "C" fn(
                        *mut AnyObject,
                        Sel,
                        *mut AnyObject,
                        *mut AnyObject,
                        *mut AnyObject,
                    ) -> *mut AnyObject,
            );
            builder.add_method(
                sel!(pointerInteraction:styleForRegion:),
                pi_style_for_region
                    as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> *mut AnyObject,
            );
            builder.add_method(sel!(dealloc), pi_dealloc as extern "C" fn(*mut AnyObject, Sel));
        }
    })
}

unsafe fn state_ptr(obj: &AnyObject) -> *mut PointerDelegateState {
    let Some(ivar) = obj.class().instance_variable(DELEGATE_STATE_IVAR) else {
        return ptr::null_mut();
    };
    // SAFETY: `_runePointerState` was registered as `*mut c_void` on `RuneIosPointerDelegate`.
    let raw: *mut c_void = unsafe { ivar.load_ptr::<*mut c_void>(obj).read() };
    raw.cast::<PointerDelegateState>()
}

unsafe fn set_state_ptr(obj: &AnyObject, ptr: *mut PointerDelegateState) {
    if let Some(ivar) = obj.class().instance_variable(DELEGATE_STATE_IVAR) {
        // SAFETY: `_runePointerState` was registered as `*mut c_void` on `RuneIosPointerDelegate`.
        unsafe { ivar.load_ptr::<*mut c_void>(obj).write(ptr.cast::<c_void>()) };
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

extern "C" fn pi_region_for_request(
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
        eprintln!("rune: RuneIosPointerDelegate regionForRequest: panicked");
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
    let Some(_keep_delegate) = (unsafe { Retained::retain(this) }) else {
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
    let has_loc: bool = unsafe { msg_send![request, respondsToSelector: sel!(location)] };
    if !has_loc {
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
    let Some(region_cls) = AnyClass::get(c"UIPointerRegion") else {
        return ptr::null_mut();
    };
    let has_ctor: bool =
        unsafe { msg_send![region_cls, respondsToSelector: sel!(regionWithRect:identifier:)] };
    if !has_ctor {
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
        msg_send![
            region_cls,
            regionWithRect: to_cg_rect(rect),
            identifier: &*ident
        ]
    };
    region.map_or(ptr::null_mut(), Retained::autorelease_return)
}

extern "C" fn pi_style_for_region(
    this: *mut AnyObject,
    _cmd: Sel,
    _interaction: *mut AnyObject,
    region: *mut AnyObject,
) -> *mut AnyObject {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        pi_style_for_region_inner(this, region)
    }))
    .unwrap_or_else(|_| {
        eprintln!("rune: RuneIosPointerDelegate styleForRegion: panicked");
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
    let has_ident: bool = unsafe { msg_send![region, respondsToSelector: sel!(identifier)] };
    if !has_ident {
        return ptr::null_mut();
    }
    let ident: *mut AnyObject = unsafe { msg_send![region, identifier] };
    // SAFETY: `region` is live for the duration of this callback; `identifier` is nil or a live
    // `id<NSObject>` retained by `region`.
    let Some(ident_str) = (unsafe { ident.as_ref() })
        .and_then(|obj| obj.downcast_ref::<NSString>())
        .map(ToString::to_string)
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
    style.map_or(ptr::null_mut(), Retained::autorelease_return)
}

extern "C" fn pi_dealloc(this: *mut AnyObject, _cmd: Sel) {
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
        eprintln!("rune: RuneIosPointerDelegate dealloc state drop panicked");
    }
    let super_caught = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `dealloc` finishes with superclass teardown.
        unsafe {
            if let Some(superclass) = AnyClass::get(c"NSObject") {
                let () = msg_send![super(&*this, superclass), dealloc];
            }
        }
    }));
    if super_caught.is_err() {
        eprintln!("rune: RuneIosPointerDelegate super dealloc panicked");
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
    let style_cls = AnyClass::get(c"UIPointerStyle")?;
    match hover::pointer_style_for_target(target, location) {
        PointerStyleKind::SystemDefault => None,
        PointerStyleKind::Hidden => {
            let has_hidden: bool =
                unsafe { msg_send![style_cls, respondsToSelector: sel!(hiddenPointerStyle)] };
            if !has_hidden {
                return None;
            }
            unsafe { msg_send![style_cls, hiddenPointerStyle] }
        }
        PointerStyleKind::Beam { preferred_length } => {
            let shape_cls = AnyClass::get(c"UIPointerShape")?;
            let has_beam: bool = unsafe {
                msg_send![
                    shape_cls,
                    respondsToSelector: sel!(beamWithPreferredLength:axis:)
                ]
            };
            let has_style: bool = unsafe {
                msg_send![
                    style_cls,
                    respondsToSelector: sel!(styleWithShape:constrainedAxes:)
                ]
            };
            if !has_beam || !has_style {
                return None;
            }
            let shape: Option<Retained<AnyObject>> = unsafe {
                msg_send![
                    shape_cls,
                    beamWithPreferredLength: preferred_length as CGFloat,
                    axis: UI_AXIS_VERTICAL
                ]
            };
            let shape = shape?;
            unsafe {
                msg_send![
                    style_cls,
                    styleWithShape: &*shape,
                    constrainedAxes: UI_AXIS_NEITHER
                ]
            }
        }
        PointerStyleKind::RoundedRect {
            rect,
            corner_radius,
        } => {
            let shape_cls = AnyClass::get(c"UIPointerShape")?;
            let has_rounded: bool = unsafe {
                msg_send![
                    shape_cls,
                    respondsToSelector: sel!(shapeWithRoundedRect:cornerRadius:)
                ]
            };
            let has_style: bool = unsafe {
                msg_send![
                    style_cls,
                    respondsToSelector: sel!(styleWithShape:constrainedAxes:)
                ]
            };
            if !has_rounded || !has_style {
                return None;
            }
            let shape: Option<Retained<AnyObject>> = unsafe {
                msg_send![
                    shape_cls,
                    shapeWithRoundedRect: to_cg_rect(rect),
                    cornerRadius: corner_radius as CGFloat
                ]
            };
            let shape = shape?;
            unsafe {
                msg_send![
                    style_cls,
                    styleWithShape: &*shape,
                    constrainedAxes: UI_AXIS_NEITHER
                ]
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
    hover_target: Option<Retained<HoverTarget>>,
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
) -> (Option<Retained<AnyObject>>, Option<Retained<HoverTarget>>) {
    let Some(cls) = AnyClass::get(c"UIHoverGestureRecognizer") else {
        return (None, None);
    };
    let has_add: bool =
        unsafe { msg_send![view, respondsToSelector: sel!(addGestureRecognizer:)] };
    if !has_add {
        return (None, None);
    }
    let target = HoverTarget::new(slot);
    // SAFETY: `UIHoverGestureRecognizer.alloc.initWithTarget:action:` returns a +1 instance.
    let recognizer: Option<Retained<AnyObject>> = unsafe {
        let alloc: *mut AnyObject = msg_send![cls, alloc];
        let raw: *mut AnyObject =
            msg_send![alloc, initWithTarget: &*target, action: sel!(handleHover:)];
        Retained::from_raw(raw)
    };
    let Some(recognizer) = recognizer else {
        return (None, None);
    };
    unsafe {
        let has_cancels: bool =
            msg_send![&*recognizer, respondsToSelector: sel!(setCancelsTouchesInView:)];
        if has_cancels {
            let () = msg_send![&*recognizer, setCancelsTouchesInView: false];
        }
        let () = msg_send![view, addGestureRecognizer: &*recognizer];
    }
    (Some(recognizer), Some(target))
}

unsafe fn attach_pointer_interaction(
    view: &AnyObject,
    slot: Arc<WakeSlot>,
) -> (Option<Retained<AnyObject>>, Option<Retained<AnyObject>>) {
    let Some(cls) = AnyClass::get(c"UIPointerInteraction") else {
        return (None, None);
    };
    let has_add: bool = unsafe { msg_send![view, respondsToSelector: sel!(addInteraction:)] };
    if !has_add {
        return (None, None);
    }
    let del_cls = pointer_delegate_class();
    let raw_del: *mut AnyObject = unsafe { msg_send![del_cls, new] };
    let Some(delegate) = (unsafe { Retained::from_raw(raw_del) }) else {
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
        let raw: *mut AnyObject = msg_send![alloc, initWithDelegate: &*delegate];
        Retained::from_raw(raw)
    };
    let Some(interaction) = interaction else {
        return (None, None);
    };
    unsafe {
        let () = msg_send![view, addInteraction: &*interaction];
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
                if let Some(ref target) = hover_target {
                    let has_remove_target: bool = msg_send![
                        &*recognizer,
                        respondsToSelector: sel!(removeTarget:action:)
                    ];
                    if has_remove_target {
                        let () = msg_send![
                            &*recognizer,
                            removeTarget: &**target,
                            action: sel!(handleHover:)
                        ];
                    }
                }
                let has_remove: bool =
                    msg_send![view, respondsToSelector: sel!(removeGestureRecognizer:)];
                if has_remove {
                    let () = msg_send![view, removeGestureRecognizer: &*recognizer];
                }
            }
        }
        drop(hover_target);
        if let Some(interaction) = pointer_interaction {
            unsafe {
                let has_remove: bool =
                    msg_send![view, respondsToSelector: sel!(removeInteraction:)];
                if has_remove {
                    let () = msg_send![view, removeInteraction: &*interaction];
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
            let has_invalidate: bool =
                msg_send![&*interaction, respondsToSelector: sel!(invalidate)];
            if has_invalidate {
                let () = msg_send![&*interaction, invalidate];
            }
        }
    }
}