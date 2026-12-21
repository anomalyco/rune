//! Incremental, themeable, selectable ANSI SGR log model and views ([`AnsiLog`], [`AnsiPalette`],
//! [`AnsiLogView`], and virtualized [`LogView`]).
//!
//! Designed for read-only streaming process output, build logs, test runners, and agent
//! transcripts rather than interactive PTY emulation:
//!
//! - **Incremental `O(new_bytes)` parsing:** [`AnsiLog::push`] and [`AnsiLog::push_bytes`] parse
//!   only newly appended bytes, preserve active SGR style across chunk and line boundaries, and
//!   buffer incomplete trailing escape (and UTF-8) sequences safely up to a bounded byte cap
//!   ([`DEFAULT_MAX_ESCAPE_BYTES`]).
//! - **Broad SGR & control support:** standard 8/16 theme-mapped colours, 256-colour xterm cube
//!   and greyscale ramp, 24-bit RGB truecolor (both `;` and ISO-8613-6 `:` forms), bold, dim,
//!   italic, single/double underline (with optional `SGR 58` underline colour), overline
//!   (`SGR 53`), strikethrough (`SGR 9`), inverse (`SGR 7`), hidden (`SGR 8`), and reset;
//!   `\r\n` / `\n` line breaks, optional `\r` in-place line overwrite for progress bars (plus
//!   `CSI K` / `CSI 2K`), and safe stripping of non-SGR CSI/OSC sequences (including OSC 8
//!   hyperlinks) and DCS/SOS/PM/APC strings.
//! - **Bounded memory:** [`AnsiLog::with_max_lines`] maintains a ring buffer while preserving
//!   each surviving line's monotonic 1-based line number and stable virtual-row key.
//! - **Selectable views with clean plain-text copy:** [`AnsiLogView`] borrows `&AnsiLog` and
//!   renders via `rune::rich(...).by_line()` (preserving deferred shaping on plain lines);
//!   [`LogView`] virtualizes arbitrarily long logs via [`rune::El::virtual_rows`] with optional
//!   [`stick_bottom`](LogView::stick_bottom) follow-tail, per-row `memo`, optional line numbers,
//!   and multi-line plain-text selection and copy with ANSI escapes already stripped.
//!
//! ```
//! # use rune_kit_core::{AnsiLog, AnsiLogView, Kit};
//! let mut log = AnsiLog::new();
//! log.push("\x1b[32mPASS\x1b[0m all tests\n");
//! log.finish();
//! assert_eq!(log.plain_text(), "PASS all tests\n");
//! let k = Kit::neutral(true);
//! drop(AnsiLogView::new(&log).build(&k));
//! ```

#[cfg(test)]
mod copy_tests;
mod filter;
mod palette;
mod parser;
mod row;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod virtual_view_tests;
mod view;
mod virtual_view;

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::ops::Range;

use rune::{Span, VirtualDocumentCopyRange};

use self::palette::{DEFAULT_BOLD_WEIGHT, clamp_bold_weight};
use self::parser::StreamParser;
use crate::search::{Fold, FoldScratch, FoldSearcher};

pub use self::filter::{AnsiLink, FilePathSpan, LogLevel, detect_file_paths, detect_log_level, detect_timestamp};
pub use self::palette::{AnsiColor, AnsiPalette, AnsiResolved, AnsiStyle, AnsiUnderline};
pub use self::parser::DEFAULT_MAX_ESCAPE_BYTES;
pub use self::view::AnsiLogView;
pub use self::virtual_view::LogView;

/// A styled UTF-8 byte range within one [`AnsiLine`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AnsiRun {
    pub start: usize,
    pub end: usize,
    pub style: AnsiStyle,
}

/// One search match inside an [`AnsiLog`]: retained 0-based `line` index and UTF-8 byte `range`
/// within that line's decoded [`AnsiLine::text`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AnsiMatch {
    pub line: usize,
    pub range: Range<usize>,
}

