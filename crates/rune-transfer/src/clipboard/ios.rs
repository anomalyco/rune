//! iOS clipboard backend backed by `UIPasteboard.generalPasteboard`.
//!
//! Form preparation ([`prepare_write`], [`prepare_offer`]), UTI-to-MIME mapping
//! ([`map_pasteboard_types`]), read-back assembly ([`assemble_content`]), and `changeCount`
//! conversion ([`change_count_to_revision`]) are pure Rust so host tests verify every form
//! off-device on every target.
//!
//! **iOS 16+ paste privacy:** `revision()` reads `UIPasteboard.changeCount` and
//! `available_formats()` reads `UIPasteboard.pasteboardTypes` — both are metadata-only and never
//! trigger the iOS 16+ paste permission banner. Pasteboard contents are read ONLY on explicit
//! paste or read requests, never during background secret-hold checks (`revision_only_unchanged`
//! returns `true`), and secrets are written with `UIPasteboardOptionLocalOnly` and
//! `UIPasteboardOptionExpirationDate` so Universal Clipboard never syncs them and iOS expires
//! them even while backgrounded.

use super::offer::{
    ClipboardOffer, MIME_HTML, MIME_PNG, MIME_RTF, MIME_TEXT_PLAIN, MIME_TEXT_UTF8,
    normalize_offered_types,
};
use super::*;

pub(super) const UTI_UTF8_PLAIN_TEXT: &str = "public.utf8-plain-text";
pub(super) const UTI_HTML: &str = "public.html";
pub(super) const UTI_RTF: &str = "public.rtf";
pub(super) const UTI_PNG: &str = "public.png";

/// Converts UIKit's signed `UIPasteboard.changeCount` (`NSInteger`) into a Rune clipboard
/// revision. Negative values (invalid/unavailable) map to `None`.
#[inline]
pub(super) fn change_count_to_revision(change_count: isize) -> Option<u64> {
    u64::try_from(change_count).ok()
}

/// One typed entry placed into a `UIPasteboard` item dictionary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum IosItemValue {
    /// Stored as `NSString` (for `public.utf8-plain-text` so `UIPasteboard.string` works cleanly).
    String(String),
    /// Stored as `NSData` (HTML, RTF, PNG, or custom MIME bytes).
    Data(Vec<u8>),
}

/// Complete, atomic `setItems:options:` write plan for `UIPasteboard.generalPasteboard`.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct IosWritePlan {
    pub(super) entries: Vec<(String, IosItemValue)>,
    /// Maps to `UIPasteboardOptionLocalOnly = @YES` (suppresses Universal Clipboard sync).
    pub(super) local_only: bool,
    /// Maps to `UIPasteboardOptionExpirationDate = [NSDate dateWithTimeIntervalSinceNow:secs]`.
    pub(super) expiration_secs: Option<f64>,
}

fn utf8_html_bytes(html: &str) -> Vec<u8> {
    match super::html::declare_utf8(html) {
        std::borrow::Cow::Borrowed(s) => s.as_bytes().to_vec(),
        std::borrow::Cow::Owned(s) => s.into_bytes(),
    }
}

/// Builds an atomic `UIPasteboard` write plan from a [`ClipboardWrite`].
///
/// Secrets always write plain text only with `local_only = true` and `expiration_secs` matching
/// `clear_after` so no HTML/RTF/image lingers beside a password and Universal Clipboard never
/// propagates it. A files-only write errors instead of wiping the pasteboard with empty text.
pub(super) fn prepare_write(copy: &ClipboardWrite) -> Result<IosWritePlan, String> {
    let content = &copy.content;
    if copy.is_secret() {
        let expiration_secs = copy
            .clear_after
            .map(|d| d.as_secs_f64())
            .filter(|s| s.is_finite() && *s >= 0.0);
        return Ok(IosWritePlan {
            entries: vec![(
                UTI_UTF8_PLAIN_TEXT.to_owned(),
                IosItemValue::String(content.text().to_owned()),
            )],
            local_only: true,
            expiration_secs,
        });
    }

    let mut entries = Vec::new();
    let has_other_supported = content.html().is_some()
        || content.rtf().is_some()
        || content.image().is_some()
        || content.custom_types().next().is_some();

    if !content.text().is_empty() || (!has_other_supported && content.files().is_empty()) {
        entries.push((
            UTI_UTF8_PLAIN_TEXT.to_owned(),
            IosItemValue::String(content.text().to_owned()),
        ));
    }
    if let Some(html) = content.html() {
        entries.push((
            UTI_HTML.to_owned(),
            IosItemValue::Data(utf8_html_bytes(html)),
        ));
    }
    if let Some(rtf) = content.rtf() {
        entries.push((
            UTI_RTF.to_owned(),
            IosItemValue::Data(rtf.as_bytes().to_vec()),
        ));
    }
    if let Some(image) = content.image() {
        entries.push((
            UTI_PNG.to_owned(),
            IosItemValue::Data(image.png().to_vec()),
        ));
    }
    for (mime, bytes) in content.custom_types() {
        entries.push((mime.to_owned(), IosItemValue::Data(bytes.to_vec())));
    }
    if entries.is_empty() {
        return Err("iOS clipboard does not support local file paths".into());
    }
    Ok(IosWritePlan {
        entries,
        local_only: false,
        expiration_secs: None,
    })
}

