//! Text slicing, inline link runs, and inline/flowed run merging for the web DOM mirror.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use super::{
    A11yFont, A11yItem, A11yRun, align_name, family_name, patch::clean_zero, round1,
    sanitize_font_family, text_transform_name,
};
use crate::a11y::roles;
use crate::el::{Align, Flow, InputSpec, TextSpec};
#[allow(unused_imports)]
use crate::runtime::web::ext::*;
use crate::runtime::{RuntimeCore, text_origin};
use crate::text::{BreakReason, Language};

fn for_each_lang_subrange(
    a: usize,
    b: usize,
    ranges: &[(usize, usize, Language)],
    base_lang: Option<Language>,
    mut f: impl FnMut(usize, usize, Option<Language>),
) {
    if a >= b {
        return;
    }
    if ranges.is_empty() {
        f(a, b, None);
        return;
    }
    let mut cur = a;
    let mut idx = ranges.partition_point(|&(_, re, _)| re <= a);
    while idx < ranges.len() && cur < b {
        let (ra, rb, lang) = ranges[idx];
        if ra >= b {
            break;
        }
        if ra > cur {
            f(cur, ra, None);
            cur = ra;
        }
        let end = rb.min(b);
        if end > cur {
            f(cur, end, Some(lang).filter(|&l| Some(l) != base_lang));
            cur = end;
        }
        idx += 1;
    }
    if cur < b {
        f(cur, b, None);
    }
}

fn for_each_styled_subrange(
    a: usize,
    b: usize,
    lang_ranges: &[(usize, usize, Language)],
    mark_ranges: &[(usize, usize)],
    base_lang: Option<Language>,
    mut f: impl FnMut(usize, usize, Option<Language>, bool),
) {
    for_each_lang_subrange(a, b, lang_ranges, base_lang, |la, lb, lang| {
        if mark_ranges.is_empty() {
            f(la, lb, lang, false);
            return;
        }
        let mut cur = la;
        let mut idx = mark_ranges.partition_point(|&(_, re)| re <= la);
        while idx < mark_ranges.len() && cur < lb {
            let (ma, mb) = mark_ranges[idx];
            if ma >= lb { break; }
            if ma > cur { f(cur, ma, lang, false); cur = ma; }
            let end = mb.min(lb);
            if end > cur { f(cur, end, lang, true); cur = end; }
            idx += 1;
        }
        if cur < lb { f(cur, lb, lang, false); }
    });
}

#[doc(hidden)] pub use super::helpers::clean_slice;
#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use super::helpers::clean_slice_for;

/// Inline link help as an accessible description: plain words, omitted when empty or an exact
/// duplicate of the link's own label.
#[doc(hidden)] pub fn link_description(help: Option<&str>, label: &str) -> Option<String> {
    let words = crate::el::help_words(help?);
    let trimmed = words.trim();
    (!trimmed.is_empty() && trimmed != label.trim()).then(|| trimmed.to_owned())
}

/// Whether a validated `check_href` value from `Link::id` (without an explicit `Link::href`)
/// is a real URL rather than an opaque internal key such as `"doc-42"` or `"mention-1"`.
fn is_inline_url(url: &str) -> bool {
    url.starts_with("http://")
        || url.starts_with("https://")
        || url.starts_with("mailto:")
        || url.starts_with("tel:")
        || url.starts_with("sms:")
        || url.starts_with('/')
        || url.starts_with("./")
        || url.starts_with("../")
        || url.starts_with('?')
        || (url.starts_with('#') && url.len() > 1)
}

/// Maximum source bytes and logical lines for emitting per-line positioned DOM runs; larger
/// documents fall back to plain `text_runs` so mirror patches stay bounded.
const MAX_POSITIONED_MIRROR_BYTES: usize = 64 * 1024;
const MAX_POSITIONED_MIRROR_LINES: usize = 512;

fn scale_positioned_rect(r: [f32; 4], [sx, sy]: [f32; 2]) -> [f32; 4] {
    [
        round1(r[0] * sx),
        round1(r[1] * sy),
        round1(r[2].max(0.0) * sx),
        round1(r[3].max(0.0) * sy),
    ]
}

fn positioned_range_rect(pt: &crate::text::PositionedText, a: usize, b: usize, fallback: [f32; 4]) -> [f32; 4] {
    let mut bounds: Option<[f32; 4]> = None;
    pt.for_each_range_box(a, b, |r| {
        bounds = Some(match bounds {
            None => [r[0], r[1], r[0] + r[2], r[1] + r[3]],
            Some([x0, y0, x1, y1]) => [x0.min(r[0]), y0.min(r[1]), x1.max(r[0] + r[2]), y1.max(r[1] + r[3])],
        });
    });
    match bounds {
        Some([x0, y0, x1, y1]) => [x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)],
        None => fallback,
    }
}

