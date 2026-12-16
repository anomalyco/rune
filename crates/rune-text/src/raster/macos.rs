//! macOS glyph rasterization: CoreGraphics' smoothing pipeline, reproduced.

pub(crate) mod smoothing;

/// Whether the user lets text smooth: false only when `AppleFontSmoothing` reads 0 for this app
/// (its own domain or the global one), as AppKit, SwiftUI and GPUI read it. A string counts as
/// its number, as `NSUserDefaults` reads one.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub(super) fn smoothing_allowed_by_user() -> bool {
    use rune_objc::cf::{CFNumberGetTypeID, CFStringGetTypeID, CFStringRef, CFTypeRef};
    use rune_objc::{CFNumber, CFString, CFType, CfRef};

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFPreferencesCurrentApplication: CFStringRef;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C-unwind" {
        fn CFPreferencesCopyAppValue(key: CFStringRef, application_id: CFStringRef) -> CFTypeRef;
    }

    let key = CFString::from_str("AppleFontSmoothing");
    // SAFETY: `key` is a live `CFString`, `kCFPreferencesCurrentApplication` is a constant
    // CoreFoundation exports for the life of the process, and `CFPreferencesCopyAppValue`
    // returns null or a `+1` retained object per the Copy Rule.
    let value = unsafe {
        let raw = CFPreferencesCopyAppValue(key.as_ptr(), kCFPreferencesCurrentApplication);
        CfRef::from_create_rule(raw.cast::<CFType>())
    };
    let Some(value) = value else { return true };
    let ty = value.type_id();
    // SAFETY: `CFNumberGetTypeID` and `CFStringGetTypeID` are always safe to call.
    let (number_ty, string_ty) = unsafe { (CFNumberGetTypeID(), CFStringGetTypeID()) };
    let level = if ty == number_ty {
        // SAFETY: `value.type_id()` matched `CFNumberGetTypeID()`.
        unsafe { value.cast::<CFNumber>() }.to_i64()
    } else if ty == string_ty {
        // SAFETY: `value.type_id()` matched `CFStringGetTypeID()`.
        unsafe { value.cast::<CFString>() }.to_string_utf8().trim().parse::<i64>().ok()
    } else {
        None
    };
    level != Some(0)
}
