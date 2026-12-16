//! macOS Uniform Type Identifier (UTI) <-> MIME mapping for custom clipboard formats.
//!
//! Mirrors `drag_out::macos::uti`: uses Apple's `UniformTypeIdentifiers` `UTType` API when
//! available, falling back to CoreServices `UTTypeCreatePreferredIdentifierForTag` and
//! `UTTypeCopyPreferredTagWithClass` so unregistered custom MIME types receive deterministic
//! `dyn.*` pasteboard UTIs and map back to lowercase MIME names on read.

use rune_objc::app_kit::NSPasteboardType;
use rune_objc::{
    AnyObject, CFString, CfRef, NSString, Retained, autoreleasepool, lookup_class, msg_send,
};

use super::super::mime::{MIME_TEXT_PLAIN, apple_uti_to_mime, charset, media_type};

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    static kUTTagClassMIMEType: *const CFString;
    static kUTTypeData: *const CFString;
    fn UTTypeCreatePreferredIdentifierForTag(
        in_tag_class: *const CFString,
        in_tag: *const CFString,
        in_conforming_to_uti: *const CFString,
    ) -> *mut CFString;
    fn UTTypeCopyPreferredTagWithClass(
        in_uti: *const CFString,
        in_tag_class: *const CFString,
    ) -> *mut CFString;
}

