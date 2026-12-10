//! Syntax highlighting for code: kinds of token ([`Syntax`]) over byte ranges, coloured by a
//! [`SyntaxTheme`]. `Markdown` colours its code fences with it, and the same
//! output paints any other text, such as code in a composer or a diff.
//!
//! Use [`SyntaxSession`] (and [`SyntaxSessionPool`] for multiple files or diff sides) for
//! incremental, viewport-prioritized highlighting with **no** whole-document byte or token cap.
//! Use [`Highlighter`] for synchronous widget callbacks (`Markdown`, `CodeEditor`, `DiffView`)
//! and custom closure highlighters; its built-in cache keeps a `128 KiB` / `32,768`-range work
//! ceiling so oversized pasted fences never stall a frame.
//!
//! ```
//! # use rune_kit_core::{Kit, syntax::{Highlight, Highlighter, SyntaxSession, SyntaxTheme}};
//! # let kit = Kit::neutral(true);
//! # let (code, code_start) = ("fn main() {}", 0);
//! # fn my_brainfuck(_: &str) -> Vec<Highlight> { Vec::new() }
//! // Canonical incremental session (no 128 KiB cutoff):
//! let mut session = SyntaxSession::new(Some("rust"), code);
//! session.flush();
//! let theme = SyntaxTheme::from_kit(&kit);
//! let (_, spans) = session.line_spans(0, &theme, code_start).unwrap();
//! # let _ = spans;
//! // Bounded (128 KiB) widget callback fallback for custom highlighters:
//! let mine = Highlighter::new(|lang, code| match lang {
//!     Some("brainfuck") => my_brainfuck(code),
//!     _ => Highlighter::builtin().highlight(lang, code).to_vec(),
//! });
//! # let _ = mine;
//! ```
//!
//! **Languages.** The built-in highlighter is the one OpenCode's desktop app draws with:
//! Pierre's Highlights ([`rune_highlights`]), 80 hand-written lexers translated to Rust at
//! build time, under the same names and aliases (see [`known`]): C, C++, C#, Java, Kotlin, Go,
//! Rust, Swift, Python, Ruby, PHP, Lua, shell, PowerShell, SQL, the web languages and their
//! frameworks, data and config formats, Dockerfiles and Makefiles, and more. [`lang_for_path`]
//! names a file's language as Desktop's diffs and file views do. Anything else, and code with
//! no language, stays plain: a fence without a language is as often program output or prose as
//! code, so guessing would colour text that isn't code.
//!
//! **Kinds.** Each lexer token (a Zed capture name such as `keyword.control`) maps to the
//! [`Syntax`] kind whose colour Desktop's theme gives it ([`kind`]), so a theme that colours
//! the kinds as Desktop's `syntax-*` tokens matches it token for token.
//!
//! **Cost.** The lexers move only forward and run in linear time, 0.1 to 0.6 ms per thousand
//! lines in an optimised build. [`SyntaxSession`] tokenizes arbitrary-sized documents incrementally
//! within a caller-supplied [`StepBudget`]. [`Highlighter::highlight`] intentionally caps synchronous
//! widget callbacks to the first 128 KiB (cut at a line end) and 32,768 coloured ranges, caching
//! results per highlighter, language, and code (every source the last two commits drew, plus others
//! up to a memory budget) and streaming growing code blocks through a bounded [`SyntaxSession`] LRU.
//! Live streaming fences can call [`Highlighter::highlight_streaming`] to reuse that session LRU
//! without inserting superseded prefixes into the settled cache.

mod paths;
#[cfg(feature = "syntax")]
mod session;
#[cfg(all(test, feature = "syntax"))]
mod session_tests;
#[cfg(feature = "syntax")]
mod stream;
mod theme;

use std::any::TypeId;
use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;
#[cfg(feature = "syntax")]
use std::sync::OnceLock;

use rune::Color;
#[cfg(feature = "syntax")]
use rune_highlights::{Lang, Token};

use crate::budget::Budget;

