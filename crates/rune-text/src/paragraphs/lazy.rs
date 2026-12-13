//! A long paste's lines that wait to be shaped: printable ASCII measured once per style, the
//! records that wait at their exact heights, and the fill that shapes them a few a frame, taking
//! a run apart where it shapes.
use std::hash::{Hash, Hasher};

use super::*;

/// What shapes the paragraphs a long paste left waiting ([`TextSystem::fill_paragraphs`]). A
/// waiting paragraph is plain printable ASCII that fits on one line, so its height is the
/// style's one line exactly and nothing moves when its layout lands.
pub(crate) struct Lazy {
    pub(super) content: Rc<str>,
    pub(super) spans: Rc<[Span]>,
    pub(super) disjoint_spans: bool,
    pub(super) style: TextStyle,
    pub(super) scale: f32,
    pub(super) wrap_anywhere: bool,
    /// Its layout's entry in the cache, which a fill replaces.
    pub(super) cache_key: u64,
    /// What keys a run's lines when a fill takes it apart (`key_paragraphs`).
    pub(super) style_key: u64,
    pub(super) forced: Option<Flow>,
    pub(super) start_flow: Flow,
    pub(super) element_features: Box<[([u8; 4], u16)]>,
    pub(super) mono_tab_columns: std::num::NonZeroU8,
    pub(super) byte_order: bool,
    pub(super) ascii: Rc<AsciiLine>,
}

/// One line of printable ASCII in a style: each character's advance and the line's height
/// (device px), read from one shaped line, and an empty layout to stand in for a paragraph not
/// shaped yet.
#[doc(hidden)]
pub struct AsciiLine {
    pub advance: [f32; 95],
    /// The widest character's advance: a line this many times its length that fits needs no sum.
    pub(crate) widest: f32,
    pub height: f32,
    /// True when every printable ASCII character has the same advance (a fixed-pitch face).
    pub fixed_pitch: bool,
    pub(super) empty: Rc<Layout<Ink>>,
}

/// Whether every byte of `s` is printable ASCII (`0x20..0x7f`), eight at a time.
pub(super) fn printable(s: &[u8]) -> bool {
    let (chunks, rem) = s.as_chunks::<8>();
    for &c in chunks {
        let w = u64::from_le_bytes(c);
        // A byte under 0x20 borrows when 0x20 is taken from it; one at or over 0x7f has its top
        // bit set once 1 is added to it.
        let low = w.wrapping_sub(0x2020_2020_2020_2020) & !w;
        let high = w.wrapping_add(0x0101_0101_0101_0101) | w;
        if (low | high) & 0x8080_8080_8080_8080 != 0 { return false; }
    }
    rem.iter().all(|b| (0x20..0x7f).contains(b))
}

impl AsciiLine {
    /// `words`' height and width when they're printable ASCII that fits on one line at
    /// `max_width`, with room to spare for what kerning and ligatures do to the sum. A line no
    /// wider than `floor` however wide its characters (a wider line beside it, whose width only
    /// a maximum reads) reports `floor`, summing none of them. With `printable_known`, `words`
    /// are known to be printable ASCII already (a line keying read once).
    pub(super) fn one_line(&self, words: &str, max_width: Option<f32>, floor: f32, printable_known: bool) -> Option<(f32, f32)> {
        let bound = words.len() as f32 * self.widest;
        if bound <= floor && max_width.is_none_or(|m| bound * 1.03 + 2.0 <= m) && (printable_known || printable(words.as_bytes())) {
            return Some((self.height, floor));
        }
        let mut w = 0.0f32;
        for b in words.bytes() {
            if !(0x20..0x7f).contains(&b) { return None; }
            w += self.advance[(b - 0x20) as usize];
        }
        max_width.is_none_or(|m| w * 1.03 + 2.0 <= m).then_some((self.height, w))
    }

    /// Whether `max_width` is a genuine min-content probe (`Some(0.0)`): no line it breaks there
    /// is shown. Positive definite widths that cannot prove a single-line fit must break eagerly.
    pub(super) fn narrow(&self, max_width: Option<f32>) -> bool {
        max_width == Some(0.0)
    }

