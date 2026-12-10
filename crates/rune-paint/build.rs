//! Extracts canonical shader constants and ABI parameters from Rune's WGSL sources into
//! `$OUT_DIR/shader_consts.rs`.
//!
//! Inside the workspace the canonical WGSL files live in `../rune-render/src/shaders/*.wgsl`. When
//! packaged for publication (`scripts/publish-crates.sh`), those six files are staged under
//! `shaders/*.wgsl` so the unpacked crate builds without reaching outside its manifest root.
//! Each file's `\r\n` is read as `\n` so Windows CRLF checkouts match LF checkouts.

use std::path::Path;

#[path = "build/consts.rs"]
mod consts;

use consts::{WgslSources, parse_shader_consts};

const FS_ENTRY: &str = "@fragment\nfn fs(i: Out) -> @location(0) vec4<f32> {";

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=build/consts.rs");
    // Prefer crate-local staged shaders (published .crate archive); otherwise read the workspace's
    // single source of truth in crates/rune-render/src/shaders/.
    let shader_dir = if Path::new("shaders/clip.wgsl").is_file() {
        "shaders"
    } else {
        "../rune-render/src/shaders"
    };
    let read = |name: &str| {
        let path = format!("{shader_dir}/{name}");
        println!("cargo::rerun-if-changed={path}");
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
        text.replace("\r\n", "\n")
    };
    let clip_wgsl = read("clip.wgsl");
    let shader_wgsl = read("shader.wgsl");
    let outline_wgsl = read("outline.wgsl");
    let layer_blur_wgsl = read("layer_blur.wgsl");
    let backdrop_blur_wgsl = read("backdrop_blur.wgsl");
    let backdrop_composite_wgsl = read("backdrop_composite.wgsl");

    let generated = parse_shader_consts(&WgslSources {
        dir: shader_dir,
        clip: &clip_wgsl,
        shader: &shader_wgsl,
        outline: &outline_wgsl,
        layer_blur: &layer_blur_wgsl,
        backdrop_blur: &backdrop_blur_wgsl,
        backdrop_composite: &backdrop_composite_wgsl,
    });

    let out = Path::new(&std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR")).to_owned();
    std::fs::write(out.join("shader_consts.rs"), generated)
        .unwrap_or_else(|e| panic!("shader_consts.rs: {e}"));
}

struct WgslDecl {
    raw_value: String,
    line: String,
}

/// Strips `//` line comments while preserving newlines.
fn strip_comments(src: &str) -> String {
    src.lines()
        .map(|line| line.split_once("//").map_or(line, |(code, _)| code))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Collapses runs of ASCII whitespace into single spaces.
fn normalize_ws(src: &str) -> String {
    src.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Parses a top-level `<keyword> <name>: <expected_ty> = <value>;` declaration, failing the build
/// if missing, duplicated, or typed differently.
fn parse_decl(path: &str, code: &str, keyword: &str, name: &str, expected_ty: &str) -> WgslDecl {
    let prefix = format!("{keyword} ");
    let mut found = Vec::new();
    for raw_line in code.lines() {
        let line = raw_line.trim();
        let Some(rest) = line.strip_prefix(&prefix) else { continue };
        let Some((lhs, rhs)) = rest.split_once(':') else { continue };
        if lhs.trim() != name { continue; }
        let Some((ty, value_part)) = rhs.split_once('=') else {
            panic!("{path}: malformed `{keyword} {name}` declaration: `{line}`");
        };
        assert_eq!(ty.trim(), expected_ty, "{path}: `{keyword} {name}` must have type `{expected_ty}`, found `{}`", ty.trim());
        let raw_value = value_part.trim().strip_suffix(';')
            .unwrap_or_else(|| panic!("{path}: `{keyword} {name}` missing trailing `;`: `{line}`"))
            .trim()
            .to_owned();
        found.push(WgslDecl { raw_value, line: line.to_owned() });
    }
    assert_eq!(found.len(), 1, "{path}: expected exactly one `{keyword} {name}: {expected_ty} = ...;`, found {}", found.len());
    found.pop().unwrap()
}

/// Formats a WGSL float literal as a Rust `f32` literal while validating it parses cleanly.
fn parse_f32(path: &str, what: &str, raw: &str) -> (f32, String) {
    let trimmed = raw.trim().strip_suffix('f').unwrap_or(raw.trim());
    let val: f32 = trimmed.parse().unwrap_or_else(|e| panic!("{path}: invalid f32 for {what} (`{raw}`): {e}"));
    assert!(val.is_finite(), "{path}: non-finite f32 for {what} (`{raw}`)");
    // Emit `core::f32::consts::PI` when the parsed WGSL literal has the exact same `f32` bits
    // (for example `3.14159265_f32.to_bits() == core::f32::consts::PI.to_bits()`), avoiding
    // `clippy::approx_constant` without perturbing shader hashes or bit parity.
    let lit = if val.to_bits() == core::f32::consts::PI.to_bits() {
        "core::f32::consts::PI".to_owned()
    } else if trimmed.contains('.') || trimmed.contains('e') || trimmed.contains('E') {
        format!("{trimmed}_f32")
    } else {
        format!("{trimmed}.0_f32")
    };
    (val, lit)
}

fn parse_u32(path: &str, what: &str, raw: &str) -> u32 {
    let trimmed = raw.trim().strip_suffix('u').unwrap_or(raw.trim());
    if let Some(hex) = trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).unwrap_or_else(|e| panic!("{path}: invalid hex u32 for {what} (`{raw}`): {e}"))
    } else {
        trimmed.parse::<u32>().unwrap_or_else(|e| panic!("{path}: invalid u32 for {what} (`{raw}`): {e}"))
    }
}