/// Builds an atomic `UIPasteboard` write plan from a multi-format [`ClipboardOffer`].
pub(super) fn prepare_offer(offer: &ClipboardOffer, secret: bool) -> Result<IosWritePlan, String> {
    if secret {
        let text = offer
            .resolve_text()
            .ok_or_else(|| "secret clipboard offer contained no plain text".to_string())?;
        return Ok(IosWritePlan {
            entries: vec![(UTI_UTF8_PLAIN_TEXT.to_owned(), IosItemValue::String(text))],
            local_only: true,
            expiration_secs: None,
        });
    }

    let formats = offer.formats();
    let mut entries = Vec::with_capacity(formats.len());
    let mut wrote_text = false;
    for mime in formats {
        let Some(bytes) = offer.resolve(mime) else { continue };
        if mime.eq_ignore_ascii_case(MIME_TEXT_UTF8) || mime.eq_ignore_ascii_case(MIME_TEXT_PLAIN) {
            if !wrote_text && let Ok(text) = String::from_utf8(bytes) {
                entries.push((UTI_UTF8_PLAIN_TEXT.to_owned(), IosItemValue::String(text)));
                wrote_text = true;
            }
        } else if mime.eq_ignore_ascii_case(MIME_HTML) {
            if let Ok(html) = std::str::from_utf8(&bytes) {
                entries.push((
                    UTI_HTML.to_owned(),
                    IosItemValue::Data(utf8_html_bytes(html)),
                ));
            }
        } else if mime.eq_ignore_ascii_case(MIME_RTF) || mime.eq_ignore_ascii_case("application/rtf") {
            entries.push((UTI_RTF.to_owned(), IosItemValue::Data(bytes)));
        } else if mime.eq_ignore_ascii_case(MIME_PNG) {
            entries.push((UTI_PNG.to_owned(), IosItemValue::Data(bytes)));
        } else {
            entries.push((mime.to_owned(), IosItemValue::Data(bytes)));
        }
    }
    if entries.is_empty() {
        return Err("clipboard offer contained no writable formats".into());
    }
    Ok(IosWritePlan {
        entries,
        local_only: false,
        expiration_secs: None,
    })
}

/// Maps UIKit pasteboard type identifiers (UTIs or custom MIME strings) to canonical Rune MIME
/// names, preserving first-seen order and deduplicating.
pub(super) fn map_pasteboard_types(types: impl IntoIterator<Item = String>) -> Vec<String> {
    let mapped = types.into_iter().map(|ty| super::mime::apple_uti_to_mime(&ty));
    normalize_offered_types(mapped)
}

/// Returns raw `public.png` bytes untouched when they carry a valid PNG header within
/// [`MAX_IMAGE_BYTES`] and [`valid_image_size`], rejects byte-oversized or dimension-oversized
/// `public.png` payloads without invoking UIKit decoding, and falls back to `fallback_uiimage_png`
/// (`UIPasteboard.image` -> `UIImagePNGRepresentation`) only when `public.png` is absent, empty,
/// or holds non-PNG bytes within [`MAX_IMAGE_BYTES`] (such as JPEG). Any fallback PNG is also
/// validated through [`content::inspect_png_header`] before being returned.
pub(super) fn resolve_png_bytes(
    raw_public_png: Option<&[u8]>,
    fallback_uiimage_png: impl FnOnce() -> Option<Vec<u8>>,
) -> Option<Vec<u8>> {
    if let Some(bytes) = raw_public_png {
        if bytes.len() > MAX_IMAGE_BYTES {
            return None;
        }
        match content::inspect_png_header(bytes) {
            content::PngHeader::Valid(_) => return Some(bytes.to_vec()),
            content::PngHeader::Oversized => return None,
            content::PngHeader::NotPng => {}
        }
    }
    fallback_uiimage_png()
        .filter(|png| matches!(content::inspect_png_header(png), content::PngHeader::Valid(_)))
}

