//! Run matching and coverage checks for on-demand font rules against a shaped Parley layout.

use std::ops::Range;

use parley::fontique::{Attributes, FontWidth, QueryFamily, QueryStatus};
use parley::{FontContext, FontFamilyName, Layout, PositionedLayoutItem};
use rune_core::tok::TextStyle;

use crate::fonts::aliases::FamilyAliases;
use crate::fonts::fallback::Route;
use crate::fonts::system_fonts::emoji_family_list;
use crate::{Ink, Span};

use super::{FetchStatus, OnDemandState};

fn span_weight_italic(style: TextStyle, spans: &[Span], at: usize) -> (f32, bool) {
    let mut weight = style.weight;
    let mut italic = style.italic;
    for s in spans {
        if s.start < s.end && (s.start as usize) <= at && at < (s.end as usize) {
            if let Some(w) = s.weight {
                weight = w;
            }
            if s.italic {
                italic = true;
            }
        }
    }
    (weight, italic)
}

fn stack_mentions_family(stack: &[FontFamilyName<'_>], target: &str) -> bool {
    stack.iter().any(|f| {
        matches!(f, FontFamilyName::Named(name) if name.eq_ignore_ascii_case(target))
    })
}

fn family_covers_char(
    aliases: &FamilyAliases,
    font_cx: &mut FontContext,
    family: &str,
    ch: char,
    weight: f32,
    italic: bool,
) -> bool {
    let Some(id) = aliases.resolve_id(&mut font_cx.collection, family) else {
        return false;
    };
    let font_style = if italic {
        parley::FontStyle::Italic
    } else {
        parley::FontStyle::Normal
    };
    let attributes = Attributes::new(FontWidth::NORMAL, font_style, parley::FontWeight::new(weight));
    let mut covered = false;
    let mut query = font_cx.collection.query(&mut font_cx.source_cache);
    query.set_families([QueryFamily::Id(id)]);
    query.set_attributes(attributes);
    query.matches_with(|font| {
        if font
            .charmap_index
            .charmap(font.blob.as_ref())
            .is_some_and(|map| map.map(ch).is_some_and(|gid| gid != 0))
        {
            covered = true;
            QueryStatus::Stop
        } else {
            QueryStatus::Continue
        }
    });
    covered
}

fn match_uncovered(
    state: &mut OnDemandState,
    urls: &mut Vec<String>,
    ch: char,
    weight: f32,
    italic: bool,
) {
    for i in 0..state.rules.len() {
        let url_idx = state.rules[i].url_idx;
        if state.urls[url_idx].status != FetchStatus::Idle || state.rules[i].family.is_some() {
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
}

#[allow(clippy::too_many_arguments)]
pub(super) fn collect_matching_urls(
    state: &mut OnDemandState,
    aliases: &FamilyAliases,
    font_cx: &mut FontContext,
    layout: &Layout<Ink>,
    text: &str,
    style: TextStyle,
    spans: &[Span],
    sans: &[FontFamilyName<'_>],
    mono: &[FontFamilyName<'_>],
    span_families: &[(Range<usize>, Vec<FontFamilyName<'static>>)],
    script_families: &[(Range<usize>, Vec<FontFamilyName<'static>>)],
    routes: &[(Range<usize>, Route)],
    preferred_emoji: Option<&str>,
) -> Vec<String> {
    if text.is_empty() || !state.has_idle() {
        return Vec::new();
    }
    let mut urls = Vec::new();

    if state.has_idle_family_rules() {
        let emoji_families = match preferred_emoji {
            Some(list) if routes.iter().any(|(_, route)| *route == Route::Emoji) => {
                emoji_family_list(list)
            }
            _ => Vec::new(),
        };
        let has_any_emoji_route = !emoji_families.is_empty();
        let len = text.len();
        let emoji_cuts = if has_any_emoji_route { routes.len() * 2 } else { 0 };
        let mut cuts = Vec::with_capacity(
            2 + spans.len() * 2 + span_families.len() * 2 + script_families.len() * 2 + emoji_cuts,
        );
        cuts.push(0);
        cuts.push(len);
        for s in spans {
            if s.start < s.end && (s.mono || s.weight.is_some() || s.italic) {
                let a = (s.start as usize).min(len);
                let b = (s.end as usize).min(len);
                if text.is_char_boundary(a) {
                    cuts.push(a);
                }
                if text.is_char_boundary(b) {
                    cuts.push(b);
                }
            }
        }
        for (r, _) in span_families.iter().chain(script_families.iter()) {
            let a = r.start.min(len);
            let b = r.end.min(len);
            if text.is_char_boundary(a) {
                cuts.push(a);
            }
            if text.is_char_boundary(b) {
                cuts.push(b);
            }
        }
        if has_any_emoji_route {
            for (r, route) in routes {
                if *route != Route::Emoji {
                    continue;
                }
                let a = r.start.min(len);
                let b = r.end.min(len);
                if text.is_char_boundary(a) {
                    cuts.push(a);
                }
                if text.is_char_boundary(b) {
                    cuts.push(b);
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
            let seg = &text[a..b];
            let (weight, italic) = span_weight_italic(style, spans, a);
            let active_stack: &[FontFamilyName<'_>] = if let Some((_, sf)) =
                span_families.iter().rfind(|(r, _)| r.start <= a && a < r.end)
            {
                sf.as_slice()
            } else if !mono.is_empty()
                && spans
                    .iter()
                    .any(|s| s.mono && s.start < s.end && (s.start as usize) <= a && a < (s.end as usize))
            {
                mono
            } else {
                sans
            };
            let script_stack = script_families
                .iter()
                .rfind(|(r, _)| r.start <= a && a < r.end)
                .map(|(_, s)| s.as_slice());
            let seg_has_emoji = has_any_emoji_route
                && routes
                    .iter()
                    .any(|(r, route)| *route == Route::Emoji && r.start < b && a < r.end);

            for i in 0..state.rules.len() {
                let url_idx = state.rules[i].url_idx;
                if state.urls[url_idx].status != FetchStatus::Idle {
                    continue;
                }
                let Some(target) = state.rules[i].family.as_deref() else {
                    continue;
                };
                if !state.rules[i].matches_weight(weight) || !state.rules[i].matches_italic(italic) {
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
                            && !family_covers_char(aliases, font_cx, target, ch, weight, italic)
                    })
                };
                if matched && let Some(url) = state.mark_loading(url_idx) {
                    urls.push(url);
                }
            }
        }
    }

    if state.has_idle_fallback_rules() {
        for line in layout.lines() {
            for item in line.items() {
                let PositionedLayoutItem::GlyphRun(gr) = item else {
                    continue;
                };
                let run = gr.run();
                if crate::is_hidden_size(run.font_size()) {
                    continue;
                }
                #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
                let is_platform = crate::fonts::platform_face::is(run.font());
                #[cfg(not(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser")))]
                let is_platform = false;

                if is_platform {
                    let r = run.text_range();
                    let start = r.start.min(text.len());
                    let end = r.end.min(text.len());
                    if start < end && text.is_char_boundary(start) && text.is_char_boundary(end) {
                        for (rel, ch) in text[start..end].char_indices() {
                            let (weight, italic) = span_weight_italic(style, spans, start + rel);
                            match_uncovered(state, &mut urls, ch, weight, italic);
                            if !state.has_idle_fallback_rules() {
                                return urls;
                            }
                        }
                    }
                } else if gr.glyphs().any(|g| g.id == 0) {
                    for cluster in run.visual_clusters() {
                        if !cluster.glyphs().any(|g| g.id == 0) {
                            continue;
                        }
                        let cr = cluster.text_range();
                        let start = cr.start.min(text.len());
                        let end = cr.end.min(text.len());
                        if start < end && text.is_char_boundary(start) && text.is_char_boundary(end) {
                            for (rel, ch) in text[start..end].char_indices() {
                                let (weight, italic) = span_weight_italic(style, spans, start + rel);
                                match_uncovered(state, &mut urls, ch, weight, italic);
                                if !state.has_idle_fallback_rules() {
                                    return urls;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    urls
}