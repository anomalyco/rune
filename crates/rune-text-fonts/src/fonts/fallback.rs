//! System fallbacks loaded on first use: fonts for symbol blocks the eager symbol fallbacks
//! miss (math alphanumerics, enclosed alphanumerics, ...), and byte ranges of a text that should
//! try a fallback's fonts before the style's own.

use std::ops::Range;

use rune_text_types::segmenter::grapheme_indices;

/// Why a byte range is routed ahead of the style's own fonts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// Mathematical Alphanumeric Symbols: one math font for a whole formula, so bold, italic
    /// and script letters don't mix designs when an earlier fallback covers a few of them.
    Math,
    /// A grapheme that draws as an emoji (`is_emoji`: `U+FE0F`, or emoji by default) (`❤️`, `☀️`, `✔️`): the colour
    /// emoji font first, so a text font with a plain `❤` doesn't take it.
    Emoji,
    /// A text-presentation emoji grapheme opted into colour-emoji fallback
    /// ([`TextEmojiFallback`]): the active family first, then preferred/system colour emoji,
    /// then the usual symbol tail.
    TextEmoji,
    /// Dedicated keyboard modifier and key-symbol glyphs (`⌘`, `⇧`, `⌥`, `⌃`, `⏎`, `⌫`, `⎋`,
    /// `⇥`, `⇪`, ...): the platform's UI symbol face and proportional sans stack first, so inline
    /// code spans match prose and keycaps without shifting monospace/terminal grids or plain arrows.
    Keyboard,
}

// Math alphanumerics and other symbol blocks. Loaded only when a text has a character in
// `needs_symbols`, and appended after the eager symbol families so existing picks don't move.
#[cfg(all(any(test, feature = "test-hooks"), any(target_os = "macos", target_os = "ios")))]
pub const MATH_FONT_FILES: &[&str] = &["stixtwomath"];
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub const MATH_FAMILIES: &[&str] = &["STIX Two Math"];
#[cfg(all(any(test, feature = "test-hooks"), windows))]
pub const MATH_FONT_FILES: &[&str] = &["cambriattc"];
#[cfg(windows)]
pub const MATH_FAMILIES: &[&str] = &["Cambria Math"];
#[cfg(all(any(test, feature = "test-hooks"), not(any(target_os = "macos", target_os = "ios", windows))))]
pub const MATH_FONT_FILES: &[&str] = &["notosansmath", "stixtwomath", "notomusic", "symbola"];
#[cfg(not(any(target_os = "macos", target_os = "ios", windows)))]
pub const MATH_FAMILIES: &[&str] = &["Noto Sans Math", "STIX Two Math", "Noto Music", "Symbola"];

/// Monospace families with Arabic and Hebrew at the Latin advance (0.6 em, as IBM Plex Mono's),
/// tried in code after the mono slot and before the script's proportional fallback, so a diff
/// or a shell line in those scripts keeps its columns. Windows: Courier New's Arabic and Hebrew
/// are 0.6 em, where Cascadia Code, Consolas and Segoe UI Variable have neither script and Segoe
/// UI is proportional. Linux: DejaVu Sans Mono. macOS ships no monospace Arabic: Courier New
/// where it has them, else SF Arabic.
#[cfg(windows)]
pub const MONO_SCRIPT_FAMILIES: &[&str] = &["Courier New"];
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub const MONO_SCRIPT_FAMILIES: &[&str] = &["Courier New"];
#[cfg(not(any(target_os = "macos", target_os = "ios", windows)))]
pub const MONO_SCRIPT_FAMILIES: &[&str] = &["DejaVu Sans Mono"];
/// A script the app's fonts usually lack, the blocks that use it and the system font files
/// (lowercase, without spaces or dots, most preferred first) that cover it. Loaded the first
/// time a text uses one of the blocks, as fallbacks for that script only.
pub struct ScriptFonts {
    pub script: &'static [u8; 4],
    pub blocks: &'static [(u32, u32)],
    /// The script's usual font files: what the tests check for what's installed. The app asks
    /// the platform's own fallback (`system_fonts::platform`).
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    pub files: &'static [&'static str],
}

