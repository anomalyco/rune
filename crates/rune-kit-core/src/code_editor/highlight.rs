//! Cached per-revision syntax highlighting for [`CodeEditor`](super::CodeEditor): supports both
//! the built-in `rune-highlights` lexers (via [`crate::syntax::Highlighter`]) and custom
//! `Fn(&str) -> Vec<Span>` span highlighters.

#[cfg(feature = "syntax")]
pub(super) mod session_cache;
#[cfg(feature = "syntax")]
mod splice;

use std::any::TypeId;
use std::cell::RefCell;
use std::rc::Rc;

use rune::{SharedSpans, Span};

use crate::budget::Budget;
use crate::syntax::{Highlighter, SharedSource, SyntaxTheme, hash_of};

/// Maximum bytes retained in the resolved-span cache beyond the last two commits.
const SPAN_CACHE_BYTES: usize = 1 << 20;

/// A custom span highlighter callback returning [`rune::Span`] ranges for a buffer.
pub type HighlightSpanFn = dyn Fn(&str) -> Vec<Span>;

pub(super) enum HighlightSource {
    /// Built-in `rune-highlights` (when the `syntax` feature is enabled) or a custom
    /// [`crate::syntax::Highlighter`].
    Syntax(Highlighter),
    /// A generic user callback producing [`rune::Span`] directly (works with or without optional
    /// crate features).
    Spans { f: Rc<HighlightSpanFn>, id: u64 },
}

impl HighlightSource {
    pub(super) fn custom_spans<F: Fn(&str) -> Vec<Span> + 'static>(f: F) -> Self {
        Self::Spans { f: Rc::new(f), id: hash_of(TypeId::of::<F>()) | 1 }
    }
}

