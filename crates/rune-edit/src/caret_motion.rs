//! Where the arrows move a field's caret. Left and Right go by the text's logical order while it
//! runs only left to right, and across the line as it's drawn once it holds right-to-left runs,
//! as a browser's caret moves through mixed Arabic or Hebrew and Latin; a word back and forward
//! go by the text's order; Up and Down keep the column they started in.

use rune_core::Affinity;
use rune_text_types::{BoundingBox, EditFlow, EditFlowRef, EditParagraph, EditPiece, Flow};


use super::{TextEdit, next_char, prev_char};

/// Where Up and Down aim: free, or the x (device px in the field's layout) a run of them keeps,
/// so a caret passing through a shorter line (or one of the other direction) comes back to its
/// column, as a browser's does. Any other key, an edit or a press lets it go.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum Column {
    #[default]
    Free,
    Kept(f32),
}

impl Column {
    pub(crate) fn goal(self) -> Option<f32> {
        match self {
            Column::Free => None,
            Column::Kept(x) => Some(x),
        }
    }
}

#[cfg(test)]
thread_local! {
    static LINE_RUNS_STATS: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
}
#[cfg(test)]
fn record_line_runs_call() {
    LINE_RUNS_STATS.with(|c| {
        let (calls, bytes) = c.get();
        c.set((calls + 1, bytes));
    });
}
#[cfg(not(test))]
#[inline]
fn record_line_runs_call() {}
#[cfg(test)]
fn record_segmented_bytes(n: usize) {
    LINE_RUNS_STATS.with(|c| {
        let (calls, bytes) = c.get();
        c.set((calls, bytes + n));
    });
}
#[cfg(not(test))]
#[inline]
fn record_segmented_bytes(_: usize) {}
#[cfg(test)]
pub(crate) fn take_line_runs_stats() -> (usize, usize) {
    LINE_RUNS_STATS.with(|c| c.replace((0, 0)))
}

/// A word back and forward in the text's order, as Chromium steps on each platform: words by
/// Unicode's word boundaries with the platform's dictionaries (`日本語` is one word) and
/// Chromium's tailoring (`rune_text_types::segmenter::word_ends`: `foo.bar` is `foo`, `.`, `bar`), a run
/// of punctuation is a stop of its own (`src/util/format.ts` stops at `src`, `/`, `util`, `/`,
/// `format`, `.` and `ts`), and spaces are stepped over. A word back goes to the start of the
/// word or punctuation before the caret. A word forward goes to its end on macOS; elsewhere past
/// the spaces after it too, to the next word's start on the same line, as Ctrl+Right does. A pill
/// is one word.
fn line_start_in(s: &str, j: usize) -> usize {
    s[..j].rfind('\n').map_or(0, |k| k + 1)
}

/// Cached word-run segmentation for a safe window inside the active `\n`-bounded line so
/// multi-step word motion reuses nearby runs without segmenting an entire long paragraph.
struct CachedLine {
    line_start: usize,
    line_end: usize,
    start: usize,
    end: usize,
    runs: Vec<(usize, usize, Run)>,
}

fn ensure_cached_line<'a>(
    s: &str,
    j: usize,
    backward: bool,
    half: usize,
    cache: &'a mut Option<CachedLine>,
) -> &'a CachedLine {
    let reuse = cache.as_ref().is_some_and(|c| {
        c.start <= j
            && j <= c.end
            && if backward {
                c.start < j || c.start == c.line_start
            } else {
                j < c.end || c.end == c.line_end
            }
    });
    if !reuse {
        let (line_start, line_end) = match cache.as_ref() {
            Some(c) if c.line_start <= j && j <= c.line_end => (c.line_start, c.line_end),
            _ => (line_start_in(s, j), super::input::str_line_edge(s, j, true)),
        };
        let (rel_start, rel_end) =
            rune_text_types::segmenter::word_window(&s[line_start..line_end], j - line_start, half);
        let start = line_start + rel_start;
        let end = line_start + rel_end;
        *cache = Some(CachedLine { line_start, line_end, start, end, runs: runs(&s[start..end]) });
    }
    cache.as_ref().expect("cached line populated")
}

