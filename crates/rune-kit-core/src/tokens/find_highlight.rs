//! Theme-aware find-in-page match highlight colours and plain-text [`TextHighlight`] helpers.
//!
//! Shared as the single source of truth between [`Kit::find_highlight_colors`],
//! [`Kit::find_highlight`], and `MarkdownStyle::from_kit` so plain `text(...)` highlights match
//! Markdown find highlights identically across light and dark themes.

use std::ops::Range;

use rune::{Color, TextHighlight};

use super::kit::{Kit, f32_hash_bits};

/// Standard and active (current) find-in-page match highlight paint derived from a [`Kit`].
///
/// Mirrors the default `MarkdownStyle::from_kit` highlight tokens so plain `text(...)` elements
/// (via [`El::text_highlight`](rune::El::text_highlight),
/// [`El::text_highlights`](rune::El::text_highlights), or
/// [`El::highlight_texts`](rune::El::highlight_texts)) stay visually consistent with Markdown
/// blocks when pairing both with [`FindBar`](crate::FindBar).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FindHighlightColors {
    /// Background fill behind standard (inactive) matches.
    pub bg: Color,
    /// Optional glyph foreground colour over standard matches.
    pub fg: Option<Color>,
    /// Optional inset border ring `(color, width_pt)` inside standard matches.
    pub ring: Option<(Color, f32)>,
    /// Background fill behind the active (current) match.
    pub current_bg: Color,
    /// Optional glyph foreground colour over the active (current) match.
    pub current_fg: Option<Color>,
    /// Optional inset border ring `(color, width_pt)` inside the active (current) match.
    pub current_ring: Option<(Color, f32)>,
}

/// Hashes all colours and ring widths (`-0.0` as `0.0` and every NaN alike, matching `Radius` and
/// `Color`) so callers can include [`FindHighlightColors`] in `memo` versions.
impl std::hash::Hash for FindHighlightColors {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        let ring_bits = |r: Option<(Color, f32)>| r.map(|(c, w)| (c, f32_hash_bits(w)));
        (
            self.bg,
            self.fg,
            ring_bits(self.ring),
            self.current_bg,
            self.current_fg,
            ring_bits(self.current_ring),
        )
            .hash(state);
    }
}

/// Applies optional foreground colour and inset border ring to `th`.
///
/// Shared by [`FindHighlightColors::highlight`] and `Markdown`'s `TextHighlight` builder so
/// ring width sanitization (`TextHighlight::ring`) and paint defaults stay identical.
pub(crate) fn apply_highlight_paint(
    mut th: TextHighlight,
    fg: Option<Color>,
    ring: Option<(Color, f32)>,
) -> TextHighlight {
    if let Some(c) = fg {
        th = th.color(c);
    }
    if let Some((rc, rw)) = ring {
        th = th.ring(rc, rw);
    }
    th
}

impl FindHighlightColors {
    /// Resolves the standard and active find-match highlight paint for `k`.
    pub fn from_kit(k: &Kit) -> FindHighlightColors {
        let warn = k.c.warning.icon;
        FindHighlightColors {
            bg: if k.dark { k.alpha(warn, 0.24) } else { rune::oklcha(0.86, 0.15, 85.0, 0.42) },
            fg: None,
            ring: None,
            current_bg: if k.dark { k.alpha(warn, 0.40) } else { rune::oklcha(0.82, 0.17, 75.0, 0.58) },
            current_fg: None,
            current_ring: Some((if k.dark { warn } else { rune::oklch(0.66, 0.16, 70.0) }, 1.0)),
        }
    }

    /// Builds a [`TextHighlight`] over UTF-8 byte `range` using either the standard
    /// (`current == false`) or active (`current == true`) match paint, with
    /// [`TextHighlight::mark`] enabled so assistive technologies announce the matched range.
    pub fn highlight(&self, range: Range<usize>, current: bool) -> TextHighlight {
        let (bg, fg, ring) = if current {
            (self.current_bg, self.current_fg, self.current_ring)
        } else {
            (self.bg, self.fg, self.ring)
        };
        apply_highlight_paint(TextHighlight::new(range, bg).mark(true), fg, ring)
    }

    /// Builds a standard (inactive) match [`TextHighlight`] over UTF-8 byte `range`.
    pub fn match_highlight(&self, range: Range<usize>) -> TextHighlight {
        self.highlight(range, false)
    }

    /// Builds an active (current) match [`TextHighlight`] over UTF-8 byte `range`.
    pub fn current_highlight(&self, range: Range<usize>) -> TextHighlight {
        self.highlight(range, true)
    }
}

impl Kit {
    /// Standard and active find-in-page match highlight colours for this kit, identical to
    /// `MarkdownStyle::from_kit`'s defaults.
    pub fn find_highlight_colors(&self) -> FindHighlightColors {
        FindHighlightColors::from_kit(self)
    }

    /// Builds a marked [`TextHighlight`] over UTF-8 byte `range` styled with this kit's
    /// standard (`current == false`) or active (`current == true`) find-match colours.
    pub fn find_highlight(&self, range: Range<usize>, current: bool) -> TextHighlight {
        self.find_highlight_colors().highlight(range, current)
    }
}

#[cfg(test)]
#[path = "find_highlight_tests.rs"]
mod tests;