fn union_source_rect(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    if a[2] <= 0.0 || a[3] <= 0.0 { return b; }
    if b[2] <= 0.0 || b[3] <= 0.0 { return a; }
    let (x0, y0) = (a[0].min(b[0]), a[1].min(b[1]));
    let (x1, y1) = ((a[0] + a[2]).max(b[0] + b[2]), (a[1] + a[3]).max(b[1] + b[3]));
    [x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)]
}

/// Per-line (and per-inline-link) positioned DOM runs for `rune::positioned_text`, preserving
/// exact reading-order text and UTF-16 code-unit offsets while placing each line and link at its
/// scaled CSS-pixel box over the canvas.
#[doc(hidden)] pub fn positioned_runs(
    path: &str,
    spec: &crate::el::TextSpec,
    pt: &crate::text::PositionedText,
    scale: [f32; 2],
    base_lang: Option<Language>,
) -> Vec<A11yRun> {
    if pt.is_empty() {
        return Vec::new();
    }
    if pt.len() > MAX_POSITIONED_MIRROR_BYTES || pt.line_count() > MAX_POSITIONED_MIRROR_LINES {
        return text_runs(path, spec, base_lang);
    }
    let lang_ranges = crate::el::flatten_lang_ranges(&spec.cold.span_styles);
    let mark_ranges = if spec.redacted { Vec::new() } else { crate::el::flatten_mark_ranges(&spec.cold.highlights) };
    let mut lines: Vec<(std::ops::Range<usize>, [f32; 4])> = Vec::with_capacity(pt.line_count());
    let mut last_line_idx: Option<usize> = None;
    for chunk in pt.a11y_lines() {
        if last_line_idx == Some(chunk.line_idx)
            && let Some(prev) = lines.last_mut()
        {
            prev.0.end = chunk.range.end;
            prev.1 = union_source_rect(prev.1, chunk.rect);
        } else {
            last_line_idx = Some(chunk.line_idx);
            lines.push((chunk.range, chunk.rect));
        }
    }
    let total_len = pt.len();
    let mut out = Vec::with_capacity(lines.len());
    let push_pos_plain = |out: &mut Vec<A11yRun>, a: usize, b: usize, line_rect: [f32; 4], whole_line: bool| {
        for_each_styled_subrange(a, b, &lang_ranges, &mark_ranges, base_lang, |sa, sb, lang, mark| {
            let text = clean_slice(spec, sa, sb);
            if !text.is_empty() {
                let r = if whole_line && sa == a && sb == b { line_rect } else { positioned_range_rect(pt, sa, sb, line_rect) };
                out.push(A11yRun {
                    text, href: None, path: None, link: None, description: None,
                    rect: Some(scale_positioned_rect(r, scale)), lang, mark,
                    shaped_width: None, soft_wrap_slack: None, sep_before: false,
                });
            }
        });
    };
    for (range, line_rect) in lines {
        if spec.cold.links.is_empty() {
            push_pos_plain(&mut out, range.start, range.end, line_rect, true);
            continue;
        }
        let mut at = range.start;
        for (idx, link) in spec.cold.links.iter().enumerate() {
            let (raw_a, raw_b) = ((link.start as usize).min(total_len), (link.end as usize).min(total_len));
            if raw_b <= at || raw_a >= range.end {
                continue;
            }
            let la = raw_a.max(at);
            let lb = raw_b.min(range.end);
            if la > at {
                push_pos_plain(&mut out, at, la, line_rect, false);
            }
            if lb > la {
                let checked = crate::open_url::check_href(link.href.as_deref().unwrap_or(&link.id)).ok();
                let full_label = checked.as_ref().map(|_| clean_slice(spec, la, lb));
                for_each_styled_subrange(la, lb, &lang_ranges, &mark_ranges, base_lang, |sa, sb, lang, mark| {
                    let label = clean_slice(spec, sa, sb);
                    if !label.is_empty() {
                        let r = positioned_range_rect(pt, sa, sb, line_rect);
                        let scaled = Some(scale_positioned_rect(r, scale));
                        if let Some(href) = checked.as_ref() {
                            let description = link_description(link.help.as_deref(), full_label.as_deref().unwrap_or(&label));
                            let real_href = (link.href.is_some() || is_inline_url(href)).then(|| href.clone());
                            out.push(A11yRun {
                                text: label, href: real_href, path: Some(path.to_owned()),
                                link: Some(idx), description, rect: scaled, lang, mark,
                                shaped_width: None, soft_wrap_slack: None, sep_before: false,
                            });
                        } else {
                            out.push(A11yRun {
                                text: label, href: None, path: None, link: None, description: None, rect: scaled, lang, mark,
                                shaped_width: None, soft_wrap_slack: None, sep_before: false,
                            });
                        }
                    }
                });
            }
            at = at.max(lb);
        }
        if at < range.end {
            push_pos_plain(&mut out, at, range.end, line_rect, false);
        }
    }
    out
}