/// The run ending at byte `j` in `s` (a line break is a run of its own): its start, and what it is.
fn run_before_in(s: &str, j: usize, half: usize, cache: &mut Option<CachedLine>) -> Option<(usize, Run)> {
    if j == 0 {
        return None;
    }
    if s.as_bytes()[j - 1] == b'\n' {
        return Some((prev_char(s, j), Run::Break));
    }
    let c = ensure_cached_line(s, j, true, half, cache);
    let rel = j - c.start;
    let idx = c.runs.partition_point(|r| r.1 < rel);
    c.runs
        .get(idx)
        .filter(|r| r.0 < rel && rel <= r.1)
        .map(|r| (c.start + r.0, r.2))
}

/// The run starting at or holding byte `j` in `s`: its end, and what it is.
fn run_after_in(s: &str, j: usize, half: usize, cache: &mut Option<CachedLine>) -> Option<(usize, Run)> {
    let b = s.as_bytes();
    if j >= b.len() {
        return None;
    }
    if b[j] == b'\n' || (b[j] == b'\r' && b.get(j + 1) == Some(&b'\n')) {
        return Some((next_char(s, j), Run::Break));
    }
    let c = ensure_cached_line(s, j, false, half, cache);
    let rel = j - c.start;
    let idx = c.runs.partition_point(|r| r.1 <= rel);
    c.runs
        .get(idx)
        .filter(|r| r.0 <= rel && rel < r.1)
        .map(|r| (c.start + r.1, r.2))
}

#[inline]
fn clamp_pill(s: &str, (pa, pb): (usize, usize)) -> Option<(usize, usize)> {
    let len = s.len();
    let a = s.floor_char_boundary(pa.min(len));
    let b = s.floor_char_boundary(pb.min(len));
    (a < b).then_some((a, b))
}

/// One word back from byte `i` in `s`, treating each byte range in `pills` as an atomic word.
/// Shared by `TextEdit` and selectable-text caret browsing.
#[doc(hidden)]
pub fn prev_word_in(s: &str, i: usize, pills: &[(usize, usize)]) -> usize {
    prev_word_in_with_half(s, i, pills, rune_text_types::segmenter::WORD_WINDOW_HALF)
}

pub(super) fn prev_word_in_with_half(s: &str, i: usize, pills: &[(usize, usize)], half: usize) -> usize {
    let pill_before = |at: usize| {
        pills.iter().find_map(|&p| {
            let (a, b) = clamp_pill(s, p)?;
            (a < at && at <= b).then_some(a)
        })
    };
    let bytes = s.as_bytes();
    let snap_back = |at: usize| super::input::snap_mid_crlf(bytes, at);
    let mut cache: Option<CachedLine> = None;
    let mut j = snap_back(s.floor_char_boundary(i.min(s.len())));
    let out = loop {
        if let Some(start) = pill_before(j) {
            break start;
        }
        let Some((start, run)) = run_before_in(s, j, half, &mut cache) else { break 0 };
        match run {
            // Spaces back to the line's start stop there, as Chromium's caret does.
            Run::Space if start > 0 && bytes[start - 1] == b'\n' => break start,
            Run::Space | Run::Break => {
                // A pill is one word: stepping back over the spaces before it stops at its
                // end, and the step after that takes the pill whole.
                if pill_before(start).is_some() {
                    break start;
                }
                j = start;
            }
            Run::Word | Run::Punct => {
                // A word runs back to a pill's end at most.
                let pill_end = pills
                    .iter()
                    .filter_map(|&p| {
                        let (_, b) = clamp_pill(s, p)?;
                        (start < b && b < j).then_some(b)
                    })
                    .max();
                break pill_end.unwrap_or(start);
            }
        }
    };
    snap_back(out)
}

/// One word forward from byte `i` in `s`, treating each byte range in `pills` as an atomic word.
/// Shared by `TextEdit` and selectable-text caret browsing.
#[doc(hidden)]
pub fn next_word_in(s: &str, i: usize, pills: &[(usize, usize)]) -> usize {
    next_word_in_on(s, i, pills, super::KeyPlatform::current())
}

