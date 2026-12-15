//! Opt-in macOS `CABackdropLayer` + `CAFilter` backend for [`SystemMaterial::Backdrop`].
//!
//! Compiled **only** when the off-by-default `macos-backdrop` Cargo feature is enabled so default
//! builds contain zero private QuartzCore class or selector names. Even when enabled, runtime
//! availability probes `CABackdropLayer` and `CAFilter` through `AnyClass::get` (cached in a
//! `OnceLock`) and honours `RUNE_MACOS_BACKDROP=off`, falling back cleanly to
//! [`SystemMaterial::Popover`] if either class is unavailable or opted out.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr;
use std::sync::OnceLock;

use objc2::encode::{Encoding, RefEncode};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::{msg_send, sel};
use objc2_core_foundation::{CGFloat, CGPoint, CGRect, CGSize};
use objc2_foundation::{NSNumber, NSString, ns_string};

use super::Slot;
use super::views::rect;
use crate::system_material::{
    BackdropColorMatrix, BackdropConfig, BackdropCutout, SystemMaterial, backdrop_available,
    backdrop_color_matrix, backdrop_tone_matrix,
};

#[repr(C)]
struct CGPath {
    _priv: [u8; 0],
}

// SAFETY: CoreGraphics `CGPathRef` is `const struct CGPath *`, whose Objective-C type encoding in
// QuartzCore (`-[CAShapeLayer setPath:]`) is `^{CGPath=}`.
unsafe impl RefEncode for CGPath {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("CGPath", &[]));
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPathCreateMutable() -> *mut CGPath;
    fn CGPathRelease(path: *const CGPath);
    fn CGPathAddRect(path: *mut CGPath, m: *const c_void, rect: CGRect);
    fn CGPathMoveToPoint(path: *mut CGPath, m: *const c_void, x: CGFloat, y: CGFloat);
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
}

struct OwnedCgPath(*mut CGPath);

