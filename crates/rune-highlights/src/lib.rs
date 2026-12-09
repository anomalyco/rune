//! Pierre's Highlights, the code highlighter OpenCode's desktop app colours diffs, files and
//! Markdown with (`@pierre/highlights`, Apache-2.0), as Rust.
//!
//! Highlights is a set of hand-written lexers, one per language (80 of them), shipped as one
//! WebAssembly module. `build.rs` translates that module, `vendor/highlights.wasm`, to Rust at
//! build time: the same lexers run natively, with no WebAssembly runtime, on every target Rune
//! builds for (web included), and give the very tokens the desktop app draws.
//!
//! ```
//! use rune_highlights::{Highlighter, Lang};
//! let mut h = Highlighter::new();
//! let lang = Lang::from_name("kotlin").unwrap();
//! for (range, token) in h.highlight(lang, "val x = 1") {
//!     println!("{range:?} {}", token.name()); // 0..4 keyword, ...
//! }
//! ```
//!
//! Token types are Zed's capture names (`keyword.control`, `string.escape`); a theme colours a
//! name or, failing that, its parent (`keyword`).
//!
//! **Cost.** About 0.1 to 0.6 ms per thousand lines in an optimised build, linear in the
//! source, and the module's memory (three 64 KiB pages, plus room for the source and its
//! tokens) per [`Highlighter`].

#![forbid(unsafe_code)]

mod env;
mod langs;
mod rt;
mod session;
#[cfg(test)]
mod session_tests;
#[cfg(test)]
mod tests;

pub use session::EditError;
pub use session::EditReport;
pub use session::HighlightSession;
pub use session::LEXER_DIGEST;
pub use session::LineBytePos;
pub use session::LineChange;
pub use session::LineEnding;
pub use session::LineStatus;
pub use session::LineTokens;
pub use session::SessionConfig;
pub use session::SessionEdit;
pub use session::SessionPhase;
pub use session::SessionStamp;
pub use session::StepBudget;
pub use session::StepResult;
pub use session::Utf16Pos;

include!(concat!(env!("OUT_DIR"), "/highlights.rs"));

use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};

use rt::PAGE;

/// A language Highlights lexes, or [`Lang::PLAIN`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Lang(u8);

impl Lang {
    /// Text without a lexer: no tokens.
    pub const PLAIN: Lang = Lang(0);

    /// The language `name` names, ignoring ASCII case: Highlights' names and aliases (`ts`,
    /// `typescript`, `c++`, `dockerfile`, `text`), as its `isSupportedLanguage` accepts them.
    pub fn from_name(name: &str) -> Option<Lang> {
        let lower = || name.bytes().map(|b| b.to_ascii_lowercase());
        langs::ALIASES.binary_search_by(|(k, _)| k.bytes().cmp(lower())).ok().map(|i| Lang(langs::ALIASES[i].1))
    }

    /// The language's main name (`typescript`, `cpp`, `plain`).
    pub fn name(self) -> &'static str {
        langs::NAMES[self.0 as usize]
    }

    /// Every language with a lexer, in Highlights' order.
    pub fn all() -> impl Iterator<Item = Lang> {
        (1..langs::NAMES.len() as u8).map(Lang)
    }

    /// Every name and alias of a language with a lexer, with its language.
    pub fn aliases() -> impl Iterator<Item = (&'static str, Lang)> {
        langs::ALIASES.iter().filter(|(_, l)| *l != 0).map(|&(k, l)| (k, Lang(l)))
    }
}

/// A token type: one of Highlights' Zed capture names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Token(u8);

impl Token {
    /// Text no lexer rule matched; [`Highlighter::highlight`] leaves it out.
    pub const NONE: Token = Token(0);
    /// How many token types there are, [`Token::NONE`] included.
    pub const COUNT: usize = langs::TOKENS.len();

    /// Zed's capture name (`keyword.control`, `punctuation.bracket`).
    pub fn name(self) -> &'static str {
        langs::TOKENS[self.0 as usize]
    }

    /// Its index in [`Token::all`], below [`Token::COUNT`].
    pub fn index(self) -> usize {
        self.0 as usize
    }

    pub fn from_name(name: &str) -> Option<Token> {
        langs::TOKENS.iter().position(|t| *t == name).map(|i| Token(i as u8))
    }

    pub fn all() -> impl Iterator<Item = Token> {
        (0..Self::COUNT as u8).map(Token)
    }
}

/// One instance of the lexers: their memory, reused from call to call. Not shared between
/// threads; make one per thread.
pub struct Highlighter {
    wasm: Wasm,
}

/// Memory a highlighter keeps after a large source; past this it starts over, as Highlights'
/// own host does.
const KEEP_PAGES: usize = 128;

/// Where the source starts in the module's memory, and the room it needs after its end.
const INPUT: usize = PAGE;
const SLACK: usize = 96;

/// Output mode 3: (UTF-16 end, token type) records per run, `u32::MAX` types marking where
/// each next line starts.
const RECORDS: u8 = 3;

impl Highlighter {
    pub fn new() -> Highlighter {
        Highlighter { wasm: Wasm::new() }
    }

