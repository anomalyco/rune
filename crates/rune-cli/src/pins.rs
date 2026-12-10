//! Verification of Rune git URLs, revisions, `[patch.crates-io]` entries, and `Cargo.lock`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value as JsonValue;
use toml_edit::{DocumentMut, Item, TableLike};

use crate::args::CheckArgs;
use crate::config::{find_manifest, find_workspace_root, parse_toml};
use crate::git_rev;
use crate::{CliError, DEFAULT_REPO_URL, default_patches};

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
        patches.sort_unstable();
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
        let value: JsonValue = serde_json::from_str(text).map_err(|err| pin_err(&err))?;
        let object = value
            .as_object()
            .ok_or_else(|| pin_field_err("must be a JSON object"))?;
        let repo = object
            .get("repo")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| pin_field_err("is missing \"repo\""))?;
        if !git_rev::is_upstream_rune_url(repo) {
            return Err(format!(
                "{RUNE_PIN_FILE} \"repo\" is {repo}; expected {DEFAULT_REPO_URL}"
            ));
        }
        let rev = object
            .get("rev")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| pin_field_err("is missing \"rev\""))?;
        if !is_full_git_sha(rev) {
            return Err(format!(
                "{RUNE_PIN_FILE} \"rev\" is not a full 40-character commit: {rev}"
            ));
        }
        let patches = object
            .get("required_patches")
            .and_then(JsonValue::as_array)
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
        .map_err(|err| CliError::new(format!("{}: {err}", path.display())))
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
    let doc = rune_manifest_text
        .parse::<DocumentMut>()
        .map_err(|err| toml_err("Rune manifest", &err))?;
    let mut out = Vec::new();
    if let Some(table) = doc
        .get("patch")
        .and_then(Item::as_table_like)
        .and_then(|p| p.get("crates-io"))
        .and_then(Item::as_table_like)
    {
        out.reserve(table.len());
        for (key, _) in table.iter() {
            out.push(key.to_string());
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

    let wanted: BTreeSet<String> = required_patches.iter().cloned().collect();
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
                || (e.where_key == "patch.crates-io" && wanted.contains(&e.crate_name))
        })
        .collect();

    let path_rune_lines: Vec<&DepEntry> = entries
        .iter()
        .filter(|e| e.is_path && is_rune_crate(&e.crate_name))
        .collect();

    if git_rune_lines.is_empty() {
        if !path_rune_lines.is_empty() {
            let patched: BTreeSet<String> = entries
                .iter()
                .filter(|e| e.where_key == "patch.crates-io")
                .map(|e| e.crate_name.clone())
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

    let mut patched: BTreeSet<String> = git_rune_lines
        .iter()
        .filter(|l| l.where_key == "patch.crates-io")
        .map(|l| l.crate_name.clone())
        .collect();

    let all_rune_urls: BTreeSet<String> = git_rune_lines
        .iter()
        .filter_map(|l| l.git_url.clone())
        .collect();

    if let Some(patch_table) = doc
        .get("patch")
        .and_then(Item::as_table_like)
        .and_then(|p| p.get("crates-io"))
        .and_then(Item::as_table_like)
    {
        for (key, item) in patch_table.iter() {
            if let Some(tbl) = item.as_table_like()
                && let Some(git) = tbl.get("git").and_then(Item::as_str)
                && all_rune_urls.contains(norm_url(git))
            {
                patched.insert(key.to_string());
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

/// Returns true for a package that came from crates.io instead of a patch source.
fn is_crates_io_source(source: &str) -> bool {
    source.starts_with("registry+https://github.com/rust-lang/crates.io-index")
        || source.starts_with("sparse+https://index.crates.io")
}

/// The crates.io versions of a required-patch crate that its patch should have replaced.
///
/// A patch replaces only semver-compatible versions, so a crates.io copy at another major
/// version (`0.29` beside a patched `0.30`) is legitimate. A crates.io copy is a leak when
/// nothing of that name resolved from the patch at all, or when it is compatible with a
/// patched version.
fn registry_leaks<'a>(registry: &'a [String], patched: Option<&[String]>) -> Vec<&'a str> {
    registry
        .iter()
        .filter(|version| match patched {
            None => true,
            Some(patched) => patched
                .iter()
                .any(|patched| semver_compatible(version, patched)),
        })
        .map(String::as_str)
        .collect()
}

/// Cargo's caret rule: versions are compatible when they share the leftmost nonzero component.
fn semver_compatible(a: &str, b: &str) -> bool {
    match (semver_compat_key(a), semver_compat_key(b)) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

fn semver_compat_key(version: &str) -> Option<(u64, u64, u64)> {
    let core = version.split_once(['-', '+']).map_or(version, |(c, _)| c);
    let mut parts = core.split('.').map(|part| part.parse::<u64>().ok());
    let major = parts.next().flatten()?;
    let minor = parts.next().flatten().unwrap_or(0);
    let patch = parts.next().flatten().unwrap_or(0);
    Some(if major > 0 {
        (major, 0, 0)
    } else if minor > 0 {
        (0, minor, 0)
    } else {
        (0, 0, patch)
    })
}

fn check_lock(
    lock_text: &str,
    urls: &BTreeSet<String>,
    revs: &BTreeSet<String>,
    required_patches: &BTreeSet<String>,
    wasm_bindgen_cli: Option<&str>,
) -> Result<Vec<String>, String> {
    let doc = lock_text
        .parse::<DocumentMut>()
        .map_err(|err| toml_err("Cargo.lock", &err))?;
    let mut problems = Vec::new();
    let mut commits: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut wasm_versions: BTreeSet<String> = BTreeSet::new();
    // Locked versions of each required-patch crate, split by where they resolved from.
    let mut registry_versions: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut patched_versions: BTreeMap<String, Vec<String>> = BTreeMap::new();

    if let Some(packages) = doc.get("package").and_then(Item::as_array_of_tables) {
        for pkg in packages.iter() {
            let name = pkg.get("name").and_then(Item::as_str).unwrap_or("");
            if name == "wasm-bindgen"
                && let Some(ver) = pkg.get("version").and_then(Item::as_str)
            {
                wasm_versions.insert(ver.to_string());
            }
            let source = pkg.get("source").and_then(Item::as_str).unwrap_or("");
            if !name.is_empty() && required_patches.contains(name) {
                let version = pkg.get("version").and_then(Item::as_str).unwrap_or("");
                let versions = if is_crates_io_source(source) {
                    &mut registry_versions
                } else {
                    &mut patched_versions
                };
                versions
                    .entry(name.to_string())
                    .or_default()
                    .push(version.to_string());
            }
            if let Some(rest) = source.strip_prefix("git+")
                && let Some((url_part, commit)) = rest.split_once('#')
            {
                let base_url = url_part.split_once('?').map_or(url_part, |(b, _)| b);
                if urls.contains(norm_url(base_url)) {
                    commits
                        .entry(commit.to_string())
                        .or_default()
                        .push(name.to_string());
                }
            }
        }
    }

    for (name, versions) in &registry_versions {
        let leaked = registry_leaks(versions, patched_versions.get(name).map(Vec::as_slice));
        if !leaked.is_empty() {
            problems.push(format!(
                "Cargo.lock: {name} {} resolves from crates.io, not its [patch.crates-io] entry; \
                 check that entry's git URL and rev, then run `rune pins sync`",
                Csv(leaked.as_slice())
            ));
        }
    }

    if commits.is_empty() {
        problems.push(
            "Cargo.lock: no package from the Rune git URL; run `cargo update -p rune`".to_string(),
        );
    } else if commits.len() > 1 {
        problems.push(
            "Cargo.lock: Rune's crates resolve to more than one commit (two copies of Rune):"
                .to_string(),
        );
        for (commit, names) in &mut commits {
            names.sort_unstable();
            problems.push(format!("  {commit}: {}", Csv(names.as_slice())));
        }
    }

    if !revs.is_empty() {
        for commit in commits.keys() {
            if !revs.iter().any(|rev| rev_matches(rev, commit)) {
                problems.push(format!(
                    "Cargo.lock: Rune is locked at {commit}, not the manifest's rev; run `cargo update -p rune`"
                ));
            }
        }
    }

    if let Some(expected_cli) = wasm_bindgen_cli {
        if wasm_versions.is_empty() {
            problems.push(
                "Cargo.lock: no wasm-bindgen package to compare with --wasm-bindgen-cli".to_string(),
            );
        } else if wasm_versions.len() != 1 || !wasm_versions.contains(expected_cli) {
            problems.push(format!(
                "wasm-bindgen: Cargo.lock has {}, the CLI pin is {expected_cli}; make them match",
                CsvSet(&wasm_versions)
            ));
        }
    }

    Ok(problems)
}

struct Csv<'a, T>(&'a [T]);

impl<T: fmt::Display> fmt::Display for Csv<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, item) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            fmt::Display::fmt(item, f)?;
        }
        Ok(())
    }
}

