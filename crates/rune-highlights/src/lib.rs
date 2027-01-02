//! Pierre's Highlights, the code highlighter OpenCode's desktop app colours diffs, files and
//! Markdown with (`@pierre/highlights`, Apache-2.0), as Rust.
//!
//! Highlights is a set of hand-written lexers, one per language (190 bundled; 4 disabled), shipped as one
//! WebAssembly module. On native and non-browser targets, `codegen/translate.rs` pre-translates
//! `vendor/highlights.wasm` into `src/generated_highlights.rs.inc` so the lexers run with no WebAssembly runtime.
//! On browser `wasm32-unknown-unknown`, `src/generated_highlights.rs.inc` is excluded and the crate
//! fetches `highlights.wasm` on demand via the browser's native `WebAssembly` engine (delegating
//! to [`Lang::AUTO`] until ready), producing the exact same tokens while keeping the main web
//! bundle small.
//!
//! Use [`HighlightSession`] for incremental, viewport-prioritized highlighting of documents of
//! any size (arbitrary edits, streaming appends, explicit `Pending` / `Plain` / `Ready` line
//! status, exact `memory_bytes()` accounting). Use [`Highlighter`] only for tiny stateless
//! one-shot snippets where reusing a single linear-memory buffer avoids allocating a fresh
//! session per call.
//!
//! ```
//! use rune_highlights::{HighlightSession, Lang};
//! let mut session = HighlightSession::new(Lang::from_name("kotlin").unwrap(), "val x = 1");
//! session.flush();
//! let mut tokens = Vec::new();
//! let _ = session.line_tokens_into(0, &mut tokens);
//! for (range, token) in tokens {
//!     println!("{range:?} {}", token.name()); // 0..4 keyword, ...
//! }
//! ```
//!
//! Token types are Zed's capture names (`keyword.control`, `string.escape`); a theme colours a
//! name or, failing that, its parent (`keyword`).
//!
//! **Cost.** About 0.1 to 0.6 ms per thousand lines in an optimised build, linear in the
//! source, and the module's memory (three 64 KiB pages, plus room for the source and its
//! tokens) per [`HighlightSession`] or [`Highlighter`].

#![forbid(unsafe_code)]

mod auto;
mod blood;
#[cfg(test)]
mod blood_tests;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod bridge;
mod env;
#[cfg(test)]
mod highlight_into_tests;
mod langs;
mod rt;
#[cfg(test)]
mod rt_cursor_tests;
mod session;
#[cfg(test)]
mod session_tests;
#[cfg(test)]
mod tests;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod wasm_host;
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "wasmi", any(test, not(feature = "generated"))))]
#[cfg_attr(feature = "generated", allow(dead_code))]
mod wasmi_host;
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown")), feature = "wasmi"))]
mod wasmi_host_tests;
mod web_state;
#[cfg(test)]
mod web_state_tests;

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
pub use web_state::set_web_highlights_url;
pub use web_state::set_web_waker;
pub use web_state::web_ready_generation;

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), not(any(feature = "generated", feature = "wasmi"))))]
compile_error!(
    "rune-highlights requires either the `generated` or `wasmi` feature on non-browser targets"
);

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) use wasm_host::Wasm;

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "wasmi", not(feature = "generated")))]
pub(crate) use wasmi_host::Wasm;

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "generated"))]
include!("generated_highlights.rs.inc");

use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};

use rt::PAGE;

/// A language Highlights lexes, [`Lang::BLOOD`], [`Lang::AUTO`], or [`Lang::PLAIN`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Lang(u8);

const BLOOD_ID: u8 = u8::MAX - 1;
const AUTO_ID: u8 = u8::MAX;

const _: () = {
    assert!(langs::NAME_COUNT <= BLOOD_ID as usize);
    assert!(BLOOD_ID != 0 && BLOOD_ID != AUTO_ID);
};

