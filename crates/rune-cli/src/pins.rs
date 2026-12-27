//! Verification of Rune git URLs, revisions, `[patch.crates-io]` entries, and `Cargo.lock`.

mod entries;
mod lock;

use std::collections::BTreeSet;
use std::fmt::{self, Write as _};
use std::fs;
use std::path::Path;
use std::process::Command;

use rune_json::Node;
use rune_toml::{DocumentMut, Value};

use crate::args::{CheckArgs, error_fmt};
use crate::config::{find_manifest, find_workspace_root, parse_toml};
use crate::git_rev;
use crate::{CliError, DEFAULT_REPO_URL, default_patches};

pub(crate) use entries::collect_dep_entries;
use lock::check_lock;
pub(crate) use lock::{UnusedPatchLeak, find_unused_patch_leaks};

/// File written beside a downstream workspace's `Cargo.toml` by `rune pins sync`.
pub const RUNE_PIN_FILE: &str = ".rune-pin.json";

/// The dependency tables a manifest (or a `[target.<cfg>]` table) can hold.
pub(crate) const DEP_TABLES: &[&str] = &["dependencies", "dev-dependencies", "build-dependencies"];

/// Offline record of a workspace's Rune commit and the patches that commit requires.
///
/// Written by `rune pins sync` so `rune check --pins-only` can validate a downstream workspace
/// without network access and without relying on the CLI binary's compile-time patch list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunePin {
    pub rev: String,
    pub required_patches: Vec<String>,
}

impl RunePin {
    pub fn new(rev: &str, required_patches: &[String]) -> Self {
        let mut patches = required_patches.to_vec();
        rune_core::sort::small_sort_unstable_by(&mut patches, |a, b| a < b);
        patches.dedup();
        Self {
            rev: rev.to_string(),
            required_patches: patches,
        }
    }

