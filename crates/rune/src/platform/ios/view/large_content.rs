//! UIKit `UILargeContentViewerInteraction` (iOS 13+) host, delegate, and
//! `UILargeContentViewerItem` bridge for `RuneView`.
//!
//! All UIKit classes and protocols (`UILargeContentViewerInteraction`,
//! `UILargeContentViewerInteractionDelegate`, `UILargeContentViewerItem`, `UIImage`) are resolved
//! dynamically at runtime so older OS versions stay safe.
//!
//! [`LargeContentHost`] lives on `ViewCell` outside `cell.inner` so synchronous UIKit delegate
//! callbacks (`itemAtPoint:` / `didEndOnItem:atPoint:`) never double-borrow `ViewCell`. The
//! delegate holds only `Arc<WakeSlot>` (weak view reference), avoiding retain cycles, and is
//! detached from `RuneView` on `Event::Destroy` / `dealloc`.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::ffi::{CStr, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::{Arc, OnceLock};

use objc2::encode::{Encode, Encoding};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, AnyProtocol, Bool, Sel};
use objc2::{msg_send, sel};
use objc2_core_foundation::{CGFloat, CGPoint};
use objc2_foundation::{NSData, NSString};

use crate::platform::ios::display_link::WakeSlot;
use crate::platform::ios::host::objc::rune_subclass;
use crate::platform::ios::large_content::{self, LargeContentCacheKey};
use crate::runtime::LargeContentItem;
use crate::text::IconSource;

use super::{dispatch_large_content_activate, query_large_content_item};

const DELEGATE_STATE_IVAR: &CStr = c"_runeLargeContentState";
const ITEM_STATE_IVAR: &CStr = c"_runeLargeContentItem";

/// ABI-compatible layout for UIKit's `UIEdgeInsets`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct UiEdgeInsets {
    top: CGFloat,
    left: CGFloat,
    bottom: CGFloat,
    right: CGFloat,
}

// SAFETY: matches UIKit's `UIEdgeInsets` struct encoding (`{UIEdgeInsets=dddd}` on 64-bit,
// `{UIEdgeInsets=ffff}` on 32-bit).
unsafe impl Encode for UiEdgeInsets {
    const ENCODING: Encoding = Encoding::Struct(
        "UIEdgeInsets",
        &[CGFloat::ENCODING, CGFloat::ENCODING, CGFloat::ENCODING, CGFloat::ENCODING],
    );
}

/// Reads `UILargeContentViewerInteraction.isEnabled` (iOS 13+), returning `false` when the
/// runtime does not expose the class or selector.
pub(super) fn read_large_content_viewer_enabled() -> bool {
    let Some(cls) = AnyClass::get(c"UILargeContentViewerInteraction") else {
        return false;
    };
    // SAFETY: `UILargeContentViewerInteraction` is a live UIKit class; checking
    // `respondsToSelector:` guards older runtimes before calling `+isEnabled`.
    unsafe {
        let has_enabled: bool = msg_send![cls, respondsToSelector: sel!(isEnabled)];
        if !has_enabled {
            return false;
        }
        let enabled: Bool = msg_send![cls, isEnabled];
        enabled.as_bool()
    }
}

// ── UILargeContentViewerItem object ──────────────────────────────────────────────────────────

struct LargeContentItemState {
    node_id: u64,
    title: Option<Retained<NSString>>,
    image: Option<Retained<AnyObject>>,
}

fn large_content_item_class() -> &'static AnyClass {
    static CLASS: OnceLock<&'static AnyClass> = OnceLock::new();
    rune_subclass(&CLASS, c"RuneIosLargeContentItem", c"NSObject", |builder| {
        builder.add_ivar::<*mut c_void>(ITEM_STATE_IVAR);
        if let Some(proto) = AnyProtocol::get(c"UILargeContentViewerItem") {
            if !builder.add_protocol(proto) {
                // Protocol already conformed on this class.
            }
        }
        // SAFETY: method encodings and signatures match `UILargeContentViewerItem` ABI.
        unsafe {
            builder.add_method(
                sel!(showsLargeContentViewer),
                item_shows_viewer as extern "C" fn(*mut AnyObject, Sel) -> Bool,
            );
            builder.add_method(
                sel!(largeContentTitle),
                item_title as extern "C" fn(*mut AnyObject, Sel) -> *mut AnyObject,
            );
            builder.add_method(
                sel!(largeContentImage),
                item_image as extern "C" fn(*mut AnyObject, Sel) -> *mut AnyObject,
            );
            builder.add_method(
                sel!(scalesLargeContentImage),
                item_scales_image as extern "C" fn(*mut AnyObject, Sel) -> Bool,
            );
            builder.add_method(
                sel!(largeContentImageInsets),
                item_image_insets as extern "C" fn(*mut AnyObject, Sel) -> UiEdgeInsets,
            );
            builder.add_method(
                sel!(dealloc),
                item_dealloc as extern "C" fn(*mut AnyObject, Sel),
            );
        }
    })
}