/// Language IDs disabled because their upstream lexer never returns on some inputs: `asciidoc`
/// (`9`) and `rst` (`143`) on lines starting with VT (`\x0b`) or FF (`\x0c`), `imba` (`80`) on
/// `<[----`, and `marko` (`105`) on `<a ==` followed by FF.
pub(crate) const DISABLED_LANG_IDS: [u8; 4] = [9, 80, 105, 143];

const _: () = {
    assert!(langs::name_bytes_eq(DISABLED_LANG_IDS[0], b"asciidoc"));
    assert!(langs::name_bytes_eq(DISABLED_LANG_IDS[1], b"imba"));
    assert!(langs::name_bytes_eq(DISABLED_LANG_IDS[2], b"marko"));
    assert!(langs::name_bytes_eq(DISABLED_LANG_IDS[3], b"rst"));
};

const YAML_LANG_ID: u8 = 188;
const NUMBER_TOKEN_ID: u8 = 24;
const STRING_TOKEN_ID: u8 = 44;

const _: () = {
    assert!(langs::name_bytes_eq(YAML_LANG_ID, b"yaml"));
    assert!(langs::token_bytes_eq(NUMBER_TOKEN_ID, b"number"));
    assert!(langs::token_bytes_eq(STRING_TOKEN_ID, b"string"));
};

/// Returns `true` when `raw` (ignoring surrounding ASCII whitespace) matches one of the YAML 1.2.2
/// Core Schema (section 10.3.2) numeric tag-resolution patterns (`int` or `float`).
pub(crate) fn is_yaml_core_number(raw: &str) -> bool {
    let b = raw.trim_ascii().as_bytes();
    if b.is_empty() {
        return false;
    }
    if matches!(b, b".nan" | b".NaN" | b".NAN") {
        return true;
    }
    if let Some(rest) = b.strip_prefix(b"0o") {
        return !rest.is_empty() && rest.iter().all(|c| matches!(c, b'0'..=b'7'));
    }
    if let Some(rest) = b.strip_prefix(b"0x") {
        return !rest.is_empty() && rest.iter().all(u8::is_ascii_hexdigit);
    }
    let b = match b {
        [b'+' | b'-', rest @ ..] => rest,
        _ => b,
    };
    if matches!(b, b".inf" | b".Inf" | b".INF") {
        return true;
    }
    let (mantissa, exp) = match b.iter().position(|&c| c == b'e' || c == b'E') {
        Some(pos) => (&b[..pos], Some(&b[pos + 1..])),
        None => (b, None),
    };
    let mantissa_ok = match mantissa.iter().position(|&c| c == b'.') {
        Some(dot) => {
            let int_part = &mantissa[..dot];
            let frac_part = &mantissa[dot + 1..];
            (!int_part.is_empty() || !frac_part.is_empty())
                && int_part.iter().all(u8::is_ascii_digit)
                && frac_part.iter().all(u8::is_ascii_digit)
        }
        None => !mantissa.is_empty() && mantissa.iter().all(u8::is_ascii_digit),
    };
    if !mantissa_ok {
        return false;
    }
    match exp {
        None => true,
        Some(e) => {
            let digits = match e {
                [b'+' | b'-', rest @ ..] => rest,
                _ => e,
            };
            !digits.is_empty() && digits.iter().all(u8::is_ascii_digit)
        }
    }
}

/// Reclassifies upstream YAML `number` tokens that are plain strings under YAML 1.2.2 Core Schema
/// (for example `6dcc969c48` or `10Gi`) as `string`.
#[inline]
pub(crate) fn fix_token_for_lang(lang: Lang, text: &str, ty: u8) -> u8 {
    if lang.0 == YAML_LANG_ID && ty == NUMBER_TOKEN_ID && !is_yaml_core_number(text) {
        STRING_TOKEN_ID
    } else {
        ty
    }
}

