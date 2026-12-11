//! Shared QuartzCore `CAShapeLayer` + CoreGraphics `CGPath` occlusion mask for macOS and iOS
//! hosted [`NativeView`](super::NativeView) clip layers.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr;

use objc2::encode::{Encoding, RefEncode};
use objc2::msg_send;
use objc2::rc::Retained;
#[cfg(target_os = "macos")]
use objc2::runtime::Bool;
use objc2::runtime::{AnyClass, AnyObject};
use objc2_core_foundation::{CGFloat, CGPoint, CGRect, CGSize};

use super::cutout::{ClipCutout, MaskPlan, plan_mask};

#[repr(C)]
struct CGPath {
    _priv: [u8; 0],
}

// SAFETY: CoreGraphics `CGPathRef` is `const struct CGPath *`, whose Objective-C type encoding
// in QuartzCore (`-[CAShapeLayer setPath:]` / `-[CAShapeLayer path]`) is `^{CGPath=}`.
unsafe impl RefEncode for CGPath {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("CGPath", &[]));
}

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
    static kCAFillRuleEvenOdd: &'static AnyObject;
    static kCAFillRuleNonZero: &'static AnyObject;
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

/// Applies or clears `clip_layer.mask` using a `CAShapeLayer` matching `cutouts` in
/// `clip_layer`-local window points `(0..clip_w, 0..clip_h)`.
///
/// # Safety
/// Must be called on the UI main thread with a live `CALayer` (`clip_layer`).
pub(super) unsafe fn apply_clip_mask(
    clip_layer: &AnyObject,
    clip_w: f64,
    clip_h: f64,
    cutouts: &[ClipCutout],
) {
    let plan = plan_mask(clip_w, clip_h, cutouts);
    if matches!(plan, MaskPlan::None) {
        let nil: *const AnyObject = ptr::null();
        // SAFETY: caller guarantees main thread and live `CALayer`; `nil` clears the mask.
        unsafe {
            let _: () = msg_send![clip_layer, setMask: nil];
        }
        return;
    }
    let Some(path) = OwnedCgPath::new() else {
        return;
    };
    let Some(shape_cls) = AnyClass::get(c"CAShapeLayer") else {
        return;
    };
    match &plan {
        MaskPlan::None => return,
        MaskPlan::FullyOccluded => {}
        MaskPlan::EvenOddCutouts => {
            // SAFETY: `path` is a live `CGMutablePathRef`; adds the clip rect then each cutout.
            unsafe {
                CGPathAddRect(
                    path.as_mut_ptr(),
                    ptr::null(),
                    cg_rect([0.0, 0.0, clip_w, clip_h]),
                );
            }
            for c in cutouts {
                add_rounded_rect(&path, c.rect, c.radii);
            }
        }
        MaskPlan::DisjointVisibleRects(rects) => {
            for &r in rects {
                // SAFETY: `path` is a live `CGMutablePathRef`; adds each disjoint visible piece.
                unsafe {
                    CGPathAddRect(path.as_mut_ptr(), ptr::null(), cg_rect(r));
                }
            }
        }
    }
    // SAFETY: main-thread `CAShapeLayer` creation and property updates; `setPath:` copies/retains
    // the `CGPath` before `path` drops and releases our reference.
    unsafe {
        let shape: Retained<AnyObject> = msg_send![shape_cls, new];
        // On macOS, a flipped `NSView`'s backing `CALayer` already has `contentsAreFlipped == YES`
        // (top-down); flip `shape` only when `clip_layer` is unflipped. On iOS, `CALayer` is
        // natively top-down so `geometryFlipped` stays `NO`.
        #[cfg(target_os = "macos")]
        {
            let parent_flipped: Bool = msg_send![clip_layer, contentsAreFlipped];
            if !parent_flipped.as_bool() {
                let _: () = msg_send![&*shape, setGeometryFlipped: Bool::YES];
            }
        }
        let scale: CGFloat = msg_send![clip_layer, contentsScale];
        if scale > 0.0 {
            let _: () = msg_send![&*shape, setContentsScale: scale];
        }
        let _: () = msg_send![&*shape, setFrame: cg_rect([0.0, 0.0, clip_w, clip_h])];
        let fill_rule: &AnyObject = match &plan {
            MaskPlan::EvenOddCutouts => kCAFillRuleEvenOdd,
            _ => kCAFillRuleNonZero,
        };
        let _: () = msg_send![&*shape, setFillRule: fill_rule];
        let _: () = msg_send![&*shape, setPath: path.as_const_ptr()];
        let _: () = msg_send![clip_layer, setMask: &*shape];
    }
}