pub use paths::lang_for_path;
#[cfg(feature = "syntax")]
pub use rune_highlights::{
    EditError, EditReport, HighlightSession, LEXER_DIGEST, LineBytePos, LineChange, LineEnding,
    LineStatus, LineTokens, SessionConfig, SessionEdit, SessionPhase, SessionStamp, StepBudget,
    StepResult, Utf16Pos,
};
#[cfg(feature = "syntax")]
pub use session::{LineHighlights, SyntaxSession, SyntaxSessionPool};
pub use theme::SyntaxTheme;

/// A kind of token in code, each with its own colour in a [`SyntaxTheme`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Syntax {
    /// Keywords, preprocessor directives, markup tags, CSS selectors and a link's target.
    Keyword,
    /// String and character literals, and literal text.
    String,
    /// Numbers, booleans and other constants, escapes, labels and namespaces.
    Number,
    /// Comments.
    Comment,
    /// Types, classes, constructors, enums and components.
    Type,
    /// Functions where they are called or defined, and CSS ids.
    Function,
    /// Properties and object or JSON keys.
    Property,
    /// Brackets, separators and list markers.
    Punctuation,
    /// A diff's added lines.
    Inserted,
    /// A diff's removed lines.
    Deleted,
    /// A function's parameters where it's defined (TextMate's `variable.parameter`), in the
    /// text colour by default.
    Parameter,
    /// A Markdown heading's whole line (TextMate's `markup.heading`, Zed's `title`), which
    /// editors often draw bold as well.
    Heading,
    /// A Markdown link's text.
    Link,
    /// Operators, and CSS pseudo-classes.
    Operator,
    /// Regular expression literals.
    Regex,
    /// Markup attributes and CSS classes.
    Attribute,
    /// Variables.
    Variable,
}

impl Syntax {
    pub(crate) const COUNT: usize = 17;
}

/// What colours a highlighted range: a kind of token, coloured by the [`SyntaxTheme`] in use,
/// or a colour of the highlighter's own.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Paint {
    Kind(Syntax),
    Color(Color),
}

impl From<Syntax> for Paint {
    fn from(k: Syntax) -> Paint {
        Paint::Kind(k)
    }
}

impl From<Color> for Paint {
    fn from(c: Color) -> Paint {
        Paint::Color(c)
    }
}

/// A highlighted byte range of the code.
pub type Highlight = (Range<usize>, Paint);

/// Bytes coloured per source; past this (cut at a line end) the code draws plain.
const MAX_SOURCE: usize = 128 * 1024;
/// Coloured ranges per source; past this the code draws plain.
pub(crate) const MAX_TOKENS: usize = 32 * 1024;

/// Whether the built-in highlighter colours `lang`, a fence's language name or alias
/// (case-insensitive): `rust`/`rs`, `ts`/`typescript`, `c++`/`cpp`, `c#`/`cs`, `kotlin`/`kt`,
/// `rb`, `php`, `lua`, `sh`/`bash`/`zsh`, `ps1`, `dockerfile`, `makefile`, `yml` and the rest
/// of Highlights' 211 names. Not `text` or `plain`. Returns `false` when the `syntax` feature is
/// disabled.
pub fn known(lang: &str) -> bool {
    #[cfg(feature = "syntax")]
    {
        Lang::from_name(lang).is_some_and(|l| l != Lang::PLAIN)
    }
    #[cfg(not(feature = "syntax"))]
    {
        let _ = lang;
        false
    }
}

/// Lexes `code`'s first 128 KiB (cut at a line end) through the thread-local one-shot lexer
/// without inserting into [`CACHE`], `LEXERS.last`, or streaming sessions.
#[cfg(feature = "syntax")]
pub(crate) fn lex_builtin_uncached(lang: Option<&str>, code: &str) -> Vec<(Range<usize>, Token)> {
    let Some(lang) = lang.and_then(Lang::from_name).filter(|&l| l != Lang::PLAIN) else {
        return Vec::new();
    };
    let code = coloured_prefix(code);
    if code.is_empty() {
        return Vec::new();
    }
    stream::lex_uncached(lang, code)
}

