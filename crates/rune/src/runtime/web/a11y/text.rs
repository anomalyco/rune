//! Text slicing, inline link runs, and inline/flowed run merging for the web DOM mirror.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use super::{A11yItem, A11yRun, round1};

/// Authored text of `spec.content[a..b]` for the web DOM mirror: before `El::text_case` (CSS
/// `text-transform` supplies the visual casing), without `El::uncopied` bytes, and with replaced
/// inline images spoken by their `InlineImage::label`.
pub(crate) fn clean_slice(spec: &crate::el::TextSpec, a: usize, b: usize) -> String {
    clean_slice_for(spec, None, a, b)
}

pub(super) fn clean_slice_for(spec: &crate::el::TextSpec, input: Option<&crate::el::InputSpec>, a: usize, b: usize) -> String {
    let content = spec.display_str(input);
    let end = b.min(content.len());
    let start = a.min(end);
    if end <= start {
        return String::new();
    }
    spec.extract_slice_for(content, start as u32, end as u32, crate::el::Extract::SPOKEN)
        .map(std::borrow::Cow::into_owned)
        .unwrap_or_default()
}

/// Inline link help as an accessible description: plain words, omitted when empty or an exact
/// duplicate of the link's own label.
pub(super) fn link_description(help: Option<&str>, label: &str) -> Option<String> {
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
pub(super) fn positioned_runs(
    path: &str,
    spec: &crate::el::TextSpec,
    pt: &crate::text::PositionedText,
    scale: [f32; 2],
) -> Vec<A11yRun> {
    if pt.is_empty() {
        return Vec::new();
    }
    if pt.len() > MAX_POSITIONED_MIRROR_BYTES || pt.line_count() > MAX_POSITIONED_MIRROR_LINES {
        return text_runs(path, spec);
    }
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
    for (range, line_rect) in lines {
        if spec.cold.links.is_empty() {
            let text = clean_slice(spec, range.start, range.end);
            if !text.is_empty() {
                out.push(A11yRun {
                    text,
                    href: None,
                    path: None,
                    link: None,
                    description: None,
                    rect: Some(scale_positioned_rect(line_rect, scale)),
                });
            }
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
                let text = clean_slice(spec, at, la);
                if !text.is_empty() {
                    let r = positioned_range_rect(pt, at, la, line_rect);
                    out.push(A11yRun {
                        text,
                        href: None,
                        path: None,
                        link: None,
                        description: None,
                        rect: Some(scale_positioned_rect(r, scale)),
                    });
                }
            }
            if lb > la {
                let label = clean_slice(spec, la, lb);
                if !label.is_empty() {
                    let r = positioned_range_rect(pt, la, lb, line_rect);
                    let scaled = Some(scale_positioned_rect(r, scale));
                    if let Ok(href) = crate::open_url::check_href(link.href.as_deref().unwrap_or(&link.id)) {
                        let description = link_description(link.help.as_deref(), &label);
                        let real_href = (link.href.is_some() || is_inline_url(&href)).then_some(href);
                        out.push(A11yRun {
                            text: label,
                            href: real_href,
                            path: Some(path.to_owned()),
                            link: Some(idx),
                            description,
                            rect: scaled,
                        });
                    } else {
                        out.push(A11yRun {
                            text: label,
                            href: None,
                            path: None,
                            link: None,
                            description: None,
                            rect: scaled,
                        });
                    }
                }
            }
            at = at.max(lb);
        }
        if at < range.end {
            let text = clean_slice(spec, at, range.end);
            if !text.is_empty() {
                let r = positioned_range_rect(pt, at, range.end, line_rect);
                out.push(A11yRun {
                    text,
                    href: None,
                    path: None,
                    link: None,
                    description: None,
                    rect: Some(scale_positioned_rect(r, scale)),
                });
            }
        }
    }
    out
}

