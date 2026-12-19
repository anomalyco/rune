//! Apple (macOS and iOS) camera permission queries, device enumeration, and live capture via
//! `AVCaptureDevice`, `AVCaptureDeviceDiscoverySession`, and `AVCaptureSession` (`rune-objc`).
//!
//! Uses only public AVFoundation symbols. OS-version-dependent `AVCaptureDeviceType*`,
//! `AVCaptureSessionPreset*`, and notification string constants are resolved at runtime via
//! `dlsym(RTLD_DEFAULT, ...)` so builds targeting older deployment floors (such as iOS 15) never
//! hard-link symbols introduced in later SDKs.

#[cfg(any(
    all(target_os = "macos", feature = "macos-media"),
    all(target_os = "ios", feature = "ios-media")
))]
mod device;
#[cfg(any(
    all(target_os = "macos", feature = "macos-media"),
    all(target_os = "ios", feature = "ios-media")
))]
mod stream;

use super::{CameraError, CameraPosition, MediaPermission};
use crate::lock::lock;
use std::ffi::CStr;
use std::sync::Mutex;

pub(super) type PermissionCallback = Box<dyn FnOnce(MediaPermission) + Send>;

/// Standard public `AVCaptureSessionPreset*` symbols ordered from smallest to largest.
const PRESET_LADDER: [(u32, u32, &CStr); 5] = [
    (352, 288, c"AVCaptureSessionPreset352x288"),
    (640, 480, c"AVCaptureSessionPreset640x480"),
    (1280, 720, c"AVCaptureSessionPreset1280x720"),
    (1920, 1080, c"AVCaptureSessionPreset1920x1080"),
    (3840, 2160, c"AVCaptureSessionPreset3840x2160"),
];

/// Maps a raw `AVAuthorizationStatus` (`NSInteger`) to [`MediaPermission`].
pub(super) const fn map_authorization_status(raw: isize) -> MediaPermission {
    match raw {
        3 => MediaPermission::Granted,
        2 => MediaPermission::Denied,
        1 => MediaPermission::Restricted,
        // `0` (`NotDetermined`) and any unrecognized status.
        _ => MediaPermission::Undetermined,
    }
}

/// Maps a raw `AVCaptureDevicePosition` (`NSInteger`) plus whether the device type is external
/// (USB / continuity) to [`CameraPosition`].
pub(super) const fn map_device_position(raw: isize, is_external: bool) -> CameraPosition {
    match raw {
        2 => CameraPosition::Front,
        1 => CameraPosition::Back,
        _ if is_external => CameraPosition::External,
        _ => CameraPosition::Unknown,
    }
}

/// Returns `true` when an `Info.plist` usage-description string is present and non-blank.
///
/// Enforced unconditionally before every `requestAccessForMediaType:` call and before starting
/// camera capture on Apple platforms; missing `NSBundle.mainBundle` lookups or non-`.app`/`.appex`
/// paths never bypass this check.
pub(super) fn is_valid_usage_description(value: Option<&str>) -> bool {
    value.is_some_and(|text| !text.trim().is_empty())
}

/// Invokes a permission callback at most once while catching panics so unwinding never crosses
/// the Objective-C completion-handler boundary.
pub(super) fn invoke_permission_callback(
    callback: &Mutex<Option<PermissionCallback>>,
    granted: bool,
) {
    if let Some(callback) = lock(callback).take() {
        let perm = if granted {
            MediaPermission::Granted
        } else {
            MediaPermission::Denied
        };
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || callback(perm))).ok();
    }
}

/// Maps a public `AVFoundationErrorDomain` (`AVError`) numeric code to [`CameraError`].
pub(super) fn classify_av_error_code(code: isize, message: String) -> CameraError {
    match code {
        // `AVErrorApplicationIsNotAuthorized` (-11836),
        // `AVErrorApplicationIsNotAuthorizedToUseDevice` (-11852).
        -11836 | -11852 => CameraError::PermissionDenied(message),
        // `AVErrorDeviceWasDisconnected` (-11808), `AVErrorDeviceNotConnected` (-11814).
        -11808 | -11814 => CameraError::DeviceNotFound(message),
        // `AVErrorDeviceAlreadyUsedByAnotherSession` (-11804),
        // `AVErrorDeviceInUseByAnotherApplication` (-11815),
        // `AVErrorDeviceLockedForConfigurationByAnotherProcess` (-11817).
        -11804 | -11815 | -11817 => CameraError::Busy(message),
        _ => CameraError::Backend(message),
    }
}

