//! Monospace tab stops and space widening.
use super::*;

/// Tab stops in monospace text: a tab shapes as a space and widens to the next
/// `tab_columns`-column stop (default 4). Returns the UTF-8 byte index of each tab in monospace
/// text (mono spans, or all of it in a mono style) paired with the columns it fills to reach the
/// next stop. Columns count from the start of the line or of the monospace run, whichever is
/// later.
pub(crate) fn mono_tab_stops(
    text: &str,
    spans: &[Span],
    mono_style: bool,
    tab_columns: NonZeroU8,
) -> Vec<(usize, u32)> {
    mono_tab_stops_with_styles(text, spans, &[], mono_style, tab_columns)
}

/// Like [`mono_tab_stops`], also honoring per-range [`SpanStyle::family`] overrides
/// (`SpanFamily::Mono` / `SpanFamily::SystemMono` enabling monospace tab stops and non-mono
/// overrides disabling them within their range).
pub(crate) fn mono_tab_stops_with_styles(
    text: &str,
    spans: &[Span],
    span_styles: &[SpanStyle],
    mono_style: bool,
    tab_columns: NonZeroU8,
) -> Vec<(usize, u32)> {
    let stop = u32::from(tab_columns.get());
    let mut out = Vec::new();
    let scan_run = |out: &mut Vec<(usize, u32)>, start: usize, run: &str| {
        let mut column = 0u32;
        if run.is_ascii() {
            for (i, ch) in run.char_indices() {
                match ch {
                    '\n' => column = 0,
                    '\t' => {
                        let fill = stop - column % stop;
                        out.push((start + i, fill));
                        column += fill;
                    }
                    _ => column += 1,
                }
            }
        } else {
            for (i, grapheme) in crate::segmenter::grapheme_indices(run) {
                match grapheme {
                    "\n" | "\r\n" => column = 0,
                    "\t" => {
                        let fill = stop - column % stop;
                        out.push((start + i, fill));
                        column += fill;
                    }
                    _ => column += super::super::mono_cells::tab_grapheme_columns(grapheme),
                }
            }
        }
    };
    let len = text.len();
    let has_non_mono_override = span_styles
        .iter()
        .any(|s| s.start() < s.end() && s.span_family().is_some_and(|f| !f.is_mono()));
    if mono_style && !has_non_mono_override {
        scan_run(&mut out, 0, text);
        return out;
    }
    let regions: Vec<(usize, usize)> = if has_non_mono_override {
        let mut entries: Vec<(std::ops::Range<usize>, bool)> = Vec::new();
        if mono_style {
            entries.push((0..len, true));
        }
        for s in spans {
            if s.mono && s.start < s.end {
                entries.push(((s.start as usize).min(len)..(s.end as usize).min(len), true));
            }
        }
        for s in span_styles {
            if let Some(fam) = s.span_family()
                && s.start() < s.end()
            {
                entries.push((
                    (s.start() as usize).min(len)..(s.end() as usize).min(len),
                    fam.is_mono(),
                ));
            }
        }
        let map = super::super::span_map::SpanMap::new(entries);
        let mut merged: Vec<(usize, usize)> = Vec::new();
        map.for_each_in(0..len, |r, is_mono| {
            if is_mono == Some(true) {
                match merged.last_mut() {
                    Some((_, end)) if *end == r.start => *end = r.end,
                    _ => merged.push((r.start, r.end)),
                }
            }
        });
        merged
    } else {
        let mut merged: Vec<(usize, usize)> = spans
            .iter()
            .filter(|s| s.mono && s.start < s.end)
            .map(|s| ((s.start as usize).min(len), (s.end as usize).min(len)))
            .chain(
                span_styles
                    .iter()
                    .filter(|s| {
                        s.start() < s.end() && s.span_family().is_some_and(SpanFamily::is_mono)
                    })
                    .map(|s| ((s.start() as usize).min(len), (s.end() as usize).min(len))),
            )
            .filter(|&(a, b)| a < b)
            .collect();
        rune_core::sort::small_sort_unstable_by(&mut merged, |a, b| a < b);
        merged.dedup_by(|next, prev| {
            let joined = next.0 <= prev.1;
            if joined {
                prev.1 = prev.1.max(next.1);
            }
            joined
        });
        merged
    };
    for (start, end) in regions {
        let Some(run) = text.get(start..end) else {
            continue;
        };
        scan_run(&mut out, start, run);
    }
    out
}

