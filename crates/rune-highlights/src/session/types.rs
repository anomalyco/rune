//! Public data types, status enums, budgets, positions, and errors for [`super::HighlightSession`].

use std::fmt;
use std::ops::Range;

use crate::{Lang, Token};

/// SHA-256 hex digest of the pinned `vendor/highlights.wasm` (`@pierre/highlights` 0.7.0).
/// Pair with language and revision via [`SessionStamp`] when tagging derived span caches.
pub const LEXER_DIGEST: &str = "522209e3b15305ec34483a671a7b6771f3597460aff473048b64dd7377f0c4d4";

/// Distinct digest tag returned by [`super::HighlightSession::stamp`] when a dedicated language
/// (`lang != Lang::AUTO && lang != Lang::BLOOD && lang != Lang::PLAIN`) is temporarily running the [`Lang::AUTO`]
/// fallback engine on browser `wasm32` while `highlights.wasm` finishes loading.
pub(super) const FALLBACK_AUTO_DIGEST: &str =
    "522209e3b15305ec34483a671a7b6771f3597460aff473048b64dd7377f0c4d4:auto-fallback";

/// Descriptor flag bits returned by `liveLineFlags(line)`.
pub(super) const FLAG_TERM_LEN_MASK: i32 = 0b0011;
pub(super) const FLAG_WIDE32: i32 = 1 << 2;
pub(super) const FLAG_TERM_CR: i32 = 1 << 4;

/// Cache key tag combining the vendored lexer digest, language, and document revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SessionStamp {
    pub lexer_digest: &'static str,
    pub lang: Lang,
    pub revision: u64,
}

/// Configuration for a [`HighlightSession`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionConfig {
    /// UTF-8 byte length above which a settled line reports [`LineStatus::Plain`] instead of
    /// [`LineStatus::Ready`]. The live scanner still processes the line in bounded slices so
    /// multiline constructs opened or closed on it never corrupt downstream lines.
    /// Set to `None` to disable the per-line cutoff.
    ///
    /// Defaults to `Some(Self::DEFAULT_MAX_LINE_BYTES)` (20 KiB).
    pub max_line_bytes: Option<usize>,
}

impl SessionConfig {
    /// Default per-line byte ceiling (20 KiB) past which settled lines report [`LineStatus::Plain`].
    pub const DEFAULT_MAX_LINE_BYTES: usize = 20 * 1024;

    pub const fn new() -> Self {
        Self { max_line_bytes: Some(Self::DEFAULT_MAX_LINE_BYTES) }
    }

    pub const fn with_max_line_bytes(mut self, max_line_bytes: Option<usize>) -> Self {
        self.max_line_bytes = max_line_bytes;
        self
    }
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self::new()
    }
}

/// Original line terminator preserved for a line. Lexers receive every terminator as `\n` while
/// [`HighlightSession`] preserves exact source lengths for offset mapping and [`HighlightSession::text`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LineEnding {
    /// No terminator (the final line of the document).
    None,
    /// Line feed (`\n`).
    Lf,
    /// Carriage return followed by line feed (`\r\n`).
    Crlf,
    /// Standalone carriage return (`\r`).
    Cr,
}

impl LineEnding {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Lf => "\n",
            Self::Crlf => "\r\n",
            Self::Cr => "\r",
        }
    }

    pub const fn len_bytes(self) -> usize {
        self.as_str().len()
    }

    pub const fn len_utf16(self) -> usize {
        self.as_str().len()
    }
}

pub(super) fn line_ending_from_flags(flags: i32) -> LineEnding {
    match flags & FLAG_TERM_LEN_MASK {
        0 => LineEnding::None,
        2 => LineEnding::Crlf,
        _ => {
            if (flags & FLAG_TERM_CR) != 0 {
                LineEnding::Cr
            } else {
                LineEnding::Lf
            }
        }
    }
}

