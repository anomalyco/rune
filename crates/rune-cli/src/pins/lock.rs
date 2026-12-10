//! `Cargo.lock` checks for `rune check`: Rune commit agreement, `[patch.crates-io]` leaks, and
//! `wasm-bindgen` CLI alignment.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use toml_edit::{DocumentMut, Item};

use super::{norm_url, rev_matches, toml_err};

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

pub(super) fn check_lock(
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
