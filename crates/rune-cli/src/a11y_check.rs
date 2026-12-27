//! Static, zero-build accessibility check over Rust source files (`rune check --a11y`).
//!
//! Scans `El` and `rune-kit` builder chains using a lightweight line-preserving lexer and reports
//! definite violations under [`rune_core::A11yAuditRule`] slugs (`unnamed-control`,
//! `focus-role-mismatch`, `unnamed-image`, and literal `label-in-name-mismatch`). Ambiguous
//! chains (such as `let mut` bindings, helper wrappers, or non-literal `.child(...)` expressions)
//! are left silent; `Runtime::a11y_audit` remains the authoritative check.

#![forbid(unsafe_code)]

mod lex;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use rune_core::A11yAuditRule;

use crate::CliError;
use crate::args::{CheckArgs, error_fmt};
use crate::config::{find_manifest, find_workspace_root};

use self::lex::{Tok, TokKind, lex, match_delims};

const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// One static accessibility finding reported by [`check_source`] / `rune check --a11y`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct A11yFinding {
    /// Repo- or root-relative forward-slash file path.
    pub file: String,
    /// 1-based line number (the `.key(...)` call site when present, otherwise the chain root).
    pub line: u32,
    /// 1-based inclusive start line of the builder chain.
    pub start_line: u32,
    /// 1-based inclusive end line of the builder chain.
    pub end_line: u32,
    /// Shared [`A11yAuditRule`] matching `Runtime::a11y_audit`.
    pub rule: A11yAuditRule,
    /// Concise human-readable reason.
    pub detail: String,
}

/// Runs `rune check --a11y [--base REV]` without invoking `cargo check`.
pub fn run(opts: &CheckArgs) -> Result<(), CliError> {
    let cwd = std::env::current_dir()
        .map_err(|err| error_fmt(format_args!("cannot read current directory: {err}")))?;
    let manifest_path = find_manifest(opts.manifest_path.as_deref(), &cwd)?;
    let crate_dir = manifest_path
        .parent()
        .ok_or_else(|| CliError::new("manifest path has no parent directory"))?;
    let ws_root = find_workspace_root(crate_dir)?;
    let scan_root = if opts.manifest_path.is_some() {
        crate_dir
    } else {
        ws_root.as_path()
    };

    let mut findings = Vec::new();
    let scanned = if let Some(base) = opts.base.as_deref() {
        validate_base_rev(base)?;
        scan_changed_since(scan_root, base, &mut findings)?
    } else {
        let mut files = Vec::new();
        collect_rs_files(scan_root, &mut files);
        files.sort();
        let mut count = 0usize;
        for path in files {
            let rel = rel_posix(&path, scan_root);
            if let Some(src) = read_bounded_utf8(&path) {
                count += 1;
                findings.extend(check_source(&rel, &src));
            }
        }
        count
    };

    findings.sort_by(|a, b| {
        a.file
            .cmp(&b.file)
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.rule.as_str().cmp(b.rule.as_str()))
    });

    if findings.is_empty() {
        println!("rune check --a11y: no issues found ({scanned} file(s) checked)");
        return Ok(());
    }

    for f in &findings {
        eprintln!("{}:{}: {}: {}", f.file, f.line, f.rule.as_str(), f.detail);
    }
    Err(error_fmt(format_args!(
        "found {} accessibility issue(s)",
        findings.len()
    )))
}

fn validate_base_rev(rev: &str) -> Result<(), CliError> {
    if rev.is_empty()
        || rev.starts_with('-')
        || rev.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(CliError::usage(format!("invalid `--base` revision: {rev:?}")));
    }
    Ok(())
}