/// One decoded line stored inside an [`AnsiLog`].
///
/// Plain (unstyled) lines hold an empty `runs` vector with zero heap allocation for span storage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnsiLine {
    seq: u64,
    revision: u64,
    text: String,
    runs: Vec<AnsiRun>,
    links: Vec<AnsiLink>,
}

impl AnsiLine {
    fn new(seq: u64) -> Self {
        Self { seq, revision: 0, text: String::new(), runs: Vec::new(), links: Vec::new() }
    }

    /// Monotonic 0-based sequence ID assigned when this line was created (stable across
    /// ring-buffer evictions).
    #[inline]
    pub const fn seq(&self) -> u64 {
        self.seq
    }

    /// 1-based stream line number (`seq() + 1`), preserved even after earlier lines are evicted.
    #[inline]
    pub const fn line_number(&self) -> u64 {
        self.seq.saturating_add(1)
    }

    /// Per-line mutation revision (bumped on text append or `\r` / `CSI K` overwrite), suitable as
    /// part of a [`rune::memo`] version key.
    #[inline]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// Decoded UTF-8 plain text of this line (no trailing `\n` or ANSI escape codes).
    #[inline]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Non-overlapping, coalesced non-default styled runs within [`Self::text`].
    #[inline]
    pub fn runs(&self) -> &[AnsiRun] {
        &self.runs
    }

    /// Non-overlapping, coalesced OSC 8 hyperlinks within [`Self::text`].
    #[inline]
    pub fn links(&self) -> &[AnsiLink] {
        &self.links
    }

    /// First detected [`LogLevel`] in [`Self::text`], if any.
    #[inline]
    pub fn level(&self) -> Option<LogLevel> {
        detect_log_level(&self.text)
    }

    /// Leading (optionally bracketed) timestamp byte range in [`Self::text`], if any.
    #[inline]
    pub fn timestamp(&self) -> Option<Range<usize>> {
        detect_timestamp(&self.text)
    }

    /// Returns `true` if [`Self::text`] has zero bytes.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Returns `true` if this line carries no ANSI style runs (enabling plain-text fast paths).
    #[inline]
    pub fn is_plain(&self) -> bool {
        self.runs.is_empty() && self.links.is_empty()
    }

    /// Resolves this line's runs into Rune [`Span`]s and text decorations using `palette`.
    pub fn resolve(&self, palette: &AnsiPalette) -> AnsiResolved {
        self.resolve_with_bold(palette, DEFAULT_BOLD_WEIGHT)
    }

    /// Resolves only this line's [`Span`]s using `palette`.
    pub fn resolve_spans(&self, palette: &AnsiPalette) -> Vec<Span> {
        self.resolve(palette).spans
    }

    /// Resolves this line's runs using `palette` and an explicit bold font weight (`100.0..=900.0`).
    pub fn resolve_with_bold(&self, palette: &AnsiPalette, bold_weight: f32) -> AnsiResolved {
        self.resolve_with_options(palette, bold_weight, None)
    }

    /// Resolves this line's runs using `palette`, an explicit bold font weight (`100.0..=900.0`),
    /// and an optional cap `span_budget` on total emitted style and decoration entries
    /// ([`AnsiResolved::entry_count`]).
    pub fn resolve_with_options(
        &self,
        palette: &AnsiPalette,
        bold_weight: f32,
        span_budget: Option<usize>,
    ) -> AnsiResolved {
        let mut out = AnsiResolved::default();
        let mut remaining = span_budget;
        if remaining == Some(0) || self.runs.is_empty() {
            return out;
        }
        let bold_weight = clamp_bold_weight(bold_weight);
        let reserve = remaining.map_or(self.runs.len(), |cap| self.runs.len().min(cap));
        out.spans.reserve(reserve);
        for run in &self.runs {
            if remaining == Some(0) {
                break;
            }
            palette.push_run_bounded(run, 0, bold_weight, &mut remaining, &mut out);
        }
        out
    }