/// [`next_word_in`] evaluated under `platform`'s word-landing conventions.
#[doc(hidden)]
pub fn next_word_in_on(s: &str, i: usize, pills: &[(usize, usize)], platform: super::KeyPlatform) -> usize {
    next_word_in_on_with_half(s, i, pills, platform, rune_text_types::segmenter::WORD_WINDOW_HALF)
}

pub(super) fn next_word_in_on_with_half(
    s: &str,
    i: usize,
    pills: &[(usize, usize)],
    platform: super::KeyPlatform,
    half: usize,
) -> usize {
    let pill_after = |at: usize| {
        pills.iter().find_map(|&p| {
            let (a, b) = clamp_pill(s, p)?;
            (a <= at && at < b).then_some(b)
        })
    };
    let clip_to_pill_start = |from: usize, end: usize| {
        pills
            .iter()
            .filter_map(|&p| {
                let (a, _) = clamp_pill(s, p)?;
                (from < a && a < end).then_some(a)
            })
            .min()
            .unwrap_or(end)
    };
    let bytes = s.as_bytes();
    let snap_fwd = |at: usize| if super::input::snap_mid_crlf(bytes, at) < at { at + 1 } else { at };
    let len = s.len();
    let mut cache: Option<CachedLine> = None;
    let mut j = s.floor_char_boundary(i.min(len));
    let out = if !platform.mac() {
        match pill_after(j) {
            Some(end) => j = end,
            None => match run_after_in(s, j, half, &mut cache) {
                Some((end, Run::Word | Run::Punct)) => j = clip_to_pill_start(j, end),
                // From spaces (or a line's end), the next word's start (or the next line's).
                Some((end, Run::Space | Run::Break)) => return snap_fwd(end),
                None => return len,
            },
        }
        // Past the spaces after it when a word or pill follows on the line.
        if let Some((end, Run::Space)) = run_after_in(s, j, half, &mut cache)
            && (pill_after(end).is_some() || matches!(run_after_in(s, end, half, &mut cache), Some((_, Run::Word | Run::Punct))))
        {
            j = end;
        }
        j
    } else {
        loop {
            if let Some(end) = pill_after(j) {
                break end;
            }
            let Some((end, run)) = run_after_in(s, j, half, &mut cache) else { break len };
            match run {
                Run::Space | Run::Break => j = end,
                Run::Word | Run::Punct => break clip_to_pill_start(j, end),
            }
        }
    };
    snap_fwd(out)
}

impl TextEdit {
    fn pill_ranges(&self) -> Vec<(usize, usize)> {
        self.marks.iter().filter(|m| m.mark.is_pill()).map(|m| (m.start, m.end)).collect()
    }

    fn display_atomic_ranges(&self) -> Vec<(usize, usize)> {
        let mut ranges: Vec<(usize, usize)> = self
            .marks
            .iter()
            .filter(|m| m.mark.is_pill())
            .filter_map(|m| {
                let a = self.transform_model_to_display(m.start);
                let b = self.transform_model_to_display_end(m.end);
                (a < b).then_some((a, b))
            })
            .collect();
        ranges.extend(self.display_replacement_ranges());
        ranges
    }

    pub(super) fn prev_word(&self, i: usize) -> usize {
        if self.is_masked() {
            return 0;
        }
        if self.has_display_transforms() {
            let disp = self.display_plain();
            let atomic = self.display_atomic_ranges();
            let d = prev_word_in(&disp, self.transform_model_to_display(i), &atomic);
            return self.transform_display_to_model(d);
        }
        let pills = self.pill_ranges();
        prev_word_in(&self.text, i, &pills)
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(test))))]
    pub(super) fn next_word(&self, i: usize) -> usize {
        self.next_word_on(i, super::KeyPlatform::current())
    }

    pub(super) fn next_word_on(&self, i: usize, platform: super::KeyPlatform) -> usize {
        if self.is_masked() {
            return self.text.len();
        }
        if self.has_display_transforms() {
            let disp = self.display_plain();
            let atomic = self.display_atomic_ranges();
            let d = next_word_in_on(&disp, self.transform_model_to_display(i), &atomic, platform);
            return self.transform_display_to_model(d);
        }
        let pills = self.pill_ranges();
        next_word_in_on(&self.text, i, &pills, platform)
    }
}