#[doc(hidden)] pub fn text_runs(path: &str, spec: &crate::el::TextSpec, base_lang: Option<Language>) -> Vec<A11yRun> {
    let content_len = spec.content_str().len();
    if content_len == 0 {
        let t = spec
            .extract_slice(0, 0, crate::el::Extract::SPOKEN)
            .map(std::borrow::Cow::into_owned)
            .unwrap_or_default();
        return if t.is_empty() { Vec::new() } else { vec![A11yRun::plain(t)] };
    }
    let lang_ranges = crate::el::flatten_lang_ranges(&spec.cold.span_styles);
    let mark_ranges = if spec.redacted { Vec::new() } else { crate::el::flatten_mark_ranges(&spec.cold.highlights) };
    if spec.cold.links.is_empty() && lang_ranges.is_empty() && mark_ranges.is_empty() {
        let t = clean_slice(spec, 0, content_len);
        return if t.is_empty() { Vec::new() } else { vec![A11yRun::plain(t)] };
    }
    let mut out: Vec<A11yRun> = Vec::with_capacity(
        (spec.cold.links.len() + lang_ranges.len() + mark_ranges.len()).saturating_mul(2).saturating_add(1),
    );
    let push_plain = |out: &mut Vec<A11yRun>, text: String, lang: Option<Language>, mark: bool| {
        if text.is_empty() { return; }
        if lang.is_none() && !mark && let Some(last) = out.last_mut().filter(|r| r.is_plain()) {
            last.text.push_str(&text);
        } else {
            out.push(A11yRun { text, href: None, path: None, link: None, description: None, rect: None, lang, mark, shaped_width: None, soft_wrap_slack: None, sep_before: false });
        }
    };
    let push_plain_range = |out: &mut Vec<A11yRun>, a: usize, b: usize| {
        for_each_styled_subrange(a, b, &lang_ranges, &mark_ranges, base_lang, |sa, sb, lang, mark| {
            push_plain(out, clean_slice(spec, sa, sb), lang, mark);
        });
    };
    let mut at = 0usize;
    for (idx, link) in spec.cold.links.iter().enumerate() {
        let (la, lb) = ((link.start as usize).min(content_len), (link.end as usize).min(content_len));
        if la > at {
            push_plain_range(&mut out, at, la);
        }
        if lb > la {
            let checked = crate::open_url::check_href(link.href.as_deref().unwrap_or(&link.id)).ok();
            let full_label = checked.as_ref().map(|_| clean_slice(spec, la, lb));
            for_each_styled_subrange(la, lb, &lang_ranges, &mark_ranges, base_lang, |sa, sb, lang, mark| {
                let label = clean_slice(spec, sa, sb);
                if !label.is_empty() {
                    if let Some(href) = checked.as_ref() {
                        let description = link_description(link.help.as_deref(), full_label.as_deref().unwrap_or(&label));
                        let real_href = (link.href.is_some() || is_inline_url(href)).then(|| href.clone());
                        out.push(A11yRun {
                            text: label, href: real_href, path: Some(path.to_owned()),
                            link: Some(idx), description, rect: None, lang, mark,
                            shaped_width: None, soft_wrap_slack: None, sep_before: false,
                        });
                    } else {
                        push_plain(&mut out, label, lang, mark);
                    }
                }
            });
        }
        at = at.max(lb);
    }
    if at < content_len {
        push_plain_range(&mut out, at, content_len);
    }
    out
}

/// Joins one more flowed word run into the paragraph item before it.
#[doc(hidden)] pub fn merge_flow(prev: &mut A11yItem, rect: [f32; 4], runs: Vec<A11yRun>) {
    prev.rect = union(prev.rect, rect);
    prev.shaped_width = None;
    let needs_space = prev.runs.last().is_some_and(|r| !r.text.ends_with(char::is_whitespace))
        && runs.first().is_some_and(|r| !r.text.starts_with(char::is_whitespace) && !r.text.starts_with([')', ']', '.', ',', ';', ':']));
    if needs_space {
        if let Some(last) = prev.runs.last_mut().filter(|r| r.is_plain()) {
            last.text.push(' ');
        } else {
            prev.runs.push(A11yRun::plain(" ".into()));
        }
    }
    if runs.len() == 1 && runs[0].is_plain()
        && let Some(last) = prev.runs.last_mut().filter(|r| r.is_plain())
    {
        last.text.push_str(&runs[0].text);
    } else {
        prev.runs.extend(runs);
    }
}

fn union(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let (x0, y0) = (a[0].min(b[0]), a[1].min(b[1]));
    let (x1, y1) = ((a[0] + a[2]).max(b[0] + b[2]), (a[1] + a[3]).max(b[1] + b[3]));
    [x0, y0, round1(x1 - x0), round1(y1 - y0)]
}