struct CsvSet<'a>(&'a BTreeSet<String>);

impl fmt::Display for CsvSet<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, item) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            f.write_str(item)?;
        }
        Ok(())
    }
}

pub(crate) fn collect_dep_entries(doc: &DocumentMut) -> Vec<DepEntry> {
    let mut entries = Vec::new();
    for table_name in DEP_TABLES {
        if let Some(tbl) = doc.get(table_name).and_then(Item::as_table_like) {
            push_table_entries(&mut entries, table_name, tbl);
        }
    }
    if let Some(ws_deps) = doc
        .get("workspace")
        .and_then(Item::as_table_like)
        .and_then(|w| w.get("dependencies"))
        .and_then(Item::as_table_like)
    {
        push_table_entries(&mut entries, "workspace.dependencies", ws_deps);
    }
    if let Some(targets) = doc.get("target").and_then(Item::as_table_like) {
        for (cfg, item) in targets.iter() {
            if let Some(target_tbl) = item.as_table_like() {
                for dep_table in DEP_TABLES {
                    if let Some(tbl) = target_tbl.get(dep_table).and_then(Item::as_table_like) {
                        push_table_entries(&mut entries, &["target.", cfg, ".", *dep_table].concat(), tbl);
                    }
                }
            }
        }
    }
    if let Some(patches) = doc.get("patch").and_then(Item::as_table_like) {
        for (source, item) in patches.iter() {
            if let Some(tbl) = item.as_table_like() {
                push_table_entries(&mut entries, &["patch.", source].concat(), tbl);
            }
        }
    }
    entries
}