/// What a stretch of a line is to a word move.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Run {
    /// Holds a letter, a digit or an underscore.
    Word,
    /// Punctuation or symbols, all of a run together (`()`, `--`, `🙂🙂`).
    Punct,
    Space,
    /// A line break.
    Break,
}

fn push_run(out: &mut Vec<(usize, usize, Run)>, start: usize, end: usize, run: Run) {
    if start >= end {
        return;
    }
    match out.last_mut() {
        Some(last) if last.2 == run && run != Run::Word => last.1 = end,
        _ => out.push((start, end, run)),
    }
}

fn push_segmented_chunk(chunk: &str, base: usize, out: &mut Vec<(usize, usize, Run)>) {
    if chunk.is_empty() {
        return;
    }
    record_segmented_bytes(chunk.len());
    let mut start = 0;
    for end in rune_text_types::segmenter::word_ends(chunk) {
        let seg = &chunk[start..end];
        let run = if seg.chars().all(char::is_whitespace) {
            Run::Space
        } else if seg.chars().any(|c| c.is_alphanumeric() || c == '_') {
            Run::Word
        } else {
            Run::Punct
        };
        push_run(out, base + start, base + end, run);
        start = end;
    }
}

/// The runs of `line` (no line break in it), in order: (start, end, what).
fn runs(line: &str) -> Vec<(usize, usize, Run)> {
    record_line_runs_call();
    let mut out: Vec<(usize, usize, Run)> = Vec::new();
    let bytes = line.as_bytes();
    if bytes.len() < 64 {
        push_segmented_chunk(line, 0, &mut out);
        return out;
    }
    // Coalesce long runs of plain ASCII spaces (`0x20`) directly so 100k-space lines never walk
    // ICU4X's dictionary state machine byte-by-byte. Keep one leading space attached to any
    // preceding non-ASCII byte and skip the fast path when followed by non-ASCII (e.g. UAX #29
    // WB4 combining marks on a space such as `" \u{0301}"`).
    let mut chunk_start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b' ' {
            let sp_start = i;
            while i < bytes.len() && bytes[i] == b' ' {
                i += 1;
            }
            let sp_end = i;
            let right_safe = sp_end == bytes.len() || bytes[sp_end] < 0x80;
            let cut_start = if sp_start > chunk_start && bytes[sp_start - 1] >= 0x80 {
                sp_start + 1
            } else {
                sp_start
            };
            if right_safe && sp_end.saturating_sub(cut_start) >= 64 {
                push_segmented_chunk(&line[chunk_start..cut_start], chunk_start, &mut out);
                push_run(&mut out, cut_start, sp_end, Run::Space);
                chunk_start = sp_end;
            }
        } else {
            i += 1;
        }
    }
    push_segmented_chunk(&line[chunk_start..], chunk_start, &mut out);
    out
}
/// How the arrows move through a field's text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CaretMotion {
    /// By character or word in the text's order (only left-to-right runs, or a hidden secret).
    Logical,
    /// Across the line as drawn: the text holds right-to-left runs.
    Visual,
}

impl CaretMotion {
    pub(super) fn of(layout: &dyn EditParagraph, hidden: bool) -> CaretMotion {
        if hidden {
            return CaretMotion::Logical;
        }
        let bidi = layout.is_rtl() || layout.has_rtl_runs();
        if bidi { CaretMotion::Visual } else { CaretMotion::Logical }
    }
}

/// Single-paragraph adapter matching `TextFlow::Single` over an erased [`EditParagraph`].
pub(crate) struct SingleFlow<'a>(pub(crate) &'a dyn EditParagraph);