/// Applies [`fix_token_for_lang`] in place across decoded runs for `src`.
#[inline]
pub(crate) fn fix_runs_for_lang(lang: Lang, src: &str, runs: &mut [(Range<usize>, Token)]) {
    if lang.0 != YAML_LANG_ID {
        return;
    }
    for (range, tok) in runs {
        if tok.0 == NUMBER_TOKEN_ID && !is_yaml_core_number(&src[range.clone()]) {
            *tok = Token(STRING_TOKEN_ID);
        }
    }
}

#[inline]
pub(crate) const fn is_disabled_lang_id(id: u8) -> bool {
    let mut i = 0;
    while i < DISABLED_LANG_IDS.len() {
        if DISABLED_LANG_IDS[i] == id {
            return true;
        }
        i += 1;
    }
    false
}

impl Lang {
    /// Text without a lexer: no tokens.
    pub const PLAIN: Lang = Lang(0);
    /// Dedicated pure-Rust lexer for Blood (`blood`), running with zero WebAssembly memory.
    pub const BLOOD: Lang = Lang(BLOOD_ID);
    /// Universal lexical fallback for unrecognized programming languages.
    pub const AUTO: Lang = Lang(AUTO_ID);

    #[inline]
    pub(crate) const fn is_disabled(self) -> bool {
        is_disabled_lang_id(self.0)
    }

    #[inline]
    pub(crate) const fn normalize(self) -> Self {
        if self.is_disabled() { Self::PLAIN } else { self }
    }

    /// The language `name` names, ignoring ASCII case: `blood` ([`Self::BLOOD`]) plus Highlights'
    /// names and aliases (`ts`, `typescript`, `c++`, `dockerfile`, `text`), as its
    /// `isSupportedLanguage` accepts them.
    pub fn from_name(name: &str) -> Option<Lang> {
        if name.eq_ignore_ascii_case("blood") {
            return Some(Self::BLOOD);
        }
        langs::lookup_alias_ignore_ascii_case(name)
            .filter(|&id| !is_disabled_lang_id(id))
            .map(Lang)
    }

    /// Resolves a code language tag or alias, ignoring ASCII case and surrounding ASCII
    /// whitespace: returns the dedicated lexer when [`Self::from_name`] matches one (including
    /// [`Self::BLOOD`]), [`Self::PLAIN`] for empty or explicitly plain/non-code tags (`plain`,
    /// `text`, `txt`, `plaintext`, `log`, `csv`, `tsv`, `raw`, `none`, `output`, `ansi`,
    /// ...), and [`Self::AUTO`] for any other non-empty language tag (`capnp`, `purs`, `jison`,
    /// `soy`, ...).
    pub fn from_name_or_auto(name: &str) -> Lang {
        let name = name.trim_ascii();
        if name.is_empty() || auto::is_plain_tag(name) {
            return Self::PLAIN;
        }
        if let Some(lang) = Self::from_name(name) {
            return lang;
        }
        Self::AUTO
    }

    /// The language's main name (`typescript`, `cpp`, `blood`, `auto`, `plain`).
    pub fn name(self) -> &'static str {
        match self {
            Self::AUTO => "auto",
            Self::BLOOD => "blood",
            _ => langs::name(usize::from(self.0)),
        }
    }

    /// Every active upstream Highlights (WebAssembly) lexer, in Highlights' order.
    ///
    /// Excludes the pure-Rust [`Self::BLOOD`] and [`Self::AUTO`] lexers as well as
    /// [`Self::PLAIN`].
    pub fn all() -> impl Iterator<Item = Lang> {
        (1..langs::NAME_COUNT as u8).filter(|&id| !is_disabled_lang_id(id)).map(Lang)
    }

    /// Every name and alias of an active upstream Highlights (WebAssembly) lexer, with its
    /// language. Excludes [`Self::BLOOD`], [`Self::AUTO`], and [`Self::PLAIN`].
    pub fn aliases() -> impl Iterator<Item = (&'static str, Lang)> {
        langs::aliases()
            .filter(|&(_, l)| l != 0 && !is_disabled_lang_id(l))
            .map(|(k, l)| (k, Lang(l)))
    }
}