unsafe fn item_state_ptr(obj: &AnyObject) -> *mut LargeContentItemState {
    let Some(ivar) = obj.class().instance_variable(ITEM_STATE_IVAR) else {
        return ptr::null_mut();
    };
    // SAFETY: `_runeLargeContentItem` was registered as `*mut c_void` on `RuneIosLargeContentItem`.
    let raw: *mut c_void = unsafe { ivar.load_ptr::<*mut c_void>(obj).read() };
    raw.cast::<LargeContentItemState>()
}

unsafe fn set_item_state_ptr(obj: &AnyObject, ptr: *mut LargeContentItemState) {
    if let Some(ivar) = obj.class().instance_variable(ITEM_STATE_IVAR) {
        // SAFETY: `_runeLargeContentItem` was registered as `*mut c_void` on `RuneIosLargeContentItem`.
        unsafe { ivar.load_ptr::<*mut c_void>(obj).write(ptr.cast::<c_void>()) };
    }
}

extern "C" fn item_shows_viewer(_this: *mut AnyObject, _cmd: Sel) -> Bool {
    Bool::YES
}

extern "C" fn item_scales_image(_this: *mut AnyObject, _cmd: Sel) -> Bool {
    Bool::YES
}

extern "C" fn item_image_insets(_this: *mut AnyObject, _cmd: Sel) -> UiEdgeInsets {
    UiEdgeInsets::default()
}

extern "C" fn item_title(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
    catch_unwind(AssertUnwindSafe(|| {
        if this.is_null() {
            return ptr::null_mut();
        }
        // SAFETY: UIKit calls `largeContentTitle` on a live `RuneIosLargeContentItem` on main thread.
        let ptr = unsafe { item_state_ptr(&*this) };
        if ptr.is_null() {
            return ptr::null_mut();
        }
        let state = unsafe { &*ptr };
        state
            .title
            .as_ref()
            .map_or(ptr::null_mut(), |s| {
                Retained::autorelease_return(Retained::clone(s)).cast::<AnyObject>()
            })
    }))
    .unwrap_or(ptr::null_mut())
}

extern "C" fn item_image(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
    catch_unwind(AssertUnwindSafe(|| {
        if this.is_null() {
            return ptr::null_mut();
        }
        // SAFETY: UIKit calls `largeContentImage` on a live `RuneIosLargeContentItem` on main thread.
        let ptr = unsafe { item_state_ptr(&*this) };
        if ptr.is_null() {
            return ptr::null_mut();
        }
        let state = unsafe { &*ptr };
        state
            .image
            .as_ref()
            .map_or(ptr::null_mut(), |img| {
                Retained::autorelease_return(Retained::clone(img))
            })
    }))
    .unwrap_or(ptr::null_mut())
}

extern "C" fn item_dealloc(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    let state_caught = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `dealloc` runs once before superclass teardown.
        unsafe {
            let ptr = item_state_ptr(&*this);
            if !ptr.is_null() {
                set_item_state_ptr(&*this, ptr::null_mut());
                drop(Box::from_raw(ptr));
            }
        }
    }));
    if state_caught.is_err() {
        eprintln!("rune: RuneIosLargeContentItem dealloc state drop panicked");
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
        eprintln!("rune: RuneIosLargeContentItem super dealloc panicked");
    }
}

