//! Rust symbol demangling (legacy `_ZN`, v0 `_R`, and pre-demangled) and panic-entry matching for
//! `rune strip-panics`.

use super::RewriteKind;

const NOTIFY_EXACT: &[&str] = &[
    "core::panicking::panic",
    "core::panicking::panic_str",
    "core::panicking::panic_fmt",
    "core::panicking::panic_explicit",
    "core::panicking::panic_bounds_check",
    "core::panicking::panic_misaligned_pointer_dereference",
    "core::panicking::panic_null_pointer_dereference",
    "core::panicking::panic_invalid_enum_construction",
    "core::panicking::assert_failed_inner",
    "core::option::unwrap_failed",
    "core::option::expect_failed",
    "core::result::unwrap_failed",
    "core::str::slice_error_fail",
    "core::str::slice_error_fail_rt",
    "core::cell::panic_already_borrowed",
    "core::cell::panic_already_mutably_borrowed",
    "alloc::raw_vec::handle_error",
    "alloc::raw_vec::capacity_overflow",
    "std::panicking::begin_panic_handler",
    "std::panicking::panic_handler",
    "std::panicking::panic_with_hook",
    "std::panicking::rust_panic_with_hook",
    "std::panicking::rust_panic_without_hook",
    "std::panicking::panic_already_borrowed",
    "std::rt::panic_fmt",
    "std::rt::begin_panic_fmt",
    "std::panic::resume_unwind",
    "rust_begin_unwind",
];

const NOTIFY_GENERIC: &[&str] = &[
    "core::panicking::panic_display",
    "core::panicking::unreachable_display",
    "core::panicking::assert_failed",
    "core::panicking::assert_matches_failed",
    "std::panicking::begin_panic",
    "std::panic::panic_any",
];

const TRAP_ONLY_EXACT: &[&str] = &[
    "core::panicking::panic_nounwind",
    "core::panicking::panic_nounwind_fmt",
    "core::panicking::panic_nounwind_nobacktrace",
    "core::panicking::panic_in_cleanup",
    "core::panicking::panic_cannot_unwind",
    "std::panicking::panic_in_cleanup",
    "std::panicking::panic_cannot_unwind",
    "alloc::alloc::handle_alloc_error",
    "std::alloc::rust_oom",
    "__rg_oom",
    "rust_panic",
    "__rust_start_panic",
    "panic_abort::__rust_start_panic",
];

/// Classifies a demangled symbol name if and only if it is a guaranteed-diverging (`-> !`) Rust
/// panic or abort entry point. Non-diverging helpers (`set_hook`, `take_hook`, `panic_count`,
/// `catch_unwind`, `Location::caller`) are intentionally excluded.
pub(super) fn classify_panic_entry(name: &str) -> Option<RewriteKind> {
    if TRAP_ONLY_EXACT.contains(&name) {
        return Some(RewriteKind::TrapOnly);
    }
    if NOTIFY_EXACT.contains(&name) || name.starts_with("core::panicking::panic_const::") {
        return Some(RewriteKind::NotifyAndTrap);
    }
    for &base in NOTIFY_GENERIC {
        if name == base || name.strip_prefix(base).is_some_and(|r| r.starts_with("::<")) {
            return Some(RewriteKind::NotifyAndTrap);
        }
    }
    if let Some(rest) = name.strip_prefix("core::slice::index::slice_")
        && (rest.ends_with("_fail")
            || rest.ends_with("_fail_rt")
            || rest.ends_with("_fail_do_panic"))
    {
        return Some(RewriteKind::NotifyAndTrap);
    }
    None
}

/// Returns `true` for `<T as core::fmt::Debug>::fmt` (or `std::fmt::Debug`).
pub(super) fn is_debug_fmt_impl(name: &str) -> bool {
    name.ends_with(" as core::fmt::Debug>::fmt") || name.ends_with(" as std::fmt::Debug>::fmt")
}

/// Demangles legacy (`_ZN`), Rust v0 (`_R`), or already-demangled Rust symbols enough to match
/// panic-entry paths and `Debug::fmt` trait impls.
pub(super) fn demangle_symbol(raw: &str) -> String {
    let out = demangle_legacy(raw)
        .or_else(|| demangle_v0(raw))
        .unwrap_or_else(|| strip_trailing_hash(raw).to_string());
    strip_v0_crate_disambiguators(&out)
}

fn strip_trailing_hash(s: &str) -> &str {
    if let Some((head, tail)) = s.rsplit_once("::")
        && is_legacy_hash(tail)
    {
        return head;
    }
    s
}

