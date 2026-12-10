//! Incremental, revisioned syntax highlighting session backed by `@pierre/highlights`'s native
//! line-table live tokenizer (translated to safe Rust at build time from `vendor/highlights.wasm`).
//!
//! Unlike one-shot [`Highlighter::highlight`](crate::Highlighter::highlight) (which re-lexes the
//! entire buffer), [`HighlightSession`]
//! supports documents of arbitrary size with no `128 KiB` cutoff, incremental single and batched
//! edits with early lexer-state convergence, bounded per-step work prioritizing the visible
//! viewport (including sub-line preemption on very long lines), original line-ending preservation
//! (`\n`, `\r\n`, lone `\r` normalized to `\n` for the lexers), explicit per-line
//! [`LineStatus`] (`Pending`, `Plain`, `Ready`), exact UTF-8 ↔ UTF-16 mapping, and memory
//! accounting with an eviction hook.
//!
//! State continuity is maintained internally by the vendored live engine across every line
//! boundary (never page-0-only snapshots, which omit the module's 124 globals and break multiline
//! constructs). When a line exceeds [`SessionConfig::max_line_bytes`], the scanner still advances
//! through it in bounded slices so downstream lines preserve exact multiline delimiter state,
//! while the oversized line itself reports [`LineStatus::Plain`] with empty runs.

mod compact;
mod edit;
mod query;
mod types;

use std::fmt;
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::{Lang, Wasm};

use compact::CompactDoc;
use edit::PlainDoc;
use types::line_ending_from_flags;

pub use types::EditError;
pub use types::EditReport;
pub use types::LEXER_DIGEST;
pub use types::LineBytePos;
pub use types::LineChange;
pub use types::LineEnding;
pub use types::LineStatus;
pub use types::LineTokens;
pub use types::SessionConfig;
pub use types::SessionEdit;
pub use types::SessionPhase;
pub use types::SessionStamp;
pub use types::StepBudget;
pub use types::StepResult;
pub use types::Utf16Pos;

/// `liveStats` slot indices defined by `@pierre/highlights` 0.2.0.
const STAT_LINES_TOKENIZED: i32 = 0;
const STAT_PENDING: i32 = 9;
const STAT_NEXT_LINE: i32 = 10;

/// Minimum linear-memory capacity (2 MiB) before automatic arena compaction activates.
const COMPACT_MIN_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingCursor {
    next_line: usize,
    mid_line: bool,
    /// Bytes already accounted for on `next_line` while `mid_line` is `true`.
    scanned_bytes: usize,
}

/// Freeze eligibility for a settled live session at a given revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FreezeState {
    /// Freezing has not been rejected at the current revision.
    Eligible,
    /// Freezing was rejected at this revision (oversized line or no memory savings); skip
    /// repeated scans in `O(1)` until an edit, reset, or compaction changes state.
    BlockedAt(u64),
}

/// Compaction baseline state for a live session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CompactFloor {
    /// Before tokenization settles: token storage is still allocating, so only document shrinkage
    /// (`byte_len <= bytes / 2`) may trigger compaction.
    Initial { bytes: usize },
    /// Recorded when tokenization reaches `Ready`, capturing real token storage alongside source
    /// text so token-dense files neither livelock nor rebuild on small settled edits.
    Settled { cap: usize, bytes: usize, freeze: FreezeState },
}

/// Internal explicit state machine: each variant holds only the state valid in that phase.
enum Engine {
    /// [`Lang::PLAIN`] keeps lightweight line spans with zero lexer memory overhead.
    Plain(PlainDoc),
    /// Active translated `@pierre/highlights` live tokenizer instance.
    Live {
        wasm: Box<Wasm>,
        line_count: usize,
        byte_len: usize,
        pending: Option<PendingCursor>,
        compact_floor: CompactFloor,
    },
    /// Settled read-only document compacted out of `Wasm` linear memory into flat boxed slices.
    Compact(CompactDoc),
    /// Backing memory dropped by [`HighlightSession::evict`].
    Evicted,
    /// Lexer trapped inside generated code; recovers on [`HighlightSession::reset`].
    Faulted,
}