/// Builds a template-tinted `UIImage` from `icon` rasterized at `scale` for the Large Content HUD.
unsafe fn build_ui_image(icon: &IconSource, scale: f32) -> Option<Retained<AnyObject>> {
    let (png_bytes, _px, clean_scale) = large_content::encode_icon_png(icon, scale)?;
    let ui_image_cls = AnyClass::get(c"UIImage")?;
    let has_ctor: bool =
        unsafe { msg_send![ui_image_cls, respondsToSelector: sel!(imageWithData:scale:)] };
    if !has_ctor {
        return None;
    }
    let data = NSData::with_bytes(&png_bytes);
    let image: Option<Retained<AnyObject>> = unsafe {
        msg_send![ui_image_cls, imageWithData: &*data, scale: clean_scale as CGFloat]
    };
    let image = image?;
    let has_mode: bool =
        unsafe { msg_send![&*image, respondsToSelector: sel!(imageWithRenderingMode:)] };
    if !has_mode {
        return Some(image);
    }
    let templated: Option<Retained<AnyObject>> = unsafe {
        msg_send![
            &*image,
            imageWithRenderingMode: large_content::UI_IMAGE_RENDERING_MODE_ALWAYS_TEMPLATE
        ]
    };
    templated.or(Some(image))
}

unsafe fn build_viewer_item(item: &LargeContentItem, scale: f32) -> Option<Retained<AnyObject>> {
    let cls = large_content_item_class();
    let raw: *mut AnyObject = unsafe { msg_send![cls, new] };
    let obj = unsafe { Retained::from_raw(raw) }?;
    let title = item.title().map(NSString::from_str);
    let image = item
        .icon()
        .and_then(|icon| unsafe { build_ui_image(icon, scale) });
    let state = Box::into_raw(Box::new(LargeContentItemState {
        node_id: item.node_id().0,
        title,
        image,
    }));
    // SAFETY: `obj` is a freshly allocated `RuneIosLargeContentItem`.
    unsafe { set_item_state_ptr(&obj, state) };
    Some(obj)
}

// ── UILargeContentViewerInteractionDelegate ──────────────────────────────────────────────────

struct CachedItem {
    key: LargeContentCacheKey,
    obj: Retained<AnyObject>,
}

struct DelegateState {
    slot: Arc<WakeSlot>,
    cached: RefCell<Option<CachedItem>>,
}

fn delegate_class() -> &'static AnyClass {
    static CLASS: OnceLock<&'static AnyClass> = OnceLock::new();
    rune_subclass(&CLASS, c"RuneIosLargeContentDelegate", c"NSObject", |builder| {
        builder.add_ivar::<*mut c_void>(DELEGATE_STATE_IVAR);
        if let Some(proto) = AnyProtocol::get(c"UILargeContentViewerInteractionDelegate") {
            if !builder.add_protocol(proto) {
                // Protocol already conformed on this class.
            }
        }
        // SAFETY: method encodings and signatures match `UILargeContentViewerInteractionDelegate`.
        unsafe {
            builder.add_method(
                sel!(largeContentViewerInteraction:itemAtPoint:),
                lcv_item_at_point
                    as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, CGPoint) -> *mut AnyObject,
            );
            builder.add_method(
                sel!(largeContentViewerInteraction:didEndOnItem:atPoint:),
                lcv_did_end_on_item
                    as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject, CGPoint),
            );
            builder.add_method(
                sel!(dealloc),
                delegate_dealloc as extern "C" fn(*mut AnyObject, Sel),
            );
        }
    })
}

unsafe fn delegate_state_ptr(obj: &AnyObject) -> *mut DelegateState {
    let Some(ivar) = obj.class().instance_variable(DELEGATE_STATE_IVAR) else {
        return ptr::null_mut();
    };
    // SAFETY: `_runeLargeContentState` was registered as `*mut c_void` on the delegate class.
    let raw: *mut c_void = unsafe { ivar.load_ptr::<*mut c_void>(obj).read() };
    raw.cast::<DelegateState>()
}

unsafe fn set_delegate_state_ptr(obj: &AnyObject, ptr: *mut DelegateState) {
    if let Some(ivar) = obj.class().instance_variable(DELEGATE_STATE_IVAR) {
        // SAFETY: `_runeLargeContentState` was registered as `*mut c_void` on the delegate class.
        unsafe { ivar.load_ptr::<*mut c_void>(obj).write(ptr.cast::<c_void>()) };
    }
}

fn clear_cached(state: &DelegateState) {
    if let Ok(mut slot) = state.cached.try_borrow_mut() {
        *slot = None;
    }
}