/// Built-in highlights directly as `Rc<[Highlight]>` for an already-bounded `code` slice,
/// avoiding an intermediate `Vec` copy on streamed blocks.
fn builtin_rc(lang: Option<&str>, code: &str) -> Rc<[Highlight]> {
    #[cfg(feature = "syntax")]
    {
        let Some(lang) = lang.and_then(Lang::from_name).filter(|&l| l != Lang::PLAIN) else { return Rc::from([]) };
        if code.is_empty() {
            return Rc::from([]);
        }
        LEXERS.with_borrow_mut(|l| l.highlights_rc(lang, code))
    }
    #[cfg(not(feature = "syntax"))]
    {
        let _ = (lang, code);
        Rc::from([])
    }
}

fn builtin_streaming_rc(lang: Option<&str>, code: &str) -> Rc<[Highlight]> {
    #[cfg(feature = "syntax")]
    {
        let Some(lang) = lang.and_then(Lang::from_name).filter(|&l| l != Lang::PLAIN) else { return Rc::from([]) };
        if code.is_empty() {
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

fn builtin_streaming_certified_spans(
    lang: Option<&str>,
    code: &str,
    theme: &SyntaxTheme,
    offset: usize,
) -> rune::text::CertifiedSpans {
    #[cfg(feature = "syntax")]
    {
        let Some(lang) = lang.and_then(Lang::from_name).filter(|&l| l != Lang::PLAIN) else {
            return rune::text::CertifiedSpans::new();
        };
        if code.is_empty() {
            return rune::text::CertifiedSpans::new();
        }
        LEXERS.with_borrow_mut(|l| l.certified_spans_streaming(lang, code, theme, offset))
    }
    #[cfg(not(feature = "syntax"))]
    {
        let _ = (lang, code, theme, offset);
        rune::text::CertifiedSpans::new()
    }
}

fn builtin_streaming_color_spans(
    lang: Option<&str>,
    code: &str,
    theme: &SyntaxTheme,
    offset: usize,
) -> Rc<[rune::ColorSpan]> {
    #[cfg(feature = "syntax")]
    {
        let Some(lang) = lang.and_then(Lang::from_name).filter(|&l| l != Lang::PLAIN) else {
            return Rc::from([]);
        };
        if code.is_empty() {
            return Rc::from([]);
        }
        LEXERS.with_borrow_mut(|l| l.color_spans_streaming(lang, code, theme, offset))
    }
    #[cfg(not(feature = "syntax"))]
    {
        let _ = (lang, code, theme, offset);
        Rc::from([])
    }
}

/// The kind Desktop's highlight theme (`highlight-theme.tsx`) colours a lexer token as: its
/// capture name's, or failing that its nearest parent's (`keyword.control` is `keyword`).
/// `None` for text drawn in the code's own colour (embedded code, emphasis, JSX text).
#[cfg(feature = "syntax")]
pub fn kind(token: Token) -> Option<Syntax> {
    static TABLE: OnceLock<Box<[Option<Syntax>]>> = OnceLock::new();
    TABLE.get_or_init(|| Token::all().map(|t| resolve(t.name())).collect())[token.index()]
}

#[cfg(feature = "syntax")]
fn resolve(mut name: &str) -> Option<Syntax> {
    loop {
        if let Ok(idx) = KINDS.binary_search_by_key(&name, |(n, _)| *n) {
            return KINDS[idx].1;
        }
        name = &name[..name.rfind('.')?];
    }
}

/// Desktop's theme, capture name to kind; names not here take their parent's.
#[cfg(feature = "syntax")]
const KINDS: &[(&str, Option<Syntax>)] = {
    use Syntax::*;
    &[
        ("attribute", Some(Attribute)),
        ("boolean", Some(Number)),
        ("comment", Some(Comment)),
        ("constant", Some(Number)),
        ("constructor", Some(Type)),
        ("diff.minus", Some(Deleted)),
        ("diff.plus", Some(Inserted)),
        ("embedded", None),
        ("emphasis", None),
        ("enum", Some(Type)),
        ("function", Some(Function)),
        ("hint", Some(Comment)),
        ("keyword", Some(Keyword)),
        ("keyword.operator", Some(Operator)),
        ("label", Some(Number)),
        ("link_text", Some(Link)),
        ("link_uri", Some(Keyword)),
        ("namespace", Some(Number)),
        ("number", Some(Number)),
        ("operator", Some(Operator)),
        ("predictive", Some(Comment)),
        ("preproc", Some(Keyword)),
        ("primary", Some(Link)),
        ("property", Some(Property)),
        ("punctuation", Some(Punctuation)),
        ("punctuation.special", Some(Keyword)),
        ("selector", Some(Keyword)),
        ("selector.class", Some(Attribute)),
        ("selector.id", Some(Function)),
        ("selector.pseudo", Some(Operator)),
        ("string", Some(String)),
        ("string.escape", Some(Number)),
        ("string.regex", Some(Regex)),
        ("string.special", Some(Number)),
        ("tag", Some(Keyword)),
        ("tag.component.jsx", Some(Type)),
        ("text", None),
        ("text.literal", Some(String)),
        ("title", Some(Heading)),
        ("type", Some(Type)),
        ("variable", Some(Variable)),
        ("variable.parameter", Some(Parameter)),
        ("variable.special", Some(Number)),
        ("variant", Some(Number)),
    ]
};

#[cfg(feature = "syntax")]
use stream::LEXERS;
#[cfg(all(test, feature = "syntax"))]
use stream::{CachedStream, Lexers, MAPPED_TOKENS, MAX_LAST, MAX_STREAMS, STREAM_CACHE_BYTES, push_highlights};

/// How much of `src` gets colour: all of it, or up to the last line end within [`MAX_SOURCE`].
fn coloured_len(src: &str) -> usize {
    if src.len() <= MAX_SOURCE {
        return src.len();
    }
    src.as_bytes()[..MAX_SOURCE].iter().rposition(|&b| b == b'\n').unwrap_or(0)
}

/// The slice of `src` that gets colour: all of it, or up to the last line end within [`MAX_SOURCE`].
#[inline]
pub(crate) fn coloured_prefix(src: &str) -> &str {
    &src[..coloured_len(src)]
}

type HighlightFn = dyn Fn(Option<&str>, &str) -> Vec<Highlight>;

/// Turns code into highlights: the built-in one ([`Highlighter::builtin`], the default), or an
/// app's own function, such as a syntect or tree-sitter highlighter.
///
/// The function gets the code's language as written (a fence's first info word, `None` when
/// it has none) and the code, and returns byte ranges of it with a [`Paint`]. Ranges may come
/// in any order; ones out of bounds, inside a character, empty or overlapping an earlier one
/// are dropped.
///
/// Output is cached per highlighter, language and code. Highlighters made from the same closure
/// share that cache, so one whose output depends on what it captures (a light or dark theme,
/// say) must name that with [`key`](Self::key).
#[derive(Clone)]
pub struct Highlighter {
    f: Option<Rc<HighlightFn>>,
    id: u64,
}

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
        let code = coloured_prefix(code);
        let key = hash_of((self.id, lang, code));
        if let Some(hit) = CACHE.with_borrow_mut(|c| {
            c.get(&key)
                .filter(|e| e.id == self.id && e.lang.as_deref() == lang && e.src.as_str() == code)
                .map(|e| (Rc::clone(&e.src), Rc::clone(&e.out)))
        }) {
            return hit;
        }
        let out: Rc<[Highlight]> = match &self.f {
            None => builtin_rc(lang, code),
            Some(f) => tidy(f(lang, code), code).into(),
        };
        let src = SharedSource::new(code);
        let disjoint_bytes = lang.map_or(0, str::len) + out.len() * size_of::<Highlight>() + 96;
        let budget_bytes = src.len() + disjoint_bytes;
        CACHE.with_borrow_mut(|c| {
            c.insert_with_weights(
                key,
                Entry {
                    id: self.id,
                    lang: lang.map(Into::into),
                    src: Rc::clone(&src),
                    out: Rc::clone(&out),
                },
                budget_bytes,
                disjoint_bytes,
            );
        });
        (src, out)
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
            return Rc::from([]);
        }
        let code = coloured_prefix(code);
        if code.is_empty() {
            return Rc::from([]);
        }
        let theme_hash = hash_of(*theme);
        let key = hash_of((self.id, lang, theme_hash, offset, code));
        if let Some(hit) = SHARED_SPAN_CACHE.with_borrow_mut(|c| {
            c.get(&key)
                .filter(|e| {
                    e.id == self.id
                        && e.lang.as_deref() == lang
                        && e.theme_hash == theme_hash
                        && e.offset == offset
                        && e.src.as_str() == code
                })
                .and_then(|e| match &e.spans {
                    CachedThemedSpans::Full(s) => Some(Rc::clone(s)),
                    CachedThemedSpans::Color(_) => None,
                })
        }) {
            return hit;
        }
        let (src, highlights) = self.highlight_with_src(lang, code);
        let spans: Rc<[rune::Span]> = theme.spans(&highlights, offset).into();
        let disjoint_bytes = lang.map_or(0, str::len) + spans.len() * size_of::<rune::Span>() + 96;
        let budget_bytes = src.len() + disjoint_bytes;
        SHARED_SPAN_CACHE.with_borrow_mut(|c| {
            c.insert_with_weights(
                key,
                ThemedSpanEntry {
                    id: self.id,
                    lang: lang.map(Into::into),
                    theme_hash,
                    offset,
                    src,
                    spans: CachedThemedSpans::Full(Rc::clone(&spans)),
                },
                budget_bytes,
                disjoint_bytes,
            );
        });
        spans
    }

    /// Cached 24-byte `Rc<[rune::ColorSpan]>` for `code`'s first 128 KiB when `!theme.has_weights()`,
    /// or `None` when `theme` configures per-kind font weights.
    pub fn shared_color_spans(&self, lang: Option<&str>, code: &str, theme: &SyntaxTheme, offset: usize) -> Option<Rc<[rune::ColorSpan]>> {
        if theme.has_weights() { return None; }
        if self.is_builtin() && !lang.is_some_and(known) { return Some(Rc::from([])); }
        let code = coloured_prefix(code);
        if code.is_empty() { return Some(Rc::from([])); }
        let theme_hash = hash_of(*theme);
        let key = hash_of((self.id, lang, theme_hash, offset, code, 1u8));
        if let Some(hit) = SHARED_SPAN_CACHE.with_borrow_mut(|c| {
            c.get(&key)
                .filter(|e| e.id == self.id && e.lang.as_deref() == lang && e.theme_hash == theme_hash && e.offset == offset && e.src.as_str() == code)
                .and_then(|e| match &e.spans {
                    CachedThemedSpans::Color(s) => Some(Rc::clone(s)),
                    CachedThemedSpans::Full(_) => None,
                })
        }) {
            return Some(hit);
        }
        let (src, highlights) = self.highlight_with_src(lang, code);
        let spans: Rc<[rune::ColorSpan]> = theme.color_spans(&highlights, offset).into();
        let disjoint_bytes = lang.map_or(0, str::len) + spans.len() * size_of::<rune::ColorSpan>() + 96;
        let budget_bytes = src.len() + disjoint_bytes;
        SHARED_SPAN_CACHE.with_borrow_mut(|c| {
            c.insert_with_weights(
                key,
                ThemedSpanEntry {
                    id: self.id,
                    lang: lang.map(Into::into),
                    theme_hash,
                    offset,
                    src,
                    spans: CachedThemedSpans::Color(Rc::clone(&spans)),
                },
                budget_bytes,
                disjoint_bytes,
            );
        });
        Some(spans)
    }

    /// Compact 24-byte `Rc<[rune::ColorSpan]>` for a still-growing streaming code prefix when
    /// `!theme.has_weights()`, reusing [`Highlighter::builtin`]'s incremental settled-line frontier.
    pub fn color_spans_streaming(&self, lang: Option<&str>, code: &str, theme: &SyntaxTheme, offset: usize) -> Option<Rc<[rune::ColorSpan]>> {
        if theme.has_weights() { return None; }
        if self.f.is_some() { return self.shared_color_spans(lang, code, theme, offset); }
        let code = coloured_prefix(code);
        if code.is_empty() { return Some(Rc::from([])); }
        Some(builtin_streaming_color_spans(lang, code, theme, offset))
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
        if self.f.is_some() {
            return self.certified_spans(lang, code, theme, offset);
        }
        let code = coloured_prefix(code);
        if code.is_empty() {
            return rune::text::CertifiedSpans::new();
        }
        builtin_streaming_certified_spans(lang, code, theme, offset)
    }

    /// Whether this is [`Highlighter::builtin`], which leaves languages [`known`] doesn't list plain.
    pub fn is_builtin(&self) -> bool {
        self.f.is_none()
    }

    #[cfg(feature = "studio")]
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

/// An app highlighter's ranges, sorted, in bounds, on character boundaries and not
/// overlapping, at most [`MAX_TOKENS`] of them.
fn tidy(mut v: Vec<Highlight>, src: &str) -> Vec<Highlight> {
    v.retain(|(r, _)| r.start < r.end && r.end <= src.len() && src.is_char_boundary(r.start) && src.is_char_boundary(r.end));
    v.sort_by_key(|(r, _)| r.start);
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

pub(crate) static SYNTAX_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.kit.syntax");

/// Reference-counted syntax source text carrying its own [`procwatch::Lease`] on [`SYNTAX_GAUGE`].
///
/// Sharing `Rc<SharedSource>` across `CACHE`, `SHARED_SPAN_CACHE`, and `code_editor::SPAN_CACHE`
/// leases `text.len()` exactly once while any cache pins the source and releases it only when the
/// last `Rc` drops, regardless of eviction order.
pub(crate) struct SharedSource {
    text: Box<str>,
    _lease: procwatch::Lease,
}

impl SharedSource {
    pub(crate) fn new(code: &str) -> Rc<Self> {
        let text: Box<str> = code.into();
        let mut lease = procwatch::Lease::empty(&SYNTAX_GAUGE);
        lease.set(text.len());
        Rc::new(Self { text, _lease: lease })
    }

    #[inline]
    pub(crate) fn as_str(&self) -> &str {
        &self.text
    }

    #[cfg(test)]
    pub(crate) fn leased_bytes(&self) -> usize {
        self._lease.bytes()
    }
}

impl std::ops::Deref for SharedSource {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        &self.text
    }
}

/// Estimated bytes of highlights kept beyond those on screen (see [`Budget`]).
const CACHE_BYTES: usize = 2 << 20;

struct Entry {
    id: u64,
    lang: Option<Box<str>>,
    src: Rc<SharedSource>,
    out: Rc<[Highlight]>,
}

const SHARED_SPAN_CACHE_BYTES: usize = 1 << 20;

enum CachedThemedSpans {
    Full(Rc<[rune::Span]>),
    Color(Rc<[rune::ColorSpan]>),
}

struct ThemedSpanEntry {
    id: u64,
    lang: Option<Box<str>>,
    theme_hash: u64,
    offset: usize,
    src: Rc<SharedSource>,
    spans: CachedThemedSpans,
}

pub(crate) fn rest_syntax_cache() {
    CACHE.try_with(|c| {
        if let Ok(mut c) = c.try_borrow_mut() { c.rest(); }
    }).ok();
    SHARED_SPAN_CACHE.try_with(|c| {
        if let Ok(mut c) = c.try_borrow_mut() { c.rest(); }
    }).ok();
    #[cfg(feature = "syntax")]
    LEXERS.try_with(|l| {
        if let Ok(mut l) = l.try_borrow_mut() { l.rest(); }
    }).ok();
}

/// Soft-trims syntax caches on this thread: sweeps stale entries from the settled highlight cache
/// and streaming lexer LRU, shrinks oversized scratch buffers with hysteresis, and compacts idle
/// one-shot lexer memory while keeping active streaming state warm.
pub fn trim_unused() {
    CACHE.try_with(|c| {
        if let Ok(mut c) = c.try_borrow_mut() { c.trim_unused(); }
    }).ok();
    SHARED_SPAN_CACHE.try_with(|c| {
        if let Ok(mut c) = c.try_borrow_mut() { c.trim_unused(); }
    }).ok();
    #[cfg(feature = "syntax")]
    LEXERS.try_with(|l| {
        if let Ok(mut l) = l.try_borrow_mut() { l.trim_unused(); }
    }).ok();
}

thread_local! {
    // Pure font-independent syntax highlight spans shared across windows; rested once all runtimes rest.
    static CACHE: RefCell<Budget<u64, Entry>> = {
        rune::register_thread_rest_hook(rest_syntax_cache);
        rune::register_thread_trim_hook(trim_unused);
        RefCell::new(Budget::with_gauge(CACHE_BYTES, &SYNTAX_GAUGE))
    };
    static SHARED_SPAN_CACHE: RefCell<Budget<u64, ThemedSpanEntry>> = {
        rune::register_thread_rest_hook(rest_syntax_cache);
        rune::register_thread_trim_hook(trim_unused);
        RefCell::new(Budget::with_gauge(SHARED_SPAN_CACHE_BYTES, &SYNTAX_GAUGE))
    };
}

/// A cheap content hash, shared with Markdown's block and inline keys.
pub(crate) fn hash_of(v: impl Hash) -> u64 {
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

#[cfg(all(test, feature = "syntax"))]
pub(crate) fn cache_stats() -> (usize, usize) {
    CACHE.with_borrow(|c| (c.keys().count(), c.bytes()))
}

#[cfg(all(test, feature = "syntax"))]
pub(crate) fn shared_span_cache_stats() -> (usize, usize, usize) {
    SHARED_SPAN_CACHE.with_borrow(|c| (c.keys().count(), c.bytes(), c.gauge_bytes()))
}

#[cfg(all(test, feature = "syntax"))]
pub(crate) fn cache_contains(lang: Option<&str>, code: &str) -> bool {
    let code = coloured_prefix(code);
    let key = hash_of((0u64, lang, code));
    CACHE.with_borrow(|c| {
        c.peek(&key).is_some_and(|e| e.id == 0 && e.lang.as_deref() == lang && e.src.as_str() == code)
    })
}

#[cfg(test)]
pub(crate) fn cached_src(id: u64, lang: Option<&str>, code: &str) -> Option<Rc<SharedSource>> {
    let code = coloured_prefix(code);
    let key = hash_of((id, lang, code));
    CACHE.with_borrow(|c| {
        c.peek(&key)
            .filter(|e| e.id == id && e.lang.as_deref() == lang && e.src.as_str() == code)
            .map(|e| Rc::clone(&e.src))
    })
}

#[cfg(test)]
pub(crate) fn shared_span_cached_src(
    id: u64,
    lang: Option<&str>,
    theme: &SyntaxTheme,
    offset: usize,
    code: &str,
) -> Option<Rc<SharedSource>> {
    let code = coloured_prefix(code);
    let theme_hash = hash_of(*theme);
    let key = hash_of((id, lang, theme_hash, offset, code));
    SHARED_SPAN_CACHE.with_borrow(|c| {
        c.peek(&key)
            .filter(|e| {
                e.id == id
                    && e.lang.as_deref() == lang
                    && e.theme_hash == theme_hash
                    && e.offset == offset
                    && e.src.as_str() == code
            })
            .map(|e| Rc::clone(&e.src))
    })
}

#[cfg(test)]
mod certified_tests;
#[cfg(test)]
mod tests;
