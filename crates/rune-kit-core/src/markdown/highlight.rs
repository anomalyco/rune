//! Highlighted source ranges: match and current-match paint.

use super::*;

#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::markdown) struct HighlightCustom {
    pub(in crate::markdown) bg: Option<Color>,
    pub(in crate::markdown) fg: Option<Color>,
    pub(in crate::markdown) ring: Option<(Color, f32)>,
    pub(in crate::markdown) pad: Option<f32>,
    pub(in crate::markdown) radius: Option<f32>,
    pub(in crate::markdown) vpad: Option<f32>,
    pub(in crate::markdown) key: Option<String>,
    pub(in crate::markdown) strike: bool,
}

impl HighlightCustom {
    #[inline]
    fn is_empty(&self) -> bool {
        let Self { bg, fg, ring, pad, radius, vpad, key, strike } = self;
        bg.is_none()
            && fg.is_none()
            && ring.is_none()
            && pad.is_none()
            && radius.is_none()
            && vpad.is_none()
            && key.is_none()
            && !*strike
    }
}

/// How a source byte range in [`Markdown::highlights`] is painted.
///
/// [`Highlight::default()`] (or [`Highlight::new()`]) draws a standard match background from
/// [`MarkdownStyle`]; [`Highlight::current()`] draws the active match with a stronger background
/// and an inset border ring. Either may be customized with [`Highlight::bg`], [`Highlight::fg`],
/// [`Highlight::ring`] and [`Highlight::key`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Highlight {
    pub(in crate::markdown) current: bool,
    custom: Option<Box<HighlightCustom>>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Highlight>() <= 16);

impl Highlight {
    #[inline]
    pub(in crate::markdown) fn custom(&self) -> Option<&HighlightCustom> {
        self.custom.as_deref()
    }

    #[inline]
    pub(in crate::markdown) fn is_strike(&self) -> bool {
        self.custom.as_deref().is_some_and(|c| c.strike)
    }

    pub(in crate::markdown) fn resolved_key_matches(&self, idx: usize, key: &str) -> bool {
        match self.custom.as_deref().and_then(|c| c.key.as_deref()) {
            Some(k) => k == key,
            None => Markdown::highlight_key(idx) == key,
        }
    }

    #[inline]
    fn custom_mut(&mut self) -> &mut HighlightCustom {
        self.custom.get_or_insert_with(Box::default)
    }

    /// A standard match highlight using the theme's [`MarkdownStyle::highlight_bg`].
    pub fn new() -> Highlight {
        Highlight::default()
    }
    /// An active/current match highlight using the theme's [`MarkdownStyle::highlight_current_bg`]
    /// and [`MarkdownStyle::highlight_current_ring`].
    pub fn current() -> Highlight {
        Highlight { current: true, custom: None }
    }
    /// Alias for [`Highlight::current`].
    pub fn active() -> Highlight {
        Highlight::current()
    }
    /// Sets whether this highlight uses the active/current match style.
    pub fn current_match(mut self, current: bool) -> Self {
        self.current = current;
        self
    }
    /// Overrides the rounded background colour behind the highlighted glyphs.
    pub fn bg(mut self, c: Color) -> Self {
        self.custom_mut().bg = Some(c);
        self
    }
    /// Overrides the glyph foreground colour over the highlighted range.
    pub fn fg(mut self, c: Color) -> Self {
        self.custom_mut().fg = Some(c);
        self
    }
    /// Alias for [`Highlight::fg`].
    pub fn color(self, c: Color) -> Self {
        self.fg(c)
    }
    /// Overrides the inset border ring `(color, width_pt)` inside the rounded background.
    pub fn ring(mut self, color: Color, width: f32) -> Self {
        if width > 0.0 && width.is_finite() {
            self.custom_mut().ring = Some((color, width));
        } else if let Some(custom) = self.custom.as_deref_mut() {
            custom.ring = None;
            if custom.is_empty() {
                self.custom = None;
            }
        }
        self
    }
    /// Overrides the horizontal padding around each highlighted line, in points.
    pub fn pad(mut self, pad: f32) -> Self {
        self.custom_mut().pad = Some(pad);
        self
    }
    /// Overrides the corner radius of each highlighted line, in points (`0.0` for CSS `::highlight`).
    pub fn radius(mut self, radius: f32) -> Self {
        self.custom_mut().radius = Some(radius.max(0.0));
        self
    }
    /// Overrides the vertical padding above ascent and below descent on each line, in points.
    pub fn vpad(mut self, vpad: f32) -> Self {
        self.custom_mut().vpad = Some(vpad.max(0.0));
        self
    }
    /// Draws a strikethrough line through the highlighted text.
    pub fn strike(mut self) -> Self {
        self.custom_mut().strike = true;
        self
    }
    /// Sets a key for [`Tx::scroll_into_view`](rune::Tx::scroll_into_view),
    /// [`Cx::layout`](rune::Cx::layout) and [`Runtime::find`](rune::Runtime::find). When unset,
    /// the highlight is reachable under [`Markdown::highlight_key`]`(index)`.
    pub fn key(self, key: impl Into<String>) -> Self {
        self.key_inner(key.into())
    }

    fn key_inner(mut self, key: String) -> Self {
        self.custom_mut().key = Some(key);
        self
    }
}

