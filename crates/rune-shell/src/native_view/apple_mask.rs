//! Shared QuartzCore `CAShapeLayer` + CoreGraphics `CGPath` occlusion mask for macOS and iOS
//! hosted [`NativeView`](super::NativeView) clip layers.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr;

use rune_objc::core_graphics::CGPath;
use rune_objc::{AnyObject, CGFloat, CGPoint, CGRect, CGSize, Retained, lookup_class, msg_send};
#[cfg(target_os = "macos")]
use rune_objc::{BOOL, YES, from_objc_bool};

use super::cutout::{ClipMask, MaskPlan, cutouts_touch_rounded_corners};

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPathCreateMutable() -> *mut CGPath;
    fn CGPathRelease(path: *const CGPath);
    fn CGPathAddRect(path: *mut CGPath, m: *const c_void, rect: CGRect);
    fn CGPathMoveToPoint(path: *mut CGPath, m: *const c_void, x: CGFloat, y: CGFloat);
    fn CGPathAddLineToPoint(path: *mut CGPath, m: *const c_void, x: CGFloat, y: CGFloat);
    fn CGPathAddArcToPoint(
        path: *mut CGPath,
        m: *const c_void,
        x1: CGFloat,
        y1: CGFloat,
        x2: CGFloat,
        y2: CGFloat,
        radius: CGFloat,
    );
    fn CGPathCloseSubpath(path: *mut CGPath);
}

#[link(name = "QuartzCore", kind = "framework")]
unsafe extern "C" {
    static kCAFillRuleEvenOdd: *const AnyObject;
    static kCAFillRuleNonZero: *const AnyObject;
}

struct OwnedCgPath(*mut CGPath);

impl OwnedCgPath {
    fn new() -> Option<Self> {
        // SAFETY: `CGPathCreateMutable` takes no preconditions and returns a `+1` owned path or null.
        let raw = unsafe { CGPathCreateMutable() };
        (!raw.is_null()).then_some(Self(raw))
    }

    #[inline]
    fn as_mut_ptr(&self) -> *mut CGPath {
        self.0
    }

    #[inline]
    fn as_const_ptr(&self) -> *const CGPath {
        self.0.cast_const()
    }
}

impl Drop for OwnedCgPath {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is an owned non-null `CGMutablePathRef` from `CGPathCreateMutable`.
            unsafe {
                CGPathRelease(self.0.cast_const());
            }
            self.0 = ptr::null_mut();
        }
    }
}

#[inline]
fn cg_rect(r: [f64; 4]) -> CGRect {
    CGRect {
        origin: CGPoint { x: r[0] as CGFloat, y: r[1] as CGFloat },
        size: CGSize { width: r[2] as CGFloat, height: r[3] as CGFloat },
    }
}

