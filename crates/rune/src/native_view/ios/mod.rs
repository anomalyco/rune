//! iOS (`UIKit`) native view hosting (`UIView`).
//!
//! Uses runtime `ClassBuilder` subclasses of `UIView` (matching `platform::ios::view::uiview`,
//! since `objc2-ui-kit` is not a dependency of `rune`). Each [`NativeView`](super::NativeView)
//! owns an outer clipping `UIView` (`RuneIosNativeViewClip`) and an inner container `UIView`
//! (`RuneIosNativeViewContainer`) exposed through `HasWindowHandle` (`UiKitWindowHandle`).

#![allow(unsafe_code)]

mod focus;

use std::cell::{Cell, RefCell};
use std::ffi::{CStr, c_void};
use std::mem;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::rc::{Rc, Weak};
use std::sync::OnceLock;

use rune_objc::foundation::NSThread;
use rune_objc::quartz_core::{kCACornerCurveCircular, kCACornerCurveContinuous};
use rune_objc::{
    AnyObject, CGFloat, CGPoint, CGRect, CGSize, Class, ClassBuilder, Imp, NO, Retained, Sel, YES,
    lookup_class, msg_send, msg_send_super, objc_bool, sel,
};
use raw_window_handle::{DisplayHandle, HandleError, RawDisplayHandle, RawWindowHandle, UiKitDisplayHandle, UiKitWindowHandle, WindowHandle};

use rune_core::fx::{FxBuildHasher, FxHashMap};

use super::cutout::{ClipMask, MaskPlan};
use super::focus::{FocusDir, FocusInbox, PlatformFocusEvent, ResponderCommand};
use super::{
    AppliedState, NativeViewDraw, NativeViewId, NativeViewInner, dedup_last_indices,
    shown_matches_draws,
};
use self::focus::{
    IosDispatch, container_presses_began, enter_ios_container, has_first_responder_descendant,
    register_container, unregister_container,
};

/// `UIViewAutoresizingFlexibleWidth (1 << 1) | UIViewAutoresizingFlexibleHeight (1 << 4)`.
const AUTORESIZE_WIDTH_HEIGHT: usize = 18;

#[link(name = "UIKit", kind = "framework")]
unsafe extern "C" {}

type HitTestFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, CGPoint, *mut AnyObject) -> *mut AnyObject;

#[inline]
fn cg_rect(r: [f64; 4]) -> CGRect {
    CGRect {
        origin: CGPoint { x: r[0] as CGFloat, y: r[1] as CGFloat },
        size: CGSize { width: r[2] as CGFloat, height: r[3] as CGFloat },
    }
}

#[inline]
fn cg_rect_eq(a: CGRect, b: CGRect) -> bool {
    a.origin.x == b.origin.x
        && a.origin.y == b.origin.y
        && a.size.width == b.size.width
        && a.size.height == b.size.height
}

fn register_uiview_subclass(
    slot: &OnceLock<Option<&'static Class>>,
    name: &'static CStr,
    configure: impl FnOnce(&mut ClassBuilder),
) -> Option<&'static Class> {
    *slot.get_or_init(|| {
        if let Some(existing) = lookup_class(name) {
            return Some(existing);
        }
        let superclass = lookup_class(c"UIView")?;
        let mut builder = ClassBuilder::new(superclass, name)?;
        configure(&mut builder);
        Some(builder.register())
    })
}

/// Pass-through `hitTest:withEvent:` so touches outside hosted subviews reach `RuneView`.
unsafe extern "C-unwind" fn passthrough_hit_test(
    this: *mut AnyObject,
    _cmd: Sel,
    point: CGPoint,
    event: *mut AnyObject,
) -> *mut AnyObject {
    if this.is_null() {
        return ptr::null_mut();
    }
    catch_unwind(AssertUnwindSafe(|| {
        let Some(superclass) = lookup_class(c"UIView") else {
            return ptr::null_mut();
        };
        // SAFETY: UIKit invokes `hitTest:withEvent:` on a live `UIView` subclass on main thread.
        let hit: *mut AnyObject =
            unsafe { msg_send_super![this, superclass, hitTest: point, withEvent: event] };
        if hit == this { ptr::null_mut() } else { hit }
    }))
    .unwrap_or(ptr::null_mut())
}

