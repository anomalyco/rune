//! Opt-in macOS `CABackdropLayer` + `CAFilter` backend for [`SystemMaterial::Backdrop`].
//!
//! Compiled **only** when the off-by-default `macos-backdrop` Cargo feature is enabled so default
//! builds contain zero private QuartzCore class or selector names. Even when enabled, runtime
//! availability probes `CABackdropLayer` (`setWindowServerAware:`, `setFilters:`,
//! `setMasksToBounds:`), `CAFilter` (`+filterWithType:`, `-setValue:forKey:`, and filter type /
//! key support), and `NSValue` / `NSMutableArray` once (cached in a `OnceLock`), honours
//! `RUNE_MACOS_BACKDROP=off`, and falls back cleanly to [`SystemMaterial::Popover`] if any
//! required capability or requested filter fails.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr;
use std::sync::OnceLock;

use rune_objc::foundation::NSNumber;
use rune_objc::{
    AnyObject, BOOL, CGPoint, CGRect, CGSize, Class, NSString, Retained, Sel, YES, autoreleasepool,
    from_objc_bool, lookup_class, msg_send, objc_bool, sel,
};

use super::{Slot, as_rune_obj, into_objc_retained};
use crate::native_view::cutout::ClipMask;
use crate::system_material::{
    BackdropColorMatrix, BackdropConfig, BackdropFilterSpec, SystemMaterial, backdrop_available,
    backdrop_filter_plan,
};

#[derive(Clone, Copy)]
struct BackdropClasses {
    backdrop_layer: &'static Class,
    filter: &'static Class,
    ns_value: &'static Class,
    mutable_array: &'static Class,
    has_tone_filters: bool,
}

#[inline]
fn class_instances_respond_to(cls: &'static Class, selector: Sel) -> bool {
    // SAFETY: `cls` is a loaded `NSObject` subclass; `+instancesRespondToSelector:` returns `BOOL`.
    let ok: BOOL = unsafe { msg_send![cls, instancesRespondToSelector: selector] };
    from_objc_bool(ok)
}

#[inline]
fn class_responds_to(cls: &'static Class, selector: Sel) -> bool {
    // SAFETY: `cls` is a loaded `NSObject` subclass; `+respondsToSelector:` queries its metaclass.
    let ok: BOOL = unsafe { msg_send![cls, respondsToSelector: selector] };
    from_objc_bool(ok)
}

#[inline]
unsafe fn obj_responds_to(obj: &AnyObject, selector: Sel) -> bool {
    // SAFETY: caller guarantees `obj` is a live `NSObject` instance.
    let ok: BOOL = unsafe { msg_send![obj, respondsToSelector: selector] };
    from_objc_bool(ok)
}

/// Checks `+[CAFilter filterTypes]` when that selector is present.
///
/// # Safety
/// Must be called with the live `CAFilter` class object.
unsafe fn filter_type_listed(filter_cls: &'static Class, kind: &NSString) -> bool {
    if !class_responds_to(filter_cls, sel!(filterTypes)) {
        return true;
    }
    // SAFETY: verified `+filterTypes` exists on `filter_cls`.
    unsafe {
        let types: *mut AnyObject = msg_send![filter_cls, filterTypes];
        let Some(types) = types.as_ref() else {
            return false;
        };
        let contains: BOOL = msg_send![types, containsObject: kind.as_objc_ptr()];
        from_objc_bool(contains)
    }
}

/// Validates whether `filter` advertises `key` in `-inputKeys` before calling
/// `setValue:forKey:`. Returns `false` whenever `-inputKeys` is absent or returns `nil` so
/// callers never invoke unchecked KVC setters and instead fall back cleanly to `Popover`.
///
/// # Safety
/// Must be called with a live `CAFilter` instance.
unsafe fn filter_accepts_key(filter: &AnyObject, key: &NSString) -> bool {
    // SAFETY: caller guarantees `filter` is a live `CAFilter` instance.
    let responds = unsafe {
        obj_responds_to(filter, sel!(setValue:forKey:)) && obj_responds_to(filter, sel!(inputKeys))
    };
    if !responds {
        return false;
    }
    // SAFETY: verified `-inputKeys` exists; returns `NSArray<NSString *> *` or `nil`.
    unsafe {
        let keys: *mut AnyObject = msg_send![filter, inputKeys];
        let Some(keys) = keys.as_ref() else {
            return false;
        };
        let contains: BOOL = msg_send![keys, containsObject: key.as_objc_ptr()];
        from_objc_bool(contains)
    }
}

