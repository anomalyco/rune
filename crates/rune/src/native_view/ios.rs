//! iOS (`UIKit`) native view hosting (`UIView`).
//!
//! Uses runtime `ClassBuilder` subclasses of `UIView` (matching `platform::ios::view::uiview`,
//! since `objc2-ui-kit` is not a dependency of `rune`). Each [`NativeView`](super::NativeView)
//! owns an outer clipping `UIView` (`RuneIosNativeViewClip`) and an inner container `UIView`
//! (`RuneIosNativeViewContainer`) exposed through `HasWindowHandle` (`UiKitWindowHandle`).

#![allow(unsafe_code)]

use std::cell::Cell;
use std::ffi::{CStr, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{self, NonNull};
use std::rc::Weak;
use std::sync::OnceLock;

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, ClassBuilder, Sel};
use objc2::{MainThreadMarker, msg_send, sel};
use objc2_core_foundation::{CGFloat, CGPoint, CGRect, CGSize};
use winit::raw_window_handle::{HandleError, RawWindowHandle, UiKitWindowHandle, WindowHandle};

use super::{
    AppliedState, NativeViewDraw, NativeViewId, NativeViewInner, dedup_last_indices,
    shown_matches_draws,
};

/// `UIViewAutoresizingFlexibleWidth (1 << 1) | UIViewAutoresizingFlexibleHeight (1 << 4)`.
const AUTORESIZE_WIDTH_HEIGHT: usize = 18;

#[link(name = "UIKit", kind = "framework")]
unsafe extern "C" {}

#[link(name = "QuartzCore", kind = "framework")]
unsafe extern "C" {
    static kCACornerCurveContinuous: &'static AnyObject;
    static kCACornerCurveCircular: &'static AnyObject;
}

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
    slot: &OnceLock<Option<&'static AnyClass>>,
    name: &'static CStr,
    configure: impl FnOnce(&mut ClassBuilder),
) -> Option<&'static AnyClass> {
    *slot.get_or_init(|| {
        if let Some(existing) = AnyClass::get(name) {
            return Some(existing);
        }
        let superclass = AnyClass::get(c"UIView")?;
        let mut builder = ClassBuilder::new(name, superclass)?;
        configure(&mut builder);
        Some(builder.register())
    })
}

/// Pass-through `hitTest:withEvent:` so touches outside hosted subviews reach `RuneView`.
extern "C" fn passthrough_hit_test(
    this: *mut AnyObject,
    _cmd: Sel,
    point: CGPoint,
    event: *mut AnyObject,
) -> *mut AnyObject {
    if this.is_null() {
        return ptr::null_mut();
    }
    catch_unwind(AssertUnwindSafe(|| {
        let Some(superclass) = AnyClass::get(c"UIView") else {
            return ptr::null_mut();
        };
        // SAFETY: UIKit invokes `hitTest:withEvent:` on a live `UIView` subclass on main thread.
        let hit: *mut AnyObject =
            unsafe { msg_send![super(&*this, superclass), hitTest: point, withEvent: event] };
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

extern "C" fn container_layout_subviews(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    if catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: UIKit invokes `layoutSubviews` on a live `UIView` subclass on main thread.
        unsafe {
            if let Some(superclass) = AnyClass::get(c"UIView") {
                let _: () = msg_send![super(&*this, superclass), layoutSubviews];
            }
            resize_subviews_to_bounds(&*this);
        }
    }))
    .is_err()
    {
        eprintln!("rune: iOS native view layoutSubviews panicked");
    }
}

extern "C" fn container_did_add_subview(this: *mut AnyObject, _cmd: Sel, subview: *mut AnyObject) {
    if this.is_null() {
        return;
    }
    if catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: UIKit invokes `didAddSubview:` on a live `UIView` subclass on main thread.
        unsafe {
            if let Some(superclass) = AnyClass::get(c"UIView") {
                let _: () = msg_send![super(&*this, superclass), didAddSubview: subview];
            }
            if let Some(child) = subview.as_ref() {
                let bounds: CGRect = msg_send![&*this, bounds];
                let _: () = msg_send![child, setAutoresizingMask: AUTORESIZE_WIDTH_HEIGHT];
                let cur: CGRect = msg_send![child, frame];
                if !cg_rect_eq(cur, bounds) {
                    let _: () = msg_send![child, setFrame: bounds];
                }
            }
        }
    }))
    .is_err()
    {
        eprintln!("rune: iOS native view didAddSubview panicked");
    }
}

fn host_class() -> Option<&'static AnyClass> {
    static CLASS: OnceLock<Option<&'static AnyClass>> = OnceLock::new();
    register_uiview_subclass(&CLASS, c"RuneIosNativeViewHost", |builder| {
        // SAFETY: selector signature matches `-[UIView hitTest:withEvent:]`.
        unsafe {
            builder.add_method(
                sel!(hitTest:withEvent:),
                passthrough_hit_test
                    as extern "C" fn(*mut AnyObject, Sel, CGPoint, *mut AnyObject) -> *mut AnyObject,
            );
        }
    })
}