impl ScriptFonts {
    pub fn covers(&self, ch: char) -> bool {
        self.blocks.iter().any(|&(lo, hi)| (lo..=hi).contains(&(ch as u32)))
    }
}

const HEBREW: &[(u32, u32)] = &[(0x0590, 0x05FF), (0xFB1D, 0xFB4F)];
const ARABIC: &[(u32, u32)] = &[(0x0600, 0x06FF), (0x0750, 0x077F), (0x0870, 0x08FF), (0xFB50, 0xFDFF), (0xFE70, 0xFEFF)];
const DEVANAGARI: &[(u32, u32)] = &[(0x0900, 0x097F), (0xA8E0, 0xA8FF)];
const BENGALI: &[(u32, u32)] = &[(0x0980, 0x09FF)];
const TAMIL: &[(u32, u32)] = &[(0x0B80, 0x0BFF)];
const THAI: &[(u32, u32)] = &[(0x0E00, 0x0E7F)];
const MYANMAR: &[(u32, u32)] = &[(0x1000, 0x109F), (0xA9E0, 0xA9FF), (0xAA60, 0xAA7F)];

#[cfg(any(target_os = "macos", target_os = "ios"))]
pub const SCRIPT_FONTS: &[ScriptFonts] = &[
    ScriptFonts { script: b"Hebr", blocks: HEBREW, files: &["sfhebrewttf", "arialhb"] },
    ScriptFonts { script: b"Arab", blocks: ARABIC, files: &["sfarabicttf", "geezapro"] },
    ScriptFonts { script: b"Deva", blocks: DEVANAGARI, files: &["kohinoorttc", "itfdevanagari"] },
    ScriptFonts { script: b"Beng", blocks: BENGALI, files: &["kohinoorbangla", "banglamn"] },
    ScriptFonts { script: b"Taml", blocks: TAMIL, files: &["sftamil", "tamilsangammn", "tamilmn"] },
    ScriptFonts { script: b"Thai", blocks: THAI, files: &["thonburi"] },
    ScriptFonts { script: b"Mymr", blocks: MYANMAR, files: &["notosansmyanmar", "myanmarsangammn", "myanmarmn"] },
];
#[cfg(windows)]
pub const SCRIPT_FONTS: &[ScriptFonts] = &[
    ScriptFonts { script: b"Hebr", blocks: HEBREW, files: &["segoeuittf", "arialttf"] },
    ScriptFonts { script: b"Arab", blocks: ARABIC, files: &["segoeuittf", "arialttf"] },
    ScriptFonts { script: b"Deva", blocks: DEVANAGARI, files: &["nirmala"] },
    ScriptFonts { script: b"Beng", blocks: BENGALI, files: &["nirmala"] },
    ScriptFonts { script: b"Taml", blocks: TAMIL, files: &["nirmala"] },
    ScriptFonts { script: b"Thai", blocks: THAI, files: &["leelawui", "tahomattf"] },
    ScriptFonts { script: b"Mymr", blocks: MYANMAR, files: &["mmrtext"] },
];
#[cfg(not(any(target_os = "macos", target_os = "ios", windows)))]
pub const SCRIPT_FONTS: &[ScriptFonts] = &[
    ScriptFonts { script: b"Hebr", blocks: HEBREW, files: &["notosanshebrew", "freesans"] },
    ScriptFonts { script: b"Arab", blocks: ARABIC, files: &["notosansarabic", "notonaskharabic", "freesans"] },
    ScriptFonts { script: b"Deva", blocks: DEVANAGARI, files: &["notosansdevanagari", "lohitdevanagari", "freesans"] },
    ScriptFonts { script: b"Beng", blocks: BENGALI, files: &["notosansbengali", "lohitbengali", "freesans"] },
    ScriptFonts { script: b"Taml", blocks: TAMIL, files: &["notosanstamil", "lohittamil", "freesans"] },
    ScriptFonts { script: b"Thai", blocks: THAI, files: &["notosansthai", "tlwg", "freesans"] },
    ScriptFonts { script: b"Mymr", blocks: MYANMAR, files: &["notosansmyanmar", "notoserifmyanmar", "padauk"] },
];

