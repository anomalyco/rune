//! Cached highlighter output for settled and streaming sources.

use std::any::TypeId;
use std::fmt;
use std::hash::Hash;
use std::rc::Rc;

#[cfg(feature = "syntax")]
use rune_highlights::Lang;

use super::{
    CACHE, CachedThemedSpans, Entry, Highlight, Highlighter, MAX_TOKENS, SHARED_SPAN_CACHE,
    SharedSource, SyntaxTheme, ThemedSpanEntry, ThemedSpans, VerifiedSyntaxStream, builtin_rc,
    cache_id_with_web_gen, coloured_prefix, hash_of, known,
};
#[cfg(feature = "syntax")]
use super::stream::LEXERS;

impl Highlighter {
    /// The built-in highlighter (see the module docs for the languages).
    pub fn builtin() -> Highlighter {
        Highlighter { f: None, id: 0 }
    }

    pub fn new<F: Fn(Option<&str>, &str) -> Vec<Highlight> + 'static>(f: F) -> Highlighter {
        Highlighter { f: Some(Rc::new(f)), id: hash_of(TypeId::of::<F>()) | 1 }
    }

    /// Keeps this highlighter's cached output apart from others made from the same closure:
    /// give it whatever its output depends on besides the language and code.
    pub fn key(mut self, key: impl Hash) -> Highlighter {
        self.id = hash_of((self.id, key)) | 1;
        self
    }

    /// The highlights of `code`'s first 128 KiB (cut at a line end), cached.
    pub fn highlight(&self, lang: Option<&str>, code: &str) -> Rc<[Highlight]> {
        self.highlight_with_src(lang, code).1
    }

    /// Like [`Self::highlight`], also returning the shared [`Rc<SharedSource>`] for `code`'s
    /// coloured prefix so downstream span caches (`SHARED_SPAN_CACHE`, `code_editor::SPAN_CACHE`)
    /// reuse the exact allocation and single [`procwatch::Lease`] already owned by `CACHE`.
    pub(crate) fn highlight_with_src(&self, lang: Option<&str>, code: &str) -> (Rc<SharedSource>, Rc<[Highlight]>) {
        let (src, out, _) = self.highlight_with_src_checked(lang, code);
        (src, out)
    }

    pub(crate) fn highlight_with_src_checked(
        &self,
        lang: Option<&str>,
        code: &str,
    ) -> (Rc<SharedSource>, Rc<[Highlight]>, bool) {
        let code = coloured_prefix(code);
        let cache_id = cache_id_with_web_gen(self.id);
        let key = hash_of((cache_id, lang, code));
        if let Some((src, out)) = CACHE.with_borrow_mut(|c| {
            c.get(&key)
                .filter(|e| e.id == cache_id && e.lang.as_deref() == lang && e.src.as_str() == code)
                .map(|e| (Rc::clone(&e.src), Rc::clone(&e.out)))
        }) {
            if self.f.is_none() {
                clear_builtin_provisional();
            }
            return (src, out, false);
        }
        let (out, provisional): (Rc<[Highlight]>, bool) = match &self.f {
            None => {
                clear_builtin_provisional();
                let out = builtin_rc(lang, code);
                (out, last_builtin_provisional())
            }
            Some(f) => (tidy(f(lang, code), code).into(), false),
        };
        let src = SharedSource::new(code);
        if provisional {
            // Do not pin temporary browser `Lang::AUTO` fallback tokens into the settled cache
            // while `highlights.wasm` or the off-thread Web Worker job is still in flight.
            return (src, out, true);
        }
        let disjoint_bytes = lang.map_or(0, str::len) + out.len() * size_of::<Highlight>() + 96;
        let budget_bytes = src.len() + disjoint_bytes;
        CACHE.with_borrow_mut(|c| {
            c.insert_with_weights(
                key,
                Entry {
                    id: cache_id,
                    lang: lang.map(Into::into),
                    src: Rc::clone(&src),
                    out: Rc::clone(&out),
                },
                budget_bytes,
                disjoint_bytes,
            );
        });
        (src, out, false)
    }

    /// Highlights a still-growing streaming code prefix (up to the first 128 KiB, cut at a line
    /// end) without inserting superseded live prefixes into the settled highlight cache.
    ///
    /// For [`Highlighter::builtin`], this streams directly through the bounded incremental lexer
    /// cache so live streaming fences never evict settled code blocks from the main cache. Custom
    /// highlighters delegate to [`Self::highlight`] so unchanged mid-line prefixes stay cached.
    pub fn highlight_streaming(&self, lang: Option<&str>, code: &str) -> Rc<[Highlight]> {
        if self.f.is_some() {
            return self.highlight(lang, code);
        }
        let code = coloured_prefix(code);
        if code.is_empty() {
            clear_builtin_provisional();
            return Rc::from([]);
        }
        builtin_streaming_rc(lang, code)
    }

    /// Themed `Rc<[rune::Span]>` for `code`'s first 128 KiB (cut at a line end), shifted by
    /// `offset` bytes and cached per highlighter, language, theme, offset, and source so settled
    /// code views and Markdown code blocks pass cached spans into [`rune::El::rich_shared`]
    /// without cloning a `Vec<Span>` on every build.
    pub fn shared_spans(
        &self,
        lang: Option<&str>,
        code: &str,
        theme: &SyntaxTheme,
        offset: usize,
    ) -> Rc<[rune::Span]> {
        if self.is_builtin() && !lang.is_some_and(known) {
            clear_builtin_provisional();
            return Rc::from([]);
        }
        let code = coloured_prefix(code);
        if code.is_empty() {
            if self.is_builtin() {
                clear_builtin_provisional();
            }
            return Rc::from([]);
        }
        let theme_hash = hash_of(*theme);
        let cache_id = cache_id_with_web_gen(self.id);
        let key = hash_of((cache_id, lang, theme_hash, offset, code));
        match lookup_shared_spans(key, cache_id, lang, theme_hash, theme, offset, code) {
            Some((_, CachedThemedSpans::Both { full, .. })) => {
                if self.is_builtin() { clear_builtin_provisional(); }
                return full;
            }
            Some((_, CachedThemedSpans::Certified { spans, .. })) if !spans.is_color_shared() => {
                if self.is_builtin() { clear_builtin_provisional(); }
                return spans.as_shared().map_or_else(|| Rc::from([]), Rc::clone);
            }
            Some((src, CachedThemedSpans::Certified { spans: color, .. })) => {
                if self.is_builtin() { clear_builtin_provisional(); }
                let full: Rc<[rune::Span]> =
                    color.as_color_spans().unwrap_or(&[]).iter().copied().map(rune::ColorSpan::to_span).collect();
                insert_shared_spans(
                    key,
                    ThemedSpanEntry { id: cache_id, lang: lang.map(Into::into), theme_hash, theme: *theme, offset, src, spans: CachedThemedSpans::Both { color, full: Rc::clone(&full) } },
                );
                return full;
            }
            #[cfg(test)]
            Some((_, CachedThemedSpans::Full { spans, .. })) => {
                if self.is_builtin() { clear_builtin_provisional(); }
                return spans;
            }
            #[cfg(test)]
            Some((src, CachedThemedSpans::Color(color))) => {
                if self.is_builtin() { clear_builtin_provisional(); }
                let full: Rc<[rune::Span]> = color.iter().copied().map(rune::ColorSpan::to_span).collect();
                let color = rune::SharedSpans::from_color_shared(color);
                insert_shared_spans(
                    key,
                    ThemedSpanEntry { id: cache_id, lang: lang.map(Into::into), theme_hash, theme: *theme, offset, src, spans: CachedThemedSpans::Both { color, full: Rc::clone(&full) } },
                );
                return full;
            }
            None => {}
        }
        let (src, highlights, provisional) = self.highlight_with_src_checked(lang, code);
        let shared = rune::SharedSpans::from_certified_shared(theme.certified_spans(&highlights, offset));
        let spans: Rc<[rune::Span]> = shared.as_shared().map_or_else(|| Rc::from([]), Rc::clone);
        if provisional {
            return spans;
        }
        let weighted = theme.has_weights_in(&highlights);
        insert_shared_spans(
            key,
            ThemedSpanEntry { id: cache_id, lang: lang.map(Into::into), theme_hash, theme: *theme, offset, src, spans: CachedThemedSpans::Certified { spans: shared, weighted } },
        );
        spans
    }

    /// Cached certified [`rune::SharedSpans`] for `code`'s first 128 KiB in a single
    /// `SHARED_SPAN_CACHE` lookup, storing compact `ColorShared` when unweighted and
    /// `SharedCertified` otherwise so cache hits skip re-verification.
    #[cfg(feature = "markdown")]
    pub(crate) fn shared_certified_spans(&self, lang: Option<&str>, code: &str, theme: &SyntaxTheme, offset: usize) -> rune::SharedSpans {
        self.shared_certified_spans_weighted(lang, code, theme, offset).0
    }

    fn shared_certified_spans_weighted(&self, lang: Option<&str>, code: &str, theme: &SyntaxTheme, offset: usize) -> (rune::SharedSpans, bool) {
        if self.is_builtin() && !lang.is_some_and(known) {
            clear_builtin_provisional();
            return (rune::SharedSpans::EMPTY, false);
        }
        let code = coloured_prefix(code);
        if code.is_empty() {
            if self.is_builtin() { clear_builtin_provisional(); }
            return (rune::SharedSpans::EMPTY, false);
        }
        let theme_hash = hash_of(*theme);
        let cache_id = cache_id_with_web_gen(self.id);
        let key = hash_of((cache_id, lang, theme_hash, offset, code));
        match lookup_shared_spans(key, cache_id, lang, theme_hash, theme, offset, code) {
            Some((_, CachedThemedSpans::Both { color: spans, .. })) => {
                if self.is_builtin() { clear_builtin_provisional(); }
                return (spans, false);
            }
            Some((_, CachedThemedSpans::Certified { spans, weighted }))
                if weighted || spans.is_empty() || spans.is_color_shared() =>
            {
                if self.is_builtin() { clear_builtin_provisional(); }
                return (spans, weighted);
            }
            Some((src, CachedThemedSpans::Certified { spans, .. })) => {
                if self.is_builtin() { clear_builtin_provisional(); }
                let full = spans.as_shared().map_or_else(|| Rc::from(spans.as_slice()), Rc::clone);
                return (promote_full_to_color(key, cache_id, lang, theme_hash, *theme, offset, src, full), false);
            }
            #[cfg(test)]
            Some((_, CachedThemedSpans::Color(color))) => {
                if self.is_builtin() { clear_builtin_provisional(); }
                return (rune::SharedSpans::from_color_shared(color), false);
            }
            #[cfg(test)]
            Some((_, CachedThemedSpans::Full { spans, weighted: true })) => {
                if self.is_builtin() { clear_builtin_provisional(); }
                return (rune::SharedSpans::from_shared(spans), true);
            }
            #[cfg(test)]
            Some((src, CachedThemedSpans::Full { spans: full, weighted: false })) => {
                if self.is_builtin() { clear_builtin_provisional(); }
                return (promote_full_to_color(key, cache_id, lang, theme_hash, *theme, offset, src, full), false);
            }
            None => {}
        }
        let (src, highlights, provisional) = self.highlight_with_src_checked(lang, code);
        let weighted = theme.has_weights_in(&highlights);
        let spans = if weighted {
            rune::SharedSpans::from_certified_shared(theme.certified_spans(&highlights, offset))
        } else {
            rune::SharedSpans::from_color_shared(theme.color_spans(&highlights, offset).into())
        };
        if !provisional {
            insert_shared_spans(
                key,
                ThemedSpanEntry { id: cache_id, lang: lang.map(Into::into), theme_hash, theme: *theme, offset, src, spans: CachedThemedSpans::Certified { spans: spans.clone(), weighted } },
            );
        }
        (spans, weighted)
    }

    /// Cached themed spans for `code`'s first 128 KiB backed by [`Self::shared_certified_spans`].
    pub(crate) fn shared_themed_spans(&self, lang: Option<&str>, code: &str, theme: &SyntaxTheme, offset: usize) -> ThemedSpans {
        let (spans, weighted) = self.shared_certified_spans_weighted(lang, code, theme, offset);
        if weighted {
            ThemedSpans::Full(spans.as_shared().map_or_else(|| Rc::from([]), Rc::clone))
        } else if let Some(color) = spans.as_color_shared() {
            ThemedSpans::Color(Rc::clone(color))
        } else {
            ThemedSpans::Color(Rc::from([]))
        }
    }

    /// Cached 24-byte `Rc<[rune::ColorSpan]>` for `code`'s first 128 KiB when none of its
    /// highlighted tokens configure a font weight in `theme`, or `None` when a weighted token is
    /// present.
    pub fn shared_color_spans(&self, lang: Option<&str>, code: &str, theme: &SyntaxTheme, offset: usize) -> Option<Rc<[rune::ColorSpan]>> {
        match self.shared_themed_spans(lang, code, theme, offset) {
            ThemedSpans::Color(spans) => Some(spans),
            ThemedSpans::Full(_) => None,
        }
    }

    /// Compact 24-byte `Rc<[rune::ColorSpan]>` for a still-growing streaming code prefix when none
    /// of its highlighted tokens configure a font weight in `theme`, reusing
    /// [`Highlighter::builtin`]'s incremental settled-line frontier. Returns `None` when a
    /// weighted token is present.
    pub fn color_spans_streaming(&self, lang: Option<&str>, code: &str, theme: &SyntaxTheme, offset: usize) -> Option<Rc<[rune::ColorSpan]>> {
        if self.f.is_some() { return self.shared_color_spans(lang, code, theme, offset); }
        let code = coloured_prefix(code);
        if code.is_empty() {
            clear_builtin_provisional();
            return Some(Rc::from([]));
        }
        builtin_streaming_color_spans(lang, code, theme, offset)
    }

    /// Themed [`CertifiedSpans`](rune::text::CertifiedSpans) for `code`'s first 128 KiB (cut at a
    /// line end), shifted by `offset` bytes and carrying a [`SpanProof`](rune::text::SpanProof)
    /// proven over every emitted span.
    pub fn certified_spans(
        &self,
        lang: Option<&str>,
        code: &str,
        theme: &SyntaxTheme,
        offset: usize,
    ) -> rune::text::CertifiedSpans {
        let highlights = self.highlight(lang, code);
        theme.certified_spans(&highlights, offset)
    }

    /// Certified [`rune::SharedSpans`] for a still-growing streaming code prefix in a single
    /// lookup, reusing `ColorSharedVec` when unweighted and `SharedCertifiedVec` when weighted.
    #[cfg(feature = "markdown")]
    pub(crate) fn shared_spans_streaming(&self, lang: Option<&str>, code: &str, theme: &SyntaxTheme, offset: usize, verified: Option<VerifiedSyntaxStream>) -> rune::SharedSpans {
        if self.f.is_some() {
            return self.shared_certified_spans(lang, code, theme, offset);
        }
        let code = coloured_prefix(code);
        if code.is_empty() {
            clear_builtin_provisional();
            return rune::SharedSpans::EMPTY;
        }
        #[cfg(feature = "syntax")]
        {
            let Some(lang) = lang.map(Lang::from_name_or_auto).filter(|&l| l != Lang::PLAIN) else {
                clear_builtin_provisional();
                return rune::SharedSpans::EMPTY;
            };
            LEXERS.with_borrow_mut(|l| l.shared_spans_streaming(lang, code, theme, offset, verified))
        }
        #[cfg(not(feature = "syntax"))]
        {
            let _ = (lang, theme, offset, verified);
            clear_builtin_provisional();
            rune::SharedSpans::EMPTY
        }
    }

    #[cfg(all(test, feature = "syntax"))]
    pub(crate) fn themed_spans_streaming(
        &self,
        lang: Option<&str>,
        code: &str,
        theme: &SyntaxTheme,
        offset: usize,
        verified: Option<VerifiedSyntaxStream>,
    ) -> ThemedSpans {
        if self.f.is_some() {
            return self.shared_themed_spans(lang, code, theme, offset);
        }
        let code = coloured_prefix(code);
        if code.is_empty() {
            clear_builtin_provisional();
            return ThemedSpans::Color(Rc::from([]));
        }
        builtin_streaming_themed_spans(lang, code, theme, offset, verified)
    }

    /// Themed [`CertifiedSpans`](rune::text::CertifiedSpans) for a still-growing streaming code
    /// prefix, reusing [`Highlighter::builtin`]'s incremental settled-line frontier when unchanged
    /// without inserting superseded prefixes into the settled highlight cache.
    pub fn certified_spans_streaming(
        &self,
        lang: Option<&str>,
        code: &str,
        theme: &SyntaxTheme,
        offset: usize,
    ) -> rune::text::CertifiedSpans {
        self.certified_spans_streaming_verified(lang, code, theme, offset, None)
    }

    pub(crate) fn certified_spans_streaming_verified(
        &self,
        lang: Option<&str>,
        code: &str,
        theme: &SyntaxTheme,
        offset: usize,
        verified: Option<VerifiedSyntaxStream>,
    ) -> rune::text::CertifiedSpans {
        if self.f.is_some() {
            return self.certified_spans(lang, code, theme, offset);
        }
        let code = coloured_prefix(code);
        if code.is_empty() {
            clear_builtin_provisional();
            return rune::text::CertifiedSpans::new();
        }
        builtin_streaming_certified_spans(lang, code, theme, offset, verified)
    }

    /// Whether this is [`Highlighter::builtin`], which leaves languages [`known`] doesn't list plain.
    pub fn is_builtin(&self) -> bool {
        self.f.is_none()
    }

    /// Whether the most recent built-in lex call on this thread returned provisional tokens
    /// (temporary browser `Lang::AUTO` fallback while `highlights.wasm` or a Web Worker job is in
    /// flight, or an empty result after a Wasm lexer trap).
    #[inline]
    pub(crate) fn last_builtin_provisional() -> bool {
        last_builtin_provisional()
    }

    #[cfg(feature = "code-editor")]
    pub(crate) const fn id(&self) -> u64 {
        self.id
    }
}

