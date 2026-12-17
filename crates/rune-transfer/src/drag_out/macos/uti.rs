use rune_objc::app_kit::NSPasteboardType;
use rune_objc::{
    AnyObject, CFString, CfRef, NSString, Retained, autoreleasepool, lookup_class, msg_send,
};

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
pub(super) fn mime_to_uti(mime: &str) -> Option<NSPasteboardType> {
    tag_to_uti(UtiTagKind::Mime, mime)
}

/// Converts a filename extension to a macOS Uniform Type Identifier (UTI) conforming to
/// `public.data`.
pub(super) fn ext_to_uti(ext: &str) -> Option<NSPasteboardType> {
    tag_to_uti(UtiTagKind::Extension, ext)
}

fn tag_to_uti(kind: UtiTagKind, value: &str) -> Option<NSPasteboardType> {
    tag_to_uti_uttype(kind, value).or_else(|| tag_to_uti_core_services(kind, value))
}

fn tag_to_uti_uttype(kind: UtiTagKind, value: &str) -> Option<NSPasteboardType> {
    let cls = lookup_class(c"UTType")?;
    autoreleasepool(|| {
        let ns_value = NSString::from_str(value);
        let data_id = NSString::from_str("public.data");
        // SAFETY: `UTType` is Apple's `UniformTypeIdentifiers` class; `typeWithIdentifier:`,
        // `typeWithMIMEType:conformingToType:`, and `typeWithFilenameExtension:conformingToType:`
        // return an autoreleased `UTType *` or nil, and `identifier` returns an `NSString *`.
        unsafe {
            let data_type_raw: *mut AnyObject =
                msg_send![cls, typeWithIdentifier: data_id.as_objc_ptr()];
            let data_type = Retained::retain_raw(data_type_raw);
            let data_type_ptr = data_type
                .as_ref()
                .map_or(std::ptr::null(), |d| d.as_ptr().cast_const());
            let ut_raw: *mut AnyObject = match kind {
                UtiTagKind::Mime => msg_send![
                    cls,
                    typeWithMIMEType: ns_value.as_objc_ptr(),
                    conformingToType: data_type_ptr
                ],
                UtiTagKind::Extension => msg_send![
                    cls,
                    typeWithFilenameExtension: ns_value.as_objc_ptr(),
                    conformingToType: data_type_ptr
                ],
            };
            let ut = Retained::retain_raw(ut_raw)?;
            let id_raw: *const AnyObject = msg_send![&ut, identifier];
            let id = NSString::retain_ptr(id_raw)?;
            (!id.is_empty()).then_some(id)
        }
    })
}

fn tag_to_uti_core_services(kind: UtiTagKind, value: &str) -> Option<NSPasteboardType> {
    let tag = CFString::from_str(value);
    // SAFETY: `kUTTagClassMIMEType`, `kUTTagClassFilenameExtension`, and `kUTTypeData` are
    // immutable CoreServices statics; `UTTypeCreatePreferredIdentifierForTag` follows the Create
    // Rule, returning either null or a +1 retained `CFString` which `CfRef` releases on drop.
    let uti = unsafe {
        let tag_class = match kind {
            UtiTagKind::Mime => kUTTagClassMIMEType,
            UtiTagKind::Extension => kUTTagClassFilenameExtension,
        };
        let raw = UTTypeCreatePreferredIdentifierForTag(tag_class, tag.as_ptr(), kUTTypeData);
        CfRef::from_create_rule(raw.cast_const())?
    };
    (uti.utf16_len() > 0).then(|| NSString::from_cf(uti))
}