unsafe fn resize_subviews_to_bounds(container: &AnyObject) {
    // SAFETY: caller guarantees main thread and a live `UIView`.
    unsafe {
        let bounds: CGRect = msg_send![container, bounds];
        let subviews: *mut AnyObject = msg_send![container, subviews];
        let Some(subviews) = subviews.as_ref() else {
            return;
        };
        let count: usize = msg_send![subviews, count];
        for i in 0..count {
            let child: *mut AnyObject = msg_send![subviews, objectAtIndex: i];
            if let Some(child) = child.as_ref() {
                let cur: CGRect = msg_send![child, frame];
                if !cg_rect_eq(cur, bounds) {
                    let _: () = msg_send![child, setFrame: bounds];
                }
            }
        }
    }
}

unsafe extern "C-unwind" fn container_layout_subviews(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    if catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: UIKit invokes `layoutSubviews` on a live `UIView` subclass on main thread.
        unsafe {
            if let Some(superclass) = lookup_class(c"UIView") {
                let (): () = msg_send_super![this, superclass, layoutSubviews];
            }
            resize_subviews_to_bounds(&*this);
        }
    }))
    .is_err()
    {
        eprintln!("rune: iOS native view layoutSubviews panicked");
    }
}

unsafe extern "C-unwind" fn container_did_add_subview(this: *mut AnyObject, _cmd: Sel, subview: *mut AnyObject) {
    if this.is_null() {
        return;
    }
    if catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: UIKit invokes `didAddSubview:` on a live `UIView` subclass on main thread.
        unsafe {
            if let Some(superclass) = lookup_class(c"UIView") {
                let (): () = msg_send_super![this, superclass, didAddSubview: subview];
            }
            if let Some(child) = subview.as_ref() {
                let bounds: CGRect = msg_send![this, bounds];
                let (): () = msg_send![child, setAutoresizingMask: AUTORESIZE_WIDTH_HEIGHT];
                let cur: CGRect = msg_send![child, frame];
                if !cg_rect_eq(cur, bounds) {
                    let (): () = msg_send![child, setFrame: bounds];
                }
            }
        }
    }))
    .is_err()
    {
        eprintln!("rune: iOS native view didAddSubview panicked");
    }
}

fn host_class() -> Option<&'static Class> {
    static CLASS: OnceLock<Option<&'static Class>> = OnceLock::new();
    register_uiview_subclass(&CLASS, c"RuneIosNativeViewHost", |builder| {
        // SAFETY: selector signature matches `-[UIView hitTest:withEvent:]`.
        unsafe {
            let imp = mem::transmute::<HitTestFn, Imp>(passthrough_hit_test);
            let _ = builder.add_method(sel!(hitTest:withEvent:), imp, c"@@:{CGPoint=dd}@");
        }
    })
}

thread_local! {
    static IOS_CLIP_MASKS: RefCell<FxHashMap<usize, ClipMask>> =
        const { RefCell::new(FxHashMap::with_hasher(FxBuildHasher)) };
}

fn set_ios_clip_mask(clip_ptr: usize, mask: ClipMask) {
    IOS_CLIP_MASKS.with(|m| {
        let mut map = m.borrow_mut();
        if matches!(mask.plan, MaskPlan::None) {
            map.remove(&clip_ptr);
        } else {
            map.insert(clip_ptr, mask);
        }
    });
}

fn clear_ios_clip_mask(clip_ptr: usize) {
    drop(IOS_CLIP_MASKS.try_with(|m| m.borrow_mut().remove(&clip_ptr)));
}