impl TextSystem {
    #[cfg(test)]
    pub(crate) fn mono_tab_widening(
        &mut self,
        tabs: &[(usize, u32)],
        spans: &[Span],
        style: TextStyle,
        scale: f32,
    ) -> Vec<(std::ops::Range<usize>, f32)> {
        self.mono_tab_widening_for_keep(tabs, spans, &[], style, scale, Keep::Cached)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn mono_tab_widening_for_keep(
        &mut self,
        tabs: &[(usize, u32)],
        spans: &[Span],
        span_styles: &[SpanStyle],
        style: TextStyle,
        scale: f32,
        keep: Keep,
    ) -> Vec<(std::ops::Range<usize>, f32)> {
        let mono_style = matches!(style.family, Family::Mono | Family::SystemMono);
        let default_family = if mono_style {
            style.family
        } else {
            Family::Mono
        };
        let style_families = if span_styles
            .iter()
            .any(|s| s.span_family().is_some_and(SpanFamily::is_mono))
        {
            super::super::span_map::SpanMap::new(span_styles.iter().filter_map(|s| {
                let fam = match s.span_family()? {
                    SpanFamily::Mono => Family::Mono,
                    SpanFamily::SystemMono => Family::SystemMono,
                    SpanFamily::Sans | SpanFamily::Named(_) => return None,
                };
                Some((s.start() as usize..s.end() as usize, fam))
            }))
        } else {
            super::super::span_map::SpanMap::empty()
        };
        let sizes = super::super::span_map::SpanMap::new(
            spans
                .iter()
                .filter_map(|s| s.size.map(|v| (s.start as usize..s.end as usize, v))),
        );
        let weights = super::super::span_map::SpanMap::new(
            spans
                .iter()
                .filter_map(|s| s.weight.map(|v| (s.start as usize..s.end as usize, v))),
        );
        let italics = super::super::span_map::SpanMap::new(
            spans
                .iter()
                .filter_map(|s| s.italic.then_some((s.start as usize..s.end as usize, ()))),
        );
        let mut last_probe: Option<((Family, u32, u32, bool), f32)> = None;
        let mut widen: Vec<(std::ops::Range<usize>, f32)> = Vec::with_capacity(tabs.len());
        for &(at, columns) in tabs {
            if columns <= 1 {
                continue;
            }
            let fam = style_families.get(at).unwrap_or(default_family);
            let sz = sizes.get(at).unwrap_or(style.size);
            let wt = weights.get(at).unwrap_or(style.weight);
            let it = style.italic || italics.get(at).is_some();
            let probe_key = (fam, sz.to_bits(), wt.to_bits(), it);
            let col_pt = match last_probe {
                Some((k, v)) if k == probe_key => v,
                _ => {
                    let probe = TextStyle {
                        family: fam,
                        size: sz,
                        weight: wt,
                        italic: it,
                        ..style
                    };
                    let shaped = self.shaped;
                    let l = if keep == Keep::Cached {
                        self.layout_rich(" ", &[], probe, scale, None)
                    } else {
                        self.layout_input_mode(
                            &TextInput::plain(" ", &[], probe),
                            scale,
                            None,
                            Alignment::Start,
                            Keep::Secret,
                            false,
                            false,
                            true,
                        )
                    };
                    self.shaped = shaped;
                    let adv = l.cluster_at_byte(0)
                        .map_or(0.0, |c| c.advance() / scale);
                    last_probe = Some((probe_key, adv));
                    adv
                }
            };
            if col_pt <= 0.0 {
                continue;
            }
            let add = (columns - 1) as f32 * col_pt;
            match widen.last_mut() {
                Some((r, last_add)) if r.end == at && (*last_add - add).abs() < 1e-4 => {
                    r.end = at + 1
                }
                _ => widen.push((at..at + 1, add)),
            }
        }
        widen
    }
}

/// Replaces every ASCII tab with an ASCII space in a single pass starting at `first_tab`,
/// bulk-copying clean UTF-8 spans into one exact-capacity `String`.
pub(in crate::layout) fn replace_tabs_with_spaces(text: &str, first_tab: usize) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    out.push_str(&text[..first_tab]);
    let mut i = first_tab;
    while i < bytes.len() {
        if bytes[i] == b'\t' {
            out.push(' ');
            i += 1;
        } else {
            let start = i;
            i += 1;
            while i < bytes.len() && bytes[i] != b'\t' {
                i += 1;
            }
            out.push_str(&text[start..i]);
        }
    }
    out
}
