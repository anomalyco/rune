//! Cached per-revision syntax highlighting for [`CodeEditor`](super::CodeEditor): supports both
//! the built-in `rune-highlights` lexers (via [`crate::syntax::Highlighter`]) and custom
//! `Fn(&str) -> Vec<Span>` span highlighters.

use std::any::TypeId;
use std::cell::RefCell;
use std::rc::Rc;

use rune::Span;

use crate::budget::Budget;
use crate::syntax::{Highlighter, SyntaxTheme, hash_of};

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
    src: Box<str>,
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
                raw.sort_by_key(|s| s.start);
                raw.into()
            });
        }
    };
    if highlighter.is_builtin() && lang.is_none_or(|l| l.trim().is_empty()) {
        return Rc::from([]);
    }
    let theme_hash = hash_of(*theme);
    let hl_id = hash_of((highlighter.is_builtin(), highlighter.id(), extra_key));
    cached(hash_of((0u8, hl_id, lang, theme_hash, code)), hl_id, lang, theme_hash, code, || {
        let highlights = match extra_key {
            Some(ek) => highlighter.clone().key(ek).highlight(lang, code),
            None => highlighter.highlight(lang, code),
        };
        theme.spans(&highlights, 0).into()
    })
}

/// The spans cached under `key` for exactly this highlighter `id`, `lang`, `theme_hash` and
/// `code`, or `compute`'s spans, cached for the next call.
fn cached(
    key: u64,
    id: u64,
    lang: Option<&str>,
    theme_hash: u64,
    code: &str,
    compute: impl FnOnce() -> Rc<[Span]>,
) -> Rc<[Span]> {
    if let Some(hit) = SPAN_CACHE.with_borrow_mut(|c| {
        c.get(&key)
            .filter(|e| e.id == id && e.lang.as_deref() == lang && e.theme_hash == theme_hash && e.src.as_ref() == code)
            .map(|e| e.spans.clone())
    }) {
        return hit;
    }
    let spans = compute();
    let bytes = code.len() + spans.len() * size_of::<Span>() + 96;
    let entry = SpanEntry { id, lang: lang.map(Into::into), theme_hash, src: code.into(), spans: spans.clone() };
    SPAN_CACHE.with_borrow_mut(|c| c.insert(key, entry, bytes));
    spans
}