#[doc(hidden)] pub fn inset_rect(rect: [f32; 4], inset: [f32; 4]) -> [f32; 4] {
    [round1(rect[0] + inset[0]), round1(rect[1] + inset[1]),
        round1((rect[2] - inset[0] - inset[2]).max(0.0)), round1((rect[3] - inset[1] - inset[3]).max(0.0))]
}

/// The last text item and where its node's laid-out box ends, so a sibling text that carries on
/// the same line joins it: a code line drawn one text per token mirrors as one line, which reads,
/// finds and copies as the line rather than token by token.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct Inline {
    #[doc(hidden)] pub parent: Option<usize>,
    #[doc(hidden)] pub item: usize,
    #[doc(hidden)] pub right: f32,
    #[doc(hidden)] pub top: f32,
    #[doc(hidden)] pub bottom: f32,
    #[doc(hidden)] pub style: crate::tok::TextStyle,
    #[doc(hidden)] pub case: Option<crate::TextCase>,
    #[doc(hidden)] pub selectable: bool,
    #[doc(hidden)] pub flow: crate::el::Flow,
    #[doc(hidden)] pub lang: Option<Language>,
}

impl Inline {
    /// The gap in points from the last text to `target`, when `target` carries on its line in the
    /// same face; a larger gap is a separate column, not the same run of text.
    #[doc(hidden)] pub fn gap(
        &self,
        target: [f32; 4],
        style: crate::tok::TextStyle,
        case: Option<crate::TextCase>,
        selectable: bool,
        flow: crate::el::Flow,
        lang: Option<Language>,
    ) -> Option<f32> {
        let a = self.style;
        let same_face = (a.family, a.size, a.weight, a.tracking) == (style.family, style.size, style.weight, style.tracking)
            && self.case == case && self.selectable == selectable && self.flow == flow && self.lang == lang;
        let height = (self.bottom - self.top).min(target[3] - target[1]);
        let overlap = self.bottom.min(target[3]) - self.top.max(target[1]);
        let gap = target[0] - self.right;
        (same_face && height > 0.0 && overlap >= height * 0.5 && (-0.5..=style.size * 0.6).contains(&gap)).then_some(gap)
    }
}

/// Appends a sibling's text to the line item before it, with a space when a visible gap stands
/// for one.
#[doc(hidden)] pub fn join_inline(prev: &mut A11yItem, rect: [f32; 4], runs: Vec<A11yRun>, gap: bool) {
    prev.rect = union(prev.rect, rect);
    prev.shaped_width = None;
    let ends_blank = if prev.runs.is_empty() {
        prev.text.ends_with(char::is_whitespace)
    } else {
        prev.runs.last().is_some_and(|r| r.text.ends_with(char::is_whitespace))
    };
    let needs_space = gap
        && !ends_blank
        && runs.first().is_some_and(|r| !r.text.starts_with(char::is_whitespace));
    if prev.runs.is_empty() && runs.iter().all(|r| r.is_plain()) {
        if needs_space {
            prev.text.push(' ');
        }
        for r in runs {
            prev.text.push_str(&r.text);
        }
        return;
    }
    if prev.runs.is_empty() {
        let mut text = std::mem::take(&mut prev.text);
        if needs_space {
            text.push(' ');
        }
        prev.runs.push(A11yRun::plain(text));
    } else if needs_space {
        match prev.runs.last_mut() {
            Some(last) if last.is_plain() => last.text.push(' '),
            _ => prev.runs.push(A11yRun::plain(" ".into())),
        }
    }
    for r in runs {
        match prev.runs.last_mut() {
            Some(last) if last.is_plain() && r.is_plain() => last.text.push_str(&r.text),
            _ => prev.runs.push(r),
        }
    }
}


/// Resolves the primary font family for `family`, matching comma-separated `Family::Named` stacks
/// against Rune's active font collection so the browser picks the face Rune actually shaped with.
#[doc(hidden)] pub fn resolved_family_name(core: &RuntimeCore, family: crate::tok::Family) -> String {
    if let crate::tok::Family::Named(list) = family
        && list.contains(',')
        && let Some(resolved) = core.text.resolved_family(family)
    {
        let clean = sanitize_font_family(&resolved);
        if !clean.is_empty() { return clean; }
    }
    family_name(family)
}

/// Builds the web mirror's [`A11yFont`] snapshot for `spec` at `zoom`.
#[doc(hidden)] pub fn a11y_font_for(core: &RuntimeCore, spec: &TextSpec, zoom: f32) -> A11yFont {
    let style = spec.style;
    let lh = if style.line_height > 0.0 { style.line_height } else { style.size * 1.25 };
    A11yFont {
        family: resolved_family_name(core, style.family),
        weight: style.weight,
        line_height: clean_zero(round1(lh * zoom)),
        tracking: style.tracking * zoom,
        italic: style.italic,
        align: align_name(spec.align),
        text_transform: text_transform_name(spec.case()),
    }
}