/// Whether `ch` is in a symbol block the eager symbol fallbacks often miss. General punctuation
/// and currency (dashes, quotes, €) are left out: Latin prose is full of them.
pub fn needs_symbols(ch: char) -> bool {
    matches!(ch as u32,
        0x2100..=0x2BFF | 0x2E00..=0x2E7F | 0x1D000..=0x1D7FF | 0x1F000..=0x1F0FF | 0x1F100..=0x1F1E5
        | 0x1F650..=0x1F67F | 0x1F700..=0x1F8FF | 0x1FA00..=0x1FA6F | 0x1FB00..=0x1FBFF)
}

/// Math alphanumerics, plus the Letterlike Symbols that fill that block's holes (`ℝ`, `ℎ`,
/// `ℬ`, ...), so double-struck and script runs keep one design.
pub fn is_math_alphanumeric(ch: char) -> bool {
    matches!(ch as u32,
        0x1D400..=0x1D7FF | 0x2102 | 0x210A..=0x2113 | 0x2115 | 0x2119..=0x211D | 0x2124 | 0x2128 | 0x212C..=0x212D
        | 0x212F..=0x2131 | 0x2133..=0x2134 | 0x2145..=0x2149)
}

/// Formal mathematical operators and delimiters that primary UI fonts either omit or draw at
/// mismatched optical scales (such as `⊕`/`⊗`, set/logic operators `∀ ∃ ∈ ∉ ∩ ∪ ⊂ ⊆`, and
/// mathematical brackets `⌈ ⌉ ⌊ ⌋ ⟨ ⟩`), routed to the math font family (`Route::Math`) so
/// formulas never mix `Segoe UI Symbol` beside `Inter`.
///
/// Common prose comparison/arithmetic operators covered cleanly by primary UI faces (`−`, `∙`,
/// `√`, `∞`, `≈`, `≠`, `≤`, `≥`, `∑`, `∏`, `∂`, `∆`, `∫`) are excluded so ordinary labels
/// (`"threshold ≥ 95%"`) stay on the primary font without loading system math fallbacks.
pub fn is_math_operator(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x2200..=0x22FF
            | 0x2308..=0x230B
            | 0x27C0..=0x27EF
            | 0x2980..=0x29FF
            | 0x2A00..=0x2AFF
    ) && !matches!(
        cp,
        0x2202 | 0x2206 | 0x220F | 0x2211 | 0x2212 | 0x2219 | 0x221A | 0x221E
            | 0x222B | 0x2248 | 0x2260 | 0x2264 | 0x2265
    )
}

/// Any character routed to `Route::Math` (math alphanumerics or formal math operators).
pub fn is_math_symbol(ch: char) -> bool {
    is_math_alphanumeric(ch) || is_math_operator(ch)
}

/// Standalone non-connecting symbol whose adjacent glyphs must keep a visible ink gap
/// (mathematical operators, arrows, technical/keyboard symbols, misc symbols, dingbats, and
/// enclosing keycap sequences such as `1\u{FE0F}\u{20E3}2\u{FE0F}\u{20E3}`).
/// Excludes box-drawing (`U+2500..=U+257F`), block elements (`U+2580..=U+259F`), and Braille
/// (`U+2800..=U+28FF`) which intentionally join edge-to-edge.
pub fn is_collision_guarded_symbol(ch: char) -> bool {
    matches!(
        ch as u32,
        0x20E3
            | 0x2190..=0x21FF
            | 0x2200..=0x22FF
            | 0x2300..=0x23FF
            | 0x2600..=0x27FF
            | 0x2900..=0x2AFF
    )
}

