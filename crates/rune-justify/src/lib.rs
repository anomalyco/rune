//! Total-fit paragraph justification, a port of the Justice engine's whole-word solver.
//!
//! A paragraph is a row of measured words with the gaps between them. [`solve`] picks every line
//! break of the paragraph together (dynamic programming over break points, as Knuth and Plass
//! set TeX's paragraphs), scoring each line by the cube of how far its spaces must stretch or
//! shrink, with fitness classes so a tight line rarely sits next to a loose one, and an
//! emergency pass when nothing fits within the preferred limits. Each [`Line`] says which words
//! it holds and how much each of its spaces grows (positive) or shrinks (negative).
//!
//! The solver measures nothing itself. Build a [`Paragraph`] from widths the renderer will draw
//! (Rune's text layout passes the advances it shaped), or with [`Paragraph::from_text`] and a
//! width function.
//!
//! Not yet ported: dictionary hyphenation, breaks after a source hyphen, and font-measured
//! optical margins. Punctuation hanging and quote openings are here, off unless asked for.

#![forbid(unsafe_code)]

mod solve;

pub use solve::SolveScratch;
pub use solve::solve;
pub use solve::solve_with_scratch;

/// How strictly a line's spacing limits hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Fit within the limits first, then relax stretch scoring; spaces may open past
    /// `stretch` to finish a line flush, but never shrink past `shrink`.
    Balanced,
    /// Stretch and shrink limits are hard; what's left over is reported as a residual.
    Strict,
}

/// How a paragraph's short last line is priced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    /// By the width it misses, relative to the measure.
    Soft,
    /// By the width it misses against its own flexibility.
    Fit,
}

/// A target line count (TeX's `\looseness`, as a count).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineCount {
    /// Exactly this many lines (a count the paragraph can't fill returns the unconstrained optimum).
    Exactly(usize),
    /// As many lines as the paragraph takes set ragged (first fit at natural spacing), so
    /// justifying it never moves what follows.
    Ragged,
}

/// The fitting policy. [`Options::default`] is Justice's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Options {
    /// How far a space may grow, as a fraction of the paragraph's space.
    pub stretch: f64,
    /// How far a space may shrink, as a fraction of the paragraph's space (at most 1).
    pub shrink: f64,
    pub mode: Mode,
    /// Most extra pixels per character (letter spacing a line may take). 0 for none.
    pub tracking: f64,
    /// Cost multiplier for tightening a line rather than opening its spacing.
    pub compression_penalty: f64,
    /// Most extra scoring flexibility, as a fraction of the width, capped at one natural space
    /// per gap, when ordinary fitting fails.
    pub emergency_stretch: f64,
    /// Fraction of a trailing punctuation run's advance allowed past the right margin.
    pub hanging: f64,
    /// Fraction of a leading quote's advance allowed past the left margin.
    pub opening: f64,
    /// Strength of supplied optical margins (0 disables them).
    pub protrusion: f64,
    /// Cost when neighbouring lines' fitness classes differ by more than one.
    pub adjacent_penalty: f64,
    /// Preferred fraction of the measure the last line fills.
    pub last_line: f64,
    pub ending: Ending,
    pub widow_penalty: f64,
    pub lines: Option<LineCount>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            stretch: 0.6,
            shrink: 0.25,
            mode: Mode::Balanced,
            tracking: 0.3,
            compression_penalty: 2.0,
            emergency_stretch: 0.15,
            hanging: 1.0,
            opening: 0.3,
            protrusion: 1.0,
            adjacent_penalty: 100.0,
            last_line: 0.33,
            ending: Ending::Fit,
            widow_penalty: 300.0,
            lines: None,
        }
    }
}

/// Why [`solve`] refused its input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Invalid {
    /// No widths, or one that isn't finite and positive.
    Measure,
    /// A policy value that's negative or not finite, or a fraction over 1.
    Policy,
    /// `LineCount::Exactly(0)`.
    LineCount,
    /// The paragraph's space isn't positive.
    Space,
}

