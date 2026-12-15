//! `Cargo.lock` checks for `rune check`: Rune commit agreement, `[patch.crates-io]` leaks, and
//! `wasm-bindgen` CLI alignment.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use toml_edit::{DocumentMut, Item, Value};

use super::{norm_url, rev_matches, toml_err};

/// Returns true for a package that came from crates.io instead of a patch source.
fn is_crates_io_source(source: &str) -> bool {
    matches!(
        source.trim_end_matches('/'),
        "registry+https://github.com/rust-lang/crates.io-index"
            | "sparse+https://index.crates.io"
    )
}

/// Extracts and normalizes the base repository URL from a `git+...` lockfile source.
fn git_source_base_url(source: &str) -> Option<&str> {
    let rest = source.strip_prefix("git+")?;
    let url_part = rest.split_once('#').map_or(rest, |(u, _)| u);
    let base_url = url_part.split_once('?').map_or(url_part, |(b, _)| b);
    Some(norm_url(base_url))
}

/// Returns true when `source` belongs to Rune's configured git URL or a local path patch.
fn is_rune_patch_source(source: &str, urls: &BTreeSet<String>) -> bool {
    source.is_empty() || git_source_base_url(source).is_some_and(|url| urls.contains(url))
}

/// The crates.io versions of a required-patch crate that its patch should have replaced.
///
/// A patch replaces only semver-compatible versions, so a crates.io copy at another major
/// version (`0.29` beside a patched `0.30`) is legitimate. A crates.io copy is a leak when
/// nothing of that name resolved from the patch at all, or when it is compatible with a
/// patched version.
fn registry_leaks<'a>(registry: &[&'a str], patched: Option<&[&str]>) -> Vec<&'a str> {
    registry
        .iter()
        .filter(|version| match patched {
            None => true,
            Some(patched) => patched
                .iter()
                .any(|patched| semver_compatible(version, patched)),
        })
        .copied()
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
    let mut parts = core.split('.');
    let major = parse_semver_part(parts.next()?)?;
    let minor = parse_semver_part(parts.next()?)?;
    let patch = parse_semver_part(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some(if major > 0 {
        (major, 0, 0)
    } else if minor > 0 {
        (0, minor, 0)
    } else {
        (0, 0, patch)
    })
}

fn parse_semver_part(part: &str) -> Option<u64> {
    if part.is_empty()
        || (part.len() > 1 && part.starts_with('0'))
        || !part.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    part.parse::<u64>().ok()
}

pub(super) fn check_lock(
    lock_text: &str,
    urls: &BTreeSet<String>,
    revs: &BTreeSet<String>,
    required_patches: &BTreeSet<&str>,
    wasm_bindgen_cli: Option<&str>,
) -> Result<Vec<String>, String> {
    let doc = lock_text
        .parse::<DocumentMut>()
        .map_err(|err| toml_err("Cargo.lock", &err))?;
    let mut problems = Vec::new();
    let mut commits: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut wasm_versions: BTreeSet<&str> = BTreeSet::new();
    // Locked versions of each required-patch crate, split by where they resolved from.
    let mut registry_versions: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut patched_versions: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut unused_patch_versions: BTreeMap<&str, Vec<&str>> = BTreeMap::new();

    if let Some(packages) = doc.get("package").and_then(Item::as_array_of_tables) {
        for pkg in packages.iter() {
            let name = pkg.get("name").and_then(Item::as_str).unwrap_or("");
            if name == "wasm-bindgen"
                && let Some(ver) = pkg.get("version").and_then(Item::as_str)
            {
                wasm_versions.insert(ver);
            }
            let source = pkg.get("source").and_then(Item::as_str).unwrap_or("");
            if !name.is_empty() && required_patches.contains(name) {
                let version = pkg.get("version").and_then(Item::as_str).unwrap_or("");
                if is_crates_io_source(source) {
                    registry_versions.entry(name).or_default().push(version);
                } else if is_rune_patch_source(source, urls) {
                    patched_versions.entry(name).or_default().push(version);
                }
            }
            if let Some(rest) = source.strip_prefix("git+")
                && let Some((url_part, commit)) = rest.split_once('#')
            {
                let base_url = url_part.split_once('?').map_or(url_part, |(b, _)| b);
                if urls.contains(norm_url(base_url)) {
                    commits.entry(commit).or_default().push(name);
                }
            }
        }
    }

    if let Some(unused) = doc
        .get("patch")
        .and_then(Item::as_table_like)
        .and_then(|patch| patch.get("unused"))
    {
        if let Some(tables) = unused.as_array_of_tables() {
            for entry in tables.iter() {
                record_unused_patch(
                    entry.get("name").and_then(Item::as_str).unwrap_or(""),
                    entry.get("version").and_then(Item::as_str).unwrap_or(""),
                    entry.get("source").and_then(Item::as_str).unwrap_or(""),
                    urls,
                    required_patches,
                    &mut unused_patch_versions,
                );
            }
        } else if let Some(array) = unused.as_array() {
            for value in array.iter() {
                if let Some(entry) = value.as_inline_table() {
                    record_unused_patch(
                        entry.get("name").and_then(Value::as_str).unwrap_or(""),
                        entry.get("version").and_then(Value::as_str).unwrap_or(""),
                        entry.get("source").and_then(Value::as_str).unwrap_or(""),
                        urls,
                        required_patches,
                        &mut unused_patch_versions,
                    );
                }
            }
        }
    }

    for (name, versions) in &registry_versions {
        let patched = patched_versions
            .get(name)
            .map_or(&[][..], Vec::as_slice);
        let unused = unused_patch_versions
            .get(name)
            .map_or(&[][..], Vec::as_slice);
        let mut known = Vec::with_capacity(patched.len() + unused.len());
        known.extend_from_slice(patched);
        known.extend_from_slice(unused);
        let leaked = registry_leaks(versions, (!known.is_empty()).then_some(known.as_slice()));
        if !leaked.is_empty() {
            let unique_unused: BTreeSet<&str> =
                unused.iter().copied().filter(|v| !v.is_empty()).collect();
            let single_unused = if unique_unused.len() == 1 {
                unique_unused.first().copied()
            } else {
                None
            };
            if let Some(ver) = single_unused {
                problems.push(format!(
                    "Cargo.lock: {name} {} resolves from crates.io, not its [patch.crates-io] \
                     entry; run `cargo update -p {name} --precise {ver}` (or `rune pins sync`) \
                     to pin the lockfile to the patched version",
                    Csv(leaked.as_slice())
                ));
            } else {
                problems.push(format!(
                    "Cargo.lock: {name} {} resolves from crates.io, not its [patch.crates-io] \
                     entry; check that entry's git URL and rev, then run `rune pins sync`",
                    Csv(leaked.as_slice())
                ));
            }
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

fn record_unused_patch<'a>(
    name: &'a str,
    version: &'a str,
    source: &str,
    urls: &BTreeSet<String>,
    required_patches: &BTreeSet<&str>,
    unused_patch_versions: &mut BTreeMap<&'a str, Vec<&'a str>>,
) {
    if !name.is_empty() && required_patches.contains(name) && is_rune_patch_source(source, urls) {
        unused_patch_versions.entry(name).or_default().push(version);
    }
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

struct CsvSet<'a, 'b>(&'a BTreeSet<&'b str>);

impl fmt::Display for CsvSet<'_, '_> {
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