impl Default for Highlighter {
    fn default() -> Highlighter {
        Highlighter::builtin()
    }
}

impl fmt::Debug for Highlighter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Highlighter").field("builtin", &self.f.is_none()).field("id", &self.id).finish()
    }
}

fn lookup_shared_spans(
    key: u64,
    cache_id: u64,
    lang: Option<&str>,
    theme_hash: u64,
    theme: &SyntaxTheme,
    offset: usize,
    code: &str,
) -> Option<(Rc<SharedSource>, CachedThemedSpans)> {
    SHARED_SPAN_CACHE.with_borrow_mut(|c| {
        c.get(&key)
            .filter(|e| {
                e.id == cache_id
                    && e.lang.as_deref() == lang
                    && e.theme_hash == theme_hash
                    && e.offset == offset
                    && e.theme == *theme
                    && e.src.as_str() == code
            })
            .map(|e| (Rc::clone(&e.src), e.spans.clone()))
    })
}

fn promote_full_to_color(
    key: u64,
    cache_id: u64,
    lang: Option<&str>,
    theme_hash: u64,
    theme: SyntaxTheme,
    offset: usize,
    src: Rc<SharedSource>,
    full: Rc<[rune::Span]>,
) -> rune::SharedSpans {
    let color_rc: Rc<[rune::ColorSpan]> =
        full.iter().map(|s| rune::ColorSpan::new(s.start, s.end, s.color.unwrap_or(rune::Color::TRANSPARENT))).collect();
    let color = rune::SharedSpans::from_color_shared(color_rc);
    insert_shared_spans(
        key,
        ThemedSpanEntry { id: cache_id, lang: lang.map(Into::into), theme_hash, theme, offset, src, spans: CachedThemedSpans::Both { color: color.clone(), full } },
    );
    color
}