/// Safely sets a validated KVC key on `filter`; returns `false` if the key is rejected.
///
/// # Safety
/// Must be called on the main thread with a live `CAFilter` and valid `value` object pointer.
unsafe fn set_filter_value(
    filter: &AnyObject,
    key: &NSString,
    value: *const AnyObject,
) -> bool {
    if value.is_null() {
        return false;
    }
    // SAFETY: caller guarantees main thread and live `CAFilter` / `value`.
    unsafe {
        if !filter_accepts_key(filter, key) {
            return false;
        }
        let (): () = msg_send![filter, setValue: value, forKey: key.as_objc_ptr()];
    }
    true
}

/// Probes that `CAFilter` can instantiate `kind` and accepts every key in `required_keys`.
///
/// # Safety
/// Must be called with a verified `CAFilter` class supporting `+filterWithType:`.
unsafe fn probe_filter(filter_cls: &'static Class, kind: &str, required_keys: &[&str]) -> bool {
    let kind = NSString::from_str(kind);
    // SAFETY: caller verified `filter_cls` supports `+filterWithType:`.
    unsafe {
        if !filter_type_listed(filter_cls, &kind) {
            return false;
        }
        let raw: *mut AnyObject = msg_send![filter_cls, filterWithType: kind.as_objc_ptr()];
        let Some(filter) = Retained::retain_raw(raw) else {
            return false;
        };
        required_keys.iter().all(|key| {
            let key = NSString::from_str(key);
            filter_accepts_key(&filter, &key)
        })
    }
}

/// Cached up-front runtime probe for QuartzCore's `CABackdropLayer`, `CAFilter`, required
/// selectors (`setWindowServerAware:`, `setFilters:`, `setMasksToBounds:`, `filterWithType:`,
/// `setValue:forKey:`), and required/optional filter types.
fn backdrop_classes() -> Option<BackdropClasses> {
    static CLASSES: OnceLock<Option<BackdropClasses>> = OnceLock::new();
    *CLASSES.get_or_init(|| {
        autoreleasepool(|| {
            let backdrop_layer = lookup_class(c"CABackdropLayer")?;
            let filter = lookup_class(c"CAFilter")?;
            let ns_value = lookup_class(c"NSValue")?;
            let mutable_array = lookup_class(c"NSMutableArray")?;

            if !class_instances_respond_to(backdrop_layer, sel!(setWindowServerAware:))
                || !class_instances_respond_to(backdrop_layer, sel!(setFilters:))
                || !class_instances_respond_to(backdrop_layer, sel!(setMasksToBounds:))
                || !class_responds_to(filter, sel!(filterWithType:))
                || !class_instances_respond_to(filter, sel!(setValue:forKey:))
            {
                return None;
            }

            // SAFETY: selectors verified above; probes construct temporary `CAFilter` instances
            // without mutating any window or view hierarchy.
            unsafe {
                let has_blur = probe_filter(filter, "gaussianBlur", &["inputRadius"]);
                let has_matrix = probe_filter(filter, "colorMatrix", &["inputColorMatrix"]);
                if !has_blur || !has_matrix {
                    return None;
                }
                let has_compress = probe_filter(filter, "compressLuminance", &["inputAmount"]);
                let has_invert = probe_filter(filter, "colorInvert", &[]);
                Some(BackdropClasses {
                    backdrop_layer,
                    filter,
                    ns_value,
                    mutable_array,
                    has_tone_filters: has_compress && has_invert,
                })
            }
        })
    })
}

/// Returns `(base_available, tone_filters_available)` for `SystemMaterial::Backdrop` in this
/// process, honouring `RUNE_MACOS_BACKDROP=off` and up-front runtime class/filter probing.
pub(super) fn availability() -> (bool, bool) {
    let env = rune_core::env::var("RUNE_MACOS_BACKDROP");
    let classes = backdrop_classes();
    let base = backdrop_available(true, env.as_deref(), classes.is_some());
    let tone = base && classes.is_some_and(|c| c.has_tone_filters);
    (base, tone)
}

/// Sets a debug-friendly filter name when `setName:` is supported.
///
/// # Safety
/// Must be called on the AppKit main thread with a live `CAFilter`.
unsafe fn set_filter_name(filter: &AnyObject, name: &str) {
    // SAFETY: caller guarantees `filter` is a live `CAFilter`.
    if unsafe { obj_responds_to(filter, sel!(setName:)) } {
        let name = NSString::from_str(name);
        // SAFETY: verified `-setName:` exists on `filter`.
        unsafe {
            let (): () = msg_send![filter, setName: name.as_objc_ptr()];
        }
    }
}

