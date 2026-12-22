//! Strips WGSL comments and redundant whitespace at build time for `wasm32` builds.
//!
//! WGSL has no string literals and no newline-sensitive statements (outside `//` line comments),
//! so removing `//` line comments, nested `/* ... */` block comments, line breaks, and redundant
//! whitespace around punctuation preserves the exact WGSL token stream and shader semantics while
//! keeping a single space wherever two separated tokens could otherwise merge.

/// Returns `src` with comments, line breaks, and redundant whitespace removed while preserving the
/// exact WGSL token stream.
#[allow(dead_code)]
#[doc(hidden)]
pub fn minify(src: &str) -> String {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;
    let mut depth = 0usize;
    let mut in_line_comment = false;
    let mut pending_ws = false;

    while i < len {
        let b = bytes[i];
        if in_line_comment {
            if b == b'\n' || b == b'\r' {
                in_line_comment = false;
                pending_ws = true;
            }
            i += 1;
            continue;
        }
        if depth == 0 && b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            in_line_comment = true;
            i += 2;
            continue;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            depth += 1;
            pending_ws = true;
            i += 2;
            continue;
        }
        if depth > 0 && b == b'*' && i + 1 < len && bytes[i + 1] == b'/' {
            depth -= 1;
            pending_ws = true;
            i += 2;
            continue;
        }
        if depth > 0 {
            i += 1;
            continue;
        }
        if b.is_ascii_whitespace() || b == 0x0b {
            pending_ws = true;
            i += 1;
            continue;
        }
        if pending_ws && out.as_bytes().last().copied().is_some_and(|prev| needs_space(prev, b)) {
            out.push(' ');
        }
        pending_ws = false;
        if b.is_ascii() {
            out.push(b as char);
            i += 1;
        } else {
            let step = src[i..].chars().next().map_or(1, char::len_utf8);
            out.push_str(&src[i..i + step]);
            i += step;
        }
    }
    out
}

#[allow(dead_code)]
fn needs_space(prev: u8, next: u8) -> bool {
    if is_ident(prev) && is_ident(next) {
        return true;
    }
    if (prev.is_ascii_digit() && next == b'.')
        || (prev == b'.' && (next.is_ascii_alphanumeric() || next == b'_'))
    {
        return true;
    }
    matches!(
        (prev, next),
        (b'/', b'/' | b'*' | b'=')
            | (b'*', b'/' | b'=')
            | (b'%' | b'^' | b'=' | b'!', b'=')
            | (b'+', b'+' | b'=')
            | (b'-', b'-' | b'=' | b'>')
            | (b'<', b'<' | b'=')
            | (b'>', b'>' | b'=')
            | (b'&', b'&' | b'=')
            | (b'|', b'|' | b'=')
    )
}

#[allow(dead_code)]
fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || !b.is_ascii()
}
