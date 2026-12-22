//! Resolved per-cluster span attributes, line decorations, and link indices for
//! [`Runtime::frame_snapshot`].

use std::sync::Arc;

use super::super::super::*;
pub(crate) use crate::runtime::paint::content::text::glyphs::cold::{
    FlatByteMap, index_highlight_fg,
};

/// Resolved line-decoration styles covering one cluster or text sub-run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct RunDeco {
    #[doc(hidden)] pub underline: Option<crate::DecorationStyle>,
    #[doc(hidden)] pub strikethrough: Option<crate::DecorationStyle>,
    #[doc(hidden)] pub overline: Option<crate::DecorationStyle>,
}

/// Pre-indexed per-byte lookup for span foreground colour and layout-affecting underline.
///
/// Uses direct `partition_point` with zero allocation when `spans` is already non-empty, sorted,
/// and pairwise disjoint; otherwise delegates to [`FlatByteMap`] (zero-allocation inline scan up
/// to `FLAT_LINEAR_MAX`, `O(log N)` above it).
pub(crate) enum SpanAttrIndex<'a> {
    Empty,
    Disjoint { spans: &'a [crate::text::Span], has_color: bool, has_underline: bool },
    Mapped { color: FlatByteMap<Color>, underline: FlatByteMap<bool> },
}

impl<'a> SpanAttrIndex<'a> {
    pub(crate) fn new(spans: &'a [crate::text::Span]) -> Self {
        let (mut has_color, mut has_underline, mut disjoint, mut prev_end) =
            (false, false, true, 0u32);
        for s in spans {
            if s.start < s.end {
                if s.start < prev_end {
                    disjoint = false;
                } else {
                    prev_end = s.end;
                }
                has_color |= s.color.is_some();
                has_underline |= s.underline.is_some_and(|c| c.a > 0.0);
            } else {
                disjoint = false;
            }
        }
        if !has_color && !has_underline {
            return Self::Empty;
        }
        if disjoint {
            return Self::Disjoint { spans, has_color, has_underline };
        }
        let color = if has_color {
            FlatByteMap::from_last_wins(spans.iter().filter_map(|s| {
                (s.start < s.end)
                    .then_some(s.color)
                    .flatten()
                    .map(|c| (s.start as usize, s.end as usize, c))
            }))
        } else {
            FlatByteMap::Empty
        };
        let underline = if has_underline {
            FlatByteMap::from_last_wins(spans.iter().filter_map(|s| {
                (s.start < s.end && s.affects_layout()).then(|| {
                    (s.start as usize, s.end as usize, s.underline.is_some_and(|c| c.a > 0.0))
                })
            }))
        } else {
            FlatByteMap::Empty
        };
        Self::Mapped { color, underline }
    }

    #[inline]
    pub(crate) fn color_and_underline(&self, byte: u32) -> (Option<Color>, bool) {
        match self {
            Self::Empty => (None, false),
            Self::Disjoint { spans, has_color, has_underline } => {
                let idx = spans.partition_point(|s| s.end <= byte);
                let Some(s) = spans.get(idx).filter(|s| s.start <= byte) else {
                    return (None, false);
                };
                let color = if *has_color { s.color } else { None };
                let underline = *has_underline
                    && s.affects_layout()
                    && s.underline.is_some_and(|c| c.a > 0.0);
                (color, underline)
            }
            Self::Mapped { color, underline } => {
                let b = byte as usize;
                (color.get(b), underline.get(b).unwrap_or(false))
            }
        }
    }
}

/// Pre-indexed per-channel last-wins line-decoration maps matching [`resolve_byte_deco`] and
/// terminal-grid row/cell decoration precedence.
#[derive(Default)]
pub(crate) struct ByteDecoIndex {
    underline: FlatByteMap<crate::DecorationStyle>,
    strikethrough: FlatByteMap<crate::DecorationStyle>,
    overline: FlatByteMap<crate::DecorationStyle>,
}

impl ByteDecoIndex {
    pub(crate) fn from_spec(spec: &TextSpec, elided: Option<Elision>) -> Self {
        let cold = &spec.cold;
        if cold.double_underlines.is_empty()
            && cold.strikes.is_empty()
            && cold.double_strikes.is_empty()
            && cold.overlines.is_empty()
            && cold.text_decorations.is_empty()
        {
            return Self::default();
        }
        let tds = &cold.text_decorations;
        Self {
            underline: deco_channel(
                cold.double_underlines
                    .iter()
                    .map(|&(a, b, _)| (a, b, crate::DecorationStyle::Double)),
                tds,
                crate::text::DecorationLine::Underline,
                elided,
            ),
            strikethrough: deco_channel(
                cold.strikes
                    .iter()
                    .map(|&(a, b, _)| (a, b, crate::DecorationStyle::Solid))
                    .chain(
                        cold.double_strikes
                            .iter()
                            .map(|&(a, b, _)| (a, b, crate::DecorationStyle::Double)),
                    ),
                tds,
                crate::text::DecorationLine::Strikethrough,
                elided,
            ),
            overline: deco_channel(
                cold.overlines
                    .iter()
                    .map(|&(a, b, _)| (a, b, crate::DecorationStyle::Solid)),
                tds,
                crate::text::DecorationLine::Overline,
                elided,
            ),
        }
    }

