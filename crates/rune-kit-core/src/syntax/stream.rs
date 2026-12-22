//! Thread-local one-shot and streaming lexer cache backing [`Highlighter::builtin`](super::Highlighter::builtin).
//!
//! One-shot snippets reuse a single `rune_highlights::Highlighter` buffer to avoid allocating a
//! fresh linear-memory arena per small Markdown fence. Growing sources (such as streaming fenced
//! code blocks) promote into a bounded LRU of [`SyntaxSession`]s so each appended chunk tokenizes
//! and maps only its newly settled lines and unfinished tail.

mod lexers;

pub(super) use lexers::LEXERS;
#[cfg(test)]
pub(super) use lexers::Lexers;
pub(crate) use lexers::lex_uncached;

use std::ops::Range;
use std::rc::Rc;

use rune_highlights::{Lang, LineBytePos, LineEnding, LineStatus, SessionConfig, SessionEdit, Token};

use super::theme::paint_mask;
use super::{Highlight, MAX_TOKENS, Paint, SyntaxSession, SyntaxTheme, VerifiedSyntaxStream, kind};

pub(super) const MAX_STREAMS: usize = 4;
pub(super) const MAX_LAST: usize = 4;

/// Maximum retained bytes across concurrent streaming sessions (exact `SyntaxSession` linear
/// memory plus disjoint wrapper buffers).
pub(super) const STREAM_CACHE_BYTES: usize = 2 << 20;

/// Per-line highlight scratch threshold above which `shrink_to` hysteresis reclaims slack.
const LINE_SCRATCH_SHRINK_THRESHOLD: usize = 4096;

/// Minimum retained element/byte floor for 4× hysteresis shrinking of reusable stream buffers.
const STREAM_BUFFER_MIN_CAP: usize = 64;

/// Byte length of the head and tail sentinels kept inline on [`CachedStream`] for O(1) prefix
/// mismatch rejection in [`CachedStream::continues`].
const SETTLED_SENTINEL_LEN: usize = 64;

/// Chunk-boundary-independent 128-bit streaming byte hash (8 B/step) incrementally updated as
/// lines settle in [`CachedStream::flush_and_collect`].
#[derive(Clone, Copy)]
struct SettledPrefixHash {
    a: u64,
    b: u64,
    rem: [u8; 8],
    rem_len: u8,
}

impl SettledPrefixHash {
    const SEED_A: u64 = 0x9e37_79b9_7f4a_7c15;
    const SEED_B: u64 = 0xc2b2_ae3d_27d4_eb4f;
    const MUL_A: u64 = 0x517c_c1b7_2722_0a95;
    const MUL_B: u64 = 0x94d0_49bb_1331_11eb;

    #[inline]
    const fn new() -> Self {
        Self { a: Self::SEED_A, b: Self::SEED_B, rem: [0; 8], rem_len: 0 }
    }

    #[inline]
    fn mix(&mut self, w: u64) {
        self.a = (self.a.rotate_left(5) ^ w).wrapping_mul(Self::MUL_A);
        self.b = (self.b.rotate_right(11) ^ w.wrapping_mul(Self::MUL_A)).wrapping_mul(Self::MUL_B);
    }

    fn update(&mut self, mut bytes: &[u8]) {
        if self.rem_len > 0 {
            let have = self.rem_len as usize;
            let take = (8 - have).min(bytes.len());
            self.rem[have..have + take].copy_from_slice(&bytes[..take]);
            self.rem_len += take as u8;
            bytes = &bytes[take..];
            if self.rem_len == 8 {
                let w = u64::from_le_bytes(self.rem);
                self.mix(w);
                self.rem = [0; 8];
                self.rem_len = 0;
            }
        }
        let (chunks, tail) = bytes.as_chunks::<8>();
        for &c in chunks {
            self.mix(u64::from_le_bytes(c));
        }
        if !tail.is_empty() {
            self.rem[..tail.len()].copy_from_slice(tail);
            self.rem_len = tail.len() as u8;
        }
    }