    /// Renders the pin file with a stable field order, sorted patch names, and a trailing newline.
    pub fn render(&self) -> String {
        let cap = 96
            + DEFAULT_REPO_URL.len()
            + self.rev.len()
            + self
                .required_patches
                .iter()
                .map(|name| name.len() + 8)
                .sum::<usize>();
        let mut out = String::with_capacity(cap);
        out.push_str("{\n");
        writeln!(out, "  \"repo\": {},", JsonStr(DEFAULT_REPO_URL)).ok();
        writeln!(out, "  \"rev\": {},", JsonStr(&self.rev)).ok();
        out.push_str("  \"required_patches\": [");
        if self.required_patches.is_empty() {
            out.push_str("]\n}\n");
            return out;
        }
        out.push('\n');
        for (index, name) in self.required_patches.iter().enumerate() {
            write!(out, "    {}", JsonStr(name)).ok();
            if index + 1 < self.required_patches.len() {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str("  ]\n}\n");
        out
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let doc = rune_json::parse(text).map_err(|err| pin_err(&err))?;
        let object = doc.root();
        if !object.is_object() {
            return Err(pin_field_err("must be a JSON object"));
        }
        let repo = object
            .get("repo")
            .and_then(Node::as_str)
            .ok_or_else(|| pin_field_err("is missing \"repo\""))?;
        if !git_rev::is_upstream_rune_url(repo) {
            return Err(invalid(format_args!(
                "{RUNE_PIN_FILE} \"repo\" is {repo}; expected {DEFAULT_REPO_URL}"
            )));
        }
        let rev = object
            .get("rev")
            .and_then(Node::as_str)
            .ok_or_else(|| pin_field_err("is missing \"rev\""))?;
        if !is_full_git_sha(rev) {
            return Err(invalid(format_args!(
                "{RUNE_PIN_FILE} \"rev\" is not a full 40-character commit: {rev}"
            )));
        }
        let patches = object
            .get("required_patches")
            .and_then(Node::iter_array)
            .ok_or_else(|| pin_field_err("is missing \"required_patches\""))?;
        let mut names = Vec::with_capacity(patches.len());
        for patch in patches {
            let name = patch
                .as_str()
                .ok_or_else(|| pin_field_err("\"required_patches\" must be strings"))?;
            names.push(name.to_string());
        }
        Ok(Self::new(rev, &names))
    }
}

/// Reads `.rune-pin.json` when present; absence is not an error.
pub fn read_rune_pin(path: &Path) -> Result<Option<RunePin>, CliError> {
    if !path.is_file() {
        return Ok(None);
    }
    let text = fs::read_to_string(path)
        .map_err(|err| read_failed(path, err))?;
    RunePin::parse(&text)
        .map(Some)
        .map_err(|err| error_fmt(format_args!("{}: {err}", path.display())))
}

/// `invalid .rune-pin.json: <err>`, built off [`RunePin::parse`]'s success path.
#[cold]
#[inline(never)]
fn pin_err(err: &dyn fmt::Display) -> String {
    format!("invalid {RUNE_PIN_FILE}: {err}")
}

/// `.rune-pin.json <detail>`, built off [`RunePin::parse`]'s success path.
#[cold]
#[inline(never)]
fn pin_field_err(detail: &str) -> String {
    format!("{RUNE_PIN_FILE} {detail}")
}

/// `invalid <what> TOML: <err>`, built off the manifest and lockfile parse success paths.
#[cold]
#[inline(never)]
fn toml_err(what: &str, err: &dyn fmt::Display) -> String {
    format!("invalid {what} TOML: {err}")
}

/// Returns `true` for a full 40-character hexadecimal commit.
pub fn is_full_git_sha(sha: &str) -> bool {
    sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Compares the Rune revs declared in `app_manifest_text` (dependencies and patches) with the pin.
pub fn check_pinned_rev(app_manifest_text: &str, pin_rev: &str) -> Result<Vec<String>, String> {
    let doc = app_manifest_text
        .parse::<DocumentMut>()
        .map_err(|err| toml_err("app manifest", &err))?;
    let revs: BTreeSet<String> = collect_dep_entries(&doc)
        .into_iter()
        .filter(|entry| {
            entry
                .git_url
                .as_deref()
                .is_some_and(git_rev::is_upstream_rune_url)
        })
        .filter_map(|entry| entry.rev)
        .collect();
    let mut problems = Vec::new();
    for rev in revs {
        if !rev_matches(&rev, pin_rev) {
            let pin_lower = pin_rev.to_ascii_lowercase();
            problems.push(format!(
                "Rune rev {rev} does not match {RUNE_PIN_FILE}'s {pin_lower}; run `rune pins sync`"
            ));
        }
    }
    Ok(problems)
}

/// Whether manifest `rev` (full or abbreviated to at least 7 digits) names `commit`, ignoring
/// hex case.
fn rev_matches(rev: &str, commit: &str) -> bool {
    rev.eq_ignore_ascii_case(commit)
        || (rev.len() >= 7
            && commit
                .get(..rev.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(rev)))
}

struct JsonStr<'a>(&'a str);

impl fmt::Display for JsonStr<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_char('"')?;
        for c in self.0.chars() {
            match c {
                '"' => f.write_str("\\\"")?,
                '\\' => f.write_str("\\\\")?,
                '\x08' => f.write_str("\\b")?,
                '\x0c' => f.write_str("\\f")?,
                '\n' => f.write_str("\\n")?,
                '\r' => f.write_str("\\r")?,
                '\t' => f.write_str("\\t")?,
                c if (c as u32) < 0x20 => write!(f, "\\u{:04x}", c as u32)?,
                c => f.write_char(c)?,
            }
        }
        f.write_char('"')
    }
}

#[derive(Debug, Clone)]
pub(crate) struct DepEntry {
    pub(crate) where_key: String,
    pub(crate) crate_name: String,
    pub(crate) git_url: Option<String>,
    pub(crate) rev: Option<String>,
    pub(crate) is_path: bool,
}

fn norm_url(url: &str) -> &str {
    let trimmed = url.trim().trim_end_matches('/');
    trimmed.strip_suffix(".git").unwrap_or(trimmed)
}

fn is_rune_crate(name: &str) -> bool {
    name == "rune" || name == "rune-ui" || name.starts_with("rune-") || name.starts_with("rune_")
}

/// Extracts the required `[patch.crates-io]` crate names from a Rune root `Cargo.toml`.
pub fn required_patches_from_manifest(rune_manifest_text: &str) -> Result<Vec<String>, String> {
    let doc = rune_toml::parse(rune_manifest_text)
        .map_err(|err| toml_err("Rune manifest", &err))?;
    let mut out = Vec::new();
    if let Some(table) = doc.get_path(&["patch", "crates-io"]).and_then(Value::as_table) {
        out.reserve(table.len());
        for (key, _) in table {
            out.push(key.clone());
        }
    }
    Ok(out)
}