    pub(crate) fn from_decorations(decorations: &[crate::text::TextDecoration]) -> Self {
        if decorations.is_empty() {
            return Self::default();
        }
        Self {
            underline: deco_channel(
                std::iter::empty(),
                decorations,
                crate::text::DecorationLine::Underline,
                None,
            ),
            strikethrough: deco_channel(
                std::iter::empty(),
                decorations,
                crate::text::DecorationLine::Strikethrough,
                None,
            ),
            overline: deco_channel(
                std::iter::empty(),
                decorations,
                crate::text::DecorationLine::Overline,
                None,
            ),
        }
    }

    #[inline]
    pub(crate) fn resolve(&self, cbyte: usize, base_underline: bool) -> RunDeco {
        RunDeco {
            underline: self
                .underline
                .get(cbyte)
                .or(base_underline.then_some(crate::DecorationStyle::Solid)),
            strikethrough: self.strikethrough.get(cbyte),
            overline: self.overline.get(cbyte),
        }
    }
}

/// First-wins inline hyperlink index pairing resolved URLs with a [`FlatByteMap<usize>`].
#[derive(Default)]
pub(crate) struct LinkIndex {
    urls: Vec<Arc<str>>,
    map: FlatByteMap<usize>,
}

impl LinkIndex {
    pub(crate) fn from_spec(spec: &TextSpec, elided: Option<Elision>) -> Self {
        if spec.cold.links.is_empty() {
            return Self::default();
        }
        let mut urls: Vec<Arc<str>> = Vec::new();
        let map = FlatByteMap::from_first_wins(spec.cold.links.iter().filter_map(|l| {
            let url = selection::link_menu::link_url(spec, l)?;
            let (a, b) = map_elide(l.start, l.end, elided, true)?;
            let idx = urls.len();
            urls.push(Arc::<str>::from(url));
            Some((a, b, idx))
        }));
        Self { urls, map }
    }

    #[inline]
    pub(crate) fn get(&self, cbyte: usize, fallback: Option<&Arc<str>>) -> Option<Arc<str>> {
        self.map
            .get(cbyte)
            .and_then(|idx| self.urls.get(idx).cloned())
            .or_else(|| fallback.cloned())
    }
}

#[inline]
fn map_elide(start: u32, end: u32, elided: Option<Elision>, link: bool) -> Option<(usize, usize)> {
    let (a, b) = elided.map_or(
        (start as usize, end as usize),
        |e| e.mark(start as usize, end as usize, link),
    );
    (a < b).then_some((a, b))
}

fn deco_channel(
    base: impl Iterator<Item = (u32, u32, crate::DecorationStyle)>,
    decorations: &[crate::text::TextDecoration],
    line: crate::text::DecorationLine,
    elided: Option<Elision>,
) -> FlatByteMap<crate::DecorationStyle> {
    let from_base =
        base.filter_map(|(s, e, st)| map_elide(s, e, elided, false).map(|(a, b)| (a, b, st)));
    let from_td = decorations.iter().filter_map(|td| {
        if td.decoration_line() != line || !td.decoration_color().is_none_or(|c| c.a > 0.0) {
            return None;
        }
        map_elide(td.start, td.end, elided, false).map(|(a, b)| (a, b, td.decoration_style()))
    });
    FlatByteMap::from_last_wins(from_base.chain(from_td))
}

#[doc(hidden)] pub fn resolve_byte_deco(
    spec: &TextSpec,
    elided: Option<Elision>,
    link_fx: &selection::links::LinkFx,
    has_range_decos: bool,
    cbyte: usize,
    span_underline: bool,
) -> RunDeco {
    let mut out = RunDeco::default();
    if span_underline || (!link_fx.is_empty() && link_fx.has_underline(cbyte as u32)) {
        out.underline = Some(crate::DecorationStyle::Solid);
    }
    if !has_range_decos {
        return out;
    }
    let contains = |start: u32, end: u32| {
        let (a, b) = elided.map_or((start as usize, end as usize), |e| e.mark(start as usize, end as usize, false));
        (a..b).contains(&cbyte)
    };
    if spec.cold.double_underlines.iter().any(|&(a, b, _)| contains(a, b)) {
        out.underline = Some(crate::DecorationStyle::Double);
    }
    if spec.cold.strikes.iter().any(|&(a, b, _)| contains(a, b)) {
        out.strikethrough = Some(crate::DecorationStyle::Solid);
    }
    if spec.cold.double_strikes.iter().any(|&(a, b, _)| contains(a, b)) {
        out.strikethrough = Some(crate::DecorationStyle::Double);
    }
    if spec.cold.overlines.iter().any(|&(a, b, _)| contains(a, b)) {
        out.overline = Some(crate::DecorationStyle::Solid);
    }
    for td in &spec.cold.text_decorations {
        if td.decoration_color().is_none_or(|c| c.a > 0.0) && contains(td.start, td.end) {
            match td.decoration_line() {
                crate::text::DecorationLine::Underline => out.underline = Some(td.decoration_style()),
                crate::text::DecorationLine::Strikethrough => out.strikethrough = Some(td.decoration_style()),
                crate::text::DecorationLine::Overline => out.overline = Some(td.decoration_style()),
            }
        }
    }
    out
}