/// Returns the first CoreVideo pixel format in `preferred` present in `available`.
pub(super) fn select_supported_pixel_format(preferred: &[u32], available: &[u32]) -> Option<u32> {
    preferred
        .iter()
        .copied()
        .find(|fmt| available.contains(fmt))
}

/// Ranks standard `AVCaptureSessionPreset*` symbol names by proximity to `(width, height)`.
///
/// Returns `None` when neither dimension was requested so the session keeps its default preset.
pub(super) fn session_preset_candidates(
    width: Option<u32>,
    height: Option<u32>,
) -> Option<[&'static CStr; 5]> {
    if width.is_none() && height.is_none() {
        return None;
    }
    let mut ordered = PRESET_LADDER;
    ordered.sort_by_key(|&(pw, ph, _)| {
        let (dist, fits) = match (width, height) {
            (Some(w), Some(h)) => (
                u64::from(pw.abs_diff(w)) + u64::from(ph.abs_diff(h)),
                pw >= w && ph >= h,
            ),
            (Some(w), None) => (u64::from(pw.abs_diff(w)), pw >= w),
            (None, Some(h)) => (u64::from(ph.abs_diff(h)), ph >= h),
            (None, None) => (0, true),
        };
        (dist, !fits, pw)
    });
    Some([
        ordered[0].2,
        ordered[1].2,
        ordered[2].2,
        ordered[3].2,
        ordered[4].2,
    ])
}

#[cfg(any(
    all(target_os = "macos", feature = "macos-media"),
    all(target_os = "ios", feature = "ios-media")
))]
#[allow(unsafe_code)]
pub(super) mod imp {
    use super::{
        PermissionCallback, invoke_permission_callback, is_valid_usage_description,
        map_authorization_status, map_device_position,
    };
    use crate::camera::{CameraDevice, MediaPermission, clean_device_string};
    use rune_objc::av_foundation::{
        AVCaptureDevice, AVCaptureDeviceDiscoverySession, AVCaptureDevicePosition, AVMediaTypeVideo,
    };
    use rune_objc::foundation::{NSArray, NSBundle, NSError, NSString};
    use rune_objc::{
        AnyObject, BOOL, Class, RcBlock, Retained, Sel, autoreleasepool, from_objc_bool,
        lookup_class, msg_send,
    };
    use std::ffi::{CStr, c_char, c_void};
    use std::sync::Mutex;

    pub(in crate::camera) const IS_SUPPORTED: bool = true;

    /// Darwin `RTLD_DEFAULT` pseudo-handle from `<dlfcn.h>`.
    const RTLD_DEFAULT: *mut c_void = -2isize as *mut c_void;

    // SAFETY: `dlsym` is provided by Darwin `libSystem` (`<dlfcn.h>`) with the standard C ABI
    // signature `void *dlsym(void *handle, const char *symbol)`.
    unsafe extern "C" {
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }

    const BUILTIN_DEVICE_TYPES: &[&CStr] = &[
        // Available on macOS 10.15+ and iOS 10.0+.
        c"AVCaptureDeviceTypeBuiltInWideAngleCamera",
        // iOS-only built-in camera types (unavailable on native macOS).
        #[cfg(target_os = "ios")]
        c"AVCaptureDeviceTypeBuiltInUltraWideCamera",
        #[cfg(target_os = "ios")]
        c"AVCaptureDeviceTypeBuiltInTelephotoCamera",
        #[cfg(target_os = "ios")]
        c"AVCaptureDeviceTypeBuiltInTrueDepthCamera",
        #[cfg(target_os = "ios")]
        c"AVCaptureDeviceTypeBuiltInDualCamera",
        #[cfg(target_os = "ios")]
        c"AVCaptureDeviceTypeBuiltInDualWideCamera",
        #[cfg(target_os = "ios")]
        c"AVCaptureDeviceTypeBuiltInTripleCamera",
        // macOS 13.0+ only (unavailable on iOS).
        #[cfg(target_os = "macos")]
        c"AVCaptureDeviceTypeDeskViewCamera",
    ];