/// A measured paragraph: words, the gaps between them, and prefix sums over both.
///
/// A gap is where a line may break; it holds one or more stretchable spaces (`opportunities`).
/// A word may hold stretchable spaces of its own that never break (a no-break space, a space
/// inside inline code): they count toward its natural width and take the line's spacing too.
/// With one opportunity per gap and none inside words, this is exactly Justice's model.
#[derive(Clone, Debug)]
pub struct Paragraph {
    /// Prefix sums of word widths (`n + 1`).
    widths: Vec<f64>,
    /// Prefix sums of word characters (`n + 1`).
    characters: Vec<f64>,
    /// Prefix sums of stretchable spaces inside words (`n + 1`).
    inner: Vec<f64>,
    /// Prefix sums of gap widths (`n`, the first 0): gap `i` follows word `i`.
    gaps: Vec<f64>,
    /// Prefix sums of gap opportunities (`n`).
    opportunities: Vec<f64>,
    end_hangs: Vec<f64>,
    start_hangs: Vec<f64>,
    start_protrusions: Option<Vec<f64>>,
    end_protrusions: Option<Vec<f64>>,
    /// The paragraph's natural space: the unit of `stretch` and `shrink`.
    space: f64,
}

impl Default for Paragraph {
    fn default() -> Self {
        Self::new(0.0)
    }
}

impl Paragraph {
    /// An empty paragraph whose spaces are `space` wide.
    pub fn new(space: f64) -> Self {
        Self {
            widths: vec![0.0],
            characters: vec![0.0],
            inner: vec![0.0],
            gaps: Vec::new(),
            opportunities: Vec::new(),
            end_hangs: Vec::new(),
            start_hangs: Vec::new(),
            start_protrusions: None,
            end_protrusions: None,
            space,
        }
    }

    /// Resets the paragraph to an empty state matching [`Self::new`], keeping allocated `Vec`
    /// capacities and dropping any optional protrusion arrays.
    pub fn clear(&mut self, space: f64) {
        reset_prefix(&mut self.widths);
        reset_prefix(&mut self.characters);
        reset_prefix(&mut self.inner);
        self.gaps.clear();
        self.opportunities.clear();
        self.end_hangs.clear();
        self.start_hangs.clear();
        self.start_protrusions = None;
        self.end_protrusions = None;
        self.space = space;
    }

    /// Caps retained buffer capacities to `word_cap` words without dropping existing words or
    /// breaking the leading `0.0` prefix-sum sentinel (falling back to fresh allocations if
    /// shrinking leaves excess capacity).
    pub fn shrink_to(&mut self, word_cap: usize) {
        let prefix_cap = word_cap.saturating_add(1);
        shrink_prefix_to(&mut self.widths, prefix_cap);
        shrink_prefix_to(&mut self.characters, prefix_cap);
        shrink_prefix_to(&mut self.inner, prefix_cap);
        shrink_vec_to(&mut self.gaps, word_cap);
        shrink_vec_to(&mut self.opportunities, word_cap);
        shrink_vec_to(&mut self.end_hangs, word_cap);
        shrink_vec_to(&mut self.start_hangs, word_cap);
        if let Some(start) = &mut self.start_protrusions {
            shrink_vec_to(start, word_cap);
        }
        if let Some(end) = &mut self.end_protrusions {
            shrink_vec_to(end, word_cap);
        }
    }

    /// Maximum retained word capacity across this paragraph's internal buffers.
    pub fn capacity(&self) -> usize {
        self.widths
            .capacity()
            .saturating_sub(1)
            .max(self.characters.capacity().saturating_sub(1))
            .max(self.inner.capacity().saturating_sub(1))
            .max(self.gaps.capacity())
            .max(self.opportunities.capacity())
            .max(self.end_hangs.capacity())
            .max(self.start_hangs.capacity())
            .max(self.start_protrusions.as_ref().map_or(0, Vec::capacity))
            .max(self.end_protrusions.as_ref().map_or(0, Vec::capacity))
    }

