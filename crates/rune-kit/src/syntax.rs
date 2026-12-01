//! Syntax highlighting for code: kinds of token ([`Syntax`]) over byte ranges, coloured by a
//! [`SyntaxTheme`]. [`Markdown`](crate::Markdown) colours its code fences with it, and the same
//! output paints any other text, such as code in a composer or a diff.
//!
//! ```
//! # use rune_kit::{Kit, syntax::{Highlight, Highlighter, SyntaxTheme}};
//! # let kit = Kit::neutral(true);
//! # let (code, code_start) = ("fn main() {}", 0);
//! # fn my_brainfuck(_: &str) -> Vec<Highlight> { Vec::new() }
//! // The built-in lexers, cached per (language, code):
//! let found = rune_kit::syntax::highlight(Some("rust"), code);
//! // Colour-only spans, shifted to where the code starts in a longer text:
//! let spans: Vec<rune::Span> = SyntaxTheme::from_kit(&kit).spans(&found, code_start);
//! // An app's own highlighter, falling back to the built-in one:
//! let mine = Highlighter::new(|lang, code| match lang {
//!     Some("brainfuck") => my_brainfuck(code),
//!     _ => rune_kit::syntax::builtin(lang, code),
//! });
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
//! lines in an optimised build. Only the first 128 KiB of a source (cut at a line end) and its
//! first 32,768 coloured ranges get colour; the rest draws plain. An app's highlighter gets the
//! same 128 KiB. Results are cached per highlighter, language and code (every source the last
//! two commits drew, and others up to a memory budget), so rebuilding a view highlights nothing.

mod paths;

use std::any::TypeId;
use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;
#[cfg(feature = "syntax")]
use std::sync::OnceLock;

use rune::{Color, Span, oklch};
#[cfg(feature = "syntax")]
use rune_highlights::{Lang, Stream, Token};

use crate::Kit;
use crate::budget::Budget;

pub use paths::lang_for_path;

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
const MAX_TOKENS: usize = 32 * 1024;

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