fn insert_shared_spans(key: u64, entry: ThemedSpanEntry) {
    let span_bytes = match &entry.spans {
        #[cfg(test)]
        CachedThemedSpans::Full { spans, .. } => spans.len() * size_of::<rune::Span>(),
        #[cfg(test)]
        CachedThemedSpans::Color(spans) => spans.len() * size_of::<rune::ColorSpan>(),
        CachedThemedSpans::Certified { spans, .. } => {
            spans.len() * if spans.is_color_shared() { size_of::<rune::ColorSpan>() } else { size_of::<rune::Span>() }
        }
        CachedThemedSpans::Both { color, full } => {
            color.len() * size_of::<rune::ColorSpan>() + full.len() * size_of::<rune::Span>()
        }
    };
    let disjoint_bytes = entry.lang.as_deref().map_or(0, str::len) + span_bytes + 96;
    // `table_bytes()` already counts inline `SyntaxTheme` inside `Slot<ThemedSpanEntry>`, so keep
    // it out of `disjoint_bytes` (the gauge payload) while still charging it to `budget_bytes`.
    let budget_bytes = entry.src.len() + size_of::<SyntaxTheme>() + disjoint_bytes;
    SHARED_SPAN_CACHE.with_borrow_mut(|c| {
        c.insert_with_weights(key, entry, budget_bytes, disjoint_bytes);
    });
}