extern "C" fn lcv_item_at_point(
    this: *mut AnyObject,
    _cmd: Sel,
    _interaction: *mut AnyObject,
    point: CGPoint,
) -> *mut AnyObject {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        lcv_item_at_point_inner(this, point)
    }))
    .unwrap_or_else(|_| {
        eprintln!("rune: RuneIosLargeContentDelegate itemAtPoint: panicked");
        ptr::null_mut()
    })
}

unsafe fn lcv_item_at_point_inner(this: *mut AnyObject, point: CGPoint) -> *mut AnyObject {
    if this.is_null() {
        return ptr::null_mut();
    }
    // Retain `this` across `query_large_content_item` so a reentrant teardown cannot free
    // `DelegateState` before this callback returns.
    // SAFETY: UIKit invokes the delegate on the main thread with a live object.
    let Some(_keep_delegate) = (unsafe { Retained::retain(this) }) else {
        return ptr::null_mut();
    };
    let ptr = unsafe { delegate_state_ptr(&*this) };
    if ptr.is_null() {
        return ptr::null_mut();
    }
    let state = unsafe { &*ptr };
    if !read_large_content_viewer_enabled() {
        clear_cached(state);
        return ptr::null_mut();
    }
    let Some((x, y)) = large_content::sanitize_point(point.x as f32, point.y as f32) else {
        clear_cached(state);
        return ptr::null_mut();
    };
    let Some(view) = state.slot.upgrade() else {
        clear_cached(state);
        return ptr::null_mut();
    };
    // SAFETY: `view` is strongly retained on the main thread and `query_large_content_item`
    // guards reentrancy through `EventPump`.
    let (hit, scale) = unsafe { query_large_content_item(&view, x, y) };
    if !state.slot.is_alive() {
        clear_cached(state);
        return ptr::null_mut();
    }
    let Some(item) = large_content::resolve_viewer_item(true, hit) else {
        clear_cached(state);
        return ptr::null_mut();
    };
    let key = LargeContentCacheKey::from_item(&item, scale);
    if let Ok(cached) = state.cached.try_borrow()
        && let Some(entry) = cached.as_ref()
        && entry.key == key
    {
        return Retained::autorelease_return(Retained::clone(&entry.obj));
    }
    let Some(obj) = (unsafe { build_viewer_item(&item, scale) }) else {
        clear_cached(state);
        return ptr::null_mut();
    };
    if let Ok(mut cached) = state.cached.try_borrow_mut() {
        *cached = Some(CachedItem {
            key,
            obj: Retained::clone(&obj),
        });
    }
    Retained::autorelease_return(obj)
}

extern "C" fn lcv_did_end_on_item(
    this: *mut AnyObject,
    _cmd: Sel,
    _interaction: *mut AnyObject,
    item: *mut AnyObject,
    point: CGPoint,
) {
    let caught = catch_unwind(AssertUnwindSafe(|| unsafe {
        lcv_did_end_on_item_inner(this, item, point);
    }));
    if caught.is_err() {
        eprintln!("rune: RuneIosLargeContentDelegate didEndOnItem:atPoint: panicked");
    }
}

unsafe fn lcv_did_end_on_item_inner(
    this: *mut AnyObject,
    item: *mut AnyObject,
    point: CGPoint,
) {
    if this.is_null() {
        return;
    }
    // SAFETY: UIKit invokes the delegate on the main thread with a live object.
    let Some(_keep_delegate) = (unsafe { Retained::retain(this) }) else {
        return;
    };
    let ptr = unsafe { delegate_state_ptr(&*this) };
    if ptr.is_null() {
        return;
    }
    let state = unsafe { &*ptr };
    clear_cached(state);
    if item.is_null() {
        return;
    }
    let item_cls = large_content_item_class();
    // SAFETY: `item` is a non-null `id<UILargeContentViewerItem>` passed by UIKit on main thread.
    let is_rune_item: bool = unsafe { msg_send![item, isKindOfClass: item_cls] };
    if !is_rune_item {
        return;
    }
    let item_ptr = unsafe { item_state_ptr(&*item) };
    if item_ptr.is_null() {
        return;
    }
    let node_id = unsafe { (*item_ptr).node_id };
    let Some(view) = state.slot.upgrade() else {
        return;
    };
    // SAFETY: `view` is strongly retained on the main thread.
    unsafe {
        dispatch_large_content_activate(
            &view,
            rune_motion::NodeId(node_id),
            point.x as f32,
            point.y as f32,
        );
    }
}