fn scan_changed_since(
    scan_root: &Path,
    base: &str,
    out: &mut Vec<A11yFinding>,
) -> Result<usize, CliError> {
    let top_out = Command::new("git")
        .current_dir(scan_root)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .map_err(|err| error_fmt(format_args!("failed to run git: {err}")))?;
    if !top_out.status.success() {
        return Err(CliError::new("`rune check --a11y --base` requires a git repository"));
    }
    let repo_root = PathBuf::from(String::from_utf8_lossy(&top_out.stdout).trim());

    let diff_out = Command::new("git")
        .current_dir(&repo_root)
        .args(["diff", "--unified=0", "--no-color", "--diff-filter=AM", base, "--", "*.rs"])
        .output()
        .map_err(|err| error_fmt(format_args!("failed to run git diff: {err}")))?;
    if !diff_out.status.success() {
        let stderr = String::from_utf8_lossy(&diff_out.stderr);
        return Err(error_fmt(format_args!(
            "`git diff {base}` failed: {}",
            stderr.trim()
        )));
    }
    let ranges = parse_unified_diff_ranges(&String::from_utf8_lossy(&diff_out.stdout));

    let untracked_out = Command::new("git")
        .current_dir(&repo_root)
        .args(["ls-files", "--others", "--exclude-standard", "--", "*.rs"])
        .output()
        .map_err(|err| error_fmt(format_args!("failed to run git ls-files: {err}")))?;
    let mut untracked = BTreeSet::new();
    if untracked_out.status.success() {
        for line in String::from_utf8_lossy(&untracked_out.stdout).lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                untracked.insert(trimmed.replace('\\', "/"));
            }
        }
    }

    let canon_scan = fs::canonicalize(scan_root).unwrap_or_else(|_| scan_root.to_path_buf());
    let mut candidates: BTreeSet<String> = ranges.keys().cloned().collect();
    candidates.extend(untracked.iter().cloned());

    let mut scanned = 0usize;
    for rel_repo in candidates {
        if is_skipped_rel_path(&rel_repo) {
            continue;
        }
        let abs = repo_root.join(&rel_repo);
        let canon_abs = fs::canonicalize(&abs).unwrap_or_else(|_| abs.clone());
        if !canon_abs.starts_with(&canon_scan) {
            continue;
        }
        let Some(src) = read_bounded_utf8(&abs) else {
            continue;
        };
        scanned += 1;
        let display = rel_posix(&canon_abs, &canon_scan);
        let all_added = untracked.contains(&rel_repo);
        let file_ranges = ranges.get(&rel_repo).map_or(&[][..], Vec::as_slice);
        for f in check_source(&display, &src) {
            if all_added || overlaps_any(f.start_line, f.end_line, file_ranges) {
                out.push(f);
            }
        }
    }
    Ok(scanned)
}

/// Parses `git diff --unified=0` output into added/modified 1-based inclusive line ranges per
/// forward-slash repository-relative file path.
pub fn parse_unified_diff_ranges(diff: &str) -> BTreeMap<String, Vec<(u32, u32)>> {
    let mut map: BTreeMap<String, Vec<(u32, u32)>> = BTreeMap::new();
    let mut current: Option<String> = None;
    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("+++ ") {
            if rest == "/dev/null" {
                current = None;
            } else {
                let path = rest.strip_prefix("b/").unwrap_or(rest).trim_matches('"');
                current = Some(path.replace('\\', "/"));
            }
        } else if let Some(rest) = line.strip_prefix("@@ ")
            && let Some(file) = current.as_ref()
            && let Some(range) = parse_hunk_new_range(rest)
        {
            map.entry(file.clone()).or_default().push(range);
        }
    }
    map
}

fn parse_hunk_new_range(after_at: &str) -> Option<(u32, u32)> {
    let plus_part = after_at.split_whitespace().find(|s| s.starts_with('+'))?;
    let spec = plus_part.strip_prefix('+')?;
    let (start_s, count_s) = match spec.split_once(',') {
        Some((a, b)) => (a, Some(b)),
        None => (spec, None),
    };
    let start: u32 = start_s.parse().ok()?;
    let count: u32 = match count_s {
        Some(c) => c.parse().ok()?,
        None => 1,
    };
    if count == 0 || start == 0 {
        return None;
    }
    Some((start, start.saturating_add(count - 1)))
}

