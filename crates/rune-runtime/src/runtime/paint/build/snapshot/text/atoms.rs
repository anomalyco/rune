//! Resolved per-cluster line-decoration styles for [`Runtime::frame_snapshot`].

use super::super::super::*;

/// Resolved line-decoration styles covering one cluster or text sub-run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct RunDeco {
    #[doc(hidden)] pub underline: Option<crate::DecorationStyle>,
    #[doc(hidden)] pub strikethrough: Option<crate::DecorationStyle>,
    #[doc(hidden)] pub overline: Option<crate::DecorationStyle>,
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