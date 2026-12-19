//! Pure-Rust validation and runtime-probed UIKit bridge for iOS 18.0+ `NSAdaptiveImageGlyph`
//! (Genmoji) insertion via `UITextInput.supportsAdaptiveImageGlyph` and
//! `UITextInput.insertAdaptiveImageGlyph:replacementRange:`.
//!
//! All iOS 18.0+ Objective-C classes and selectors are looked up dynamically at runtime
//! (`lookup_class`, `responds_to`, `sel!`) so Rune's iOS 15.0 deployment target compiles and
//! runs without hard-linking iOS 18+ symbols or touching private Apple APIs.

use std::ops::Range;

use crate::AdaptiveGlyph;
use crate::edit::TextEdit;
use crate::runtime::KeyboardEdit;

use super::doc::{DocKind, TextDoc};
use super::writing_tools::{NS_NOT_FOUND_USIZE, is_utf16_boundary};

/// Maximum raw `NSAdaptiveImageGlyph.imageContent` byte length accepted by the iOS bridge.
pub(crate) const MAX_ADAPTIVE_GLYPH_BYTES: usize = AdaptiveGlyph::MAX_IMAGE_BYTES;

/// Result of resolving a UIKit replacement range against an active [`TextDoc`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ResolvedReplacement {
    /// No replacement range was supplied (`nil` `UITextRange` or `NSNotFound` sentinel); the app
    /// should insert at the current caret or selection.
    None,
    /// Valid full-field UTF-8 byte range aligned to UTF-16 scalar boundaries in the active
    /// `PlainField` shadow document.
    Range(Range<usize>),
    /// Malformed, out-of-bounds, inverted, overflowing, split-surrogate, or non-plain-field
    /// range; callers must drop the insertion.
    Invalid,
}

/// Returns `true` iff `len` is non-zero and within [`MAX_ADAPTIVE_GLYPH_BYTES`].
#[inline]
pub(crate) const fn is_valid_image_byte_len(len: usize) -> bool {
    len > 0 && len <= MAX_ADAPTIVE_GLYPH_BYTES
}

/// Resolves a UTF-16 `(start_u16, end_u16)` endpoint pair (from a `RuneTextRange`) against `doc`
/// into a full-field UTF-8 byte range, mapping `(NSNotFound, NSNotFound)` to
/// [`ResolvedReplacement::None`] and rejecting non-`PlainField` docs, half-`NSNotFound` pairs,
/// inverted ranges, out-of-bounds endpoints, and endpoints that split a UTF-16 surrogate pair.
pub(crate) fn map_replacement_range(
    doc: &TextDoc,
    start_u16: usize,
    end_u16: usize,
) -> ResolvedReplacement {
    if doc.kind() != DocKind::PlainField {
        return ResolvedReplacement::Invalid;
    }
    if start_u16 == NS_NOT_FOUND_USIZE && end_u16 == NS_NOT_FOUND_USIZE {
        return ResolvedReplacement::None;
    }
    if start_u16 == NS_NOT_FOUND_USIZE || end_u16 == NS_NOT_FOUND_USIZE || start_u16 > end_u16 {
        return ResolvedReplacement::Invalid;
    }
    let text = doc.text();
    if end_u16 > text.len()
        || !is_utf16_boundary(text, start_u16)
        || (end_u16 != start_u16 && !is_utf16_boundary(text, end_u16))
    {
        return ResolvedReplacement::Invalid;
    }
    let (Some(start), Some(end)) = (doc.field_byte(start_u16), doc.field_byte(end_u16)) else {
        return ResolvedReplacement::Invalid;
    };
    ResolvedReplacement::Range(start..end)
}

/// Resolves an optional UTF-16 `(location, length)` `NSRange`-style pair against `doc`, mapping
/// `None` or `location == NS_NOT_FOUND_USIZE` to [`ResolvedReplacement::None`] and rejecting
/// non-`PlainField` docs, overflow, out-of-bounds endpoints, and split surrogate pairs.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn map_replacement_ns_range(
    doc: &TextDoc,
    range: Option<(usize, usize)>,
) -> ResolvedReplacement {
    if doc.kind() != DocKind::PlainField {
        return ResolvedReplacement::Invalid;
    }
    let Some((location, length)) = range else {
        return ResolvedReplacement::None;
    };
    if location == NS_NOT_FOUND_USIZE {
        return ResolvedReplacement::None;
    }
    let Some(end) = location.checked_add(length) else {
        return ResolvedReplacement::Invalid;
    };
    map_replacement_range(doc, location, end)
}