/// An app highlighter's ranges, sorted, in bounds, on character boundaries and not
/// overlapping, at most [`MAX_TOKENS`] of them.
fn tidy(mut v: Vec<Highlight>, src: &str) -> Vec<Highlight> {
    v.retain(|(r, _)| r.start < r.end && r.end <= src.len() && src.is_char_boundary(r.start) && src.is_char_boundary(r.end));
    if !v.is_sorted_by_key(|(r, _)| r.start) {
        let mut order: Vec<usize> = (0..v.len()).collect();
        rune_core::sort::small_sort_unstable_by(&mut order, |&a, &b| (v[a].0.start, a) < (v[b].0.start, b));
        for start in 0..order.len() {
            let mut cur = start;
            while order[cur] != start {
                let next = order[cur];
                order[cur] = cur;
                v.swap(cur, next);
                cur = next;
            }
            order[cur] = cur;
        }
    }
    let mut last = 0;
    v.retain(|(r, _)| {
        let keep = r.start >= last;
        if keep {
            last = r.end;
        }
        keep
    });
    v.truncate(MAX_TOKENS);
    v
}

#[inline]
fn last_builtin_provisional() -> bool {
    #[cfg(feature = "syntax")]
    {
        LEXERS.with_borrow(|l| l.last_provisional())
    }
    #[cfg(not(feature = "syntax"))]
    {
        false
    }
}

