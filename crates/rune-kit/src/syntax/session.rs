//! Worker-friendly incremental syntax sessions mapped directly to [`Highlight`] spans, plus a
//! bounded LRU session pool for hosts managing multiple large files or diff sides.
//!
//! Unlike [`super::highlight`] and [`super::builtin`] (which keep their existing `128 KiB` and
//! `32,768`-range ceilings for quick one-shot/Markdown calls), [`SyntaxSession`] has **no**
//! whole-document byte or token cap. Every active session reports its owned heap allocation to
//! `procwatch` via [`super::SYNTAX_GAUGE`].

use std::fmt;
use std::ops::Range;

use rune::Span;
use rune_highlights::{
    EditError, EditReport, HighlightSession, Lang, LineEnding, LineStatus, SessionConfig,
    SessionEdit, SessionPhase, SessionStamp, StepBudget, StepResult, Token,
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
    lang.and_then(Lang::from_name).unwrap_or(Lang::PLAIN)
}

impl SyntaxSession {
    /// Creates a session for an optional language name or alias (unknown or `None` becomes plain
    /// text with zero lexer allocation) using [`SessionConfig::default`].
    pub fn new(lang: Option<&str>, src: &str) -> Self {
        Self::with_config(lang, src, SessionConfig::default())
    }

    /// Creates a session resolving the language from a file path via [`lang_for_path`].
    pub fn for_path(path: &str, src: &str) -> Self {
        Self::new(lang_for_path(path), src)
    }