fn point_in_ios_clip_cutout(clip_ptr: usize, x: f64, y: f64) -> bool {
    IOS_CLIP_MASKS
        .try_with(|m| m.borrow().get(&clip_ptr).is_some_and(|mask| mask.occludes_point(x, y)))
        .unwrap_or(false)
}

unsafe extern "C-unwind" fn clip_hit_test(
    this: *mut AnyObject,
    cmd: Sel,
    point: CGPoint,
    event: *mut AnyObject,
) -> *mut AnyObject {
    if this.is_null() {
        return ptr::null_mut();
    }
    let blocked = catch_unwind(AssertUnwindSafe(|| {
        point_in_ios_clip_cutout(this as usize, point.x, point.y)
    }))
    .unwrap_or(false);
    if blocked {
        return ptr::null_mut();
    }
    // SAFETY: caller forwarded a live `UIView` `hitTest:withEvent:` invocation.
    unsafe { passthrough_hit_test(this, cmd, point, event) }
}

fn clip_class() -> Option<&'static Class> {
    static CLASS: OnceLock<Option<&'static Class>> = OnceLock::new();
    register_uiview_subclass(&CLASS, c"RuneIosNativeViewClip", |builder| {
        // SAFETY: selector signature matches `-[UIView hitTest:withEvent:]`.
        unsafe {
            let imp = mem::transmute::<HitTestFn, Imp>(clip_hit_test);
            let _ = builder.add_method(sel!(hitTest:withEvent:), imp, c"@@:{CGPoint=dd}@");
        }
    })
}

fn container_class() -> Option<&'static Class> {
    static CLASS: OnceLock<Option<&'static Class>> = OnceLock::new();
    type LayoutFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel);
    type DidAddFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject);
    type PressesFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject);
    register_uiview_subclass(&CLASS, c"RuneIosNativeViewContainer", |builder| {
        // SAFETY: selector signatures match `UIView`'s Objective-C ABI contracts.
        unsafe {
            let _ = builder.add_method(sel!(hitTest:withEvent:), mem::transmute::<HitTestFn, Imp>(passthrough_hit_test), c"@@:{CGPoint=dd}@");
            let _ = builder.add_method(sel!(layoutSubviews), mem::transmute::<LayoutFn, Imp>(container_layout_subviews), c"v@:");
            let _ = builder.add_method(sel!(didAddSubview:), mem::transmute::<DidAddFn, Imp>(container_did_add_subview), c"v@:@");
            let _ = builder.add_method(sel!(pressesBegan:withEvent:), mem::transmute::<PressesFn, Imp>(container_presses_began), c"v@:@@");
        }
    })
}

pub(crate) struct Backend {
    alive: Cell<bool>,
    clip: Option<Retained<AnyObject>>,
    container: Option<Retained<AnyObject>>,
    inbox: Rc<RefCell<Option<Weak<FocusInbox>>>>,
}

impl Backend {
    pub(crate) fn new(id: NativeViewId) -> Self {
        let inbox = Rc::new(RefCell::new(None));
        if !NSThread::is_main_thread() {
            return Self { alive: Cell::new(false), clip: None, container: None, inbox };
        }
        let (Some(clip_cls), Some(cont_cls)) = (clip_class(), container_class()) else {
            return Self { alive: Cell::new(false), clip: None, container: None, inbox };
        };
        let zero = cg_rect([0.0; 4]);
        // SAFETY: main-thread `UIView` allocation and initialization (`+1` owned `Retained`).
        let pair = unsafe {
            let clip_alloc: *mut AnyObject = msg_send![clip_cls, alloc];
            let clip_raw: *mut AnyObject = msg_send![clip_alloc, initWithFrame: zero];
            let cont_alloc: *mut AnyObject = msg_send![cont_cls, alloc];
            let cont_raw: *mut AnyObject = msg_send![cont_alloc, initWithFrame: zero];
            let (Some(clip), Some(container)) =
                (Retained::from_retained(clip_raw), Retained::from_retained(cont_raw))
            else {
                return Self { alive: Cell::new(false), clip: None, container: None, inbox };
            };
            let (): () = msg_send![&clip, setClipsToBounds: YES];
            let (): () = msg_send![&clip, setHidden: YES];
            let (): () = msg_send![&clip, setOpaque: NO];
            let (): () = msg_send![&container, setOpaque: NO];
            let (): () = msg_send![&clip, addSubview: container.as_ptr()];
            (clip, container)
        };
        register_container(pair.1.as_ptr() as usize, id, Rc::clone(&inbox));
        Self { alive: Cell::new(true), clip: Some(pair.0), container: Some(pair.1), inbox }
    }