/// Revisioned incremental highlighting session for one document or diff side.
///
/// Sendable across threads (`Send`) so callers can drive [`step`](Self::step) on a background
/// worker thread. No whole-document byte or token cap is applied.
///
/// **Line endings and parity.** LF (`\n`) and CRLF (`\r\n`) match
/// [`Highlighter::highlight`](crate::Highlighter::highlight) across standard multiline constructs
/// (rare adversarial line-spanning constructs in languages like Perl `"${\na"`, Dockerfile, or
/// MDX can differ slightly under line-normalized incremental scanning). Standalone CR (`\r`) is
/// treated as a line break (normalized to `\n` for the lexer) while preserving original `\r` byte
/// offsets and terminators; compare lone-CR outputs against `Highlighter::highlight` on
/// `\r`-to-`\n` normalized text.
pub struct HighlightSession {
    lang: Lang,
    config: SessionConfig,
    revision: u64,
    engine: Engine,
}

const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<HighlightSession>();
};

impl fmt::Debug for HighlightSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HighlightSession")
            .field("lang", &self.lang.name())
            .field("revision", &self.revision)
            .field("phase", &self.phase())
            .field("line_count", &self.line_count())
            .field("byte_len", &self.byte_len())
            .field("memory_bytes", &self.memory_bytes())
            .finish()
    }
}

impl HighlightSession {
    /// Creates a new session with [`SessionConfig::default`] at revision `0`.
    ///
    /// Source lines are staged immediately without eagerly tokenizing the whole document so
    /// opening multi-megabyte files stays fast; drive work with [`step`](Self::step),
    /// [`flush_through`](Self::flush_through), or [`flush`](Self::flush).
    pub fn new(lang: Lang, src: &str) -> Self {
        Self::with_config(lang, src, SessionConfig::default())
    }

    /// Creates a new session with explicit [`SessionConfig`] at revision `0`.
    pub fn with_config(lang: Lang, src: &str, config: SessionConfig) -> Self {
        Self { lang, config, revision: 0, engine: init_engine(lang, src) }
    }

    /// Replaces the entire document inside a fresh lexer instance and bumps [`revision`](Self::revision).
    ///
    /// Always allocates a fresh instance instead of reusing a possibly paused mid-line or
    /// overgrown instance, freeing excess linear memory and recovering from `Evicted` or `Faulted`.
    pub fn reset(&mut self, src: &str) {
        self.revision = self.revision.saturating_add(1);
        self.engine = init_engine(self.lang, src);
    }

    /// Replaces both language and document inside a single fresh lexer instance, bumping
    /// [`revision`](Self::revision) once.
    pub fn reset_with_lang(&mut self, lang: Lang, src: &str) {
        self.lang = lang;
        self.revision = self.revision.saturating_add(1);
        self.engine = init_engine(lang, src);
    }

    /// Changes the session's language. When active and `lang` differs from the current language,
    /// reloads the current text in a fresh instance and bumps [`revision`](Self::revision).
    pub fn set_lang(&mut self, lang: Lang) {
        if self.lang == lang {
            return;
        }
        self.lang = lang;
        match &self.engine {
            Engine::Evicted | Engine::Faulted => {
                self.revision = self.revision.saturating_add(1);
            }
            Engine::Compact(doc) => {
                let next = init_engine(lang, doc.text());
                self.revision = self.revision.saturating_add(1);
                self.engine = next;
            }
            Engine::Plain(_) | Engine::Live { .. } => {
                let current = self.text();
                self.revision = self.revision.saturating_add(1);
                self.engine = init_engine(lang, &current);
            }
        }
    }

    pub fn config(&self) -> SessionConfig {
        self.config
    }

    /// Updates [`SessionConfig`] (such as `max_line_bytes`) without re-lexing, because settled
    /// lines already retain full lexer output and outgoing multiline state.
    pub fn set_config(&mut self, config: SessionConfig) {
        self.config = config;
    }

    /// Releases backing lexer and line-table memory immediately (`memory_bytes() == 0`).
    /// Transitions to [`SessionPhase::Evicted`] and bumps [`revision`](Self::revision) unless
    /// already evicted. Call [`reset`](Self::reset) to reload source text.
    pub fn evict(&mut self) {
        if !matches!(self.engine, Engine::Evicted) {
            self.engine = Engine::Evicted;
            self.revision = self.revision.saturating_add(1);
        }
    }