pub use rune_text_types::font_types::{TextEmojiFallback, is_keyboard_symbol, is_pictographic};

/// Whether grapheme `g` draws as an emoji: `U+FE0F`, a character emoji by default
/// (`Emoji_Presentation`: ✅ ⚡ 🔥, not ☺ ✓ ©), a skin tone, a keycap, a flag or a tag
/// sequence, unless `U+FE0E` asks for text.
pub fn is_emoji(g: &str) -> bool {
    if g.contains('\u{FE0E}') { return false; }
    g.chars().any(|c| matches!(c as u32, 0xFE0F | 0x20E3 | 0x1F3FB..=0x1F3FF | 0x1F1E6..=0x1F1FF | 0xE0020..=0xE007F))
        || g.chars().next().is_some_and(rune_unicode::is_emoji_presentation)
}

#[inline]
const fn is_emoji_component(ch: char) -> bool {
    matches!(
        ch as u32,
        0x23 | 0x2A
            | 0x30..=0x39
            | 0x200D
            | 0x20E3
            | 0xFE0F
            | 0x1F1E6..=0x1F1FF
            | 0x1F3FB..=0x1F3FF
            | 0x1F9B0..=0x1F9B3
            | 0xE0020..=0xE007F
    )
}

/// Whether grapheme `g` is a text-presentation emoji eligible for [`Route::TextEmoji`] under
/// `mode` (its first scalar has Unicode `Emoji` and is not `Emoji_Component`, honoring `U+FE0E`
/// unless `mode` is [`TextEmojiFallback::ColorIgnoreTextSelector`]).
pub fn is_text_emoji(g: &str, mode: TextEmojiFallback) -> bool {
    match mode {
        TextEmojiFallback::Text => false,
        TextEmojiFallback::Color if g.contains('\u{FE0E}') => false,
        TextEmojiFallback::Color | TextEmojiFallback::ColorIgnoreTextSelector => g
            .chars()
            .next()
            .is_some_and(|c| rune_unicode::is_emoji(c) && !is_emoji_component(c)),
    }
}

/// Returns the byte index of the first non-ASCII byte (`>= 0x80`) in `bytes[from..]`,
/// or `bytes.len()` if the remainder is pure ASCII.
#[inline]
fn find_non_ascii(bytes: &[u8], from: usize) -> usize {
    const HIGH_BITS: u64 = 0x8080_8080_8080_8080;
    let mut pos = from;
    let chunks = bytes[from..].chunks_exact(8);
    let rem = chunks.remainder();
    for chunk in chunks {
        let word = u64::from_le_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]);
        let masked = word & HIGH_BITS;
        if masked != 0 {
            return pos + (masked.trailing_zeros() as usize / 8);
        }
        pos += 8;
    }
    for (i, &b) in rem.iter().enumerate() {
        if b >= 0x80 {
            return pos + i;
        }
    }
    bytes.len()
}

/// Populates `out` with routed byte ranges of `text`, merging neighbours on the same route.
///
/// No ASCII-only grapheme can match `Route::Emoji`, `Route::Keyboard`, or `Route::Math`. Any run
/// of two or more ASCII bytes resets UAX #29 lookbehind state (`Prepend`, `RI`, `ZWJ`, `InCB`) and
/// contains a grapheme boundary between its first two bytes unless they are `\r\n` (GB3); even when
/// a chunk cut splits `\r\n`, routes remain bit-exact because both halves are unrouted ASCII and
/// GB4/GB5 (`÷ CR`, `LF ÷`) unconditionally break on the outer edges. Skipping ASCII runs via
/// 8-byte word loads restricts `grapheme_indices(true)` to slices spanning non-ASCII runs plus one
/// leading/trailing ASCII byte of context (preserving keycaps such as `1\u{FE0F}\u{20E3}`,
/// `FE0E`/`FE0F` variation selectors, and `Prepend + ASCII + Extend`).
pub fn routes_into(text: &str, out: &mut Vec<(Range<usize>, Route)>) {
    routes_into_with(text, TextEmojiFallback::Text, out);
}