    /// Words split at ASCII whitespace, measured by `measure` (as Justice's `prepare` does for
    /// plain text, with characters counted as code points). A trailing run of `.,;:!?…’”'"`
    /// may hang, and a leading `“‘"'«‹` may open.
    pub fn from_text(text: &str, measure: impl Fn(&str) -> f64) -> Self {
        let mut p = Self::new(measure(" "));
        for (i, word) in text.split_ascii_whitespace().enumerate() {
            if i > 0 {
                p.push_gap(p.space, 1);
            }
            let width = measure(word);
            let end = word.trim_end_matches(|c| {
                matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | '…' | '’' | '”' | '\'' | '"')
            });
            let start_quote = word
                .chars()
                .next()
                .filter(|c| matches!(*c, '“' | '‘' | '"' | '\'' | '«' | '‹'));
            let char_count = if word.is_ascii() { word.len() } else { word.chars().count() };
            p.push_word(width, char_count as f64, 0);
            let n = p.len() - 1;
            if end.len() < word.len() {
                let hang = measure(&word[end.len()..]);
                p.end_hangs[n] = if hang.is_finite() { hang.min(width.max(0.0)) } else { hang };
            }
            if let Some(q) = start_quote {
                let open = measure(q.encode_utf8(&mut [0; 4]));
                p.start_hangs[n] = if open.is_finite() { open.min(width.max(0.0)) } else { open };
            }
        }
        p
    }

    /// Adds a word `width` wide with `characters` characters (for tracking) and `inner`
    /// stretchable spaces that never break. Between two words, call [`Self::push_gap`].
    pub fn push_word(&mut self, width: f64, characters: f64, inner: usize) {
        let n = self.len();
        if n == 0 {
            self.gaps.push(0.0);
            self.opportunities.push(0.0);
        } else {
            if self.gaps.len() == n {
                let gap = self.gaps[n - 1];
                self.gaps.push(gap);
            }
            if self.opportunities.len() == n {
                let opp = self.opportunities[n - 1];
                self.opportunities.push(opp);
            }
        }
        self.widths.push(self.widths[n] + width);
        self.characters.push(self.characters[n] + characters);
        self.inner.push(self.inner[n] + inner as f64);
        self.end_hangs.push(0.0);
        self.start_hangs.push(0.0);
        if let Some(start) = &mut self.start_protrusions {
            if start.len() == n {
                start.push(0.0);
            }
        }
        if let Some(end) = &mut self.end_protrusions {
            if end.len() == n {
                end.push(0.0);
            }
        }
    }

    /// Adds the gap after the last word: `width` wide, holding `opportunities` spaces.
    pub fn push_gap(&mut self, width: f64, opportunities: usize) {
        let n = self.len();
        if n == 0 {
            return;
        }
        if self.gaps.len() == n {
            let gap = self.gaps[n - 1];
            self.gaps.push(gap + width);
        } else if let Some(gap) = self.gaps.last_mut() {
            *gap += width;
        }
        if self.opportunities.len() == n {
            let opp = self.opportunities[n - 1];
            self.opportunities.push(opp + opportunities as f64);
        } else if let Some(opp) = self.opportunities.last_mut() {
            *opp += opportunities as f64;
        }
    }

    /// Lets word `i`'s trailing punctuation (`hang` pixels) sit past the right margin.
    pub fn set_end_hang(&mut self, i: usize, hang: f64) {
        if let Some(slot) = self.end_hangs.get_mut(i) {
            *slot = hang;
        }
    }

    /// Lets word `i`'s leading quote (`open` pixels) sit past the left margin.
    pub fn set_start_hang(&mut self, i: usize, open: f64) {
        if let Some(slot) = self.start_hangs.get_mut(i) {
            *slot = open;
        }
    }

    /// Font-measured optical margins per word, in pixels: `start` replaces the quote-only
    /// opening, `end` combines with punctuation hanging by taking the larger.
    pub fn set_protrusions(&mut self, start: Vec<f64>, end: Vec<f64>) {
        self.start_protrusions = Some(start);
        self.end_protrusions = Some(end);
    }

    /// How many words it holds.
    pub fn len(&self) -> usize {
        self.widths.len().saturating_sub(1)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Sets its natural space, the unit of `stretch` and `shrink` (a paragraph read from
    /// shaped text knows it only after its first gap).
    pub fn set_space(&mut self, space: f64) {
        self.space = space;
    }

    /// Its natural space.
    pub fn space(&self) -> f64 {
        self.space
    }

    /// The natural width of words `start..end` and the gaps between them.
    pub fn natural(&self, start: usize, end: usize) -> f64 {
        let end = end.min(self.len());
        if start >= end {
            return 0.0;
        }
        self.widths[end] - self.widths[start] + self.gaps[end - 1] - self.gaps[start]
    }

    /// The stretchable spaces on a line of words `start..end`, those inside its words included.
    pub fn opportunities(&self, start: usize, end: usize) -> f64 {
        let end = end.min(self.len());
        if start >= end {
            return 0.0;
        }
        self.opportunities[end - 1] - self.opportunities[start] + self.inner[end] - self.inner[start]
    }

    /// The characters on a line of words `start..end`, counting each gap as one.
    fn characters(&self, start: usize, end: usize) -> f64 {
        let end = end.min(self.len());
        if start >= end {
            return 0.0;
        }
        self.characters[end] - self.characters[start] + (end - start - 1) as f64
    }
}

/// One line of a solved paragraph.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Line {
    /// Its words: `start..end`.
    pub start: usize,
    pub end: usize,
    /// The measure it was fitted to.
    pub width: f64,
    /// Its words and gaps at natural spacing.
    pub natural: f64,
    /// What each of its spaces grows by (negative: shrinks by).
    pub word_spacing: f64,
    /// Letter spacing per character.
    pub tracking: f64,
    /// Optical margin credit it may use past the right and left edges.
    pub hanging: f64,
    pub opening: f64,
    /// What's left after spacing: positive underfilled, negative overfull.
    pub residual: f64,
    /// Whether finishing used spacing past the preferred limits.
    pub relaxed: bool,
    pub cost: f64,
    pub last: bool,
    /// 0 tight, 1 decent, 2 loose, 3 very loose.
    pub fitness: u8,
}