/// Explicit lifecycle phase of a [`HighlightSession`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionPhase {
    /// Every line is settled and converged (or the language is [`Lang::PLAIN`]).
    Ready,
    /// Incremental tokenization is pending starting at `next_line`. When `mid_line` is `true`,
    /// `next_line` paused inside a byte-budgeted sub-line scan.
    Pending { next_line: usize, mid_line: bool },
    /// Backing memory was released by [`HighlightSession::evict`]; call
    /// [`HighlightSession::reset`] to reload source text.
    Evicted,
    /// The underlying lexer trapped on pathological input; `line_count()` is `0`,
    /// `line_status(_)` returns `None`, and `is_viewport_ready(_)` returns `false` until
    /// [`HighlightSession::reset`] replaces the document.
    Faulted,
}

/// Tokenization status of a single line at the session's current revision.
///
/// Invariant: when a session is active, any status other than [`LineStatus::Pending`] guarantees
/// the scanner has already passed that line and committed its outgoing lexical state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineStatus {
    /// Not yet settled at the current revision; upstream lexical state may still change.
    /// Untouched lines below an edit retain their previous token runs in [`LineTokens::runs`]
    /// so views can avoid uncolored flashes while background tokenization catches up.
    Pending,
    /// Intentionally unstyled: [`Lang::PLAIN`] or line exceeds [`SessionConfig::max_line_bytes`].
    /// Evicted and faulted sessions have `line_count() == 0` and return `None`.
    Plain,
    /// Settled and tokenized at the current revision.
    Ready,
}

/// Per-line tokenization result with line-relative UTF-8 byte ranges (excluding the terminator).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineTokens {
    pub revision: u64,
    pub status: LineStatus,
    /// Ordered, non-overlapping `(byte_range, Token)` runs excluding [`Token::NONE`].
    /// Empty for [`LineStatus::Plain`] and for freshly loaded or edited [`LineStatus::Pending`]
    /// lines; untouched [`LineStatus::Pending`] lines below an edit preserve their previous
    /// settled runs until re-tokenized.
    pub runs: Vec<(Range<usize>, Token)>,
}

/// Per-step work ceiling for [`HighlightSession::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StepBudget {
    /// Maximum complete lines to finish in one step.
    pub max_lines: usize,
    /// Maximum source bytes to scan in one step (also bounds sub-line preemption on long lines).
    pub max_bytes: usize,
}

impl StepBudget {
    /// Unbounded budget: finishes the target range in a single call.
    pub const UNBOUNDED: Self = Self { max_lines: usize::MAX, max_bytes: usize::MAX };
    /// Default incremental budget (256 lines / 64 KiB per step).
    pub const DEFAULT: Self = Self { max_lines: 256, max_bytes: 64 * 1024 };

    pub const fn new(max_lines: usize, max_bytes: usize) -> Self {
        Self { max_lines, max_bytes }
    }

    pub const fn lines(max_lines: usize) -> Self {
        Self { max_lines, max_bytes: usize::MAX }
    }

    pub const fn bytes(max_bytes: usize) -> Self {
        Self { max_lines: usize::MAX, max_bytes }
    }
}

impl Default for StepBudget {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Outcome of one [`HighlightSession::step`], [`HighlightSession::flush_through`], or
/// [`HighlightSession::flush`] call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepResult {
    pub revision: u64,
    /// Complete lines tokenized during this call.
    pub lines_processed: usize,
    /// Approximate source bytes scanned during this call (including sub-line slices).
    pub bytes_processed: usize,
    /// Whether every line in the requested `viewport_lines` range is now settled
    /// ([`LineStatus::Ready`] or [`LineStatus::Plain`]).
    pub viewport_ready: bool,
    /// Whether any line in the document remains [`LineStatus::Pending`].
    pub pending: bool,
    /// Earliest line still [`LineStatus::Pending`], if any.
    pub next_pending_line: Option<usize>,
    /// Half-open line span that transitioned past the pending cursor during this call.
    /// Early state convergence jumps `end` to the next dirty region (or `line_count`).
    pub settled_lines: Option<Range<usize>>,
}

/// Zero-based line and UTF-8 byte column within that line (excluding its terminator).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LineBytePos {
    pub line: usize,
    pub byte: usize,
}

impl LineBytePos {
    pub const fn new(line: usize, byte: usize) -> Self {
        Self { line, byte }
    }
}

