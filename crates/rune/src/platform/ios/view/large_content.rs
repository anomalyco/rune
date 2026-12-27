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

use rune_objc::foundation::{NSData, NSString};
use rune_objc::{
    AnyObject, BOOL, CGFloat, CGPoint, Class, Retained, Sel, YES, class, from_objc_bool,
    ivar_ptr_mut, lookup_class, msg_send, msg_send_super, sel,
};

use crate::platform::ios::display_link::WakeSlot;
use crate::platform::ios::host::objc::{add_method, lookup_protocol, responds_to, rune_subclass};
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

/// Reads `UILargeContentViewerInteraction.isEnabled` (iOS 13+), returning `false` when the
/// runtime does not expose the class or selector.
pub(super) fn read_large_content_viewer_enabled() -> bool {
    let Some(cls) = lookup_class(c"UILargeContentViewerInteraction") else {
        return false;
    };
    // SAFETY: `UILargeContentViewerInteraction` is a live UIKit class; checking
    // `respondsToSelector:` guards older runtimes before calling `+isEnabled`.
    unsafe {
        let has_enabled: BOOL = msg_send![cls, respondsToSelector: sel!(isEnabled)];
        if !from_objc_bool(has_enabled) {
            return false;
        }
        let enabled: BOOL = msg_send![cls, isEnabled];
        from_objc_bool(enabled)
    }
}

// ── UILargeContentViewerItem object ──────────────────────────────────────────────────────────

struct LargeContentItemState {
    node_id: u64,
    title: Option<NSString>,
    image: Option<Retained<AnyObject>>,
}

fn large_content_item_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    rune_subclass(&CLASS, c"RuneIosLargeContentItem", c"NSObject", |builder| {
        if let Some(proto) = lookup_protocol(c"UILargeContentViewerItem") {
            let _ = builder.add_protocol(proto);
        }
        // SAFETY: ivar and method encodings match `UILargeContentViewerItem` ABI.
        unsafe {
            builder.add_ivar::<*mut c_void>(ITEM_STATE_IVAR, c"^v");
            add_method!(builder, sel!(showsLargeContentViewer), c"B@:", item_shows_viewer => extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL);
            add_method!(builder, sel!(largeContentTitle), c"@@:", item_title => extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject);
            add_method!(builder, sel!(largeContentImage), c"@@:", item_image => extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject);
            add_method!(builder, sel!(scalesLargeContentImage), c"B@:", item_scales_image => extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL);
            add_method!(builder, sel!(largeContentImageInsets), c"{UIEdgeInsets=dddd}@:", item_image_insets => extern "C-unwind" fn(*mut AnyObject, Sel) -> UiEdgeInsets);
            add_method!(builder, sel!(dealloc), c"v@:", item_dealloc => extern "C-unwind" fn(*mut AnyObject, Sel));
        }
    })
}

unsafe fn item_state_ptr(obj: &AnyObject) -> *mut LargeContentItemState {
    // SAFETY: `_runeLargeContentItem` was registered as `*mut c_void` on `RuneIosLargeContentItem`.
    let Some(slot) =
        (unsafe { ivar_ptr_mut::<*mut c_void>(ptr::from_ref(obj).cast_mut(), ITEM_STATE_IVAR) })
    else {
        return ptr::null_mut();
    };
    // SAFETY: `slot` points to the initialized `*mut c_void` ivar.
    unsafe { slot.read() }.cast::<LargeContentItemState>()
}

unsafe fn set_item_state_ptr(obj: &AnyObject, value: *mut LargeContentItemState) {
    // SAFETY: `_runeLargeContentItem` was registered as `*mut c_void` on `RuneIosLargeContentItem`.
    if let Some(slot) =
        unsafe { ivar_ptr_mut::<*mut c_void>(ptr::from_ref(obj).cast_mut(), ITEM_STATE_IVAR) }
    {
        // SAFETY: `slot` points to the `*mut c_void` ivar.
        unsafe { slot.write(value.cast::<c_void>()) };
    }
}

extern "C-unwind" fn item_shows_viewer(_this: *mut AnyObject, _cmd: Sel) -> BOOL {
    YES
}

extern "C-unwind" fn item_scales_image(_this: *mut AnyObject, _cmd: Sel) -> BOOL {
    YES
}

extern "C-unwind" fn item_image_insets(_this: *mut AnyObject, _cmd: Sel) -> UiEdgeInsets {
    UiEdgeInsets::default()
}

