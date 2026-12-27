//! Run matching and coverage checks for on-demand font rules against a shaped Parley layout.

use std::ops::{ControlFlow, Range};

use crate::fonts::css::FontFamilyName;
use crate::fonts::shaped_runs::ShapedLayoutRuns;

use crate::fonts::collection::FontCollection;
use crate::fonts::locale::{Attributes, FontStyle, FontWeight, FontWidth};
use rune_core::tok::TextStyle;

use crate::fonts::aliases::FamilyAliases;
use crate::fonts::fallback::Route;
use crate::fonts::system_fonts::emoji_family_list;
use rune_text_types::Span;

use super::{FetchStatus, OnDemandState};

trait UncoveredRanges {
    fn visit_uncovered(
        &self,
        is_platform_blob: fn(u64) -> bool,
        visit: &mut dyn FnMut(Range<usize>) -> ControlFlow<()>,
    );
}

impl<L: ShapedLayoutRuns> UncoveredRanges for L {
    fn visit_uncovered(
        &self,
        is_platform_blob: fn(u64) -> bool,
        visit: &mut dyn FnMut(Range<usize>) -> ControlFlow<()>,
    ) {
        self.for_each_uncovered_range(is_platform_blob, visit);
    }
}

trait FamilyRanges {
    fn count(&self) -> usize;
    fn range_at(&self, index: usize) -> (usize, usize);
    fn stack_at(&self, index: usize) -> &[FontFamilyName<'static>];
}

struct FamilySlice<'a, S>(&'a [(Range<usize>, S)]);

impl<S: AsRef<[FontFamilyName<'static>]>> FamilyRanges for FamilySlice<'_, S> {
    fn count(&self) -> usize {
        self.0.len()
    }

    fn range_at(&self, index: usize) -> (usize, usize) {
        let range = &self.0[index].0;
        (range.start, range.end)
    }

    fn stack_at(&self, index: usize) -> &[FontFamilyName<'static>] {
        self.0[index].1.as_ref()
    }
}

struct MatchQuery<'a> {
    layout: &'a dyn UncoveredRanges,
    text: &'a str,
    style: TextStyle,
    spans: &'a [Span],
    sans: &'a [FontFamilyName<'a>],
    mono: &'a [FontFamilyName<'a>],
    span_families: &'a dyn FamilyRanges,
    script_families: &'a dyn FamilyRanges,
    routes: &'a [(Range<usize>, Route)],
}

#[derive(Clone, Copy)]
struct StyleSpan {
    start: usize,
    end: usize,
    max_end: usize,
    ord: usize,
    weight: Option<f32>,
    italic: bool,
    mono: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StackKey {
    Sans,
    Mono,
    Span(usize),
}

struct StyleCursor {
    cursor: usize,
    last_at: Option<usize>,
    active: Vec<StyleSpan>,
}

impl StyleCursor {
    fn new() -> Self {
        Self {
            cursor: 0,
            last_at: None,
            active: Vec::new(),
        }
    }

    fn reset(&mut self) {
        self.cursor = 0;
        self.last_at = None;
        self.active.clear();
    }