    fn set_inbox(&self, inbox: Weak<FocusInbox>) {
        *self.inbox.borrow_mut() = Some(inbox);
    }

    pub(super) fn clip_clone(&self) -> Option<Retained<AnyObject>> {
        self.clip.clone()
    }

    pub(super) fn enter(&self, dir: FocusDir) -> bool {
        if !self.is_backed() || !self.in_window() {
            return false;
        }
        let (Some(clip), Some(container)) = (self.clip.as_ref(), self.container.as_ref()) else {
            return false;
        };
        // SAFETY: main-thread UIKit `becomeFirstResponder` on live retained views.
        unsafe { enter_ios_container(clip, container, dir) }
    }

    fn holds_first_responder(&self) -> bool {
        self.clip.as_ref().is_some_and(|c| {
            // SAFETY: main-thread `isFirstResponder` DFS on live retained `clip`.
            unsafe { has_first_responder_descendant(c) }
        })
    }

    #[inline]
    pub(crate) fn is_backed(&self) -> bool {
        NSThread::is_main_thread() && self.alive.get() && self.container.is_some()
    }

    pub(crate) fn in_window(&self) -> bool {
        if !self.is_backed() {
            return false;
        }
        let Some(container) = self.container.as_ref() else {
            return false;
        };
        // SAFETY: main-thread `-[UIView window]` query on a live retained container.
        let win: *mut AnyObject = unsafe { msg_send![&**container, window] };
        !win.is_null()
    }

    pub(crate) fn has_subviews(&self) -> bool {
        if !self.is_backed() {
            return false;
        }
        let Some(container) = self.container.as_ref() else {
            return false;
        };
        // SAFETY: main-thread `-[UIView subviews]` count query on a live retained container.
        unsafe {
            let subviews: *mut AnyObject = msg_send![&**container, subviews];
            let Some(subviews) = subviews.as_ref() else {
                return false;
            };
            let count: usize = msg_send![subviews, count];
            count > 0
        }
    }

    #[inline]
    pub(crate) fn supports_tab_focus(&self) -> bool {
        true
    }

    pub(crate) fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        if !self.is_backed() {
            return Err(HandleError::Unavailable);
        }
        let Some(container) = self.container.as_ref() else {
            return Err(HandleError::Unavailable);
        };
        let ptr = container.as_non_null().cast::<c_void>();
        let raw = RawWindowHandle::UiKit(UiKitWindowHandle::new(ptr));
        // SAFETY: `self` owns a live retained `UIView` on UIKit's main thread; `WindowHandle`
        // borrows `&self`, and `alive` is cleared before teardown.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }

    pub(crate) fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        if !self.is_backed() {
            return Err(HandleError::Unavailable);
        }
        let raw = RawDisplayHandle::UiKit(UiKitDisplayHandle::new());
        // SAFETY: `UiKitDisplayHandle` carries no raw pointer and `is_backed()` verified main
        // thread liveness; `DisplayHandle` borrows `&self`.
        Ok(unsafe { DisplayHandle::borrow_raw(raw) })
    }

    fn is_in_host(&self, host: &AnyObject) -> bool {
        let Some(clip) = self.clip.as_ref() else {
            return false;
        };
        // SAFETY: main-thread `-[UIView superview]` pointer identity check.
        let sup: *mut AnyObject = unsafe { msg_send![&**clip, superview] };
        sup == (host as *const AnyObject).cast_mut()
    }

    fn apply_state(&self, prev: Option<&AppliedState>, next: &AppliedState) {
        let (Some(clip), Some(container)) = (self.clip.as_ref(), self.container.as_ref()) else {
            return;
        };
        let cutouts_changed = prev.is_none_or(|p| p.cutouts != next.cutouts);
        let mask_changed = cutouts_changed
            || (!next.cutouts.is_empty()
                && prev.is_none_or(|p| {
                    p.clip_frame[2] != next.clip_frame[2]
                        || p.clip_frame[3] != next.clip_frame[3]
                }));
        let next_mask = mask_changed.then(|| {
            ClipMask::new(next.clip_frame[2], next.clip_frame[3], next.cutouts.clone())
        });
        // SAFETY: main-thread `UIView` and `CALayer` setters on our live owned views.
        unsafe {
            if prev.is_none() {
                let (): () = msg_send![clip, setHidden: NO];
            }
            if prev.is_none_or(|p| p.hit_enabled != next.hit_enabled) {
                let (): () = msg_send![clip, setUserInteractionEnabled: objc_bool(next.hit_enabled)];
                let (): () = msg_send![clip, setAccessibilityElementsHidden: objc_bool(!next.hit_enabled)];
            }
            if prev.is_none_or(|p| p.ignores_invert_colors != next.ignores_invert_colors) {
                let ignores = objc_bool(next.ignores_invert_colors);
                let (): () = msg_send![clip, setAccessibilityIgnoresInvertColors: ignores];
                let (): () = msg_send![container, setAccessibilityIgnoresInvertColors: ignores];
            }
            if prev.is_none_or(|p| p.alpha != next.alpha) {
                let alpha = next.alpha as CGFloat;
                let (): () = msg_send![clip, setAlpha: alpha];
            }
            if prev.is_none_or(|p| p.clip_frame != next.clip_frame) {
                let (): () = msg_send![clip, setFrame: cg_rect(next.clip_frame)];
            }
            if let Some(mask) = next_mask.as_ref() {
                let clip_layer: *mut AnyObject = msg_send![clip, layer];
                if let Some(layer) = clip_layer.as_ref() {
                    super::apple_mask::apply_clip_mask(layer, next.clip_frame[2], next.clip_frame[3], mask);
                }
            }
            if prev.is_none_or(|p| p.inner_frame != next.inner_frame) {
                let (): () = msg_send![container, setFrame: cg_rect(next.inner_frame)];
                resize_subviews_to_bounds(container);
            }
            if prev.is_none_or(|p| p.radius != next.radius || p.continuous != next.continuous) {
                let layer: *mut AnyObject = msg_send![container, layer];
                if let Some(layer) = layer.as_ref() {
                    let (): () = msg_send![layer, setCornerRadius: next.radius as CGFloat];
                    let curve: *const AnyObject = if next.continuous { kCACornerCurveContinuous } else { kCACornerCurveCircular };
                    let (): () = msg_send![layer, setCornerCurve: curve];
                    let (): () = msg_send![layer, setMasksToBounds: objc_bool(next.radius > 0.0)];
                }
            }
        }
        if let Some(mask) = next_mask {
            set_ios_clip_mask(clip.as_ptr() as usize, mask);
        }
    }

    fn hide_if_in_host(&self, host: &AnyObject) -> bool {
        if let Some(clip) = self.clip.as_ref()
            && self.is_in_host(host)
        {
            let had = self.holds_first_responder();
            // SAFETY: main-thread hide of our live wrapper still inside `host`.
            unsafe {
                let (): () = msg_send![clip, setHidden: YES];
            }
            return had;
        }
        false
    }

    fn detach_if_in_host(&self, host: &AnyObject) {
        if let Some(clip) = self.clip.as_ref()
            && self.is_in_host(host)
        {
            // SAFETY: main-thread removal of our live wrapper from `host`.
            unsafe {
                let _: () = msg_send![&**clip, removeFromSuperview];
            }
        }
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        self.alive.set(false);
        *self.inbox.borrow_mut() = None;
        if let Some(clip) = self.clip.as_ref() {
            clear_ios_clip_mask(clip.as_ptr() as usize);
        }
        if let Some(container) = self.container.as_ref() {
            unregister_container(container.as_ptr() as usize);
        }
        if NSThread::is_main_thread()
            && let Some(clip) = self.clip.as_ref()
        {
            // SAFETY: main-thread teardown detaches `clip` and its child `container`.
            unsafe {
                let _: () = msg_send![&**clip, removeFromSuperview];
            }
        }
        self.container = None;
        self.clip = None;
    }
}