extern "C-unwind" fn item_title(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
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
            .map_or(ptr::null_mut(), |s| s.clone().into_retained().autorelease())
    }))
    .unwrap_or(ptr::null_mut())
}

extern "C-unwind" fn item_image(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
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
                Retained::autorelease(Retained::clone(img))
            })
    }))
    .unwrap_or(ptr::null_mut())
}

extern "C-unwind" fn item_dealloc(this: *mut AnyObject, _cmd: Sel) {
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
        rune_core::eprintln_lossy!("rune: RuneIosLargeContentItem dealloc state drop panicked");
    }
    let super_caught = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `dealloc` finishes with superclass teardown.
        unsafe {
            let () = msg_send_super![this, class!(NSObject), dealloc];
        }
    }));
    if super_caught.is_err() {
        rune_core::eprintln_lossy!("rune: RuneIosLargeContentItem super dealloc panicked");
    }
}

/// Builds a template-tinted `UIImage` from `icon` rasterized at `scale` for the Large Content HUD.
unsafe fn build_ui_image(icon: &IconSource, scale: f32) -> Option<Retained<AnyObject>> {
    let (png_bytes, _px, clean_scale) = large_content::encode_icon_png(icon, scale)?;
    let ui_image_cls = lookup_class(c"UIImage")?;
    // SAFETY: `ui_image_cls` is the loaded `UIImage` class.
    let has_ctor: BOOL =
        unsafe { msg_send![ui_image_cls, respondsToSelector: sel!(imageWithData:scale:)] };
    if !from_objc_bool(has_ctor) {
        return None;
    }
    let data = NSData::with_bytes(&png_bytes);
    // SAFETY: selector verified above; `data` is a live `NSData` containing PNG bytes.
    let image_raw: *mut AnyObject = unsafe {
        msg_send![ui_image_cls, imageWithData: data.as_ptr(), scale: clean_scale as CGFloat]
    };
    // SAFETY: retains the autoreleased `UIImage *` if non-null.
    let image = unsafe { Retained::retain_raw(image_raw) }?;
    // SAFETY: `image` is a live retained `UIImage`.
    if !unsafe { responds_to(image.as_ptr(), sel!(imageWithRenderingMode:)) } {
        return Some(image);
    }
    // SAFETY: selector verified above; returns an autoreleased template `UIImage *`.
    let templated_raw: *mut AnyObject = unsafe {
        msg_send![
            &*image,
            imageWithRenderingMode: large_content::UI_IMAGE_RENDERING_MODE_ALWAYS_TEMPLATE
        ]
    };
    // SAFETY: retains the autoreleased `UIImage *` if non-null.
    unsafe { Retained::retain_raw(templated_raw) }.or(Some(image))
}

unsafe fn build_viewer_item(item: &LargeContentItem, scale: f32) -> Option<Retained<AnyObject>> {
    let cls = large_content_item_class();
    // SAFETY: `RuneIosLargeContentItem` inherits `NSObject.new`, returning a +1 instance or nil.
    let raw: *mut AnyObject = unsafe { msg_send![cls, new] };
    // SAFETY: `raw` is null or a +1 owned instance from `+new`.
    let obj = unsafe { Retained::from_retained(raw) }?;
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

fn delegate_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    rune_subclass(&CLASS, c"RuneIosLargeContentDelegate", c"NSObject", |builder| {
        if let Some(proto) = lookup_protocol(c"UILargeContentViewerInteractionDelegate") {
            let _ = builder.add_protocol(proto);
        }
        // SAFETY: ivar and method encodings match `UILargeContentViewerInteractionDelegate`.
        unsafe {
            builder.add_ivar::<*mut c_void>(DELEGATE_STATE_IVAR, c"^v");
            add_method!(builder, sel!(largeContentViewerInteraction:itemAtPoint:), c"@@:@{CGPoint=dd}", lcv_item_at_point => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, CGPoint) -> *mut AnyObject);
            add_method!(builder, sel!(largeContentViewerInteraction:didEndOnItem:atPoint:), c"v@:@@{CGPoint=dd}", lcv_did_end_on_item => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject, CGPoint));
            add_method!(builder, sel!(dealloc), c"v@:", delegate_dealloc => extern "C-unwind" fn(*mut AnyObject, Sel));
        }
    })
}