/// Builds one `CAFilter` of type `"colorMatrix"` carrying `matrix` wrapped in an `NSValue`.
///
/// # Safety
/// Must be called on the AppKit main thread with verified QuartzCore/Foundation classes.
unsafe fn make_color_matrix_filter(
    classes: BackdropClasses,
    matrix: BackdropColorMatrix,
) -> Option<Retained<AnyObject>> {
    let kind = NSString::from_str("colorMatrix");
    let key = NSString::from_str("inputColorMatrix");
    // SAFETY: `matrix` is a `#[repr(C)]` 20-float array matching `CAColorMatrix`; `NSValue` copies
    // the bytes immediately during `+valueWithBytes:objCType:`.
    unsafe {
        let filter_raw: *mut AnyObject =
            msg_send![classes.filter, filterWithType: kind.as_objc_ptr()];
        let filter = Retained::retain_raw(filter_raw)?;
        let bytes = ptr::from_ref(&matrix).cast::<c_void>();
        let objc_type = c"{CAColorMatrix=ffffffffffffffffffff}".as_ptr();
        let value_raw: *mut AnyObject =
            msg_send![classes.ns_value, valueWithBytes: bytes, objCType: objc_type];
        let value = Retained::retain_raw(value_raw)?;
        if !set_filter_value(&filter, &key, value.as_ptr().cast_const()) {
            return None;
        }
        set_filter_name(&filter, "runeColorMatrix");
        Some(filter)
    }
}

/// Builds one `CAFilter` for `spec`, returning `None` if filter creation or required key
/// assignment fails so callers abort cleanly rather than installing a degraded chain.
///
/// # Safety
/// Must be called on the AppKit main thread with verified `BackdropClasses`.
unsafe fn build_filter(
    classes: BackdropClasses,
    spec: BackdropFilterSpec,
) -> Option<Retained<AnyObject>> {
    // SAFETY: caller guarantees main thread and verified QuartzCore classes.
    unsafe {
        match spec {
            BackdropFilterSpec::GaussianBlur { radius } => {
                let kind = NSString::from_str("gaussianBlur");
                let raw: *mut AnyObject =
                    msg_send![classes.filter, filterWithType: kind.as_objc_ptr()];
                let filter = Retained::retain_raw(raw)?;
                let num = NSNumber::new_f64(f64::from(radius));
                let radius_key = NSString::from_str("inputRadius");
                if !set_filter_value(&filter, &radius_key, num.as_objc_ptr().cast_const()) {
                    return None;
                }
                let norm_key = NSString::from_str("inputNormalizeEdges");
                if filter_accepts_key(&filter, &norm_key) {
                    let norm = NSNumber::new_bool(true);
                    let (): () = msg_send![
                        &filter,
                        setValue: norm.as_objc_ptr(),
                        forKey: norm_key.as_objc_ptr()
                    ];
                }
                set_filter_name(&filter, "runeGaussianBlur");
                Some(filter)
            }
            BackdropFilterSpec::ColorMatrix(mat) => make_color_matrix_filter(classes, mat),
            BackdropFilterSpec::CompressLuminance { amount } => {
                if !classes.has_tone_filters {
                    return None;
                }
                let kind = NSString::from_str("compressLuminance");
                let raw: *mut AnyObject =
                    msg_send![classes.filter, filterWithType: kind.as_objc_ptr()];
                let filter = Retained::retain_raw(raw)?;
                let num = NSNumber::new_f64(f64::from(amount));
                let amount_key = NSString::from_str("inputAmount");
                if !set_filter_value(&filter, &amount_key, num.as_objc_ptr().cast_const()) {
                    return None;
                }
                set_filter_name(&filter, "runeCompressLuminance");
                Some(filter)
            }
            BackdropFilterSpec::ColorInvert => {
                if !classes.has_tone_filters {
                    return None;
                }
                let kind = NSString::from_str("colorInvert");
                let raw: *mut AnyObject =
                    msg_send![classes.filter, filterWithType: kind.as_objc_ptr()];
                let filter = Retained::retain_raw(raw)?;
                set_filter_name(&filter, "runeColorInvert");
                Some(filter)
            }
        }
    }
}

/// Builds and installs the complete `CAFilter` chain for `config` on `view`'s hosted
/// `CABackdropLayer`. Returns `false` (leaving `layer.filters` untouched) if any requested filter
/// cannot be constructed or configured so the caller can fall back cleanly to `Popover`.
///
/// # Safety
/// Must be called on the AppKit main thread with a live layer-hosting backdrop `NSView`.
pub(super) unsafe fn apply_filters(view: &AnyObject, config: BackdropConfig) -> bool {
    let Some(classes) = backdrop_classes() else { return false };
    let specs = backdrop_filter_plan(config);
    autoreleasepool(|| {
        // SAFETY: caller guarantees main thread and live backdrop view.
        unsafe {
            let layer: *mut AnyObject = msg_send![view, layer];
            let Some(layer) = layer.as_ref() else { return false };

            if specs.is_empty() {
                let (): () = msg_send![layer, setFilters: ptr::null::<AnyObject>()];
                return true;
            }

            let mut filters: Vec<Retained<AnyObject>> = Vec::with_capacity(specs.len());
            for spec in specs {
                let Some(filter) = build_filter(classes, spec) else {
                    return false;
                };
                filters.push(filter);
            }

            let arr_raw: *mut AnyObject =
                msg_send![classes.mutable_array, arrayWithCapacity: filters.len()];
            let Some(arr) = Retained::retain_raw(arr_raw) else { return false };
            for filter in &filters {
                let (): () = msg_send![&arr, addObject: filter.as_ptr()];
            }
            let (): () = msg_send![layer, setFilters: arr.as_ptr()];
            true
        }
    })
}