fn has_spoken_rewrite(spec: &TextSpec) -> bool {
    !spec.cold.uncopied.is_empty()
        || !spec.cold.source_uncopied.is_empty()
        || !spec.cold.a11y_replacements.is_empty()
        || !spec.cold.source_a11y_replacements.is_empty()
        || spec.labelled_images().next().is_some()
}

fn positioned_run(text: String, rect: [f32; 4]) -> A11yRun {
    A11yRun { rect: Some(rect), ..A11yRun::plain(text) }
}

fn line_rect_css(ox: f32, oy: f32, m: crate::text::LineMetrics, min_h: f32, to_pt: f32, scale: f32) -> Option<[f32; 4]> {
    let adv_pt = (m.advance - m.hanging_advance).max(0.0) * to_pt;
    if adv_pt <= 0.0 || !adv_pt.is_finite() { return None; }
    let lh_pt = ((m.block_max_coord - m.block_min_coord) * to_pt).max(min_h);
    Some([
        clean_zero(round1((ox + m.min_coord * to_pt) * scale)),
        clean_zero(round1((oy + m.block_min_coord * to_pt) * scale)),
        clean_zero(round1(adv_pt * scale)),
        clean_zero(round1(lh_pt * scale)),
    ])
}

fn rel_box_pts(core: &RuntimeCore, root_idx: usize, j: usize) -> Option<[f32; 4]> {
    let nj = core.tree.get_node(j)?;
    if nj.geom_flags.is_zero_target() { return None; }
    let lr = core.node_local_of(nj);
    if lr.w <= 0.0 || lr.h <= 0.0 { return None; }
    let limit = core.tree.live_len();
    let (mut x, mut y, mut cur, mut steps) = (0.0f64, 0.0f64, j, 0usize);
    while cur != root_idx {
        steps += 1;
        if steps > limit { return None; }
        let nc = core.tree.get_node(cur)?;
        if nc.scroll.is_some() || nc.above.is_some() { return None; }
        let r = core.node_local_of(nc);
        x += f64::from(r.x);
        y += f64::from(r.y);
        cur = nc.parent()?;
    }
    Some([x as f32, y as f32, lr.w, lr.h])
}

fn push_leaf_control_runs(
    core: &RuntimeCore, j: usize, spec: &TextSpec, rel: [f32; 4], scale: f32, out: &mut Vec<A11yRun>,
) -> Option<String> {
    let raw = clean_slice(spec, 0, spec.content_str().len());
    let trimmed = raw.trim();
    if trimmed.is_empty() { return None; }
    let nj = core.tree.node(j);
    let nins = core.node_inset(nj);
    let s = core.env.scale.max(1e-4);
    let to_pt = 1.0 / s;
    if let Some(laid) = nj.text_layout() && let Some(bp) = laid.single() && !bp.lines.is_empty() {
        let [ox, oy] = text_origin(nins, spec, laid.view(), [0.0, 0.0, rel[2], rel[3]], s, 1.0);
        if bp.lines.len() == 1 {
            if let Some(rect) = line_rect_css(rel[0] + ox, rel[1] + oy, bp.line(0)?.metrics(), spec.style.size, to_pt, scale) {
                out.push(positioned_run(trimmed.to_owned(), rect));
                return Some(trimmed.to_owned());
            }
        } else if bp.lines.len() <= 32 && nj.elided.is_none() && spec.case().is_none() && !has_spoken_rewrite(spec) {
            let content = spec.content_str();
            let mut tmp: Vec<A11yRun> = Vec::with_capacity(bp.lines.len());
            let mut ok = true;
            let mut had_break = false;
            for k in 0..bp.lines.len() {
                let rec = bp.lines[k];
                let (a, b) = (rec.byte_start as usize, rec.byte_end as usize);
                if b < a || b > content.len() || !content.is_char_boundary(a) || !content.is_char_boundary(b) { ok = false; break; }
                let Some(lv) = bp.line(k) else { ok = false; break; };
                let raw_slice = &content[a..b];
                let slice = raw_slice.trim_end_matches(['\r', '\n']);
                let ends_break = slice.len() < raw_slice.len() || lv.break_reason() == BreakReason::Explicit;
                if slice.trim().is_empty() {
                    had_break |= ends_break || !raw_slice.is_empty();
                    continue;
                }
                let Some(rect) = line_rect_css(rel[0] + ox, rel[1] + oy, lv.metrics(), spec.style.size, to_pt, scale) else { ok = false; break; };
                let mut run = positioned_run(slice.to_owned(), rect);
                if had_break
                    && tmp.last().is_some_and(|prev| prev.text.chars().last().is_some_and(|c| !c.is_whitespace()))
                    && !slice.starts_with(char::is_whitespace)
                {
                    run.sep_before = true;
                }
                tmp.push(run);
                had_break = ends_break;
            }
            if ok && !tmp.is_empty() { out.extend(tmp); return Some(trimmed.to_owned()); }
        }
    }
    let rect = [
        clean_zero(round1((rel[0] + nins[0]) * scale)),
        clean_zero(round1((rel[1] + nins[1]) * scale)),
        clean_zero(round1((rel[2] - nins[0] - nins[2]).max(0.0) * scale)),
        clean_zero(round1((rel[3] - nins[1] - nins[3]).max(0.0) * scale)),
    ];
    out.push(positioned_run(trimmed.to_owned(), rect));
    Some(trimmed.to_owned())
}

