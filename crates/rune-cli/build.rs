//! Captures Rune's upstream git revision and `[patch.crates-io]` crate list at compile time so
//! `rune new`, `rune check`, and `rune doctor` stay aligned with the workspace manifest without
//! ever pinning unpushed local or fork-only commits.

#[allow(dead_code)]
#[path = "src/git_rev.rs"]
mod git_rev;

use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;

const FALLBACK_PATCHES: &[&str] = &[
    "wgpu-hal",
    "naga",
    "winit",
    "sctk-adwaita",
    "parley_engine",
];

fn env(key: &str) -> OsString {
    std::env::var_os(key).unwrap_or_default()
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=RUNE_CLI_REV");

    let manifest_dir = PathBuf::from(env("CARGO_MANIFEST_DIR"));
    let root_manifest = manifest_dir.join("../../Cargo.toml");

    let patches = if root_manifest.is_file() {
        println!("cargo:rerun-if-changed={}", root_manifest.display());
        fs::read_to_string(&root_manifest)
            .ok()
            .map(|text| parse_patch_keys(&text))
            .filter(|keys| !keys.is_empty())
            .unwrap_or_else(|| FALLBACK_PATCHES.iter().map(|s| (*s).to_string()).collect())
    } else {
        FALLBACK_PATCHES.iter().map(|s| (*s).to_string()).collect()
    };

    println!("cargo:rustc-env=RUNE_DEFAULT_PATCHES={}", patches.join(","));

    let env_rev = std::env::var_os("RUNE_CLI_REV")
        .and_then(|v| v.into_string().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let (build_rev, default_rev, local_manifest_dir) = if let Some(rev) = env_rev {
        (rev.clone(), rev, String::new())
    } else {
        println!("cargo:rerun-if-env-changed=RUNE_TRACK_GIT_HEAD");
        println!("cargo:rerun-if-env-changed=CI");
        let track_git_head = std::env::var_os("RUNE_TRACK_GIT_HEAD").is_some_and(|v| v == "1")
            || std::env::var_os("CI").is_some_and(|v| !v.is_empty() && v != "0" && v != "false")
            || env("PROFILE") == "release";

        if track_git_head {
            let head = git_rev::git_head_rev(&manifest_dir)
                .or_else(|| git_rev::cargo_git_checkout_rev(&manifest_dir))
                .unwrap_or_default();
            let upstream = git_rev::upstream_dev_rev(&manifest_dir);
            for path in &upstream.watch_paths {
                println!("cargo:rerun-if-changed={}", path.display());
            }
            (head, upstream.rev.unwrap_or_default(), String::new())
        } else {
            // Omit untracked git HEAD/upstream watches and baked SHAs in local dev builds so
            // commits and branch switches never invalidate `rune-cli`; `rune new` resolves the
            // verified local upstream revision on demand when `RUNE_DEFAULT_REV` is empty.
            let checkout_rev = git_rev::cargo_git_checkout_rev(&manifest_dir).unwrap_or_default();
            (
                checkout_rev,
                String::new(),
                manifest_dir.display().to_string(),
            )
        }
    };

    println!("cargo:rustc-env=RUNE_BUILD_REV={build_rev}");
    println!("cargo:rustc-env=RUNE_DEFAULT_REV={default_rev}");
    println!("cargo:rustc-env=RUNE_LOCAL_MANIFEST_DIR={local_manifest_dir}");
}

fn parse_patch_keys(toml_text: &str) -> Vec<String> {
    let mut keys = Vec::new();
    let mut in_patch = false;
    for raw in toml_text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            in_patch = line == "[patch.crates-io]";
            continue;
        }
        if in_patch && let Some((key, _)) = line.split_once('=') {
            let key = key.trim().trim_matches('"').trim_matches('\'');
            if !key.is_empty() {
                keys.push(key.to_string());
            }
        }
    }
    keys
}