fn push_table_entries(entries: &mut Vec<DepEntry>, where_key: &str, tbl: &dyn TableLike) {
    for (key, item) in tbl.iter() {
        let Some(spec) = item.as_table_like() else {
            continue;
        };
        let crate_name = spec
            .get("package")
            .and_then(Item::as_str)
            .unwrap_or(key)
            .to_string();
        let git_url = spec
            .get("git")
            .and_then(Item::as_str)
            .map(|url| norm_url(url).to_string());
        let rev = spec.get("rev").and_then(Item::as_str).map(ToString::to_string);
        let is_path = spec.get("path").and_then(Item::as_str).is_some();
        if git_url.is_some() || is_path {
            entries.push(DepEntry {
                where_key: where_key.to_string(),
                crate_name,
                git_url,
                rev,
                is_path,
            });
        }
    }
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
    let cwd = std::env::current_dir()
        .map_err(|err| CliError::new(format!("cannot read current directory: {err}")))?;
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
        return Err(CliError::new(format!(
            "found {} Rune pin issue(s)",
            problems.len()
        )));
    }
    println!("rune check: Rune pins agree");

    if opts.pins_only {
        return Ok(());
    }

    let mut cmd = Command::new(crate::cargo_program());
    cmd.arg("check")
        .arg("--manifest-path")
        .arg(&manifest_path)
        .args(&opts.cargo_args);
    let status = cmd
        .status()
        .map_err(|err| CliError::new(format!("failed to invoke cargo check: {err}")))?;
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
    if ws_doc.get("dependencies").is_none()
        && let Some(deps) = crate_doc.get("dependencies")
    {
        ws_doc.insert("dependencies", deps.clone());
    }
    Ok(ws_doc.to_string())
}
