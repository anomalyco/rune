//! Text slicing, inline link runs, and inline/flowed run merging for the web DOM mirror.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use super::{A11yItem, A11yRun, round1};

/// Authored text of `spec.content[a..b]` for the web DOM mirror: before `El::text_case` (CSS
/// `text-transform` supplies the visual casing), without `El::uncopied` bytes, and with replaced
/// inline images spoken by their `InlineImage::label`.
pub(crate) fn clean_slice(spec: &crate::el::TextSpec, a: usize, b: usize) -> String {
    let end = b.min(spec.content.len());
    let start = a.min(end);
    if end <= start {
        return String::new();
    }
    spec.extract_slice(start as u32, end as u32, crate::el::Extract::SPOKEN)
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

pub(super) fn text_runs(path: &str, spec: &crate::el::TextSpec) -> Vec<A11yRun> {
    if spec.cold.links.is_empty() {
        let t = clean_slice(spec, 0, spec.content.len());
        return if t.is_empty() { Vec::new() } else { vec![A11yRun::plain(t)] };
    }
    let mut out: Vec<A11yRun> = Vec::new();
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
        let (la, lb) = ((link.start as usize).min(spec.content.len()), (link.end as usize).min(spec.content.len()));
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
                    });
                } else {
                    push_plain(&mut out, label);
                }
            }
        }
        at = at.max(lb);
    }
    if at < spec.content.len() {
        push_plain(&mut out, clean_slice(spec, at, spec.content.len()));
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
pub(super) fn join_inline(prev: &mut A11yItem, rect: [f32; 4], mut runs: Vec<A11yRun>, gap: bool) {
    prev.rect = union(prev.rect, rect);
    let ends_blank = if prev.runs.is_empty() { prev.text.ends_with(char::is_whitespace) } else { prev.runs.last().is_some_and(|r| r.text.ends_with(char::is_whitespace)) };
    if gap && !ends_blank && runs.first().is_some_and(|r| !r.text.starts_with(char::is_whitespace)) {
        runs.insert(0, A11yRun::plain(" ".into()));
    }
    if prev.runs.is_empty() && runs.iter().all(|r| r.is_plain()) {
        for r in runs { prev.text.push_str(&r.text); }
        return;
    }
    if prev.runs.is_empty() {
        prev.runs.push(A11yRun::plain(std::mem::take(&mut prev.text)));
    }
    for r in runs {
        match prev.runs.last_mut() {
            Some(last) if last.is_plain() && r.is_plain() => last.text.push_str(&r.text),
            _ => prev.runs.push(r),
        }
    }
}