impl OwnedCgPath {
    fn new() -> Option<Self> {
        // SAFETY: `CGPathCreateMutable` takes no preconditions and returns an owned path or null.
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

/// Appends one axis-aligned rounded rect with uniform corner `radius` to `path`.
fn add_rounded_rect(path: &OwnedCgPath, r: [f64; 4], radius: f64) {
    let [x0, y0, w, h] = r;
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let rad = radius.max(0.0).min(w * 0.5).min(h * 0.5);
    if rad <= 0.0 {
        // SAFETY: `path` is a live `CGMutablePathRef`; `m` may be null.
        unsafe {
            CGPathAddRect(path.as_mut_ptr(), ptr::null(), cg_rect(r));
        }
        return;
    }
    let x1 = x0 + w;
    let y1 = y0 + h;
    let p = path.as_mut_ptr();
    // SAFETY: `p` is a live `CGMutablePathRef`; all coordinates and `rad` are finite and positive.
    unsafe {
        CGPathMoveToPoint(p, ptr::null(), (x0 + rad) as CGFloat, y0 as CGFloat);
        CGPathAddArcToPoint(
            p,
            ptr::null(),
            x1 as CGFloat,
            y0 as CGFloat,
            x1 as CGFloat,
            (y0 + rad) as CGFloat,
            rad as CGFloat,
        );
        CGPathAddArcToPoint(
            p,
            ptr::null(),
            x1 as CGFloat,
            y1 as CGFloat,
            (x1 - rad) as CGFloat,
            y1 as CGFloat,
            rad as CGFloat,
        );
        CGPathAddArcToPoint(
            p,
            ptr::null(),
            x0 as CGFloat,
            y1 as CGFloat,
            x0 as CGFloat,
            (y1 - rad) as CGFloat,
            rad as CGFloat,
        );
        CGPathAddArcToPoint(
            p,
            ptr::null(),
            x0 as CGFloat,
            y0 as CGFloat,
            (x0 + rad) as CGFloat,
            y0 as CGFloat,
            rad as CGFloat,
        );
        CGPathCloseSubpath(p);
    }
}

#[derive(Clone, Copy)]
struct BackdropClasses {
    backdrop_layer: &'static AnyClass,
    filter: &'static AnyClass,
}

/// Cached runtime lookup of QuartzCore's `CABackdropLayer` and `CAFilter` classes.
fn backdrop_classes() -> Option<BackdropClasses> {
    static CLASSES: OnceLock<Option<BackdropClasses>> = OnceLock::new();
    *CLASSES.get_or_init(|| {
        let backdrop_layer = AnyClass::get(c"CABackdropLayer")?;
        let filter = AnyClass::get(c"CAFilter")?;
        if !filter.metaclass().responds_to(sel!(filterWithType:)) {
            return None;
        }
        Some(BackdropClasses { backdrop_layer, filter })
    })
}

/// Whether `SystemMaterial::Backdrop` can run on a live `CABackdropLayer` in this process
/// (honoring `RUNE_MACOS_BACKDROP=off` and runtime class presence).
pub(super) fn is_available() -> bool {
    let env = rune_core::env::var("RUNE_MACOS_BACKDROP");
    backdrop_available(true, env.as_deref(), backdrop_classes().is_some())
}

/// Creates a layer-hosting `NSView` backed by a `CABackdropLayer` (`windowServerAware = YES`)
/// inside `host`, starting at zero alpha until the first `sync` pass sets its frame and filters.
pub(super) fn make_view(host: &AnyObject) -> Option<Slot> {
    let classes = backdrop_classes()?;
    let ns_view_cls = AnyClass::get(c"NSView")?;
    // SAFETY: AppKit and QuartzCore main-thread allocation and layer-hosting setup (`setLayer:`
    // before `setWantsLayer: YES`); `view` retains `layer` and `Slot` retains `view`.
    unsafe {
        let layer_alloc: *mut AnyObject = msg_send![classes.backdrop_layer, alloc];
        let layer_raw: *mut AnyObject = msg_send![layer_alloc, init];
        let layer = Retained::from_raw(layer_raw)?;
        let _: () = msg_send![&*layer, setMasksToBounds: Bool::YES];
        let responds_wsa: Bool =
            msg_send![&*layer, respondsToSelector: sel!(setWindowServerAware:)];
        if responds_wsa.as_bool() {
            let _: () = msg_send![&*layer, setWindowServerAware: Bool::YES];
        }

        let view_alloc: *mut AnyObject = msg_send![ns_view_cls, alloc];
        let view_raw: *mut AnyObject =
            msg_send![view_alloc, initWithFrame: rect(0.0, 0.0, 0.0, 0.0)];
        let view = Retained::from_raw(view_raw)?;
        // AppKit layer-hosting contract: set the custom layer BEFORE `setWantsLayer: YES`.
        let _: () = msg_send![&*view, setLayer: &*layer];
        let _: () = msg_send![&*view, setWantsLayer: Bool::YES];
        let _: () = msg_send![&*view, setAlphaValue: 0.0f64];
        let _: () = msg_send![host, addSubview: &*view];
        let _: () = msg_send![&*view, displayIfNeeded];

        Some(Slot {
            view,
            material: SystemMaterial::Backdrop,
            glass: false,
            owner: None,
            shape: None,
            shown: None,
            ve_config: None,
            fade: None,
            backdrop: None,
            backdrop_cutout_digest: 0,
        })
    }
}

/// Builds one `CAFilter` of type `"colorMatrix"` carrying `matrix` wrapped in an `NSValue`.
///
/// # Safety
/// Must be called on the AppKit main thread with a verified `CAFilter` class.
unsafe fn make_color_matrix_filter(
    filter_cls: &'static AnyClass,
    matrix: BackdropColorMatrix,
    name: &NSString,
) -> Option<Retained<AnyObject>> {
    let ns_value_cls = AnyClass::get(c"NSValue")?;
    let kind = ns_string!("colorMatrix");
    // SAFETY: `matrix` is a `#[repr(C)]` 20-float array matching `CAColorMatrix`; `NSValue` copies
    // the bytes immediately during `+valueWithBytes:objCType:`.
    unsafe {
        let filter: Option<Retained<AnyObject>> = msg_send![filter_cls, filterWithType: kind];
        let filter = filter?;
        let bytes = (&matrix as *const BackdropColorMatrix).cast::<c_void>();
        let objc_type = c"{CAColorMatrix=ffffffffffffffffffff}".as_ptr();
        let value: Option<Retained<AnyObject>> =
            msg_send![ns_value_cls, valueWithBytes: bytes, objCType: objc_type];
        let value = value?;
        let _: () =
            msg_send![&*filter, setValue: &*value, forKey: ns_string!("inputColorMatrix")];
        let responds_name: Bool = msg_send![&*filter, respondsToSelector: sel!(setName:)];
        if responds_name.as_bool() {
            let _: () = msg_send![&*filter, setName: name];
        }
        Some(filter)
    }
}

/// Installs the `CAFilter` chain (`gaussianBlur`, Rec. 709 `colorMatrix`, and optional
/// highlight/shadow tone-range roll-off) on `view`'s hosted `CABackdropLayer`.
///
/// # Safety
/// Must be called on the AppKit main thread with a live layer-hosting backdrop `NSView`.
pub(super) unsafe fn apply_filters(view: &AnyObject, config: BackdropConfig) {
    let Some(classes) = backdrop_classes() else { return };
    // SAFETY: caller guarantees main thread and live backdrop view.
    unsafe {
        let layer: *mut AnyObject = msg_send![view, layer];
        let Some(layer) = layer.as_ref() else { return };
        let mut filters: Vec<Retained<AnyObject>> = Vec::with_capacity(3);

        if config.blur > 0.0 {
            let kind = ns_string!("gaussianBlur");
            let blur: Option<Retained<AnyObject>> =
                msg_send![classes.filter, filterWithType: kind];
            if let Some(filter) = blur {
                let radius = NSNumber::new_f64(f64::from(config.blur));
                let _: () =
                    msg_send![&*filter, setValue: &*radius, forKey: ns_string!("inputRadius")];
                let norm = NSNumber::new_bool(true);
                let _: () = msg_send![
                    &*filter,
                    setValue: &*norm,
                    forKey: ns_string!("inputNormalizeEdges")
                ];
                let responds_name: Bool =
                    msg_send![&*filter, respondsToSelector: sel!(setName:)];
                if responds_name.as_bool() {
                    let _: () = msg_send![&*filter, setName: ns_string!("runeGaussianBlur")];
                }
                filters.push(filter);
            }
        }

        if let Some(mat) = backdrop_color_matrix(config)
            && let Some(filter) =
                make_color_matrix_filter(classes.filter, mat, ns_string!("runeColorMatrix"))
        {
            filters.push(filter);
        }

        if let Some(tone) = backdrop_tone_matrix(config)
            && let Some(filter) =
                make_color_matrix_filter(classes.filter, tone, ns_string!("runeToneRange"))
        {
            filters.push(filter);
        }

        if filters.is_empty() {
            let _: () = msg_send![layer, setFilters: ptr::null::<AnyObject>()];
            return;
        }
        let Some(arr_cls) = AnyClass::get(c"NSMutableArray") else { return };
        let arr: Option<Retained<AnyObject>> =
            msg_send![arr_cls, arrayWithCapacity: filters.len()];
        let Some(arr) = arr else { return };
        for filter in &filters {
            let _: () = msg_send![&*arr, addObject: &**filter];
        }
        let _: () = msg_send![layer, setFilters: &*arr];
    }
}

/// Enables or disables `view`'s hosted `CABackdropLayer` so hidden spare views do not sample the
/// WindowServer backdrop while parked.
///
/// # Safety
/// Must be called on the AppKit main thread with a live layer-hosting backdrop `NSView`.
pub(super) unsafe fn set_enabled(view: &AnyObject, enabled: bool) {
    // SAFETY: caller guarantees main thread and live backdrop view; selector is probed first.
    unsafe {
        let layer: *mut AnyObject = msg_send![view, layer];
        let Some(layer) = layer.as_ref() else { return };
        let responds: Bool = msg_send![layer, respondsToSelector: sel!(setEnabled:)];
        if responds.as_bool() {
            let _: () = msg_send![layer, setEnabled: Bool::new(enabled)];
        }
    }
}

/// Clears any even-odd `CAShapeLayer` overlap cutout mask from `view`'s hosted `CABackdropLayer`.
///
/// # Safety
/// Must be called on the AppKit main thread with a live layer-hosting backdrop `NSView`.
pub(super) unsafe fn clear_cutout_mask(view: &AnyObject) {
    // SAFETY: caller guarantees main thread and live backdrop view.
    unsafe {
        let layer: *mut AnyObject = msg_send![view, layer];
        if let Some(layer) = layer.as_ref() {
            let _: () = msg_send![layer, setMask: ptr::null::<AnyObject>()];
        }
    }
}

/// Installs (or clears when `cutouts` is empty) an even-odd `CAShapeLayer` mask on `view`'s
/// hosted `CABackdropLayer`, punching out every higher paint-order `Backdrop` that overlaps it.
///
/// # Safety
/// Must be called on the AppKit main thread with a live layer-hosting backdrop `NSView`.
pub(super) unsafe fn apply_cutout_mask(
    view: &AnyObject,
    width: f64,
    height: f64,
    cutouts: &[BackdropCutout],
    scale: f64,
) {
    if cutouts.is_empty() || width <= 0.0 || height <= 0.0 {
        // SAFETY: caller guarantees main thread and live backdrop view.
        unsafe {
            clear_cutout_mask(view);
        }
        return;
    }
    let Some(path) = OwnedCgPath::new() else { return };
    let Some(shape_cls) = AnyClass::get(c"CAShapeLayer") else { return };
    // SAFETY: `path` is a live `CGMutablePathRef`; adds the layer bounds rect then each cutout.
    unsafe {
        CGPathAddRect(path.as_mut_ptr(), ptr::null(), cg_rect([0.0, 0.0, width, height]));
    }
    for cutout in cutouts {
        add_rounded_rect(&path, cutout.rect, cutout.radius);
    }
    // SAFETY: caller guarantees main thread and live backdrop view; `setPath:` copies/retains
    // `path` before `OwnedCgPath` drops and releases our reference.
    unsafe {
        let layer: *mut AnyObject = msg_send![view, layer];
        let Some(layer) = layer.as_ref() else { return };
        let shape: Retained<AnyObject> = msg_send![shape_cls, new];
        let parent_flipped: Bool = msg_send![layer, contentsAreFlipped];
        if !parent_flipped.as_bool() {
            let _: () = msg_send![&*shape, setGeometryFlipped: Bool::YES];
        }
        let layer_scale: CGFloat = msg_send![layer, contentsScale];
        let effective_scale = if layer_scale > 0.0 { layer_scale } else { scale as CGFloat };
        if effective_scale > 0.0 {
            let _: () = msg_send![&*shape, setContentsScale: effective_scale];
        }
        let _: () = msg_send![&*shape, setFrame: cg_rect([0.0, 0.0, width, height])];
        let _: () = msg_send![&*shape, setFillRule: kCAFillRuleEvenOdd];
        let _: () = msg_send![&*shape, setPath: path.as_const_ptr()];
        let _: () = msg_send![layer, setMask: &*shape];
    }
}