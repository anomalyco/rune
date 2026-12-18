//! Reuse-or-lazy snapshot descriptor for large focused plain multiline `text_input`s
//! (`anomalyco/rune#9949`).

#![forbid(unsafe_code)]

use std::fmt;
use std::rc::Rc;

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

/// Immutable, bounded snapshot of an eligible plain multiline `ParagraphLayout` and its exact
/// display bytes, allowing iOS text-input sessions to resolve queried rows on demand instead of
/// materializing every visual line after an edit.
#[derive(Clone)]
#[doc(hidden)]
pub struct FocusedFieldLinesSource {
    #[doc(hidden)] pub stamp: FieldLinesStamp,
    #[doc(hidden)] pub layout: Rc<crate::text::ParagraphLayout>,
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
            .field("paragraphs", &self.layout.paragraphs.len())
            .finish()
    }
}

impl PartialEq for FocusedFieldLinesSource {
    fn eq(&self, other: &Self) -> bool {
        self.stamp == other.stamp
            && Rc::ptr_eq(&self.layout, &other.layout)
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
    Reused(FieldLinesStamp),
    Fresh { lines: Vec<FieldLine>, reuse: Option<(FieldLinesStamp, Box<[u8]>)> },
    Lazy(FocusedFieldLinesSource),
}

impl RuntimeCore {
    /// Like [`Self::focused_field_lines_with_reuse`], returning [`FocusedFieldLinesOrLazy::Lazy`]
    /// on a reuse miss for eligible large plain multiline layouts (`>= 256` lines and
    /// `<= 16 MiB`) instead of eagerly building every `FieldLine`.
    #[cfg_attr(not(any(target_os = "ios", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)]
    pub fn focused_field_lines_with_reuse_or_lazy(
        &self,
        previous: Option<(FieldLinesStamp, &[u8])>,
    ) -> FocusedFieldLinesOrLazy {
        let candidate = self.focused_field_lines_candidate();
        if let (Some((prev_stamp, prev_bytes)), Some(c)) = (previous, candidate.as_ref())
            && prev_stamp == c.stamp
            && prev_bytes == c.content.as_bytes()
        {
            return FocusedFieldLinesOrLazy::Reused(c.stamp);
        }
        if let Some(c) = candidate.as_ref()
            && c.content.len() <= MAX_LAZY_CONTENT_BYTES
        {
            let mut total_lines = 0usize;
            for para in c.layout.paragraphs.iter() {
                total_lines = total_lines.saturating_add(para.lines as usize);
                if total_lines >= LAZY_LINES_MIN {
                    break;
                }
            }
            if total_lines >= LAZY_LINES_MIN {
                return FocusedFieldLinesOrLazy::Lazy(FocusedFieldLinesSource {
                    stamp: c.stamp,
                    layout: Rc::clone(c.layout),
                    content: Rc::from(c.content),
                    origin: c.origin,
                    scale: c.scale,
                    drawn_scale: c.drawn_scale,
                    zoom: c.zoom,
                    line_px: c.line_px,
                });
            }
        }
        match self.focused_field_lines() {
            Some(lines) => {
                let reuse = candidate.map(|c| (c.stamp, Box::<[u8]>::from(c.content.as_bytes())));
                FocusedFieldLinesOrLazy::Fresh { lines, reuse }
            }
            None => FocusedFieldLinesOrLazy::None,
        }
    }
}