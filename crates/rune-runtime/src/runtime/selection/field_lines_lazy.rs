//! Reuse-or-lazy snapshot descriptor for large focused plain multiline `text_input`s
//! (`anomalyco/rune#9949`).

#![forbid(unsafe_code)]

use std::fmt;
use std::rc::{Rc, Weak};

use super::field_lines::{FieldLine, FieldLinesStamp};
use crate::runtime::RuntimeCore;

/// Minimum total visual lines before [`RuntimeCore::focused_field_lines_with_reuse_or_lazy`]
/// defers `Vec<FieldLine>` construction to on-demand queries.
#[cfg_attr(not(any(target_os = "ios", any(test, feature = "test-helpers"))), allow(dead_code))]
pub(super) const LAZY_LINES_MIN: usize = 256;
/// Maximum display-byte length retained by a lazy session snapshot (`16 MiB`).
#[cfg_attr(not(any(target_os = "ios", any(test, feature = "test-helpers"))), allow(dead_code))]
pub(super) const MAX_LAZY_CONTENT_BYTES: usize = 16 * 1024 * 1024;

pub(super) struct Candidate<'a> {
    pub(super) stamp: FieldLinesStamp,
    pub(super) content: &'a str,
    pub(super) layout: &'a Rc<crate::text::ParagraphLayout>,
    pub(super) origin: [f32; 2],
    pub(super) scale: f32,
    pub(super) drawn_scale: f32,
    pub(super) zoom: f32,
    pub(super) line_px: f32,
}

/// Wrapper around [`Weak<crate::text::ParagraphLayout>`] implementing `Debug` and pointer-based
/// `PartialEq` without elevating `Rc::strong_count`.
#[derive(Clone, Default)]
#[doc(hidden)]
pub struct WeakParagraphLayout(pub(crate) Weak<crate::text::ParagraphLayout>);

impl WeakParagraphLayout {
    #[inline]
    #[doc(hidden)]
    pub fn into_inner(self) -> Weak<crate::text::ParagraphLayout> {
        self.0
    }
}

impl fmt::Debug for WeakParagraphLayout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("WeakParagraphLayout")
            .field(&(self.0.as_ptr() as usize))
            .finish()
    }
}

impl PartialEq for WeakParagraphLayout {
    fn eq(&self, other: &Self) -> bool {
        self.0.ptr_eq(&other.0)
    }
}

/// Non-owning, bounded snapshot of an eligible plain multiline `ParagraphLayout` and its exact
/// display bytes, allowing iOS text-input sessions to resolve queried rows on demand without
/// elevating `Rc::strong_count` (preserving in-place `splice` in `rune-text`).
#[derive(Clone)]
#[doc(hidden)]
pub struct FocusedFieldLinesSource {
    #[doc(hidden)] pub stamp: FieldLinesStamp,
    #[doc(hidden)] pub layout: Weak<crate::text::ParagraphLayout>,
    #[doc(hidden)] pub content: Rc<str>,
    #[doc(hidden)] pub origin: [f32; 2],
    #[doc(hidden)] pub scale: f32,
    #[doc(hidden)] pub drawn_scale: f32,
    #[doc(hidden)] pub zoom: f32,
    #[doc(hidden)] pub line_px: f32,
}

impl fmt::Debug for FocusedFieldLinesSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FocusedFieldLinesSource")
            .field("stamp", &self.stamp)
            .field("content_len", &self.content.len())
            .finish()
    }
}

impl PartialEq for FocusedFieldLinesSource {
    fn eq(&self, other: &Self) -> bool {
        self.stamp == other.stamp
            && self.layout.ptr_eq(&other.layout)
            && Rc::ptr_eq(&self.content, &other.content)
            && self.origin.map(f32::to_bits) == other.origin.map(f32::to_bits)
            && self.scale.to_bits() == other.scale.to_bits()
            && self.drawn_scale.to_bits() == other.drawn_scale.to_bits()
            && self.zoom.to_bits() == other.zoom.to_bits()
            && self.line_px.to_bits() == other.line_px.to_bits()
    }
}

/// Result of [`RuntimeCore::focused_field_lines_with_reuse_or_lazy`].
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)]
pub enum FocusedFieldLinesOrLazy {
    None,
    Reused { stamp: FieldLinesStamp, layout: Option<WeakParagraphLayout> },
    Fresh { lines: Vec<FieldLine>, reuse: Option<(FieldLinesStamp, Box<[u8]>)> },
    Lazy(FocusedFieldLinesSource),
}

impl RuntimeCore {
    /// Like [`Self::focused_field_lines_with_reuse`], returning [`FocusedFieldLinesOrLazy::Lazy`]
    /// on a reuse miss for eligible large plain multiline layouts (`>= 256` visual lines,
    /// `<= 16 MiB`, and real `text_piece_lines` hook linked) instead of eagerly building every
    /// `FieldLine`. When `previous` has `want_weak == true` and matches, `Reused` carries a fresh
    /// [`WeakParagraphLayout`] so sessions detached across `frame_at` can rebind without copying.
    #[cfg_attr(not(any(target_os = "ios", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)]
    pub fn focused_field_lines_with_reuse_or_lazy(
        &self,
        previous: Option<(FieldLinesStamp, &[u8], bool)>,
    ) -> FocusedFieldLinesOrLazy {
        let candidate = self.focused_field_lines_candidate();
        if let (Some((prev_stamp, prev_bytes, want_weak)), Some(c)) = (previous, candidate.as_ref())
            && prev_stamp == c.stamp
            && prev_bytes == c.content.as_bytes()
        {
            return FocusedFieldLinesOrLazy::Reused {
                stamp: c.stamp,
                layout: want_weak.then(|| WeakParagraphLayout(Rc::downgrade(c.layout))),
            };
        }
        if crate::runtime::semantic::hooks::supports_text_piece_lines()
            && let Some(c) = candidate.as_ref()
            && c.content.len() <= MAX_LAZY_CONTENT_BYTES
            && c.layout.has_at_least_visual_lines(LAZY_LINES_MIN)
        {
            return FocusedFieldLinesOrLazy::Lazy(FocusedFieldLinesSource {
                stamp: c.stamp,
                layout: Rc::downgrade(c.layout),
                content: Rc::from(c.content),
                origin: c.origin,
                scale: c.scale,
                drawn_scale: c.drawn_scale,
                zoom: c.zoom,
                line_px: c.line_px,
            });
        }
        match self.focused_field_lines() {
            Some(lines) => {
                let reuse = candidate.map(|c| (c.stamp, Box::<[u8]>::from(c.content.as_bytes())));
                FocusedFieldLinesOrLazy::Fresh { lines, reuse }
            }
            None => FocusedFieldLinesOrLazy::None,
        }
    }

    /// Returns a fresh weak reference to the focused field's `ParagraphLayout` iff its current
    /// stamp and exact display bytes match `(stamp, bytes)`.
    #[cfg_attr(not(any(target_os = "ios", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)]
    pub fn focused_field_lines_weak_for(
        &self,
        stamp: FieldLinesStamp,
        bytes: &[u8],
    ) -> Option<Weak<crate::text::ParagraphLayout>> {
        let c = self.focused_field_lines_candidate()?;
        (c.stamp == stamp && c.content.as_bytes() == bytes).then(|| Rc::downgrade(c.layout))
    }
}