    /// `src`'s tokens as `lang` lexes them: byte ranges in order, not overlapping, without the
    /// runs no rule matched ([`Token::NONE`]) and without line ends. Empty for
    /// [`Lang::PLAIN`].
    pub fn highlight(&mut self, lang: Lang, src: &str) -> Vec<(Range<usize>, Token)> {
        if lang == Lang::PLAIN || src.is_empty() {
            return Vec::new();
        }
        let records = catch_unwind(AssertUnwindSafe(|| self.records(lang, src)));
        if self.wasm.mem.len() > KEEP_PAGES * PAGE {
            self.wasm = Wasm::new();
        }
        match records {
            Ok(r) => {
                let mut out = Vec::new();
                push_runs(&mut out, src, &r, 0);
                out
            }
            // A trap is a bug in the lexers; the code draws plain rather than taking the app down.
            Err(_) => {
                self.wasm = Wasm::new();
                Vec::new()
            }
        }
    }

    fn records(&mut self, lang: Lang, src: &str) -> Vec<u32> {
        records(&mut self.wasm, lang, src, None)
    }
}

impl Default for Highlighter {
    fn default() -> Highlighter {
        Highlighter::new()
    }
}

/// Lexes a source that grows at its end, such as a code block streaming in: each call lexes
/// only the lines after those an earlier call lexed, carrying the lexer's state over, as
/// Highlights' own `StreamTokenizer` does. The tokens are the same as [`Highlighter::highlight`]
/// gives for the whole source.
pub struct Stream {
    lang: Lang,
    /// The lexers' state after `text`.
    wasm: Wasm,
    /// The lines lexed so far, each with its line end.
    text: String,
    /// `text`'s runs, then those of the last call's unfinished line.
    runs: Vec<(Range<usize>, Token)>,
    /// How many of `runs` are `text`'s.
    settled: usize,
    /// Where the last line, still without its line end, is lexed from a copy of `wasm`'s state.
    tail: Option<Box<Wasm>>,
}

/// A borrowed view of a [`Stream`]'s tokens after one [`Stream::highlight_runs`] call: every
/// run of `src`, split into the previously settled prefix that stayed valid, the runs newly
/// settled by this call, and the unfinished last line's runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamRuns<'a> {
    runs: &'a [(Range<usize>, Token)],
    kept: usize,
    settled: usize,
    reset: bool,
}

impl<'a> StreamRuns<'a> {
    /// Every token of `src` in order: previously settled, newly settled, and tail.
    pub fn all(&self) -> &'a [(Range<usize>, Token)] {
        self.runs
    }

    /// Whether the stream started over on this call (first call, `src` did not extend the
    /// previously settled lines, or the lexer trapped). When true, [`kept`](Self::kept) is `0`.
    pub fn reset(&self) -> bool {
        self.reset
    }

    /// How many settled runs from the previous call stayed valid (`0` when
    /// [`reset`](Self::reset)).
    pub fn kept(&self) -> usize {
        self.kept
    }

    /// Every settled run (from finished lines), i.e. `&all()[..settled().len()]`.
    pub fn settled(&self) -> &'a [(Range<usize>, Token)] {
        &self.runs[..self.settled]
    }

    /// The runs newly settled by this call (`&all()[kept()..settled().len()]`).
    pub fn newly_settled(&self) -> &'a [(Range<usize>, Token)] {
        &self.runs[self.kept..self.settled]
    }

    /// The runs of the unfinished final line (after the last `\n`, or all of `src` when it
    /// has no `\n`).
    pub fn tail(&self) -> &'a [(Range<usize>, Token)] {
        &self.runs[self.settled..]
    }
}

impl Stream {
    pub fn new(lang: Lang) -> Stream {
        Stream { lang, wasm: Wasm::new(), text: String::new(), runs: Vec::new(), settled: 0, tail: None }
    }

    pub fn lang(&self) -> Lang {
        self.lang
    }

    /// How many leading bytes of the source have been settled (always ending at a `\n`, or `0`).
    pub fn settled_bytes(&self) -> usize {
        self.text.len()
    }

    /// Whether `src` extends what this stream has lexed, so [`highlight`](Self::highlight)
    /// lexes only what it adds.
    pub fn continues(&self, src: &str) -> bool {
        !self.text.is_empty() && src.starts_with(&self.text)
    }