    fn append(&mut self, slice: &str, style: AnsiStyle, link: Option<&str>) {
        let start = self.text.len();
        self.text.push_str(slice);
        let end = self.text.len();
        if !style.is_default() && start < end {
            if let Some(last) = self.runs.last_mut()
                && last.end == start
                && last.style == style
            {
                last.end = end;
            } else {
                self.runs.push(AnsiRun { start, end, style });
            }
        }
        if let Some(uri) = link
            && start < end
        {
            if let Some(last) = self.links.last_mut()
                && last.end == start
                && last.uri == uri
            {
                last.end = end;
            } else {
                self.links.push(AnsiLink { start, end, uri: uri.to_owned() });
            }
        }
        self.revision = self.revision.wrapping_add(1);
    }

    fn clear_contents(&mut self) {
        if !self.text.is_empty() || !self.runs.is_empty() || !self.links.is_empty() {
            self.text.clear();
            self.runs.clear();
            self.links.clear();
            self.revision = self.revision.wrapping_add(1);
        }
    }
}

/// Internal ring buffer backing [`AnsiLog`].
#[derive(Clone, Debug, Default)]
pub(super) struct LogBuffer {
    lines: VecDeque<AnsiLine>,
    max_lines: Option<usize>,
    next_seq: u64,
    evicted: u64,
    line_open: bool,
    trailing_newline: bool,
    stream_id: virtual_view::StreamId,
    structure_version: u64,
    content_revision: u64,
}

impl LogBuffer {
    fn bump_content(&mut self) {
        self.content_revision = self.content_revision.wrapping_add(1);
    }

    fn bump_structure(&mut self) {
        self.structure_version = self.structure_version.wrapping_add(1);
    }

    fn push_new_line(&mut self) -> Option<&mut AnsiLine> {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        if let Some(cap) = self.max_lines {
            if cap == 0 {
                self.evicted = self.evicted.saturating_add(1);
                if !self.lines.is_empty() {
                    self.lines.clear();
                    self.bump_structure();
                }
                return None;
            }
            if self.lines.len() >= cap {
                let drop_count = self.lines.len() - cap + 1;
                self.lines.drain(..drop_count);
                self.evicted = self.evicted.saturating_add(drop_count as u64);
                self.bump_structure();
            }
        }
        self.lines.push_back(AnsiLine::new(seq));
        self.lines.back_mut()
    }

    pub(super) fn append_text(&mut self, slice: &str, style: AnsiStyle, link: Option<&str>) {
        self.trailing_newline = false;
        if !self.line_open {
            self.line_open = true;
            if let Some(line) = self.push_new_line() {
                line.append(slice, style, link);
            }
        } else if let Some(line) = self.lines.back_mut() {
            line.append(slice, style, link);
        }
        self.bump_content();
    }

    pub(super) fn newline(&mut self) {
        if self.line_open {
            self.line_open = false;
        } else {
            self.push_new_line();
        }
        self.trailing_newline = true;
        self.bump_content();
    }

    pub(super) fn clear_open_line(&mut self) {
        if self.line_open
            && let Some(line) = self.lines.back_mut()
        {
            line.clear_contents();
            self.bump_content();
        }
    }

    fn set_max_lines(&mut self, max_lines: Option<usize>) {
        self.max_lines = max_lines;
        if let Some(cap) = max_lines
            && self.lines.len() > cap
        {
            let drop_count = self.lines.len() - cap;
            self.lines.drain(..drop_count);
            self.evicted = self.evicted.saturating_add(drop_count as u64);
            self.bump_structure();
            self.bump_content();
        }
    }

    fn clear(&mut self) {
        if !self.lines.is_empty() || self.line_open || self.trailing_newline || self.evicted > 0 || self.next_seq > 0 {
            self.lines.clear();
            self.next_seq = 0;
            self.evicted = 0;
            self.line_open = false;
            self.trailing_newline = false;
            self.stream_id = virtual_view::StreamId::default();
            self.bump_structure();
            self.bump_content();
        }
    }
}