/// The built-in highlighter's highlights of `code`, in order and not overlapping, uncached:
/// empty for a language it doesn't know, when none is given, or when the `syntax` feature is
/// disabled. For an app's [`Highlighter`] to fall back on; to highlight directly, use the cached
/// [`highlight`].
pub fn builtin(lang: Option<&str>, code: &str) -> Vec<Highlight> {
    #[cfg(feature = "syntax")]
    {
        let Some(lang) = lang.and_then(Lang::from_name).filter(|&l| l != Lang::PLAIN) else { return Vec::new() };
        let code = &code[..coloured_len(code)];
        if code.is_empty() {
            return Vec::new();
        }
        LEXERS.with_borrow_mut(|l| l.highlights_vec(lang, code))
    }
    #[cfg(not(feature = "syntax"))]
    {
        let _ = (lang, code);
        Vec::new()
    }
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

/// The kind Desktop's highlight theme (`highlight-theme.tsx`) colours a lexer token as: its
/// capture name's, or failing that its nearest parent's (`keyword.control` is `keyword`).
/// `None` for text drawn in the code's own colour (embedded code, emphasis, JSX text).
#[cfg(feature = "syntax")]
pub fn kind(token: Token) -> Option<Syntax> {
    static TABLE: OnceLock<Vec<Option<Syntax>>> = OnceLock::new();
    TABLE.get_or_init(|| Token::all().map(|t| resolve(t.name())).collect())[token.index()]
}

#[cfg(feature = "syntax")]
fn resolve(mut name: &str) -> Option<Syntax> {
    loop {
        if let Some((_, k)) = KINDS.iter().find(|(n, _)| *n == name) {
            return *k;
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
const MAX_STREAMS: usize = 4;

#[cfg(feature = "syntax")]
const MAX_LAST: usize = 4;

/// Estimated bytes of cached stream state kept across concurrent streaming blocks.
#[cfg(feature = "syntax")]
const STREAM_CACHE_BYTES: usize = 4 << 20;

#[cfg(all(test, feature = "syntax"))]
thread_local! {
    static MAPPED_TOKENS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Maps lexer runs into merged [`Highlight`]s up to [`MAX_TOKENS`], setting `capped` once a
/// non-mergeable token past [`MAX_TOKENS`] stops the scan.
#[cfg(feature = "syntax")]
fn push_highlights(out: &mut Vec<Highlight>, capped: &mut bool, runs: &[(Range<usize>, Token)]) {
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

/// One active streaming lexer paired with its already-mapped settled [`Highlight`]s, so each
/// appended chunk maps only newly settled tokens and the unfinished final line.
#[cfg(feature = "syntax")]
struct CachedStream {
    stream: Stream,
    /// Settled highlights (`..settled`) followed by the last call's unfinished tail (`settled..`).
    highlights: Vec<Highlight>,
    /// How many entries of `highlights` belong to settled lines.
    settled: usize,
    /// Whether `highlights[..settled]` already hit `MAX_TOKENS` and broke.
    capped: bool,
    /// Original `end` of `highlights[settled - 1]` when the last call's tail merged into it.
    merged_tail_end: Option<usize>,
    /// Cached `Rc<[Highlight]>` for the current `highlights`, reused when nothing changed.
    rc: Option<Rc<[Highlight]>>,
    /// The `rune::commit_generation()` when this stream was last used.
    commit: u64,
}

#[cfg(feature = "syntax")]
impl CachedStream {
    fn new(lang: Lang) -> Self {
        CachedStream {
            stream: Stream::new(lang),
            highlights: Vec::new(),
            settled: 0,
            capped: false,
            merged_tail_end: None,
            rc: None,
            commit: rune::commit_generation(),
        }
    }

    fn update(&mut self, code: &str) {
        self.commit = rune::commit_generation();
        // Once settled lines already hit MAX_TOKENS and broke, any extension of that prefix
        // yields the exact same highlights without lexing or mapping more tokens.
        if self.capped && self.stream.continues(code) {
            return;
        }
        let had_tail = self.highlights.len() > self.settled || self.merged_tail_end.is_some();
        let step = self.stream.highlight_runs(code);
        if !step.reset() && !had_tail && step.newly_settled().is_empty() && step.tail().is_empty() {
            return;
        }
        self.rc = None;
        if step.reset() {
            self.highlights.clear();
            self.settled = 0;
            self.capped = false;
            self.merged_tail_end = None;
        } else {
            self.highlights.truncate(self.settled);
            if let Some(end) = self.merged_tail_end.take()
                && let Some(last) = self.highlights.last_mut()
            {
                last.0.end = end;
            }
        }
        push_highlights(&mut self.highlights, &mut self.capped, step.newly_settled());
        self.settled = self.highlights.len();
        if !self.capped && !step.tail().is_empty() {
            let saved_end = self.highlights.last().map(|(r, _)| r.end);
            let mut tail_capped = false;
            push_highlights(&mut self.highlights, &mut tail_capped, step.tail());
            if let (Some(orig), Some(cur)) = (saved_end, self.settled.checked_sub(1).and_then(|i| self.highlights.get(i)))
                && cur.0.end != orig
            {
                self.merged_tail_end = Some(orig);
            }
        }
    }

    fn rc(&mut self) -> Rc<[Highlight]> {
        self.rc.get_or_insert_with(|| Rc::from(self.highlights.as_slice())).clone()
    }

    fn bytes(&self) -> usize {
        self.stream.settled_bytes()
            + self.highlights.capacity() * size_of::<Highlight>()
            + self.highlights.len() * size_of::<(Range<usize>, Token)>()
            + 512 * 1024
    }
}

#[cfg(feature = "syntax")]
thread_local! {
    static LEXERS: RefCell<Lexers> = {
        rune::register_thread_rest_hook(rest_syntax_cache);
        RefCell::new(Lexers::default())
    };
}

/// The thread's lexers: one for whole sources, and a small LRU of [`CachedStream`]s for sources
/// growing at their end (code blocks streaming in), which then lex and map only their new lines.
#[cfg(feature = "syntax")]
#[derive(Default)]
struct Lexers {
    whole: rune_highlights::Highlighter,
    /// Active streaming sources (MRU at the back), bounded by `MAX_STREAMS` and `STREAM_CACHE_BYTES`.
    streams: Vec<CachedStream>,
    /// Recent whole sources (MRU at the back), to spot ones that grow into streams.
    last: Vec<(Lang, String)>,
}

#[cfg(feature = "syntax")]
impl Lexers {
    fn stream_for(&mut self, lang: Lang, code: &str) -> Option<usize> {
        // 1. Existing stream that continues `code` (longest settled prefix wins; ties go to MRU).
        let existing = self
            .streams
            .iter()
            .enumerate()
            .filter(|(_, s)| s.stream.lang() == lang && s.stream.continues(code))
            .max_by_key(|(i, s)| (s.stream.settled_bytes(), *i))
            .map(|(i, _)| i);
        if let Some(i) = existing {
            let back = self.streams.len() - 1;
            if i != back {
                self.streams[i..].rotate_left(1);
            }
            return Some(back);
        }

        // 2. A recent whole source that `code` strictly extends with at least one finished line.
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
            self.streams.push(CachedStream::new(lang));
            self.evict_streams();
            return Some(self.streams.len() - 1);
        }

        // 3. One-shot source: remember it in `last` to detect growth on the next chunk.
        self.remember_last(lang, code);
        None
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
            return;
        }
        if self.last.len() >= MAX_LAST {
            self.last.rotate_left(1);
            let back = self.last.last_mut().unwrap();
            back.0 = lang;
            back.1.clear();
            back.1.push_str(code);
            if back.1.capacity() > 4096 && back.1.capacity() > code.len().saturating_mul(4) {
                back.1.shrink_to_fit();
            }
        } else {
            self.last.push((lang, code.to_owned()));
        }
    }

    fn stream_bytes(&self) -> usize {
        self.streams.iter().map(CachedStream::bytes).sum()
    }

    fn evict_streams(&mut self) {
        while self.streams.len() > MAX_STREAMS
            || (self.streams.len() > 1 && self.stream_bytes() > STREAM_CACHE_BYTES)
        {
            self.streams.remove(0);
        }
    }

    fn highlights_vec(&mut self, lang: Lang, code: &str) -> Vec<Highlight> {
        if let Some(i) = self.stream_for(lang, code) {
            self.streams[i].update(code);
            let out = self.streams[i].highlights.clone();
            self.evict_streams();
            return out;
        }
        let tokens = self.whole.highlight(lang, code);
        let mut out = Vec::with_capacity(tokens.len().min(MAX_TOKENS));
        let mut capped = false;
        push_highlights(&mut out, &mut capped, &tokens);
        out
    }

    fn highlights_rc(&mut self, lang: Lang, code: &str) -> Rc<[Highlight]> {
        if let Some(i) = self.stream_for(lang, code) {
            self.streams[i].update(code);
            let out = self.streams[i].rc();
            self.evict_streams();
            return out;
        }
        let tokens = self.whole.highlight(lang, code);
        let mut out = Vec::with_capacity(tokens.len().min(MAX_TOKENS));
        let mut capped = false;
        push_highlights(&mut out, &mut capped, &tokens);
        out.into()
    }

    fn rest(&mut self) {
        let now = rune::commit_generation();
        self.streams.retain(|s| now > 0 && s.commit == now);
        self.streams.shrink_to_fit();
        self.last.clear();
        self.last.shrink_to_fit();
    }
}

/// How much of `src` gets colour: all of it, or up to the last line end within [`MAX_SOURCE`].
fn coloured_len(src: &str) -> usize {
    if src.len() <= MAX_SOURCE {
        return src.len();
    }
    src.as_bytes()[..MAX_SOURCE].iter().rposition(|&b| b == b'\n').unwrap_or(0)
}

/// [`builtin`], cached per language and code: the same call with the same code returns the
/// same `Rc` without highlighting again.
pub fn highlight(lang: Option<&str>, code: &str) -> Rc<[Highlight]> {
    Highlighter::builtin().highlight(lang, code)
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
        let code = &code[..coloured_len(code)];
        let key = hash_of((self.id, lang, code));
        if let Some(out) = CACHE.with_borrow_mut(|c| {
            c.get(&key)
                .filter(|e| e.id == self.id && e.lang.as_deref() == lang && e.src == code)
                .map(|e| e.out.clone())
        }) {
            return out;
        }
        let out: Rc<[Highlight]> = match &self.f {
            None => builtin_rc(lang, code),
            Some(f) => tidy(f(lang, code), code).into(),
        };
        let bytes = code.len() + out.len() * size_of::<Highlight>() + 96;
        CACHE.with_borrow_mut(|c| {
            c.insert(key, Entry { id: self.id, lang: lang.map(Into::into), src: code.to_owned(), out: out.clone() }, bytes);
        });
        out
    }

    /// Whether this is [`Highlighter::builtin`], which leaves languages [`known`] doesn't list plain.
    pub fn is_builtin(&self) -> bool {
        self.f.is_none()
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

/// Estimated bytes of highlights kept beyond those on screen (see [`Budget`]).
const CACHE_BYTES: usize = 4 << 20;

struct Entry {
    id: u64,
    lang: Option<Box<str>>,
    src: String,
    out: Rc<[Highlight]>,
}

fn rest_syntax_cache() {
    CACHE.try_with(|c| {
        if let Ok(mut c) = c.try_borrow_mut() { c.rest(); }
    }).ok();
    #[cfg(feature = "syntax")]
    LEXERS.try_with(|l| {
        if let Ok(mut l) = l.try_borrow_mut() { l.rest(); }
    }).ok();
}

thread_local! {
    static CACHE: RefCell<Budget<u64, Entry>> = {
        rune::register_thread_rest_hook(rest_syntax_cache);
        RefCell::new(Budget::new(CACHE_BYTES))
    };
}

/// A cheap content hash, shared with Markdown's block and inline keys.
pub(crate) fn hash_of(v: impl Hash) -> u64 {
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

/// A colour per kind of token, and optionally a weight. [`SyntaxTheme::from_kit`] follows the
/// kit's light or dark theme; [`SyntaxTheme::with`] overrides one kind's colour.
///
/// Highlighting changes colour only unless a theme gives a kind a weight
/// ([`with_weight`](Self::with_weight)), as Desktop bolds Markdown headings; in a monospace
/// face whose bold keeps the same advances, that still moves no glyph.
#[derive(Clone, Copy, Debug, PartialEq, Hash)]
pub struct SyntaxTheme {
    colors: [Color; Syntax::COUNT],
    /// Font weight per kind; 0 keeps the text's.
    weights: [u16; Syntax::COUNT],
}

impl SyntaxTheme {
    /// Muted token colours: the familiar hues (violet keywords, green strings, orange numbers,
    /// teal types, blue functions, rose properties) at one lightness a step from the text's, so
    /// contrast follows the theme. Comments and punctuation are the theme's quieter text greys,
    /// and a diff's lines its success and danger colours.
    ///
    /// The hues are fixed rather than taken from the theme's status colours: those vary too much
    /// between themes (OpenCode's "info" is magenta) to keep the token kinds apart.
    pub fn from_kit(k: &Kit) -> SyntaxTheme {
        let c = &k.c;
        let text_l = c.text_base.to_oklab()[0];
        let (l, chroma) =
            if k.dark { ((text_l - 0.16).clamp(0.62, 0.84), 0.1) } else { ((text_l + 0.3).clamp(0.38, 0.52), 0.12) };
        let paint = |h: f32| oklch(l, chroma, h);
        let mut s = [c.text_base; Syntax::COUNT];
        s[Syntax::Keyword as usize] = paint(305.0);
        s[Syntax::String as usize] = paint(145.0);
        s[Syntax::Number as usize] = paint(60.0);
        s[Syntax::Comment as usize] = c.text_muted.mix(c.text_faint, 0.4);
        s[Syntax::Type as usize] = paint(195.0);
        s[Syntax::Function as usize] = paint(255.0);
        s[Syntax::Property as usize] = paint(15.0);
        s[Syntax::Punctuation as usize] = c.text_muted;
        s[Syntax::Inserted as usize] = c.success.icon;
        s[Syntax::Deleted as usize] = c.danger.icon;
        s[Syntax::Heading as usize] = paint(335.0);
        s[Syntax::Link as usize] = paint(225.0);
        s[Syntax::Operator as usize] = c.text_muted.mix(c.text_base, 0.5);
        s[Syntax::Regex as usize] = paint(170.0);
        s[Syntax::Attribute as usize] = paint(40.0);
        s[Syntax::Variable as usize] = c.text_base.mix(c.text_contrast, 0.25);
        SyntaxTheme { colors: s, weights: [0; Syntax::COUNT] }
    }

    /// Rune's neutral light or dark look ([`Kit::neutral`]'s tokens), for apps without a kit.
    pub fn neutral(dark: bool) -> SyntaxTheme {
        SyntaxTheme::from_kit(&Kit::neutral(dark))
    }

    pub fn color(&self, kind: Syntax) -> Color {
        self.colors[kind as usize]
    }

    /// Colours one kind of token `c`.
    pub fn with(mut self, kind: Syntax, c: Color) -> SyntaxTheme {
        self.colors[kind as usize] = c;
        self
    }

    /// Draws one kind of token at font weight `weight` (100 to 900).
    pub fn with_weight(mut self, kind: Syntax, weight: f32) -> SyntaxTheme {
        self.weights[kind as usize] = weight.clamp(1.0, 1000.0) as u16;
        self
    }

    /// The weight [`with_weight`](Self::with_weight) gave `kind`, if any.
    pub fn weight(&self, kind: Syntax) -> Option<f32> {
        Some(self.weights[kind as usize]).filter(|&w| w > 0).map(f32::from)
    }

    pub fn paint(&self, p: Paint) -> Color {
        match p {
            Paint::Kind(k) => self.color(k),
            Paint::Color(c) => c,
        }
    }

    /// [`Span`]s for `highlights`, each range moved `offset` bytes on: where the code starts in
    /// the text the spans style. They set a colour, and a weight for kinds the theme gives one.
    pub fn spans(&self, highlights: &[Highlight], offset: usize) -> Vec<Span> {
        highlights
            .iter()
            .map(|(r, p)| {
                let mut sp = Span::new(r.start + offset, r.end + offset);
                sp.color = Some(self.paint(*p));
                if let Paint::Kind(k) = p {
                    sp.weight = self.weight(*k);
                }
                sp
            })
            .collect()
    }
}

#[cfg(test)]
mod tests;