    /// `words` broken at their narrowest, estimated: a line per space-separated word, as wide as
    /// the widest. Only a min-content measure asks, for the width. A word no wider than `floor`
    /// however wide its characters isn't summed, as `one_line` doesn't.
    pub(super) fn narrowest(&self, words: &str, floor: f32) -> Option<(f32, f32)> {
        let b = words.as_bytes();
        let (mut lines, mut widest, mut start) = (0usize, floor, 0usize);
        let mut word = |s: usize, e: usize| {
            if e == s { return; }
            lines += 1;
            if (e - s) as f32 * self.widest > widest {
                widest = widest.max(b[s..e].iter().map(|&c| self.advance[(c - 0x20) as usize]).sum());
            }
        };
        // Eight bytes at a time: whether all are printable, and where the spaces are.
        let (chunks, rem) = b.as_chunks::<8>();
        let mut at = 0;
        for &c in chunks {
            let w = u64::from_le_bytes(c);
            let (low, high) = (w.wrapping_sub(0x2020_2020_2020_2020) & !w, w.wrapping_add(0x0101_0101_0101_0101) | w);
            if (low | high) & 0x8080_8080_8080_8080 != 0 { return None; }
            // A space is a zero byte of `w ^ 0x20..`, flagged exactly (no borrow between bytes).
            let x = w ^ 0x2020_2020_2020_2020;
            let mut spaces = !((x & 0x7f7f_7f7f_7f7f_7f7f).wrapping_add(0x7f7f_7f7f_7f7f_7f7f) | x | 0x7f7f_7f7f_7f7f_7f7f);
            while spaces != 0 {
                let j = at + (spaces.trailing_zeros() / 8) as usize;
                word(start, j);
                start = j + 1;
                spaces &= spaces - 1;
            }
            at += 8;
        }
        for (k, &c) in rem.iter().enumerate() {
            if !(0x20..0x7f).contains(&c) { return None; }
            if c == b' ' {
                word(start, at + k);
                start = at + k + 1;
            }
        }
        word(start, b.len());
        Some((self.height * lines.max(1) as f32, widest))
    }
}
impl TextSystem {
    /// Find can ask for a range before the field paints. Resolve just the waiting lines
    /// intersecting each mark, including marks that cross a packed run's boundary.
    #[doc(hidden)]
    pub fn prepare_highlights(&mut self, laid: &mut Rc<ParagraphLayout>, marks: &[crate::TextHighlight]) {
        for m in marks {
            let Some(lazy) = &laid.lazy else { break };
            let row = |p: Piece<'_>, byte: usize| {
                let at = byte.clamp(p.start, p.end);
                let lines = lazy.content.as_bytes()[p.start..at].iter().filter(|&&b| b == b'\n').count();
                p.y + (lines as f32 + 0.5) * lazy.ascii.height
            };
            let rows = if m.is_caret() {
                let at = (m.start as usize).min(lazy.content.len());
                let p = laid.piece_at(at);
                if p.shaped { continue; }
                let y = row(p, at);
                (y, y)
            } else {
                let end = (m.end as usize).min(lazy.content.len());
                let start = m.start as usize;
                if start >= end { continue; }
                let mut waiting = laid.paragraph_window(start, end).filter(|p| !p.shaped);
                let Some(first) = waiting.next() else { continue };
                let last = waiting.last().unwrap_or(first);
                (row(first, start), row(last, end - 1))
            };
            if let Some((filled, moved)) = self.fill_paragraphs(laid, std::time::Duration::MAX, rows, 0.0) {
                *laid = filled;
                if moved && let Some((exact, _)) = self.fill_paragraphs(laid, std::time::Duration::MAX, rows, f32::INFINITY) { *laid = exact; }
            }
        }
    }

    /// Printable ASCII in `style` at `scale`, measured once: None when its characters don't all
    /// come from one font, whose one line is then not every ASCII line's.
    pub(crate) fn ascii_line(&mut self, style: TextStyle, scale: f32, wrap_anywhere: bool) -> Option<Rc<AsciiLine>> {
        self.ascii_line_with(style, scale, wrap_anywhere, &[])
    }

    /// Like [`Self::ascii_line`], applying element-level OpenType `element_features`.
    pub(crate) fn ascii_line_with(
        &mut self,
        style: TextStyle,
        scale: f32,
        wrap_anywhere: bool,
        element_features: &[([u8; 4], u16)],
    ) -> Option<Rc<AsciiLine>> {
        self.follow_family_features();
        let key = {
            let mut h = hash::KeyHasher::default();
            (hash::text_hash("", &[], style, scale, None), wrap_anywhere, element_features).hash(&mut h);
            if self.family_features_hash != 0 {
                self.family_features_hash.hash(&mut h);
            }
            h.finish()
        };
        if let Some(m) = self.ascii.get(&key) { return m.clone(); }
        let sample: String = (0x21u8..0x7f).flat_map(|b| [b as char, ' ']).collect();
        let base_in = TextInput { wrap_anywhere, element_features, dir: TextDir::Fixed(Flow::Ltr), ..TextInput::plain("", &[], style) };
        let l = self.layout_input(&TextInput { content: &sample, ..base_in }, scale, None, Alignment::Start, Keep::Owned);
        let empty = self.layout_input(&base_in, scale, None, Alignment::Start, Keep::Owned);
        let measured = (|| {
            let line = l.lines().next().filter(|_| l.lines().count() == 1)?;
            let mut runs = line.runs();
            let run = runs.next().filter(|_| runs.next().is_none())?;
            let mut advance = [f32::NAN; 95];
            for cluster in run.clusters() {
                let r = cluster.text_range();
                let b = *sample.as_bytes().get(r.start)?;
                if r.len() != 1 || !(0x20..0x7f).contains(&b) { return None; }
                advance[(b - 0x20) as usize] = cluster.advance();
            }
            advance.iter().all(|a| a.is_finite()).then(|| {
                let (widest, narrowest) = (advance.iter().copied().fold(0.0, f32::max), advance.iter().copied().fold(f32::INFINITY, f32::min));
                Rc::new(AsciiLine { advance, widest, height: l.height(), fixed_pitch: (widest - narrowest).abs() <= 1e-4, empty })
            })
        })();
        let at_cap = self.ascii.len() >= 512;
        match self.ascii.entry(key) {
            std::collections::hash_map::Entry::Occupied(occ) => {
                *occ.into_mut() = measured.clone();
            }
            std::collections::hash_map::Entry::Vacant(vac) => {
                if !at_cap {
                    vac.insert(measured.clone());
                } else {
                    drop(vac);
                    self.ascii.clear();
                    self.ascii.insert(key, measured.clone());
                }
            }
        }
        measured
    }

    /// Shapes waiting paragraphs of `laid` for up to `budget`, those meeting device rows `rows`
    /// first, then the nearest, none further than `reach` from them: the layout with them shaped
    /// (cached in its place), and whether a height moved (it shouldn't: a waiting height is
    /// exact). A run is taken apart into its lines, each keyed as keying would, before its first
    /// line is shaped. None when none were waiting.
    #[doc(hidden)]
    pub fn fill_paragraphs(&mut self, laid: &ParagraphLayout, budget: std::time::Duration, rows: (f32, f32), reach: f32) -> Option<(Rc<ParagraphLayout>, bool)> {
        self.follow_language();
        self.follow_script_fonts();
        self.follow_family_features();
        if laid.shaped_epoch != self.shaped_epoch {
            return None;
        }
        let lazy = laid.lazy.clone()?;
        // The crate's clock: the standard library's has none in a browser, and panics there.
        let start = rune_core::time::now();
        let distance = |p: &Paragraph| if p.y + p.height >= rows.0 && p.y <= rows.1 { 0.0 } else { (rows.0 - p.y - p.height).max(p.y - rows.1) };
        let mut paragraphs = laid.paragraphs.clone();
        let (mut moved, mut shaped_any) = (false, false);
        loop {
            if shaped_any && start.elapsed() >= budget { break; }
            // The nearest waiting record: out from where the rows start, both ways.
            let mid = paragraphs.partition_point(|p| p.y + p.height < rows.0);
            let up = paragraphs[mid..].iter().position(|p| !p.is_shaped()).map(|i| mid + i);
            let down = paragraphs[..mid].iter().rposition(|p| !p.is_shaped());
            let k = match (up, down) {
                (Some(u), Some(d)) => if distance(&paragraphs[u]) <= distance(&paragraphs[d]) { u } else { d },
                (Some(k), None) | (None, Some(k)) => k,
                (None, None) => break,
            };
            if distance(&paragraphs[k]) > reach { break; }
            if paragraphs[k].is_run() {
                let lines = split_run(&lazy, laid.max_width, &paragraphs, k, rows);
                paragraphs.splice(k..k + 1, lines);
                continue;
            }
            let para_indent = if k == 0 { laid.text_indent } else { 0.0 };
            let para_ll = laid.line_layouts.get(k).map_or(&[][..], std::slice::from_ref);
            let p = &mut paragraphs[k];
            let (ps, pe) = (p.start_byte(), p.end_byte());
            let words = &lazy.content[ps..pe];
            let spans: Vec<Span> = spans_in(&lazy.spans, ps, pe, &[], lazy.disjoint_spans).collect();
            let dir = if lazy.byte_order { TextDir::ByteOrder } else { TextDir::Fixed(p.flow()) };
            let para_in = TextInput { shape_key: Some(p.key), text_indent: para_indent, hanging_indent: laid.hanging_indent, line_layouts: para_ll, element_features: &lazy.element_features, mono_tab_columns: lazy.mono_tab_columns, wrap_anywhere: lazy.wrap_anywhere, dir, ..TextInput::plain(words, &spans, lazy.style) };
            let l = self.layout_input(&para_in, lazy.scale, laid.max_width, laid.align, Keep::Owned);
            moved |= l.height() != p.height;
            (p.height, p.widths, p.layout) = (l.height(), [l.width(), l.full_width()], l);
            p.set_shaped(true);
            shaped_any = true;
        }
        let (mut y, mut width, mut full_width, mut line_offset) = (0.0f64, 0.0f32, 0.0f32, 0u32);
        for (k, p) in paragraphs.iter_mut().enumerate() {
            let shaped = p.is_shaped();
            let want_frac = if shaped && p.layout.len() > 1 { (y - y.floor()) as f32 } else { 0.0 };
            if shaped && (want_frac - p.y_frac).abs() > 1e-5 {
                let para_indent = if k == 0 { laid.text_indent } else { 0.0 };
                let words = &lazy.content[p.start_byte()..p.end_byte()];
                let para_ll = laid.line_layouts.get(k).map_or(&[][..], std::slice::from_ref);
                line_break::rebreak_at_y(Rc::make_mut(&mut p.layout), words, &[], crate::CodeBlockLayout::DEFAULT, para_indent, laid.hanging_indent, para_ll, lazy.style.size, lazy.scale, laid.max_width, lazy.wrap_anywhere, laid.align, f64::from(want_frac));
                self.layout_ids.build(&p.layout);
                (p.height, p.widths) = (p.layout.height(), [p.layout.width(), p.layout.full_width()]);
            }
            p.y = if want_frac != 0.0 { y.floor() as f32 } else { y.round() as f32 };
            p.y_frac = want_frac;
            p.line_offset = line_offset;
            line_offset = line_offset.saturating_add(flow::para_visual_lines(p).min(u32::MAX as usize) as u32);
            if shaped {
                y += f64::from(p.height);
            } else {
                for _ in 0..p.lines { y += f64::from(lazy.ascii.height); }
            }
            (width, full_width) = (width.max(p.widths[0]), full_width.max(p.widths[1]));
        }
        let left = paragraphs.iter().any(|p| !p.is_shaped());
        let built = Rc::new(laid.with_filled(paragraphs, width, full_width, y as f32, self.shaped_epoch, left.then_some(lazy.clone())));
        let g = self.generation;
        let cost = built.cache_cost();
        let promoted = self.paragraphs.get(&lazy.cache_key).is_some_and(Entry::is_promoted);
        self.paragraphs.insert(lazy.cache_key, Entry::new(built.clone(), g, cost, built.whole).with_promoted(promoted));
        if self.last_paragraphs.as_ref().is_some_and(|l| std::ptr::eq(&**l, laid)) { self.last_paragraphs = Some(built.clone()); }
        Some((built, moved))
    }
}

