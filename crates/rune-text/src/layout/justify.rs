//! Total-fit justification ([`El::justify_total_fit`](../../rune/struct.El.html)): every line
//! break of a paragraph chosen together by `rune-justify`, from the advances Parley shaped.
//!
//! Parley justifies a line only by opening its spaces, and only greedily broken lines. Total
//! fit needs chosen breaks and spaces that shrink too, so a total-fit text shapes with every
//! space [`BASE_EM`] narrower than its font's. Each line then breaks where the solver put it
//! (a cap just wider than its words) and keeps the width it is set to (its words at natural
//! spacing plus the solver's spacing per space). Parley's own justification opens each space
//! by the difference, back past natural for a loose line or less for a tight one; a paragraph's
//! last line opens by exactly [`BASE_EM`] and reads at natural spacing. Glyph positions, hit
//! testing, selection and decorations all come from Parley's justified layout as before.

use parley::{Layout, PositionedLayoutItem};
use rune_core::fx::FxHashMap;

use crate::Ink;
use rune_core::tok::{Family, TextStyle};

/// How much narrower than its font's each space shapes in total-fit text, in ems: enough for
/// any proportional font's space to shrink by [`OPTIONS`]' `shrink` (a quarter of a space).
pub(crate) const BASE_EM: f32 = 0.125;

/// Mixed into a total-fit text's shape key: its spaces shape narrower.
pub(crate) const KEY: u64 = 0x6a75_7374_6966_7901;

/// Justice's defaults, without letter spacing (Parley spaces a line only between its words) or
/// optical margins (not yet measured from the font), and with the soft ending: a short last
/// line costs in proportion to how short it is. Fit's ending prices any last line under a
/// third of the measure like a line spaced several times past its limit, and a reply's long
/// unbreakable code paths and links leave few ways around one.
const OPTIONS: rune_justify::Options = rune_justify::Options {
    stretch: 0.6,
    shrink: 0.25,
    mode: rune_justify::Mode::Balanced,
    tracking: 0.0,
    compression_penalty: 2.0,
    emergency_stretch: 0.15,
    hanging: 0.0,
    opening: 0.0,
    protrusion: 0.0,
    adjacent_penalty: 100.0,
    last_line: 0.33,
    ending: rune_justify::Ending::Soft,
    widow_penalty: 300.0,
    lines: None,
};

/// Whether `text` sets total-fit: proportional, plain paragraphs, no tabs (they space by word
/// spacing), and left to right (a right-to-left run reorders its line).
pub(crate) fn eligible(text: &str, blocks: &[crate::Block], style: TextStyle, base: parley::BaseDirection) -> bool {
    !matches!(style.family, Family::Mono | Family::SystemMono)
        && base != parley::BaseDirection::Rtl
        && blocks.iter().all(|&b| b == crate::Block::Paragraph)
        && !text.contains('\t')
        && !text.chars().any(rtl)
}

fn rtl(c: char) -> bool {
    matches!(c, '\u{0590}'..='\u{08FF}' | '\u{FB1D}'..='\u{FDFF}' | '\u{FE70}'..='\u{FEFF}' | '\u{10800}'..='\u{10FFF}' | '\u{1E800}'..='\u{1EFFF}' | '\u{202B}' | '\u{202E}' | '\u{2067}')
}

/// What a total-fit line breaks at and is set to: `cap` is the content advance it breaks
/// within (its words, a hair over), `width` the content width it is justified to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FitLine {
    pub cap: f32,
    pub width: f32,
}

/// The lines each paragraph of `layout` takes, by `(paragraph, line in it)`. `layout` is
/// shaped with [`BASE_EM`] spaces and broken once (any way); `room` gives a paragraph's first
/// and following lines' content room in device px (`None` when unbounded). `base` is the
/// spaces' narrowing in device px (negative). Inline boxes stay with the word they touch;
/// spaces inside `no_wrap` ranges and no-break spaces never break and stretch with the line.
pub(crate) fn plan(layout: &Layout<Ink>, text: &str, no_wrap: &[(usize, usize)], base: f32, room: impl Fn(usize, bool) -> Option<f32>) -> FxHashMap<(usize, usize), FitLine> {
    let mut out = FxHashMap::default();
    let mut para = Builder::new(base);
    let mut index = 0;
    for line in layout.lines() {
        // A run split by style (a link's colour, bold) yields a glyph run per piece, each
        // handing back the whole run: read each run's clusters once.
        let mut read = None;
        for item in line.items() {
            match item {
                PositionedLayoutItem::GlyphRun(g) => {
                    let range = g.run().text_range();
                    if read.replace(range.clone()) == Some(range) {
                        continue;
                    }
                    for c in g.run().clusters() {
                        let at = c.text_range().start;
                        if c.is_hard_line_break() {
                            para.finish(index, &room, &mut out);
                            para = Builder::new(base);
                            index += 1;
                        } else if c.is_space_or_nbsp() {
                            let breaks = text.as_bytes().get(at) == Some(&b' ') && !no_wrap.iter().any(|&(s, e)| s <= at && at + 1 < e);
                            para.space(c.advance(), breaks);
                        } else {
                            para.ink(c.advance());
                        }
                    }
                }
                PositionedLayoutItem::InlineBox(b) => para.ink(b.width),
            }
        }
    }
    para.finish(index, &room, &mut out);
    out
}