/// Incremental, bounded-memory ANSI SGR log accumulator.
///
/// Feed chunks via [`Self::push`] (UTF-8 `&str`) or [`Self::push_bytes`] (arbitrary byte slices),
/// and call [`Self::finish`] once the stream closes to flush any trailing incomplete escape or
/// UTF-8 sequence. For complete logs, use [`Self::parse`] or `AnsiLog::from(text)`.
#[derive(Clone, Debug, Default)]
pub struct AnsiLog {
    buf: LogBuffer,
    parser: StreamParser,
}

impl AnsiLog {
    /// Creates an empty, unbounded ANSI log accumulator with `\r` overwrite enabled.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an empty ANSI log accumulator capped to retaining at most `max_lines` most-recent
    /// lines (ring buffer). Older lines are evicted from the front as new lines arrive.
    pub fn with_max_lines(max_lines: usize) -> Self {
        let mut log = Self::new();
        log.buf.max_lines = Some(max_lines);
        log
    }

    /// Parses a complete UTF-8 ANSI string in one shot (`push` + `finish`).
    pub fn parse(input: &str) -> Self {
        let mut log = Self::new();
        log.push(input);
        log.finish();
        log
    }

    /// Parses a complete raw byte stream in one shot (`push_bytes` + `finish`).
    pub fn parse_bytes(input: &[u8]) -> Self {
        let mut log = Self::new();
        log.push_bytes(input);
        log.finish();
        log
    }

    /// Controls whether bare `\r` (not followed by `\n`) and `CSI K` / `CSI 2K` overwrite the
    /// current line in place for progress-bar output (`true` by default).
    pub fn overwrite_cr(mut self, on: bool) -> Self {
        self.parser.overwrite_cr = on;
        self
    }

    /// Updates [`Self::overwrite_cr`] in place for subsequent appended chunks.
    pub fn set_overwrite_cr(&mut self, on: bool) {
        self.parser.overwrite_cr = on;
    }

    /// Sets the maximum number of bytes buffered for a single incomplete escape sequence before
    /// flushing safely as literal text (defaults to [`DEFAULT_MAX_ESCAPE_BYTES`], minimum `2`).
    pub fn max_escape_bytes(mut self, cap: usize) -> Self {
        self.parser.set_max_escape_bytes(cap);
        self
    }

    /// Updates the maximum retained line cap (`None` for unbounded), immediately evicting the
    /// oldest excess lines if the log currently holds more than the new cap.
    pub fn set_max_lines(&mut self, max_lines: Option<usize>) {
        self.buf.set_max_lines(max_lines);
    }

    /// Returns the configured maximum retained line count, or `None` when unbounded.
    #[inline]
    pub const fn max_lines(&self) -> Option<usize> {
        self.buf.max_lines
    }

    /// Appends a UTF-8 chunk incrementally in `O(chunk.len())` time without re-parsing prior text,
    /// flushing any incomplete trailing UTF-8 sequence left by [`Self::push_bytes`] as U+FFFD first
    /// when `chunk` is non-empty.
    pub fn push(&mut self, chunk: &str) {
        if !chunk.is_empty() {
            self.parser.flush_incomplete_utf8(&mut self.buf);
            self.parser.push(chunk, &mut self.buf);
        }
    }

    /// Appends raw bytes incrementally, reassembling split multi-byte UTF-8 sequences across chunk
    /// boundaries and replacing invalid byte sequences with U+FFFD.
    pub fn push_bytes(&mut self, bytes: &[u8]) {
        if !bytes.is_empty() {
            self.parser.push_bytes(bytes, &mut self.buf);
        }
    }

    /// Finalizes the stream by flushing any incomplete trailing UTF-8 sequence (as U+FFFD) or
    /// unterminated escape sequence (as literal printable text without raw `ESC`).
    pub fn finish(&mut self) {
        self.parser.finish(&mut self.buf);
    }

