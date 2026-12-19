//! Apple (macOS and iOS) camera permission and device enumeration via `AVCaptureDevice` and
//! `AVCaptureDeviceDiscoverySession` (`rune-objc`).
//!
//! Uses only public AVFoundation symbols. OS-version-dependent `AVCaptureDeviceType*` string
//! constants are resolved at runtime via `dlsym(RTLD_DEFAULT, ...)` so builds targeting older
//! deployment floors (such as iOS 15) never hard-link symbols introduced in later SDKs.

use super::{CameraPosition, MediaPermission};
use crate::lock::lock;
use std::sync::Mutex;

pub(super) type PermissionCallback = Box<dyn FnOnce(MediaPermission) + Send>;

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
/// Enforced unconditionally before every `requestAccessForMediaType:` call on Apple platforms;
/// missing `NSBundle.mainBundle` lookups or non-`.app`/`.appex` paths never bypass this check.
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

#[cfg(any(
    all(target_os = "macos", feature = "macos-media"),
    all(target_os = "ios", feature = "ios-media")
))]
#[allow(unsafe_code)]
mod imp {
    use super::{
        PermissionCallback, invoke_permission_callback, is_valid_usage_description,
        map_authorization_status, map_device_position,
    };
    use crate::camera::{CameraDevice, MediaPermission, clean_device_string};
    use rune_objc::av_foundation::{
        AVCaptureDevice, AVCaptureDeviceDiscoverySession, AVCaptureDevicePosition,
        AVMediaTypeVideo,
    };
    use rune_objc::foundation::{NSArray, NSBundle, NSString};
    use rune_objc::{
        AnyObject, BOOL, RcBlock, Retained, autoreleasepool, from_objc_bool, lookup_class,
        msg_send,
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

    fn video_media_type() -> Option<NSString> {
        // SAFETY: `AVMediaTypeVideo` is an immutable process-lifetime AVFoundation `NSString *`.
        unsafe { NSString::retain_ptr(AVMediaTypeVideo) }
    }

    /// Resolves an exported AVFoundation `NSString * const` device-type constant by name.
    fn lookup_device_type(symbol: &CStr) -> Option<NSString> {
        // SAFETY: `RTLD_DEFAULT` searches already-linked frameworks (including `AVFoundation`)
        // and `symbol` is a static NUL-terminated C string.
        let sym = unsafe { dlsym(RTLD_DEFAULT, symbol.as_ptr()) };
        if sym.is_null() {
            return None;
        }
        // SAFETY: Every `AVCaptureDeviceType*` symbol is an immutable `NSString * const` global.
        let ptr = unsafe { *sym.cast::<*const AnyObject>() };
        // SAFETY: `ptr` is null or a live toll-free bridged `NSString *`.
        unsafe { NSString::retain_ptr(ptr) }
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

    fn has_usage_description() -> bool {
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
                if let Some(ty) = lookup_device_type(sym) {
                    device_types.push(ty);
                }
            }
            // Prefer macOS 14+ / iOS 17+ `AVCaptureDeviceTypeExternal`.
            let external = lookup_device_type(c"AVCaptureDeviceTypeExternal");
            // Fall back to `AVCaptureDeviceTypeExternalUnknown` on older macOS runtimes
            // (macOS 10.15–14.0 only; unavailable on iOS).
            #[cfg(target_os = "macos")]
            let external =
                external.or_else(|| lookup_device_type(c"AVCaptureDeviceTypeExternalUnknown"));
            if let Some(ty) = external {
                external_types.push(ty.clone());
                device_types.push(ty);
            }
            // Available on macOS 14+ and iOS 17+; probed dynamically for older deployment floors.
            if let Some(ty) = lookup_device_type(c"AVCaptureDeviceTypeContinuityCamera") {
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