/// One paragraph's words and gaps as its clusters arrive in order.
struct Builder {
    base: f32,
    p: rune_justify::Paragraph,
    /// The word being read: width, characters, spaces inside it.
    word: Option<(f64, f64, usize)>,
    /// Breaking spaces since the last word: width and count.
    gap: (f64, usize),
    space: Option<f64>,
}

impl Builder {
    fn new(base: f32) -> Self {
        Self { base, p: rune_justify::Paragraph::new(1.0), word: None, gap: (0.0, 0), space: None }
    }

    fn ink(&mut self, advance: f32) {
        self.flush_gap();
        let w = self.word.get_or_insert((0.0, 0.0, 0));
        w.0 += f64::from(advance);
        w.1 += 1.0;
    }

    fn space(&mut self, advance: f32, breaks: bool) {
        let natural = f64::from(advance - self.base);
        if breaks && self.word.is_some() {
            self.flush_word();
            self.space.get_or_insert(natural);
            self.gap.0 += natural;
            self.gap.1 += 1;
        } else if !breaks || self.gap.1 == 0 {
            // A space that can't break, or one before the first word: part of the word.
            self.flush_gap();
            let w = self.word.get_or_insert((0.0, 0.0, 0));
            w.0 += natural;
            w.1 += 1.0;
            w.2 += 1;
        } else {
            self.gap.0 += natural;
            self.gap.1 += 1;
        }
    }

    fn flush_word(&mut self) {
        if let Some((width, chars, inner)) = self.word.take() {
            self.p.push_word(width, chars, inner);
        }
    }

    fn flush_gap(&mut self) {
        if self.gap.1 > 0 {
            self.p.push_gap(self.gap.0, self.gap.1);
            self.gap = (0.0, 0);
        }
    }

    /// Solves the paragraph and records its lines as paragraph `index`.
    fn finish(mut self, index: usize, room: &impl Fn(usize, bool) -> Option<f32>, out: &mut FxHashMap<(usize, usize), FitLine>) {
        // Spaces after the last word stay on its line and take its spacing.
        if self.gap.1 > 0 {
            let (width, count) = std::mem::take(&mut self.gap);
            let w = self.word.get_or_insert((0.0, 0.0, 0));
            w.0 += width;
            w.2 += count;
        }
        self.flush_word();
        let mut p = self.p;
        if p.is_empty() {
            return;
        }
        let space = self.space.unwrap_or(1.0).max(0.01);
        p.set_space(space);
        let base = f64::from(self.base);
        let mut push = |k: usize, start: usize, end: usize, spacing: f64| {
            let natural = p.natural(start, end);
            let spaces = p.opportunities(start, end);
            out.insert((index, k), FitLine { cap: (natural + spaces * base) as f32 + 0.5, width: (natural + spaces * spacing) as f32 });
        };
        let (Some(first), Some(rest)) = (room(index, true), room(index, false)) else {
            push(0, 0, p.len(), 0.0);
            return;
        };
        match rune_justify::solve(&p, &[f64::from(first.max(1.0)), f64::from(rest.max(1.0))], &OPTIONS) {
            Ok(layout) => {
                for (k, line) in layout.lines.iter().enumerate() {
                    push(k, line.start, line.end, line.word_spacing);
                }
            }
            Err(_) => push(0, 0, p.len(), 0.0),
        }
    }
}

/// Parley's alignment options for a total-fit layout: a last line justifies too, to the width
/// [`plan`] gave it, which sets it at natural spacing.
pub(crate) fn alignment(fit: bool) -> parley::AlignmentOptions {
    parley::AlignmentOptions { last_line_alignment: fit.then_some(parley::Alignment::Justify), ..parley::AlignmentOptions::default() }
}