/// Returns whether `s` is a syntactically valid reverse-DNS Apple UTI (`com.example.foo`,
/// `org.nspasteboard.*`, `public.*`, `dyn.*`): at least two non-empty `.`-separated segments
/// composed of Apple's permitted ASCII UTI characters (`A-Z`, `a-z`, `0-9`, `-`).
fn is_valid_apple_uti(s: &str) -> bool {
    s.contains('.')
        && s.split('.').all(|seg| {
            !seg.is_empty()
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

/// Returns whether `s` is a valid RFC 6838 §4.2 restricted type/subtype name: 1..=127 ASCII
/// bytes, starting with an ASCII alphanumeric and continuing with `A-Z`, `a-z`, `0-9`, or
/// `! # $ & - ^ _ . +`.
fn is_rfc6838_name(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.len() > 127 || !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    bytes[1..].iter().all(|&b| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'!' | b'#' | b'$' | b'&' | b'-' | b'^' | b'_' | b'.' | b'+'
            )
    })
}

/// Returns whether `s` is a valid RFC 6838 `type/subtype` media type (without `;` parameters).
fn is_valid_mime_media_type(s: &str) -> bool {
    let Some((ty, subtype)) = s.split_once('/') else {
        return false;
    };
    is_rfc6838_name(ty) && is_rfc6838_name(subtype)
}

/// Returns whether `format` is a `text/plain` MIME type advertising a non-UTF-8 charset (for
/// example `text/plain;charset=iso-8859-1` or `text/plain;charset=utf-16`).
///
/// Matches `mime::is_plain_text`: non-UTF-8 `text/plain` bytes are not interchangeable with
/// UTF-8 `public.plain-text` / `public.utf8-plain-text` and must not collapse onto them.
pub(super) fn is_non_utf8_text_plain(format: &str) -> bool {
    media_type(format).eq_ignore_ascii_case(MIME_TEXT_PLAIN)
        && charset(format).is_some_and(|cs| !cs.eq_ignore_ascii_case("utf-8"))
}

/// Maps a custom clipboard format name to an AppKit `NSPasteboardType` (Apple UTI).
///
/// - Trims ASCII whitespace.
/// - Passes syntactically valid reverse-DNS Apple UTIs without `/` (such as
///   `com.example.rune-offered-only` or `org.nspasteboard.*`) through verbatim.
/// - Strips RFC 2045 `;...` parameters via `media_type`, validates RFC 6838 `type/subtype`
///   syntax, rejects non-UTF-8 `text/plain` charsets so they do not alias onto UTF-8
///   `public.plain-text`, and resolves the lowercased media type through `UniformTypeIdentifiers`
///   `UTType` conforming to `public.data` (falling back to CoreServices
///   `UTTypeCreatePreferredIdentifierForTag`).
/// - Returns `None` for names that are neither a valid Apple UTI nor a mappable MIME type.
pub(super) fn custom_format_to_uti(format: &str) -> Option<NSPasteboardType> {
    let trimmed = format.trim_ascii();
    if trimmed.is_empty() {
        return None;
    }
    if !trimmed.contains('/') {
        return is_valid_apple_uti(trimmed).then(|| NSString::from_str(trimmed));
    }
    let base = media_type(trimmed);
    if !is_valid_mime_media_type(base) || is_non_utf8_text_plain(trimmed) {
        return None;
    }
    let lower = base.to_ascii_lowercase();
    mime_to_uti_uttype(&lower).or_else(|| mime_to_uti_core_services(&lower))
}

/// Returns the lowercased MIME tag attached to `uti` via `UTType.preferredMIMEType` (falling
/// back to CoreServices `UTTypeCopyPreferredTagWithClass`), without applying Rune's synthetic
/// `apple_uti_to_mime` aliases.
pub(super) fn uti_preferred_mime(uti: &str) -> Option<String> {
    if uti.is_empty() {
        return None;
    }
    uti_to_mime_uttype(uti).or_else(|| uti_to_mime_core_services(uti))
}

/// Maps a macOS pasteboard UTI to its Rune clipboard format name.
///
/// Standard Apple UTIs map through [`apple_uti_to_mime`] first so canonical aliases (such as
/// `public.utf8-plain-text` -> `text/plain;charset=utf-8` and raster image UTIs -> `image/png`)
/// stay consistent across Apple backends. Otherwise queries `UTType::typeWithIdentifier:` ->
/// `preferredMIMEType` (with CoreServices `UTTypeCopyPreferredTagWithClass` fallback), returning
/// the lowercased MIME type for `dyn.*` and registered MIME-tagged UTIs, or `uti` unchanged for
/// reverse-DNS UTIs that carry no MIME tag.
pub(super) fn uti_to_mime(uti: &str) -> String {
    if uti.is_empty() {
        return String::new();
    }
    let mapped = apple_uti_to_mime(uti);
    if mapped != uti {
        return mapped;
    }
    uti_preferred_mime(uti).unwrap_or(mapped)
}

fn mime_to_uti_uttype(mime: &str) -> Option<NSPasteboardType> {
    let cls = lookup_class(c"UTType")?;
    autoreleasepool(|| {
        let ns_mime = NSString::from_str(mime);
        let data_id = NSString::from_str("public.data");
        // SAFETY: `UTType` is Apple's `UniformTypeIdentifiers` class; `typeWithIdentifier:` and
        // `typeWithMIMEType:conformingToType:` return an autoreleased `UTType *` or nil,
        // `identifier` returns an `NSString *`, and `autoreleasepool` bounds temporaries.
        unsafe {
            let data_type_raw: *mut AnyObject =
                msg_send![cls, typeWithIdentifier: data_id.as_objc_ptr()];
            let data_type = Retained::retain_raw(data_type_raw);
            let data_type_ptr = data_type
                .as_ref()
                .map_or(std::ptr::null(), |d| d.as_ptr().cast_const());
            let ut_raw: *mut AnyObject = msg_send![
                cls,
                typeWithMIMEType: ns_mime.as_objc_ptr(),
                conformingToType: data_type_ptr
            ];
            let ut = Retained::retain_raw(ut_raw)?;
            let id_raw: *const AnyObject = msg_send![&ut, identifier];
            let id = NSString::retain_ptr(id_raw)?;
            (!id.is_empty()).then_some(id)
        }
    })
}

fn mime_to_uti_core_services(mime: &str) -> Option<NSPasteboardType> {
    let tag = CFString::from_str(mime);
    // SAFETY: `kUTTagClassMIMEType` and `kUTTypeData` are immutable CoreServices statics;
    // `UTTypeCreatePreferredIdentifierForTag` follows the Create Rule, returning either null or
    // a +1 retained `CFString` which `CfRef` releases on drop.
    let uti = unsafe {
        let raw = UTTypeCreatePreferredIdentifierForTag(
            kUTTagClassMIMEType,
            tag.as_ptr(),
            kUTTypeData,
        );
        CfRef::from_create_rule(raw.cast_const())?
    };
    (uti.utf16_len() > 0).then(|| NSString::from_cf(uti))
}

fn uti_to_mime_uttype(uti: &str) -> Option<String> {
    let cls = lookup_class(c"UTType")?;
    autoreleasepool(|| {
        let ns_id = NSString::from_str(uti);
        // SAFETY: `UTType` is Apple's `UniformTypeIdentifiers` class; `typeWithIdentifier:`
        // returns an autoreleased `UTType *` or nil, `preferredMIMEType` returns a nullable
        // `NSString *`, and `autoreleasepool` bounds temporaries.
        let mime = unsafe {
            let ut_raw: *mut AnyObject = msg_send![cls, typeWithIdentifier: ns_id.as_objc_ptr()];
            let ut = Retained::retain_raw(ut_raw)?;
            let mime_raw: *const AnyObject = msg_send![&ut, preferredMIMEType];
            NSString::retain_ptr(mime_raw)?
        };
        let s = mime.to_string_utf8();
        (!s.is_empty()).then(|| s.to_ascii_lowercase())
    })
}

fn uti_to_mime_core_services(uti: &str) -> Option<String> {
    let cf_uti = CFString::from_str(uti);
    // SAFETY: `kUTTagClassMIMEType` is an immutable CoreServices static;
    // `UTTypeCopyPreferredTagWithClass` follows the Copy Rule, returning either null or a +1
    // retained `CFString` which `CfRef` releases on drop.
    let tag = unsafe {
        let raw = UTTypeCopyPreferredTagWithClass(cf_uti.as_ptr(), kUTTagClassMIMEType);
        CfRef::from_create_rule(raw.cast_const())?
    };
    let s = tag.to_string_utf8();
    (!s.is_empty()).then(|| s.to_ascii_lowercase())
}

/// Synthesizes a dynamic UTI via CoreServices with an explicit conforming supertype (or none),
/// used by tests to exercise external apps' `dyn.*` UTIs whose supertype differs from
/// `public.data`.
#[cfg(test)]
pub(super) fn mime_to_uti_conforming_to(
    mime: &str,
    conforming_to: Option<&str>,
) -> Option<NSPasteboardType> {
    let tag = CFString::from_str(mime);
    let supertype = conforming_to.map(CFString::from_str);
    let supertype_ptr = supertype.as_ref().map_or(std::ptr::null(), CfRef::as_ptr);
    // SAFETY: `kUTTagClassMIMEType` is an immutable CoreServices static, `tag` and optional
    // `supertype` outlive the FFI call (nullable `in_conforming_to_uti` is documented by Apple),
    // and `UTTypeCreatePreferredIdentifierForTag` returns null or a +1 retained `CFString`
    // released by `CfRef` on drop.
    let uti = unsafe {
        let raw = UTTypeCreatePreferredIdentifierForTag(
            kUTTagClassMIMEType,
            tag.as_ptr(),
            supertype_ptr,
        );
        CfRef::from_create_rule(raw.cast_const())?
    };
    (uti.utf16_len() > 0).then(|| NSString::from_cf(uti))
}