#[inline]
pub(in crate::syntax) fn clear_builtin_provisional() {
    #[cfg(feature = "syntax")]
    LEXERS.with_borrow_mut(|l| l.clear_last_provisional());
}

fn builtin_streaming_rc(lang: Option<&str>, code: &str) -> Rc<[Highlight]> {
    #[cfg(feature = "syntax")]
    {
        let Some(lang) = lang.map(Lang::from_name_or_auto).filter(|&l| l != Lang::PLAIN) else {
            clear_builtin_provisional();
            return Rc::from([]);
        };
        if code.is_empty() {
            clear_builtin_provisional();
            return Rc::from([]);
        }
        LEXERS.with_borrow_mut(|l| l.highlights_streaming_rc(lang, code))
    }
    #[cfg(not(feature = "syntax"))]
    {
        let _ = (lang, code);
        Rc::from([])
    }
}

#[cfg(all(test, feature = "syntax"))]
fn builtin_streaming_themed_spans(lang: Option<&str>, code: &str, theme: &SyntaxTheme, offset: usize, verified: Option<VerifiedSyntaxStream>) -> ThemedSpans {
    let Some(lang) = lang.map(Lang::from_name_or_auto).filter(|&l| l != Lang::PLAIN) else {
        clear_builtin_provisional();
        return ThemedSpans::Color(Rc::from([]));
    };
    if code.is_empty() {
        clear_builtin_provisional();
        return ThemedSpans::Color(Rc::from([]));
    }
    LEXERS.with_borrow_mut(|l| l.themed_spans_streaming(lang, code, theme, offset, verified))
}