impl EditFlow for SingleFlow<'_> {
    #[inline]
    fn is_custom(&self) -> bool {
        false
    }

    #[inline]
    fn piece_at(&self, _at: usize) -> Option<EditPiece<'_>> {
        Some(EditPiece::whole(self.0, Flow::of_layout(self.0)))
    }

    #[inline]
    fn caret(&self, at: usize, side: Affinity, size: f32) -> BoundingBox {
        self.0.caret(at, side, size)
    }

    #[inline]
    fn line_edge(&self, at: usize, end: bool) -> usize {
        self.0.line_edge_with_affinity(at, Affinity::Downstream, end).0
    }

    #[inline]
    fn line_edge_with_affinity(&self, at: usize, side: Affinity, end: bool) -> (usize, Affinity) {
        self.0.line_edge_with_affinity(at, side, end)
    }

    #[inline]
    fn move_line(&self, at: usize, down: bool, goal: Option<f32>) -> Option<(usize, f32)> {
        self.0.move_line(at, down, goal)
    }
}

/// Which way, and how far, one arrow press moves.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arrow {
    Left,
    Right,
    WordLeft,
    WordRight,
}

/// Where an arrow press lands across the drawn line.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Landing {
    /// On this display byte, on this side of it.
    At(usize, Affinity),
    /// The caret is at the line's edge that way: it leaves the line the way its paragraph runs
    /// (left out of a right-to-left line goes on to the next line), or stays at the text's end.
    Edge,
}

/// One caret navigation command classified from a `KeyEvent`, shared between read-only
/// `TextEdit` and selectable-text caret browsing.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaretMove {
    Left,
    Right,
    WordLeft,
    WordRight,
    Up,
    Down,
    ParagraphUp,
    ParagraphDown,
    LineStart,
    LineEnd,
    DocStart,
    DocEnd,
    PageUp,
    PageDown,
}

/// Whether `Home`/`End` with modifiers `m` on `macos` targets the document ends (rather than
/// visual line edges). Shared by `TextEdit::home_end_target` and caret browsing.
#[doc(hidden)]
pub fn home_end_is_doc(m: super::Mods, macos: bool, line_home_end: bool) -> bool {
    m.ctrl || (macos && (m.cmd || m.logo || !line_home_end))
}

/// Classifies a logical key event into a caret-navigation movement and whether `Shift` extends
/// the selection, following the same platform modifier and macOS Cocoa control-key rules as
/// `TextEdit::key_in_read_only`.
#[doc(hidden)]
pub fn classify_caret_key(ev: &super::KeyEvent, macos: bool, line_home_end: bool) -> Option<(CaretMove, bool)> {
    let platform = if macos { super::KeyPlatform::Mac } else { super::KeyPlatform::Linux };
    classify_caret_key_on(ev, platform, line_home_end)
}

/// [`classify_caret_key`] evaluated under `platform`'s modifier and control-key conventions.
#[doc(hidden)]
pub fn classify_caret_key_on(ev: &super::KeyEvent, platform: super::KeyPlatform, line_home_end: bool) -> Option<(CaretMove, bool)> {
    use super::Key;
    if matches!(ev.key, Key::Modifier { .. } | Key::Media(_)) {
        return None;
    }
    let m = ev.mods;
    if let Some(c) = ev.control_binding_on(platform) {
        let mov = match c {
            'a' => CaretMove::LineStart,
            'e' => CaretMove::LineEnd,
            'b' => CaretMove::Left,
            'f' => CaretMove::Right,
            'p' => CaretMove::Up,
            'n' => CaretMove::Down,
            _ => return None,
        };
        return Some((mov, m.shift));
    }
    if ev.is_command_chord_on(platform) || ev.is_window_menu_chord_on(platform) {
        return None;
    }
    let macos = platform.mac();
    let word = m.alt || (m.ctrl && !macos);
    let line = if macos {
        super::keys::held(m, platform) & super::keys::PRIMARY != 0
    } else {
        m.cmd && !m.ctrl && !m.logo
    };
    let paragraph = if macos {
        m.alt && !m.ctrl && !m.cmd && !m.logo
    } else {
        m.ctrl && !m.alt && !m.logo
    };
    let mov = match &ev.key {
        Key::Left if line => CaretMove::LineStart,
        Key::Left if word => CaretMove::WordLeft,
        Key::Left => CaretMove::Left,
        Key::Right if line => CaretMove::LineEnd,
        Key::Right if word => CaretMove::WordRight,
        Key::Right => CaretMove::Right,
        Key::Up if line => CaretMove::DocStart,
        Key::Up if paragraph => CaretMove::ParagraphUp,
        Key::Up => CaretMove::Up,
        Key::Down if line => CaretMove::DocEnd,
        Key::Down if paragraph => CaretMove::ParagraphDown,
        Key::Down => CaretMove::Down,
        Key::Home => if home_end_is_doc(m, macos, line_home_end) { CaretMove::DocStart } else { CaretMove::LineStart },
        Key::End => if home_end_is_doc(m, macos, line_home_end) { CaretMove::DocEnd } else { CaretMove::LineEnd },
        Key::PageUp if !m.cmd && !m.ctrl && !m.alt && !m.logo => CaretMove::PageUp,
        Key::PageDown if !m.cmd && !m.ctrl && !m.alt && !m.logo => CaretMove::PageDown,
        _ => return None,
    };
    Some((mov, m.shift))
}