fn a11y_hidden_under(core: &RuntimeCore, root_idx: usize, mut j: usize) -> bool {
    while j != root_idx {
        let n = core.tree.node(j);
        if n.a11y.hidden {
            return true;
        }
        let Some(p) = n.parent() else { break };
        j = p;
    }
    false
}

/// Populates a `button` or `link` item's primary font, positioned visible text runs, and
/// `label_only` flag. Allows `.a11y_hidden()` visual label leaves (such as a combobox trigger's
/// displayed value) while skipping nested interactive controls and secure/redacted nodes.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn populate_control_text(
    core: &RuntimeCore, root_idx: usize, dfs: usize, end_dfs: usize, map: crate::dirty::DfsMap<'_>,
    mask: Option<&crate::a11y::node::A11yModalMask>, is_combobox: bool, item: &mut A11yItem, zoom: f32,
) {
    let root_scale = zoom * core.paint.drawn_scale.get(root_idx).copied().unwrap_or(1.0).max(1e-4);
    let (mut runs, mut visible, mut primary) = (Vec::new(), String::new(), None::<(f32, A11yFont)>);
    let keep_extra = core.commit.defaults.labelled_buttons_keep_text
        && item.kind == "button"
        && item.role.is_none()
        && core.mirror_name(root_idx).is_some();
    let (label_name, existing_desc) = (item.text.as_str(), item.description.as_str());
    let mut extra = String::new();
    let mut visit = |j: usize| -> bool {
        let nj = core.tree.node(j);
        if nj.is_secure() || nj.in_secure() { return false; }
        let modal_ok = mask.map_or_else(|| core.allowed(j), |m| !nj.inert() && m.visible(j));
        if !modal_ok || nj.hidden() || core.subtree_exiting(j) || nj.vis.opacity <= 0.01 { return j == root_idx; }
        let nested_ctrl = !matches!(nj.role(), "none" | "presentation")
            && (nj.handlers.on_press.is_some() || nj.role() == "button" || roles::web_control_role(nj.role()).is_some());
        if j != root_idx && (nj.input.is_some() || nj.role() == "list-marker"
            || nj.a11y.more.as_deref().and_then(|m| m.href.as_deref()).is_some() || nested_ctrl)
        {
            return false;
        }
        if nj.role() != "list-marker"
            && let Some(spec) = nj.text_spec().filter(|t| !t.redacted && nj.input.is_none())
            && let Some(rel) = rel_box_pts(core, root_idx, j)
        {
            let start_len = runs.len();
            if let Some(leaf) = push_leaf_control_runs(core, j, spec, rel, root_scale, &mut runs) {
                if start_len > 0 && runs.len() > start_len
                    && runs[start_len - 1].text.chars().last().is_some_and(|c| !c.is_whitespace())
                    && !runs[start_len].text.starts_with(char::is_whitespace)
                {
                    runs[start_len].sep_before = true;
                }
                if !visible.is_empty() { visible.push(' '); }
                visible.push_str(&leaf);
                if keep_extra
                    && !label_name.contains(leaf.as_str())
                    && !existing_desc.contains(leaf.as_str())
                    && !a11y_hidden_under(core, root_idx, j)
                {
                    if !extra.is_empty() { extra.push(' '); }
                    extra.push_str(&leaf);
                }
                primary.get_or_insert_with(|| (clean_zero(round1(spec.style.size * root_scale)), a11y_font_for(core, spec, root_scale)));
            }
        }
        true
    };
    if core.tree.topo_is_synced() {
        if dfs < end_dfs && core.tree.get_node(root_idx).is_some() {
            let rp = core.tree.is_present(root_idx);
            let mut cur = core.tree.walk_preorder_skip(root_idx);
            while let Some(j) = cur.next() {
                if map.dfs_of(j).is_none_or(|jd| jd >= end_dfs) { break; }
                let skip = (rp && core.tree.is_exiting(j))
                    || (j != root_idx && { let id = core.tree.node(j).id; core.is_exiting(id) || !core.scene_contains_at(j, id) });
                if skip || !visit(j) { cur.skip_subtree(j); }
            }
        }
    } else {
        let mut jd = dfs;
        while jd < end_dfs {
            let j = map.slot(jd);
            if visit(j) {
                jd += 1;
            } else {
                jd += 1;
                while jd < end_dfs && core.tree.contains_descendant(j, map.slot(jd)) { jd += 1; }
            }
        }
    }
    if !extra.is_empty() {
        if !item.description.is_empty() { item.description.push_str(", "); }
        item.description.push_str(&extra);
    }
    if let Some((fs, font)) = primary {
        item.font_size = fs;
        item.font = Some(font);
        item.runs = runs;
        let name = item.text.trim();
        item.label_only = !name.is_empty() && visible != name;
    } else if !item.text.trim().is_empty() {
        item.label_only = !(is_combobox && !item.value.is_empty());
    }
}