/// Creates a layer-hosting `NSView` backed by a `CABackdropLayer` (`windowServerAware = YES`),
/// validates and installs the initial `CAFilter` chain for `config`, and only attaches the view
/// to `host` once every requested filter succeeds. Returns `None` on any failure so callers fall
/// back cleanly to `SystemMaterial::Popover`.
// TODO(rune-objc): take `&AnyObject` once `system_material/macos/views.rs` migrates.
pub(super) fn make_view(host: &objc2::runtime::AnyObject, config: BackdropConfig) -> Option<Slot> {
    let host = as_rune_obj(host);
    let classes = backdrop_classes()?;
    if config.needs_tone_filters() && !classes.has_tone_filters {
        return None;
    }
    let ns_view_cls = lookup_class(c"NSView")?;
    let zero = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(0.0, 0.0));
    // SAFETY: AppKit and QuartzCore main-thread allocation and layer-hosting setup (`setLayer:`
    // before `setWantsLayer: YES`); `setWindowServerAware:` was verified in `backdrop_classes()`.
    unsafe {
        let layer_alloc: *mut AnyObject = msg_send![classes.backdrop_layer, alloc];
        let layer_raw: *mut AnyObject = msg_send![layer_alloc, init];
        let layer = Retained::from_retained(layer_raw)?;
        let (): () = msg_send![&layer, setMasksToBounds: YES];
        let (): () = msg_send![&layer, setWindowServerAware: YES];

        let view_alloc: *mut AnyObject = msg_send![ns_view_cls, alloc];
        let view_raw: *mut AnyObject = msg_send![view_alloc, initWithFrame: zero];
        let view = Retained::from_retained(view_raw)?;
        // AppKit layer-hosting contract: set the custom layer BEFORE `setWantsLayer: YES`.
        let (): () = msg_send![&view, setLayer: layer.as_ptr()];
        let (): () = msg_send![&view, setWantsLayer: YES];

        // Validate and install the full requested filter chain BEFORE attaching to `host`.
        if !apply_filters(&view, config) {
            return None;
        }

        let (): () = msg_send![&view, setAlphaValue: 0.0f64];
        let (): () = msg_send![host, addSubview: view.as_ptr()];
        let (): () = msg_send![&view, displayIfNeeded];

        Some(Slot {
            view: into_objc_retained(view),
            material: SystemMaterial::Backdrop,
            glass: false,
            owner: None,
            shape: None,
            shown: None,
            ve_config: None,
            fade: None,
            backdrop: Some(config),
            backdrop_cutout_digest: 0,
        })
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
        if obj_responds_to(layer, sel!(setEnabled:)) {
            let (): () = msg_send![layer, setEnabled: objc_bool(enabled)];
        }
    }
}

/// Clears any `CAShapeLayer` overlap cutout mask from `view`'s hosted `CABackdropLayer`.
///
/// # Safety
/// Must be called on the AppKit main thread with a live layer-hosting backdrop `NSView`.
pub(super) unsafe fn clear_cutout_mask(view: &AnyObject) {
    // SAFETY: caller guarantees main thread and live backdrop view.
    unsafe {
        let layer: *mut AnyObject = msg_send![view, layer];
        if let Some(layer) = layer.as_ref() {
            let (): () = msg_send![layer, setMask: ptr::null::<AnyObject>()];
        }
    }
}

/// Installs (or clears when `MaskPlan::None`) the union-aware `CAShapeLayer` mask on `view`'s
/// hosted `CABackdropLayer`, punching out every higher paint-order `Backdrop` that overlaps it
/// without even-odd parity cancellation when multiple upper backdrops overlap each other.
///
/// # Safety
/// Must be called on the AppKit main thread with a live layer-hosting backdrop `NSView`.
pub(super) unsafe fn apply_cutout_mask(
    view: &AnyObject,
    width: f64,
    height: f64,
    mask: &ClipMask,
) {
    // SAFETY: caller guarantees main thread and live backdrop view; `apply_clip_mask` handles
    // `None`, `FullyOccluded`, `EvenOddCutouts`, and union-subtracted `DisjointVisibleRects`.
    unsafe {
        let layer: *mut AnyObject = msg_send![view, layer];
        if let Some(layer) = layer.as_ref() {
            crate::native_view::apple_mask::apply_clip_mask(layer, width, height, mask);
        }
    }
}