pub(super) fn text_runs(path: &str, spec: &crate::el::TextSpec) -> Vec<A11yRun> {
    let content_len = spec.content_str().len();
    if content_len == 0 {
        let t = spec
            .extract_slice(0, 0, crate::el::Extract::SPOKEN)
            .map(std::borrow::Cow::into_owned)
            .unwrap_or_default();
        return if t.is_empty() { Vec::new() } else { vec![A11yRun::plain(t)] };
    }
    if spec.cold.links.is_empty() {
        let t = clean_slice(spec, 0, content_len);
        return if t.is_empty() { Vec::new() } else { vec![A11yRun::plain(t)] };
    }
    let mut out: Vec<A11yRun> = Vec::with_capacity(spec.cold.links.len().saturating_mul(2).saturating_add(1));
    let mut at = 0usize;
    let push_plain = |out: &mut Vec<A11yRun>, text: String| {
        if text.is_empty() { return; }
        if let Some(last) = out.last_mut().filter(|r| r.is_plain()) {
            last.text.push_str(&text);
        } else {
            out.push(A11yRun::plain(text));
        }
    };
    for (idx, link) in spec.cold.links.iter().enumerate() {
        let (la, lb) = ((link.start as usize).min(content_len), (link.end as usize).min(content_len));
        if la > at {
            push_plain(&mut out, clean_slice(spec, at, la));
        }
        if lb > la {
            let label = clean_slice(spec, la, lb);
            if !label.is_empty() {
                if let Ok(href) = crate::open_url::check_href(link.href.as_deref().unwrap_or(&link.id)) {
                    let description = link_description(link.help.as_deref(), &label);
                    let real_href = (link.href.is_some() || is_inline_url(&href)).then_some(href);
                    out.push(A11yRun {
                        text: label,
                        href: real_href,
                        path: Some(path.to_owned()),
                        link: Some(idx),
                        description,
                        rect: None,
                    });
                } else {
                    push_plain(&mut out, label);
                }
            }
        }
        at = at.max(lb);
    }
    if at < content_len {
        push_plain(&mut out, clean_slice(spec, at, content_len));
    }
    out
}

/// Joins one more flowed word run into the paragraph item before it.
pub(super) fn merge_flow(prev: &mut A11yItem, rect: [f32; 4], runs: Vec<A11yRun>) {
    prev.rect = union(prev.rect, rect);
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

pub(super) fn inset_rect(rect: [f32; 4], inset: [f32; 4]) -> [f32; 4] {
    [round1(rect[0] + inset[0]), round1(rect[1] + inset[1]),
        round1((rect[2] - inset[0] - inset[2]).max(0.0)), round1((rect[3] - inset[1] - inset[3]).max(0.0))]
}

/// The last text item and where its node's laid-out box ends, so a sibling text that carries on
/// the same line joins it: a code line drawn one text per token mirrors as one line, which reads,
/// finds and copies as the line rather than token by token.
#[derive(Clone, Copy)]
pub(super) struct Inline {
    pub(super) parent: Option<usize>,
    pub(super) item: usize,
    pub(super) right: f32,
    pub(super) top: f32,
    pub(super) bottom: f32,
    pub(super) style: crate::tok::TextStyle,
    pub(super) case: Option<crate::TextCase>,
    pub(super) selectable: bool,
    pub(super) flow: crate::el::Flow,
}

impl Inline {
    /// The gap in points from the last text to `target`, when `target` carries on its line in the
    /// same face; a larger gap is a separate column, not the same run of text.
    pub(super) fn gap(
        &self,
        target: [f32; 4],
        style: crate::tok::TextStyle,
        case: Option<crate::TextCase>,
        selectable: bool,
        flow: crate::el::Flow,
    ) -> Option<f32> {
        let a = self.style;
        let same_face = (a.family, a.size, a.weight, a.tracking) == (style.family, style.size, style.weight, style.tracking)
            && self.case == case && self.selectable == selectable && self.flow == flow;
        let height = (self.bottom - self.top).min(target[3] - target[1]);
        let overlap = self.bottom.min(target[3]) - self.top.max(target[1]);
        let gap = target[0] - self.right;
        (same_face && height > 0.0 && overlap >= height * 0.5 && (-0.5..=style.size * 0.6).contains(&gap)).then_some(gap)
    }
}

/// Appends a sibling's text to the line item before it, with a space when a visible gap stands
/// for one.
pub(super) fn join_inline(prev: &mut A11yItem, rect: [f32; 4], runs: Vec<A11yRun>, gap: bool) {
    prev.rect = union(prev.rect, rect);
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