    /// Rebuilds the backing live instance when its linear memory has grown far beyond the
    /// document's current size (for example after repeated paste/delete churn or clearing a large
    /// file), reclaiming monotonic arena pages. Returns `true` if compaction ran; tokenized lines
    /// restart from [`LineStatus::Pending`] at line `0` and [`revision`](Self::revision) bumps.
    pub fn compact_if_bloated(&mut self) -> bool {
        let Engine::Live { wasm, line_count, byte_len, pending, compact_floor } = &self.engine else {
            return false;
        };
        if !should_compact(
            wasm.mem.capacity(),
            *byte_len,
            *line_count,
            *compact_floor,
            pending.is_some(),
        ) {
            return false;
        }
        self.compact()
    }

    /// Freezes a settled ([`SessionPhase::Ready`]) live session into a compact flat token table,
    /// releasing its `Box<Wasm>` linear-memory arena while keeping [`revision`](Self::revision)
    /// and all line queries bit-exact. Subsequent edits transparently re-hydrate the live lexer.
    /// Returns `true` when the session transitioned from live to compact.
    pub fn freeze_if_ready(&mut self) -> bool {
        let Engine::Live { wasm, line_count, byte_len, pending: None, compact_floor } =
            &mut self.engine
        else {
            return false;
        };
        if matches!(
            *compact_floor,
            CompactFloor::Settled { freeze: FreezeState::BlockedAt(rev), .. }
                if rev == self.revision
        ) {
            return false;
        }
        let live_bytes = size_of::<Wasm>() + wasm.mem.capacity();
        let Some(doc) = CompactDoc::from_live(wasm, *line_count, *byte_len) else {
            mark_freeze_blocked(compact_floor, wasm.mem.capacity(), *byte_len, self.revision);
            return false;
        };
        if doc.memory_bytes() >= live_bytes {
            mark_freeze_blocked(compact_floor, wasm.mem.capacity(), *byte_len, self.revision);
            return false;
        }
        self.engine = Engine::Compact(doc);
        true
    }

    /// Whether this session currently stores settled tokens in its compact frozen representation.
    pub fn is_compact(&self) -> bool {
        matches!(self.engine, Engine::Compact(_))
    }

    /// Rebuilds an active live session into a fresh minimal linear-memory allocation while
    /// preserving document text and language. Returns `true` when a live session was rebuilt.
    /// Call [`step`](Self::step) or [`flush`](Self::flush) afterward to re-tokenize lines.
    pub fn compact(&mut self) -> bool {
        let before_cap = match &self.engine {
            Engine::Live { wasm, .. } => wasm.mem.capacity(),
            Engine::Plain(_) | Engine::Compact(_) | Engine::Evicted | Engine::Faulted => {
                return false;
            }
        };
        let current = self.text();
        let fresh = init_engine(self.lang, &current);
        let shrunk = match &fresh {
            Engine::Live { wasm, .. } => wasm.mem.capacity() < before_cap,
            _ => true,
        };
        if shrunk {
            self.engine = fresh;
            self.revision = self.revision.saturating_add(1);
        }
        shrunk
    }

