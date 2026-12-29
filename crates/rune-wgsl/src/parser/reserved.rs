//! WGSL reserved-word table (W3C WGSL §16.2) packed into a reloc-free `.rodata` pool.
//!
//! Browser WebGPU (Tint / Naga) rejects any WGSL module containing a reserved word token. Checking
//! the token stream in `parse_module` surfaces those rejections during native parsing and tests.

#![forbid(unsafe_code)]

use crate::WgslError;
use crate::lexer::{RawToken, TokenKind};

/// Count of strictly sorted WGSL reserved words.
pub(super) const WGSL_RESERVED_COUNT: usize = 146;

const RAW: [&str; WGSL_RESERVED_COUNT] = [
    "NULL", "Self", "abstract", "active", "alignas", "alignof", "as", "asm", "asm_fragment",
    "async", "attribute", "auto", "await", "become", "cast", "catch", "class", "co_await",
    "co_return", "co_yield", "coherent", "column_major", "common", "compile", "compile_fragment",
    "concept", "const_cast", "consteval", "constexpr", "constinit", "crate", "debugger",
    "decltype", "delete", "demote", "demote_to_helper", "do", "dynamic_cast", "enum", "explicit",
    "export", "extends", "extern", "external", "fallthrough", "filter", "final", "finally",
    "friend", "from", "fxgroup", "get", "goto", "groupshared", "highp", "impl", "implements",
    "import", "inline", "instanceof", "interface", "layout", "lowp", "macro", "macro_rules",
    "match", "mediump", "meta", "mod", "module", "move", "mut", "mutable", "namespace", "new",
    "nil", "noexcept", "noinline", "nointerpolation", "non_coherent", "noncoherent",
    "noperspective", "null", "nullptr", "of", "operator", "package", "packoffset", "partition",
    "pass", "patch", "pixelfragment", "precise", "precision", "premerge", "priv", "protected",
    "pub", "public", "readonly", "ref", "regardless", "register", "reinterpret_cast", "require",
    "resource", "restrict", "self", "set", "shared", "sizeof", "smooth", "snorm", "static",
    "static_assert", "static_cast", "std", "subroutine", "super", "target", "template", "this",
    "thread_local", "throw", "trait", "try", "type", "typedef", "typeid", "typename", "typeof",
    "union", "unless", "unorm", "unsafe", "unsized", "use", "using", "varying", "virtual",
    "volatile", "wgsl", "where", "with", "writeonly", "yield",
];

const fn total_len(items: &[&str]) -> usize {
    let (mut i, mut n) = (0, 0);
    while i < items.len() {
        n += items[i].len();
        i += 1;
    }
    n
}

const fn len_bounds(items: &[&str]) -> (usize, usize) {
    let (mut i, mut lo, mut hi) = (0, usize::MAX, 0);
    while i < items.len() {
        let n = items[i].len();
        if n < lo {
            lo = n;
        }
        if n > hi {
            hi = n;
        }
        i += 1;
    }
    (lo, hi)
}

const fn pack_words<const B: usize, const N: usize>(items: &[&str]) -> ([u8; B], [u16; N]) {
    let (mut pool, mut offs, mut i, mut off) = ([0u8; B], [0u16; N], 0, 0usize);
    while i < items.len() {
        let (b, mut j) = (items[i].as_bytes(), 0);
        assert!(!b.is_empty());
        while j < b.len() {
            assert!(b[j].is_ascii());
            pool[off] = b[j];
            off += 1;
            j += 1;
        }
        if i > 0 {
            let (p, mut k) = (items[i - 1].as_bytes(), 0);
            while k < p.len() && k < b.len() && p[k] == b[k] {
                k += 1;
            }
            assert!(k < b.len() && (k == p.len() || p[k] < b[k]));
        }
        assert!(off <= u16::MAX as usize);
        offs[i + 1] = off as u16;
        i += 1;
    }
    assert!(i + 1 == N && off == B);
    (pool, offs)
}

const LEN_BOUNDS: (usize, usize) = len_bounds(&RAW);
const PACKED: ([u8; total_len(&RAW)], [u16; WGSL_RESERVED_COUNT + 1]) = pack_words(&RAW);
static RESERVED_POOL: [u8; total_len(&RAW)] = PACKED.0;
static RESERVED_OFFSETS: [u16; WGSL_RESERVED_COUNT + 1] = PACKED.1;

/// Returns `true` when `word` is a WGSL reserved word.
pub(super) fn is_reserved_word(word: &str) -> bool {
    let needle = word.as_bytes();
    if needle.len() < LEN_BOUNDS.0 || needle.len() > LEN_BOUNDS.1 {
        return false;
    }
    let (mut lo, mut hi) = (0, WGSL_RESERVED_COUNT);
    while lo < hi {
        let mid = lo.midpoint(hi);
        let (s, e) = (RESERVED_OFFSETS[mid], RESERVED_OFFSETS[mid + 1]);
        match RESERVED_POOL[usize::from(s)..usize::from(e)].cmp(needle) {
            std::cmp::Ordering::Less => lo = mid + 1,
            std::cmp::Ordering::Equal => return true,
            std::cmp::Ordering::Greater => hi = mid,
        }
    }
    false
}

/// Rejects the first WGSL reserved-word token in `tokens`.
pub(super) fn reject_reserved_words(source: &str, tokens: &[RawToken]) -> Result<(), WgslError> {
    for tok in tokens {
        if tok.kind != TokenKind::Ident {
            continue;
        }
        let word = &source[tok.span.start..tok.span.end];
        if is_reserved_word(word) {
            return Err(WgslError::at(tok.span, format!("'{word}' is a reserved WGSL keyword")));
        }
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn reserved_word(i: usize) -> &'static str {
    let (s, e) = (RESERVED_OFFSETS[i], RESERVED_OFFSETS[i + 1]);
    let bytes = &RESERVED_POOL[usize::from(s)..usize::from(e)];
    let Ok(word) = core::str::from_utf8(bytes) else { unreachable!("ASCII") };
    word
}