    /// `src`'s tokens, borrowing the stream's buffer without copying its settled runs. When
    /// `src` doesn't extend the settled lines of earlier calls, the stream starts over
    /// ([`StreamRuns::reset`] is `true` and [`StreamRuns::kept`] is `0`).
    pub fn highlight_runs(&mut self, src: &str) -> StreamRuns<'_> {
        if self.lang == Lang::PLAIN {
            return StreamRuns { runs: &[], kept: 0, settled: 0, reset: true };
        }
        match catch_unwind(AssertUnwindSafe(|| self.lex(src))) {
            Ok((kept, reset)) => StreamRuns { runs: &self.runs, kept, settled: self.settled, reset },
            Err(_) => {
                *self = Stream::new(self.lang);
                StreamRuns { runs: &[], kept: 0, settled: 0, reset: true }
            }
        }
    }

    /// `src`'s tokens, as [`Highlighter::highlight`] gives them. When `src` doesn't extend the
    /// source of earlier calls, the stream starts over.
    pub fn highlight(&mut self, src: &str) -> Vec<(Range<usize>, Token)> {
        self.highlight_runs(src).all().to_vec()
    }

    fn lex(&mut self, src: &str) -> (usize, bool) {
        let reset = !self.continues(src);
        if reset {
            self.wasm = Wasm::new();
            self.text.clear();
            self.settled = 0;
        }
        let kept = self.settled;
        self.runs.truncate(self.settled);
        let lines = src.rfind('\n').map_or(0, |i| i + 1);
        if lines > self.text.len() {
            let (at, chunk) = (self.text.len(), &src[self.text.len()..lines]);
            let r = records(&mut self.wasm, self.lang, chunk, Some(at == 0));
            trim(&mut self.wasm);
            push_runs(&mut self.runs, chunk, &r, at);
            self.settled = self.runs.len();
            self.text.push_str(chunk);
        }
        if lines < src.len() {
            let tail = self.tail.get_or_insert_with(|| Box::new(Wasm::new()));
            resume(tail, &mut self.wasm);
            let chunk = &src[lines..];
            let r = records(tail, self.lang, chunk, Some(lines == 0));
            trim(tail);
            push_runs(&mut self.runs, chunk, &r, lines);
        }
        (kept, reset)
    }
}

/// Gives back the memory past [`KEEP_PAGES`] a large source grew. Above [`INPUT`] the memory
/// holds only one call's source and records, which the next call writes before it reads, so
/// the lexers' state (their globals and the first page) carries over.
fn trim(w: &mut Wasm) {
    if w.mem.len() > KEEP_PAGES * PAGE {
        w.mem.truncate(KEEP_PAGES * PAGE);
        w.mem.shrink_to_fit();
    }
}

/// Sets `tail` to carry on from `from`'s state: its globals and its memory below [`INPUT`].
/// The memory above is a call's own (see [`trim`]), so `tail` keeps its own there rather than
/// copying `from`'s.
fn resume(tail: &mut Wasm, from: &mut Wasm) {
    let mem = std::mem::take(&mut from.mem);
    let scratch = std::mem::replace(tail, from.clone()).mem;
    from.mem = mem;
    tail.mem = scratch;
    tail.mem[..INPUT].copy_from_slice(&from.mem[..INPUT]);
}

/// Runs `src` through the module in output mode [`RECORDS`]: whole (`stream: None`), or as the
/// next chunk of a stream (`Some(true)` for its first), and returns the records.
fn records(w: &mut Wasm, lang: Lang, src: &str, stream: Option<bool>) -> Vec<u32> {
    let len = src.len();
    let need = (1 + (len + SLACK).div_ceil(PAGE)) * PAGE;
    if w.mem.len() < need {
        w.mem.resize(need, 0);
    }
    w.mem[INPUT..INPUT + len].copy_from_slice(src.as_bytes());
    w.mem[INPUT + len] = 0;
    w.mem[0] = lang.0;
    w.mem[1] = RECORDS;
    w.mem[2..6].copy_from_slice(&(len as u32).to_le_bytes());
    match stream {
        None => w.highlight(),
        Some(first) => w.highlight_stream(first as i32),
    }
    let word = |at: usize| u32::from_le_bytes([w.mem[at], w.mem[at + 1], w.mem[at + 2], w.mem[at + 3]]) as usize;
    let (at, n) = (word(6), word(10));
    w.mem[at..at + n].as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect()
}

/// Appends the records' runs to `out`, typed runs only, as byte ranges of `src` moved on by
/// `at`.
fn push_runs(out: &mut Vec<(Range<usize>, Token)>, src: &str, records: &[u32], at: usize) {
    out.reserve(records.len() / 2);
    let mut cursor = Utf16Cursor { src, byte: 0, unit: 0 };
    let mut start = 0usize;
    for pair in records.as_chunks::<2>().0.iter() {
        let (end, ty) = (pair[0] as usize, pair[1]);
        if ty == u32::MAX {
            start = cursor.byte_at(end);
            continue;
        }
        let end = cursor.byte_at(end);
        if ty != 0 && end > start && (ty as usize) < Token::COUNT {
            out.push((start + at..end + at, Token(ty as u8)));
        }
        start = end;
    }
}

/// Walks `src` forward, turning UTF-16 offsets into byte offsets.
struct Utf16Cursor<'a> {
    src: &'a str,
    byte: usize,
    unit: usize,
}

impl Utf16Cursor<'_> {
    fn byte_at(&mut self, unit: usize) -> usize {
        if unit < self.unit {
            *self = Utf16Cursor { src: self.src, byte: 0, unit: 0 };
        }
        for c in self.src[self.byte..].chars() {
            if self.unit >= unit {
                break;
            }
            self.unit += c.len_utf16();
            self.byte += c.len_utf8();
        }
        self.byte
    }
}