/// Zero-based line and UTF-16 code-unit column within that line (excluding its terminator).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Utf16Pos {
    pub line: usize,
    pub unit: usize,
}

impl Utf16Pos {
    pub const fn new(line: usize, unit: usize) -> Self {
        Self { line, unit }
    }
}

/// Replacement of an end-exclusive range in the pre-edit document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionEdit<'a> {
    pub(super) range: EditRange,
    pub(super) new_text: &'a str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EditRange {
    LineBytes { start: LineBytePos, end: LineBytePos },
    Utf16 { start: Utf16Pos, end: Utf16Pos },
}

impl<'a> SessionEdit<'a> {
    pub const fn from_line_bytes(start: LineBytePos, end: LineBytePos, new_text: &'a str) -> Self {
        Self { range: EditRange::LineBytes { start, end }, new_text }
    }

    pub const fn from_utf16(start: Utf16Pos, end: Utf16Pos, new_text: &'a str) -> Self {
        Self { range: EditRange::Utf16 { start, end }, new_text }
    }

    pub const fn new_text(&self) -> &'a str {
        self.new_text
    }
}

/// One coalesced half-open span of replaced or re-tokenized lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineChange {
    pub old_lines: Range<usize>,
    pub new_lines: Range<usize>,
}

/// Summary returned after applying edits to a [`HighlightSession`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditReport {
    pub revision: u64,
    /// `true` when at least one edit altered document bytes and bumped `revision`.
    pub changed: bool,
    pub previous_line_count: usize,
    pub line_count: usize,
    pub pending: bool,
    pub next_pending_line: Option<usize>,
    pub line_changes: Vec<LineChange>,
}

/// Validation or lifecycle error returned by [`HighlightSession`] edit and position helpers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditError {
    /// Backing memory was evicted via [`HighlightSession::evict`]; call `reset` first.
    Evicted,
    /// The lexer trapped earlier; call `reset` to recover.
    Faulted,
    /// Line index is `>= line_count`.
    LineOutOfBounds { line: usize, line_count: usize },
    /// Column exceeds the line's length (excluding its terminator).
    ColumnOutOfBounds { line: usize, column: usize, line_len: usize },
    /// Document UTF-8 byte offset exceeds `byte_len`.
    ByteOutOfBounds { offset: usize, len: usize },
    /// UTF-8 byte offset does not fall on a Unicode scalar boundary.
    InvalidCharBoundary { offset: usize },
    /// UTF-16 code-unit offset falls between the high and low surrogate of a non-BMP scalar.
    SplitsSurrogatePair { line: usize, unit: usize },
    /// Edit start precedes edit end in reverse order (`start > end`).
    InvertedRange,
    /// Two edits in the same batch overlap (including duplicate empty insertions at one point).
    OverlappingEdits,
    /// Staged edit batch exceeds the 32-bit WebAssembly address space.
    TooLarge,
}

impl fmt::Display for EditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Evicted => f.write_str("highlight session is evicted; call reset first"),
            Self::Faulted => f.write_str("highlight session faulted after a lexer trap; call reset"),
            Self::LineOutOfBounds { line, line_count } => {
                write!(f, "line {line} out of bounds (line_count = {line_count})")
            }
            Self::ColumnOutOfBounds { line, column, line_len } => {
                write!(f, "column {column} past end of line {line} (len = {line_len})")
            }
            Self::ByteOutOfBounds { offset, len } => {
                write!(f, "byte offset {offset} past end of document (len = {len})")
            }
            Self::InvalidCharBoundary { offset } => {
                write!(f, "byte offset {offset} is not a UTF-8 char boundary")
            }
            Self::SplitsSurrogatePair { line, unit } => {
                write!(f, "UTF-16 offset {unit} on line {line} splits a surrogate pair")
            }
            Self::InvertedRange => f.write_str("edit range start is after its end"),
            Self::OverlappingEdits => f.write_str("edit ranges in batch overlap"),
            Self::TooLarge => f.write_str("staged edit payload exceeds 32-bit address space"),
        }
    }
}

impl std::error::Error for EditError {}
