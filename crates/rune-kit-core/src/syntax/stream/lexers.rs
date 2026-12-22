//! The thread-local pool of one-shot and streaming lexers.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use rune_highlights::{Lang, Token};

use super::{
    CachedStream, MAX_LAST, MAX_STREAMS, STREAM_BUFFER_MIN_CAP, STREAM_CACHE_BYTES, push_highlights,
};
#[cfg(test)]
use crate::syntax::ThemedSpans;
use crate::syntax::{Highlight, MAX_TOKENS, SYNTAX_GAUGE, SyntaxTheme, VerifiedSyntaxStream, rest_syntax_cache};

/// Commits an idle streaming session stays cached during sustained drawing before active eviction
/// once retained stream state exceeds half of [`STREAM_CACHE_BYTES`].
const STREAM_STALE_COMMITS: u64 = 1024;

/// Consecutive [`Lexers::trim_unused`] ticks an untouched, non-live streaming session may stay
/// cached before eviction (live sibling commits remain preserved until `Lexers::rest` or commit
/// advance).
const STREAM_MAX_IDLE_TRIMS: u8 = 2;

#[inline]
fn shrink_string_hysteresis(s: &mut String, min_cap: usize) {
    let target = s.len().saturating_mul(2).max(min_cap);
    if s.capacity() > target.saturating_mul(2) {
        s.shrink_to(target);
    }
}

rune_core::tls::thread_local! {
    // Pure font-independent syntax lexers shared across windows; rested once all runtimes rest.
    pub(in crate::syntax) static LEXERS: RefCell<Lexers> = {
        rune::register_thread_rest_hook(rest_syntax_cache);
        rune::register_thread_trim_hook(crate::syntax::trim_unused);
        RefCell::new(Lexers::default())
    };
}

/// The thread's lexers: one reusable one-shot lexer for small stateless snippets, and a small LRU
/// of [`SyntaxSession`](crate::syntax::SyntaxSession)-backed [`CachedStream`]s for growing sources (streaming code blocks).
pub(in crate::syntax) struct Lexers {
    pub(in crate::syntax) whole: rune_highlights::Highlighter,
    /// Active streaming sources (MRU at the back), bounded by `MAX_STREAMS` and `STREAM_CACHE_BYTES`.
    pub(in crate::syntax) streams: Vec<CachedStream>,
    /// Recent whole sources (MRU at the back), to spot ones that grow into streams.
    pub(in crate::syntax) last: Vec<(Lang, String)>,
    /// Last single-line streaming prefix (no `\n`), reused across unchanged mid-line redraws.
    pub(in crate::syntax) single_line: Option<(Lang, String, Rc<[Highlight]>)>,
    /// Tracks disjoint lexer memory (`whole` linear memory + `extra_bytes` + `last` + `single_line`);
    /// each `SyntaxSession` owns its own `procwatch::Lease` on [`SYNTAX_GAUGE`].
    pub(in crate::syntax) gauge: procwatch::Lease,
    /// Last observed [`rune_highlights::web_ready_generation`]; a bump drops stale fallback
    /// `Lang::AUTO` streams and single-line caches so dedicated lexers take over immediately.
    web_gen: u64,
    /// Whether the most recent `highlights_rc` / `lex_uncached` call returned provisional tokens
    /// (browser `Lang::AUTO` fallback while `highlights.wasm` or a Web Worker job is in flight, or
    /// an empty result after a Wasm lexer trap).
    last_provisional: bool,
}

impl Default for Lexers {
    fn default() -> Self {
        Self {
            whole: rune_highlights::Highlighter::default(),
            streams: Vec::new(),
            last: Vec::new(),
            single_line: None,
            gauge: procwatch::Lease::empty(&SYNTAX_GAUGE),
            web_gen: rune_highlights::web_ready_generation(),
            last_provisional: false,
        }
    }
}

impl Lexers {
    #[inline]
    pub(in crate::syntax) fn last_provisional(&self) -> bool {
        self.last_provisional
    }

    #[inline]
    pub(in crate::syntax) fn clear_last_provisional(&mut self) {
        self.last_provisional = false;
    }

    #[cfg(test)]
    pub(in crate::syntax) fn set_last_provisional_for_test(&mut self, v: bool) {
        self.last_provisional = v;
    }

    #[inline]
    fn sync_web_generation(&mut self) {
        let ready_gen = rune_highlights::web_ready_generation();
        if ready_gen != self.web_gen {
            self.web_gen = ready_gen;
            self.whole.shrink_idle();
            self.streams.clear();
            self.last.clear();
            self.single_line = None;
            self.sync_gauge();
        }
    }