/// A token type: one of Highlights' Zed capture names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Token(u8);

impl Token {
    /// Text no lexer rule matched; [`Highlighter::highlight`] leaves it out.
    pub const NONE: Token = Token(0);
    /// How many token types there are, [`Token::NONE`] included.
    pub const COUNT: usize = langs::TOKEN_COUNT;

    /// Zed's capture name (`keyword.control`, `punctuation.bracket`).
    pub fn name(self) -> &'static str {
        langs::token(usize::from(self.0))
    }

    /// Its index in [`Token::all`], below [`Token::COUNT`].
    pub fn index(self) -> usize {
        self.0 as usize
    }

    pub fn from_name(name: &str) -> Option<Token> {
        langs::lookup_token(name).map(Token)
    }

    pub fn all() -> impl Iterator<Item = Token> {
        (0..Self::COUNT as u8).map(Token)
    }
}

/// One instance of the lexers: their memory, reused from call to call. Not shared between
/// threads; make one per thread.
pub struct Highlighter {
    wasm: Option<Wasm>,
}

/// Maximum linear memory (32 × 64 KiB = 2 MiB) a highlighter retains after a large source;
/// past this it releases the buffer so one large snippet does not stay resident across small calls.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
const KEEP_PAGES: usize = 32;

/// Where the source starts in the module's memory (`inputPtr` global in `@pierre/highlights`
/// 0.7.0), and the room it needs after its end.
#[cfg(test)]
pub(crate) const INPUT: usize = 86_016;
pub(crate) const SLACK: usize = 96;

/// Output mode 3: (UTF-16 end, token type) records per run, `u32::MAX` types marking where
/// each next line starts.
pub(crate) const RECORDS: u8 = 3;

impl Highlighter {
    /// Creates a highlighter whose WebAssembly linear memory is allocated lazily on the first
    /// non-empty, non-plain [`highlight`](Self::highlight) call.
    pub fn new() -> Highlighter {
        Highlighter { wasm: None }
    }

    /// Heap bytes currently owned by the backing WebAssembly linear memory (`0` before first use
    /// or after [`shrink_idle`](Self::shrink_idle)).
    pub fn heap_bytes(&self) -> usize {
        self.wasm.as_ref().map_or(0, Wasm::memory_bytes)
    }

    /// Releases the backing WebAssembly linear memory while idle. The next non-empty
    /// [`highlight`](Self::highlight) call re-initializes lazily.
    pub fn shrink_idle(&mut self) {
        self.wasm = None;
    }

    /// `src`'s tokens as `lang` lexes them: byte ranges in order, not overlapping, without the
    /// runs no rule matched ([`Token::NONE`]) and without line ends. Empty for
    /// [`Lang::PLAIN`].
    pub fn highlight(&mut self, lang: Lang, src: &str) -> Vec<(Range<usize>, Token)> {
        self.highlight_checked(lang, src).0
    }

    /// Like [`Self::highlight`], clearing `out` and writing the token runs into it so callers can
    /// reuse its buffer across snippets.
    pub fn highlight_into(&mut self, lang: Lang, src: &str, out: &mut Vec<(Range<usize>, Token)>) {
        let _ = self.highlight_checked_into(lang, src, out);
    }

    /// Like [`Self::highlight`], also returning `true` when the tokens are provisional: either a
    /// temporary [`Lang::AUTO`] fallback on browser `wasm32` while `highlights.wasm` is downloading
    /// or an off-thread Web Worker job is still in flight, or an empty result after a Wasm lexer
    /// trap (so host caches never permanently pin provisional or faulted results as settled). A
    /// lexer that runs out of fuel (see `rt::fuel_budget`) returns no tokens, settled.
    pub fn highlight_checked(&mut self, lang: Lang, src: &str) -> (Vec<(Range<usize>, Token)>, bool) {
        let mut out = Vec::new();
        let provisional = self.highlight_checked_into(lang, src, &mut out);
        (out, provisional)
    }