fn clip_class() -> Option<&'static AnyClass> {
    static CLASS: OnceLock<Option<&'static AnyClass>> = OnceLock::new();
    register_uiview_subclass(&CLASS, c"RuneIosNativeViewClip", |builder| {
        // SAFETY: selector signature matches `-[UIView hitTest:withEvent:]`.
        unsafe {
            builder.add_method(
                sel!(hitTest:withEvent:),
                passthrough_hit_test
                    as extern "C" fn(*mut AnyObject, Sel, CGPoint, *mut AnyObject) -> *mut AnyObject,
            );
        }
    })
}

fn container_class() -> Option<&'static AnyClass> {
    static CLASS: OnceLock<Option<&'static AnyClass>> = OnceLock::new();
    register_uiview_subclass(&CLASS, c"RuneIosNativeViewContainer", |builder| {
        // SAFETY: selector signatures match `UIView`'s Objective-C ABI contracts.
        unsafe {
            builder.add_method(
                sel!(hitTest:withEvent:),
                passthrough_hit_test
                    as extern "C" fn(*mut AnyObject, Sel, CGPoint, *mut AnyObject) -> *mut AnyObject,
            );
            builder.add_method(
                sel!(layoutSubviews),
                container_layout_subviews as extern "C" fn(*mut AnyObject, Sel),
            );
            builder.add_method(
                sel!(didAddSubview:),
                container_did_add_subview as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject),
            );
        }
    })
}

pub(crate) struct Backend {
    alive: Cell<bool>,
    clip: Option<Retained<AnyObject>>,
    container: Option<Retained<AnyObject>>,
}

impl Backend {
    pub(crate) fn new() -> Self {
        if MainThreadMarker::new().is_none() {
            return Self { alive: Cell::new(false), clip: None, container: None };
        }
        let (Some(clip_cls), Some(cont_cls)) = (clip_class(), container_class()) else {
            return Self { alive: Cell::new(false), clip: None, container: None };
        };
        let zero = cg_rect([0.0; 4]);
        // SAFETY: main-thread `UIView` allocation and initialization (`+1` owned `Retained`).
        let pair = unsafe {
            let clip_alloc: *mut AnyObject = msg_send![clip_cls, alloc];
            let clip_raw: *mut AnyObject = msg_send![clip_alloc, initWithFrame: zero];
            let cont_alloc: *mut AnyObject = msg_send![cont_cls, alloc];
            let cont_raw: *mut AnyObject = msg_send![cont_alloc, initWithFrame: zero];
            let (Some(clip), Some(container)) =
                (Retained::from_raw(clip_raw), Retained::from_raw(cont_raw))
            else {
                return Self { alive: Cell::new(false), clip: None, container: None };
            };
            let _: () = msg_send![&*clip, setClipsToBounds: true];
            let _: () = msg_send![&*clip, setHidden: true];
            let _: () = msg_send![&*clip, setOpaque: false];
            let _: () = msg_send![&*container, setOpaque: false];
            let _: () = msg_send![&*clip, addSubview: &*container];
            (clip, container)
        };
        Self { alive: Cell::new(true), clip: Some(pair.0), container: Some(pair.1) }
    }