struct Tracked {
    id: NativeViewId,
    weak: Weak<NativeViewInner>,
    applied: Option<AppliedState>,
}

/// Per-`RuneView` iOS coordinator for hosted [`El::native_view`](crate::El::native_view) views.
pub(crate) struct NativeViews {
    host: Option<Retained<AnyObject>>,
    tracked: Vec<Tracked>,
    shown: Vec<AppliedState>,
    inbox: Rc<FocusInbox>,
    dispatch: Rc<IosDispatch>,
}

impl Default for NativeViews {
    fn default() -> Self {
        let inbox = Rc::new(FocusInbox::default());
        let dispatch = IosDispatch::new(Rc::clone(&inbox));
        Self { host: None, tracked: Vec::new(), shown: Vec::new(), inbox, dispatch }
    }
}

impl NativeViews {
    /// Installs the wake callback invoked when a hosted view reports a focus event.
    pub(crate) fn set_wake(&self, wake: Rc<dyn Fn()>) {
        self.inbox.set_wake(Some(wake));
    }

    /// Queues a deferred UIKit first-responder transition onto the main dispatch queue so
    /// synchronous `becomeFirstResponder` callbacks never double-borrow `ViewCell`.
    // TODO(rune-objc): take `&AnyObject` once `platform::ios::view` migrates.
    pub(crate) fn schedule_focus(&self, parent: &objc2::runtime::AnyObject, cmd: ResponderCommand) {
        // SAFETY: both `AnyObject` types are align-1 ZST wrappers around `struct objc_object`.
        let parent = unsafe { &*ptr::from_ref(parent).cast::<AnyObject>() };
        self.schedule_focus_inner(parent, cmd);
    }

    fn schedule_focus_inner(&self, parent: &AnyObject, cmd: ResponderCommand) {
        // SAFETY: retains live `RuneView` on the main thread.
        *self.dispatch.parent.borrow_mut() =
            unsafe { Retained::retain_raw(ptr::from_ref(parent).cast_mut()) };
        self.dispatch.schedule(cmd);
    }

    /// Drains all inbound focus events emitted by hosted iOS views.
    pub(crate) fn take_focus_events(&self) -> Vec<PlatformFocusEvent> {
        self.inbox.take_all()
    }

    /// Synchronizes hosted `UIView` containers inside `parent` (`RuneView`) using an
    /// action-disabled `CATransaction` so frames track layout without implicit UIKit animation.
    // TODO(rune-objc): take `&AnyObject` once `platform::ios::view` migrates.
    pub(crate) fn sync(&mut self, parent: &objc2::runtime::AnyObject, draws: &[NativeViewDraw], scale: f32) {
        // SAFETY: both `AnyObject` types are align-1 ZST wrappers around `struct objc_object`.
        let parent = unsafe { &*ptr::from_ref(parent).cast::<AnyObject>() };
        self.sync_inner(parent, draws, scale);
    }

