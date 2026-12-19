//! Worker-friendly incremental syntax sessions mapped directly to [`Highlight`] spans, plus a
//! bounded LRU session pool for hosts managing multiple large files or diff sides.
//!
//! Unlike [`super::Highlighter::highlight`] (which keeps its `128 KiB` and
//! `32,768`-range ceilings for synchronous widget/Markdown callbacks), [`SyntaxSession`] has **no**
//! whole-document byte or token cap. Every active session reports its owned heap allocation to
//! `procwatch` via [`super::SYNTAX_GAUGE`].

mod pool;

use std::collections::VecDeque;
use std::fmt;
use std::ops::Range;

use rune::Span;
use rune_highlights::{
    EditError, EditReport, HighlightSession, Lang, LineEnding, LineStatus, SessionConfig, SessionEdit, SessionPhase,
    SessionStamp, StepBudget, StepResult, Token,
};

use super::{Highlight, Paint, SYNTAX_GAUGE, SyntaxTheme, kind, lang_for_path};

/// Scratch capacity threshold (token entries) above which `shrink_to` hysteresis reclaims slack.
const SCRATCH_SHRINK_THRESHOLD: usize = 4096;

/// Mapped highlight spans for one line at a specific session revision.
#[derive(Clone, Debug, PartialEq)]
pub struct LineHighlights {
    pub revision: u64,
    pub status: LineStatus,
    /// Ordered, non-overlapping, adjacent-merged `(byte_range, Paint)` runs relative to the start
    /// of the line (excluding its terminator). Empty for [`LineStatus::Plain`] and for freshly
    /// loaded or edited [`LineStatus::Pending`] lines; untouched [`LineStatus::Pending`] lines
    /// below an edit keep their previous mapped runs until re-tokenized.
    pub highlights: Vec<Highlight>,
}

/// High-level, `Send` incremental syntax session producing merged [`Highlight`] spans and
/// [`Span`]s per line with automatic `procwatch` heap accounting.
pub struct SyntaxSession {
    inner: HighlightSession,
    scratch: Vec<(Range<usize>, Token)>,
    gauge: procwatch::Lease,
}

impl fmt::Debug for SyntaxSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SyntaxSession")
            .field("inner", &self.inner)
            .field("scratch_cap", &self.scratch.capacity())
            .field("leased_bytes", &self.gauge.bytes())
            .finish()
    }
}

const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<SyntaxSession>();
};

fn resolve_lang(lang: Option<&str>) -> Lang {
    lang.map_or(Lang::PLAIN, Lang::from_name_or_auto)
}

impl SyntaxSession {
    /// Creates a session for an optional language name or alias (`None` and explicit plain tags
    /// become plain text; unrecognized code tags use [`Lang::AUTO`]) using [`SessionConfig::default`].
    pub fn new(lang: Option<&str>, src: &str) -> Self {
        Self::with_config(lang, src, SessionConfig::default())
    }

    /// Creates a session resolving the language from a file path via [`lang_for_path`].
    pub fn for_path(path: &str, src: &str) -> Self {
        Self::new(lang_for_path(path), src)
    }

    /// Creates a session with explicit [`SessionConfig`].
    pub fn with_config(lang: Option<&str>, src: &str, config: SessionConfig) -> Self {
        Self::with_gauge(lang, src, config, &SYNTAX_GAUGE)
    }

    fn with_gauge(lang: Option<&str>, src: &str, config: SessionConfig, gauge: &'static procwatch::Gauge) -> Self {
        let mut session = Self {
            inner: HighlightSession::with_config_ungauged(resolve_lang(lang), src, config),
            scratch: Vec::new(),
            gauge: procwatch::Lease::empty(gauge),
        };
        session.sync_gauge();
        session
    }

    #[cfg(test)]
    pub(super) fn with_test_gauge(lang: Option<&str>, src: &str, gauge: &'static procwatch::Gauge) -> Self {
        Self::with_gauge(lang, src, SessionConfig::default(), gauge)
    }

    #[cfg(test)]
    pub(super) fn leased_bytes(&self) -> usize {
        self.gauge.bytes()
    }

    /// Read-only view of the underlying [`HighlightSession`].
    pub fn inner(&self) -> &HighlightSession {
        &self.inner
    }