    #[inline]
    pub(crate) fn is_backed(&self) -> bool {
        MainThreadMarker::new().is_some() && self.alive.get() && self.container.is_some()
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

    pub(crate) fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        if !self.is_backed() {
            return Err(HandleError::Unavailable);
        }
        let Some(container) = self.container.as_ref() else {
            return Err(HandleError::Unavailable);
        };
        let ptr = NonNull::new(Retained::as_ptr(container).cast::<c_void>().cast_mut())
            .ok_or(HandleError::Unavailable)?;
        let raw = RawWindowHandle::UiKit(UiKitWindowHandle::new(ptr));
        // SAFETY: `self` owns a live retained `UIView` on UIKit's main thread; `WindowHandle`
        // borrows `&self`, and `alive` is cleared before teardown.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }

    fn is_in_host(&self, host: &AnyObject) -> bool {
        let Some(clip) = self.clip.as_ref() else {
            return false;
        };
        // SAFETY: main-thread `-[UIView superview]` pointer identity check.
        let sup: *mut AnyObject = unsafe { msg_send![&**clip, superview] };
        sup == (host as *const AnyObject).cast_mut()
    }

    fn apply_state(&self, prev: Option<AppliedState>, next: AppliedState) {
        let (Some(clip), Some(container)) = (self.clip.as_ref(), self.container.as_ref()) else {
            return;
        };
        // SAFETY: main-thread `UIView` and `CALayer` setters on our live owned views.
        unsafe {
            if prev.is_none() {
                let _: () = msg_send![&**clip, setHidden: false];
            }
            if prev.is_none_or(|p| p.hit_enabled != next.hit_enabled) {
                let _: () = msg_send![&**clip, setUserInteractionEnabled: next.hit_enabled];
                let _: () = msg_send![&**clip, setAccessibilityElementsHidden: !next.hit_enabled];
            }
            if prev.is_none_or(|p| p.alpha != next.alpha) {
                let alpha = next.alpha as CGFloat;
                let _: () = msg_send![&**clip, setAlpha: alpha];
            }
            if prev.is_none_or(|p| p.clip_frame != next.clip_frame) {
                let _: () = msg_send![&**clip, setFrame: cg_rect(next.clip_frame)];
            }
            if prev.is_none_or(|p| p.inner_frame != next.inner_frame) {
                let _: () = msg_send![&**container, setFrame: cg_rect(next.inner_frame)];
                resize_subviews_to_bounds(container);
            }
            if prev.is_none_or(|p| p.radius != next.radius || p.continuous != next.continuous) {
                let layer: *mut AnyObject = msg_send![&**container, layer];
                if let Some(layer) = layer.as_ref() {
                    let _: () = msg_send![layer, setCornerRadius: next.radius as CGFloat];
                    let curve: &AnyObject = if next.continuous {
                        kCACornerCurveContinuous
                    } else {
                        kCACornerCurveCircular
                    };
                    let _: () = msg_send![layer, setCornerCurve: curve];
                    let _: () = msg_send![layer, setMasksToBounds: next.radius > 0.0];
                }
            }
        }
    }

    fn hide_if_in_host(&self, host: &AnyObject) {
        if let Some(clip) = self.clip.as_ref()
            && self.is_in_host(host)
        {
            // SAFETY: main-thread hide of our live wrapper still inside `host`.
            unsafe {
                let _: () = msg_send![&**clip, setHidden: true];
            }
        }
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
        if MainThreadMarker::new().is_some()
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
#[derive(Default)]
pub(crate) struct NativeViews {
    host: Option<Retained<AnyObject>>,
    tracked: Vec<Tracked>,
    shown: Vec<AppliedState>,
}

impl NativeViews {
    /// Synchronizes hosted `UIView` containers inside `parent` (`RuneView`) using an
    /// action-disabled `CATransaction` so frames track layout without implicit UIKit animation.
    pub(crate) fn sync(&mut self, parent: &AnyObject, draws: &[NativeViewDraw], scale: f32) {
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
            if let Some(host) = self.host.as_deref() {
                for entry in &mut self.tracked {
                    if entry.applied.take().is_some()
                        && let Some(inner) = entry.weak.upgrade()
                    {
                        inner.backend.hide_if_in_host(host);
                    }
                }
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
                    let _: () = msg_send![&*host, addSubview: &**clip];
                }
            }
            let prev = if let Some(entry) = self.tracked.iter_mut().find(|t| t.id == draw.view_id) {
                let prev = if was_in_host { entry.applied } else { None };
                entry.applied = Some(state);
                prev
            } else {
                self.tracked.push(Tracked {
                    id: draw.view_id,
                    weak: draw.weak.clone(),
                    applied: Some(state),
                });
                None
            };
            inner.backend.apply_state(prev, state);
            visible_clips.push(Retained::as_ptr(clip).cast_mut());
            seen_ids.push(draw.view_id);
            next_shown.push(state);
        }

        for entry in &mut self.tracked {
            if !seen_ids.contains(&entry.id)
                && entry.applied.take().is_some()
                && let Some(inner) = entry.weak.upgrade()
            {
                inner.backend.hide_if_in_host(&host);
            }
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
            if MainThreadMarker::new().is_some() {
                // SAFETY: main-thread removal of the host `UIView`.
                unsafe {
                    let _: () = msg_send![&*host, removeFromSuperview];
                }
            }
        } else {
            self.tracked.clear();
        }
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
                let host = Retained::from_raw(raw)?;
                let _: () = msg_send![&*host, setAutoresizingMask: AUTORESIZE_WIDTH_HEIGHT];
                let _: () = msg_send![&*host, setOpaque: false];
                let _: () = msg_send![parent, addSubview: &*host];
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

struct Transaction(Option<&'static AnyClass>);

impl Transaction {
    fn begin() -> Self {
        let class = AnyClass::get(c"CATransaction");
        if let Some(t) = class {
            // SAFETY: main-thread `CATransaction` class methods, balanced by `commit` / `Drop`.
            unsafe {
                let _: () = msg_send![t, begin];
                let _: () = msg_send![t, setDisableActions: true];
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