/// Validates Rune dependencies and `[patch.crates-io]` pins in `app_manifest_text`, plus optional
/// `Cargo.lock` consistency and `wasm-bindgen` CLI alignment.
pub fn check_pins(
    app_manifest_text: &str,
    required_patches: &[String],
    lock_text: Option<&str>,
    wasm_bindgen_cli: Option<&str>,
) -> Result<Vec<String>, String> {
    let doc = app_manifest_text
        .parse::<DocumentMut>()
        .map_err(|err| toml_err("app manifest", &err))?;

    let wanted: BTreeSet<&str> = required_patches.iter().map(String::as_str).collect();
    let entries = collect_dep_entries(&doc);

    let git_urls: BTreeSet<String> = entries
        .iter()
        .filter(|e| is_rune_crate(&e.crate_name))
        .filter_map(|e| e.git_url.clone())
        .collect();

    let git_rune_lines: Vec<&DepEntry> = entries
        .iter()
        .filter(|e| e.git_url.is_some())
        .filter(|e| {
            is_rune_crate(&e.crate_name)
                || e.git_url.as_ref().is_some_and(|u| git_urls.contains(u))
                || (e.where_key == "patch.crates-io" && wanted.contains(e.crate_name.as_str()))
        })
        .collect();

    let path_rune_lines: Vec<&DepEntry> = entries
        .iter()
        .filter(|e| e.is_path && is_rune_crate(&e.crate_name))
        .collect();

    if git_rune_lines.is_empty() {
        if !path_rune_lines.is_empty() {
            let patched: BTreeSet<&str> = entries
                .iter()
                .filter(|e| e.where_key == "patch.crates-io")
                .map(|e| e.crate_name.as_str())
                .collect();
            let mut problems = Vec::new();
            for name in wanted.difference(&patched) {
                problems.push(format!(
                    "patch.crates-io.{name}: missing; Rune patches it at this rev"
                ));
            }
            return Ok(problems);
        }
        return Ok(vec!["no Rune dependency found in the manifest".to_string()]);
    }

    let mut problems = Vec::new();
    for line in &git_rune_lines {
        if line.rev.is_none() {
            problems.push(format!(
                "{}.{}: no `rev`; pin a `dev` rev",
                line.where_key, line.crate_name
            ));
        }
    }

    let pins: BTreeSet<(String, Option<String>)> = git_rune_lines
        .iter()
        .map(|l| (l.git_url.clone().unwrap_or_default(), l.rev.clone()))
        .collect();

    if pins.len() > 1 {
        problems.push(
            "Rune git lines differ; use one `git` URL and one `rev` on all of them:".to_string(),
        );
        for line in &git_rune_lines {
            let url = line.git_url.as_deref().unwrap_or("<none>");
            let rev = line.rev.as_deref().unwrap_or("<none>");
            problems.push(format!(
                "  {}.{}: git = {url} rev = {rev}",
                line.where_key, line.crate_name
            ));
        }
    }

    let mut patched: BTreeSet<&str> = git_rune_lines
        .iter()
        .filter(|l| l.where_key == "patch.crates-io")
        .map(|l| l.crate_name.as_str())
        .collect();

    let all_rune_urls: BTreeSet<String> = git_rune_lines
        .iter()
        .filter_map(|l| l.git_url.clone())
        .collect();

    if let Some(patch_table) = doc.get(&["patch", "crates-io"]).and_then(Value::as_table) {
        for (key, item) in patch_table {
            if let Some(git) = item.get("git").and_then(Value::as_str)
                && all_rune_urls.contains(norm_url(git))
            {
                patched.insert(key.as_str());
            }
        }
    }

    for name in wanted.difference(&patched) {
        problems.push(format!(
            "patch.crates-io.{name}: missing; Rune patches it at this rev"
        ));
    }
    for name in patched.difference(&wanted) {
        problems.push(format!(
            "patch.crates-io.{name}: Rune no longer patches it at this rev; remove it"
        ));
    }

    if let Some(lock_str) = lock_text {
        let revs: BTreeSet<String> = pins.iter().filter_map(|(_, r)| r.clone()).collect();
        problems.extend(check_lock(
            lock_str,
            &all_rune_urls,
            &revs,
            &wanted,
            wasm_bindgen_cli,
        )?);
    }

    Ok(problems)
}

/// Builds the "failed to read" error off the happy path.
#[cold]
#[inline(never)]
fn read_failed(path: &Path, err: std::io::Error) -> CliError {
    CliError::new(format!("failed to read {}: {err}", path.display()))
}

/// Resolves the required patch list from `--rune-manifest` or the CLI's built-in list.
pub fn resolve_required_patches(rune_manifest: Option<&Path>) -> Result<Vec<String>, CliError> {
    match rune_manifest {
        Some(path) => {
            let text = fs::read_to_string(path).map_err(|err| read_failed(path, err))?;
            required_patches_from_manifest(&text).map_err(CliError::new)
        }
        None => Ok(default_patches()),
    }
}