/// How many lines a fill takes out of a run at once, at least: those it shapes next and the rows
/// around them. The rest stay runs, so the frames after a long paste hold a few records, not one
/// per line.
const SPLIT_LINES: usize = 64;

/// Run `k` taken apart where `rows` meet it, or at its end nearest them: its lines there as
/// waiting paragraphs of their own, keyed as `key_paragraphs` keys a line, between the runs its
/// lines before and after them stay, each as wide as its widest line.
fn split_run(lazy: &Lazy, max_width: Option<f32>, paragraphs: &[Paragraph], k: usize, rows: (f32, f32)) -> Vec<Paragraph> {
    let r = &paragraphs[k];
    let (n, h) = (r.lines as usize, lazy.ascii.height);
    let pick = |y: f32| ((f64::from(y) - f64::from(r.y)) / f64::from(h)).floor().clamp(0.0, n as f64) as usize;
    let (top, bottom) = (pick(rows.0), (pick(rows.1) + 1).min(n));
    let room = SPLIT_LINES.saturating_sub(bottom.saturating_sub(top)).div_ceil(2);
    let a = top.saturating_sub(room).min(n.saturating_sub(SPLIT_LINES));
    let b = (bottom + room).max(a + SPLIT_LINES).min(n);
    let mut out = Vec::with_capacity(b - a + 2);
    let mut flow = k.checked_sub(1).map_or(lazy.start_flow, |i| paragraphs[i].flow());
    let mut y = f64::from(r.y);
    // The run gathered before `a` or after `b`: its first byte, its lines and its widest line's width.
    let mut run: Option<(usize, u32, f32)> = None;
    let (r_start, r_end) = (r.start_byte(), r.end_byte());
    let mut at = r_start;
    for (j, raw) in lazy.content[r_start..r_end].split('\n').enumerate() {
        let raw_len = raw.len();
        let words = if at + raw_len < r_end { raw.strip_suffix('\r').unwrap_or(raw) } else { raw };
        let (s, e) = (at, at + words.len());
        at += raw_len + 1;
        // Printable ASCII, as every line of a run is: its letters are its strong characters.
        flow = lazy.forced.or_else(|| words.bytes().any(|c| c.is_ascii_alphabetic()).then_some(Flow::Ltr)).unwrap_or(flow);
        if j < a || j >= b {
            let floor = run.map_or(0.0, |g| g.2);
            let w = lazy.ascii.one_line(words, max_width, floor, true).map_or(floor, |(_, w)| w);
            let (start, lines, widest) = run.map_or((s, 1, w), |(start, lines, widest)| (start, lines + 1, widest.max(w)));
            run = Some((start, lines, widest));
            if j + 1 == a || j + 1 == n {
                run = None;
                let key = keying::run_key(&lazy.content, start, e, lazy.style_key, flow, lines, &lazy.spans, lazy.disjoint_spans);
                let height = (f64::from(lines) * f64::from(h)) as f32;
                out.push(Paragraph { start: Paragraph::sat_u32(start), end: Paragraph::sat_u32(e), y: y.round() as f32, y_frac: 0.0, height, widths: [widest, widest], key, extra: None, layout: r.layout.clone(), lines, line_offset: 0, flags: Paragraph::pack_flags(flow, false, true) });
                y += f64::from(height);
            }
            continue;
        }
        let mut hs = hash::KeyHasher::default();
        (words, lazy.style_key, flow == Flow::Rtl, Block::Paragraph).hash(&mut hs);
        keying::hash_layout_spans(&lazy.spans, s, e, &[], lazy.disjoint_spans, &mut hs);
        let (height, w) = lazy.ascii.one_line(words, max_width, 0.0, true).unwrap_or((h, 0.0));
        out.push(Paragraph { start: Paragraph::sat_u32(s), end: Paragraph::sat_u32(e), y: y.round() as f32, y_frac: 0.0, height, widths: [w, w], key: hs.finish(), extra: None, layout: r.layout.clone(), lines: 1, line_offset: 0, flags: Paragraph::pack_flags(flow, false, false) });
        y += f64::from(height);
    }
    out
}