/// Assembles a [`ClipboardContent`] from raw forms read from `UIPasteboard`, sharing the
/// rich-text and image caps with every other backend (`ClipboardContent::from_read_forms`).
pub(super) fn assemble_content(
    text: Option<String>,
    html: Option<String>,
    rtf: Option<String>,
    png: Option<Vec<u8>>,
    offered_types: Vec<String>,
) -> Option<ClipboardContent> {
    ClipboardContent::from_read_forms(ReadForms {
        text: text.map(Zeroizing::new),
        html,
        rtf,
        png,
        offered_types,
        ..ReadForms::default()
    })
}

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod uikit {
    use std::ptr;

    use rune_objc::foundation::{NSArray, NSData, NSDate, NSDictionary, NSNumber};
    use rune_objc::{
        AnyObject, BOOL, NSString, Retained, autoreleasepool, class, from_objc_bool, lookup_class,
        msg_send,
    };

    use super::super::offer::MAX_FORMAT_BYTES;
    use super::*;

    #[link(name = "UIKit", kind = "framework")]
    unsafe extern "C" {
        static UIPasteboardOptionLocalOnly: *const AnyObject;
        static UIPasteboardOptionExpirationDate: *const AnyObject;
        fn UIImagePNGRepresentation(image: *mut AnyObject) -> *mut NSData;
    }

    fn general_pasteboard() -> Option<Retained<AnyObject>> {
        let cls = lookup_class(c"UIPasteboard")?;
        // SAFETY: `+[UIPasteboard generalPasteboard]` is a standard thread-safe UIKit class method
        // returning an unowned/autoreleased `UIPasteboard *` or nil.
        let raw: *mut AnyObject = unsafe { msg_send![cls, generalPasteboard] };
        // SAFETY: `raw` is null or a valid `UIPasteboard` instance; retain for owned return.
        unsafe { Retained::retain_raw(raw) }
    }

    fn read_revision(pb: &AnyObject) -> Option<u64> {
        // SAFETY: `changeCount` is a metadata-only `NSInteger` property (no iOS 16+ banner).
        let count: isize = unsafe { msg_send![pb, changeCount] };
        change_count_to_revision(count)
    }

    pub(in super::super) fn revision() -> Option<u64> {
        autoreleasepool(|| {
            let pb = general_pasteboard()?;
            read_revision(&pb)
        })
    }

    pub(in super::super) struct IosBoard;

    pub(in super::super) fn open() -> Option<IosBoard> {
        autoreleasepool(|| general_pasteboard().map(|_| IosBoard))
    }

    fn write_plan(pb: &AnyObject, plan: &IosWritePlan) -> Result<(), String> {
        let mut owned_keys: Vec<NSString> = Vec::with_capacity(plan.entries.len());
        let mut owned_vals: Vec<Retained<AnyObject>> = Vec::with_capacity(plan.entries.len());
        for (ty, val) in &plan.entries {
            owned_keys.push(NSString::from_str(ty));
            let obj: Retained<AnyObject> = match val {
                IosItemValue::String(s) => NSString::from_str(s).into_retained(),
                IosItemValue::Data(bytes) => {
                    let data = NSData::with_bytes(bytes);
                    // SAFETY: `NSData` is a valid Objective-C object subtype of `AnyObject`.
                    unsafe { data.cast::<AnyObject>() }
                }
            };
            owned_vals.push(obj);
        }
        let key_ptrs: Vec<*const AnyObject> =
            owned_keys.iter().map(NSString::as_objc_ptr).collect();
        let val_ptrs: Vec<*const AnyObject> =
            owned_vals.iter().map(|v| v.as_ptr().cast_const()).collect();
        // SAFETY: every key is a live `NSString` (conforming to `NSCopying`) and every value is a
        // live `NSString` or `NSData` kept alive until after `from_pairs` returns.
        let item = unsafe { NSDictionary::from_pairs(&key_ptrs, &val_ptrs) };
        // SAFETY: `item` is a live, non-null `NSDictionary` retained by the new `NSArray`.
        let items = unsafe { NSArray::from_ptrs(&[item.as_objc_ptr().cast_const()]) };

        let mut opt_keys: Vec<*const AnyObject> = Vec::new();
        let mut opt_owned: Vec<Retained<AnyObject>> = Vec::new();
        if plan.local_only {
            // SAFETY: `UIPasteboardOptionLocalOnly` is an immutable UIKit `NSString * const` static.
            let opt_key = unsafe { UIPasteboardOptionLocalOnly };
            if !opt_key.is_null() {
                let yes = NSNumber::new_bool(true);
                opt_keys.push(opt_key);
                // SAFETY: `NSNumber` is a valid Objective-C object subtype of `AnyObject`.
                opt_owned.push(unsafe { yes.cast::<AnyObject>() });
            }
        }
        if let Some(secs) = plan.expiration_secs {
            // SAFETY: `UIPasteboardOptionExpirationDate` is an immutable UIKit `NSString * const` static.
            let opt_key = unsafe { UIPasteboardOptionExpirationDate };
            if !opt_key.is_null() {
                let date = NSDate::with_time_interval_since_now(secs);
                opt_keys.push(opt_key);
                // SAFETY: `NSDate` is a valid Objective-C object subtype of `AnyObject`.
                opt_owned.push(unsafe { date.cast::<AnyObject>() });
            }
        }
        let opt_vals: Vec<*const AnyObject> =
            opt_owned.iter().map(|v| v.as_ptr().cast_const()).collect();
        let options = if opt_keys.is_empty() {
            NSDictionary::new()
        } else {
            // SAFETY: every key is a non-null UIKit `NSString *` constant and every value is a
            // live `NSNumber` or `NSDate` kept alive until after `from_pairs` returns.
            unsafe { NSDictionary::from_pairs(&opt_keys, &opt_vals) }
        };

        // SAFETY: `pb` is a live `UIPasteboard`; `items` and `options` are valid Foundation collections.
        unsafe {
            let (): () = msg_send![pb, setItems: items.as_ptr(), options: options.as_ptr()];
        }
        Ok(())
    }

    fn clear_pasteboard(pb: &AnyObject) -> Result<(), String> {
        let empty_items = NSArray::new();
        let empty_opts = NSDictionary::new();
        // SAFETY: clearing via empty `items` array replaces the pasteboard and bumps `changeCount`.
        unsafe {
            let (): () =
                msg_send![pb, setItems: empty_items.as_ptr(), options: empty_opts.as_ptr()];
        }
        Ok(())
    }

    fn read_data_for_type(pb: &AnyObject, ty: &str, max_bytes: usize) -> Option<Vec<u8>> {
        let ns_ty = NSString::from_str(ty);
        // SAFETY: `dataForPasteboardType:` returns an unowned/autoreleased `NSData *` or `nil`.
        let raw: *mut NSData = unsafe { msg_send![pb, dataForPasteboardType: ns_ty.as_objc_ptr()] };
        // SAFETY: `raw` is null or a valid `NSData` instance; retain before reading.
        if let Some(data) = unsafe { Retained::retain_raw(raw) } {
            if !data.is_empty() && data.len() <= max_bytes {
                return Some(data.to_vec());
            }
            return None;
        }
        // Fallback for items stored as `NSString` under a pasteboard type.
        // SAFETY: `valueForPasteboardType:` returns an unowned/autoreleased object or `nil`;
        // class is checked via `isKindOfClass:` before reading as `NSString`.
        let raw_val: *mut AnyObject =
            unsafe { msg_send![pb, valueForPasteboardType: ns_ty.as_objc_ptr()] };
        if !raw_val.is_null() {
            // SAFETY: `raw_val` is a valid non-null Objective-C object; `class!(NSString)` is loaded.
            let is_str: BOOL =
                unsafe { msg_send![raw_val, isKindOfClass: ptr::from_ref(class!(NSString))] };
            if from_objc_bool(is_str) {
                // SAFETY: `raw_val` was verified to be an `NSString` instance above.
                let bytes = unsafe { NSString::read_ptr(raw_val.cast_const()) }.into_bytes();
                if !bytes.is_empty() && bytes.len() <= max_bytes {
                    return Some(bytes);
                }
            }
        }
        None
    }

    fn read_text(pb: &AnyObject) -> Option<String> {
        // SAFETY: `UIPasteboard.string` returns an unowned/autoreleased `NSString *` or `nil`.
        let raw: *const AnyObject = unsafe { msg_send![pb, string] };
        // SAFETY: `raw` is null or a valid `NSString *` alive in the enclosing `autoreleasepool`.
        if let Some(s) = unsafe { NSString::retain_ptr(raw) } {
            return Some(s.to_string_utf8());
        }
        read_data_for_type(pb, UTI_UTF8_PLAIN_TEXT, MAX_FORMAT_BYTES)
            .and_then(|b| String::from_utf8(b).ok())
    }

    fn read_png(pb: &AnyObject) -> Option<Vec<u8>> {
        let ns_ty = NSString::from_str(UTI_PNG);
        // SAFETY: `dataForPasteboardType:` returns an unowned/autoreleased `NSData *` or `nil`.
        let raw: *mut NSData = unsafe { msg_send![pb, dataForPasteboardType: ns_ty.as_objc_ptr()] };
        // SAFETY: `raw` is null or a valid `NSData` instance; retain before reading.
        let retained = unsafe { Retained::retain_raw(raw) };
        let raw_slice = retained.as_deref().map(|d| {
            // SAFETY: `d` is alive and unmutated while `resolve_png_bytes` inspects it.
            unsafe { d.as_bytes() }
        });
        resolve_png_bytes(raw_slice, || {
            // SAFETY: `hasImages` is a metadata-only `BOOL` property on `UIPasteboard`.
            let has_images: BOOL = unsafe { msg_send![pb, hasImages] };
            if !from_objc_bool(has_images) {
                return None;
            }
            // SAFETY: `image` returns an autoreleased `UIImage *` or `nil` inside this autoreleasepool.
            let img_raw: *mut AnyObject = unsafe { msg_send![pb, image] };
            // SAFETY: `img_raw` is null or a valid `UIImage` instance.
            let img = unsafe { Retained::retain_raw(img_raw) }?;
            // SAFETY: `img` is a live retained `UIImage`; `UIImagePNGRepresentation` returns null or
            // an autoreleased `NSData *` in the enclosing `autoreleasepool`.
            let data_ptr = unsafe { UIImagePNGRepresentation(img.as_ptr()) };
            if data_ptr.is_null() {
                return None;
            }
            // SAFETY: non-null `NSData *` autoreleased in the enclosing `autoreleasepool`.
            let data: &NSData = unsafe { &*data_ptr };
            // SAFETY: `data` is alive and unmutated in the enclosing `autoreleasepool`.
            let bytes = unsafe { data.as_bytes() };
            matches!(content::inspect_png_header(bytes), content::PngHeader::Valid(_))
                .then(|| bytes.to_vec())
        })
    }

    fn read_available_formats(pb: &AnyObject) -> Vec<String> {
        // SAFETY: `pasteboardTypes` is a metadata-only `NSArray<NSString *> *` property (no iOS 16+ banner).
        let raw: *mut NSArray = unsafe { msg_send![pb, pasteboardTypes] };
        // SAFETY: `raw` is null or a valid `NSArray` of `NSString` instances.
        let Some(types) = (unsafe { Retained::retain_raw(raw) }) else {
            return Vec::new();
        };
        let cls = class!(NSString);
        let mut out = Vec::with_capacity(types.count());
        for entry in types.to_vec() {
            // SAFETY: `entry` is a live Objective-C object from `pasteboardTypes`.
            let is_str: BOOL = unsafe { msg_send![&entry, isKindOfClass: ptr::from_ref(cls)] };
            if from_objc_bool(is_str) {
                // SAFETY: `entry` was verified to be an `NSString` instance above.
                out.push(unsafe { NSString::read_ptr(entry.as_ptr().cast_const()) });
            }
        }
        map_pasteboard_types(out)
    }

    fn read_content(pb: &AnyObject, all: bool) -> Option<ClipboardContent> {
        let text = read_text(pb);
        let html = read_data_for_type(pb, UTI_HTML, html::MAX_RICH_BYTES).map(|b| {
            String::from_utf8(b)
                .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
        });
        let rtf = read_data_for_type(pb, UTI_RTF, html::MAX_RICH_BYTES)
            .map(|b| String::from_utf8_lossy(&b).into_owned());
        let png = if all { read_png(pb) } else { None };
        let offered = if all { read_available_formats(pb) } else { Vec::new() };
        assemble_content(text, html, rtf, png, offered)
    }

    /// Reads `UIPasteboard.generalPasteboard` synchronously on the calling UIKit main thread
    /// inside an autorelease pool while UIKit's user-initiated paste authorization is active so
    /// iOS 16+ suppresses the "Allow Paste" alert.
    pub(in super::super) fn read_paste_sync(forms: Forms) -> (Option<ClipboardContent>, Option<u64>) {
        autoreleasepool(|| {
            let Some(pb) = general_pasteboard() else {
                return (None, None);
            };
            let rev_before = read_revision(&pb);
            let content = match forms {
                Forms::Text => read_text(&pb).map(|t| ClipboardContent::from(Zeroizing::new(t))),
                Forms::Rich => read_content(&pb, false),
                Forms::All => read_content(&pb, true),
            };
            let rev_after = read_revision(&pb);
            let rev = (rev_before == rev_after).then_some(rev_after).flatten();
            (content, rev)
        })
    }

    impl Backend for IosBoard {
        fn write(&mut self, copy: &ClipboardWrite) -> Result<(), String> {
            let plan = prepare_write(copy)?;
            autoreleasepool(|| {
                let pb = general_pasteboard()
                    .ok_or_else(|| "UIPasteboard unavailable".to_string())?;
                write_plan(&pb, &plan)
            })
        }

        fn write_offer(&mut self, offer: &ClipboardOffer, secret: bool) -> Result<(), String> {
            let plan = prepare_offer(offer, secret)?;
            autoreleasepool(|| {
                let pb = general_pasteboard()
                    .ok_or_else(|| "UIPasteboard unavailable".to_string())?;
                write_plan(&pb, &plan)
            })
        }

        fn text(&mut self) -> Option<Zeroizing<String>> {
            autoreleasepool(|| {
                let pb = general_pasteboard()?;
                read_text(&pb).map(Zeroizing::new)
            })
        }

        fn content(&mut self, all: bool) -> Option<ClipboardContent> {
            autoreleasepool(|| {
                let pb = general_pasteboard()?;
                read_content(&pb, all)
            })
        }

        fn available_formats(&mut self) -> Vec<String> {
            autoreleasepool(|| {
                general_pasteboard()
                    .map(|pb| read_available_formats(&pb))
                    .unwrap_or_default()
            })
        }

        fn read_format(&mut self, mime: &str) -> Option<Vec<u8>> {
            autoreleasepool(|| {
                let pb = general_pasteboard()?;
                if let Some(exact) = read_data_for_type(&pb, mime, MAX_FORMAT_BYTES) {
                    return Some(exact);
                }
                if mime.eq_ignore_ascii_case(MIME_TEXT_UTF8)
                    || mime.eq_ignore_ascii_case(MIME_TEXT_PLAIN)
                {
                    return read_text(&pb).map(String::into_bytes);
                }
                if mime.eq_ignore_ascii_case(MIME_HTML) {
                    return read_data_for_type(&pb, UTI_HTML, MAX_FORMAT_BYTES);
                }
                if mime.eq_ignore_ascii_case(MIME_RTF)
                    || mime.eq_ignore_ascii_case("application/rtf")
                {
                    return read_data_for_type(&pb, UTI_RTF, MAX_FORMAT_BYTES);
                }
                if mime.eq_ignore_ascii_case(MIME_PNG) {
                    return read_png(&pb);
                }
                None
            })
        }

        fn revision(&self) -> Option<u64> {
            revision()
        }

        fn revision_only_unchanged(&self) -> bool {
            true
        }

        fn clear(&mut self) -> Result<(), String> {
            autoreleasepool(|| {
                let pb = general_pasteboard()
                    .ok_or_else(|| "UIPasteboard unavailable".to_string())?;
                clear_pasteboard(&pb)
            })
        }
    }
}
#[cfg(target_os = "ios")]
pub(super) use uikit::{open, read_paste_sync, revision};