    pub fn lang(&self) -> Lang {
        self.lang
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Cache key tag `(LEXER_DIGEST, lang, revision)`.
    pub fn stamp(&self) -> SessionStamp {
        SessionStamp { lexer_digest: LEXER_DIGEST, lang: self.lang, revision: self.revision }
    }

    pub fn phase(&self) -> SessionPhase {
        match &self.engine {
            Engine::Plain(_) | Engine::Compact(_) => SessionPhase::Ready,
            Engine::Live { pending: None, .. } => SessionPhase::Ready,
            Engine::Live { pending: Some(c), .. } => {
                SessionPhase::Pending { next_line: c.next_line, mid_line: c.mid_line }
            }
            Engine::Evicted => SessionPhase::Evicted,
            Engine::Faulted => SessionPhase::Faulted,
        }
    }

    pub fn is_pending(&self) -> bool {
        matches!(self.engine, Engine::Live { pending: Some(_), .. })
    }

    pub fn next_pending_line(&self) -> Option<usize> {
        match self.engine {
            Engine::Live { pending: Some(c), .. } => Some(c.next_line),
            _ => None,
        }
    }

    pub fn is_evicted(&self) -> bool {
        matches!(self.engine, Engine::Evicted)
    }

    pub fn is_faulted(&self) -> bool {
        matches!(self.engine, Engine::Faulted)
    }

    /// Number of lines in the document (`>= 1` when active; a trailing terminator adds one empty
    /// final line; `0` when evicted or faulted).
    pub fn line_count(&self) -> usize {
        match &self.engine {
            Engine::Plain(doc) => doc.lines.len(),
            Engine::Live { line_count, .. } => *line_count,
            Engine::Compact(doc) => doc.line_count(),
            Engine::Evicted | Engine::Faulted => 0,
        }
    }

    /// Total UTF-8 byte length including original line terminators (`0` when evicted or faulted).
    pub fn byte_len(&self) -> usize {
        match &self.engine {
            Engine::Plain(doc) => doc.text.len(),
            Engine::Live { byte_len, .. } => *byte_len,
            Engine::Compact(doc) => doc.byte_len(),
            Engine::Evicted | Engine::Faulted => 0,
        }
    }

    /// Heap memory owned by this session in bytes (for bounded host caches and eviction).
    pub fn memory_bytes(&self) -> usize {
        match &self.engine {
            Engine::Plain(doc) => doc.memory_bytes(),
            Engine::Live { wasm, .. } => size_of::<Wasm>() + wasm.mem.capacity(),
            Engine::Compact(doc) => doc.memory_bytes(),
            Engine::Evicted | Engine::Faulted => 0,
        }
    }

    /// Whether every line in `viewport_lines` is already settled (`Ready` or `Plain`).
    /// Returns `false` when the session is [`SessionPhase::Evicted`] or [`SessionPhase::Faulted`].
    pub fn is_viewport_ready(&self, viewport_lines: Range<usize>) -> bool {
        let lc = self.line_count();
        let vp_start = viewport_lines.start.min(lc);
        let vp_end = viewport_lines.end.min(lc).max(vp_start);
        match self.engine {
            Engine::Live { pending: Some(c), .. } => c.next_line >= vp_end,
            Engine::Plain(_) | Engine::Compact(_) | Engine::Live { pending: None, .. } => true,
            Engine::Evicted | Engine::Faulted => false,
        }
    }

    /// Advances incremental tokenization within `budget`, prioritizing `viewport_lines`.
    ///
    /// - When pending work lies before `viewport_lines.end`, this call stops as soon as the
    ///   viewport finishes (so interactive callers and workers can publish visible colors with
    ///   minimal latency) or `budget` is exhausted.
    /// - When `viewport_lines` is already settled, this call spends `budget` advancing remaining
    ///   background lines toward the end of the document, so looping while `result.pending`
    ///   always converges the entire file.
    /// - When the next pending line exceeds the remaining byte budget, `step` preempts mid-line
    ///   via the live engine's sub-line budget so a single multi-megabyte line cannot stall a tick.
    pub fn step(&mut self, viewport_lines: Range<usize>, budget: StepBudget) -> StepResult {
        let rev = self.revision;
        let Engine::Live { wasm, line_count, byte_len, pending, compact_floor } = &mut self.engine else {
            return StepResult {
                revision: rev,
                lines_processed: 0,
                bytes_processed: 0,
                viewport_ready: matches!(self.engine, Engine::Plain(_) | Engine::Compact(_)),
                pending: false,
                next_pending_line: None,
                settled_lines: None,
            };
        };
        let lc = *line_count;
        let vp_start = viewport_lines.start.min(lc);
        let vp_end = viewport_lines.end.min(lc).max(vp_start);

        let Some(start_cursor) = *pending else {
            return StepResult {
                revision: rev,
                lines_processed: 0,
                bytes_processed: 0,
                viewport_ready: true,
                pending: false,
                next_pending_line: None,
                settled_lines: None,
            };
        };

        if budget.max_lines == 0 || budget.max_bytes == 0 {
            return StepResult {
                revision: rev,
                lines_processed: 0,
                bytes_processed: 0,
                viewport_ready: start_cursor.next_line >= vp_end,
                pending: true,
                next_pending_line: Some(start_cursor.next_line),
                settled_lines: None,
            };
        }

        let target_end = if start_cursor.next_line < vp_end { vp_end } else { lc };
        let target_end_i32 = target_end.min(i32::MAX as usize) as i32;
        let before_cursor = start_cursor.next_line;

        let run = catch_unwind(AssertUnwindSafe(|| {
            let mut lines_done = 0usize;
            let mut bytes_done = 0usize;
            let mut cur = *pending;
            while let Some(c) = cur {
                if c.next_line >= target_end
                    || lines_done >= budget.max_lines
                    || bytes_done >= budget.max_bytes
                {
                    break;
                }
                let line_i32 = c.next_line as i32;
                let line_bytes = (wasm.live_line_byte_len(line_i32) as u32 as usize)
                    .saturating_add(line_ending_from_flags(wasm.live_line_flags(line_i32)).len_bytes());
                let rem_bytes = budget.max_bytes - bytes_done;

                if !c.mid_line && line_bytes <= rem_bytes {
                    let _ = wasm.live_run(1, target_end_i32, 0);
                    lines_done += 1;
                    bytes_done = bytes_done.saturating_add(line_bytes);
                    cur = read_pending(wasm);
                } else {
                    // Never pass byte_budget = 0 (unbounded) while resuming a mid-line scan:
                    // the engine advances fewer source bytes per call than `chunk`, so switching
                    // to 0 would finish an arbitrarily long line tail in one unbudgeted call.
                    let chunk = rem_bytes.clamp(1, i32::MAX as usize) as i32;
                    let _ = wasm.live_run(1, target_end_i32, chunk);
                    let slice_bytes = chunk as usize;
                    let next = read_pending(wasm);
                    match next {
                        Some(np) if np.next_line == c.next_line => {
                            bytes_done = bytes_done.saturating_add(slice_bytes);
                            cur = Some(PendingCursor {
                                next_line: np.next_line,
                                mid_line: true,
                                scanned_bytes: c.scanned_bytes.saturating_add(slice_bytes).min(line_bytes),
                            });
                            break;
                        }
                        other => {
                            let rem_line_bytes = line_bytes.saturating_sub(c.scanned_bytes);
                            lines_done += 1;
                            bytes_done = bytes_done.saturating_add(rem_line_bytes.min(rem_bytes));
                            cur = other;
                        }
                    }
                }
            }
            (cur, lines_done, bytes_done)
        }));

        match run {
            Ok((next_pending, lines_processed, bytes_processed)) => {
                *pending = next_pending;
                if next_pending.is_none() {
                    record_settled_floor(compact_floor, wasm.mem.capacity(), *byte_len);
                }
                let after_cursor = next_pending.map_or(lc, |c| c.next_line);
                let settled_lines =
                    (after_cursor > before_cursor).then_some(before_cursor..after_cursor);
                StepResult {
                    revision: rev,
                    lines_processed,
                    bytes_processed,
                    viewport_ready: next_pending.is_none_or(|c| c.next_line >= vp_end),
                    pending: next_pending.is_some(),
                    next_pending_line: next_pending.map(|c| c.next_line),
                    settled_lines,
                }
            }
            Err(_) => {
                self.engine = Engine::Faulted;
                self.revision = self.revision.saturating_add(1);
                StepResult {
                    revision: self.revision,
                    lines_processed: 0,
                    bytes_processed: 0,
                    viewport_ready: false,
                    pending: false,
                    next_pending_line: None,
                    settled_lines: None,
                }
            }
        }
    }

    /// Synchronously finishes all pending lines before `end_line`.
    pub fn flush_through(&mut self, end_line: usize) -> StepResult {
        let rev = self.revision;
        let Engine::Live { wasm, line_count, byte_len, pending, compact_floor } = &mut self.engine else {
            return StepResult {
                revision: rev,
                lines_processed: 0,
                bytes_processed: 0,
                viewport_ready: matches!(self.engine, Engine::Plain(_) | Engine::Compact(_)),
                pending: false,
                next_pending_line: None,
                settled_lines: None,
            };
        };
        let lc = *line_count;
        let target = end_line.min(lc);
        let Some(start_cursor) = *pending else {
            return StepResult {
                revision: rev,
                lines_processed: 0,
                bytes_processed: 0,
                viewport_ready: true,
                pending: false,
                next_pending_line: None,
                settled_lines: None,
            };
        };
        if target == 0 || start_cursor.next_line >= target {
            return StepResult {
                revision: rev,
                lines_processed: 0,
                bytes_processed: 0,
                viewport_ready: true,
                pending: true,
                next_pending_line: Some(start_cursor.next_line),
                settled_lines: None,
            };
        }
        let target_arg = if target >= lc { 0 } else { target.min(i32::MAX as usize) as i32 };
        let before_cursor = start_cursor.next_line;
        let run = catch_unwind(AssertUnwindSafe(|| {
            let s0_before = wasm.live_stats(STAT_LINES_TOKENIZED) as u32 as usize;
            let _ = wasm.live_run(i32::MAX, target_arg, 0);
            let s0_after = wasm.live_stats(STAT_LINES_TOKENIZED) as u32 as usize;
            let next_pending = read_pending(wasm);
            let lines_processed = s0_after.saturating_sub(s0_before);
            let after_cursor = next_pending.map_or(lc, |c| c.next_line);
            let scan_end = before_cursor.saturating_add(lines_processed).min(after_cursor);
            let mut bytes_processed = 0usize;
            for l in before_cursor..scan_end {
                let li = l as i32;
                let line_len = (wasm.live_line_byte_len(li) as u32 as usize)
                    .saturating_add(line_ending_from_flags(wasm.live_line_flags(li)).len_bytes());
                let counted = if l == before_cursor {
                    line_len.saturating_sub(start_cursor.scanned_bytes)
                } else {
                    line_len
                };
                bytes_processed = bytes_processed.saturating_add(counted);
            }
            (next_pending, lines_processed, bytes_processed)
        }));
        match run {
            Ok((next_pending, lines_processed, bytes_processed)) => {
                *pending = next_pending;
                if next_pending.is_none() {
                    record_settled_floor(compact_floor, wasm.mem.capacity(), *byte_len);
                }
                let after_cursor = next_pending.map_or(lc, |c| c.next_line);
                StepResult {
                    revision: rev,
                    lines_processed,
                    bytes_processed,
                    viewport_ready: next_pending.is_none_or(|c| c.next_line >= target),
                    pending: next_pending.is_some(),
                    next_pending_line: next_pending.map(|c| c.next_line),
                    settled_lines: (after_cursor > before_cursor)
                        .then_some(before_cursor..after_cursor),
                }
            }
            Err(_) => {
                self.engine = Engine::Faulted;
                self.revision = self.revision.saturating_add(1);
                StepResult {
                    revision: self.revision,
                    lines_processed: 0,
                    bytes_processed: 0,
                    viewport_ready: false,
                    pending: false,
                    next_pending_line: None,
                    settled_lines: None,
                }
            }
        }
    }

    /// Synchronously finishes all pending tokenization across the entire document.
    pub fn flush(&mut self) -> StepResult {
        let lc = self.line_count();
        self.flush_through(lc)
    }

}

fn mem_slice(mem: &[u8], start: usize, len: usize) -> Option<&[u8]> {
    let end = start.checked_add(len)?;
    mem.get(start..end)
}

fn mem_slice_mut(mem: &mut [u8], start: usize, len: usize) -> Option<&mut [u8]> {
    let end = start.checked_add(len)?;
    mem.get_mut(start..end)
}

/// Records the live linear-memory capacity once tokenization settles to `Ready`, so token-dense
/// documents retain their settled token-buffer floor without triggering compaction loops. When
/// already settled at a larger-or-equal byte length, keeps the earlier baseline so paste/delete
/// churn at constant document size cannot mask arena bloat.
fn mark_freeze_blocked(floor: &mut CompactFloor, cap: usize, byte_len: usize, revision: u64) {
    match floor {
        CompactFloor::Settled { freeze, .. } => *freeze = FreezeState::BlockedAt(revision),
        CompactFloor::Initial { .. } => {
            *floor =
                CompactFloor::Settled { cap, bytes: byte_len, freeze: FreezeState::BlockedAt(revision) };
        }
    }
}

fn record_settled_floor(floor: &mut CompactFloor, cap: usize, byte_len: usize) {
    *floor = match *floor {
        CompactFloor::Initial { .. } => {
            CompactFloor::Settled { cap, bytes: byte_len, freeze: FreezeState::Eligible }
        }
        CompactFloor::Settled { bytes, .. } if byte_len > bytes => {
            CompactFloor::Settled { cap, bytes: byte_len, freeze: FreezeState::Eligible }
        }
        existing => existing,
    };
}

/// Returns `true` when linear-memory capacity should be compacted.
///
/// While tokenization is still `Pending` (or before the first settle), only substantial document
/// shrinkage (`byte_len <= floor_bytes / 2`) allows compaction so token-dense files finish
/// tokenizing instead of restarting repeatedly. Once settled, compaction requires exceeding both
/// ~2x the estimated baseline and 2x the settled capacity floor (unless shrunk by at least half).
fn should_compact(
    cap: usize,
    byte_len: usize,
    line_count: usize,
    floor: CompactFloor,
    is_pending: bool,
) -> bool {
    if cap <= COMPACT_MIN_BYTES {
        return false;
    }
    let est_fresh = byte_len
        .saturating_mul(2)
        .saturating_add(line_count.saturating_mul(144))
        .saturating_add(512 * 1024);
    let hysteresis = est_fresh.saturating_mul(2).max(COMPACT_MIN_BYTES);
    let floor_bytes = match floor {
        CompactFloor::Initial { bytes } | CompactFloor::Settled { bytes, .. } => bytes,
    };
    let shrank_half = byte_len <= floor_bytes / 2;
    if shrank_half {
        return cap > hysteresis;
    }
    if is_pending {
        return false;
    }
    match floor {
        CompactFloor::Initial { .. } => false,
        CompactFloor::Settled { cap: floor_cap, .. } => {
            cap > hysteresis.max(floor_cap.saturating_mul(2))
        }
    }
}

fn init_engine(lang: Lang, src: &str) -> Engine {
    if lang == Lang::PLAIN {
        return Engine::Plain(PlainDoc::new(src));
    }
    if src.len() > i32::MAX as usize {
        return Engine::Faulted;
    }
    let mut wasm = Box::new(Wasm::new());
    let initialized = catch_unwind(AssertUnwindSafe(|| {
        let len = src.len() as i32;
        let ptr = wasm.live_stage(len) as u32 as usize;
        if !src.is_empty() {
            let dst = mem_slice_mut(&mut wasm.mem, ptr, src.len()).unwrap_or_else(|| crate::rt::trap());
            dst.copy_from_slice(src.as_bytes());
        }
        wasm.live_init_doc(ptr as i32, len, lang.0 as i32);
        let line_count = wasm.live_line_count() as u32 as usize;
        let pending = read_pending(&mut wasm);
        (line_count, pending)
    }));
    match initialized {
        Ok((line_count, pending)) => {
            let compact_floor = if pending.is_none() {
                CompactFloor::Settled {
                    cap: wasm.mem.capacity(),
                    bytes: src.len(),
                    freeze: FreezeState::Eligible,
                }
            } else {
                CompactFloor::Initial { bytes: src.len() }
            };
            Engine::Live { wasm, line_count, byte_len: src.len(), pending, compact_floor }
        }
        Err(_) => Engine::Faulted,
    }
}

fn read_pending(wasm: &mut Wasm) -> Option<PendingCursor> {
    if wasm.live_stats(STAT_PENDING) == 0 {
        None
    } else {
        Some(PendingCursor {
            next_line: wasm.live_stats(STAT_NEXT_LINE) as u32 as usize,
            mid_line: false,
            scanned_bytes: 0,
        })
    }
}