    /// Creates a session with explicit [`SessionConfig`].
    pub fn with_config(lang: Option<&str>, src: &str, config: SessionConfig) -> Self {
        let mut session = Self {
            inner: HighlightSession::with_config(resolve_lang(lang), src, config),
            scratch: Vec::new(),
            gauge: procwatch::Lease::empty(&SYNTAX_GAUGE),
        };
        session.sync_gauge();
        session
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

    pub fn apply_byte_edit(
        &mut self,
        range: Range<usize>,
        new_text: &str,
    ) -> Result<EditReport, EditError> {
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
    pub fn line_highlights_into(
        &mut self,
        line: usize,
        out: &mut Vec<Highlight>,
    ) -> Option<LineStatus> {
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
        let mut highlights = Vec::new();
        let status = self.line_highlights_into(line, &mut highlights)?;
        let spans = if highlights.is_empty() {
            Vec::new()
        } else {
            theme.spans(&highlights, base_offset)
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
    entries: Vec<(K, SyntaxSession)>,
    max_sessions: usize,
    max_bytes: usize,
}

const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<SyntaxSessionPool<String>>();
};

impl<K: Eq> SyntaxSessionPool<K> {
    /// Default maximum number of active sessions kept simultaneously.
    pub const DEFAULT_MAX_SESSIONS: usize = 8;
    /// Default total heap ceiling across pooled sessions (16 MiB).
    pub const DEFAULT_MAX_BYTES: usize = 16 << 20;

    /// Creates a pool bounded to at least 1 session (`max_sessions.max(1)`) and `max_bytes`.
    /// When a single active MRU session exceeds `max_bytes`, all older sessions are evicted while
    /// keeping that active session usable; call [`clear`](Self::clear) or
    /// [`evict_oldest`](Self::evict_oldest) to drop it explicitly.
    pub fn new(max_sessions: usize, max_bytes: usize) -> Self {
        Self { entries: Vec::new(), max_sessions: max_sessions.max(1), max_bytes }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn max_sessions(&self) -> usize {
        self.max_sessions
    }

    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    /// Aggregate heap bytes across all sessions currently held in the pool.
    pub fn total_bytes(&self) -> usize {
        self.entries.iter().map(|(_, s)| s.memory_bytes()).sum()
    }

    /// Inserts or replaces the session for `key`, marks it most-recently-used, evicts older
    /// sessions over budget, and returns a mutable borrow of the active session.
    pub fn open(&mut self, key: K, lang: Option<&str>, src: &str) -> &mut SyntaxSession {
        self.open_with_config(key, lang, src, SessionConfig::default())
    }

    /// Like [`open`](Self::open) with explicit [`SessionConfig`].
    pub fn open_with_config(
        &mut self,
        key: K,
        lang: Option<&str>,
        src: &str,
        config: SessionConfig,
    ) -> &mut SyntaxSession {
        if let Some(pos) = self.entries.iter().position(|(k, _)| *k == key) {
            let back = self.entries.len() - 1;
            if pos != back {
                self.entries[pos..].rotate_left(1);
            }
            let session = &mut self.entries[back].1;
            session.set_config(config);
            session.reset_with_lang(lang, src);
        } else {
            self.entries.push((key, SyntaxSession::with_config(lang, src, config)));
        }
        self.enforce_budget();
        let last = self.entries.len() - 1;
        &mut self.entries[last].1
    }

    /// Looks up `key`, promoting it to most-recently-used and enforcing entry/byte budgets so
    /// earlier growth on other sessions is reclaimed immediately. Prefer
    /// [`with_session`](Self::with_session) to also enforce budgets immediately after mutating
    /// the borrowed session.
    pub fn get_mut(&mut self, key: &K) -> Option<&mut SyntaxSession> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        let back = self.entries.len() - 1;
        if pos != back {
            self.entries[pos..].rotate_left(1);
        }
        self.enforce_budget();
        let last = self.entries.len() - 1;
        Some(&mut self.entries[last].1)
    }

    /// Promotes `key` to most-recently-used, invokes `f` on its session, and enforces the pool's
    /// entry and byte budgets immediately afterward (catching linear-memory growth from edits or
    /// stepping).
    pub fn with_session<R>(
        &mut self,
        key: &K,
        f: impl FnOnce(&mut SyntaxSession) -> R,
    ) -> Option<R> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        let back = self.entries.len() - 1;
        if pos != back {
            self.entries[pos..].rotate_left(1);
        }
        let out = f(&mut self.entries[back].1);
        self.enforce_budget();
        Some(out)
    }

    /// Removes and drops the session for `key`, freeing its memory immediately.
    pub fn remove(&mut self, key: &K) -> Option<SyntaxSession> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        Some(self.entries.remove(pos).1)
    }

    /// Evicts least-recently-used entries until entry and byte budgets are met, compacting a lone
    /// remaining bloated entry if it still exceeds `max_bytes` (keeping that active MRU entry
    /// alive). Use [`evict_over_budget`](Self::evict_over_budget) for a hard cap that also drops
    /// a single oversized session. Returns how many sessions were dropped.
    pub fn enforce_budget(&mut self) -> usize {
        let mut evicted = 0usize;
        while self.entries.len() > self.max_sessions
            || (self.entries.len() > 1 && self.total_bytes() > self.max_bytes)
        {
            self.entries.remove(0);
            evicted += 1;
        }
        if self.entries.len() == 1 && self.total_bytes() > self.max_bytes {
            let _ = self.entries[0].1.compact_if_bloated();
        }
        evicted
    }

    /// Like [`enforce_budget`](Self::enforce_budget), but also drops the final remaining session
    /// when it still exceeds `max_bytes` after compaction.
    pub fn evict_over_budget(&mut self) -> usize {
        let mut evicted = self.enforce_budget();
        if self.entries.len() == 1 && self.total_bytes() > self.max_bytes {
            let _ = self.entries[0].1.compact();
            if self.total_bytes() > self.max_bytes {
                self.entries.remove(0);
                evicted += 1;
            }
        }
        evicted
    }

    /// Drops the single least-recently-used session, returning its key if any.
    pub fn evict_oldest(&mut self) -> Option<K> {
        if self.entries.is_empty() {
            None
        } else {
            Some(self.entries.remove(0).0)
        }
    }

    /// Drops every pooled session and shrinks the backing vector.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.entries.shrink_to_fit();
    }
}

impl<K: Eq> Default for SyntaxSessionPool<K> {
    fn default() -> Self {
        Self::new(Self::DEFAULT_MAX_SESSIONS, Self::DEFAULT_MAX_BYTES)
    }
}