    fn sync_inner(&mut self, parent: &AnyObject, draws: &[NativeViewDraw], scale: f32) {
        self.tracked.retain(|t| t.weak.strong_count() > 0);
        if draws.is_empty() && self.shown.is_empty() {
            return;
        }
        let reparent = self.host.as_deref().is_some_and(|host| {
            draws.iter().any(|d| {
                d.upgrade_inner().is_some_and(|inner| {
                    inner.backend.is_backed() && !inner.backend.is_in_host(host)
                })
            })
        });
        if self.host.is_some() && shown_matches_draws(&self.shown, draws, scale) && !reparent {
            return;
        }
        let mut tx = Transaction::begin();
        if draws.is_empty() {
            let mut reclaim = false;
            if let Some(host) = self.host.as_deref() {
                for entry in &mut self.tracked {
                    if entry.applied.take().is_some()
                        && let Some(inner) = entry.weak.upgrade()
                        && inner.backend.hide_if_in_host(host)
                    {
                        reclaim = true;
                    }
                }
            }
            *self.dispatch.slots.borrow_mut() =
                self.tracked.iter().map(|t| (t.id, t.weak.clone())).collect();
            if reclaim && !self.dispatch.has_pending_enter() {
                self.schedule_focus_inner(parent, ResponderCommand::Reclaim { view: None });
            }
            self.shown.clear();
            tx.commit();
            return;
        }
        let Some(host) = self.ensure_host(parent) else {
            tx.commit();
            return;
        };
        let winners = dedup_last_indices(draws);
        let mut next_shown = Vec::with_capacity(winners.len());
        let mut visible_clips: Vec<*mut AnyObject> = Vec::with_capacity(winners.len());
        let mut seen_ids: Vec<NativeViewId> = Vec::with_capacity(winners.len());

        for idx in winners {
            let draw = &draws[idx];
            let Some(inner) = draw.upgrade_inner() else {
                continue;
            };
            let Some(clip) = inner.backend.clip.as_ref() else {
                continue;
            };
            let state = AppliedState::from_draw(draw, scale);
            let was_in_host = inner.backend.is_in_host(&host);
            if !was_in_host {
                // SAFETY: attaches `clip` to `host` on UIKit's main thread.
                unsafe {
                    let (): () = msg_send![&host, addSubview: clip.as_ptr()];
                }
            }
            let prev = if let Some(entry) = self.tracked.iter_mut().find(|t| t.id == draw.view_id) {
                if was_in_host {
                    entry.applied.replace(state.clone())
                } else {
                    entry.applied = Some(state.clone());
                    None
                }
            } else {
                self.tracked.push(Tracked {
                    id: draw.view_id,
                    weak: draw.weak.clone(),
                    applied: Some(state.clone()),
                });
                None
            };
            let went_inert = prev.as_ref().is_some_and(|p| p.hit_enabled)
                && !state.hit_enabled
                && inner.backend.holds_first_responder();
            let weak_inbox = Rc::downgrade(&self.inbox);
            *inner.inbox.borrow_mut() = Some(weak_inbox.clone());
            inner.backend.set_inbox(weak_inbox);
            inner.backend.apply_state(prev.as_ref(), &state);
            if went_inert && !self.dispatch.has_pending_enter() {
                self.schedule_focus_inner(parent, ResponderCommand::Reclaim { view: Some(draw.view_id) });
            }
            visible_clips.push(clip.as_ptr());
            seen_ids.push(draw.view_id);
            next_shown.push(state);
        }

        let mut reclaim = false;
        for entry in &mut self.tracked {
            if !seen_ids.contains(&entry.id)
                && entry.applied.take().is_some()
                && let Some(inner) = entry.weak.upgrade()
                && inner.backend.hide_if_in_host(&host)
            {
                reclaim = true;
            }
        }
        *self.dispatch.slots.borrow_mut() =
            self.tracked.iter().map(|t| (t.id, t.weak.clone())).collect();
        *self.dispatch.host.borrow_mut() = Some(Retained::clone(&host));
        // SAFETY: retains live `RuneView` on the main thread.
        *self.dispatch.parent.borrow_mut() =
            unsafe { Retained::retain_raw(ptr::from_ref(parent).cast_mut()) };
        if reclaim && !self.dispatch.has_pending_enter() {
            self.schedule_focus_inner(parent, ResponderCommand::Reclaim { view: None });
        }

        if visible_clips.len() > 1 && !subview_order_matches(&host, &visible_clips) {
            for clip_ptr in visible_clips {
                // SAFETY: `clip_ptr` is a live `UIView` subview of `host`.
                unsafe {
                    let _: () = msg_send![&*host, bringSubviewToFront: clip_ptr];
                }
            }
        }

        self.shown = next_shown;
        tx.commit();
    }