    pub(super) fn video_media_type() -> Option<NSString> {
        // SAFETY: `AVMediaTypeVideo` is an immutable process-lifetime AVFoundation `NSString *`.
        unsafe { NSString::retain_ptr(AVMediaTypeVideo) }
    }

    /// Resolves an exported Apple `NSString * const` symbol by name.
    pub(super) fn lookup_nsstring_symbol(symbol: &CStr) -> Option<NSString> {
        // SAFETY: `RTLD_DEFAULT` searches already-linked frameworks (including `AVFoundation`)
        // and `symbol` is a static NUL-terminated C string.
        let sym = unsafe { dlsym(RTLD_DEFAULT, symbol.as_ptr()) };
        if sym.is_null() {
            return None;
        }
        // SAFETY: Every caller passes an immutable `NSString * const` global symbol name.
        let ptr = unsafe { *sym.cast::<*const AnyObject>() };
        // SAFETY: `ptr` is null or a live toll-free bridged `NSString *`.
        unsafe { NSString::retain_ptr(ptr) }
    }

    pub(super) fn responds_to_cls(cls: &Class, selector: Sel) -> bool {
        // SAFETY: `cls` is a live Objective-C class; `+respondsToSelector:` is standard.
        let ok: BOOL = unsafe { msg_send![cls, respondsToSelector: selector] };
        from_objc_bool(ok)
    }

    pub(super) fn responds_to_obj(obj: *mut AnyObject, selector: Sel) -> bool {
        if obj.is_null() {
            return false;
        }
        // SAFETY: Caller passes a valid non-null Objective-C instance pointer.
        let ok: BOOL = unsafe { msg_send![obj, respondsToSelector: selector] };
        from_objc_bool(ok)
    }

    pub(super) fn error_description(error: &NSError, fallback: &str) -> String {
        let text = error.localized_description().to_string_utf8();
        let trimmed = text.trim();
        if trimmed.is_empty() {
            fallback.to_owned()
        } else {
            trimmed.to_owned()
        }
    }

    fn read_usage_description() -> Option<String> {
        let bundle_cls = lookup_class(c"NSBundle")?;
        // SAFETY: `+[NSBundle mainBundle]` returns null or the live singleton `NSBundle *`.
        let raw: *mut NSBundle = unsafe { msg_send![bundle_cls, mainBundle] };
        // SAFETY: `raw` is null or the live `NSBundle` singleton.
        let bundle = unsafe { Retained::retain_raw(raw) }?;
        let key = NSString::from_str("NSCameraUsageDescription");
        let value = bundle.object_for_info_dictionary_key(&key)?;
        let ns_string_cls = lookup_class(c"NSString")?;
        // SAFETY: `value` is a live `Info.plist` object and `ns_string_cls` is `NSString`.
        let is_string: BOOL = unsafe { msg_send![&*value, isKindOfClass: ns_string_cls] };
        if !from_objc_bool(is_string) {
            return None;
        }
        // SAFETY: `value` is non-null and confirmed to be an `NSString` via `isKindOfClass:`.
        Some(unsafe { NSString::read_ptr(value.as_ptr().cast_const()) })
    }

    pub(super) fn has_usage_description() -> bool {
        autoreleasepool(|| is_valid_usage_description(read_usage_description().as_deref()))
    }

    pub(in crate::camera) fn permission() -> MediaPermission {
        if lookup_class(c"AVCaptureDevice").is_none() {
            return MediaPermission::Restricted;
        }
        let Some(video) = video_media_type() else {
            return MediaPermission::Restricted;
        };
        // SAFETY: `AVCaptureDevice` is loaded and `video` is `AVMediaTypeVideo`.
        let status = unsafe { AVCaptureDevice::authorization_status(&video) };
        map_authorization_status(status.0)
    }

    pub(in crate::camera) fn request_permission(callback: PermissionCallback) {
        if !has_usage_description() {
            if cfg!(debug_assertions) {
                eprintln!(
                    "rune: Info.plist is missing a non-empty NSCameraUsageDescription; \
                     refusing to prompt for camera access"
                );
            }
            callback(MediaPermission::Denied);
            return;
        }
        let current = permission();
        if current != MediaPermission::Undetermined {
            callback(current);
            return;
        }
        let Some(video) = video_media_type() else {
            callback(current);
            return;
        };
        let slot = Mutex::new(Some(callback));
        let block = RcBlock::new(move |granted: BOOL| {
            invoke_permission_callback(&slot, from_objc_bool(granted));
        });
        // SAFETY: `video` is `AVMediaTypeVideo` and `block` captures only `'static` `Send + Sync`
        // state copied by AVFoundation for `requestAccessForMediaType:completionHandler:`.
        unsafe { AVCaptureDevice::request_access(&video, &block) };
    }