/// Like [`routes_into`], optionally routing text-presentation emoji graphemes to
/// [`Route::TextEmoji`] according to `text_emoji`.
pub fn routes_into_with(
    text: &str,
    text_emoji: TextEmojiFallback,
    out: &mut Vec<(Range<usize>, Route)>,
) {
    out.clear();
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut non_ascii = find_non_ascii(bytes, 0);
    if non_ascii == len {
        return;
    }
    let mut push = |range: Range<usize>, route| match out.last_mut() {
        Some((last, r)) if *r == route && last.end == range.start => last.end = range.end,
        _ => out.push((range, route)),
    };
    while non_ascii < len {
        let chunk_start = non_ascii.saturating_sub(1);
        let mut cursor = non_ascii;
        let chunk_end = loop {
            while cursor < len && bytes[cursor] >= 0x80 {
                cursor += 1;
            }
            if cursor == len {
                non_ascii = len;
                break len;
            }
            if cursor + 1 < len && bytes[cursor + 1] < 0x80 {
                let end = cursor + 1;
                non_ascii = find_non_ascii(bytes, cursor + 2);
                break end;
            }
            if cursor + 1 == len {
                non_ascii = len;
                break len;
            }
            cursor += 1;
        };
        // Whole graphemes, so a ZWJ sequence with `FE0F` or a keyboard glyph with `FE0E` keeps one font.
        for (i, g) in grapheme_indices(&text[chunk_start..chunk_end]) {
            if g.is_ascii() {
                continue;
            }
            let start = chunk_start + i;
            if is_emoji(g) {
                push(start..start + g.len(), Route::Emoji);
                continue;
            }
            if g.chars().any(is_keyboard_symbol) {
                push(start..start + g.len(), Route::Keyboard);
                continue;
            }
            if is_text_emoji(g, text_emoji) {
                push(start..start + g.len(), Route::TextEmoji);
                continue;
            }
            for (j, ch) in g.char_indices() {
                if is_math_symbol(ch) {
                    push(start + j..start + j + ch.len_utf8(), Route::Math);
                }
            }
        }
    }
}

/// Routed byte ranges of `text`, merging neighbours on the same route.
#[cfg(any(test, feature = "test-hooks"))]
pub fn routes(text: &str) -> Vec<(Range<usize>, Route)> {
    let mut out = Vec::new();
    routes_into(text, &mut out);
    out
}

/// Removes or splits `Route::Keyboard` entries where they overlap sorted, disjoint `excluded`
/// byte ranges (for example explicit `SpanFamily::Named(...)` overrides).
pub fn strip_keyboard_routes(routes: &mut Vec<(Range<usize>, Route)>, excluded: &[Range<usize>]) {
    if excluded.is_empty() || !routes.iter().any(|(_, r)| *r == Route::Keyboard) {
        return;
    }
    let prev = std::mem::take(routes);
    routes.reserve(prev.len());
    for (range, route) in prev {
        if route != Route::Keyboard {
            routes.push((range, route));
            continue;
        }
        let mut cursor = range.start;
        for ex in excluded {
            if ex.end <= cursor {
                continue;
            }
            if ex.start >= range.end {
                break;
            }
            if ex.start > cursor {
                routes.push((cursor..ex.start, Route::Keyboard));
            }
            cursor = cursor.max(ex.end);
            if cursor >= range.end {
                break;
            }
        }
        if cursor < range.end {
            routes.push((cursor..range.end, Route::Keyboard));
        }
    }
}

#[cfg(test)]
#[path = "fallback_tests.rs"]
mod tests;