fn builtin_streaming_certified_spans(
    lang: Option<&str>,
    code: &str,
    theme: &SyntaxTheme,
    offset: usize,
    verified: Option<VerifiedSyntaxStream>,
) -> rune::text::CertifiedSpans {
    #[cfg(feature = "syntax")]
    {
        let Some(lang) = lang.map(Lang::from_name_or_auto).filter(|&l| l != Lang::PLAIN) else {
            clear_builtin_provisional();
            return rune::text::CertifiedSpans::new();
        };
        if code.is_empty() {
            clear_builtin_provisional();
            return rune::text::CertifiedSpans::new();
        }
        LEXERS.with_borrow_mut(|l| l.certified_spans_streaming(lang, code, theme, offset, verified))
    }
    #[cfg(not(feature = "syntax"))]
    {
        let _ = (lang, code, theme, offset, verified);
        rune::text::CertifiedSpans::new()
    }
}

fn builtin_streaming_color_spans(
    lang: Option<&str>,
    code: &str,
    theme: &SyntaxTheme,
    offset: usize,
) -> Option<Rc<[rune::ColorSpan]>> {
    #[cfg(feature = "syntax")]
    {
        let Some(lang) = lang.map(Lang::from_name_or_auto).filter(|&l| l != Lang::PLAIN) else {
            clear_builtin_provisional();
            return Some(Rc::from([]));
        };
        if code.is_empty() {
            clear_builtin_provisional();
            return Some(Rc::from([]));
        }
        LEXERS.with_borrow_mut(|l| l.color_spans_streaming(lang, code, theme, offset))
    }
    #[cfg(not(feature = "syntax"))]
    {
        let _ = (lang, code, theme, offset);
        Some(Rc::from([]))
    }
}