/// Runs `rune check`.
pub fn run_check(opts: &CheckArgs) -> Result<(), CliError> {
    if opts.a11y && !opts.pins_only {
        return crate::a11y_check::run(opts);
    }
    let cwd = std::env::current_dir()
        .map_err(|err| error_fmt(format_args!("cannot read current directory: {err}")))?;
    let manifest_path = find_manifest(opts.manifest_path.as_deref(), &cwd)?;
    let crate_dir = manifest_path
        .parent()
        .ok_or_else(|| CliError::new("manifest path has no parent directory"))?;
    let ws_root = find_workspace_root(crate_dir)?;
    let ws_manifest = ws_root.join("Cargo.toml");

    let ws_text = fs::read_to_string(&ws_manifest).map_err(|err| read_failed(&ws_manifest, err))?;
    let crate_text = if ws_manifest == manifest_path {
        ws_text.clone()
    } else {
        fs::read_to_string(&manifest_path).map_err(|err| read_failed(&manifest_path, err))?
    };

    // A workspace pin file makes CI checks fully offline and independent of this binary's
    // compile-time Rune patch list. An explicit --rune-manifest always wins.
    let pin = if opts.rune_manifest.is_none() {
        read_rune_pin(&ws_root.join(RUNE_PIN_FILE))?
    } else {
        None
    };
    let required = match &pin {
        Some(pin) => pin.required_patches.clone(),
        None => resolve_required_patches(opts.rune_manifest.as_deref())?,
    };
    let lock_path = opts
        .lock_path
        .clone()
        .unwrap_or_else(|| ws_root.join("Cargo.lock"));
    let lock_text = if lock_path.is_file() {
        Some(fs::read_to_string(&lock_path).map_err(|err| read_failed(&lock_path, err))?)
    } else {
        None
    };

    let check_text = combine_workspace_and_crate_if_needed(
        &ws_manifest,
        &ws_text,
        &manifest_path,
        &crate_text,
    )?;
    let mut problems = check_pins(
        &check_text,
        &required,
        lock_text.as_deref(),
        opts.wasm_bindgen_cli.as_deref(),
    )
    .map_err(CliError::new)?;
    if let Some(pin) = &pin {
        problems.extend(check_pinned_rev(&check_text, &pin.rev).map_err(CliError::new)?);
    }

    if !problems.is_empty() {
        for problem in &problems {
            eprintln!("rune check: {problem}");
        }
        return Err(error_fmt(format_args!(
            "found {} Rune pin issue(s)",
            problems.len()
        )));
    }
    println!("rune check: Rune pins agree");

    if opts.pins_only {
        if opts.a11y {
            return crate::a11y_check::run(opts);
        }
        return Ok(());
    }

    let mut cmd = Command::new(crate::cargo_program());
    cmd.arg("check")
        .arg("--manifest-path")
        .arg(&manifest_path)
        .args(&opts.cargo_args);
    let status = cmd
        .status()
        .map_err(|err| error_fmt(format_args!("failed to invoke cargo check: {err}")))?;
    if !status.success() {
        return Err(CliError::with_code("", status.code().unwrap_or(1)));
    }
    Ok(())
}

/// If the app sits inside a workspace whose root holds `[patch.crates-io]` while the member crate
/// declares the `rune` dependency, inspect both together by copying the member's `[dependencies]`
/// into an in-memory copy of the workspace manifest.
pub(crate) fn combine_workspace_and_crate_if_needed(
    ws_manifest: &Path,
    ws_text: &str,
    crate_manifest: &Path,
    crate_text: &str,
) -> Result<String, CliError> {
    if ws_manifest == crate_manifest {
        return Ok(ws_text.to_string());
    }
    let mut ws_doc = parse_toml(ws_text, ws_manifest)?;
    let crate_doc = parse_toml(crate_text, crate_manifest)?;
    if ws_doc.get_key("dependencies").is_none()
        && let Some(deps) = crate_doc.get_key("dependencies")
    {
        ws_doc
            .insert(&["dependencies"], deps.clone())
            .map_err(|err| error_fmt(format_args!("invalid TOML in {}: {err}", ws_manifest.display())))?;
    }
    Ok(ws_doc.to_string())
}

/// Builds an error message off the validation fast path.
#[cold]
#[inline(never)]
fn invalid(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}
