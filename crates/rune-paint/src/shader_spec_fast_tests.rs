use super::ELEMENT_SHADER_PRELUDE_WGSL;

const SHADER_SPEC_SRC: &str = include_str!("shader_spec.rs");
const RAW_MARKER: &str = "pub const ELEMENT_SHADER_PRELUDE_WGSL: &str = r#\"";
const MIN_MARKER: &str = "pub const ELEMENT_SHADER_PRELUDE_WGSL: &str = \"";

#[test]
fn wasm32_prelude_matches_minified_verbatim_prelude() {
    let src = SHADER_SPEC_SRC.replace("\r\n", "\n");
    let (head, after_raw) = src
        .split_once(RAW_MARKER)
        .expect("verbatim ELEMENT_SHADER_PRELUDE_WGSL marker in shader_spec.rs");
    assert!(
        head.ends_with("#[cfg(not(target_arch = \"wasm32\"))]\n"),
        "verbatim ELEMENT_SHADER_PRELUDE_WGSL must stay gated on not(wasm32)"
    );
    let (raw, after_close) = after_raw
        .split_once("\"#")
        .expect("unterminated verbatim ELEMENT_SHADER_PRELUDE_WGSL");
    let tail = after_close
        .strip_prefix(';')
        .expect("verbatim ELEMENT_SHADER_PRELUDE_WGSL must end with `\"#;`");
    let (between, after_min) = tail
        .split_once(MIN_MARKER)
        .expect("wasm32 ELEMENT_SHADER_PRELUDE_WGSL marker after verbatim arm");
    assert!(
        between.ends_with("#[cfg(target_arch = \"wasm32\")]\n"),
        "minified ELEMENT_SHADER_PRELUDE_WGSL must stay gated on wasm32"
    );
    let minified = after_min
        .split_once("\";")
        .expect("unterminated wasm32 ELEMENT_SHADER_PRELUDE_WGSL")
        .0;

    assert!(
        !minified.bytes().any(|b| matches!(b, b'\\' | b'"' | b'\n' | b'\r')),
        "wasm32 prelude must stay an unescaped single-line string literal"
    );
    assert!(!minified.contains("//") && !minified.contains("/*"));
    assert!(minified.len() < raw.len());
    assert_eq!(
        minified,
        minify_wgsl(raw),
        "wasm32 ELEMENT_SHADER_PRELUDE_WGSL drifted from wgsl_minify::minify(verbatim)"
    );

    #[cfg(not(target_arch = "wasm32"))]
    assert_eq!(ELEMENT_SHADER_PRELUDE_WGSL, raw);
    #[cfg(target_arch = "wasm32")]
    assert_eq!(ELEMENT_SHADER_PRELUDE_WGSL, minified);
}

// Mirrors `crates/rune-render-core/src/wgsl_minify.rs::minify`: `rune-paint` is a leaf crate whose
// `shader_sources_tests` forbids includes or `#[path]` outside `CARGO_MANIFEST_DIR`.
fn minify_wgsl(src: &str) -> String {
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

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || !b.is_ascii()
}