    /// Like [`Self::highlight_checked`], clearing `out` and writing the token runs into it so
    /// callers can reuse its buffer across snippets.
    ///
    /// On a Wasm lexer trap or out-of-fuel fault, `out` is cleared before returning so partial
    /// runs from the aborted call are never exposed.
    pub fn highlight_checked_into(
        &mut self,
        lang: Lang,
        src: &str,
        out: &mut Vec<(Range<usize>, Token)>,
    ) -> bool {
        out.clear();
        if lang == Lang::PLAIN || lang.is_disabled() || src.is_empty() {
            return false;
        }
        if lang == Lang::AUTO {
            auto::highlight_into(src, out);
            return false;
        }
        if lang == Lang::BLOOD {
            blood::highlight_into(src, out);
            return false;
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            match wasm_host::request_module_status() {
                wasm_host::ModuleStatus::Pending => {
                    auto::highlight_into(src, out);
                    return true;
                }
                wasm_host::ModuleStatus::Failed => {
                    auto::highlight_into(src, out);
                    return false;
                }
                wasm_host::ModuleStatus::Ready => {}
            }
            match bridge::try_highlight_off_thread(lang, src) {
                bridge::WorkerHighlightOutcome::Hit(runs) => {
                    out.extend(runs);
                    fix_runs_for_lang(lang, src, out);
                    return false;
                }
                bridge::WorkerHighlightOutcome::Pending => {
                    auto::highlight_into(src, out);
                    return true;
                }
                bridge::WorkerHighlightOutcome::UseMainThread => {}
            }
            // Instantiate a fresh isolated `WebAssembly.Instance` for this synchronous fallback
            // call and drop it immediately on return (`0` resident main-thread Wasm instances).
            let Some(mut wasm) = self.wasm.take().or_else(Wasm::try_new) else {
                auto::highlight_into(src, out);
                return false;
            };
            let result = catch_unwind(AssertUnwindSafe(|| {
                let records = wasm.highlight_records(lang, src);
                push_runs_bytes(out, src, records);
            }));
            let out_of_fuel = result.is_err() && wasm.out_of_fuel();
            drop(wasm);
            match result {
                Ok(()) => {
                    fix_runs_for_lang(lang, src, out);
                    false
                }
                // Out of fuel is settled: retrying would only spend the budget again.
                Err(_) => {
                    out.clear();
                    !out_of_fuel
                }
            }
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            let wasm = self.wasm.get_or_insert_with(Wasm::new_patched);
            let result = catch_unwind(AssertUnwindSafe(|| {
                let records = wasm.highlight_records(lang, src);
                push_runs_bytes(out, src, records);
            }));
            let out_of_fuel = result.is_err() && wasm.out_of_fuel();
            if self.wasm.as_ref().is_some_and(|w| w.memory_bytes() > KEEP_PAGES * PAGE) {
                self.wasm = None;
            }
            match result {
                Ok(()) => {
                    fix_runs_for_lang(lang, src, out);
                    false
                }
                // A trap is a bug in the lexers; the code draws plain rather than taking the app
                // down, and marks the result provisional so host caches never pin empty highlights.
                // A lexer that ran out of fuel (never returns on this input) is settled plain:
                // retrying would only spend the whole budget again.
                Err(_) => {
                    self.wasm = None;
                    out.clear();
                    !out_of_fuel
                }
            }
        }
    }
}

impl Default for Highlighter {
    fn default() -> Highlighter {
        Highlighter::new()
    }
}

const SWAR_LO: u64 = 0x0101_0101_0101_0101;
const SWAR_HI: u64 = 0x8080_8080_8080_8080;
const SWAR_LO7: u64 = 0x7f7f_7f7f_7f7f_7f7f;

/// Sets bit 7 of each byte lane iff that lane equals `b`, with no cross-lane carry.
#[inline]
const fn swar_eq_byte(w: u64, b: u8) -> u64 {
    let x = w ^ ((b as u64) * SWAR_LO);
    !((x & SWAR_LO7).wrapping_add(SWAR_LO7) | x) & SWAR_HI
}