    #[inline]
    fn finish(&self) -> (u64, u64) {
        let (mut a, mut b) = (self.a, self.b);
        if self.rem_len > 0 {
            let n = self.rem_len as usize;
            let mut pad = [0u8; 8];
            pad[..n].copy_from_slice(&self.rem[..n]);
            let w = u64::from_le_bytes(pad);
            a = (a.rotate_left(5) ^ w ^ (n as u64)).wrapping_mul(Self::MUL_A);
            b = (b.rotate_right(11) ^ w.wrapping_mul(Self::MUL_A) ^ ((n as u64) << 32)).wrapping_mul(Self::MUL_B);
        }
        a = (a ^ (a >> 33)).wrapping_mul(0xff51_afd7_ed55_8ccd);
        b = (b ^ (b >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        (a ^ (a >> 33), b ^ (b >> 27))
    }

    #[inline]
    fn matches(&self, bytes: &[u8]) -> bool {
        #[cfg(test)]
        PREFIX_HASH_CALLS.with(|c| c.set(c.get() + 1));
        let mut fresh = Self::new();
        fresh.update(bytes);
        fresh.finish() == self.finish()
    }
}

fn update_settled_sentinels(
    head: &mut [u8; SETTLED_SENTINEL_LEN],
    tail: &mut [u8; SETTLED_SENTINEL_LEN],
    start_off: usize,
    chunk: &[u8],
) {
    if chunk.is_empty() {
        return;
    }
    if start_off < SETTLED_SENTINEL_LEN {
        let take = (SETTLED_SENTINEL_LEN - start_off).min(chunk.len());
        head[start_off..start_off + take].copy_from_slice(&chunk[..take]);
    }
    let prev_tail = start_off.min(SETTLED_SENTINEL_LEN);
    if chunk.len() >= SETTLED_SENTINEL_LEN {
        tail.copy_from_slice(&chunk[chunk.len() - SETTLED_SENTINEL_LEN..]);
    } else if prev_tail + chunk.len() <= SETTLED_SENTINEL_LEN {
        tail[prev_tail..prev_tail + chunk.len()].copy_from_slice(chunk);
    } else {
        let keep = SETTLED_SENTINEL_LEN - chunk.len();
        let drop_left = prev_tail - keep;
        tail.copy_within(drop_left..prev_tail, 0);
        tail[keep..SETTLED_SENTINEL_LEN].copy_from_slice(chunk);
    }
}

#[inline]
fn shrink_vec_hysteresis<T>(vec: &mut Vec<T>, min_cap: usize) {
    let target = vec.len().saturating_mul(2).max(min_cap);
    if vec.capacity() > target.saturating_mul(2) {
        vec.shrink_to(target);
    }
}

#[cfg(test)]
thread_local! {
    pub(super) static MAPPED_TOKENS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static PREFIX_HASH_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Maps one-shot lexer runs into merged [`Highlight`]s up to [`MAX_TOKENS`], setting `capped` once
/// a non-mergeable token past [`MAX_TOKENS`] stops the scan.
pub(super) fn push_highlights(out: &mut Vec<Highlight>, capped: &mut bool, runs: &[(Range<usize>, Token)]) {
    if *capped || runs.is_empty() {
        return;
    }
    #[cfg(test)]
    let mut mapped = 0usize;
    for (r, token) in runs {
        #[cfg(test)]
        {
            mapped += 1;
        }
        let Some(k) = kind(*token) else { continue };
        if let Some((last, Paint::Kind(prev))) = out.last_mut()
            && last.end == r.start
            && *prev == k
        {
            last.end = r.end;
            continue;
        }
        if out.len() == MAX_TOKENS {
            *capped = true;
            break;
        }
        out.push((r.clone(), Paint::Kind(k)));
    }
    #[cfg(test)]
    MAPPED_TOKENS.with(|c| c.set(c.get() + mapped));
}

enum StreamSpanBuf {
    Full { spans: rune::SharedSpans, overflow_at: Option<usize>, rc: Option<Rc<[rune::Span]>> },
    Color { spans: rune::SharedSpans, scratch: Vec<rune::ColorSpan>, rc: Option<Rc<[rune::ColorSpan]>> },
}

impl StreamSpanBuf {
    fn clear(&mut self) {
        match self {
            Self::Full { spans, overflow_at, rc } => { spans.clear(); *overflow_at = None; *rc = None; }
            Self::Color { spans, scratch, rc } => { spans.clear(); scratch.clear(); *rc = None; }
        }
    }

    fn truncate(&mut self, len: usize) {
        match self {
            Self::Full { spans, overflow_at, rc } => {
                let cleared = overflow_at.is_some_and(|at| len <= at);
                if cleared { *overflow_at = None; }
                if len == 0 { spans.clear(); *rc = None; return; }
                let truncated = spans.truncate_certified(len);
                if cleared && spans.proof() == rune::text::SpanProof::UNCERTIFIED { spans.recertify_certified(); }
                if truncated || cleared { *rc = None; }
            }
            Self::Color { spans, rc, .. } => if spans.truncate_color(len) { *rc = None; },
        }
    }

    fn shrink_hysteresis(&mut self) {
        match self {
            Self::Full { spans, .. } => {
                let target = spans.len().saturating_mul(2).max(STREAM_BUFFER_MIN_CAP);
                if spans.as_certified_rc().is_some_and(|r| r.capacity() > target.saturating_mul(2)) {
                    spans.shrink_certified_vec(target);
                }
            }
            Self::Color { spans, scratch, .. } => {
                let target = spans.len().saturating_mul(2).max(STREAM_BUFFER_MIN_CAP);
                if spans.as_color_shared_vec().is_some_and(|r| r.capacity() > target.saturating_mul(2)) {
                    spans.shrink_color_vec(target);
                }
                shrink_vec_hysteresis(scratch, STREAM_BUFFER_MIN_CAP);
            }
        }
    }

    fn bytes(&self) -> usize {
        match self {
            Self::Full { spans, rc, .. } => {
                spans.as_certified_rc().map_or(0, |r| r.capacity()) * size_of::<rune::Span>()
                    + rc.as_ref().map_or(0, |r| size_of_val(r.as_ref()))
            }
            Self::Color { spans, scratch, rc } => {
                (spans.as_color_shared_vec().map_or(0, |r| r.capacity()) + scratch.capacity())
                    * size_of::<rune::ColorSpan>()
                    + rc.as_ref().map_or(0, |r| size_of_val(r.as_ref()))
            }
        }
    }
}

struct ThemedStreamSpans {
    theme: SyntaxTheme,
    offset: usize,
    buf: StreamSpanBuf,
}

/// One active streaming [`SyntaxSession`] paired with its already-mapped settled [`Highlight`]s,
/// so each appended chunk tokenizes and maps only newly settled lines and the unfinished tail.
pub(super) struct CachedStream {
    session: SyntaxSession,
    /// Settled highlights (`..settled`) followed by the last call's unfinished tail (`settled..`).
    pub(super) highlights: Vec<Highlight>,
    /// Reusable per-line buffer for [`SyntaxSession::line_highlights_into`].
    line_scratch: Vec<Highlight>,
    /// Complete `\n`-terminated lines already mapped into `highlights[..settled]`.
    settled_lines: usize,
    /// Byte offset right after the last settled `\n` (`0` before any line settles).
    settled_bytes: usize,
    /// Incremental 128-bit hash of the settled prefix `0..settled_bytes`.
    settled_hash: SettledPrefixHash,
    /// First `min(settled_bytes, 64)` bytes of the settled prefix for O(1) mismatch rejection.
    settled_head: [u8; SETTLED_SENTINEL_LEN],
    /// Last `min(settled_bytes, 64)` bytes of the settled prefix for O(1) mismatch rejection.
    settled_tail: [u8; SETTLED_SENTINEL_LEN],
    /// How many entries of `highlights` belong to settled lines.
    settled: usize,
    /// Bitmask of [`Paint::Kind`] bits present in `highlights[..settled]`.
    settled_syntax_mask: u32,
    /// Bitmask of [`Paint::Kind`] bits present in all of `highlights` (settled and tail).
    syntax_mask: u32,
    /// Whether `highlights[..settled]` already hit `MAX_TOKENS` and broke.
    capped: bool,
    /// Cached `Rc<[Highlight]>` for the current `highlights`, reused when nothing changed.
    rc: Option<Rc<[Highlight]>>,
    /// Incrementally converted themed [`rune::text::CertifiedSpans`] up to the certified frontier.
    themed: Option<ThemedStreamSpans>,
    /// Verified append-only identity for the current prefix when supplied by the caller; cleared
    /// whenever an unverified call touches this stream.
    verified: Option<VerifiedSyntaxStream>,
    /// Byte length of the most recent `code` slice applied to this stream.
    last_len: usize,
    /// The `rune::commit_generation()` when this stream was last used.
    commit: u64,
    /// Consecutive [`lexers::Lexers::trim_unused`] ticks elapsed without this stream being accessed or
    /// extended; reset to `0` on access, reset, or extension.
    idle_trims: u8,
    #[cfg(test)]
    pub(super) fault_on_next_update: bool,
    #[cfg(test)]
    faulted_for_test: bool,
}

impl CachedStream {
    pub(super) fn from_code(lang: Lang, code: &str) -> Self {
        let mut cs = Self {
            // Input is already capped to `MAX_SOURCE` (128 KiB), so disable the per-line cap to
            // match one-shot highlighting on single lines between 20 KiB and 128 KiB.
            session: SyntaxSession::with_config(
                Some(lang.name()),
                code,
                SessionConfig::new().with_max_line_bytes(None),
            ),
            highlights: Vec::new(),
            line_scratch: Vec::new(),
            settled_lines: 0,
            settled_bytes: 0,
            settled_hash: SettledPrefixHash::new(),
            settled_head: [0; SETTLED_SENTINEL_LEN],
            settled_tail: [0; SETTLED_SENTINEL_LEN],
            settled: 0,
            settled_syntax_mask: 0,
            syntax_mask: 0,
            capped: false,
            rc: None,
            themed: None,
            verified: None,
            last_len: code.len(),
            commit: rune::commit_generation(),
            idle_trims: 0,
            #[cfg(test)]
            fault_on_next_update: false,
            #[cfg(test)]
            faulted_for_test: false,
        };
        cs.flush_and_collect(code);
        cs
    }

    fn clear_settled(&mut self) {
        self.highlights.clear();
        self.settled_lines = 0;
        self.settled_bytes = 0;
        self.settled_hash = SettledPrefixHash::new();
        self.settled_head = [0; SETTLED_SENTINEL_LEN];
        self.settled_tail = [0; SETTLED_SENTINEL_LEN];
        self.settled = 0;
        self.settled_syntax_mask = 0;
        self.syntax_mask = 0;
        self.capped = false;
        self.verified = None;
        if let Some(t) = &mut self.themed {
            t.buf.clear();
        }
    }

    #[inline]
    fn sentinels_match(&self, code: &str) -> bool {
        if self.settled_bytes == 0 || code.len() < self.settled_bytes || self.is_faulted() {
            return false;
        }
        let prefix = &code.as_bytes()[..self.settled_bytes];
        let n = self.settled_bytes.min(SETTLED_SENTINEL_LEN);
        prefix[..n] == self.settled_head[..n] && prefix[self.settled_bytes - n..] == self.settled_tail[..n]
    }

    pub(super) fn continues_verified(&mut self, code: &str, key: VerifiedSyntaxStream) -> bool {
        let matched = self.verified == Some(key) && code.len() >= self.last_len && self.sentinels_match(code);
        #[cfg(debug_assertions)]
        if matched {
            assert!(self.continues_slow(code));
        }
        matched
    }

    pub(super) fn continues(&mut self, code: &str) -> bool {
        if self.settled_bytes == 0 || code.len() < self.settled_bytes || self.is_faulted() {
            return false;
        }
        let matched = self.sentinels_match(code) && self.settled_hash.matches(&code.as_bytes()[..self.settled_bytes]);
        #[cfg(debug_assertions)]
        assert_eq!(matched, self.continues_slow(code));
        matched
    }

    #[cfg(debug_assertions)]
    fn continues_slow(&mut self, code: &str) -> bool {
        let mut pos = 0usize;
        for line in 0..self.settled_lines {
            let Some(text) = self.session.line_text(line) else { return false };
            if !code[pos..].starts_with(text) {
                return false;
            }
            pos += text.len();
            let Some(ending) = self.session.line_ending(line) else { return false };
            let end_str = ending.as_str();
            if !code[pos..].starts_with(end_str) {
                return false;
            }
            pos += end_str.len();
        }
        pos == self.settled_bytes
    }

    fn matches_unsettled(&mut self, tail: &str) -> bool {
        let lc = self.session.line_count();
        let mut pos = 0usize;
        for line in self.settled_lines..lc {
            let Some(text) = self.session.line_text(line) else { return false };
            if !tail[pos..].starts_with(text) {
                return false;
            }
            pos += text.len();
            let Some(ending) = self.session.line_ending(line) else { return false };
            let end_str = ending.as_str();
            if !tail[pos..].starts_with(end_str) {
                return false;
            }
            pos += end_str.len();
        }
        pos == tail.len()
    }

    fn reset(&mut self, code: &str) {
        self.commit = rune::commit_generation();
        self.idle_trims = 0;
        self.verified = None;
        self.last_len = code.len();
        self.session.reset(code);
        self.clear_settled();
        self.rc = None;
        self.flush_and_collect(code);
        shrink_vec_hysteresis(&mut self.highlights, STREAM_BUFFER_MIN_CAP);
        if let Some(t) = &mut self.themed {
            t.buf.shrink_hysteresis();
        }
        if self.line_scratch.capacity() > LINE_SCRATCH_SHRINK_THRESHOLD {
            self.line_scratch = Vec::new();
        }
    }

    fn update_continuing(&mut self, code: &str) {
        self.commit = rune::commit_generation();
        self.idle_trims = 0;
        self.verified = None;
        self.last_len = code.len();
        // Once settled lines already hit MAX_TOKENS and broke, any extension of that prefix
        // yields the exact same highlights without lexing or mapping more tokens.
        if self.capped {
            return;
        }
        if self.session.byte_len() == code.len() && self.matches_unsettled(&code[self.settled_bytes..]) {
            return;
        }
        let last_line = self.session.line_count().saturating_sub(1);
        let last_len = self.session.line_text(last_line).map_or(0, str::len);
        let edit = SessionEdit::from_line_bytes(
            LineBytePos::new(self.settled_lines, 0),
            LineBytePos::new(last_line, last_len),
            &code[self.settled_bytes..],
        );
        match self.session.apply_edit(edit) {
            Ok(report) if !report.next_pending_line.is_some_and(|n| n < self.settled_lines) => {
                self.highlights.truncate(self.settled);
                self.syntax_mask = self.settled_syntax_mask;
                if let Some(t) = &mut self.themed {
                    t.buf.truncate(self.settled);
                }
            }
            Ok(_) => self.clear_settled(),
            Err(_) => {
                self.session.reset(code);
                self.clear_settled();
            }
        }
        self.rc = None;
        self.flush_and_collect(code);
    }

    #[cfg(test)]
    pub(super) fn update(&mut self, code: &str) {
        if self.continues(code) {
            self.update_continuing(code);
        } else {
            self.reset(code);
        }
    }

    #[inline]
    pub(super) fn is_faulted(&self) -> bool {
        #[cfg(test)]
        if self.faulted_for_test {
            return true;
        }
        self.session.is_faulted()
    }

    fn flush_and_collect(&mut self, code: &str) {
        let _ = self.session.flush();
        #[cfg(test)]
        if std::mem::take(&mut self.fault_on_next_update) {
            self.faulted_for_test = true;
        }
        if self.is_faulted() {
            self.clear_settled();
            return;
        }
        let target_settled = code.rfind('\n').map_or(0, |i| i + 1);
        let lc = self.session.line_count();
        let mut line = self.settled_lines;
        let mut off = self.settled_bytes;
        while off < target_settled && line < lc {
            let line_len = if let Some(text) = self.session.line_text(line) {
                let bytes = text.as_bytes();
                self.settled_hash.update(bytes);
                update_settled_sentinels(&mut self.settled_head, &mut self.settled_tail, off, bytes);
                bytes.len()
            } else {
                0
            };
            let end_len = if let Some(ending) = self.session.line_ending(line) {
                let bytes = ending.as_str().as_bytes();
                self.settled_hash.update(bytes);
                update_settled_sentinels(&mut self.settled_head, &mut self.settled_tail, off + line_len, bytes);
                bytes.len()
            } else {
                0
            };
            let kept_going = self.push_session_line(line, off, true);
            off += line_len + end_len;
            line += 1;
            if !kept_going {
                break;
            }
        }
        self.settled_lines = line;
        self.settled_bytes = off;
        self.settled = self.highlights.len();
        self.settled_syntax_mask = self.syntax_mask;
        while !self.capped && off < code.len() && line < lc {
            let line_len = self.session.line_text(line).map_or(0, str::len);
            let end_len = self.session.line_ending(line).map_or(0, LineEnding::len_bytes);
            if !self.push_session_line(line, off, false) {
                break;
            }
            off += line_len + end_len;
            line += 1;
        }
    }

    fn push_session_line(&mut self, line: usize, offset: usize, track_cap: bool) -> bool {
        let Some(status) = self.session.line_highlights_into(line, &mut self.line_scratch) else {
            return false;
        };
        if status != LineStatus::Ready || self.line_scratch.is_empty() {
            return true;
        }
        #[cfg(test)]
        MAPPED_TOKENS.with(|c| c.set(c.get() + self.line_scratch.len()));
        let mut ok = true;
        for (r, paint) in &self.line_scratch {
            if self.highlights.len() == MAX_TOKENS {
                if track_cap {
                    self.capped = true;
                }
                ok = false;
                break;
            }
            self.highlights.push((r.start + offset..r.end + offset, *paint));
            self.syntax_mask |= paint_mask(*paint);
        }
        let used = self.line_scratch.len();
        let cap = self.line_scratch.capacity();
        if cap > LINE_SCRATCH_SHRINK_THRESHOLD && used.saturating_mul(4) < cap {
            self.line_scratch.clear();
            self.line_scratch.shrink_to(used.saturating_mul(2).max(LINE_SCRATCH_SHRINK_THRESHOLD));
        }
        ok
    }

    /// Freezes this settled streaming session into compact storage, immediately dropping its live
    /// `WebAssembly.Instance` while keeping future edits transparently re-hydratable.
    pub(super) fn freeze_if_ready(&mut self) -> bool {
        self.session.freeze_if_ready()
    }

    /// Soft-trims temporary scratch and oversized slack while preserving settled streaming state
    /// and the certified span frontier.
    fn trim_scratch(&mut self) {
        self.session.shrink_scratch();
        if self.line_scratch.capacity() > 0 {
            self.line_scratch = Vec::new();
        }
        shrink_vec_hysteresis(&mut self.highlights, STREAM_BUFFER_MIN_CAP);
        if let Some(t) = &mut self.themed {
            t.buf.shrink_hysteresis();
        }
    }

    fn rc(&mut self) -> Rc<[Highlight]> {
        self.rc.get_or_insert_with(|| Rc::from(self.highlights.as_slice())).clone()
    }

    fn ensure_full_spans(&mut self, theme: &SyntaxTheme, offset: usize) -> (&rune::SharedSpans, bool, &mut Option<Rc<[rune::Span]>>) {
        if !self.themed.as_ref().is_some_and(|t| t.theme == *theme && t.offset == offset && matches!(t.buf, StreamSpanBuf::Full { .. })) {
            self.themed = Some(ThemedStreamSpans {
                theme: *theme,
                offset,
                buf: StreamSpanBuf::Full { spans: rune::SharedSpans::EMPTY, overflow_at: None, rc: None },
            });
        }
        let Some(slot) = self.themed.as_mut() else { unreachable!() };
        let StreamSpanBuf::Full { spans, overflow_at, rc } = &mut slot.buf else { unreachable!() };
        if spans.len() > self.highlights.len() { spans.clear(); *overflow_at = None; *rc = None; }
        let from = spans.len();
        if from < self.highlights.len() && overflow_at.is_none() {
            let tail = &self.highlights[from..];
            if spans.is_empty() {
                let mut cert = rune::text::CertifiedSpans::with_capacity(self.highlights.len());
                theme.append_certified_spans(tail, offset, &mut cert);
                if cert.len() < self.highlights.len() && cert.proof() == rune::text::SpanProof::UNCERTIFIED {
                    *overflow_at = Some(cert.len());
                }
                *spans = rune::SharedSpans::from_certified_rc(Rc::new(cert));
            } else {
                let mut overflowed = false;
                spans.extend_certified_with(tail.len(), |push| {
                    rune::text::record_spans_converted(tail.len());
                    for (r, p) in tail {
                        let (Some(start), Some(end)) = (
                            r.start.checked_add(offset).and_then(|v| u32::try_from(v).ok()),
                            r.end.checked_add(offset).and_then(|v| u32::try_from(v).ok()),
                        ) else { overflowed = true; return true; };
                        let mut sp = rune::Span::new(start as usize, end as usize);
                        sp.color = Some(theme.paint(*p));
                        if let Paint::Kind(k) = p { sp.weight = theme.weight(*k); }
                        push(sp);
                    }
                    false
                });
                if overflowed { *overflow_at = Some(spans.len()); }
            }
            *rc = None;
        }
        let used = spans.len();
        if spans.as_certified_rc().is_some_and(|r| r.capacity() > LINE_SCRATCH_SHRINK_THRESHOLD && used.saturating_mul(4) < r.capacity()) {
            spans.shrink_certified_vec(used.saturating_mul(2).max(LINE_SCRATCH_SHRINK_THRESHOLD));
        }
        (spans, overflow_at.is_some(), rc)
    }

    fn certified_spans(&mut self, theme: &SyntaxTheme, offset: usize) -> rune::text::CertifiedSpans {
        let (spans, invalidated, _) = self.ensure_full_spans(theme, offset);
        if let Some(r) = spans.as_certified_rc() { return (**r).clone(); }
        let mut out = rune::text::CertifiedSpans::new();
        if invalidated { out.invalidate_proof(); }
        out
    }

    #[cfg(feature = "markdown")]
    fn shared_spans(&mut self, theme: &SyntaxTheme, offset: usize) -> rune::SharedSpans {
        if let Some((spans, _)) = self.ensure_color_spans(theme, offset) { return spans.clone(); }
        self.ensure_full_spans(theme, offset).0.clone()
    }

    #[cfg(test)]
    fn themed_spans(&mut self, theme: &SyntaxTheme, offset: usize) -> super::ThemedSpans {
        if let Some((spans, rc)) = self.ensure_color_spans(theme, offset) {
            return super::ThemedSpans::Color(rc.get_or_insert_with(|| Rc::from(spans.as_color_spans().unwrap_or(&[]))).clone());
        }
        let (spans, _, rc) = self.ensure_full_spans(theme, offset);
        super::ThemedSpans::Full(rc.get_or_insert_with(|| Rc::from(spans.as_slice())).clone())
    }

    fn ensure_color_spans(&mut self, theme: &SyntaxTheme, offset: usize) -> Option<(&rune::SharedSpans, &mut Option<Rc<[rune::ColorSpan]>>)> {
        if (theme.weight_mask() & self.syntax_mask) != 0 { return None; }
        if !self.themed.as_ref().is_some_and(|t| t.theme == *theme && t.offset == offset && matches!(t.buf, StreamSpanBuf::Color { .. })) {
            self.themed = Some(ThemedStreamSpans {
                theme: *theme,
                offset,
                buf: StreamSpanBuf::Color { spans: rune::SharedSpans::EMPTY, scratch: Vec::new(), rc: None },
            });
        }
        let Some(slot) = self.themed.as_mut() else { unreachable!() };
        let StreamSpanBuf::Color { spans, scratch, rc } = &mut slot.buf else { unreachable!() };
        if spans.len() > self.highlights.len() { spans.clear(); *rc = None; }
        let from = spans.len();
        if from < self.highlights.len() {
            let tail = &self.highlights[from..];
            if spans.is_empty() {
                let mut out = Vec::with_capacity(self.highlights.len());
                theme.append_color_spans(tail, offset, &mut out);
                *spans = rune::SharedSpans::from_color_vec(out);
            } else {
                scratch.clear();
                theme.append_color_spans(tail, offset, scratch);
                if !spans.append_color_slice(scratch) {
                    let mut all = spans.as_color_spans().unwrap_or(&[]).to_vec();
                    all.extend_from_slice(scratch);
                    *spans = rune::SharedSpans::from_color_vec(all);
                }
                scratch.clear();
                if scratch.capacity() > LINE_SCRATCH_SHRINK_THRESHOLD { *scratch = Vec::new(); }
            }
            *rc = None;
        }
        let used = spans.len();
        if spans.as_color_shared_vec().is_some_and(|r| r.capacity() > LINE_SCRATCH_SHRINK_THRESHOLD && used.saturating_mul(4) < r.capacity()) {
            spans.shrink_color_vec(used.saturating_mul(2).max(LINE_SCRATCH_SHRINK_THRESHOLD));
        }
        Some((spans, rc))
    }

    fn color_spans(&mut self, theme: &SyntaxTheme, offset: usize) -> Option<Rc<[rune::ColorSpan]>> {
        let (spans, rc) = self.ensure_color_spans(theme, offset)?;
        Some(rc.get_or_insert_with(|| Rc::from(spans.as_color_spans().unwrap_or(&[]))).clone())
    }

    #[cfg(test)]
    pub(super) fn lang(&self) -> Lang {
        self.session.inner().lang()
    }

    /// Disjoint wrapper heap bytes not already leased by `self.session` on [`super::SYNTAX_GAUGE`].
    pub(super) fn extra_bytes(&self) -> usize {
        let rc_bytes = self.rc.as_ref().map_or(0, |r| size_of_val(r.as_ref()));
        let themed_bytes = self.themed.as_ref().map_or(0, |t| t.buf.bytes());
        (self.highlights.capacity() + self.line_scratch.capacity()) * size_of::<Highlight>() + rc_bytes + themed_bytes
    }

    fn bytes(&self) -> usize {
        self.session.memory_bytes() + self.extra_bytes()
    }
}