extern "C" fn delegate_dealloc(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    let state_caught = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `dealloc` runs once before superclass teardown.
        unsafe {
            let ptr = delegate_state_ptr(&*this);
            if !ptr.is_null() {
                set_delegate_state_ptr(&*this, ptr::null_mut());
                drop(Box::from_raw(ptr));
            }
        }
    }));
    if state_caught.is_err() {
        eprintln!("rune: RuneIosLargeContentDelegate dealloc state drop panicked");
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
        eprintln!("rune: RuneIosLargeContentDelegate super dealloc panicked");
    }
}

// ── Host attachment & teardown ───────────────────────────────────────────────────────────────

/// Owns `RuneView`'s `UILargeContentViewerInteraction` and delegate outside `cell.inner`.
#[derive(Default)]
pub(super) struct LargeContentHost {
    interaction: Option<Retained<AnyObject>>,
    delegate: Option<Retained<AnyObject>>,
}

impl LargeContentHost {
    /// Attaches `UILargeContentViewerInteraction` (iOS 13+) to `view` when supported by the
    /// running UIKit runtime.
    ///
    /// # Safety
    /// Must be called on UIKit's main thread with a live `RuneView`.
    pub(super) unsafe fn attach(view: &AnyObject, slot: Arc<WakeSlot>) -> Self {
        let Some(cls) = AnyClass::get(c"UILargeContentViewerInteraction") else {
            return Self::default();
        };
        let has_add: bool = unsafe { msg_send![view, respondsToSelector: sel!(addInteraction:)] };
        let has_init: bool =
            unsafe { msg_send![cls, instancesRespondToSelector: sel!(initWithDelegate:)] };
        if !has_add || !has_init {
            return Self::default();
        }
        let del_cls = delegate_class();
        let raw_del: *mut AnyObject = unsafe { msg_send![del_cls, new] };
        let Some(delegate) = (unsafe { Retained::from_raw(raw_del) }) else {
            return Self::default();
        };
        let state = Box::into_raw(Box::new(DelegateState {
            slot,
            cached: RefCell::new(None),
        }));
        // SAFETY: `delegate` is a freshly allocated `RuneIosLargeContentDelegate`.
        unsafe { set_delegate_state_ptr(&delegate, state) };
        // SAFETY: `UILargeContentViewerInteraction.alloc.initWithDelegate:` returns a +1 instance.
        let interaction: Option<Retained<AnyObject>> = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            if alloc.is_null() {
                None
            } else {
                let raw: *mut AnyObject = msg_send![alloc, initWithDelegate: &*delegate];
                Retained::from_raw(raw)
            }
        };
        let Some(interaction) = interaction else {
            return Self::default();
        };
        unsafe {
            let () = msg_send![view, addInteraction: &*interaction];
        }
        Self {
            interaction: Some(interaction),
            delegate: Some(delegate),
        }
    }
}

/// Detaches `UILargeContentViewerInteraction` from `view` and drops its delegate AFTER
/// `cell.inner` has been released so UIKit callbacks cannot double-borrow `ViewCell`.
///
/// # Safety
/// Must be called on UIKit's main thread with a live `RuneView` and unborrowed `cell.inner`.
pub(super) unsafe fn teardown(host_cell: &RefCell<LargeContentHost>, view: &AnyObject) {
    let detached = {
        let Ok(mut host) = host_cell.try_borrow_mut() else {
            return;
        };
        (host.interaction.take(), host.delegate.take())
    };
    let (interaction, delegate) = detached;
    if let Some(interaction) = interaction {
        unsafe {
            let has_remove: bool =
                msg_send![view, respondsToSelector: sel!(removeInteraction:)];
            if has_remove {
                let () = msg_send![view, removeInteraction: &*interaction];
            }
        }
    }
    if let Some(ref del) = delegate {
        let ptr = unsafe { delegate_state_ptr(&**del) };
        if !ptr.is_null() {
            clear_cached(unsafe { &*ptr });
        }
    }
    drop(delegate);
}