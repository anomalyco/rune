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

mod auto_doc;
mod compact;
mod edit;
#[cfg(test)]
mod edit_tests;
mod query;
mod step;
mod types;

use std::fmt;
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::{Lang, Wasm};

use auto_doc::AutoDoc;
use compact::CompactDoc;
use edit::PlainDoc;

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

/// `liveStats` slot indices defined by `@pierre/highlights` 0.7.0.
const STAT_LINES_TOKENIZED: i32 = 0;
const STAT_PENDING: i32 = 9;
const STAT_NEXT_LINE: i32 = 10;

/// Minimum linear-memory capacity (2 MiB) before automatic arena compaction activates.
const COMPACT_MIN_BYTES: usize = 2 * 1024 * 1024;

/// Rust-heap breakdown gauge for standalone [`HighlightSession`] instances (sessions wrapped by a
/// higher-level host such as `rune-kit-core`'s `SyntaxSession` construct via
/// [`HighlightSession::with_config_ungauged`] so the host's own gauge never double-counts).
pub(crate) static HIGHLIGHTS_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.highlights");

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
    /// Pure-Rust incremental lexical engine for [`Lang::AUTO`] and [`Lang::BLOOD`] (zero Wasm
    /// linear memory).
    Auto(AutoDoc),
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
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    web_gen_checked: u64,
    engine: Engine,
    lease: Option<procwatch::Lease>,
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

    /// Creates a new session with explicit [`SessionConfig`] at revision `0`, reporting its owned
    /// heap bytes on `rune.highlights`.
    pub fn with_config(lang: Lang, src: &str, config: SessionConfig) -> Self {
        let lang = lang.normalize();
        let mut session = Self {
            lang,
            config,
            revision: 0,
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            web_gen_checked: crate::web_ready_generation(),
            engine: init_engine(lang, src),
            lease: Some(procwatch::Lease::empty(&HIGHLIGHTS_GAUGE)),
        };
        session.sync_gauge();
        session
    }

    /// Creates a new session with explicit [`SessionConfig`] without attaching a standalone
    /// `rune.highlights` gauge lease, for hosts (such as `rune-kit-core`'s `SyntaxSession`) that
    /// account for `self.memory_bytes()` on their own `procwatch::Gauge::heap` without
    /// double-counting.
    #[doc(hidden)]
    pub fn with_config_ungauged(lang: Lang, src: &str, config: SessionConfig) -> Self {
        let lang = lang.normalize();
        Self {
            lang,
            config,
            revision: 0,
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            web_gen_checked: crate::web_ready_generation(),
            engine: init_engine(lang, src),
            lease: None,
        }
    }

    #[inline]
    pub(super) fn sync_gauge(&mut self) {
        if self.lease.is_some() {
            let bytes = self.rust_heap_bytes();
            if let Some(lease) = &mut self.lease {
                lease.set(bytes);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn leased_bytes(&self) -> usize {
        self.lease.as_ref().map_or(0, procwatch::Lease::bytes)
    }

    #[cfg(test)]
    pub(crate) fn with_fallback_auto_for_test(lang: Lang, src: &str) -> Self {
        let lang = lang.normalize();
        let mut session = Self {
            lang,
            config: SessionConfig::default(),
            revision: 0,
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            web_gen_checked: 0,
            engine: Engine::Auto(AutoDoc::new(src)),
            lease: Some(procwatch::Lease::empty(&HIGHLIGHTS_GAUGE)),
        };
        session.sync_gauge();
        session
    }

    /// Replaces the entire document inside a fresh lexer instance and bumps [`revision`](Self::revision).
    ///
    /// Always allocates a fresh instance instead of reusing a possibly paused mid-line or
    /// overgrown instance, freeing excess linear memory and recovering from `Evicted` or `Faulted`.
    pub fn reset(&mut self, src: &str) {
        self.revision = self.revision.saturating_add(1);
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            self.web_gen_checked = crate::web_ready_generation();
        }
        self.engine = init_engine(self.lang, src);
        self.sync_gauge();
    }

    /// Replaces both language and document inside a single fresh lexer instance, bumping
    /// [`revision`](Self::revision) once.
    pub fn reset_with_lang(&mut self, lang: Lang, src: &str) {
        let lang = lang.normalize();
        self.lang = lang;
        self.revision = self.revision.saturating_add(1);
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            self.web_gen_checked = crate::web_ready_generation();
        }
        self.engine = init_engine(lang, src);
        self.sync_gauge();
    }

    /// Changes the session's language. When active and `lang` differs from the current language,
    /// reloads the current text in a fresh instance and bumps [`revision`](Self::revision).
    pub fn set_lang(&mut self, lang: Lang) {
        let lang = lang.normalize();
        if self.lang == lang {
            self.maybe_upgrade_web_engine();
            return;
        }
        self.lang = lang;
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            self.web_gen_checked = crate::web_ready_generation();
        }
        match &self.engine {
            Engine::Evicted | Engine::Faulted => {
                self.revision = self.revision.saturating_add(1);
            }
            Engine::Compact(doc) => {
                let next = init_engine(lang, doc.text());
                self.revision = self.revision.saturating_add(1);
                self.engine = next;
            }
            Engine::Plain(_) | Engine::Auto(_) | Engine::Live { .. } => {
                let current = self.text();
                self.revision = self.revision.saturating_add(1);
                self.engine = init_engine(lang, &current);
            }
        }
        self.sync_gauge();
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
            self.sync_gauge();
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
            wasm.memory_bytes(),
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
    /// releasing its `Box<Wasm>` linear-memory arena (and on browser `wasm32`, immediately
    /// dropping its isolated `WebAssembly.Instance`) while keeping [`revision`](Self::revision)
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
        let wasm_bytes = wasm.memory_bytes();
        let live_bytes = size_of::<Wasm>() + wasm_bytes;
        let Some(doc) = CompactDoc::from_live(self.lang, wasm, *line_count, *byte_len) else {
            mark_freeze_blocked(compact_floor, wasm_bytes, *byte_len, self.revision);
            return false;
        };
        if doc.memory_bytes() >= live_bytes {
            mark_freeze_blocked(compact_floor, wasm_bytes, *byte_len, self.revision);
            return false;
        }
        self.engine = Engine::Compact(doc);
        self.sync_gauge();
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
            Engine::Live { wasm, .. } => wasm.memory_bytes(),
            Engine::Plain(_) | Engine::Auto(_) | Engine::Compact(_) | Engine::Evicted | Engine::Faulted => {
                return false;
            }
        };
        let current = self.text();
        let fresh = init_engine(self.lang, &current);
        let shrunk = can_replace_compacted_live(&fresh, before_cap);
        if shrunk {
            self.engine = fresh;
            self.revision = self.revision.saturating_add(1);
            self.sync_gauge();
        }
        shrunk
    }

    pub fn lang(&self) -> Lang {
        self.lang
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Whether this session is temporarily running [`Engine::Auto`] as a web fallback for a
    /// dedicated language while `highlights.wasm` is loading or unavailable.
    #[inline]
    fn is_fallback_auto(&self) -> bool {
        matches!(self.engine, Engine::Auto(_))
            && self.lang != Lang::AUTO
            && self.lang != Lang::BLOOD
            && self.lang != Lang::PLAIN
    }

    /// Upgrades an open fallback [`Engine::Auto`] session to [`Engine::Live`] on browser
    /// `wasm32` once `highlights.wasm` finishes compiling and bumps
    /// [`crate::web_ready_generation`].
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    pub(super) fn maybe_upgrade_web_engine(&mut self) {
        if !self.is_fallback_auto() {
            return;
        }
        let ready_gen = crate::web_ready_generation();
        if ready_gen == 0 || ready_gen == self.web_gen_checked {
            return;
        }
        self.web_gen_checked = ready_gen;
        let current = self.text();
        let upgraded = init_engine(self.lang, &current);
        if matches!(upgraded, Engine::Live { .. }) {
            self.engine = upgraded;
            self.revision = self.revision.saturating_add(1);
            self.sync_gauge();
        }
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[inline]
    pub(super) fn maybe_upgrade_web_engine(&mut self) {}

    /// Cache key tag `(lexer_digest, lang, revision)`.
    ///
    /// Uses a distinct fallback digest when a dedicated language is temporarily running the
    /// [`Lang::AUTO`] fallback engine on browser `wasm32` so stamp-keyed host caches never
    /// conflate fallback tokens with dedicated lexer output.
    pub fn stamp(&self) -> SessionStamp {
        let lexer_digest = if self.is_fallback_auto() {
            types::FALLBACK_AUTO_DIGEST
        } else {
            LEXER_DIGEST
        };
        SessionStamp { lexer_digest, lang: self.lang, revision: self.revision }
    }

    pub fn phase(&self) -> SessionPhase {
        match &self.engine {
            Engine::Plain(_) | Engine::Compact(_) => SessionPhase::Ready,
            Engine::Auto(doc) => doc.phase(),
            Engine::Live { pending: None, .. } => SessionPhase::Ready,
            Engine::Live { pending: Some(c), .. } => {
                SessionPhase::Pending { next_line: c.next_line, mid_line: c.mid_line }
            }
            Engine::Evicted => SessionPhase::Evicted,
            Engine::Faulted => SessionPhase::Faulted,
        }
    }

    pub fn is_pending(&self) -> bool {
        match &self.engine {
            Engine::Auto(doc) => doc.is_pending(),
            Engine::Live { pending: Some(_), .. } => true,
            _ => false,
        }
    }

    pub fn next_pending_line(&self) -> Option<usize> {
        match &self.engine {
            Engine::Auto(doc) => doc.next_pending_line(),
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
            Engine::Auto(doc) => doc.line_count(),
            Engine::Live { line_count, .. } => *line_count,
            Engine::Compact(doc) => doc.line_count(),
            Engine::Evicted | Engine::Faulted => 0,
        }
    }

    /// Total UTF-8 byte length including original line terminators (`0` when evicted or faulted).
    pub fn byte_len(&self) -> usize {
        match &self.engine {
            Engine::Plain(doc) => doc.text.len(),
            Engine::Auto(doc) => doc.byte_len(),
            Engine::Live { byte_len, .. } => *byte_len,
            Engine::Compact(doc) => doc.byte_len(),
            Engine::Evicted | Engine::Faulted => 0,
        }
    }

    /// Total memory owned by this session in bytes (for bounded host caches and eviction,
    /// including browser-owned `WebAssembly.Memory` on `wasm32`).
    pub fn memory_bytes(&self) -> usize {
        match &self.engine {
            Engine::Plain(doc) => doc.memory_bytes(),
            Engine::Auto(doc) => doc.memory_bytes(),
            Engine::Live { wasm, .. } => size_of::<Wasm>() + wasm.memory_bytes(),
            Engine::Compact(doc) => doc.memory_bytes(),
            Engine::Evicted | Engine::Faulted => 0,
        }
    }

    /// Rust-allocator heap bytes owned by this session (excludes browser-owned `WebAssembly.Memory`
    /// on `wasm32` so `procwatch::Gauge::heap("rune.highlights")` only reports Rust-heap memory).
    pub fn rust_heap_bytes(&self) -> usize {
        match &self.engine {
            Engine::Plain(doc) => doc.memory_bytes(),
            Engine::Auto(doc) => doc.memory_bytes(),
            Engine::Live { wasm, .. } => size_of::<Wasm>() + wasm.rust_heap_bytes(),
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
        match &self.engine {
            Engine::Auto(doc) => doc.is_viewport_ready(vp_end),
            Engine::Live { pending: Some(c), .. } => c.next_line >= vp_end,
            Engine::Plain(_) | Engine::Compact(_) | Engine::Live { pending: None, .. } => true,
            Engine::Evicted | Engine::Faulted => false,
        }
    }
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

/// Returns `true` only when compaction produced a live engine strictly smaller than `before_cap`,
/// rejecting faulted, fallback, and non-shrinking rebuilds so a working live session is retained.
fn can_replace_compacted_live(fresh: &Engine, before_cap: usize) -> bool {
    matches!(fresh, Engine::Live { wasm, .. } if wasm.memory_bytes() < before_cap)
}

fn init_engine(lang: Lang, src: &str) -> Engine {
    if lang == Lang::PLAIN || lang.is_disabled() {
        return Engine::Plain(PlainDoc::new(src));
    }
    if src.len() > i32::MAX as usize {
        return Engine::Faulted;
    }
    if lang == Lang::AUTO {
        return Engine::Auto(AutoDoc::new(src));
    }
    if lang == Lang::BLOOD {
        return Engine::Auto(AutoDoc::new_blood(src));
    }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    let Some(wasm) = Wasm::try_new() else {
        return Engine::Auto(AutoDoc::new(src));
    };
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    let wasm = Wasm::new_patched();
    let mut wasm = Box::new(wasm);
    let initialized = catch_unwind(AssertUnwindSafe(|| {
        let len = src.len() as i32;
        let ptr = wasm.live_stage(len) as u32 as usize;
        if !src.is_empty() {
            wasm.write_staged(ptr, src.as_bytes());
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
                    cap: wasm.memory_bytes(),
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
