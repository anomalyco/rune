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

/// Returns `true` when an `Info.plist` usage-description string is present and contains at least
/// one non-whitespace Unicode scalar.
///
/// The macOS backend verifies `isKindOfClass:[NSString class]` before reading the value so
/// non-`NSString` `Info.plist` entries (such as booleans, numbers, arrays, or dictionaries) are
/// rejected alongside missing, empty, or whitespace-only strings before calling TCC.
pub(super) fn is_valid_usage_description(val: Option<&str>) -> bool {
    val.is_some_and(|s| !s.trim().is_empty())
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

    use super::{is_valid_usage_description, map_av_authorization_status, usage_description_key};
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

    const COREGRAPHICS_PATH: &CStr =
        c"/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics";

    type CgAccessFn = unsafe extern "C" fn() -> bool;

    struct CoreGraphicsTcc {
        preflight_screen_capture: Option<CgAccessFn>,
        request_screen_capture: Option<CgAccessFn>,
        preflight_listen_event: Option<CgAccessFn>,
        request_listen_event: Option<CgAccessFn>,
    }

    static CORE_GRAPHICS_TCC: OnceLock<CoreGraphicsTcc> = OnceLock::new();

    /// Resolves a macOS 10.15+ CoreGraphics TCC function returning C `bool` from `handle`.
    ///
    /// # Safety
    /// `handle` must be `libc::RTLD_DEFAULT` or a `CoreGraphics.framework` handle kept open for
    /// the process lifetime, and `name` must name a C function with signature `bool fn(void)`.
    unsafe fn lookup_cg_access_fn(handle: *mut c_void, name: &'static CStr) -> Option<CgAccessFn> {
        // SAFETY: `handle` is `libc::RTLD_DEFAULT` or a retained `CoreGraphics.framework` handle,
        // and `name` is a static NUL-terminated C string.
        let sym = unsafe { libc::dlsym(handle, name.as_ptr()) };
        if sym.is_null() {
            return None;
        }
        // SAFETY: Caller guarantees `name` exports a C function with ABI `bool fn(void)` whose
        // defining image stays loaded for the process lifetime; `sym` is non-null.
        Some(unsafe { std::mem::transmute::<*mut c_void, CgAccessFn>(sym) })
    }

    fn load_core_graphics_tcc() -> &'static CoreGraphicsTcc {
        CORE_GRAPHICS_TCC.get_or_init(|| {
            const NAMES: [&CStr; 4] = [
                c"CGPreflightScreenCaptureAccess",
                c"CGRequestScreenCaptureAccess",
                c"CGPreflightListenEventAccess",
                c"CGRequestListenEventAccess",
            ];
            // SAFETY: `libc::RTLD_DEFAULT` searches loaded images; all four symbols (added in
            // macOS 10.15) have C signature `bool fn(void)` in `CoreGraphics.framework`.
            let mut syms =
                NAMES.map(|name| unsafe { lookup_cg_access_fn(libc::RTLD_DEFAULT, name) });
            if syms.iter().any(Option::is_none) {
                // SAFETY: Static NUL-terminated Apple system framework path; `RTLD_LAZY |
                // RTLD_LOCAL` loads CoreGraphics once and the handle is intentionally never
                // `dlclose`d so resolved function pointers stay valid for the process lifetime.
                let handle = unsafe {
                    libc::dlopen(
                        COREGRAPHICS_PATH.as_ptr(),
                        libc::RTLD_LAZY | libc::RTLD_LOCAL,
                    )
                };
                if !handle.is_null() {
                    for (slot, name) in syms.iter_mut().zip(NAMES) {
                        if slot.is_none() {
                            // SAFETY: `handle` is a non-null retained `CoreGraphics.framework`
                            // handle and each symbol has C signature `bool fn(void)`.
                            *slot = unsafe { lookup_cg_access_fn(handle, name) };
                        }
                    }
                }
            }
            CoreGraphicsTcc {
                preflight_screen_capture: syms[0],
                request_screen_capture: syms[1],
                preflight_listen_event: syms[2],
                request_listen_event: syms[3],
            }
        })
    }

    fn call_cg_access(func: Option<CgAccessFn>) -> PermissionStatus {
        match func {
            // SAFETY: `func` was resolved from `CoreGraphics.framework` with C signature
            // `bool fn(void)` and accepts no arguments.
            Some(f) => bool_status(unsafe { f() }),
            None => PermissionStatus::Unsupported,
        }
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
            let Some(value) = bundle.object_for_info_dictionary_key(&NSString::from_str(key))
            else {
                return false;
            };
            let Some(ns_string_cls) = lookup_class(c"NSString") else {
                return false;
            };
            // SAFETY: `value` is a live retained Objective-C object from `Info.plist` and
            // `ns_string_cls` is the registered `NSString` class; `isKindOfClass:` returns `BOOL`.
            let is_string: BOOL = unsafe { msg_send![&*value, isKindOfClass: ns_string_cls] };
            if !from_objc_bool(is_string) {
                return false;
            }
            // SAFETY: `value` is non-null (`Retained<AnyObject>`) and was confirmed to be an
            // `NSString` (toll-free bridged with `CFStringRef`) via `isKindOfClass:` above.
            let text = unsafe { NSString::read_ptr(value.as_ptr().cast_const()) };
            is_valid_usage_description(Some(text.as_str()))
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
                call_cg_access(load_core_graphics_tcc().preflight_screen_capture)
            }
            Permission::InputMonitoring => {
                call_cg_access(load_core_graphics_tcc().preflight_listen_event)
            }
            Permission::Microphone | Permission::Camera => status_media(permission),
        }
    }

    pub(in crate::privacy) fn request(permission: Permission, callback: Callback) {
        match permission {
            Permission::Accessibility => callback(bool_status(request_accessibility())),
            Permission::ScreenRecording => {
                callback(call_cg_access(
                    load_core_graphics_tcc().request_screen_capture,
                ));
            }
            Permission::InputMonitoring => {
                callback(call_cg_access(
                    load_core_graphics_tcc().request_listen_event,
                ));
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