unsafe fn delegate_state_ptr(obj: &AnyObject) -> *mut DelegateState {
    // SAFETY: `_runeLargeContentState` was registered as `*mut c_void` on the delegate class.
    let Some(slot) =
        (unsafe { ivar_ptr_mut::<*mut c_void>(ptr::from_ref(obj).cast_mut(), DELEGATE_STATE_IVAR) })
    else {
        return ptr::null_mut();
    };
    // SAFETY: `slot` points to the initialized `*mut c_void` ivar.
    unsafe { slot.read() }.cast::<DelegateState>()
}

unsafe fn set_delegate_state_ptr(obj: &AnyObject, value: *mut DelegateState) {
    // SAFETY: `_runeLargeContentState` was registered as `*mut c_void` on the delegate class.
    if let Some(slot) =
        unsafe { ivar_ptr_mut::<*mut c_void>(ptr::from_ref(obj).cast_mut(), DELEGATE_STATE_IVAR) }
    {
        // SAFETY: `slot` points to the `*mut c_void` ivar.
        unsafe { slot.write(value.cast::<c_void>()) };
    }
}

fn clear_cached(state: &DelegateState) {
    if let Ok(mut slot) = state.cached.try_borrow_mut() {
        *slot = None;
    }
}

extern "C-unwind" fn lcv_item_at_point(
    this: *mut AnyObject,
    _cmd: Sel,
    _interaction: *mut AnyObject,
    point: CGPoint,
) -> *mut AnyObject {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        lcv_item_at_point_inner(this, point)
    }))
    .unwrap_or_else(|_| {
        rune_core::eprintln_lossy!("rune: RuneIosLargeContentDelegate itemAtPoint: panicked");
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
    let Some(_keep_delegate) = (unsafe { Retained::retain_raw(this) }) else {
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
        return Retained::autorelease(Retained::clone(&entry.obj));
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
    Retained::autorelease(obj)
}

extern "C-unwind" fn lcv_did_end_on_item(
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
        rune_core::eprintln_lossy!("rune: RuneIosLargeContentDelegate didEndOnItem:atPoint: panicked");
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
    let Some(_keep_delegate) = (unsafe { Retained::retain_raw(this) }) else {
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
    let is_rune_item: BOOL = unsafe { msg_send![item, isKindOfClass: ptr::from_ref(item_cls)] };
    if !from_objc_bool(is_rune_item) {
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

extern "C-unwind" fn delegate_dealloc(this: *mut AnyObject, _cmd: Sel) {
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
        rune_core::eprintln_lossy!("rune: RuneIosLargeContentDelegate dealloc state drop panicked");
    }
    let super_caught = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `dealloc` finishes with superclass teardown.
        unsafe {
            let () = msg_send_super![this, class!(NSObject), dealloc];
        }
    }));
    if super_caught.is_err() {
        rune_core::eprintln_lossy!("rune: RuneIosLargeContentDelegate super dealloc panicked");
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
        let Some(cls) = lookup_class(c"UILargeContentViewerInteraction") else {
            return Self::default();
        };
        // SAFETY: `view` is a live main-thread `RuneView`.
        let has_add = unsafe { responds_to(ptr::from_ref(view), sel!(addInteraction:)) };
        // SAFETY: `cls` is the loaded `UILargeContentViewerInteraction` class.
        let has_init: BOOL =
            unsafe { msg_send![cls, instancesRespondToSelector: sel!(initWithDelegate:)] };
        if !has_add || !from_objc_bool(has_init) {
            return Self::default();
        }
        let del_cls = delegate_class();
        // SAFETY: `RuneIosLargeContentDelegate` inherits `NSObject.new`, returning a +1 instance or nil.
        let raw_del: *mut AnyObject = unsafe { msg_send![del_cls, new] };
        // SAFETY: `raw_del` is null or a +1 owned instance from `+new`.
        let Some(delegate) = (unsafe { Retained::from_retained(raw_del) }) else {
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
                let raw: *mut AnyObject = msg_send![alloc, initWithDelegate: delegate.as_ptr()];
                Retained::from_retained(raw)
            }
        };
        let Some(interaction) = interaction else {
            return Self::default();
        };
        unsafe {
            let () = msg_send![view, addInteraction: interaction.as_ptr()];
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
            if responds_to(ptr::from_ref(view), sel!(removeInteraction:)) {
                let () = msg_send![view, removeInteraction: interaction.as_ptr()];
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