    /// Clears all lines, evictions, buffered partial escapes, and active SGR state.
    pub fn clear(&mut self) {
        self.buf.clear();
        self.parser.reset();
    }

    /// Resets the active SGR style to default without clearing parsed lines.
    pub fn reset_style(&mut self) {
        self.parser.reset_style();
    }

    /// Returns the currently active SGR style carried across future appends.
    #[inline]
    pub const fn active_style(&self) -> AnsiStyle {
        self.parser.active_style
    }

    /// Returns `true` if a partial escape or UTF-8 sequence is buffered waiting for more input.
    #[inline]
    pub fn has_pending_escape(&self) -> bool {
        self.parser.has_pending()
    }

    /// Returns the number of bytes currently held in the incomplete escape / UTF-8 buffers.
    #[inline]
    pub fn pending_escape_bytes(&self) -> usize {
        self.parser.pending_bytes()
    }

    /// Number of currently retained lines.
    #[inline]
    pub fn line_count(&self) -> usize {
        self.buf.lines.len()
    }

    /// Returns `true` when zero lines are currently retained.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.buf.lines.is_empty()
    }

    /// Total number of lines evicted from the front due to [`Self::max_lines`].
    #[inline]
    pub const fn evicted_lines(&self) -> u64 {
        self.buf.evicted
    }

    /// Total number of logical lines created since initialization or the last [`Self::clear`].
    #[inline]
    pub const fn total_lines(&self) -> u64 {
        self.buf.next_seq
    }

    /// Returns `true` when the last processed line ended with `\n` (or `\r\n`).
    #[inline]
    pub const fn has_trailing_newline(&self) -> bool {
        self.buf.trailing_newline
    }

    /// Monotonic version bumped only when existing row keys shift or disappear (ring-buffer
    /// eviction or [`Self::clear`]). Passed to [`rune::El::virtual_rows_version`] so pure appends
    /// stay on Rune's `O(new_rows)` append-only fast path.
    #[inline]
    pub const fn structure_version(&self) -> u64 {
        self.buf.structure_version
    }

    #[inline]
    pub(super) const fn stream_id(&self) -> u64 {
        self.buf.stream_id.get()
    }

    /// Monotonic revision bumped on every visible content change.
    #[inline]
    pub const fn revision(&self) -> u64 {
        self.buf.content_revision
    }

    /// Returns the retained line at 0-based index `index`, if present.
    #[inline]
    pub fn line(&self, index: usize) -> Option<&AnsiLine> {
        self.buf.lines.get(index)
    }

    /// Iterates over all retained lines in order.
    #[inline]
    pub fn lines(&self) -> std::collections::vec_deque::Iter<'_, AnsiLine> {
        self.buf.lines.iter()
    }

    /// Returns the stable virtual-row key used by [`LogView`] for retained line `index`
    /// (for example, to pass to [`rune::Tx::scroll_into_view`]).
    pub fn row_key(&self, index: usize) -> Option<String> {
        self.buf.lines.get(index).map(|line| format_row_key(line.seq))
    }

    /// Returns all retained lines joined by `\n` (with a trailing `\n` when
    /// [`Self::has_trailing_newline`] is `true`), stripped of all ANSI escape sequences.
    pub fn plain_text(&self) -> String {
        let cap = self.estimated_plain_bytes();
        let mut out = String::with_capacity(cap);
        for (i, line) in self.buf.lines.iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            out.push_str(&line.text);
        }
        if self.buf.trailing_newline && !self.buf.lines.is_empty() {
            out.push('\n');
        }
        out
    }

    /// Flattens all retained lines into a single decoded `String` plus offset-adjusted [`Span`]s
    /// and decoration ranges resolved against `palette`.
    pub fn resolve(&self, palette: &AnsiPalette) -> (String, AnsiResolved) {
        self.resolve_with_bold(palette, DEFAULT_BOLD_WEIGHT)
    }

    /// Like [`Self::resolve`], using an explicit bold font weight (`100.0..=900.0`).
    pub fn resolve_with_bold(&self, palette: &AnsiPalette, bold_weight: f32) -> (String, AnsiResolved) {
        self.resolve_with_options(palette, bold_weight, None)
    }

    /// Like [`Self::resolve`], using an explicit bold font weight (`100.0..=900.0`) and an optional
    /// cap `span_budget` on total emitted style and decoration entries
    /// ([`AnsiResolved::entry_count`]).
    ///
    /// Always preserves 100% of decoded plain text even when `span_budget` is exhausted; runs past
    /// the budget fall back to default foreground styling.
    pub fn resolve_with_options(
        &self,
        palette: &AnsiPalette,
        bold_weight: f32,
        span_budget: Option<usize>,
    ) -> (String, AnsiResolved) {
        let bold_weight = clamp_bold_weight(bold_weight);
        let mut text = String::with_capacity(self.estimated_plain_bytes());
        let mut resolved = AnsiResolved::default();
        let mut remaining = span_budget;
        for (i, line) in self.buf.lines.iter().enumerate() {
            if i > 0 {
                text.push('\n');
            }
            let offset = text.len();
            text.push_str(&line.text);
            if remaining != Some(0) {
                for run in &line.runs {
                    if remaining == Some(0) {
                        break;
                    }
                    palette.push_run_bounded(run, offset, bold_weight, &mut remaining, &mut resolved);
                }
            }
        }
        if self.buf.trailing_newline && !self.buf.lines.is_empty() {
            text.push('\n');
        }
        (text, resolved)
    }

    /// Extracts clean decoded plain text spanning `(start_line, start_byte)..(end_line, end_byte)`
    /// (clamped to valid UTF-8 char boundaries), joining crossed lines with `\n`.
    pub fn slice_lines(
        &self,
        start_line: usize,
        start_byte: usize,
        end_line: usize,
        end_byte: usize,
    ) -> Option<String> {
        if start_line > end_line || end_line >= self.buf.lines.len() {
            return None;
        }
        if start_line == end_line {
            let line = self.buf.lines.get(start_line)?;
            let s = line.text.floor_char_boundary(start_byte.min(line.text.len()));
            let e = line.text.floor_char_boundary(end_byte.min(line.text.len()));
            if s > e {
                return None;
            }
            return Some(line.text[s..e].to_owned());
        }
        let first = self.buf.lines.get(start_line)?;
        let last = self.buf.lines.get(end_line)?;
        let s = first.text.floor_char_boundary(start_byte.min(first.text.len()));
        let e = last.text.floor_char_boundary(end_byte.min(last.text.len()));

        let mut cap = first.text.len() - s + e + (end_line - start_line);
        for row in (start_line + 1)..end_line {
            if let Some(mid) = self.buf.lines.get(row) {
                cap += mid.text.len();
            }
        }
        let mut out = String::with_capacity(cap);
        out.push_str(&first.text[s..]);
        for row in (start_line + 1)..end_line {
            out.push('\n');
            if let Some(mid) = self.buf.lines.get(row) {
                out.push_str(&mid.text);
            }
        }
        out.push('\n');
        out.push_str(&last.text[..e]);
        Some(out)
    }

    /// Extracts clean decoded plain text for a [`VirtualDocumentCopyRange`], suitable for wiring
    /// directly into [`rune::El::virtual_document_copy`] on large virtualized logs.
    pub fn copy_virtual_range(&self, range: &VirtualDocumentCopyRange) -> Option<String> {
        let s = range.start();
        let e = range.end();
        self.slice_lines(s.row_index(), s.byte_offset(), e.row_index(), e.byte_offset())
    }

    /// Finds all non-overlapping occurrences of `query` across retained decoded lines.
    ///
    /// When `case_sensitive` is `false`, uses [`crate::search::Fold`] for Unicode case, width, and
    /// accent folding.
    pub fn find_matches(&self, query: &str, case_sensitive: bool) -> Vec<AnsiMatch> {
        if query.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        if case_sensitive {
            for (line_idx, line) in self.buf.lines.iter().enumerate() {
                if line.text.is_empty() {
                    continue;
                }
                for (at, m) in line.text.match_indices(query) {
                    out.push(AnsiMatch { line: line_idx, range: at..at + m.len() });
                }
            }
            return out;
        }
        let ascii_needle = query.is_ascii().then_some(query.as_bytes());
        let mut folded = None;
        for (line_idx, line) in self.buf.lines.iter().enumerate() {
            if line.text.is_empty() {
                continue;
            }
            if let Some(needle) = ascii_needle
                && line.text.is_ascii()
            {
                let hay = line.text.as_bytes();
                if let Some(end) = hay.len().checked_sub(needle.len()) {
                    let mut i = 0;
                    while i <= end {
                        if hay[i..i + needle.len()].eq_ignore_ascii_case(needle) {
                            out.push(AnsiMatch { line: line_idx, range: i..i + needle.len() });
                            i += needle.len();
                        } else {
                            i += 1;
                        }
                    }
                }
                continue;
            }
            let (searcher, scratch) =
                folded.get_or_insert_with(|| (FoldSearcher::new(Fold::default(), query), FoldScratch::new()));
            searcher.for_each_match(&line.text, scratch, |range| out.push(AnsiMatch { line: line_idx, range }));
        }
        out
    }

    fn estimated_plain_bytes(&self) -> usize {
        let text_bytes: usize = self.buf.lines.iter().map(|l| l.text.len()).sum();
        text_bytes.saturating_add(self.buf.lines.len())
    }
}

