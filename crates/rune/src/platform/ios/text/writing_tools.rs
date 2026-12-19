//! Pure-Rust policy, context-range, replacement, selection, and underline-geometry helpers for
//! iOS 18.2+ `UIWritingToolsCoordinator`, paired with the runtime-probed UIKit bridge in
//! `uikit`.
//!
//! All non-UIKit logic compiles on every target so context planning, `NSNotFound`/overflow/window
//! shift guards, secure-field rejection, and `TextEdit` undo integration run in host tests without
//! an iOS device or simulator.

use crate::runtime::KeyboardEdit;

use super::doc::{DocKind, TextDoc};
use super::geometry::sanitize_caret_rect;

// UIKit `UIWritingToolsCoordinatorContextScope` (`NSInteger`, iOS 18.2+) raw values.
pub(crate) const CONTEXT_SCOPE_USER_SELECTION: isize = 0;
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const CONTEXT_SCOPE_FULL_DOCUMENT: isize = 1;
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const CONTEXT_SCOPE_VISIBLE_AREA: isize = 2;

// UIKit `UIWritingToolsCoordinatorState` (`NSInteger`, iOS 18.2+) raw values.
pub(crate) const STATE_INACTIVE: isize = 0;
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const STATE_NONINTERACTIVE: isize = 1;
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const STATE_INTERACTIVE_RESTING: isize = 2;
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const STATE_INTERACTIVE_STREAMING: isize = 3;

/// Foundation `NSNotFound` (`NSIntegerMax`) widened to `usize` on 64-bit Apple targets.
pub(crate) const NS_NOT_FOUND_USIZE: usize = isize::MAX as usize;

/// Computes the `(location, length)` UTF-16 evaluation range for a newly created
/// `UIWritingToolsCoordinatorContext` whose `attributedString` holds the active `TextDoc` window.
///
/// For `UserSelection`, returns the normalized, clamped selection range (allowing UIKit to use
/// the surrounding paragraph text as context while targeting only the selection or insertion
/// point). For `FullDocument`, `VisibleArea`, or unknown scopes, returns `(0, doc_utf16_len)`.
pub(crate) const fn plan_context_range(
    scope: isize,
    doc_utf16_len: usize,
    selection: (usize, usize),
) -> (usize, usize) {
    if scope == CONTEXT_SCOPE_USER_SELECTION {
        let a = if selection.0 <= doc_utf16_len { selection.0 } else { doc_utf16_len };
        let b = if selection.1 <= doc_utf16_len { selection.1 } else { doc_utf16_len };
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        (lo, hi - lo)
    } else {
        (0, doc_utf16_len)
    }
}

/// Snapshot of a [`TextDoc`]'s window offset and monotonic text revision captured when a Writing
/// Tools context was issued (or last updated by the coordinator itself).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ContextStamp {
    pub(crate) base_start: usize,
    pub(crate) text_revision: u64,
}

impl ContextStamp {
    /// Captures `doc`'s current window offset and text revision.
    #[inline]
    pub(crate) fn of(doc: &TextDoc) -> Self {
        Self {
            base_start: doc.base_start(),
            text_revision: doc.text_revision(),
        }
    }
}

/// Returns `true` iff `offset` lies on a Unicode scalar boundary in `text`'s UTF-16 encoding,
/// rejecting offsets that split a surrogate pair (`0xD800..=0xDBFF` followed by
/// `0xDC00..=0xDFFF`) or exceed `text`'s UTF-16 length.
pub(super) fn is_utf16_boundary(text: &str, offset: usize) -> bool {
    let mut acc = 0usize;
    for ch in text.chars() {
        if acc == offset {
            return true;
        }
        acc += ch.len_utf16();
        if acc > offset {
            return false;
        }
    }
    acc == offset
}

/// Validates and maps a context-relative UTF-16 `(location, length)` range onto the active
/// `TextDoc` window, returning `(start_u16, end_u16)`.
///
/// Rejects `NSNotFound`, arithmetic overflow, out-of-bounds endpoints, endpoints that split a
/// UTF-16 surrogate pair, and any range whose originating [`ContextStamp`] no longer matches
/// `doc_stamp` (meaning the `ImeText` paragraph window shifted or its text changed since the
/// context was issued).
pub(crate) fn map_context_range_to_doc(
    location: usize,
    length: usize,
    context: ContextStamp,
    doc_stamp: ContextStamp,
    doc_text: &str,
) -> Option<(usize, usize)> {
    if context != doc_stamp || location == NS_NOT_FOUND_USIZE {
        return None;
    }
    let end = location.checked_add(length)?;
    if end > doc_text.len()
        || !is_utf16_boundary(doc_text, location)
        || (end != location && !is_utf16_boundary(doc_text, end))
    {
        return None;
    }
    Some((location, end))
}

/// Applies a Writing Tools replacement to `doc` iff it is a `PlainField` whose [`ContextStamp`]
/// still matches `context` and whose UTF-16 scalar boundaries contain `(location, length)`.
///
/// Returns `None` when rejected (caller must pass `nil` to UIKit's completion block), or
/// `Some(edits)` containing the `KeyboardEdit` commands to queue onto `RuntimeCore` (which record
/// an undoable step on `TextEdit`).
pub(crate) fn apply_coordinator_replacement(
    doc: &mut TextDoc,
    location: usize,
    length: usize,
    context: ContextStamp,
    replacement: &str,
) -> Option<Vec<KeyboardEdit>> {
    if doc.kind() != DocKind::PlainField {
        return None;
    }
    let (start, end) =
        map_context_range_to_doc(location, length, context, ContextStamp::of(doc), doc.text())?;
    Some(doc.replace_range(start, end, replacement))
}

/// Applies a Writing Tools selection update to `doc` iff it is a `PlainField` whose
/// [`ContextStamp`] still matches `context` and whose UTF-16 scalar boundaries contain
/// `(location, length)`.
pub(crate) fn apply_coordinator_selection(
    doc: &mut TextDoc,
    location: usize,
    length: usize,
    context: ContextStamp,
) -> Option<Vec<KeyboardEdit>> {
    if doc.kind() != DocKind::PlainField {
        return None;
    }
    let (start, end) =
        map_context_range_to_doc(location, length, context, ContextStamp::of(doc), doc.text())?;
    Some(doc.set_selected_range(start, end))
}

/// Returns `true` when transitioning to `new_state` ends the active Writing Tools session and any
/// cached context record should be discarded.
#[inline]
pub(crate) const fn should_clear_context_for_state(new_state: isize) -> bool {
    new_state == STATE_INACTIVE
}

/// Computes the `(start, end)` endpoints in view points for a horizontal proofreading underline
/// along the bottom edge of a line selection rectangle `[x, y, w, h]`.
pub(crate) fn underline_segment(rect: [f32; 4]) -> ([f32; 2], [f32; 2]) {
    let r = sanitize_caret_rect(rect);
    let y = if r[3] > 1.0 { r[1] + r[3] - 1.0 } else { r[1] + r[3] };
    ([r[0], y], [r[0] + r[2], y])
}

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod uikit;

#[cfg(target_os = "ios")]
pub(super) use uikit::WritingToolsCoordinatorHost;