    /// Detaches all hosted wrappers from `RuneView` on surface detach / view teardown without
    /// destroying live [`NativeView`](super::NativeView) slots.
    pub(crate) fn detach_all(&mut self) {
        if let Some(host) = self.host.take() {
            for entry in self.tracked.drain(..) {
                if let Some(inner) = entry.weak.upgrade() {
                    inner.backend.detach_if_in_host(&host);
                }
            }
            if NSThread::is_main_thread() {
                // SAFETY: main-thread removal of the host `UIView`.
                unsafe {
                    let (): () = msg_send![&host, removeFromSuperview];
                }
            }
        } else {
            self.tracked.clear();
        }
        self.dispatch.clear();
        self.shown.clear();
    }

    fn ensure_host(&mut self, parent: &AnyObject) -> Option<Retained<AnyObject>> {
        if self.host.is_none() {
            let cls = host_class()?;
            // SAFETY: main-thread `UIView` allocation and insertion into `parent`.
            unsafe {
                let bounds: CGRect = msg_send![parent, bounds];
                let alloc: *mut AnyObject = msg_send![cls, alloc];
                let raw: *mut AnyObject = msg_send![alloc, initWithFrame: bounds];
                let host = Retained::from_retained(raw)?;
                let (): () = msg_send![&host, setAutoresizingMask: AUTORESIZE_WIDTH_HEIGHT];
                let (): () = msg_send![&host, setOpaque: NO];
                let (): () = msg_send![parent, addSubview: host.as_ptr()];
                self.host = Some(host);
            }
        }
        self.host.clone()
    }
}

fn subview_order_matches(host: &AnyObject, wanted: &[*mut AnyObject]) -> bool {
    // SAFETY: main-thread read of `-[UIView subviews]`.
    unsafe {
        let subviews: *mut AnyObject = msg_send![host, subviews];
        let Some(subviews) = subviews.as_ref() else {
            return false;
        };
        let count: usize = msg_send![subviews, count];
        let mut cursor = 0usize;
        for i in 0..count {
            if cursor == wanted.len() {
                return true;
            }
            let child: *mut AnyObject = msg_send![subviews, objectAtIndex: i];
            if child == wanted[cursor] {
                cursor += 1;
            }
        }
        cursor == wanted.len()
    }
}

impl Drop for NativeViews {
    fn drop(&mut self) {
        self.detach_all();
    }
}

struct Transaction(Option<&'static Class>);

impl Transaction {
    fn begin() -> Self {
        let class = lookup_class(c"CATransaction");
        if let Some(t) = class {
            // SAFETY: main-thread `CATransaction` class methods, balanced by `commit` / `Drop`.
            unsafe {
                let (): () = msg_send![t, begin];
                let (): () = msg_send![t, setDisableActions: YES];
            }
        }
        Self(class)
    }

    fn commit(&mut self) {
        if let Some(t) = self.0.take() {
            // SAFETY: closes the `CATransaction` opened by `begin`.
            unsafe {
                let _: () = msg_send![t, commit];
            }
        }
    }
}

impl Drop for Transaction {
    fn drop(&mut self) {
        self.commit();
    }
}