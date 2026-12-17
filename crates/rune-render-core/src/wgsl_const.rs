//! Pure inline WGSL `const <NAME>: &str = r#*"..."#*;` extraction shared by `build.rs` and tests.

fn is_rust_ident(s: &str) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_valid_vis_restriction(inner: &str) -> bool {
    let inner = inner.trim();
    if matches!(inner, "crate" | "super" | "self") {
        return true;
    }
    let Some(rest) = inner.strip_prefix("in") else {
        return false;
    };
    let path = rest.trim_start();
    if path.len() == rest.len() || path.is_empty() {
        return false;
    }
    let mut segs = path.split("::").map(str::trim);
    let Some(first) = segs.next() else {
        return false;
    };
    matches!(first, "crate" | "self" | "super") && segs.all(is_rust_ident)
}

/// Validates and strips an optional Rust visibility prefix (`""`, `"pub "`, `"pub(crate) "`,
/// `"pub(super) "`, `"pub(self) "`, or `"pub(in <valid-rust-path>) "`).
fn strip_visibility_prefix(s: &str) -> Option<&str> {
    let Some(after_pub) = s.strip_prefix("pub") else {
        return Some(s);
    };
    let after_ws = after_pub.trim_start();
    if let Some(in_parens) = after_ws.strip_prefix('(') {
        let (inner, rest) = in_parens.split_once(')')?;
        if !is_valid_vis_restriction(inner) {
            return None;
        }
        let after_paren = rest.trim_start();
        return (after_paren.len() < rest.len()).then_some(after_paren);
    }
    (after_ws.len() < after_pub.len()).then_some(after_ws)
}

fn skip_raw_string(bytes: &[u8], i: usize) -> Option<usize> {
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let prev_ok = i == 0
        || !is_ident(bytes[i - 1])
        || (bytes[i - 1] == b'b' && (i == 1 || !is_ident(bytes[i - 2])));
    if bytes[i] != b'r' || !prev_ok {
        return None;
    }
    let mut h = 0;
    while bytes.get(i + 1 + h) == Some(&b'#') {
        h += 1;
    }
    if bytes.get(i + 1 + h) != Some(&b'"') {
        return None;
    }
    let mut j = i + 2 + h;
    while j < bytes.len() {
        if bytes[j] == b'"'
            && bytes[j + 1..].len() >= h
            && bytes[j + 1..j + 1 + h].iter().all(|&b| b == b'#')
        {
            return Some(j + 1 + h);
        }
        j += 1;
    }
    Some(bytes.len())
}

/// Extracts the body of `[pub[(...)]] const <name>: &str = r#*"..."#*;` from an inline WGSL
/// Rust module, skipping line/nested-block comments, string literals, and malformed visibilities.
#[allow(dead_code)]
#[doc(hidden)]
pub fn extract_const<'a>(src: &'a str, name: &str) -> &'a str {
    let priv_needle = format!("const {name}: &str = r");
    let bytes = src.as_bytes();
    let (mut i, mut block_depth, mut at_code_start) = (0, 0usize, true);
    let mut found_rest = None;
    while i < bytes.len() {
        if block_depth > 0 {
            if bytes[i..].starts_with(b"/*") {
                block_depth += 1;
                i += 2;
            } else if bytes[i..].starts_with(b"*/") {
                block_depth -= 1;
                i += 2;
            } else {
                if bytes[i] == b'\n' {
                    at_code_start = true;
                }
                i += 1;
            }
            continue;
        }
        if bytes[i..].starts_with(b"//") {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if bytes[i..].starts_with(b"/*") {
            block_depth = 1;
            i += 2;
            continue;
        }
        if bytes[i] == b'\n' {
            at_code_start = true;
            i += 1;
            continue;
        }
        if bytes[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if at_code_start {
            if let Some(rest) =
                strip_visibility_prefix(&src[i..]).and_then(|s| s.strip_prefix(&priv_needle))
            {
                found_rest = Some(rest);
                break;
            }
            at_code_start = false;
        }
        if let Some(next) = skip_raw_string(bytes, i) {
            i = next;
        } else if bytes[i] == b'"' {
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(bytes.len());
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
        } else if bytes[i] == b'\'' {
            if bytes.get(i + 1) == Some(&b'\\') && bytes.get(i + 3) == Some(&b'\'') {
                i += 4;
            } else if bytes.get(i + 2) == Some(&b'\'') {
                i += 3;
            } else {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    let rest =
        found_rest.unwrap_or_else(|| panic!("inline WGSL source missing `const {name}: &str = r`"));
    let hashes = rest.bytes().take_while(|&b| b == b'#').count();
    let body = rest[hashes..]
        .strip_prefix('"')
        .unwrap_or_else(|| panic!("inline WGSL `{name}` missing opening quote"));
    let end = format!("\"{};", "#".repeat(hashes));
    let len = body
        .find(&end)
        .unwrap_or_else(|| panic!("inline WGSL `{name}` missing closing `{end}`"));
    &body[..len]
}