/// Populates an unfocused, non-secure, non-automation `textbox` (or editable `combobox`) with its
/// font and, for single-line fields displaying their own edit text, a positioned inner text run.
#[doc(hidden)] pub fn populate_textbox_text(
    core: &RuntimeCore, i: usize, inp: &InputSpec, item: &mut A11yItem, uses_edit_value: bool, zoom: f32,
) {
    let n = core.tree.node(i);
    if n.is_secure() || n.in_secure() { return; }
    let Some(spec) = n.text_spec().filter(|t| !t.redacted) else { return; };
    let scale = zoom * core.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4);
    item.font_size = clean_zero(round1(spec.style.size * scale));
    item.font = Some(a11y_font_for(core, spec, scale));
    if !uses_edit_value || item.value.is_empty() || !inp.single_line { return; }
    let (w, h) = core.node_size(n);
    if w <= 0.0 || h <= 0.0 { return; }
    let Some(laid) = n.text_layout() else { return; };
    let Some(bp) = laid.single().filter(|bp| bp.lines.len() == 1) else { return; };
    let s = core.env.scale.max(1e-4);
    let nins = core.node_inset(n);
    let [ox, oy] = text_origin(nins, spec, laid.view(), [0.0, 0.0, w, h], s, 1.0);
    let scroll_x = core.edit.single_line_scroll(&n.path);
    if let Some(m) = bp.line(0).map(crate::text::LineView::metrics)
        && let Some(rect) = line_rect_css(ox - scroll_x, oy, m, spec.style.size, 1.0 / s, scale)
    {
        if nins[0] > 0.0 || nins[2] > 0.0 {
            // Match paint/content/text/mod.rs: horizontal-only inset clipping (0..h vertical).
            let cw = (w - nins[0] - nins[2]).max(0.0);
            item.clip_box = Some([clean_zero(round1(nins[0] * scale)), 0.0, clean_zero(round1(cw * scale)), clean_zero(round1(h * scale))]);
        }
        item.runs.push(positioned_run(item.value.clone(), rect));
    }
}