/// Appends one axis-aligned rectangle with independent per-corner radii `[tl, tr, br, bl]` to
/// `path`.
fn add_rounded_rect(path: &OwnedCgPath, rect: [f64; 4], radii: [f64; 4]) {
    let [x0, y0, w, h] = rect;
    let [tl, tr, br, bl] = radii;
    if tl <= 0.0 && tr <= 0.0 && br <= 0.0 && bl <= 0.0 {
        // SAFETY: `path` is a live `CGMutablePathRef`; `m` may be null.
        unsafe {
            CGPathAddRect(path.as_mut_ptr(), ptr::null(), cg_rect(rect));
        }
        return;
    }
    let x1 = x0 + w;
    let y1 = y0 + h;
    let p = path.as_mut_ptr();
    // SAFETY: `p` is a live `CGMutablePathRef`; all coordinates and radii are finite and normalized.
    unsafe {
        CGPathMoveToPoint(p, ptr::null(), (x0 + tl) as CGFloat, y0 as CGFloat);
        if tr > 0.0 {
            CGPathAddArcToPoint(
                p,
                ptr::null(),
                x1 as CGFloat,
                y0 as CGFloat,
                x1 as CGFloat,
                (y0 + tr) as CGFloat,
                tr as CGFloat,
            );
        } else {
            CGPathAddLineToPoint(p, ptr::null(), x1 as CGFloat, y0 as CGFloat);
        }
        if br > 0.0 {
            CGPathAddArcToPoint(
                p,
                ptr::null(),
                x1 as CGFloat,
                y1 as CGFloat,
                (x1 - br) as CGFloat,
                y1 as CGFloat,
                br as CGFloat,
            );
        } else {
            CGPathAddLineToPoint(p, ptr::null(), x1 as CGFloat, y1 as CGFloat);
        }
        if bl > 0.0 {
            CGPathAddArcToPoint(
                p,
                ptr::null(),
                x0 as CGFloat,
                y1 as CGFloat,
                x0 as CGFloat,
                (y1 - bl) as CGFloat,
                bl as CGFloat,
            );
        } else {
            CGPathAddLineToPoint(p, ptr::null(), x0 as CGFloat, y1 as CGFloat);
        }
        if tl > 0.0 {
            CGPathAddArcToPoint(
                p,
                ptr::null(),
                x0 as CGFloat,
                y0 as CGFloat,
                (x0 + tl) as CGFloat,
                y0 as CGFloat,
                tl as CGFloat,
            );
        } else {
            CGPathAddLineToPoint(p, ptr::null(), x0 as CGFloat, y0 as CGFloat);
        }
        CGPathCloseSubpath(p);
    }
}

unsafe fn clear_layer_mask(layer: &AnyObject) {
    let nil: *const AnyObject = ptr::null();
    // SAFETY: caller guarantees main thread and live `CALayer`; `nil` clears the mask.
    unsafe {
        let (): () = msg_send![layer, setMask: nil];
    }
}

unsafe fn clear_layer_mask_if_set(layer: &AnyObject) {
    // SAFETY: caller guarantees main thread and live `CALayer`; `mask` returns a nullable
    // non-owning pointer, and `nil` clears it only when currently installed.
    unsafe {
        let cur: *mut AnyObject = msg_send![layer, mask];
        if !cur.is_null() {
            let nil: *const AnyObject = ptr::null();
            let (): () = msg_send![layer, setMask: nil];
        }
    }
}

unsafe fn install_shape_layer(
    layer: &AnyObject,
    w: f64,
    h: f64,
    path: &OwnedCgPath,
    even_odd: bool,
) {
    let Some(shape_cls) = lookup_class(c"CAShapeLayer") else {
        return;
    };
    // SAFETY: main-thread `CAShapeLayer` creation and property updates; `setPath:` copies/retains
    // the `CGPath` before `path` drops and releases our reference.
    unsafe {
        let shape_raw: *mut AnyObject = msg_send![shape_cls, new];
        let Some(shape) = Retained::from_retained(shape_raw) else {
            return;
        };
        // On macOS, a flipped `NSView`'s backing `CALayer` already has `contentsAreFlipped == YES`
        // (top-down); flip `shape` only when `layer` is unflipped. On iOS, `CALayer` is natively
        // top-down so `geometryFlipped` stays `NO`.
        #[cfg(target_os = "macos")]
        {
            let parent_flipped: BOOL = msg_send![layer, contentsAreFlipped];
            if !from_objc_bool(parent_flipped) {
                let (): () = msg_send![&shape, setGeometryFlipped: YES];
            }
        }
        let scale: CGFloat = msg_send![layer, contentsScale];
        if scale > 0.0 {
            let (): () = msg_send![&shape, setContentsScale: scale];
        }
        let (): () = msg_send![&shape, setFrame: cg_rect([0.0, 0.0, w, h])];
        let fill_rule: *const AnyObject =
            if even_odd { kCAFillRuleEvenOdd } else { kCAFillRuleNonZero };
        let (): () = msg_send![&shape, setFillRule: fill_rule];
        let (): () = msg_send![&shape, setPath: path.as_const_ptr()];
        let (): () = msg_send![layer, setMask: shape.as_ptr()];
    }
}