fn is_legacy_hash(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 17
        && b[0] == b'h'
        && b[1..].iter().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

fn demangle_legacy(sym: &str) -> Option<String> {
    let rest = sym.strip_prefix("_ZN").or_else(|| sym.strip_prefix("ZN"))?.strip_suffix('E')?;
    let bytes = rest.as_bytes();
    let mut pos = 0;
    let mut parts = Vec::new();
    while pos < bytes.len() {
        let start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() {
            pos += 1;
        }
        if pos == start {
            return None;
        }
        let len: usize = rest[start..pos].parse().ok()?;
        let end = pos.checked_add(len)?;
        if end > bytes.len() {
            return None;
        }
        parts.push(&rest[pos..end]);
        pos = end;
    }
    if parts.is_empty() {
        return None;
    }
    if parts.last().is_some_and(|p| is_legacy_hash(p)) {
        parts.pop();
    }
    let mut out = String::with_capacity(sym.len());
    for (i, part) in parts.iter().enumerate() {
        if i > 0 {
            out.push_str("::");
        }
        let s = part.strip_prefix("_$").map_or(*part, |_| &part[1..]);
        decode_legacy_part(s, &mut out);
    }
    Some(out)
}

fn decode_legacy_part(s: &str, out: &mut String) {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'.' && bytes.get(i + 1) == Some(&b'.') {
            out.push_str("::");
            i += 2;
            continue;
        }
        if bytes[i] == b'$'
            && let Some(rel_end) = s[i + 1..].find('$')
        {
            let code = &s[i + 1..i + 1 + rel_end];
            let repl = match code {
                "SP" => Some('@'),
                "BP" => Some('*'),
                "RF" => Some('&'),
                "LT" => Some('<'),
                "GT" => Some('>'),
                "LP" => Some('('),
                "RP" => Some(')'),
                "C" => Some(','),
                _ => code
                    .strip_prefix('u')
                    .filter(|h| (2..=6).contains(&h.len()))
                    .and_then(|h| u32::from_str_radix(h, 16).ok())
                    .and_then(char::from_u32),
            };
            if let Some(ch) = repl {
                out.push(ch);
                i += rel_end + 2;
                continue;
            }
        }
        if let Some(ch) = s[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
}

fn read_v0_base62(b: &[u8], mut pos: usize) -> Option<(usize, usize)> {
    if *b.get(pos)? == b'_' {
        return Some((0, pos + 1));
    }
    let mut val = 0usize;
    while pos < b.len() && b[pos] != b'_' {
        let d = match b[pos] {
            b'0'..=b'9' => (b[pos] - b'0') as usize,
            b'a'..=b'z' => (b[pos] - b'a' + 10) as usize,
            b'A'..=b'Z' => (b[pos] - b'A' + 36) as usize,
            _ => return None,
        };
        val = val.checked_mul(62)?.checked_add(d)?;
        pos += 1;
    }
    (*b.get(pos)? == b'_').then_some((val.checked_add(1)?, pos + 1))
}

fn read_v0_ident(s: &str, mut pos: usize) -> Option<(&str, usize)> {
    let b = s.as_bytes();
    if b.get(pos) == Some(&b's') {
        pos = read_v0_base62(b, pos + 1)?.1;
    }
    if b.get(pos) == Some(&b'u') {
        pos += 1;
    }
    let start = pos;
    while b.get(pos).is_some_and(u8::is_ascii_digit) {
        pos += 1;
    }
    if pos == start {
        return None;
    }
    let len: usize = s[start..pos].parse().ok()?;
    if b.get(pos) == Some(&b'_') {
        pos += 1;
    }
    let end = pos.checked_add(len)?;
    Some((s.get(pos..end)?, end))
}

fn parse_v0_path(body: &str, pos: usize, depth: u8) -> Option<(String, usize)> {
    if depth > 32 {
        return None;
    }
    let b = body.as_bytes();
    let tag = *b.get(pos)?;
    let p = pos + 1;
    match tag {
        b'C' => {
            let (ident, next) = read_v0_ident(body, p)?;
            Some((ident.to_string(), next))
        }
        b'N' => {
            let ns = *b.get(p)?;
            let (parent, next) = parse_v0_path(body, p + 1, depth + 1)?;
            let (ident, end) = read_v0_ident(body, next)?;
            let leaf = match ns {
                b'C' => "{closure}".to_string(),
                b'S' => format!("{{shim:{ident}}}"),
                _ => ident.to_string(),
            };
            let full = if leaf.is_empty() { parent } else { format!("{parent}::{leaf}") };
            Some((full, end))
        }
        b'I' | b'M' => parse_v0_path(body, p, depth + 1),
        b'B' => {
            let (target, next) = read_v0_base62(b, p)?;
            if target >= pos {
                return None;
            }
            let (resolved, _) = parse_v0_path(body, target, depth + 1)?;
            Some((resolved, next))
        }
        _ => None,
    }
}

fn demangle_v0(raw: &str) -> Option<String> {
    let body = raw.strip_prefix("_R")?;
    if body.is_empty() || body.as_bytes()[0].is_ascii_digit() {
        return None;
    }
    if let Some((path, _)) = parse_v0_path(body, 0, 0)
        && !path.is_empty()
    {
        return Some(path);
    }
    // Trait-impl detection for Rust v0 `<T as core::fmt::Debug>::fmt` (`_RNvX...3fmt`).
    if body.starts_with("NvX") && body.ends_with("3fmt") && body.contains("4core3fmt5Debug") {
        return Some("<_ as core::fmt::Debug>::fmt".to_string());
    }
    None
}

fn strip_v0_crate_disambiguators(s: &str) -> String {
    if !s.contains('[') {
        return s.to_string();
    }
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'['
            && i > 0
            && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_')
            && let Some(rel_close) = s[i + 1..].find(']')
            && (1..=16).contains(&rel_close)
            && s[i + 1..i + 1 + rel_close]
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
            && s[i + 2 + rel_close..].starts_with("::")
        {
            i += rel_close + 2;
            continue;
        }
        if let Some(ch) = s[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}