/// Reads existing `TextLayout` metrics (zero re-shaping) for a plain `text`/`heading` node.
/// Returns `Some(shaped_width_css)` for single-line text (adjusting `text_rect` x/w for non-start
/// alignment or RTL), or splits `2..=128` wrapped visual lines into inline calibrated runs while
/// preserving exact byte/UTF-16 offsets and leaving `runs` as inline flow for cross-line search.
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn apply_shaped_text_metrics(
    core: &RuntimeCore, i: usize, spec: &TextSpec, text_rect: &mut [f32; 4],
    runs: &mut Vec<A11yRun>, node_flow: Flow, in_flow_group: bool, zoom: f32,
) -> Option<f32> {
    if in_flow_group || has_spoken_rewrite(spec) || runs.len() != 1 || !runs[0].is_plain() { return None; }
    let n = core.tree.node(i);
    if n.elided.is_some() { return None; }
    let laid = n.text_layout()?;
    let bp = laid.single()?;
    let line_count = bp.lines.len();
    if line_count == 0 { return None; }
    let s = core.env.scale.max(1e-4);
    let z = core.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4);
    let (to_pt, to_css) = (z / s, z / s * zoom);
    if line_count == 1 {
        let m = bp.line(0)?.metrics();
        let adv_css = clean_zero(round1((m.advance - m.hanging_advance).max(0.0) * to_css));
        if adv_css <= 0.0 || !adv_css.is_finite() { return None; }
        if (spec.align != Align::Start || node_flow == Flow::Rtl || m.min_coord.abs() > 0.01) && zoom > 0.0 {
            let [ox, _] = text_origin([0.0; 4], spec, laid.view(), [0.0, 0.0, text_rect[2] / zoom, text_rect[3] / zoom], s, z);
            let line_x = text_rect[0] + (ox + m.min_coord * to_pt) * zoom;
            if line_x.is_finite() { text_rect[0] = clean_zero(round1(line_x)); text_rect[2] = adv_css; }
        }
        return Some(adv_css);
    }
    if line_count > 128 || !spec.wrap || spec.case().is_some() || !spec.cold.span_styles.is_empty()
        || !spec.cold.inline_boxes.is_empty() || !spec.cold.line_widgets.is_empty()
    {
        return None;
    }
    let content = spec.content_str();
    if runs[0].text != content || bp.shaped.text_len as usize != content.len() { return None; }
    let wrap_w_css = bp.max_width.map_or(text_rect[2], |mw| (mw * to_css).max(0.0));
    let allow_slack = spec.align == Align::Start && node_flow == Flow::Ltr && wrap_w_css > 0.0;
    let (mut line_runs, mut prev_end) = (Vec::with_capacity(line_count), 0usize);
    for k in 0..line_count {
        let lv = bp.line(k)?;
        let rec = bp.lines[k];
        let (a, b) = (rec.byte_start as usize, rec.byte_end as usize);
        if a != prev_end || b < a || b > content.len() || !content.is_char_boundary(a) || !content.is_char_boundary(b) { return None; }
        prev_end = b;
        let slice = &content[a..b];
        if slice.is_empty() { continue; }
        // `rec.advance` includes trailing hanging whitespace (`breaker/step.rs`); calibrate visible
        // glyphs strictly against `rec.advance - hanging_advance` and subtract full advance for
        // `soft_wrap_slack` so the trailing whitespace span accounts for it exactly once.
        let hang = lv.hanging_advance();
        let full_w_css = clean_zero(round1(rec.advance.max(0.0) * to_css));
        let vis_w_css = clean_zero(round1((rec.advance - hang).max(0.0) * to_css));
        let shaped_width = (vis_w_css > 0.0 && vis_w_css.is_finite()).then_some(vis_w_css);
        let soft_wrap_slack = (allow_slack && k + 1 < line_count && lv.break_reason() == BreakReason::Regular && slice.ends_with([' ', '\t']))
            .then(|| clean_zero(round1((wrap_w_css - full_w_css).max(0.0))))
            .filter(|&sl| sl > 0.5 && sl.is_finite());
        line_runs.push(A11yRun { shaped_width, soft_wrap_slack, ..A11yRun::plain(slice.to_owned()) });
    }
    if prev_end != content.len() || line_runs.len() < 2 { return None; }
    *runs = line_runs;
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a11y_run_is_plain_rejects_calibration_fields_and_json_omits_defaults() {
        let plain = A11yRun::plain("hi".into());
        assert!(plain.is_plain());
        let mut with_tw = plain.clone();
        with_tw.shaped_width = Some(12.3);
        assert!(!with_tw.is_plain());
        let mut with_sw = plain.clone();
        with_sw.soft_wrap_slack = Some(4.5);
        assert!(!with_sw.is_plain());
        let mut with_sb = plain;
        with_sb.sep_before = true;
        assert!(!with_sb.is_plain());

        let base = A11yItem::new("button", "#0/b", [0.0, 0.0, 40.0, 20.0]).to_json();
        assert_eq!(base.get("lo"), None);
        assert_eq!(base.get("tw"), None);
        assert_eq!(base.get("cb"), None);

        let mut item = A11yItem::new("text", "#0/t", [0.0, 0.0, 100.0, 20.0]);
        item.label_only = true;
        item.shaped_width = Some(48.4);
        item.clip_box = Some([8.0, 0.0, 84.0, 20.0]);
        item.runs = vec![with_tw, with_sw, with_sb];
        let v = item.to_json();
        assert_eq!(v["lo"], true);
        assert_eq!(v["tw"], 48.4);
        assert_eq!(v["cb"], rune_json::json!([8.0, 0.0, 84.0, 20.0]));
        assert_eq!(v["u"][0]["tw"], 12.3);
        assert_eq!(v["u"][0].get("sw"), None);
        assert_eq!(v["u"][0].get("sb"), None);
        assert_eq!(v["u"][1].get("tw"), None);
        assert_eq!(v["u"][1]["sw"], 4.5);
        assert_eq!(v["u"][2]["sb"], 1);
    }

    #[test]
    fn join_inline_and_merge_flow_clear_shaped_width() {
        let mut item = A11yItem::new("text", "#0/a", [0.0, 0.0, 30.0, 16.0]);
        item.text = "alpha".into();
        item.shaped_width = Some(30.0);
        join_inline(&mut item, [30.0, 0.0, 28.0, 16.0], vec![A11yRun::plain("beta".into())], false);
        assert_eq!(item.text, "alphabeta");
        assert_eq!(item.shaped_width, None);

        let mut flow = A11yItem::new("text", "#0/f", [0.0, 0.0, 20.0, 16.0]);
        flow.runs.push(A11yRun::plain("one".into()));
        flow.shaped_width = Some(20.0);
        merge_flow(&mut flow, [24.0, 0.0, 20.0, 16.0], vec![A11yRun::plain("two".into())]);
        assert_eq!(flow.runs[0].text, "one two");
        assert_eq!(flow.shaped_width, None);
    }
}
