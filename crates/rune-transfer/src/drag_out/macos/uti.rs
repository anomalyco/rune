use objc2::{
    msg_send,
    rc::Retained,
    runtime::{AnyClass, AnyObject},
};
use objc2_app_kit::NSPasteboardType;
use objc2_core_foundation::{CFRetained, CFString};
use objc2_foundation::NSString;
use std::ptr::NonNull;

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    static kUTTagClassMIMEType: *const CFString;
    static kUTTagClassFilenameExtension: *const CFString;
    static kUTTypeData: *const CFString;
    fn UTTypeCreatePreferredIdentifierForTag(
        in_tag_class: *const CFString,
        in_tag: *const CFString,
        in_conforming_to_uti: *const CFString,
    ) -> *mut CFString;
}

#[derive(Clone, Copy)]
enum UtiTagKind {
    Mime,
    Extension,
}

/// Converts a MIME type string to a macOS Uniform Type Identifier (UTI) conforming to
/// `public.data`, following Chromium's pasteboard mapping: `UniformTypeIdentifiers`
/// `+[UTType typeWithMIMEType:conformingToType:]` when available, falling back to
/// CoreServices `UTTypeCreatePreferredIdentifierForTag(kUTTagClassMIMEType, ..., kUTTypeData)`
/// so unregistered MIME types still receive a deterministic `dyn.*` UTI.
pub(super) fn mime_to_uti(mime: &str) -> Option<Retained<NSPasteboardType>> {
    tag_to_uti(UtiTagKind::Mime, mime)
}

/// Converts a filename extension to a macOS Uniform Type Identifier (UTI) conforming to
/// `public.data`.
pub(super) fn ext_to_uti(ext: &str) -> Option<Retained<NSPasteboardType>> {
    tag_to_uti(UtiTagKind::Extension, ext)
}

fn tag_to_uti(kind: UtiTagKind, value: &str) -> Option<Retained<NSPasteboardType>> {
    tag_to_uti_uttype(kind, value).or_else(|| tag_to_uti_core_services(kind, value))
}

fn tag_to_uti_uttype(kind: UtiTagKind, value: &str) -> Option<Retained<NSPasteboardType>> {
    let cls = AnyClass::get(c"UTType")?;
    let ns_value = NSString::from_str(value);
    let data_id = NSString::from_str("public.data");
    // SAFETY: `UTType` is Apple's `UniformTypeIdentifiers` class; `typeWithIdentifier:`,
    // `typeWithMIMEType:conformingToType:`, and `typeWithFilenameExtension:conformingToType:`
    // return a `UTType` or nil, and `identifier` returns an `NSString`.
    unsafe {
        let data_type: Option<Retained<AnyObject>> = msg_send![cls, typeWithIdentifier: &*data_id];
        let ut: Option<Retained<AnyObject>> = match kind {
            UtiTagKind::Mime => {
                msg_send![cls, typeWithMIMEType: &*ns_value, conformingToType: data_type.as_deref()]
            }
            UtiTagKind::Extension => {
                msg_send![cls, typeWithFilenameExtension: &*ns_value, conformingToType: data_type.as_deref()]
            }
        };
        let ut = ut?;
        let id: Retained<NSString> = msg_send![&ut, identifier];
        (id.length() > 0).then_some(id)
    }
}

fn tag_to_uti_core_services(kind: UtiTagKind, value: &str) -> Option<Retained<NSPasteboardType>> {
    let tag = CFString::from_str(value);
    // SAFETY: `kUTTagClassMIMEType`, `kUTTagClassFilenameExtension`, and `kUTTypeData` are
    // immutable CoreServices statics; `UTTypeCreatePreferredIdentifierForTag` follows the Create
    // Rule, returning either null or a +1 retained `CFString` which `CFRetained` releases on drop.
    let uti = unsafe {
        let tag_class = match kind {
            UtiTagKind::Mime => kUTTagClassMIMEType,
            UtiTagKind::Extension => kUTTagClassFilenameExtension,
        };
        let raw = UTTypeCreatePreferredIdentifierForTag(
            tag_class,
            (&*tag) as *const CFString,
            kUTTypeData,
        );
        CFRetained::from_raw(NonNull::new(raw)?)
    };
    let s = uti.to_string();
    (!s.is_empty()).then(|| NSString::from_str(&s))
}