    /// Canonical language name (`"rust"`, `"typescript"`, `"plain"`, ...).
    pub fn lang_name(&self) -> &'static str {
        self.inner.lang().name()
    }

    pub fn revision(&self) -> u64 {
        self.inner.revision()
    }

    pub fn stamp(&self) -> SessionStamp {
        self.inner.stamp()
    }

    pub fn phase(&self) -> SessionPhase {
        self.inner.phase()
    }

    pub fn config(&self) -> SessionConfig {
        self.inner.config()
    }

    pub fn set_config(&mut self, config: SessionConfig) {
        self.inner.set_config(config);
    }

    pub fn is_pending(&self) -> bool {
        self.inner.is_pending()
    }

    pub fn is_evicted(&self) -> bool {
        self.inner.is_evicted()
    }

    pub fn is_faulted(&self) -> bool {
        self.inner.is_faulted()
    }

    pub fn is_viewport_ready(&self, viewport_lines: Range<usize>) -> bool {
        self.inner.is_viewport_ready(viewport_lines)
    }

    pub fn line_count(&self) -> usize {
        self.inner.line_count()
    }

    pub fn byte_len(&self) -> usize {
        self.inner.byte_len()
    }

    /// Exact heap bytes owned by this session (lexer linear memory + reusable raw-token scratch).
    pub fn memory_bytes(&self) -> usize {
        self.inner.memory_bytes() + self.scratch.capacity() * size_of::<(Range<usize>, Token)>()
    }

    /// Replaces the entire source inside a fresh lexer instance, bumping revision and updating the
    /// heap gauge.
    pub fn reset(&mut self, src: &str) {
        self.inner.reset(src);
        self.sync_gauge();
    }

    /// Replaces both language and source in one fresh lexer instance, bumping revision once.
    pub fn reset_with_lang(&mut self, lang: Option<&str>, src: &str) {
        self.inner.reset_with_lang(resolve_lang(lang), src);
        self.sync_gauge();
    }

    /// Changes the session's language, re-initializing from the current text when active.
    pub fn set_lang(&mut self, lang: Option<&str>) {
        self.inner.set_lang(resolve_lang(lang));
        self.sync_gauge();
    }

    /// Drops backing lexer and scratch memory (`memory_bytes() == 0`) and updates the heap gauge.
    pub fn evict(&mut self) {
        self.inner.evict();
        self.scratch = Vec::new();
        self.sync_gauge();
    }

    /// Rebuilds the backing live instance when linear memory exceeds hysteresis bounds, updating
    /// the heap gauge. Returns `true` if compaction ran.
    pub fn compact_if_bloated(&mut self) -> bool {
        let compacted = self.inner.compact_if_bloated();
        if compacted {
            self.sync_gauge();
        }
        compacted
    }

    /// Freezes a settled ([`SessionPhase::Ready`]) session into a compact flat token table,
    /// releasing its backing WebAssembly linear-memory arena (and immediately dropping its isolated
    /// browser `WebAssembly.Instance` on `wasm32`) and raw-token scratch while keeping line queries
    /// bit-exact and updating the heap gauge. Subsequent edits transparently re-hydrate the live
    /// lexer. Returns `true` when the session transitioned to compact storage.
    pub fn freeze_if_ready(&mut self) -> bool {
        let froze = self.inner.freeze_if_ready();
        if froze {
            self.scratch = Vec::new();
            self.sync_gauge();
        }
        froze
    }

    /// Whether this session currently stores settled tokens in its compact frozen representation.
    pub fn is_compact(&self) -> bool {
        self.inner.is_compact()
    }

    /// Rebuilds the backing live instance into a fresh minimal allocation if doing so shrinks
    /// capacity, updating the heap gauge. Returns `true` when rebuilt.
    pub fn compact(&mut self) -> bool {
        let compacted = self.inner.compact();
        if compacted {
            self.sync_gauge();
        }
        compacted
    }

    /// Releases reusable token-decoding scratch capacity without dropping lexer state.
    pub fn shrink_scratch(&mut self) {
        self.scratch = Vec::new();
        self.sync_gauge();
    }

    pub fn apply_edit(&mut self, edit: SessionEdit<'_>) -> Result<EditReport, EditError> {
        let res = self.inner.apply_edit(edit);
        self.sync_gauge();
        res
    }

    pub fn apply_edits(&mut self, edits: &[SessionEdit<'_>]) -> Result<EditReport, EditError> {
        let res = self.inner.apply_edits(edits);
        self.sync_gauge();
        res
    }

    pub fn apply_byte_edit(&mut self, range: Range<usize>, new_text: &str) -> Result<EditReport, EditError> {
        let res = self.inner.apply_byte_edit(range, new_text);
        self.sync_gauge();
        res
    }

    /// Advances incremental tokenization within `budget`, prioritizing `viewport_lines`.
    pub fn step(&mut self, viewport_lines: Range<usize>, budget: StepBudget) -> StepResult {
        let res = self.inner.step(viewport_lines, budget);
        self.sync_gauge();
        res
    }

    /// Synchronously finishes pending lines before `end_line`.
    pub fn flush_through(&mut self, end_line: usize) -> StepResult {
        let res = self.inner.flush_through(end_line);
        self.sync_gauge();
        res
    }

    /// Synchronously finishes all pending lines in the document.
    pub fn flush(&mut self) -> StepResult {
        let res = self.inner.flush();
        self.sync_gauge();
        res
    }

    pub fn line_status(&mut self, line: usize) -> Option<LineStatus> {
        self.inner.line_status(line)
    }

    pub fn line_text(&mut self, line: usize) -> Option<&str> {
        self.inner.line_text(line)
    }

    pub fn line_ending(&mut self, line: usize) -> Option<LineEnding> {
        self.inner.line_ending(line)
    }

    pub fn line_byte_offset(&mut self, line: usize) -> Option<usize> {
        self.inner.line_byte_offset(line)
    }

    pub fn text(&mut self) -> String {
        self.inner.text()
    }

    /// Maps `line`'s tokens into merged [`Highlight`] runs inside `out`, reusing `self`'s
    /// internal raw-token scratch buffer (with `shrink_to` hysteresis above
    /// `SCRATCH_SHRINK_THRESHOLD`). For [`LineStatus::Pending`], maps any preserved previous runs
    /// on untouched lines below an edit so views avoid uncolored flashes; for
    /// [`LineStatus::Plain`], `out` is left empty.
    pub fn line_highlights_into(&mut self, line: usize, out: &mut Vec<Highlight>) -> Option<LineStatus> {
        out.clear();
        let status = self.inner.line_tokens_into(line, &mut self.scratch)?;
        if matches!(status, LineStatus::Ready | LineStatus::Pending) && !self.scratch.is_empty() {
            merge_line_highlights(out, &self.scratch);
        }
        let used = self.scratch.len();
        let cap = self.scratch.capacity();
        if cap > SCRATCH_SHRINK_THRESHOLD && used.saturating_mul(4) < cap {
            self.scratch.clear();
            self.scratch.shrink_to(used.saturating_mul(2).max(SCRATCH_SHRINK_THRESHOLD));
        }
        self.sync_gauge();
        Some(status)
    }

    /// Returns merged line-relative [`Highlight`] runs and explicit [`LineStatus`] for `line`.
    pub fn line_highlights(&mut self, line: usize) -> Option<LineHighlights> {
        let mut highlights = Vec::new();
        let status = self.line_highlights_into(line, &mut highlights)?;
        Some(LineHighlights { revision: self.inner.revision(), status, highlights })
    }

    /// Returns themed [`Span`]s for `line`, shifted by `base_offset`, paired with its status.
    pub fn line_spans(
        &mut self,
        line: usize,
        theme: &SyntaxTheme,
        base_offset: usize,
    ) -> Option<(LineStatus, Vec<Span>)> {
        self.line_certified_spans(line, theme, base_offset).map(|(status, spans)| (status, spans.into_vec()))
    }

    /// Returns themed [`CertifiedSpans`](rune::text::CertifiedSpans) for `line`, shifted by
    /// `base_offset`, paired with its status.
    pub fn line_certified_spans(
        &mut self,
        line: usize,
        theme: &SyntaxTheme,
        base_offset: usize,
    ) -> Option<(LineStatus, rune::text::CertifiedSpans)> {
        let mut highlights = Vec::new();
        let status = self.line_highlights_into(line, &mut highlights)?;
        let spans = if highlights.is_empty() {
            rune::text::CertifiedSpans::new()
        } else {
            theme.certified_spans(&highlights, base_offset)
        };
        Some((status, spans))
    }

    /// Collects `(line_index, LineHighlights)` for each valid line in `lines`.
    pub fn viewport_highlights(&mut self, lines: Range<usize>) -> Vec<(usize, LineHighlights)> {
        let lc = self.inner.line_count();
        let start = lines.start.min(lc);
        let end = lines.end.min(lc).max(start);
        let mut out = Vec::with_capacity(end - start);
        for line in start..end {
            if let Some(hl) = self.line_highlights(line) {
                out.push((line, hl));
            }
        }
        out
    }

    fn sync_gauge(&mut self) {
        self.gauge.set(self.memory_bytes());
    }
}

fn merge_line_highlights(out: &mut Vec<Highlight>, runs: &[(Range<usize>, Token)]) {
    for (r, token) in runs {
        let Some(k) = kind(*token) else { continue };
        if let Some((last, Paint::Kind(prev))) = out.last_mut()
            && last.end == r.start
            && *prev == k
        {
            last.end = r.end;
            continue;
        }
        out.push((r.clone(), Paint::Kind(k)));
    }
}

/// Bounded LRU pool of [`SyntaxSession`]s capped by both entry count and aggregate heap bytes.
///
/// Each contained [`SyntaxSession`] owns its own `procwatch::Lease` on `rune.kit.syntax`, so
/// evicting or dropping entries updates memory accounting automatically without double-counting.
#[derive(Debug)]
pub struct SyntaxSessionPool<K> {
    /// MRU entry sits at the back; LRU entry sits at index `0`.
    entries: VecDeque<(K, SyntaxSession)>,
    max_sessions: usize,
    max_bytes: usize,
}

const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<SyntaxSessionPool<String>>();
};