impl From<&str> for AnsiLog {
    fn from(value: &str) -> Self {
        Self::parse(value)
    }
}

impl From<String> for AnsiLog {
    fn from(value: String) -> Self {
        Self::parse(&value)
    }
}

impl AnsiLog {
    /// Returns retained 0-based line indices matching `min_level` (if `Some`) and `substring`
    /// (if `Some` and non-empty).
    pub fn matching_lines(
        &self,
        min_level: Option<LogLevel>,
        substring: Option<&str>,
        case_sensitive: bool,
    ) -> Vec<usize> {
        let query = substring.filter(|s| !s.is_empty());
        let ascii_needle = query.filter(|q| !case_sensitive && q.is_ascii()).map(str::as_bytes);
        let mut folded = None;
        let mut out = Vec::new();
        for (idx, line) in self.buf.lines.iter().enumerate() {
            if let Some(min) = min_level
                && line.level().is_none_or(|lvl| lvl < min)
            {
                continue;
            }
            if let Some(q) = query {
                let matched = if line.text.is_empty() {
                    false
                } else if case_sensitive {
                    line.text.contains(q)
                } else if let Some(needle) = ascii_needle
                    && line.text.is_ascii()
                {
                    line.text.as_bytes().windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle))
                } else {
                    let (searcher, scratch) =
                        folded.get_or_insert_with(|| (FoldSearcher::new(Fold::default(), q), FoldScratch::new()));
                    searcher.contains(&line.text, scratch)
                };
                if !matched {
                    continue;
                }
            }
            out.push(idx);
        }
        out
    }
}

pub(super) fn format_row_key(seq: u64) -> String {
    let mut out = String::with_capacity(22);
    out.push_str("l-");
    write!(out, "{seq}").ok();
    out
}

pub(super) fn find_in_line(text: &str, query: &str, case_sensitive: bool, fold: Fold) -> Vec<Range<usize>> {
    if text.is_empty() || query.is_empty() {
        return Vec::new();
    }
    if case_sensitive {
        text.match_indices(query).map(|(at, m)| at..at + m.len()).collect()
    } else {
        fold.find(text, query)
    }
}