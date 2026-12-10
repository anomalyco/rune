//! Thread-local one-shot and streaming lexer cache backing [`Highlighter::builtin`](super::Highlighter::builtin).
//!
//! One-shot snippets reuse a single `rune_highlights::Highlighter` buffer to avoid allocating a
//! fresh linear-memory arena per small Markdown fence. Growing sources (such as streaming fenced
//! code blocks) promote into a bounded LRU of [`SyntaxSession`]s so each appended chunk tokenizes
//! and maps only its newly settled lines and unfinished tail.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use rune_highlights::{Lang, LineBytePos, LineEnding, LineStatus, SessionConfig, SessionEdit, Token};

use super::{Highlight, MAX_TOKENS, Paint, SYNTAX_GAUGE, SyntaxSession, SyntaxTheme, kind, rest_syntax_cache};

pub(super) const MAX_STREAMS: usize = 4;
pub(super) const MAX_LAST: usize = 4;

/// Maximum retained bytes across concurrent streaming sessions (exact `SyntaxSession` linear
/// memory plus disjoint wrapper buffers).
pub(super) const STREAM_CACHE_BYTES: usize = 2 << 20;

/// Commits an idle streaming session stays cached during sustained drawing before active eviction
/// once retained stream state exceeds half of [`STREAM_CACHE_BYTES`].
const STREAM_STALE_COMMITS: u64 = 1024;

/// Consecutive [`Lexers::trim_unused`] ticks an untouched, non-live streaming session may stay
/// cached before eviction (live sibling commits remain preserved until `Lexers::rest` or commit
/// advance).
const STREAM_MAX_IDLE_TRIMS: u8 = 2;

/// Per-line highlight scratch threshold above which `shrink_to` hysteresis reclaims slack.
const LINE_SCRATCH_SHRINK_THRESHOLD: usize = 4096;

/// Minimum retained element/byte floor for 4× hysteresis shrinking of reusable stream buffers.
const STREAM_BUFFER_MIN_CAP: usize = 64;

#[inline]
fn shrink_vec_hysteresis<T>(vec: &mut Vec<T>, min_cap: usize) {
    let target = vec.len().saturating_mul(2).max(min_cap);
    if vec.capacity() > target.saturating_mul(2) {
        vec.shrink_to(target);
    }
}

#[inline]
fn shrink_string_hysteresis(s: &mut String, min_cap: usize) {
    let target = s.len().saturating_mul(2).max(min_cap);
    if s.capacity() > target.saturating_mul(2) {
        s.shrink_to(target);
    }
}

#[cfg(test)]
thread_local! {
    pub(super) static MAPPED_TOKENS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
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
    Full(rune::text::CertifiedSpans),
    Color { spans: Vec<rune::ColorSpan>, rc: Option<Rc<[rune::ColorSpan]>> },
}

impl StreamSpanBuf {
    fn clear(&mut self) {
        match self {
            Self::Full(s) => s.clear(),
            Self::Color { spans, rc } => { spans.clear(); *rc = None; }
        }
    }

    fn truncate(&mut self, len: usize) {
        match self {
            Self::Full(s) => s.truncate(len),
            Self::Color { spans, rc } if len < spans.len() => { spans.truncate(len); *rc = None; }
            Self::Color { .. } => {}
        }
    }

    fn shrink_hysteresis(&mut self) {
        match self {
            Self::Full(s) => {
                let target = s.len().saturating_mul(2).max(STREAM_BUFFER_MIN_CAP);
                if s.capacity() > target.saturating_mul(2) { s.shrink_to(target); }
            }
            Self::Color { spans, .. } => shrink_vec_hysteresis(spans, STREAM_BUFFER_MIN_CAP),
        }
    }