fn parse_bool(path: &str, what: &str, raw: &str) -> bool {
    match raw.trim() {
        "true" => true,
        "false" => false,
        other => panic!("{path}: invalid bool for {what} (`{other}`)"),
    }
}

/// Extracts the whitespace-normalized body of a unique WGSL `fn <name>` or `struct <name>` block.
fn wgsl_block(path: &str, code: &str, kind: &str, name: &str) -> String {
    let needle = format!("{kind} {name}");
    let bytes = code.as_bytes();
    let mut matches = Vec::new();
    let mut from = 0;
    while let Some(rel) = code[from..].find(&needle) {
        let start = from + rel;
        let after = start + needle.len();
        from = after;
        let prev_ok = start == 0 || !is_ident_byte(bytes[start - 1]);
        let next = code[after..].trim_start().as_bytes().first().copied();
        let next_ok = match kind {
            "fn" => next == Some(b'('),
            "struct" => next == Some(b'{'),
            _ => false,
        };
        if !prev_ok || !next_ok { continue; }
        let open_rel = code[after..].find('{').unwrap_or_else(|| panic!("{path}: `{kind} {name}` has no opening brace"));
        let body_start = after + open_rel + 1;
        let mut depth = 1usize;
        let mut body_end = None;
        for (off, ch) in code[body_start..].char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        body_end = Some(body_start + off);
                        break;
                    }
                }
                _ => {}
            }
        }
        let end = body_end.unwrap_or_else(|| panic!("{path}: `{kind} {name}` has unbalanced braces"));
        matches.push(normalize_ws(&code[body_start..end]));
    }
    assert_eq!(matches.len(), 1, "{path}: expected exactly one `{kind} {name}`, found {}", matches.len());
    matches.pop().unwrap()
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Matches a template with `{}` holes against whitespace-normalized WGSL code.
/// Holes never span `;`, `{`, or `}` so captures stay within a single expression.
fn capture_all<'a>(haystack: &'a str, pattern: &str) -> Vec<Vec<&'a str>> {
    let parts: Vec<&str> = pattern.split("{}").collect();
    assert!(parts.len() >= 2, "template must contain at least one `{{}}`: {pattern}");
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(rel) = haystack[pos..].find(parts[0]) {
        let mut cursor = pos + rel + parts[0].len();
        let mut caps = Vec::with_capacity(parts.len() - 1);
        let mut ok = true;
        for part in &parts[1..] {
            let Some(next_rel) = haystack[cursor..].find(part) else { ok = false; break };
            let cap = haystack[cursor..cursor + next_rel].trim();
            if cap.is_empty() || cap.contains(';') || cap.contains('{') || cap.contains('}') {
                ok = false;
                break;
            }
            caps.push(cap);
            cursor += next_rel + part.len();
        }
        if ok {
            out.push(caps);
            pos = cursor;
        } else {
            pos = pos + rel + 1;
        }
    }
    out
}

fn capture_once<'a>(path: &str, label: &str, haystack: &'a str, pattern: &str) -> Vec<&'a str> {
    let mut all = capture_all(haystack, pattern);
    assert_eq!(all.len(), 1, "{path}: expected exactly one `{label}` matching `{pattern}`, found {}", all.len());
    all.pop().unwrap()
}

fn capture_unique<'a>(path: &str, label: &str, haystack: &'a str, pattern: &str) -> Vec<&'a str> {
    let all = capture_all(haystack, pattern);
    assert!(!all.is_empty(), "{path}: expected at least one `{label}` matching `{pattern}`, found none");
    let first = &all[0];
    assert!(all.iter().all(|c| c == first), "{path}: conflicting `{label}` values across shader: {all:?}");
    first.clone()
}

fn kind_between(path: &str, label: &str, lo: f32, hi: f32) -> u8 {
    assert!((hi - lo - 1.0).abs() < 1e-6, "{path}: {label} bounds ({lo}, {hi}) must bracket one integer kind");
    let mid = lo + 0.5;
    assert!(mid >= 0.0 && mid <= u8::MAX as f32 && mid.fract() == 0.0, "{path}: {label} midpoint {mid} is not a valid kind");
    mid as u8
}

fn unique_kind_in(path: &str, label: &str, lo_excl: f32, hi_excl: f32) -> u8 {
    let first = lo_excl.floor() as i32 + 1;
    let last = hi_excl.ceil() as i32 - 1;
    assert!(first == last && first >= 0 && first <= u8::MAX as i32,
        "{path}: {label} bounds ({lo_excl}, {hi_excl}) must enclose a single integer kind");
    first as u8
}

fn parse_vertex_locations(path: &str, struct_body: &str) -> Vec<(String, u32)> {
    capture_all(struct_body, "@location({}) {}:")
        .into_iter()
        .map(|c| (c[1].to_owned(), parse_u32(path, &format!("@location({})", c[1]), c[0])))
        .collect()
}

fn require_location(path: &str, locs: &[(String, u32)], field: &str) -> u32 {
    let found: Vec<u32> = locs.iter().filter(|(name, _)| name == field).map(|(_, loc)| *loc).collect();
    assert_eq!(found.len(), 1, "{path}: struct In must declare `@location(...) {field}:` once");
    found[0]
}
