//! macOS privacy permission mapping and native backend.
//!
//! `AVFoundation.framework` is loaded lazily via `libc::dlopen` so enabling `desktop-shell` does
//! not force-link `AVFoundation` into non-media builds.

use super::{Permission, PermissionStatus};

/// Maps an `AVAuthorizationStatus` (`NSInteger`) raw value to [`PermissionStatus`].
pub(super) const fn map_av_authorization_status(raw: isize) -> PermissionStatus {
    match raw {
        0 => PermissionStatus::NotDetermined,
        1 => PermissionStatus::Restricted,
        2 => PermissionStatus::Denied,
        3 => PermissionStatus::Granted,
        _ => PermissionStatus::Unsupported,
    }
}

/// Returns the macOS `Info.plist` usage-description key required before requesting `permission`
/// from a `.app` bundle via `AVCaptureDevice`.
pub(super) const fn usage_description_key(permission: Permission) -> Option<&'static str> {
    match permission {
        Permission::Microphone => Some("NSMicrophoneUsageDescription"),
        Permission::Camera => Some("NSCameraUsageDescription"),
        Permission::Accessibility | Permission::ScreenRecording | Permission::InputMonitoring => {
            None
        }
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub(super) mod live {
    use std::ffi::{CStr, c_void};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::{Mutex, OnceLock};

    use rune_objc::foundation::{NSBundle, NSDictionary, NSNumber};
    use rune_objc::{
        AnyObject, BOOL, Class, NSInteger, NSString, RcBlock, Retained, autoreleasepool,
        from_objc_bool, lookup_class, msg_send,
    };

    use super::{map_av_authorization_status, usage_description_key};
    use crate::privacy::{Permission, PermissionStatus};

    type Callback = Box<dyn FnOnce(PermissionStatus) + Send>;

    const AVFOUNDATION_PATH: &CStr =
        c"/System/Library/Frameworks/AVFoundation.framework/AVFoundation";

    // SAFETY: Standard macOS Accessibility symbols in `ApplicationServices.framework`.
    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrusted() -> u8;
        fn AXIsProcessTrustedWithOptions(options: *const AnyObject) -> u8;
        static kAXTrustedCheckOptionPrompt: *const AnyObject;
    }

    // SAFETY: Standard macOS 10.15+ TCC preflight/request symbols in `CoreGraphics.framework`.
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGPreflightScreenCaptureAccess() -> u8;
        fn CGRequestScreenCaptureAccess() -> u8;
        fn CGPreflightListenEventAccess() -> u8;
        fn CGRequestListenEventAccess() -> u8;
    }

    struct AvFoundation {
        capture_device_cls: &'static Class,
        audio_media_type: String,
        video_media_type: String,
    }

    static AV_FOUNDATION: OnceLock<Option<AvFoundation>> = OnceLock::new();

    unsafe fn read_nsstring_symbol(handle: *mut c_void, name: &CStr) -> Option<String> {
        // SAFETY: `handle` came from a live `dlopen` call and `name` is a NUL-terminated C string.
        let sym = unsafe { libc::dlsym(handle, name.as_ptr()) };
        if sym.is_null() {
            return None;
        }
        // SAFETY: `AVMediaTypeAudio` and `AVMediaTypeVideo` are exported as constant
        // `NSString * const` globals for the lifetime of `AVFoundation.framework`.
        let str_ptr: *const AnyObject = unsafe { *sym.cast::<*const AnyObject>() };
        if str_ptr.is_null() {
            return None;
        }
        // SAFETY: `str_ptr` is a non-null `NSString *` valid for the process lifetime.
        Some(unsafe { NSString::read_ptr(str_ptr) })
    }

    fn load_av_foundation() -> Option<&'static AvFoundation> {
        AV_FOUNDATION
            .get_or_init(|| {
                // SAFETY: Loads Apple's system `AVFoundation.framework` once for the process. The
                // handle is intentionally never `dlclose`d because registered Objective-C classes
                // remain live for the process lifetime.
                let handle = unsafe {
                    libc::dlopen(
                        AVFOUNDATION_PATH.as_ptr(),
                        libc::RTLD_LAZY | libc::RTLD_LOCAL,
                    )
                };
                if handle.is_null() {
                    return None;
                }
                let capture_device_cls = lookup_class(c"AVCaptureDevice")?;
                let (audio_media_type, video_media_type) = autoreleasepool(|| {
                    // SAFETY: `handle` is the non-null `AVFoundation.framework` handle above.
                    unsafe {
                        (
                            read_nsstring_symbol(handle, c"AVMediaTypeAudio"),
                            read_nsstring_symbol(handle, c"AVMediaTypeVideo"),
                        )
                    }
                });
                Some(AvFoundation {
                    capture_device_cls,
                    audio_media_type: audio_media_type?,
                    video_media_type: video_media_type?,
                })
            })
            .as_ref()
    }

    fn bool_status(granted: bool) -> PermissionStatus {
        if granted {
            PermissionStatus::Granted
        } else {
            PermissionStatus::Denied
        }
    }

    fn media_type_for(av: &AvFoundation, permission: Permission) -> Option<&str> {
        match permission {
            Permission::Microphone => Some(av.audio_media_type.as_str()),
            Permission::Camera => Some(av.video_media_type.as_str()),
            Permission::Accessibility
            | Permission::ScreenRecording
            | Permission::InputMonitoring => None,
        }
    }

    fn status_media(permission: Permission) -> PermissionStatus {
        let Some(av) = load_av_foundation() else {
            return PermissionStatus::Unsupported;
        };
        let Some(media_str) = media_type_for(av, permission) else {
            return PermissionStatus::Unsupported;
        };
        autoreleasepool(|| {
            let media = NSString::from_str(media_str);
            // SAFETY: `av.capture_device_cls` is `AVCaptureDevice` and `media` is
            // `AVMediaTypeAudio` or `AVMediaTypeVideo`.
            let raw: NSInteger = unsafe {
                msg_send![av.capture_device_cls, authorizationStatusForMediaType: media.as_objc_ptr()]
            };
            map_av_authorization_status(raw)
        })
    }

    fn has_usage_description(key: &str) -> bool {
        autoreleasepool(|| {
            let Some(bundle_cls) = lookup_class(c"NSBundle") else {
                return true;
            };
            // SAFETY: `+[NSBundle mainBundle]` returns null or the process-lifetime singleton.
            let raw: *mut NSBundle = unsafe { msg_send![bundle_cls, mainBundle] };
            // SAFETY: `raw` is null or the live `NSBundle` singleton.
            let Some(bundle) = (unsafe { Retained::retain_raw(raw) }) else {
                return true;
            };
            if !bundle.bundle_path().to_string_utf8().ends_with(".app") {
                return true;
            }
            bundle
                .object_for_info_dictionary_key(&NSString::from_str(key))
                .is_some()
        })
    }

    fn request_accessibility() -> bool {
        autoreleasepool(|| {
            // SAFETY: `kAXTrustedCheckOptionPrompt` is a process-lifetime `CFStringRef` constant
            // exported by `ApplicationServices.framework`.
            let key = unsafe { kAXTrustedCheckOptionPrompt };
            if key.is_null() {
                // SAFETY: `AXIsProcessTrusted` takes no arguments and returns a `Boolean`.
                return unsafe { AXIsProcessTrusted() } != 0;
            }
            let prompt = NSNumber::new_bool(true);
            // SAFETY: `key` is a valid non-null `CFStringRef` (toll-free bridged `NSString`
            // conforming to `NSCopying`) and `prompt` is a live `NSNumber`.
            let options =
                unsafe { NSDictionary::from_pairs(&[key], &[prompt.as_objc_ptr().cast_const()]) };
            // SAFETY: `options` is a valid `NSDictionary` toll-free bridged to `CFDictionaryRef`.
            unsafe { AXIsProcessTrustedWithOptions(options.as_objc_ptr().cast_const()) != 0 }
        })
    }

    fn invoke_once(slot: &Mutex<Option<Callback>>, granted: bool) {
        let callback = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(callback) = callback {
            let status = bool_status(granted);
            catch_unwind(AssertUnwindSafe(move || callback(status))).ok();
        }
    }

    pub(in crate::privacy) fn status(permission: Permission) -> PermissionStatus {
        match permission {
            // SAFETY: `AXIsProcessTrusted` never prompts and returns a `Boolean`.
            Permission::Accessibility => bool_status(unsafe { AXIsProcessTrusted() } != 0),
            Permission::ScreenRecording => {
                // SAFETY: `CGPreflightScreenCaptureAccess` takes no arguments and returns `bool`.
                bool_status(unsafe { CGPreflightScreenCaptureAccess() } != 0)
            }
            Permission::InputMonitoring => {
                // SAFETY: `CGPreflightListenEventAccess` takes no arguments and returns `bool`.
                bool_status(unsafe { CGPreflightListenEventAccess() } != 0)
            }
            Permission::Microphone | Permission::Camera => status_media(permission),
        }
    }

    pub(in crate::privacy) fn request(permission: Permission, callback: Callback) {
        match permission {
            Permission::Accessibility => callback(bool_status(request_accessibility())),
            Permission::ScreenRecording => {
                // SAFETY: `CGRequestScreenCaptureAccess` takes no arguments and returns `bool`.
                callback(bool_status(unsafe { CGRequestScreenCaptureAccess() } != 0));
            }
            Permission::InputMonitoring => {
                // SAFETY: `CGRequestListenEventAccess` takes no arguments and returns `bool`.
                callback(bool_status(unsafe { CGRequestListenEventAccess() } != 0));
            }
            Permission::Microphone | Permission::Camera => {
                if let Some(key) = usage_description_key(permission)
                    && !has_usage_description(key)
                {
                    callback(PermissionStatus::Denied);
                    return;
                }
                let current = status_media(permission);
                if current != PermissionStatus::NotDetermined {
                    callback(current);
                    return;
                }
                let Some(av) = load_av_foundation() else {
                    callback(PermissionStatus::Unsupported);
                    return;
                };
                let Some(media_str) = media_type_for(av, permission) else {
                    callback(PermissionStatus::Unsupported);
                    return;
                };
                let slot = Mutex::new(Some(callback));
                let block: RcBlock<dyn Fn(BOOL) + 'static> = RcBlock::new(move |granted: BOOL| {
                    invoke_once(&slot, from_objc_bool(granted));
                });
                autoreleasepool(|| {
                    let media = NSString::from_str(media_str);
                    // SAFETY: `av.capture_device_cls` is `AVCaptureDevice`, `media` is
                    // `AVMediaTypeAudio` or `AVMediaTypeVideo`, and `block` is a `'static`
                    // `Send + Sync` completion block copied by AVFoundation.
                    unsafe {
                        let (): () = msg_send![
                            av.capture_device_cls,
                            requestAccessForMediaType: media.as_objc_ptr(),
                            completionHandler: block.as_ptr()
                        ];
                    }
                });
            }
        }
    }
}