impl std::hash::Hash for Highlight {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        let bits = |v: Option<f32>| v.map(|x| if x == 0.0 { 0 } else { x.to_bits() });
        self.current.hash(state);
        match self.custom.as_deref() {
            None => (
                None::<Color>,
                None::<Color>,
                None::<(Color, u32)>,
                None::<u32>,
                None::<u32>,
                None::<u32>,
                None::<&str>,
                false,
            )
                .hash(state),
            Some(HighlightCustom { bg, fg, ring, pad, radius, vpad, key, strike }) => (
                *bg,
                *fg,
                ring.map(|(c, w)| (c, if w == 0.0 { 0 } else { w.to_bits() })),
                bits(*pad),
                bits(*radius),
                bits(*vpad),
                key.as_deref(),
                *strike,
            )
                .hash(state),
        }
    }
}

/// An item accepted by [`Markdown::highlights`]: a `Range<usize>`, a match `Vec<Range<usize>>`
/// from [`find`], or either paired with a [`Highlight`] (by value or reference).
pub trait HighlightItem: Sized {
    fn into_highlight(self) -> (Range<usize>, Highlight);
    #[doc(hidden)]
    fn into_ranges(self) -> (Vec<Range<usize>>, Highlight) {
        let (r, h) = self.into_highlight();
        (vec![r], h)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    use super::*;

    fn hl_hash(h: &Highlight) -> u64 {
        let mut s = DefaultHasher::new();
        h.hash(&mut s);
        s.finish()
    }

    #[test]
    fn highlight_compact_layout_and_eq_hash_parity() {
        #[cfg(target_pointer_width = "64")]
        assert!(std::mem::size_of::<Highlight>() <= 16, "Highlight inline size must stay <= 16 B");

        let plain = Highlight::new();
        let active = Highlight::current();
        assert!(plain.custom().is_none(), "plain Highlight must not allocate custom box");
        assert!(active.custom().is_none(), "current Highlight must not allocate custom box");
        assert_ne!(plain, active);

        // Zero / negative / non-finite ring widths keep `custom: None` and match default eq + hash.
        for w in [0.0, -0.0, -2.0, f32::NAN, f32::INFINITY] {
            let h = Highlight::new().ring(Color::WHITE, w);
            assert!(h.custom().is_none(), "invalid ring width {w:?} must not allocate");
            assert_eq!(h, plain);
            assert_eq!(hl_hash(&h), hl_hash(&plain));
        }

        // Setting ring then clearing it back to 0.0 collapses `custom` back to `None`.
        let cleared_plain = Highlight::new().ring(Color::WHITE, 1.5).ring(Color::WHITE, 0.0);
        assert!(cleared_plain.custom().is_none());
        assert_eq!(cleared_plain, plain);
        assert_eq!(hl_hash(&cleared_plain), hl_hash(&plain));

        let cleared_active = Highlight::current().ring(Color::WHITE, 1.5).ring(Color::WHITE, 0.0);
        assert!(cleared_active.custom().is_none());
        assert_eq!(cleared_active, active);
        assert_eq!(hl_hash(&cleared_active), hl_hash(&active));

        // Clearing ring while other overrides remain preserves those overrides and eq + hash.
        let with_bg = Highlight::new().bg(Color::WHITE);
        let with_bg_cleared_ring = Highlight::new().bg(Color::WHITE).ring(Color::BLACK, 1.5).ring(Color::BLACK, 0.0);
        assert_eq!(with_bg_cleared_ring, with_bg);
        assert_eq!(hl_hash(&with_bg_cleared_ring), hl_hash(&with_bg));

        // Signed-zero parity on pad / radius / vpad.
        let pos_zero = Highlight::new().pad(0.0).radius(0.0).vpad(0.0);
        let neg_zero = Highlight::new().pad(-0.0).radius(-0.0).vpad(-0.0);
        assert_eq!(pos_zero, neg_zero);
        assert_eq!(hl_hash(&pos_zero), hl_hash(&neg_zero));

        // Full custom override round-trip.
        let full = Highlight::current()
            .bg(Color::WHITE)
            .fg(Color::BLACK)
            .ring(Color::WHITE, 2.0)
            .pad(3.0)
            .radius(4.0)
            .vpad(1.5)
            .key("match-0");
        assert_ne!(full, active);
        let c = full.custom().expect("custom overrides allocated");
        assert_eq!(c.bg, Some(Color::WHITE));
        assert_eq!(c.fg, Some(Color::BLACK));
        assert_eq!(c.ring, Some((Color::WHITE, 2.0)));
        assert_eq!(c.pad, Some(3.0));
        assert_eq!(c.radius, Some(4.0));
        assert_eq!(c.vpad, Some(1.5));
        assert_eq!(c.key.as_deref(), Some("match-0"));
        assert!(!c.strike);

        // Strike changes equality and hash (so memoised blocks redraw) without growing Highlight.
        let struck = Highlight::new().strike();
        assert!(struck.is_strike());
        assert!(!plain.is_strike());
        assert_ne!(struck, plain);
        assert_ne!(hl_hash(&struck), hl_hash(&plain));
        assert!(struck.resolved_key_matches(3, &Markdown::highlight_key(3)));
        assert!(full.resolved_key_matches(3, "match-0"));
        assert!(!full.resolved_key_matches(3, &Markdown::highlight_key(3)));
    }
}