/// Prepares the queued [`KeyboardEdit`] list for an incoming adaptive image glyph on `doc`.
///
/// Validates that `doc` is a `PlainField`, `image_bytes` is non-empty and within
/// [`MAX_ADAPTIVE_GLYPH_BYTES`], and `replacement_u16` (when `Some`) maps to valid UTF-16 scalar
/// boundaries. If an IME composition is active on `doc`, commits it first via
/// [`TextDoc::unmark_text`] so `TextEdit::text` matches the full-field UTF-8 byte offsets in
/// [`AdaptiveGlyph::replacement_range`] without incrementing `composition_gen`, and attaches the
/// expected shadow window `(base_start, len, TextEdit::hash_bytes(text))` whenever
/// `replacement_range` is `Some` so dispatch drops stale offsets if the committed field diverges.
pub(crate) fn prepare_adaptive_glyph_edits(
    doc: &mut TextDoc,
    content_identifier: String,
    content_description: String,
    image_bytes: Vec<u8>,
    replacement_u16: Option<(usize, usize)>,
) -> Vec<KeyboardEdit> {
    if doc.kind() != DocKind::PlainField || !is_valid_image_byte_len(image_bytes.len()) {
        return Vec::new();
    }
    let replacement_range = match replacement_u16 {
        None => None,
        Some((start_u16, end_u16)) => match map_replacement_range(doc, start_u16, end_u16) {
            ResolvedReplacement::None => None,
            ResolvedReplacement::Range(range) => Some(range),
            ResolvedReplacement::Invalid => return Vec::new(),
        },
    };
    let expected_window = replacement_range.as_ref().map(|_| {
        let text = doc.text();
        (
            doc.base_start(),
            text.len(),
            TextEdit::hash_bytes(text.as_bytes()),
        )
    });
    let mut edits = doc.unmark_text();
    edits.push(KeyboardEdit::AdaptiveGlyph {
        glyph: Box::new(AdaptiveGlyph {
            content_identifier,
            content_description,
            image_bytes,
            replacement_range,
        }),
        expected_window,
    });
    edits
}

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod uikit {
    use rune_objc::foundation::NSData;
    use rune_objc::{
        AnyObject, BOOL, ClassBuilder, Retained, Sel, class, lookup_class, msg_send, objc_bool, sel,
    };

    use crate::platform::ios::host::objc::{
        add_method, downcast_ref, is_kind_of, read_nsstring_if_kind, responds_to,
    };
    use crate::platform::ios::text::input::{read_text_range_for, with_bridge};
    use crate::platform::ios::view::mutate_text_session;

    use super::{is_valid_image_byte_len, prepare_adaptive_glyph_edits};

    struct RawAdaptiveGlyph {
        content_identifier: String,
        content_description: String,
        image_bytes: Vec<u8>,
    }

    /// Registers `UITextInput`'s optional iOS 18.0+ `supportsAdaptiveImageGlyph` getter and
    /// `insertAdaptiveImageGlyph:replacementRange:` method on `RuneTextInput` without
    /// hard-linking any iOS 18+ symbol.
    ///
    /// # Safety
    /// Must be called while building `RuneTextInput`'s `ClassBuilder` before registration.
    pub(in crate::platform::ios::text) unsafe fn register_methods(builder: &mut ClassBuilder) {
        // SAFETY: method encodings and signatures match UIKit's public `UITextInput` protocol
        // (iOS 18.0+): `supportsAdaptiveImageGlyph` (`BOOL ()`) and
        // `insertAdaptiveImageGlyph:replacementRange:`
        // (`void (NSAdaptiveImageGlyph *, UITextRange *)`).
        unsafe {
            add_method!(
                builder,
                sel!(supportsAdaptiveImageGlyph),
                c"B@:",
                ti_supports_adaptive_image_glyph => extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL
            );
            add_method!(
                builder,
                sel!(insertAdaptiveImageGlyph:replacementRange:),
                c"v@:@@",
                ti_insert_adaptive_image_glyph => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject)
            );
        }
    }

    extern "C-unwind" fn ti_supports_adaptive_image_glyph(this: *mut AnyObject, _cmd: Sel) -> BOOL {
        // SAFETY: UIKit calls `supportsAdaptiveImageGlyph` on a live main-thread `RuneTextInput`.
        let supported = unsafe {
            with_bridge(this, |b| {
                !b.retired.get() && b.traits.get().adaptive_image_glyph_enabled()
            })
        }
        .unwrap_or(false);
        objc_bool(supported)
    }

    extern "C-unwind" fn ti_insert_adaptive_image_glyph(
        this: *mut AnyObject,
        _cmd: Sel,
        glyph: *mut AnyObject,
        replacement_range: *mut AnyObject,
    ) {
        if glyph.is_null() {
            return;
        }
        // SAFETY: UIKit calls `insertAdaptiveImageGlyph:replacementRange:` on a live main-thread
        // `RuneTextInput`.
        let Some((view, sid)) = (unsafe {
            with_bridge(this, |b| {
                if !b.traits.get().adaptive_image_glyph_enabled() {
                    return None;
                }
                Some((b.upgrade_live()?, b.session_id))
            })
            .flatten()
        }) else {
            return;
        };
        let replacement_u16 = if replacement_range.is_null() {
            None
        } else {
            // SAFETY: `replacement_range` is a non-null `UITextRange *` passed by UIKit on the
            // main thread; `read_text_range_for` verifies it is a `RuneTextRange` matching `sid`.
            let Some(pair) = (unsafe { read_text_range_for(replacement_range, sid) }) else {
                return;
            };
            Some(pair)
        };
        // SAFETY: `glyph` is a live non-null Objective-C object passed by UIKit on the main thread.
        let Some(raw) = (unsafe { read_adaptive_image_glyph(glyph) }) else {
            return;
        };
        // SAFETY: `view` is a strongly retained live `RuneView` on the main thread;
        // `mutate_text_session` queues edits and wakes the runtime after dropping `cell.inner`.
        unsafe {
            mutate_text_session(&view, sid, |doc| {
                prepare_adaptive_glyph_edits(
                    doc,
                    raw.content_identifier,
                    raw.content_description,
                    raw.image_bytes,
                    replacement_u16,
                )
            });
        }
    }

    unsafe fn read_adaptive_image_glyph(glyph: *mut AnyObject) -> Option<RawAdaptiveGlyph> {
        let glyph_cls = lookup_class(c"NSAdaptiveImageGlyph")?;
        // SAFETY: caller guarantees `glyph` is null or a live Objective-C object.
        let glyph_ref = unsafe { glyph.as_ref() }?;
        // SAFETY: `glyph_ref` is a live Objective-C object and `glyph_cls` is `NSAdaptiveImageGlyph`.
        if !unsafe { is_kind_of(glyph_ref, glyph_cls) } {
            return None;
        }
        // SAFETY: `glyph` is a live `NSAdaptiveImageGlyph` instance.
        if !unsafe { responds_to(glyph, sel!(imageContent)) }
            || !unsafe { responds_to(glyph, sel!(contentIdentifier)) }
            || !unsafe { responds_to(glyph, sel!(contentDescription)) }
        {
            return None;
        }
        // SAFETY: `imageContent` selector verified above; returns an unowned/autoreleased `NSData *`.
        let data_raw: *mut AnyObject = unsafe { msg_send![glyph, imageContent] };
        // SAFETY: `data_raw` is null or a live Objective-C object; retain across length check and copy.
        let data_obj = unsafe { Retained::retain_raw(data_raw) }?;
        // SAFETY: `data_obj` is a live retained Objective-C object; `class!(NSData)` matches `NSData`.
        let data = unsafe { downcast_ref::<NSData>(&data_obj, class!(NSData)) }?;
        if !is_valid_image_byte_len(data.len()) {
            return None;
        }
        let image_bytes = data.to_vec();
        if !is_valid_image_byte_len(image_bytes.len()) {
            return None;
        }
        // SAFETY: `contentIdentifier` selector verified above; returns an unowned/autoreleased `NSString *`.
        let id_raw: *mut AnyObject = unsafe { msg_send![glyph, contentIdentifier] };
        // SAFETY: `id_raw` is null or a live Objective-C object; `read_nsstring_if_kind` verifies `NSString`.
        let content_identifier = unsafe { id_raw.as_ref().and_then(|o| read_nsstring_if_kind(o)) }?;
        // SAFETY: `contentDescription` selector verified above; returns an unowned/autoreleased `NSString *`.
        let desc_raw: *mut AnyObject = unsafe { msg_send![glyph, contentDescription] };
        // SAFETY: `desc_raw` is null or a live Objective-C object; `read_nsstring_if_kind` verifies `NSString`.
        let content_description =
            unsafe { desc_raw.as_ref().and_then(|o| read_nsstring_if_kind(o)) }.unwrap_or_default();
        Some(RawAdaptiveGlyph {
            content_identifier,
            content_description,
            image_bytes,
        })
    }
}

#[cfg(target_os = "ios")]
pub(super) use uikit::register_methods;