    fn resolve(&mut self, spans: &[StyleSpan], style: TextStyle, at: usize) -> (f32, bool, bool) {
        if spans.is_empty() {
            return (style.weight, style.italic, false);
        }
        // `for_each_uncovered_range` visits visual line/cluster order, which can step backwards
        // across bidi/RTL runs; rewind via prefix `max_end` (`O(log S_s + scanned)`, up to
        // `O(S_s)`). Forward queries revisit overlapping spans (`O(Q + S_s + sum |active|)` —
        // `O(Q + S_s)` for bounded overlap, worst-case `O(Q * S_s)` if all spans overlap).
        if self.last_at.is_some_and(|prev| at < prev) {
            self.active.clear();
            self.cursor = spans.partition_point(|s| s.max_end <= at);
        } else {
            self.active.retain(|s| s.end > at);
        }
        while let Some(&entry) = spans.get(self.cursor) {
            if entry.start > at {
                break;
            }
            self.cursor += 1;
            if entry.end > at {
                self.active.push(entry);
            }
        }
        self.last_at = Some(at);

        let mut weight = style.weight;
        let mut weight_ord: Option<usize> = None;
        let mut italic = style.italic;
        let mut mono = false;
        for entry in &self.active {
            if let Some(w) = entry.weight
                && weight_ord.is_none_or(|best| entry.ord > best)
            {
                weight = w;
                weight_ord = Some(entry.ord);
            }
            italic |= entry.italic;
            mono |= entry.mono;
        }
        (weight, italic, mono)
    }
}

fn collect_style_spans(spans: &[Span], text_len: usize) -> Vec<StyleSpan> {
    let mut out: Vec<StyleSpan> = Vec::new();
    let mut sorted = true;
    let mut prev_start = 0usize;
    for (ord, s) in spans.iter().enumerate() {
        if s.weight.is_none() && !s.italic && !s.mono {
            continue;
        }
        let start = (s.start as usize).min(text_len);
        let end = (s.end as usize).min(text_len);
        if start >= end {
            continue;
        }
        if start < prev_start {
            sorted = false;
        }
        prev_start = start;
        out.push(StyleSpan {
            start,
            end,
            max_end: end,
            ord,
            weight: s.weight,
            italic: s.italic,
            mono: s.mono,
        });
    }
    if !sorted {
        rune_core::sort::small_sort_unstable_by(&mut out, |a, b| {
            (a.start, a.ord) < (b.start, b.ord)
        });
    }
    let mut running_max = 0usize;
    for entry in &mut out {
        running_max = running_max.max(entry.end);
        entry.max_end = running_max;
    }
    out
}

fn rfind_family_idx(ranges: &dyn FamilyRanges, at: usize) -> Option<usize> {
    for i in (0..ranges.count()).rev() {
        let (start, end) = ranges.range_at(i);
        if start <= at && at < end {
            return Some(i);
        }
    }
    None
}

fn push_boundary_cuts(text: &str, start: usize, end: usize, cuts: &mut Vec<usize>) {
    let len = text.len();
    let a = start.min(len);
    let b = end.min(len);
    if text.is_char_boundary(a) {
        cuts.push(a);
    }
    if text.is_char_boundary(b) {
        cuts.push(b);
    }
}

fn collect_cuts(
    text: &str,
    style_spans: &[StyleSpan],
    query: &MatchQuery<'_>,
    has_any_emoji_route: bool,
    cuts: &mut Vec<usize>,
) {
    let len = text.len();
    let emoji_cuts = if has_any_emoji_route { query.routes.len() * 2 } else { 0 };
    cuts.reserve(
        2 + style_spans.len() * 2
            + query.span_families.count() * 2
            + query.script_families.count() * 2
            + emoji_cuts,
    );
    cuts.push(0);
    cuts.push(len);
    for entry in style_spans {
        if text.is_char_boundary(entry.start) {
            cuts.push(entry.start);
        }
        if text.is_char_boundary(entry.end) {
            cuts.push(entry.end);
        }
    }
    for i in 0..query.span_families.count() {
        let (start, end) = query.span_families.range_at(i);
        push_boundary_cuts(text, start, end, cuts);
    }
    for i in 0..query.script_families.count() {
        let (start, end) = query.script_families.range_at(i);
        push_boundary_cuts(text, start, end, cuts);
    }
    if has_any_emoji_route {
        for (r, route) in query.routes {
            if *route == Route::Emoji {
                push_boundary_cuts(text, r.start, r.end, cuts);
            }
        }
    }
    rune_core::sort::sort_usize(cuts);
    cuts.dedup();
}

fn stack_mentions_family(stack: &[FontFamilyName<'_>], target: &str) -> bool {
    stack.iter().any(|f| {
        matches!(f, FontFamilyName::Named(name) if name.eq_ignore_ascii_case(target))
    })
}

fn family_covers_char(
    aliases: &FamilyAliases,
    fonts: &FontCollection,
    family: &str,
    ch: char,
    weight: f32,
    italic: bool,
) -> bool {
    let Some(id) = aliases.resolve_id(fonts, family) else {
        return false;
    };
    let font_style = if italic { FontStyle::Italic } else { FontStyle::Normal };
    let attributes = Attributes::new(FontWidth::NORMAL, font_style, FontWeight::new(weight));
    fonts
        .for_each_matching_face(id, attributes, |face| {
            if face.allows_char(ch)
                && face
                    .charmap_index()
                    .charmap(face.blob().as_ref())
                    .is_some_and(|map| map.map(ch).is_some_and(|gid| gid != 0))
            {
                std::ops::ControlFlow::Break(())
            } else {
                std::ops::ControlFlow::Continue(())
            }
        })
        .is_break()
}

fn match_uncovered(
    state: &mut OnDemandState,
    urls: &mut Vec<String>,
    ch: char,
    weight: f32,
    italic: bool,
    ascii: bool,
) -> bool {
    let mut claimed = false;
    for i in 0..state.rules.len() {
        let url_idx = state.rules[i].url_idx;
        if state.urls[url_idx].status != FetchStatus::Idle || state.rules[i].family.is_some() {
            continue;
        }
        if ascii && !state.rules[i].matches_ascii {
            continue;
        }
        if state.rules[i].matches_weight(weight)
            && state.rules[i].matches_italic(italic)
            && state.rules[i].matches_char(ch)
            && let Some(url) = state.mark_loading(url_idx)
        {
            urls.push(url);
            claimed = true;
        }
    }
    claimed
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub fn collect_matching_urls<S: AsRef<[FontFamilyName<'static>]>>(
    state: &mut OnDemandState,
    aliases: &FamilyAliases,
    fonts: &FontCollection,
    layout: &impl ShapedLayoutRuns,
    text: &str,
    style: TextStyle,
    spans: &[Span],
    sans: &[FontFamilyName<'_>],
    mono: &[FontFamilyName<'_>],
    span_families: &[(Range<usize>, S)],
    script_families: &[(Range<usize>, S)],
    routes: &[(Range<usize>, Route)],
    preferred_emoji: Option<&str>,
) -> Vec<String> {
    let span_families = FamilySlice(span_families);
    let script_families = FamilySlice(script_families);
    let query = MatchQuery {
        layout,
        text,
        style,
        spans,
        sans,
        mono,
        span_families: &span_families,
        script_families: &script_families,
        routes,
    };
    collect_matching_urls_inner(state, aliases, fonts, &query, preferred_emoji)
}

#[inline(never)]
fn collect_matching_urls_inner(
    state: &mut OnDemandState,
    aliases: &FamilyAliases,
    fonts: &FontCollection,
    query: &MatchQuery<'_>,
    preferred_emoji: Option<&str>,
) -> Vec<String> {
    let text = query.text;
    if text.is_empty() || !state.has_idle() {
        return Vec::new();
    }
    let ascii = text.is_ascii();
    let mut idle = state.idle_summary(ascii);
    if !idle.family && !idle.fallback {
        return Vec::new();
    }
    let mut urls: Vec<String> = Vec::new();
    let mut style_spans: Option<Vec<StyleSpan>> = None;
    let mut sweep = StyleCursor::new();

    if idle.family {
        let emoji_families = match preferred_emoji {
            Some(list) if query.routes.iter().any(|(_, route)| *route == Route::Emoji) => {
                emoji_family_list(list)
            }
            _ => Vec::new(),
        };
        let has_any_emoji_route = !emoji_families.is_empty();
        let len = text.len();
        let sorted_spans: &[StyleSpan] =
            style_spans.insert(collect_style_spans(query.spans, len));
        let single = [0, len];
        let mut cuts_buf: Vec<usize> = Vec::new();
        let cuts: &[usize] = if sorted_spans.is_empty()
            && query.span_families.count() == 0
            && query.script_families.count() == 0
            && !has_any_emoji_route
        {
            &single
        } else {
            collect_cuts(text, sorted_spans, query, has_any_emoji_route, &mut cuts_buf);
            &cuts_buf
        };

        let mut prev_key: Option<(u32, bool, StackKey, Option<usize>, bool)> = None;
        for win in cuts.windows(2) {
            let (a, b) = (win[0], win[1]);
            if a >= b {
                continue;
            }
            let (weight, italic, is_mono) = sweep.resolve(sorted_spans, query.style, a);
            let (active_key, active_stack): (StackKey, &[FontFamilyName<'_>]) =
                if let Some(idx) = rfind_family_idx(query.span_families, a) {
                    (StackKey::Span(idx), query.span_families.stack_at(idx))
                } else if !query.mono.is_empty() && is_mono {
                    (StackKey::Mono, query.mono)
                } else {
                    (StackKey::Sans, query.sans)
                };
            let script_key = rfind_family_idx(query.script_families, a);
            let seg_has_emoji = has_any_emoji_route
                && query
                    .routes
                    .iter()
                    .any(|(r, route)| *route == Route::Emoji && r.start < b && a < r.end);
            let key = (weight.to_bits(), italic, active_key, script_key, seg_has_emoji);
            if !idle.family_ranged && prev_key == Some(key) {
                continue;
            }
            prev_key = Some(key);
            let script_stack = script_key.map(|idx| query.script_families.stack_at(idx));
            let seg = &text[a..b];

            let mut claimed = false;
            for i in 0..state.rules.len() {
                let url_idx = state.rules[i].url_idx;
                if state.urls[url_idx].status != FetchStatus::Idle {
                    continue;
                }
                if ascii && !state.rules[i].matches_ascii {
                    continue;
                }
                let Some(target) = state.rules[i].family.as_deref() else {
                    continue;
                };
                if !state.rules[i].matches_weight(weight) || !state.rules[i].matches_italic(italic)
                {
                    continue;
                }
                let mentioned = stack_mentions_family(active_stack, target)
                    || script_stack.is_some_and(|s| stack_mentions_family(s, target))
                    || (seg_has_emoji && stack_mentions_family(&emoji_families, target));
                if !mentioned {
                    continue;
                }
                let matched = if state.rules[i].unicode_ranges.is_empty() {
                    true
                } else {
                    seg.chars().any(|ch| {
                        state.rules[i].matches_char(ch)
                            && !family_covers_char(aliases, fonts, target, ch, weight, italic)
                    })
                };
                if matched && let Some(url) = state.mark_loading(url_idx) {
                    urls.push(url);
                    claimed = true;
                }
            }
            if claimed {
                idle = state.idle_summary(ascii);
                if !idle.family {
                    break;
                }
            }
        }
    }

    if idle.fallback {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
        let is_platform: fn(u64) -> bool = crate::fonts::platform_face::is_blob;
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser")))]
        let is_platform: fn(u64) -> bool = |_| false;

        sweep.reset();
        query.layout.visit_uncovered(is_platform, &mut |range| {
            let start = range.start.min(text.len());
            let end = range.end.min(text.len());
            if start < end && text.is_char_boundary(start) && text.is_char_boundary(end) {
                let sorted_spans = style_spans
                    .get_or_insert_with(|| collect_style_spans(query.spans, text.len()));
                for (rel, ch) in text[start..end].char_indices() {
                    let (weight, italic, _) = sweep.resolve(sorted_spans, query.style, start + rel);
                    if match_uncovered(state, &mut urls, ch, weight, italic, ascii) {
                        idle = state.idle_summary(ascii);
                        if !idle.fallback {
                            return ControlFlow::Break(());
                        }
                    }
                }
            }
            ControlFlow::Continue(())
        });
    }

    urls
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use crate::fonts::blob::FontBlob;

    use super::super::LazyFont;
    use super::*;

    struct MockLayout {
        uncovered: Vec<Range<usize>>,
        calls: Cell<usize>,
    }

    impl MockLayout {
        fn new(uncovered: Vec<Range<usize>>) -> Self {
            Self {
                uncovered,
                calls: Cell::new(0),
            }
        }
    }

    impl ShapedLayoutRuns for MockLayout {
        fn for_each_visible_run(
            &self,
            _f: impl FnMut(Range<usize>, f32, &FontBlob, u32) -> ControlFlow<()>,
        ) {
        }

        fn for_each_nonempty_run(
            &self,
            _f: impl FnMut(Range<usize>, &FontBlob, u32) -> ControlFlow<()>,
        ) {
        }

        fn for_each_uncovered_range(
            &self,
            _is_platform_blob: fn(u64) -> bool,
            mut f: impl FnMut(Range<usize>) -> ControlFlow<()>,
        ) {
            self.calls.set(self.calls.get() + 1);
            for range in &self.uncovered {
                if f(range.clone()).is_break() {
                    return;
                }
            }
        }
    }

    fn ref_span_style(style: TextStyle, spans: &[Span], at: usize) -> (f32, bool, bool) {
        let mut weight = style.weight;
        let mut italic = style.italic;
        let mut mono = false;
        for s in spans {
            if s.start < s.end && (s.start as usize) <= at && at < (s.end as usize) {
                if let Some(w) = s.weight {
                    weight = w;
                }
                if s.italic {
                    italic = true;
                }
                if s.mono {
                    mono = true;
                }
            }
        }
        (weight, italic, mono)
    }

    struct RefInput<'a> {
        text: &'a str,
        style: TextStyle,
        spans: &'a [Span],
        sans: &'a [FontFamilyName<'a>],
        mono: &'a [FontFamilyName<'a>],
        span_families: &'a [(Range<usize>, &'a [FontFamilyName<'static>])],
        script_families: &'a [(Range<usize>, &'a [FontFamilyName<'static>])],
        routes: &'a [(Range<usize>, Route)],
        uncovered: &'a [Range<usize>],
        preferred_emoji: Option<&'a str>,
    }

    fn ref_collect_urls(
        state: &mut OnDemandState,
        aliases: &FamilyAliases,
        fonts: &FontCollection,
        input: &RefInput<'_>,
    ) -> Vec<String> {
        let text = input.text;
        if text.is_empty() || !state.has_idle() {
            return Vec::new();
        }
        let mut urls: Vec<String> = Vec::new();
        if state.has_idle_family_rules() {
            let emoji_families = match input.preferred_emoji {
                Some(list) if input.routes.iter().any(|(_, r)| *r == Route::Emoji) => {
                    emoji_family_list(list)
                }
                _ => Vec::new(),
            };
            let has_emoji = !emoji_families.is_empty();
            let mut cuts: Vec<usize> = vec![0, text.len()];
            for s in input.spans {
                if s.start < s.end && (s.mono || s.weight.is_some() || s.italic) {
                    push_boundary_cuts(text, s.start as usize, s.end as usize, &mut cuts);
                }
            }
            for (r, _) in input.span_families.iter().chain(input.script_families.iter()) {
                push_boundary_cuts(text, r.start, r.end, &mut cuts);
            }
            if has_emoji {
                for (r, route) in input.routes {
                    if *route == Route::Emoji {
                        push_boundary_cuts(text, r.start, r.end, &mut cuts);
                    }
                }
            }
            cuts.sort_unstable();
            cuts.dedup();
            for win in cuts.windows(2) {
                let (a, b) = (win[0], win[1]);
                if a >= b || !state.has_idle_family_rules() {
                    continue;
                }
                let (weight, italic, is_mono) = ref_span_style(input.style, input.spans, a);
                let active_stack: &[FontFamilyName<'_>] = if let Some((_, sf)) =
                    input.span_families.iter().rfind(|(r, _)| r.start <= a && a < r.end)
                {
                    sf
                } else if !input.mono.is_empty() && is_mono {
                    input.mono
                } else {
                    input.sans
                };
                let script_stack = input
                    .script_families
                    .iter()
                    .rfind(|(r, _)| r.start <= a && a < r.end)
                    .map(|(_, s)| *s);
                let seg_has_emoji = has_emoji
                    && input.routes.iter().any(|(r, rt)| *rt == Route::Emoji && r.start < b && a < r.end);
                for i in 0..state.rules.len() {
                    let url_idx = state.rules[i].url_idx;
                    if state.urls[url_idx].status != FetchStatus::Idle {
                        continue;
                    }
                    let Some(target) = state.rules[i].family.as_deref() else {
                        continue;
                    };
                    if !state.rules[i].matches_weight(weight) || !state.rules[i].matches_italic(italic)
                    {
                        continue;
                    }
                    let mentioned = stack_mentions_family(active_stack, target)
                        || script_stack.is_some_and(|s| stack_mentions_family(s, target))
                        || (seg_has_emoji && stack_mentions_family(&emoji_families, target));
                    if !mentioned {
                        continue;
                    }
                    let matched = state.rules[i].unicode_ranges.is_empty()
                        || text[a..b].chars().any(|ch| {
                            state.rules[i].matches_char(ch)
                                && !family_covers_char(aliases, fonts, target, ch, weight, italic)
                        });
                    if matched && let Some(url) = state.mark_loading(url_idx) {
                        urls.push(url);
                    }
                }
            }
        }
        if state.has_idle_fallback_rules() {
            for range in input.uncovered {
                let start = range.start.min(text.len());
                let end = range.end.min(text.len());
                if start < end && text.is_char_boundary(start) && text.is_char_boundary(end) {
                    for (rel, ch) in text[start..end].char_indices() {
                        let (weight, italic, _) =
                            ref_span_style(input.style, input.spans, start + rel);
                        for i in 0..state.rules.len() {
                            let url_idx = state.rules[i].url_idx;
                            if state.urls[url_idx].status != FetchStatus::Idle
                                || state.rules[i].family.is_some()
                            {
                                continue;
                            }
                            if state.rules[i].matches_weight(weight)
                                && state.rules[i].matches_italic(italic)
                                && state.rules[i].matches_char(ch)
                                && let Some(url) = state.mark_loading(url_idx)
                            {
                                urls.push(url);
                            }
                        }
                        if !state.has_idle_fallback_rules() {
                            return urls;
                        }
                    }
                }
            }
        }
        urls
    }

    fn inverted_range(hi: u32, lo: u32) -> std::ops::RangeInclusive<u32> {
        hi..=lo
    }

    fn build_state(fonts: &[LazyFont]) -> OnDemandState {
        let mut state = OnDemandState::default();
        for font in fonts {
            assert!(state.register(font.clone()));
        }
        state
    }

    #[test]
    fn style_sweep_matches_brute_force_across_orders_and_edges() {
        let text_len = 12;
        let spans = [
            Span::new(6, 10).weight(700.0),
            Span::new(2, 8).weight(300.0),
            Span::new(2, 8).italic(),
            Span::new(0, 4).mono(),
            Span::new(4, 4).weight(900.0).italic().mono(),
            Span::new(9, 3).weight(900.0).italic().mono(),
            Span::new(0, 12).size(20.0),
            Span::new(2, 5).weight(550.0),
            Span::new(10, 20).weight(800.0),
            Span::new(15, 18).weight(100.0),
        ];
        let style = TextStyle::new(16.0, 400.0);
        let sorted = collect_style_spans(&spans, text_len);
        let mut cursor = StyleCursor::new();

        for at in 0..text_len {
            assert_eq!(cursor.resolve(&sorted, style, at), ref_span_style(style, &spans, at));
        }
        for at in (0..text_len).rev() {
            assert_eq!(cursor.resolve(&sorted, style, at), ref_span_style(style, &spans, at));
        }
        for at in [11, 0, 5, 2, 7, 1, 9, 4, 4, 10, 3, 8, 6] {
            assert_eq!(cursor.resolve(&sorted, style, at), ref_span_style(style, &spans, at));
        }

        // Base italic stays true even when overlapping spans leave `italic` false; empty spans ok.
        let base_italic = style.italic();
        cursor.reset();
        let empty = collect_style_spans(&[], text_len);
        assert!(empty.is_empty());
        assert_eq!(cursor.resolve(&empty, base_italic, 0), (400.0, true, false));
        assert_eq!(
            cursor.resolve(&sorted, base_italic, 0),
            ref_span_style(base_italic, &spans, 0)
        );
    }

    #[test]
    fn ascii_early_exit_skips_non_ascii_idle_rules_and_matches_empty_or_ascii_ranges() {
        let aliases = FamilyAliases::default();
        let fonts = FontCollection::new();
        let sans = [FontFamilyName::named("Brand")];
        let empty_fams: &[(Range<usize>, &[FontFamilyName<'static>])] = &[];
        let style = TextStyle::new(16.0, 400.0);

        let mut non_ascii = build_state(&[
            LazyFont::for_family("Brand", "greek.woff2").with_unicode_ranges([0x0370..=0x03FF]),
            LazyFont::for_ranges("cjk.woff2", [0x4E00..=0x9FFF]),
            LazyFont::for_ranges("latin1.woff2", [0x0080..=0x00FF]),
        ]);
        assert!(!non_ascii.register(LazyFont::for_ranges("inverted.woff2", [inverted_range(0x0080, 0x0040)])));
        let layout = MockLayout::new(vec![0..5]);
        let got = collect_matching_urls(
            &mut non_ascii, &aliases, &fonts, &layout, "Hello", style, &[], &sans, &[],
            empty_fams, empty_fams, &[], None,
        );
        assert!(got.is_empty());
        assert_eq!(layout.calls.get(), 0, "ASCII early exit must skip uncovered traversal");

        // Empty `unicode_ranges` and inverted family ranges (normalized to empty) match ASCII.
        let mut unranged = build_state(&[
            LazyFont::for_family("Brand", "brand.woff2"),
            LazyFont::for_family("Brand", "brand-inv.woff2")
                .with_unicode_ranges([inverted_range(0x0080, 0x0040)]),
        ]);
        let got_unranged = collect_matching_urls(
            &mut unranged, &aliases, &fonts, &layout, "Hi", style, &[], &sans, &[],
            empty_fams, empty_fams, &[], None,
        );
        assert_eq!(got_unranged, vec!["brand.woff2", "brand-inv.woff2"]);

        // Inclusive 0x00..=0x7F boundary (`0x7F` DEL) matches ASCII fallback.
        let mut del_state = build_state(&[LazyFont::for_ranges("del.woff2", [0x007F..=0x007F])]);
        let del_layout = MockLayout::new(vec![0..1]);
        let got_del = collect_matching_urls(
            &mut del_state, &aliases, &fonts, &del_layout, "\x7f", style, &[], &[], &[],
            empty_fams, empty_fams, &[], None,
        );
        assert_eq!(got_del, vec!["del.woff2"]);
        assert_eq!(del_layout.calls.get(), 1);

        // Shared URL claimed by family rule clears `idle.fallback` before uncovered traversal.
        let mut shared = build_state(&[
            LazyFont::for_family("Brand", "shared.woff2"),
            LazyFont::for_ranges("shared.woff2", [0x0041..=0x005A]),
        ]);
        let shared_layout = MockLayout::new(vec![0..1]);
        let got_shared = collect_matching_urls(
            &mut shared, &aliases, &fonts, &shared_layout, "A", style, &[], &sans, &[],
            empty_fams, empty_fams, &[], None,
        );
        assert_eq!(got_shared, vec!["shared.woff2"]);
        assert_eq!(shared_layout.calls.get(), 0);
        let shared_idle = shared.idle_summary(false);
        assert!(!shared_idle.family && !shared_idle.family_ranged && !shared_idle.fallback);

        // Mixed non-ASCII family + ASCII fallback reports only fallback for ASCII queries.
        let mut mixed = build_state(&[
            LazyFont::for_family("Brand", "m-greek.woff2").with_unicode_ranges([0x0370..=0x03FF]),
            LazyFont::for_ranges("m-ascii.woff2", [0x0041..=0x005A]),
        ]);
        let mixed_ascii = mixed.idle_summary(true);
        assert!(!mixed_ascii.family && !mixed_ascii.family_ranged && mixed_ascii.fallback);
        let mixed_all = mixed.idle_summary(false);
        assert!(mixed_all.family && mixed_all.family_ranged && mixed_all.fallback);
        mixed.mark_failed("m-ascii.woff2");
        let after_fail = mixed.idle_summary(true);
        assert!(!after_fail.family && !after_fail.fallback);
    }

    #[test]
    fn collect_matching_urls_matches_reference_for_overlaps_bidi_and_generic_slices() {
        let aliases = FamilyAliases::default();
        let fonts = FontCollection::new();
        let rules = [
            LazyFont::for_family("Brand", "greek.woff2").with_unicode_ranges([0x0370..=0x03FF]),
            LazyFont::for_family("Brand", "latin.woff2").with_unicode_ranges([0x0041..=0x005A]),
            LazyFont::for_family("MonoFace", "mono-bold-it.woff2")
                .with_weight(700.0)
                .with_italic(true),
            LazyFont::for_family("SpanFace", "span-300.woff2").with_weight(300.0),
            LazyFont::for_family("ScriptFace", "script.woff2"),
            LazyFont::for_family("EmojiFace", "emoji.woff2"),
            LazyFont::for_ranges("fb-bold.woff2", [0x4E00..=0x9FFF]).with_weight(700.0),
            LazyFont::for_ranges("fb-reg.woff2", [0x0600..=0x06FF]).with_weight(400.0),
        ];
        // "A" (0..1), "Ω" (1..3), "世" (3..6), "م" (6..8), "x" (8..9), "y" (9..10)
        let text = "AΩ世مxy";
        let spans = [
            Span::new(0, 1).weight(400.0),
            Span::new(3, 6).weight(700.0),
            Span::new(8, 10).mono().weight(500.0),
            Span::new(8, 9).weight(700.0).italic(),
            Span::new(9, 10).weight(300.0),
            Span::new(1, 2).weight(900.0),
            Span::new(5, 5).weight(900.0).mono(),
        ];
        let sans = [FontFamilyName::named("Brand")];
        let mono = [FontFamilyName::named("MonoFace")];
        let span_slice: &[FontFamilyName<'static>] = &[FontFamilyName::named("SpanFace")];
        let script_slice: &[FontFamilyName<'static>] = &[FontFamilyName::named("ScriptFace")];
        let span_fams: [(Range<usize>, &[FontFamilyName<'static>]); 1] = [(9..10, span_slice)];
        let script_fams: [(Range<usize>, &[FontFamilyName<'static>]); 1] = [(3..6, script_slice)];
        let routes = [(6..8, Route::Emoji)];
        // Descending visual order simulates RTL/bidi uncovered ranges.
        let uncovered = vec![6..8, 3..6];
        let style = TextStyle::new(16.0, 400.0);

        let mut fast_state = build_state(&rules);
        let mut ref_state = build_state(&rules);
        let layout = MockLayout::new(uncovered.clone());
        let got = collect_matching_urls(
            &mut fast_state, &aliases, &fonts, &layout, text, style, &spans, &sans, &mono,
            &span_fams, &script_fams, &routes, Some("EmojiFace"),
        );
        let expected = ref_collect_urls(
            &mut ref_state,
            &aliases,
            &fonts,
            &RefInput {
                text,
                style,
                spans: &spans,
                sans: &sans,
                mono: &mono,
                span_families: &span_fams,
                script_families: &script_fams,
                routes: &routes,
                uncovered: &uncovered,
                preferred_emoji: Some("EmojiFace"),
            },
        );
        assert_eq!(got, expected);
        // Verify exact push order: "latin.woff2" matches on cut 0..1 before "greek.woff2" on 1..3.
        let latin_pos = got.iter().position(|u| u == "latin.woff2").unwrap();
        let greek_pos = got.iter().position(|u| u == "greek.woff2").unwrap();
        assert!(latin_pos < greek_pos);

        // Exercise a second distinct `S: AsRef<[FontFamilyName<'static>]>` (`Vec<FontFamilyName>`).
        let span_fams_vec: [(Range<usize>, Vec<FontFamilyName<'static>>); 1] =
            [(9..10, vec![FontFamilyName::named("SpanFace")])];
        let script_fams_vec: [(Range<usize>, Vec<FontFamilyName<'static>>); 1] =
            [(3..6, vec![FontFamilyName::named("ScriptFace")])];
        let mut vec_state = build_state(&rules);
        let got_vec = collect_matching_urls(
            &mut vec_state, &aliases, &fonts, &MockLayout::new(uncovered), text, style, &spans,
            &sans, &mono, &span_fams_vec, &script_fams_vec, &routes, Some("EmojiFace"),
        );
        assert_eq!(got_vec, expected);
    }

    #[test]
    fn unranged_identical_adjacent_cuts_skip_redundantly_and_empty_text_returns_early() {
        let aliases = FamilyAliases::default();
        let fonts = FontCollection::new();
        let style = TextStyle::new(16.0, 400.0);
        let empty_fams: &[(Range<usize>, &[FontFamilyName<'static>])] = &[];

        let mut state = build_state(&[
            LazyFont::for_family("Brand", "brand.woff2"),
            LazyFont::for_family("Other", "other.woff2"),
        ]);
        let layout = MockLayout::new(vec![0..4]);
        let spans = [Span::new(0, 2).weight(400.0), Span::new(2, 4).weight(400.0)];
        let sans = [FontFamilyName::named("Brand")];
        let got = collect_matching_urls(
            &mut state, &aliases, &fonts, &layout, "abcd", style, &spans, &sans, &[],
            empty_fams, empty_fams, &[], None,
        );
        assert_eq!(got, vec!["brand.woff2"]);
        assert_eq!(state.status_of("other.woff2"), Some(FetchStatus::Idle));
        assert_eq!(layout.calls.get(), 0);

        let empty_got = collect_matching_urls(
            &mut state, &aliases, &fonts, &layout, "", style, &spans, &sans, &[],
            empty_fams, empty_fams, &[], None,
        );
        assert!(empty_got.is_empty());
        assert_eq!(layout.calls.get(), 0);
    }
}
