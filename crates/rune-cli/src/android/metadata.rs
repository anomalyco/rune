//! `cargo metadata` inspection for Android packaging (target directory, cdylib stem, and pinned `rune` Kotlin sources).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value as JsonValue;

use crate::CliError;
use crate::args::error_fmt;
use crate::config::strip_windows_verbatim;

/// Relative path inside the `rune` crate pointing at its `dev.rune.*` Kotlin host sources.
pub const RUNE_KOTLIN_REL_PATH: &str = "android/src/main/java/dev/rune";

/// Relative path inside the `rune` crate pointing at its default R8/ProGuard keep rules.
pub const RUNE_PROGUARD_RULES_REL_PATH: &str = "android/proguard-rules.pro";

/// Information extracted from `cargo metadata` for an Android build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CargoAndroidInfo {
    pub target_directory: PathBuf,
    pub lib_stem: String,
    pub rune_kotlin_dir: Option<PathBuf>,
    pub rune_proguard_rules: Option<PathBuf>,
}

/// Runs `cargo metadata` for `manifest_path` and extracts target directory, cdylib name,
/// and (when `resolve_rune_kotlin` is true) the pinned `rune` crate's Kotlin host directory.
pub fn query_cargo_metadata(
    cargo: &OsStr,
    manifest_path: &Path,
    package: &str,
    resolve_rune_kotlin: bool,
) -> Result<CargoAndroidInfo, CliError> {
    let mut cmd = Command::new(cargo);
    cmd.args(["metadata", "--format-version", "1", "--manifest-path"])
        .arg(manifest_path)
        .stdin(Stdio::null());
    if !resolve_rune_kotlin {
        cmd.arg("--no-deps");
    }

    let output = cmd.output().map_err(|err| {
        error_fmt(format_args!(
            "failed to run `cargo metadata` for {}: {err}",
            manifest_path.display()
        ))
    })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr
            .lines()
            .find(|line| line.starts_with("error"))
            .or_else(|| stderr.lines().rfind(|line| !line.trim().is_empty()))
            .unwrap_or("unknown cargo metadata failure")
            .trim();
        return Err(error_fmt(format_args!("cargo metadata failed: {detail}")));
    }

    parse_cargo_metadata(&output.stdout, package, resolve_rune_kotlin)
}

/// Pure JSON parser for `cargo metadata --format-version 1` output.
pub fn parse_cargo_metadata(
    stdout: &[u8],
    package: &str,
    resolve_rune_kotlin: bool,
) -> Result<CargoAndroidInfo, CliError> {
    let value: JsonValue = serde_json::from_slice(stdout)
        .map_err(|err| error_fmt(format_args!("cargo metadata returned invalid JSON: {err}")))?;

    let target_directory = value
        .get("target_directory")
        .and_then(JsonValue::as_str)
        .map(|s| strip_windows_verbatim(PathBuf::from(s)))
        .ok_or_else(|| CliError::new("cargo metadata output is missing `target_directory`"))?;

    let packages = value
        .get("packages")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| CliError::new("cargo metadata output is missing `packages`"))?;

    let app_pkg = packages
        .iter()
        .find(|p| p.get("name").and_then(JsonValue::as_str) == Some(package))
        .ok_or_else(|| {
            error_fmt(format_args!(
                "package `{package}` was not found in `cargo metadata`"
            ))
        })?;

    let lib_stem = find_cdylib_stem(app_pkg, package)?;

    let rune_crate_dir = if resolve_rune_kotlin {
        find_rune_crate_dir(&value, packages, app_pkg)
    } else {
        None
    };
    let rune_kotlin_dir = rune_crate_dir.as_ref().map(|d| d.join(RUNE_KOTLIN_REL_PATH));
    let rune_proguard_rules = rune_crate_dir
        .as_ref()
        .map(|d| d.join(RUNE_PROGUARD_RULES_REL_PATH));

    Ok(CargoAndroidInfo {
        target_directory,
        lib_stem,
        rune_kotlin_dir,
        rune_proguard_rules,
    })
}

fn find_cdylib_stem(app_pkg: &JsonValue, package: &str) -> Result<String, CliError> {
    let targets = app_pkg
        .get("targets")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| {
            error_fmt(format_args!(
                "package `{package}` has no targets in cargo metadata"
            ))
        })?;

    for target in targets {
        let is_cdylib = target
            .get("kind")
            .and_then(JsonValue::as_array)
            .is_some_and(|kinds| kinds.iter().any(|k| k.as_str() == Some("cdylib")));
        if is_cdylib {
            if let Some(name) = target.get("name").and_then(JsonValue::as_str) {
                return Ok(name.replace('-', "_"));
            }
        }
    }

    Err(error_fmt(format_args!(
        "package `{package}` does not define a `cdylib` target; add `[lib] crate-type = [\"cdylib\"]` to Cargo.toml"
    )))
}

fn find_rune_crate_dir(
    root: &JsonValue,
    packages: &[JsonValue],
    app_pkg: &JsonValue,
) -> Option<PathBuf> {
    let mut pkg_by_id: BTreeMap<&str, &JsonValue> = BTreeMap::new();
    for pkg in packages {
        if let Some(id) = pkg.get("id").and_then(JsonValue::as_str) {
            pkg_by_id.insert(id, pkg);
        }
    }

    // Prefer the exact `rune` dependency reachable from `app_pkg` in `resolve.nodes`.
    if let Some(app_id) = app_pkg.get("id").and_then(JsonValue::as_str)
        && let Some(nodes) = root
            .get("resolve")
            .and_then(|r| r.get("nodes"))
            .and_then(JsonValue::as_array)
    {
        let mut deps_by_id: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for node in nodes {
            let Some(id) = node.get("id").and_then(JsonValue::as_str) else {
                continue;
            };
            let mut dep_ids = Vec::new();
            if let Some(deps) = node.get("dependencies").and_then(JsonValue::as_array) {
                for dep in deps {
                    if let Some(dep_id) = dep.as_str() {
                        dep_ids.push(dep_id);
                    }
                }
            }
            deps_by_id.insert(id, dep_ids);
        }

        let mut queue = VecDeque::new();
        let mut visited = BTreeSet::new();
        queue.push_back(app_id);
        visited.insert(app_id);

        while let Some(cur) = queue.pop_front() {
            if let Some(pkg) = pkg_by_id.get(cur)
                && pkg.get("name").and_then(JsonValue::as_str) == Some("rune")
                && let Some(dir) = rune_crate_dir_from_pkg(pkg)
            {
                return Some(dir);
            }
            if let Some(deps) = deps_by_id.get(cur) {
                for &dep in deps {
                    if visited.insert(dep) {
                        queue.push_back(dep);
                    }
                }
            }
        }
    }

    // Fallback: any `rune` package present in metadata.
    for pkg in packages {
        if pkg.get("name").and_then(JsonValue::as_str) == Some("rune")
            && let Some(dir) = rune_crate_dir_from_pkg(pkg)
        {
            return Some(dir);
        }
    }

    None
}

fn rune_crate_dir_from_pkg(pkg: &JsonValue) -> Option<PathBuf> {
    let manifest = pkg.get("manifest_path").and_then(JsonValue::as_str)?;
    let crate_dir = Path::new(manifest).parent()?;
    Some(strip_windows_verbatim(crate_dir.to_path_buf()))
}