/// The end of a single-layout selection `a..b` (with `focus`) that plain Left (`!right`) or
/// Right collapses it to: the end drawn further that way when both sit on one line (so Left in an
/// Arabic line goes to its logical end), else the end the arrow steps toward in the focus's
/// paragraph direction. Shared by `TextEdit::collapse_to` and caret browsing.
#[doc(hidden)]
pub fn collapse_edge(layout: Option<EditFlowRef<'_>>, a: usize, b: usize, focus: usize, right: bool) -> usize {
    let Some(l) = layout else { return if right { b } else { a } };
    let (ca, cb) = (l.caret(a, Affinity::Downstream, 0.0), l.caret(b, Affinity::Upstream, 0.0));
    if (ca.y0 - cb.y0).abs() < 1.0 {
        return if (ca.x0 <= cb.x0) != right { a } else { b };
    }
    let is_ltr = if l.is_custom() {
        true
    } else {
        l.piece_at(focus).is_none_or(|p| p.flow == Flow::Ltr)
    };
    let forward = right == is_ltr;
    if forward { b } else { a }
}

/// Where `arrow` takes a caret at display byte `at` (on `side` of it) across `text` as drawn,
/// with the direction of the paragraph it's in; `None` where it moves in the text's order (a
/// paragraph of only left-to-right runs, or a `hidden` secret). A pill's isolate marks are
/// stops of their own that leave the caret on the same byte, so it steps on past them.
#[doc(hidden)]
pub fn visual_in(text: EditFlowRef<'_>, at: usize, side: Affinity, arrow: Arrow, hidden: bool) -> Option<(Landing, Flow)> {
    if text.is_custom() {
        return None;
    }
    let p = text.piece_at(at)?;
    if CaretMotion::of(p.layout, hidden) == CaretMotion::Logical {
        return None;
    }
    let (right, word) = match arrow {
        Arrow::Left => (false, false),
        Arrow::Right => (true, false),
        Arrow::WordLeft => (false, true),
        Arrow::WordRight => (true, true),
    };
    let (mut from, mut side) = (p.shaped(at), side);
    for _ in 0..4 {
        match p.layout.visual_step(from, side, right, word) {
            Some((j, s)) if p.content(j) == at && j != from => (from, side) = (j, s),
            Some((j, s)) => return Some((Landing::At(p.content(j), s), p.flow)),
            None => return Some((Landing::Edge, p.flow)),
        }
    }
    Some((Landing::Edge, p.flow))
}

/// Whether the cluster just `right` (else left) of the caret at display byte `at` (on `side`
/// of it) is a space the text runs on into that way: in a left-to-right run to the right, in a
/// right-to-left run to the left. A word forward goes on past it off macOS.
#[doc(hidden)]
pub fn space_ahead(text: EditFlowRef<'_>, at: usize, side: Affinity, right: bool) -> bool {
    if text.is_custom() {
        return false;
    }
    let Some(p) = text.piece_at(at) else { return false };
    p.layout.space_ahead(p.shaped(at), side, right)
}

#[cfg(test)]
#[path = "caret_motion_tests.rs"]
mod tests;