/// Returns the byte offset of the first `\n` or `\r` in `bytes`, or `bytes.len()`.
#[inline]
pub(crate) fn find_eol(bytes: &[u8]) -> usize {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let w = u64::from_le_bytes(*chunk);
        let mask = swar_eq_byte(w, b'\n') | swar_eq_byte(w, b'\r');
        if mask != 0 {
            return idx * 8 + (mask.trailing_zeros() >> 3) as usize;
        }
    }
    let base = chunks.len() * 8;
    for (idx, &b) in tail.iter().enumerate() {
        if b == b'\n' || b == b'\r' {
            return base + idx;
        }
    }
    bytes.len()
}

fn push_non_eol_runs(
    out: &mut Vec<(Range<usize>, Token)>,
    src: &str,
    range: Range<usize>,
    token: Token,
) {
    let slice = &src.as_bytes()[range.clone()];
    let mut off = 0usize;
    while off < slice.len() {
        let rel = find_eol(&slice[off..]);
        if rel > 0 {
            out.push((range.start + off..range.start + off + rel, token));
        }
        off += rel + 1;
    }
}

/// Appends the raw little-endian `(utf16_end, token_type)` record pairs to `out`, typed runs
/// only, as UTF-8 byte ranges of `src`.
pub(crate) fn push_runs_bytes(out: &mut Vec<(Range<usize>, Token)>, src: &str, record_bytes: &[u8]) {
    out.reserve(record_bytes.len() / 8);
    let mut start = 0usize;
    if src.is_ascii() {
        let len = src.len();
        for pair in record_bytes.as_chunks::<8>().0 {
            let end_u16 = u32::from_le_bytes([pair[0], pair[1], pair[2], pair[3]]) as usize;
            let ty = u32::from_le_bytes([pair[4], pair[5], pair[6], pair[7]]);
            let end = end_u16.min(len).max(start);
            if ty == u32::MAX {
                start = end;
                continue;
            }
            if ty != 0 && end > start && (ty as usize) < Token::COUNT {
                push_non_eol_runs(out, src, start..end, Token(ty as u8));
            }
            start = end;
        }
        return;
    }
    let mut cursor = Utf16Cursor { src, byte: 0, unit: 0 };
    for pair in record_bytes.as_chunks::<8>().0 {
        let end_u16 = u32::from_le_bytes([pair[0], pair[1], pair[2], pair[3]]) as usize;
        let ty = u32::from_le_bytes([pair[4], pair[5], pair[6], pair[7]]);
        let end = cursor.byte_at(end_u16).max(start);
        if ty == u32::MAX {
            start = end;
            continue;
        }
        if ty != 0 && end > start && (ty as usize) < Token::COUNT {
            push_non_eol_runs(out, src, start..end, Token(ty as u8));
        }
        start = end;
    }
}

/// Walks `src` monotonically forward, turning UTF-16 offsets into byte offsets.
struct Utf16Cursor<'a> {
    src: &'a str,
    byte: usize,
    unit: usize,
}

impl Utf16Cursor<'_> {
    fn byte_at(&mut self, unit: usize) -> usize {
        if unit <= self.unit {
            return self.byte;
        }
        let bytes = &self.src.as_bytes()[self.byte..];
        let limit = (unit - self.unit).min(bytes.len());
        for chunk in bytes[..limit].as_chunks::<8>().0 {
            if (u64::from_le_bytes(*chunk) & SWAR_HI) != 0 {
                break;
            }
            self.byte += 8;
            self.unit += 8;
        }
        if self.unit >= unit {
            return self.byte;
        }
        for c in self.src[self.byte..].chars() {
            self.unit += c.len_utf16();
            self.byte += c.len_utf8();
            if self.unit >= unit {
                break;
            }
        }
        self.byte
    }
}