struct SpanEntry {
    id: u64,
    lang: Option<Box<str>>,
    theme_hash: u64,
    src: Rc<SharedSource>,
    spans: Rc<[Span]>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(size_of::<SpanEntry>() <= 64);

thread_local! {
    // Pure font-independent resolved highlight spans shared across windows; rested once all runtimes rest,
    // and soft-trimmed (stale entries swept, sparse capacity shrunk) while preserving live sibling windows.
    static SPAN_CACHE: RefCell<Budget<u64, SpanEntry>> = {
        rune::register_thread_rest_hook(|| with_span_cache(Budget::rest));
        rune::register_thread_trim_hook(|| with_span_cache(Budget::trim_unused));
        RefCell::new(Budget::with_gauge(SPAN_CACHE_BYTES, &crate::syntax::SYNTAX_GAUGE))
    };
}

/// Runs `f` on this thread's span cache unless it's torn down or borrowed.
fn with_span_cache(f: fn(&mut Budget<u64, SpanEntry>)) {
    SPAN_CACHE
        .try_with(|c| {
            if let Ok(mut c) = c.try_borrow_mut() {
                f(&mut c);
            }
        })
        .ok();
}

/// Resolves syntax spans for `code`, cached per highlighter identity, language, theme, and buffer
/// contents so caret moves, scrolling, and unrelated view rebuilds skip re-highlighting.
pub(super) fn resolve_spans(
    source: Option<&HighlightSource>,
    extra_key: Option<u64>,
    lang: Option<&str>,
    theme: &SyntaxTheme,
    code: &str,
) -> Rc<[Span]> {
    if code.is_empty() {
        return Rc::from([]);
    }
    let builtin;
    let highlighter = match source {
        None => {
            builtin = Highlighter::builtin();
            &builtin
        }
        Some(HighlightSource::Syntax(h)) => h,
        Some(HighlightSource::Spans { f, id }) => {
            let id = extra_key.map_or(*id, |ek| hash_of((*id, ek)) | 1);
            return cached(hash_of((1u8, id, code)), id, None, 0, code, || {
                let mut raw = f(code);
                raw.retain(|s| {
                    let (a, b) = (s.start as usize, s.end as usize);
                    a < b && b <= code.len() && code.is_char_boundary(a) && code.is_char_boundary(b)
                });
                if !raw.is_sorted_by_key(|s| s.start) {
                    let mut order: Vec<usize> = (0..raw.len()).collect();
                    order.sort_unstable_by(|&a, &b| {
                        raw[a].start.cmp(&raw[b].start).then_with(|| a.cmp(&b))
                    });
                    for start in 0..order.len() {
                        let mut cur = start;
                        while order[cur] != start {
                            let next = order[cur];
                            order[cur] = cur;
                            raw.swap(cur, next);
                            cur = next;
                        }
                        order[cur] = cur;
                    }
                }
                (SharedSource::new(code), raw.into(), false)
            });
        }
    };
    if highlighter.is_builtin() && !lang.is_some_and(crate::syntax::known) {
        return Rc::from([]);
    }
    let code = crate::syntax::coloured_prefix(code);
    if code.is_empty() {
        return Rc::from([]);
    }
    let theme_hash = hash_of(*theme);
    let hl_id = crate::syntax::cache_id_with_web_gen(hash_of((
        highlighter.is_builtin(),
        highlighter.id(),
        extra_key,
    )));
    cached(hash_of((0u8, hl_id, lang, theme_hash, code)), hl_id, lang, theme_hash, code, || {
        let (src, highlights, provisional) = match extra_key {
            Some(ek) => highlighter.clone().key(ek).highlight_with_src_checked(lang, code),
            None => highlighter.highlight_with_src_checked(lang, code),
        };
        (src, theme.spans(&highlights, 0).into(), provisional)
    })
}

/// Resolves syntax spans for a read-only `&str` buffer (`CodeView`), returning compact 24-byte
/// `ColorShared` spans when unweighted and built-in/syntax-backed.
pub(super) fn resolve_shared_spans(
    source: Option<&HighlightSource>,
    extra_key: Option<u64>,
    lang: Option<&str>,
    theme: &SyntaxTheme,
    code: &str,
) -> SharedSpans {
    if code.is_empty() {
        return SharedSpans::EMPTY;
    }
    if !theme.has_weights() {
        match source {
            None => {
                if let Some(cs) = Highlighter::builtin().shared_color_spans(lang, code, theme, 0) {
                    return SharedSpans::from_color_shared(cs);
                }
            }
            Some(HighlightSource::Syntax(h)) => {
                let cs = match extra_key {
                    Some(ek) => h.clone().key(ek).shared_color_spans(lang, code, theme, 0),
                    None => h.shared_color_spans(lang, code, theme, 0),
                };
                if let Some(cs) = cs {
                    return SharedSpans::from_color_shared(cs);
                }
            }
            Some(HighlightSource::Spans { .. }) => {}
        }
    }
    SharedSpans::from_shared(resolve_spans(source, extra_key, lang, theme, code))
}

/// Resolves syntax spans for an editable [`CodeEditor`](super::CodeEditor): routes built-in
/// `.language(lang)` buffers through the incremental [`SyntaxSessionPool`](crate::syntax::SyntaxSessionPool)
/// cache (no 128 KiB cutoff) and custom highlighters through `SPAN_CACHE`.
pub(super) fn resolve_editor_shared_spans(
    source: Option<&HighlightSource>,
    extra_key: Option<u64>,
    lang: Option<&str>,
    theme: &SyntaxTheme,
    edit: &rune::TextEdit,
    active_line: usize,
) -> (SharedSpans, Option<(u64, u64)>) {
    let is_builtin = match source {
        None => true,
        Some(HighlightSource::Syntax(h)) => h.is_builtin(),
        Some(HighlightSource::Spans { .. }) => false,
    };
    if is_builtin {
        let Some(lang) = lang.filter(|l| crate::syntax::known(l)) else {
            return (SharedSpans::EMPTY, None);
        };
        #[cfg(feature = "syntax")]
        {
            return session_cache::resolve_editor_spans(edit, lang, theme, active_line);
        }
        #[cfg(not(feature = "syntax"))]
        {
            let _ = (lang, active_line);
            return (SharedSpans::EMPTY, None);
        }
    }
    (SharedSpans::from_shared(resolve_spans(source, extra_key, lang, theme, &edit.text)), None)
}

/// The spans cached under `key` for exactly this highlighter `id`, `lang`, `theme_hash` and
/// `code`, or `compute`'s `(src, spans, provisional)`, caching settled results for the next call.
///
/// Charges `src.len()` against `SPAN_CACHE`'s 1 MiB eviction cap while reporting only disjoint
/// span bytes on `SPAN_CACHE`'s `Budget` lease; `SharedSource` leases `src.len()` directly on
/// `SYNTAX_GAUGE` once for the lifetime of the shared `Rc`.
fn cached(
    key: u64,
    id: u64,
    lang: Option<&str>,
    theme_hash: u64,
    code: &str,
    compute: impl FnOnce() -> (Rc<SharedSource>, Rc<[Span]>, bool),
) -> Rc<[Span]> {
    if let Some(hit) = SPAN_CACHE.with_borrow_mut(|c| {
        c.get(&key)
            .filter(|e| e.id == id && e.lang.as_deref() == lang && e.theme_hash == theme_hash && e.src.as_str() == code)
            .map(|e| Rc::clone(&e.spans))
    }) {
        return hit;
    }
    let (src, spans, provisional) = compute();
    if provisional {
        return spans;
    }
    let disjoint_bytes = lang.map_or(0, str::len) + spans.len() * size_of::<Span>() + 96;
    let budget_bytes = src.len() + disjoint_bytes;
    let entry = SpanEntry { id, lang: lang.map(Into::into), theme_hash, src, spans: Rc::clone(&spans) };
    SPAN_CACHE.with_borrow_mut(|c| c.insert_with_weights(key, entry, budget_bytes, disjoint_bytes));
    spans
}

#[cfg(test)]
pub(super) fn rest_span_cache() {
    with_span_cache(Budget::rest);
}

#[cfg(test)]
pub(super) fn span_cache_stats() -> (usize, usize, usize, usize) {
    SPAN_CACHE.with_borrow(|c| (c.keys().count(), c.bytes(), c.gauge_payload_bytes(), c.gauge_bytes()))
}

#[cfg(test)]
pub(super) fn cached_syntax_src(
    highlighter: &Highlighter,
    extra_key: Option<u64>,
    lang: Option<&str>,
    theme: &SyntaxTheme,
    code: &str,
) -> Option<Rc<SharedSource>> {
    let code = crate::syntax::coloured_prefix(code);
    let theme_hash = hash_of(*theme);
    let hl_id = crate::syntax::cache_id_with_web_gen(hash_of((
        highlighter.is_builtin(),
        highlighter.id(),
        extra_key,
    )));
    let key = hash_of((0u8, hl_id, lang, theme_hash, code));
    SPAN_CACHE.with_borrow(|c| {
        c.peek(&key)
            .filter(|e| {
                e.id == hl_id && e.lang.as_deref() == lang && e.theme_hash == theme_hash && e.src.as_str() == code
            })
            .map(|e| Rc::clone(&e.src))
    })
}