/// Applies or clears `clip_layer.mask` using a `CAShapeLayer` matching `mask` in
/// `clip_layer`-local window points `(0..clip_w, 0..clip_h)`.
///
/// # Safety
/// Must be called on the UI main thread with a live `CALayer` (`clip_layer`).
#[doc(hidden)] pub unsafe fn apply_clip_mask(
    clip_layer: &AnyObject,
    clip_w: f64,
    clip_h: f64,
    mask: &ClipMask,
) {
    // SAFETY: caller guarantees main thread and live `clip_layer`.
    unsafe {
        apply_clip_mask_layers(clip_layer, clip_w, clip_h, None, mask);
    }
}

/// Like [`apply_clip_mask`], also receiving the inner container's `(layer, inner_frame)` so an
/// enclosing rounded clip can be applied cleanly on the inner layer whenever cutouts overlap a
/// rounded corner or require [`MaskPlan::DisjointVisibleRects`] (avoiding even-odd parity
/// inversion).
///
/// # Safety
/// Must be called on the UI main thread with live `CALayer`s.
#[doc(hidden)] pub unsafe fn apply_clip_mask_layers(
    clip_layer: &AnyObject,
    clip_w: f64,
    clip_h: f64,
    container: Option<(&AnyObject, [f64; 4])>,
    mask: &ClipMask,
) {
    if mask.is_empty() {
        // SAFETY: caller guarantees main thread and live `CALayer`s.
        unsafe {
            clear_layer_mask(clip_layer);
            if let Some((cont_layer, _)) = container {
                clear_layer_mask_if_set(cont_layer);
            }
        }
        return;
    }
    let Some(path) = OwnedCgPath::new() else {
        return;
    };
    let mut split_rounded = false;
    let mut even_odd = false;
    match &mask.plan {
        MaskPlan::None => {
            if let Some(rc) = &mask.rounded_clip {
                add_rounded_rect(&path, rc.rect, rc.radii);
            }
        }
        MaskPlan::FullyOccluded => {}
        MaskPlan::EvenOddCutouts => {
            even_odd = true;
            if let Some(rc) = &mask.rounded_clip
                && !cutouts_touch_rounded_corners(&mask.cutouts, rc)
            {
                add_rounded_rect(&path, rc.rect, rc.radii);
            } else {
                split_rounded = mask.rounded_clip.is_some();
                // SAFETY: `path` is a live `CGMutablePathRef`; adds the clip rect then cutouts.
                unsafe {
                    CGPathAddRect(
                        path.as_mut_ptr(),
                        ptr::null(),
                        cg_rect([0.0, 0.0, clip_w, clip_h]),
                    );
                }
            }
            for c in &mask.cutouts {
                add_rounded_rect(&path, c.rect, c.radii);
            }
        }
        MaskPlan::DisjointVisibleRects(rects) => {
            split_rounded = mask.rounded_clip.is_some();
            for &r in rects {
                // SAFETY: `path` is a live `CGMutablePathRef`; adds each disjoint visible piece.
                unsafe {
                    CGPathAddRect(path.as_mut_ptr(), ptr::null(), cg_rect(r));
                }
            }
        }
    }
    // SAFETY: caller guarantees main thread and live `CALayer`s; `path` is live and non-null.
    unsafe {
        install_shape_layer(clip_layer, clip_w, clip_h, &path, even_odd);
        if let Some((cont_layer, inner)) = container {
            if split_rounded
                && let Some(rc) = &mask.rounded_clip
                && let Some(rc_path) = OwnedCgPath::new()
            {
                let shifted = [
                    rc.rect[0] - inner[0],
                    rc.rect[1] - inner[1],
                    rc.rect[2],
                    rc.rect[3],
                ];
                add_rounded_rect(&rc_path, shifted, rc.radii);
                install_shape_layer(cont_layer, inner[2], inner[3], &rc_path, false);
            } else {
                clear_layer_mask_if_set(cont_layer);
            }
        }
    }
}