    fn find_stream(&mut self, lang: Lang, code: &str, verified: Option<VerifiedSyntaxStream>) -> Option<usize> {
        let mut best: Option<(usize, usize)> = None;
        if let Some(key) = verified {
            for (i, s) in self.streams.iter_mut().enumerate() {
                if s.session.inner().lang() == lang && s.continues_verified(code, key) {
                    let len = s.settled_bytes;
                    if best.is_none_or(|(bi, bl)| (len, i) > (bl, bi)) {
                        best = Some((i, len));
                    }
                }
            }
        }
        if best.is_none() {
            for (i, s) in self.streams.iter_mut().enumerate() {
                if s.session.inner().lang() == lang && s.continues(code) {
                    let len = s.settled_bytes;
                    if best.is_none_or(|(bi, bl)| (len, i) > (bl, bi)) {
                        best = Some((i, len));
                    }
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

    pub(in crate::syntax) fn stream_bytes(&self) -> usize {
        self.streams.iter().map(CachedStream::bytes).sum()
    }

    pub(in crate::syntax) fn single_line_bytes(&self) -> usize {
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
        // On browser `wasm32`, freeze settled non-MRU streams immediately so concurrent streams
        // drop inactive `WebAssembly.Instance`s instead of holding multiple live instances.
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        if self.streams.len() > 1 {
            let last = self.streams.len() - 1;
            for s in &mut self.streams[..last] {
                let _ = s.freeze_if_ready();
            }
        }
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

    pub(in crate::syntax) fn highlights_rc(&mut self, lang: Lang, code: &str) -> Rc<[Highlight]> {
        self.sync_web_generation();
        self.last_provisional = false;
        // 1. Existing stream that continues `code` (longest settled prefix wins; ties go to MRU).
        if let Some(i) = self.find_stream(lang, code, None) {
            self.streams[i].update_continuing(code);
            let faulted = self.streams[i].is_faulted();
            self.last_provisional = faulted;
            let out = self.streams[i].rc();
            if faulted {
                self.streams.remove(i);
            }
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
            let faulted = cs.is_faulted();
            self.last_provisional = faulted;
            let out = cs.rc();
            if !faulted {
                self.streams.push(cs);
            }
            self.evict_streams();
            return out;
        }
        // 3. One-shot snippet: use off-thread Web Worker (or single pooled Wasm buffer) and
        // remember settled sources to spot growth next call.
        let (tokens, provisional) = self.whole.highlight_checked(lang, code);
        self.last_provisional = provisional;
        if !provisional {
            self.remember_last(lang, code);
        }
        let mut out = Vec::with_capacity(tokens.len().min(MAX_TOKENS));
        let mut capped = false;
        push_highlights(&mut out, &mut capped, &tokens);
        out.into()
    }

    /// Highlights a live, still-growing code prefix through [`CachedStream`] without inserting
    /// superseded prefixes into [`crate::syntax::CACHE`].
    pub(in crate::syntax) fn highlights_streaming_rc(&mut self, lang: Lang, code: &str) -> Rc<[Highlight]> {
        self.sync_web_generation();
        self.last_provisional = false;
        if let Some(i) = self.find_stream(lang, code, None) {
            self.streams[i].update_continuing(code);
            let faulted = self.streams[i].is_faulted();
            self.last_provisional = faulted;
            let out = self.streams[i].rc();
            if faulted {
                self.streams.remove(i);
            }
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
                let faulted = self.streams[back].is_faulted();
                self.last_provisional = faulted;
                let out = self.streams[back].rc();
                if faulted {
                    self.streams.pop();
                }
                out
            } else {
                let mut cs = CachedStream::from_code(lang, code);
                let faulted = cs.is_faulted();
                self.last_provisional = faulted;
                let out = cs.rc();
                if !faulted {
                    self.streams.push(cs);
                }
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
        let (tokens, provisional) = self.whole.highlight_checked(lang, code);
        self.last_provisional = provisional;
        let mut out_vec = Vec::with_capacity(tokens.len().min(MAX_TOKENS));
        let mut capped = false;
        push_highlights(&mut out_vec, &mut capped, &tokens);
        let out: Rc<[Highlight]> = out_vec.into();
        if !provisional {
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
        }
        self.sync_gauge();
        out
    }

    fn with_multiline_stream<T>(
        &mut self,
        lang: Lang,
        code: &str,
        verified: Option<VerifiedSyntaxStream>,
        f: impl FnOnce(&mut CachedStream) -> T,
    ) -> Option<T> {
        self.sync_web_generation();
        self.last_provisional = false;
        if let Some(i) = self.find_stream(lang, code, verified) {
            self.streams[i].update_continuing(code);
            self.streams[i].verified = verified;
            let faulted = self.streams[i].is_faulted();
            self.last_provisional = faulted;
            let out = f(&mut self.streams[i]);
            if faulted {
                self.streams.remove(i);
            }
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
            self.streams[back].verified = verified;
            let faulted = self.streams[back].is_faulted();
            self.last_provisional = faulted;
            let out = f(&mut self.streams[back]);
            if faulted {
                self.streams.pop();
            }
            out
        } else {
            let mut cs = CachedStream::from_code(lang, code);
            cs.verified = verified;
            let faulted = cs.is_faulted();
            self.last_provisional = faulted;
            let out = f(&mut cs);
            if !faulted {
                self.streams.push(cs);
            }
            out
        };
        self.evict_streams();
        Some(out)
    }

    /// Converts a live, still-growing code prefix into themed [`rune::text::CertifiedSpans`],
    /// reusing settled spans up to the session's certified stable frontier without inserting
    /// superseded prefixes into [`crate::syntax::CACHE`].
    pub(in crate::syntax) fn certified_spans_streaming(
        &mut self,
        lang: Lang,
        code: &str,
        theme: &SyntaxTheme,
        offset: usize,
        verified: Option<VerifiedSyntaxStream>,
    ) -> rune::text::CertifiedSpans {
        if let Some(out) = self.with_multiline_stream(lang, code, verified, |s| s.certified_spans(theme, offset)) {
            return out;
        }
        let hl = self.highlights_streaming_rc(lang, code);
        theme.certified_spans(&hl, offset)
    }

    /// Converts a live, still-growing code prefix into compact 24-byte `Rc<[rune::ColorSpan]>`,
    /// reusing settled colour spans up to the session's stable frontier without reconverting
    /// already-settled lines or inserting superseded prefixes into [`crate::syntax::CACHE`].
    /// Returns `None` when any highlighted token configures a font weight in `theme`.
    pub(in crate::syntax) fn color_spans_streaming(
        &mut self,
        lang: Lang,
        code: &str,
        theme: &SyntaxTheme,
        offset: usize,
    ) -> Option<Rc<[rune::ColorSpan]>> {
        if let Some(out) = self.with_multiline_stream(lang, code, None, |s| s.color_spans(theme, offset)) {
            return out;
        }
        let hl = self.highlights_streaming_rc(lang, code);
        theme.color_spans_shared(&hl, offset)
    }

    /// Converts a live, still-growing code prefix into certified [`rune::SharedSpans`] in a single
    /// lookup, reusing `ColorSharedVec` / `SharedCertifiedVec` backing without per-delta
    /// `Rc<[ColorSpan]>` reallocation or downstream re-verification on hits.
    #[cfg(feature = "markdown")]
    pub(in crate::syntax) fn shared_spans_streaming(
        &mut self,
        lang: Lang,
        code: &str,
        theme: &SyntaxTheme,
        offset: usize,
        verified: Option<VerifiedSyntaxStream>,
    ) -> rune::SharedSpans {
        if let Some(out) = self.with_multiline_stream(lang, code, verified, |s| s.shared_spans(theme, offset)) {
            return out;
        }
        let hl = self.highlights_streaming_rc(lang, code);
        if theme.has_weights_in(&hl) {
            rune::SharedSpans::from_certified_rc(Rc::new(theme.certified_spans(&hl, offset)))
        } else {
            rune::SharedSpans::from_color_vec(theme.color_spans(&hl, offset))
        }
    }

    /// Converts a live, still-growing code prefix into [`ThemedSpans`] in a single lookup,
    /// returning compact `Color` spans when no emitted token sets a font weight and shared `Full`
    /// spans otherwise without cloning `Vec<Span>` across unchanged mid-line tokens.
    #[cfg(test)]
    pub(in crate::syntax) fn themed_spans_streaming(
        &mut self,
        lang: Lang,
        code: &str,
        theme: &SyntaxTheme,
        offset: usize,
        verified: Option<VerifiedSyntaxStream>,
    ) -> ThemedSpans {
        if let Some(out) = self.with_multiline_stream(lang, code, verified, |s| s.themed_spans(theme, offset)) {
            return out;
        }
        let hl = self.highlights_streaming_rc(lang, code);
        if theme.has_weights_in(&hl) {
            ThemedSpans::Full(theme.spans(&hl, offset).into())
        } else {
            ThemedSpans::Color(theme.color_spans(&hl, offset).into())
        }
    }

    pub(in crate::syntax) fn trim_unused(&mut self) {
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
        let last = self.streams.len().saturating_sub(1);
        for (idx, s) in self.streams.iter_mut().enumerate() {
            // Freeze settled non-MRU or idle streams while keeping an active live MRU stream warm.
            if idx < last || s.idle_trims > 0 {
                let _ = s.freeze_if_ready();
            }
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

    pub(in crate::syntax) fn rest(&mut self) {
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

/// Lexes `code` (already bounded to [`crate::syntax::coloured_prefix`]) through the thread-local one-shot
/// `LEXERS.whole` highlighter without inserting into `syntax::CACHE`, `LEXERS.last`, or
/// `LEXERS.streams`.
pub(crate) fn lex_uncached(lang: Lang, code: &str) -> Vec<(Range<usize>, Token)> {
    LEXERS.with_borrow_mut(|l| {
        l.sync_web_generation();
        let (tokens, provisional) = l.whole.highlight_checked(lang, code);
        l.last_provisional = provisional;
        l.sync_gauge();
        tokens
    })
}
