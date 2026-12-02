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
    ClipboardOffer, MIME_HTML, MIME_PNG, MIME_RTF, MIME_TEXT_PLAIN, MIME_TEXT_UTF8, MIME_URI_LIST,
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

/// Browsers and WebKit read pasteboard HTML without a charset declaration as Latin-1; declare
/// UTF-8 at the front when absent (matching `clipboard::macos`).
pub(super) fn declare_utf8(html: &str) -> String {
    let head = &html.as_bytes()[..html.len().min(1024)];
    if head.windows(7).any(|w| w.eq_ignore_ascii_case(b"charset")) {
        return html.to_owned();
    }
    format!("<meta charset=\"utf-8\">{html}")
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
            IosItemValue::Data(declare_utf8(html).into_bytes()),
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

    let mut entries = Vec::new();
    let mut wrote_text = false;
    for mime in offer.formats() {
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
                    IosItemValue::Data(declare_utf8(html).into_bytes()),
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
    let mapped = types.into_iter().map(|ty| match ty.as_str() {
        "public.utf8-plain-text" | "public.plain-text" | "public.text" => MIME_TEXT_UTF8.to_owned(),
        "public.html" => MIME_HTML.to_owned(),
        "public.rtf" => MIME_RTF.to_owned(),
        "public.png" | "public.jpeg" | "public.tiff" | "public.heic" => MIME_PNG.to_owned(),
        "public.file-url" => MIME_URI_LIST.to_owned(),
        _ => ty,
    });
    normalize_offered_types(mapped)
}

/// Assembles a [`ClipboardContent`] from raw forms read from `UIPasteboard`, capping HTML and RTF
/// to `MAX_RICH_BYTES` and validating PNG bytes through [`ClipboardImage::from_png`].
pub(super) fn assemble_content(
    text: Option<String>,
    html: Option<String>,
    rtf: Option<String>,
    png: Option<Vec<u8>>,
    offered_types: Vec<String>,
) -> Option<ClipboardContent> {
    let html = html.filter(|h| !h.is_empty() && h.len() <= html::MAX_RICH_BYTES);
    let rtf = rtf.filter(|r| !r.is_empty() && r.len() <= html::MAX_RICH_BYTES);
    let image = png.and_then(ClipboardImage::from_png);
    if text.is_none() && html.is_none() && rtf.is_none() && image.is_none() {
        return None;
    }
    let mut content = ClipboardContent::from(Zeroizing::new(text.unwrap_or_default()));
    if let Some(html) = html {
        content = content.with_html(html);
    }
    if let Some(rtf) = rtf {
        content = content.with_rtf(rtf);
    }
    if let Some(image) = image {
        content = content.with_image(image);
    }
    if !offered_types.is_empty() {
        content = content.with_offered_types(offered_types);
    }
    Some(content)
}

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod uikit {
    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2::{ClassType, msg_send};
    use objc2_foundation::{NSArray, NSData, NSDictionary, NSString};

    use super::super::offer::MAX_FORMAT_BYTES;
    use super::*;

    #[link(name = "UIKit", kind = "framework")]
    unsafe extern "C" {
        static UIPasteboardOptionLocalOnly: *const NSString;
        static UIPasteboardOptionExpirationDate: *const NSString;
        fn UIImagePNGRepresentation(image: *mut AnyObject) -> *mut NSData;
    }

    fn general_pasteboard() -> Option<Retained<AnyObject>> {
        let cls = AnyClass::get(c"UIPasteboard")?;
        // SAFETY: `+[UIPasteboard generalPasteboard]` is a standard thread-safe UIKit class method.
        unsafe { msg_send![cls, generalPasteboard] }
    }

    pub(in super::super) fn revision() -> Option<u64> {
        autoreleasepool(|_| {
            let pb = general_pasteboard()?;
            // SAFETY: `changeCount` is a metadata-only `NSInteger` property (no iOS 16+ banner).
            let count: isize = unsafe { msg_send![&*pb, changeCount] };
            change_count_to_revision(count)
        })
    }

    pub(in super::super) struct IosBoard;

    pub(in super::super) fn open() -> Option<IosBoard> {
        autoreleasepool(|_| general_pasteboard().map(|_| IosBoard))
    }

    fn write_plan(pb: &AnyObject, plan: &IosWritePlan) -> Result<(), String> {
        autoreleasepool(|_| {
            let mut owned_keys: Vec<Retained<NSString>> = Vec::with_capacity(plan.entries.len());
            let mut owned_vals: Vec<Retained<AnyObject>> = Vec::with_capacity(plan.entries.len());
            for (ty, val) in &plan.entries {
                owned_keys.push(NSString::from_str(ty));
                let obj: Retained<AnyObject> = match val {
                    IosItemValue::String(s) => {
                        let ns = NSString::from_str(s);
                        // SAFETY: `NSString` is a subclass of `NSObject` / `AnyObject`.
                        unsafe { Retained::cast_unchecked(ns) }
                    }
                    IosItemValue::Data(bytes) => {
                        let data = NSData::with_bytes(bytes);
                        // SAFETY: `NSData` is a subclass of `NSObject` / `AnyObject`.
                        unsafe { Retained::cast_unchecked(data) }
                    }
                };
                owned_vals.push(obj);
            }
            let key_refs: Vec<&NSString> = owned_keys.iter().map(|k| &**k).collect();
            let val_refs: Vec<&AnyObject> = owned_vals.iter().map(|v| &**v).collect();
            let item = NSDictionary::from_slices(&key_refs, &val_refs);
            let items = NSArray::from_retained_slice(&[item]);

            let mut opt_keys: Vec<&NSString> = Vec::new();
            let mut opt_owned: Vec<Retained<AnyObject>> = Vec::new();
            if plan.local_only {
                // SAFETY: `UIPasteboardOptionLocalOnly` is an immutable UIKit `NSString * const` static.
                let opt_key = unsafe { UIPasteboardOptionLocalOnly.as_ref() };
                if let (Some(opt_key), Some(num_cls)) = (opt_key, AnyClass::get(c"NSNumber")) {
                    // SAFETY: `+[NSNumber numberWithBool:]` returns a valid Foundation number.
                    let yes: Option<Retained<AnyObject>> =
                        unsafe { msg_send![num_cls, numberWithBool: Bool::YES] };
                    if let Some(yes) = yes {
                        opt_keys.push(opt_key);
                        opt_owned.push(yes);
                    }
                }
            }
            if let Some(secs) = plan.expiration_secs {
                // SAFETY: `UIPasteboardOptionExpirationDate` is an immutable UIKit `NSString * const` static.
                let opt_key = unsafe { UIPasteboardOptionExpirationDate.as_ref() };
                if let (Some(opt_key), Some(date_cls)) = (opt_key, AnyClass::get(c"NSDate")) {
                    // SAFETY: `+[NSDate dateWithTimeIntervalSinceNow:]` returns a valid `NSDate`.
                    let date: Option<Retained<AnyObject>> =
                        unsafe { msg_send![date_cls, dateWithTimeIntervalSinceNow: secs] };
                    if let Some(date) = date {
                        opt_keys.push(opt_key);
                        opt_owned.push(date);
                    }
                }
            }
            let opt_vals: Vec<&AnyObject> = opt_owned.iter().map(|v| &**v).collect();
            let options = if opt_keys.is_empty() {
                NSDictionary::<NSString, AnyObject>::new()
            } else {
                NSDictionary::from_slices(&opt_keys, &opt_vals)
            };

            // SAFETY: `pb` is a live `UIPasteboard`; `items` and `options` are valid Foundation collections.
            unsafe {
                let _: () = msg_send![pb, setItems: &*items, options: &*options];
            }
            Ok(())
        })
    }

    fn clear_pasteboard(pb: &AnyObject) -> Result<(), String> {
        autoreleasepool(|_| {
            let empty_items = NSArray::<AnyObject>::from_slice(&[]);
            let empty_opts = NSDictionary::<NSString, AnyObject>::new();
            // SAFETY: clearing via empty `items` array replaces the pasteboard and bumps `changeCount`.
            unsafe {
                let _: () = msg_send![pb, setItems: &*empty_items, options: &*empty_opts];
            }
            Ok(())
        })
    }

    fn read_data_for_type(pb: &AnyObject, ty: &str, max_bytes: usize) -> Option<Vec<u8>> {
        let ns_ty = NSString::from_str(ty);
        // SAFETY: `dataForPasteboardType:` returns `NSData *` or `nil`.
        let data: Option<Retained<NSData>> = unsafe { msg_send![pb, dataForPasteboardType: &*ns_ty] };
        if let Some(data) = data {
            if !data.is_empty() && data.len() <= max_bytes {
                return Some(data.to_vec());
            }
            return None;
        }
        // Fallback for items stored as `NSString` under a pasteboard type.
        // SAFETY: `valueForPasteboardType:` returns an object or `nil`; class checked before casting.
        let val: Option<Retained<AnyObject>> = unsafe { msg_send![pb, valueForPasteboardType: &*ns_ty] };
        if let Some(val) = val {
            let is_str: Bool = unsafe { msg_send![&*val, isKindOfClass: NSString::class()] };
            if is_str.as_bool() {
                // SAFETY: verified `isKindOfClass:[NSString class]` immediately above.
                let s: Retained<NSString> = unsafe { Retained::cast_unchecked(val) };
                let bytes = s.to_string().into_bytes();
                if !bytes.is_empty() && bytes.len() <= max_bytes {
                    return Some(bytes);
                }
            }
        }
        None
    }

    fn read_text(pb: &AnyObject) -> Option<String> {
        // SAFETY: `UIPasteboard.string` returns `NSString *` or `nil`.
        let text: Option<Retained<NSString>> = unsafe { msg_send![pb, string] };
        if let Some(s) = text {
            return Some(s.to_string());
        }
        read_data_for_type(pb, UTI_UTF8_PLAIN_TEXT, MAX_FORMAT_BYTES)
            .and_then(|b| String::from_utf8(b).ok())
    }

    fn read_png(pb: &AnyObject) -> Option<Vec<u8>> {
        if let Some(png) = read_data_for_type(pb, UTI_PNG, MAX_IMAGE_BYTES) {
            return Some(png);
        }
        // SAFETY: `hasImages` is a metadata-only `BOOL` property on `UIPasteboard`.
        let has_images: Bool = unsafe { msg_send![pb, hasImages] };
        if !has_images.as_bool() {
            return None;
        }
        // SAFETY: `image` returns an autoreleased `UIImage *` or `nil`; `UIImagePNGRepresentation`
        // returns an autoreleased `NSData *` or `nil` inside this autoreleasepool.
        let img: Option<Retained<AnyObject>> = unsafe { msg_send![pb, image] };
        let img = img?;
        let data_ptr = unsafe { UIImagePNGRepresentation(Retained::as_ptr(&img) as *mut AnyObject) };
        if data_ptr.is_null() {
            return None;
        }
        // SAFETY: non-null `NSData *` autoreleased in the enclosing `autoreleasepool`.
        let data: &NSData = unsafe { &*data_ptr };
        (!data.is_empty() && data.len() <= MAX_IMAGE_BYTES).then(|| data.to_vec())
    }

    fn read_available_formats(pb: &AnyObject) -> Vec<String> {
        // SAFETY: `pasteboardTypes` is a metadata-only `NSArray<NSString *> *` property (no iOS 16+ banner).
        let types: Option<Retained<NSArray<NSString>>> = unsafe { msg_send![pb, pasteboardTypes] };
        let Some(types) = types else { return Vec::new() };
        map_pasteboard_types(types.iter().map(|t| t.to_string()))
    }

    impl Backend for IosBoard {
        fn write(&mut self, copy: &ClipboardWrite) -> Result<(), String> {
            let plan = prepare_write(copy)?;
            let pb = general_pasteboard().ok_or_else(|| "UIPasteboard unavailable".to_string())?;
            write_plan(&pb, &plan)
        }

        fn write_offer(&mut self, offer: &ClipboardOffer, secret: bool) -> Result<(), String> {
            let plan = prepare_offer(offer, secret)?;
            let pb = general_pasteboard().ok_or_else(|| "UIPasteboard unavailable".to_string())?;
            write_plan(&pb, &plan)
        }

        fn text(&mut self) -> Option<Zeroizing<String>> {
            autoreleasepool(|_| {
                let pb = general_pasteboard()?;
                read_text(&pb).map(Zeroizing::new)
            })
        }

        fn content(&mut self, all: bool) -> Option<ClipboardContent> {
            autoreleasepool(|_| {
                let pb = general_pasteboard()?;
                let text = read_text(&pb);
                let html = read_data_for_type(&pb, UTI_HTML, html::MAX_RICH_BYTES)
                    .map(|b| String::from_utf8(b).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()));
                let rtf = read_data_for_type(&pb, UTI_RTF, html::MAX_RICH_BYTES)
                    .map(|b| String::from_utf8_lossy(&b).into_owned());
                let png = if all { read_png(&pb) } else { None };
                let offered = if all { read_available_formats(&pb) } else { Vec::new() };
                assemble_content(text, html, rtf, png, offered)
            })
        }

        fn available_formats(&mut self) -> Vec<String> {
            autoreleasepool(|_| {
                general_pasteboard()
                    .map(|pb| read_available_formats(&pb))
                    .unwrap_or_default()
            })
        }

        fn read_format(&mut self, mime: &str) -> Option<Vec<u8>> {
            autoreleasepool(|_| {
                let pb = general_pasteboard()?;
                if let Some(exact) = read_data_for_type(&pb, mime, MAX_FORMAT_BYTES) {
                    return Some(exact);
                }
                if mime.eq_ignore_ascii_case(MIME_TEXT_UTF8) || mime.eq_ignore_ascii_case(MIME_TEXT_PLAIN) {
                    return read_text(&pb).map(String::into_bytes);
                }
                if mime.eq_ignore_ascii_case(MIME_HTML) {
                    return read_data_for_type(&pb, UTI_HTML, MAX_FORMAT_BYTES);
                }
                if mime.eq_ignore_ascii_case(MIME_RTF) || mime.eq_ignore_ascii_case("application/rtf") {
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
            let pb = general_pasteboard().ok_or_else(|| "UIPasteboard unavailable".to_string())?;
            clear_pasteboard(&pb)
        }
    }
}

#[cfg(target_os = "ios")]
pub(super) use uikit::{open, revision};