    pub(in crate::camera) fn list_devices() -> Vec<CameraDevice> {
        autoreleasepool(|| {
            if lookup_class(c"AVCaptureDevice").is_none()
                || lookup_class(c"AVCaptureDeviceDiscoverySession").is_none()
            {
                return Vec::new();
            }
            let Some(video) = video_media_type() else {
                return Vec::new();
            };

            let default_id = AVCaptureDevice::default_device_with_media_type(&video)
                .and_then(|dev| dev.unique_id())
                .map(|id| clean_device_string(&id.to_string_utf8()))
                .filter(|id| !id.is_empty());

            let mut device_types = Vec::with_capacity(BUILTIN_DEVICE_TYPES.len() + 2);
            let mut external_types = Vec::with_capacity(2);
            for &sym in BUILTIN_DEVICE_TYPES {
                if let Some(ty) = lookup_nsstring_symbol(sym) {
                    device_types.push(ty);
                }
            }
            // Prefer macOS 14+ / iOS 17+ `AVCaptureDeviceTypeExternal`.
            let external = lookup_nsstring_symbol(c"AVCaptureDeviceTypeExternal");
            // Fall back to `AVCaptureDeviceTypeExternalUnknown` on older macOS runtimes
            // (macOS 10.15–14.0 only; unavailable on iOS).
            #[cfg(target_os = "macos")]
            let external =
                external.or_else(|| lookup_nsstring_symbol(c"AVCaptureDeviceTypeExternalUnknown"));
            if let Some(ty) = external {
                external_types.push(ty.clone());
                device_types.push(ty);
            }
            // Available on macOS 14+ and iOS 17+; probed dynamically for older deployment floors.
            if let Some(ty) = lookup_nsstring_symbol(c"AVCaptureDeviceTypeContinuityCamera") {
                external_types.push(ty.clone());
                device_types.push(ty);
            }
            if device_types.is_empty() {
                return Vec::new();
            }

            let ptrs: Vec<*const AnyObject> =
                device_types.iter().map(NSString::as_objc_ptr).collect();
            // SAFETY: Every pointer in `ptrs` points to a live owned `NSString` in `device_types`.
            let types_array = unsafe { NSArray::from_ptrs(&ptrs) };
            let Some(session) = AVCaptureDeviceDiscoverySession::with_device_types(
                &types_array,
                Some(&video),
                AVCaptureDevicePosition::Unspecified,
            ) else {
                return Vec::new();
            };
            let Some(found) = session.devices() else {
                return Vec::new();
            };

            let count = found.count();
            let mut out = Vec::with_capacity(count);
            for idx in 0..count {
                let Some(obj) = found.object_at_index(idx) else {
                    continue;
                };
                // SAFETY: `-[AVCaptureDeviceDiscoverySession devices]` contains `AVCaptureDevice` instances.
                let dev = unsafe { obj.cast::<AVCaptureDevice>() };
                let Some(id) = dev
                    .unique_id()
                    .map(|s| clean_device_string(&s.to_string_utf8()))
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let name = dev
                    .localized_name()
                    .map(|s| s.to_string_utf8())
                    .unwrap_or_default();
                let is_external = dev
                    .device_type()
                    .is_some_and(|dt| external_types.iter().any(|ext| *ext == dt));
                let position = map_device_position(dev.position().0, is_external);
                let is_default = default_id.as_deref() == Some(id.as_str());
                out.push(CameraDevice::new(id, name, is_default, position));
            }
            out
        })
    }
}

#[cfg(any(
    all(target_os = "macos", feature = "macos-media"),
    all(target_os = "ios", feature = "ios-media")
))]
pub(super) use imp::{IS_SUPPORTED, list_devices, permission, request_permission};
#[cfg(any(
    all(target_os = "macos", feature = "macos-media"),
    all(target_os = "ios", feature = "ios-media")
))]
pub(super) use stream::{AppleSession, start};