impl Line {
    /// Its width as drawn: natural, plus its spaces' spacing and its tracking.
    pub fn set_width(&self, p: &Paragraph) -> f64 {
        self.natural + self.word_spacing * p.opportunities(self.start, self.end) + self.tracking * p.characters(self.start, self.end)
    }
}

/// A solved paragraph.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub lines: Vec<Line>,
    pub cost: f64,
    /// Lines scored on the way: the work the solve did.
    pub candidates: usize,
}

#[inline]
fn reset_prefix(v: &mut Vec<f64>) {
    v.truncate(1);
    if let Some(first) = v.first_mut() {
        *first = 0.0;
    } else {
        v.push(0.0);
    }
}

#[inline]
pub(crate) fn shrink_vec_to<T>(v: &mut Vec<T>, max_cap: usize) {
    let target = max_cap.max(v.len());
    if v.capacity() > target {
        v.shrink_to(target);
        if v.is_empty() && v.capacity() > target {
            *v = Vec::new();
        }
    }
}

#[inline]
fn shrink_prefix_to(v: &mut Vec<f64>, max_cap: usize) {
    let target = max_cap.max(v.len()).max(1);
    if v.capacity() > target {
        v.shrink_to(target);
        if v.capacity() > target && v.len() == 1 {
            let first = v[0];
            *v = vec![first];
        }
    }
    if v.is_empty() {
        *v = vec![0.0];
    }
}

#[cfg(test)]
mod solve_fast_tests;
#[cfg(test)]
mod tests;