fn overlaps_any(start: u32, end: u32, ranges: &[(u32, u32)]) -> bool {
    ranges.iter().any(|&(rs, re)| start <= re && end >= rs)
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let path = entry.path();
        if ft.is_dir() {
            if matches!(name_str, "target" | ".git" | "node_modules" | "tests") {
                continue;
            }
            collect_rs_files(&path, out);
        } else if ft.is_file() && name_str.ends_with(".rs") && !is_test_file_name(name_str) {
            out.push(path);
        }
    }
}

fn is_test_file_name(name: &str) -> bool {
    matches!(name, "test.rs" | "tests.rs")
        || name.ends_with("_test.rs")
        || name.ends_with("_tests.rs")
}

fn is_skipped_rel_path(rel: &str) -> bool {
    let mut parts = rel.split('/');
    let Some(file) = parts.next_back() else {
        return true;
    };
    if !file.ends_with(".rs") || is_test_file_name(file) {
        return true;
    }
    parts.any(|p| matches!(p, "target" | ".git" | "node_modules" | "tests"))
}

fn rel_posix(path: &Path, root: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.to_string_lossy().replace('\\', "/")
}

fn read_bounded_utf8(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        return None;
    }
    fs::read_to_string(path).ok()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RootKind {
    El,
    Image,
    TextInput,
    Kit { role: &'static str, help_names: bool, placeholder_names: bool },
}

fn classify_root(toks: &[Tok], i: usize) -> Option<(RootKind, usize)> {
    // Reject method calls (`.el()`).
    if i > 0 && matches!(toks[i - 1].kind, TokKind::Dot) {
        return None;
    }
    let TokKind::Ident(name) = &toks[i].kind else {
        return None;
    };
    // Kit constructor: `Type::ctor(...)`
    if matches!(toks.get(i + 1).map(|t| &t.kind), Some(TokKind::ColonColon))
        && let Some(TokKind::Ident(ctor)) = toks.get(i + 2).map(|t| &t.kind)
        && matches!(toks.get(i + 3).map(|t| &t.kind), Some(TokKind::LParen))
    {
        let kit = match (name.as_str(), ctor.as_str()) {
            ("IconButton", "new" | "from_el" | "from_el_with") => {
                Some(RootKind::Kit { role: "button", help_names: true, placeholder_names: false })
            }
            ("Checkbox", "new") => {
                Some(RootKind::Kit { role: "checkbox", help_names: false, placeholder_names: false })
            }
            ("Switch", "new") => {
                Some(RootKind::Kit { role: "switch", help_names: false, placeholder_names: false })
            }
            ("Slider", "new") => {
                Some(RootKind::Kit { role: "slider", help_names: false, placeholder_names: false })
            }
            ("TextInput" | "TextArea", "new") => {
                Some(RootKind::Kit { role: "textbox", help_names: false, placeholder_names: true })
            }
            ("Select", "new") => {
                Some(RootKind::Kit { role: "combobox", help_names: true, placeholder_names: true })
            }
            ("Combobox", "new") => {
                Some(RootKind::Kit { role: "combobox", help_names: false, placeholder_names: true })
            }
            _ => None,
        };
        return kit.map(|k| (k, i + 3));
    }
    // Free-function `El` constructor: `el(...)`, `row(...)`, etc. (allow `rune::el(...)`, reject `Foo::el(...)`).
    if i >= 2
        && matches!(toks[i - 1].kind, TokKind::ColonColon)
        && !matches!(&toks[i - 2].kind, TokKind::Ident(p) if matches!(p.as_str(), "rune" | "rune_el" | "crate"))
    {
        return None;
    }
    if !matches!(toks.get(i + 1).map(|t| &t.kind), Some(TokKind::LParen)) {
        return None;
    }
    let kind = match name.as_str() {
        "el" | "row" | "col" | "stack" | "grid" => RootKind::El,
        "image" => RootKind::Image,
        "text_input" => RootKind::TextInput,
        _ => return None,
    };
    Some((kind, i + 1))
}

fn is_let_mut_rhs(toks: &[Tok], start: usize) -> bool {
    let mut k = start;
    while k >= 2
        && matches!(toks[k - 1].kind, TokKind::ColonColon)
        && matches!(toks[k - 2].kind, TokKind::Ident(_))
    {
        k -= 2;
    }
    if k < 3 || !matches!(toks[k - 1].kind, TokKind::Eq) {
        return false;
    }
    // Walk back a few tokens on the same binding looking for `let mut`.
    let lo = k.saturating_sub(8);
    for j in (lo..k - 1).rev() {
        if matches!(&toks[j].kind, TokKind::Ident(s) if s == "let") {
            return matches!(toks.get(j + 1).map(|t| &t.kind), Some(TokKind::Ident(s)) if s == "mut");
        }
    }
    false
}

fn single_str_arg(args: &[Tok]) -> Option<&str> {
    match args {
        [Tok { kind: TokKind::Str(s), .. }] => Some(s.as_str()),
        _ => None,
    }
}

fn single_bool_arg(args: &[Tok]) -> Option<bool> {
    match args {
        [Tok { kind: TokKind::Ident(s), .. }] if s == "true" => Some(true),
        [Tok { kind: TokKind::Ident(s), .. }] if s == "false" => Some(false),
        _ => None,
    }
}

fn is_control_role(role: &str) -> bool {
    matches!(
        role,
        "button" | "link" | "checkbox" | "switch" | "radio" | "slider" | "textbox"
            | "searchbox" | "combobox" | "tab" | "menuitem" | "option" | "spinbutton"
    )
}

fn is_standalone_interactive_role(role: &str) -> bool {
    matches!(
        role,
        "button" | "link" | "checkbox" | "switch" | "radio" | "slider" | "textbox"
            | "searchbox" | "combobox" | "spinbutton"
    )
}

fn is_non_interactive_role(role: &str) -> bool {
    matches!(
        role,
        "none" | "presentation" | "image" | "img" | "separator" | "label" | "text"
            | "heading" | "paragraph" | "group" | "generic" | "status" | "alert" | "note"
            | "banner" | "main" | "contentinfo" | "complementary" | "navigation" | "region"
            | "article" | "list" | "listitem"
    )
}

fn words(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

enum ChildText {
    Literal(String),
    DynamicText,
    Decorative,
    Ambiguous,
}

fn inspect_child_arg(toks: &[Tok], pairs: &[Option<usize>], open: usize, close: usize) -> ChildText {
    let mut i = open + 1;
    if i >= close {
        return ChildText::Decorative;
    }
    // Skip optional `rune::` prefix.
    if i + 2 < close
        && matches!(&toks[i].kind, TokKind::Ident(p) if matches!(p.as_str(), "rune" | "rune_el" | "crate"))
        && matches!(toks[i + 1].kind, TokKind::ColonColon)
    {
        i += 2;
    }
    let Some(TokKind::Ident(name)) = toks.get(i).map(|t| &t.kind) else {
        return ChildText::Ambiguous;
    };
    if !matches!(toks.get(i + 1).map(|t| &t.kind), Some(TokKind::LParen)) {
        return ChildText::Ambiguous;
    }
    let Some(arg_close) = pairs[i + 1] else {
        return ChildText::Ambiguous;
    };
    match name.as_str() {
        "text" => {
            if let Some(lit) = single_str_arg(&toks[i + 2..arg_close]) {
                if lit.trim().is_empty() {
                    ChildText::Decorative
                } else {
                    ChildText::Literal(lit.to_owned())
                }
            } else {
                ChildText::DynamicText
            }
        }
        "rich" | "positioned_text" => ChildText::DynamicText,
        "icon" | "svg" | "spacer" => {
            // If the icon itself has `.label(...)`, treat as named.
            let has_label = toks[arg_close + 1..close].windows(2).any(|w| {
                matches!(w[0].kind, TokKind::Dot)
                    && matches!(&w[1].kind, TokKind::Ident(m) if matches!(m.as_str(), "label" | "label_static" | "labelled_by"))
            });
            if has_label { ChildText::DynamicText } else { ChildText::Decorative }
        }
        _ => ChildText::Ambiguous,
    }
}

/// Checks a single Rust source string and returns static accessibility findings.
pub fn check_source(file: &str, src: &str) -> Vec<A11yFinding> {
    let (toks, allows) = lex(src);
    let pairs = match_delims(&toks);
    let mut out = Vec::new();

    for i in 0..toks.len() {
        let Some((root, root_open)) = classify_root(&toks, i) else {
            continue;
        };
        let Some(root_close) = pairs[root_open] else {
            continue;
        };
        if is_let_mut_rhs(&toks, i) {
            continue;
        }
        let start_line = toks[i].line;
        let mut end_line = toks[root_close].line;
        let mut key_line: Option<u32> = None;
        let mut cur = root_close + 1;

        let mut hidden = false;
        let mut disabled = false;
        let mut ambiguous = false;
        let mut named = false;
        let mut explicit_label_lit: Option<String> = None;
        let mut visible_lits: Vec<String> = Vec::new();
        let mut has_dynamic_text = false;
        let mut has_ambiguous_child = false;
        let mut pressable = false;
        let mut role_lit: Option<String> = None;
        let mut role_dynamic = false;
        let mut focusable: Option<bool> = None;
        let mut focus_exempt = false;
        let mut kit_built = false;

        while matches!(toks.get(cur).map(|t| &t.kind), Some(TokKind::Dot)) {
            let Some(TokKind::Ident(method)) = toks.get(cur + 1).map(|t| &t.kind) else {
                break;
            };
            let Some(TokKind::LParen) = toks.get(cur + 2).map(|t| &t.kind) else {
                ambiguous = true;
                break;
            };
            let Some(m_close) = pairs[cur + 2] else {
                ambiguous = true;
                break;
            };
            let m_line = toks[cur + 1].line;
            let args = &toks[cur + 3..m_close];
            end_line = toks[m_close].line;
            match method.as_str() {
                "key" | "set_key" => {
                    if key_line.is_none() {
                        key_line = Some(m_line);
                    }
                }
                "build" => kit_built = true,
                "a11y_hidden" | "inert" => hidden = true,
                "hidden" | "set_hidden" => {
                    if single_bool_arg(args) != Some(false) {
                        hidden = true;
                    }
                }
                "disabled" | "aria_disabled" => {
                    if single_bool_arg(args) != Some(false) {
                        disabled = true;
                    }
                }
                "label" | "label_static" | "set_label" | "a11y_label" => {
                    if let Some(s) = single_str_arg(args) {
                        if !s.trim().is_empty() {
                            named = true;
                            explicit_label_lit = Some(s.to_owned());
                        }
                    } else if !args.is_empty() {
                        named = true;
                        explicit_label_lit = None;
                    }
                }
                "labelled_by" => {
                    if !args.is_empty() {
                        named = true;
                    }
                }
                "help" | "set_help" => {
                    let counts = match root {
                        RootKind::Kit { help_names, .. } => help_names,
                        _ => true,
                    };
                    if counts && single_str_arg(args).is_none_or(|s| !s.trim().is_empty()) && !args.is_empty() {
                        named = true;
                    }
                }
                "placeholder" => {
                    let counts = match root {
                        RootKind::TextInput => true,
                        RootKind::Kit { placeholder_names, .. } => placeholder_names,
                        _ => false,
                    };
                    if counts && !args.is_empty() {
                        named = true;
                    }
                }
                "role" | "set_role" => {
                    if let Some(s) = single_str_arg(args) {
                        role_lit = Some(s.to_owned());
                        role_dynamic = false;
                    } else {
                        role_lit = None;
                        role_dynamic = true;
                    }
                }
                "href" => {
                    pressable = true;
                    if role_lit.is_none() && !role_dynamic {
                        role_lit = Some("link".to_owned());
                    }
                }
                "on_press" | "set_on_press" | "chain_on_press" => pressable = true,
                "focusable" => focusable = single_bool_arg(args),
                "active_descendant" | "caret_browsing" | "scroll" | "scroll_x" | "scroll_xy" => {
                    focus_exempt = true;
                }
                "child" => match inspect_child_arg(&toks, &pairs, cur + 2, m_close) {
                    ChildText::Literal(s) => visible_lits.push(s),
                    ChildText::DynamicText => has_dynamic_text = true,
                    ChildText::Decorative => {}
                    ChildText::Ambiguous => has_ambiguous_child = true,
                },
                "children" | "apply" | "map" | "when" | "when_some" | "maybe" | "tap" => {
                    ambiguous = true;
                }
                _ => {}
            }
            cur = m_close + 1;
        }

        if hidden || ambiguous {
            continue;
        }
        let report_line = key_line.unwrap_or(start_line);
        let mut emit = |rule: A11yAuditRule, detail: String| {
            let suppressed = allows.iter().any(|a| {
                a.rule == rule && a.line >= start_line.saturating_sub(1) && a.line <= end_line
            });
            if !suppressed {
                out.push(A11yFinding {
                    file: file.to_owned(),
                    line: report_line,
                    start_line,
                    end_line,
                    rule,
                    detail,
                });
            }
        };

        if let RootKind::Kit { role, .. } = root {
            if kit_built && !named {
                emit(A11yAuditRule::UnnamedControl, format!("{role} has no accessible name"));
            }
            continue;
        }

        let eff_role = role_lit.as_deref().or(match root {
            RootKind::Image if !role_dynamic => Some("image"),
            RootKind::TextInput if !role_dynamic => Some("textbox"),
            RootKind::El if pressable && !role_dynamic => Some("button"),
            _ => None,
        });

        let has_any_name = named || !visible_lits.is_empty() || has_dynamic_text;
        if let Some(role) = eff_role {
            if is_control_role(role) && !has_any_name && !has_ambiguous_child {
                emit(A11yAuditRule::UnnamedControl, format!("{role} has no accessible name"));
            }
            if matches!(role, "image" | "img") && !named {
                emit(A11yAuditRule::UnnamedImage, "image has no accessible name".to_owned());
            }
            if focusable == Some(true)
                && is_non_interactive_role(role)
                && !pressable
                && !focus_exempt
            {
                emit(
                    A11yAuditRule::FocusRoleMismatch,
                    format!("focusable element has non-interactive role {role:?}"),
                );
            }
            if focusable == Some(false)
                && is_standalone_interactive_role(role)
                && !disabled
                && !focus_exempt
            {
                emit(
                    A11yAuditRule::FocusRoleMismatch,
                    format!("interactive {role} is not focusable"),
                );
            }
            if is_control_role(role)
                && let Some(label) = explicit_label_lit.as_deref()
                && !visible_lits.is_empty()
                && !has_dynamic_text
                && !has_ambiguous_child
            {
                let vis = visible_lits.join(" ");
                let avail = words(label);
                let needed = words(&vis);
                if !needed.is_empty() && needed.iter().any(|w| !avail.iter().any(|a| a == w)) {
                    emit(
                        A11yAuditRule::LabelInNameMismatch,
                        format!("label {label:?} does not contain visible text {vis:?}"),
                    );
                }
            }
        }
    }
    out
}