    fn bytes(&self) -> usize {
        match self {
            Self::Full(s) => s.capacity() * size_of::<rune::Span>(),
            Self::Color { spans, rc } => {
                spans.capacity() * size_of::<rune::ColorSpan>() + rc.as_ref().map_or(0, |r| size_of_val(r.as_ref()))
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
    /// How many entries of `highlights` belong to settled lines.
    settled: usize,
    /// Whether `highlights[..settled]` already hit `MAX_TOKENS` and broke.
    capped: bool,
    /// Cached `Rc<[Highlight]>` for the current `highlights`, reused when nothing changed.
    rc: Option<Rc<[Highlight]>>,
    /// Incrementally converted themed [`rune::text::CertifiedSpans`] up to the certified frontier.
    themed: Option<ThemedStreamSpans>,
    /// The `rune::commit_generation()` when this stream was last used.
    commit: u64,
    /// Consecutive [`Lexers::trim_unused`] ticks elapsed without this stream being accessed or
    /// extended; reset to `0` on access, reset, or extension.
    idle_trims: u8,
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
            settled: 0,
            capped: false,
            rc: None,
            themed: None,
            commit: rune::commit_generation(),
            idle_trims: 0,
        };
        cs.flush_and_collect(code);
        cs
    }

    fn clear_settled(&mut self) {
        self.highlights.clear();
        self.settled_lines = 0;
        self.settled_bytes = 0;
        self.settled = 0;
        self.capped = false;
        if let Some(t) = &mut self.themed {
            t.buf.clear();
        }
    }

    fn continues(&mut self, code: &str) -> bool {
        if self.settled_bytes == 0 || code.len() < self.settled_bytes || self.session.is_faulted() {
            return false;
        }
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

    fn flush_and_collect(&mut self, code: &str) {
        let _ = self.session.flush();
        if self.session.is_faulted() {
            self.clear_settled();
            return;
        }
        let target_settled = code.rfind('\n').map_or(0, |i| i + 1);
        let lc = self.session.line_count();
        let mut line = self.settled_lines;
        let mut off = self.settled_bytes;
        while off < target_settled && line < lc {
            let line_len = self.session.line_text(line).map_or(0, str::len);
            let end_len = self.session.line_ending(line).map_or(0, LineEnding::len_bytes);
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
        }
        let used = self.line_scratch.len();
        let cap = self.line_scratch.capacity();
        if cap > LINE_SCRATCH_SHRINK_THRESHOLD && used.saturating_mul(4) < cap {
            self.line_scratch.clear();
            self.line_scratch.shrink_to(used.saturating_mul(2).max(LINE_SCRATCH_SHRINK_THRESHOLD));
        }
        ok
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

    fn certified_spans(&mut self, theme: &SyntaxTheme, offset: usize) -> rune::text::CertifiedSpans {
        let slot = match &mut self.themed {
            Some(t) if t.theme == *theme && t.offset == offset && matches!(t.buf, StreamSpanBuf::Full(_)) => t,
            slot => slot.insert(ThemedStreamSpans {
                theme: *theme,
                offset,
                buf: StreamSpanBuf::Full(rune::text::CertifiedSpans::with_capacity(self.highlights.len())),
            }),
        };
        let StreamSpanBuf::Full(spans) = &mut slot.buf else { unreachable!() };
        if spans.len() > self.highlights.len() {
            spans.clear();
        }
        let from = spans.len();
        if from < self.highlights.len() {
            theme.append_certified_spans(&self.highlights[from..], offset, spans);
        }
        let used = spans.len();
        let cap = spans.capacity();
        if cap > LINE_SCRATCH_SHRINK_THRESHOLD && used.saturating_mul(4) < cap {
            spans.shrink_to(used.saturating_mul(2).max(LINE_SCRATCH_SHRINK_THRESHOLD));
        }
        spans.clone()
    }

    fn color_spans(&mut self, theme: &SyntaxTheme, offset: usize) -> Rc<[rune::ColorSpan]> {
        let slot = match &mut self.themed {
            Some(t) if t.theme == *theme && t.offset == offset && matches!(t.buf, StreamSpanBuf::Color { .. }) => t,
            slot => slot.insert(ThemedStreamSpans {
                theme: *theme,
                offset,
                buf: StreamSpanBuf::Color { spans: Vec::with_capacity(self.highlights.len()), rc: None },
            }),
        };
        let StreamSpanBuf::Color { spans, rc } = &mut slot.buf else { unreachable!() };
        if spans.len() > self.highlights.len() { spans.clear(); *rc = None; }
        let from = spans.len();
        if from < self.highlights.len() {
            theme.append_color_spans(&self.highlights[from..], offset, spans);
            *rc = None;
        }
        let (used, cap) = (spans.len(), spans.capacity());
        if cap > LINE_SCRATCH_SHRINK_THRESHOLD && used.saturating_mul(4) < cap {
            spans.shrink_to(used.saturating_mul(2).max(LINE_SCRATCH_SHRINK_THRESHOLD));
        }
        rc.get_or_insert_with(|| Rc::from(spans.as_slice())).clone()
    }

    #[cfg(test)]
    pub(super) fn lang(&self) -> Lang {
        self.session.inner().lang()
    }

    /// Disjoint wrapper heap bytes not already leased by `self.session` on [`SYNTAX_GAUGE`].
    pub(super) fn extra_bytes(&self) -> usize {
        let rc_bytes = self.rc.as_ref().map_or(0, |r| size_of_val(r.as_ref()));
        let themed_bytes = self.themed.as_ref().map_or(0, |t| t.buf.bytes());
        (self.highlights.capacity() + self.line_scratch.capacity()) * size_of::<Highlight>() + rc_bytes + themed_bytes
    }

    fn bytes(&self) -> usize {
        self.session.memory_bytes() + self.extra_bytes()
    }
}

thread_local! {
    // Pure font-independent syntax lexers shared across windows; rested once all runtimes rest.
    pub(super) static LEXERS: RefCell<Lexers> = {
        rune::register_thread_rest_hook(rest_syntax_cache);
        rune::register_thread_trim_hook(super::trim_unused);
        RefCell::new(Lexers::default())
    };
}

/// The thread's lexers: one reusable one-shot lexer for small stateless snippets, and a small LRU
/// of [`SyntaxSession`]-backed [`CachedStream`]s for growing sources (streaming code blocks).
pub(super) struct Lexers {
    pub(super) whole: rune_highlights::Highlighter,
    /// Active streaming sources (MRU at the back), bounded by `MAX_STREAMS` and `STREAM_CACHE_BYTES`.
    pub(super) streams: Vec<CachedStream>,
    /// Recent whole sources (MRU at the back), to spot ones that grow into streams.
    pub(super) last: Vec<(Lang, String)>,
    /// Last single-line streaming prefix (no `\n`), reused across unchanged mid-line redraws.
    pub(super) single_line: Option<(Lang, String, Rc<[Highlight]>)>,
    /// Tracks disjoint lexer memory (`whole` linear memory + `extra_bytes` + `last` + `single_line`);
    /// each `SyntaxSession` owns its own `procwatch::Lease` on [`SYNTAX_GAUGE`].
    pub(super) gauge: procwatch::Lease,
}

impl Default for Lexers {
    fn default() -> Self {
        Self {
            whole: rune_highlights::Highlighter::default(),
            streams: Vec::new(),
            last: Vec::new(),
            single_line: None,
            gauge: procwatch::Lease::empty(&SYNTAX_GAUGE),
        }
    }
}

impl Lexers {
    fn find_stream(&mut self, lang: Lang, code: &str) -> Option<usize> {
        let mut best: Option<(usize, usize)> = None;
        for (i, s) in self.streams.iter_mut().enumerate() {
            if s.session.inner().lang() == lang && s.continues(code) {
                let len = s.settled_bytes;
                if best.is_none_or(|(bi, bl)| (len, i) > (bl, bi)) {
                    best = Some((i, len));
                }
            }
        }
        let (i, _) = best?;
        let back = self.streams.len() - 1;
        if i != back {
            self.streams[i..].rotate_left(1);
        }
        self.streams[back].idle_trims = 0;
        Some(back)
    }

    fn remember_last(&mut self, lang: Lang, code: &str) {
        if let Some(i) = self
            .last
            .iter()
            .enumerate()
            .filter(|(_, (l, prev))| *l == lang && code.starts_with(prev.as_str()))
            .max_by_key(|(i, (_, prev))| (prev.len(), *i))
            .map(|(i, _)| i)
        {
            let back = self.last.len() - 1;
            if i != back {
                self.last[i..].rotate_left(1);
            }
            let slot = &mut self.last[back].1;
            if code.len() > slot.len() {
                slot.push_str(&code[slot.len()..]);
            }
            self.sync_gauge();
            return;
        }
        if self.last.len() >= MAX_LAST {
            self.last.rotate_left(1);
            if let Some(back) = self.last.last_mut() {
                back.0 = lang;
                back.1.clear();
                back.1.push_str(code);
                if back.1.capacity() > 4096 && back.1.capacity() > code.len().saturating_mul(4) {
                    back.1.shrink_to_fit();
                }
            }
        } else {
            self.last.push((lang, code.to_owned()));
        }
        self.sync_gauge();
    }

    pub(super) fn stream_bytes(&self) -> usize {
        self.streams.iter().map(CachedStream::bytes).sum()
    }

    pub(super) fn single_line_bytes(&self) -> usize {
        self.single_line.as_ref().map_or(0, |(_, s, r)| s.capacity() + size_of_val(r.as_ref()))
    }

    fn sync_gauge(&mut self) {
        if !procwatch::gauges_enabled() {
            return;
        }
        let whole = self.whole.heap_bytes();
        let extra: usize = self.streams.iter().map(CachedStream::extra_bytes).sum();
        let last: usize = self.last.iter().map(|(_, s)| s.capacity()).sum();
        self.gauge.set(whole.saturating_add(extra).saturating_add(last).saturating_add(self.single_line_bytes()));
    }

    fn evict_streams(&mut self) {
        let now = rune::commit_generation();
        if now > 0 && self.stream_bytes() > STREAM_CACHE_BYTES / 2 {
            self.streams.retain(|s| {
                s.commit == 0
                    || now.saturating_sub(s.commit) <= STREAM_STALE_COMMITS
                    || rune::is_live_commit(s.commit)
            });
        }
        let mut bytes = self.stream_bytes();
        let mut evict_n = 0usize;
        while self.streams.len() - evict_n > MAX_STREAMS
            || (self.streams.len() - evict_n > 1 && bytes > STREAM_CACHE_BYTES)
        {
            bytes = bytes.saturating_sub(self.streams[evict_n].bytes());
            evict_n += 1;
        }
        if evict_n > 0 {
            self.streams.drain(..evict_n);
        }
        self.sync_gauge();
    }

    pub(super) fn highlights_rc(&mut self, lang: Lang, code: &str) -> Rc<[Highlight]> {
        // 1. Existing stream that continues `code` (longest settled prefix wins; ties go to MRU).
        if let Some(i) = self.find_stream(lang, code) {
            self.streams[i].update_continuing(code);
            let out = self.streams[i].rc();
            self.evict_streams();
            return out;
        }
        // 2. Recent whole source strictly extended with at least one finished line: promote once.
        if code.contains('\n')
            && let Some(i) = self
                .last
                .iter()
                .enumerate()
                .filter(|(_, (l, prev))| *l == lang && code.len() > prev.len() && code.starts_with(prev.as_str()))
                .max_by_key(|(i, (_, prev))| (prev.len(), *i))
                .map(|(i, _)| i)
        {
            self.last.remove(i);
            let mut cs = CachedStream::from_code(lang, code);
            let out = cs.rc();
            self.streams.push(cs);
            self.evict_streams();
            return out;
        }
        // 3. One-shot snippet: reuse single Wasm buffer and remember to spot growth next call.
        let tokens = self.whole.highlight(lang, code);
        self.remember_last(lang, code);
        let mut out = Vec::with_capacity(tokens.len().min(MAX_TOKENS));
        let mut capped = false;
        push_highlights(&mut out, &mut capped, &tokens);
        out.into()
    }

    /// Highlights a live, still-growing code prefix through [`CachedStream`] without inserting
    /// superseded prefixes into [`super::CACHE`].
    pub(super) fn highlights_streaming_rc(&mut self, lang: Lang, code: &str) -> Rc<[Highlight]> {
        if let Some(i) = self.find_stream(lang, code) {
            self.streams[i].update_continuing(code);
            let out = self.streams[i].rc();
            self.evict_streams();
            return out;
        }
        if code.contains('\n') {
            self.last.retain(|(l, prev)| !(*l == lang && code.starts_with(prev.as_str())));
            if self.single_line.as_ref().is_some_and(|(l, prev, _)| *l == lang && code.starts_with(prev.as_str())) {
                self.single_line = None;
            }
            let out = if let Some(i) = self.streams.iter().position(|s| s.session.inner().lang() == lang).filter(|&i| {
                self.streams.len() >= MAX_STREAMS
                    || self.stream_bytes().saturating_add(self.streams[i].bytes()) > STREAM_CACHE_BYTES
            }) {
                let back = self.streams.len() - 1;
                if i != back {
                    self.streams[i..].rotate_left(1);
                }
                self.streams[back].reset(code);
                self.streams[back].rc()
            } else {
                let mut cs = CachedStream::from_code(lang, code);
                let out = cs.rc();
                self.streams.push(cs);
                out
            };
            self.evict_streams();
            return out;
        }
        if let Some((prev_lang, prev_code, out)) = &self.single_line
            && *prev_lang == lang
            && prev_code == code
        {
            return out.clone();
        }
        let tokens = self.whole.highlight(lang, code);
        let mut out_vec = Vec::with_capacity(tokens.len().min(MAX_TOKENS));
        let mut capped = false;
        push_highlights(&mut out_vec, &mut capped, &tokens);
        let out: Rc<[Highlight]> = out_vec.into();
        match &mut self.single_line {
            Some((slot_lang, slot_code, slot_out)) => {
                *slot_lang = lang;
                slot_code.clear();
                slot_code.push_str(code);
                if slot_code.capacity() > 4096 && slot_code.capacity() > code.len().saturating_mul(4) {
                    slot_code.shrink_to_fit();
                }
                *slot_out = out.clone();
            }
            None => {
                self.single_line = Some((lang, code.to_owned(), out.clone()));
            }
        }
        self.sync_gauge();
        out
    }

    fn with_multiline_stream<T>(&mut self, lang: Lang, code: &str, f: impl FnOnce(&mut CachedStream) -> T) -> Option<T> {
        if let Some(i) = self.find_stream(lang, code) {
            self.streams[i].update_continuing(code);
            let out = f(&mut self.streams[i]);
            self.evict_streams();
            return Some(out);
        }
        if !code.contains('\n') {
            return None;
        }
        self.last.retain(|(l, prev)| !(*l == lang && code.starts_with(prev.as_str())));
        if self.single_line.as_ref().is_some_and(|(l, prev, _)| *l == lang && code.starts_with(prev.as_str())) {
            self.single_line = None;
        }
        let out = if let Some(i) = self.streams.iter().position(|s| s.session.inner().lang() == lang).filter(|&i| {
            self.streams.len() >= MAX_STREAMS
                || self.stream_bytes().saturating_add(self.streams[i].bytes()) > STREAM_CACHE_BYTES
        }) {
            let back = self.streams.len() - 1;
            if i != back {
                self.streams[i..].rotate_left(1);
            }
            self.streams[back].reset(code);
            f(&mut self.streams[back])
        } else {
            let mut cs = CachedStream::from_code(lang, code);
            let out = f(&mut cs);
            self.streams.push(cs);
            out
        };
        self.evict_streams();
        Some(out)
    }

    /// Converts a live, still-growing code prefix into themed [`rune::text::CertifiedSpans`],
    /// reusing settled spans up to the session's certified stable frontier without inserting
    /// superseded prefixes into [`super::CACHE`].
    pub(super) fn certified_spans_streaming(
        &mut self,
        lang: Lang,
        code: &str,
        theme: &SyntaxTheme,
        offset: usize,
    ) -> rune::text::CertifiedSpans {
        if let Some(out) = self.with_multiline_stream(lang, code, |s| s.certified_spans(theme, offset)) {
            return out;
        }
        let hl = self.highlights_streaming_rc(lang, code);
        theme.certified_spans(&hl, offset)
    }

    /// Converts a live, still-growing code prefix into compact 24-byte `Rc<[rune::ColorSpan]>`,
    /// reusing settled colour spans up to the session's stable frontier without reconverting
    /// already-settled lines or inserting superseded prefixes into [`super::CACHE`].
    pub(super) fn color_spans_streaming(
        &mut self,
        lang: Lang,
        code: &str,
        theme: &SyntaxTheme,
        offset: usize,
    ) -> Rc<[rune::ColorSpan]> {
        if let Some(out) = self.with_multiline_stream(lang, code, |s| s.color_spans(theme, offset)) {
            return out;
        }
        let hl = self.highlights_streaming_rc(lang, code);
        theme.color_spans(&hl, offset).into()
    }

    pub(super) fn trim_unused(&mut self) {
        self.whole.shrink_idle();
        let now = rune::commit_generation();
        self.streams.retain_mut(|s| {
            // Preserve live streams belonging to active sibling runtimes during soft trim;
            // full idle release happens in `Lexers::rest()` once every runtime on this thread
            // is at rest.
            if rune::is_live_commit(s.commit) {
                return true;
            }
            s.idle_trims = s.idle_trims.saturating_add(1);
            if s.idle_trims >= STREAM_MAX_IDLE_TRIMS {
                return false;
            }
            now == 0 || s.commit == 0 || now.saturating_sub(s.commit) <= STREAM_STALE_COMMITS
        });
        if self.streams.is_empty() && self.streams.capacity() > 0 {
            self.streams.shrink_to_fit();
        }
        for s in &mut self.streams {
            s.trim_scratch();
        }
        for (_, code) in &mut self.last {
            shrink_string_hysteresis(code, STREAM_BUFFER_MIN_CAP);
        }
        if let Some((_, code, _)) = &mut self.single_line {
            shrink_string_hysteresis(code, STREAM_BUFFER_MIN_CAP);
        }
        self.sync_gauge();
    }

    pub(super) fn rest(&mut self) {
        self.whole.shrink_idle();
        self.streams.clear();
        if self.streams.capacity() > 0 {
            self.streams.shrink_to_fit();
        }
        self.last.clear();
        if self.last.capacity() > 0 {
            self.last.shrink_to_fit();
        }
        self.single_line = None;
        self.sync_gauge();
    }
}

/// Lexes `code` (already bounded to [`super::coloured_prefix`]) through the thread-local one-shot
/// `LEXERS.whole` highlighter without inserting into `syntax::CACHE`, `LEXERS.last`, or
/// `LEXERS.streams`.
pub(crate) fn lex_uncached(lang: Lang, code: &str) -> Vec<(Range<usize>, Token)> {
    LEXERS.with_borrow_mut(|l| {
        let tokens = l.whole.highlight(lang, code);
        l.sync_gauge();
        tokens
    })
}
