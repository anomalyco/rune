//! Captures the compiled binary's git revision and Cargo build profile at compile time so
//! `perf-bench` reports accurate build provenance regardless of the working tree at run time.

use std::path::{Path, PathBuf};

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-env-changed=RUNE_BENCH_GIT_REV");
    println!("cargo::rerun-if-env-changed=PROFILE");
    println!("cargo::rerun-if-env-changed=OPT_LEVEL");
    println!("cargo::rerun-if-env-changed=DEBUG");

    let rev = std::env::var_os("RUNE_BENCH_GIT_REV")
        .and_then(|v| v.into_string().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(git_rev_with_watches)
        .unwrap_or_else(|| "unknown".into());
    println!("cargo::rustc-env=RUNE_BENCH_GIT_REV={rev}");

    let profile = infer_cargo_profile();
    println!("cargo::rustc-env=RUNE_BENCH_PROFILE={profile}");
}

fn infer_cargo_profile() -> String {
    // Cargo sets `OUT_DIR` to `<target>/<profile>/build/<pkg>-<hash>/out` (or with `<triple>/`).
    // Inspecting `OUT_DIR` distinguishes custom profiles such as `perf` from plain `release`,
    // whereas `PROFILE` collapses all release-inheriting profiles to `"release"`.
    if let Some(out_dir) = std::env::var_os("OUT_DIR").map(PathBuf::from) {
        let components: Vec<String> = out_dir
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        if let Some(pos) = components.iter().rposition(|c| c == "build")
            && pos >= 1
        {
            return components[pos - 1].clone();
        }
    }
    std::env::var_os("PROFILE")
        .and_then(|v| v.into_string().ok())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".into())
}

fn git_stdout(dir: &Path, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !text.is_empty()).then_some(text)
}

fn watch_git_path(dir: &Path, rel: &str) {
    if let Some(raw) = git_stdout(dir, &["rev-parse", "--git-path", rel]) {
        let path = dir.join(raw);
        if path.is_file() {
            println!("cargo::rerun-if-changed={}", path.display());
        }
    }
}

fn git_rev_with_watches() -> Option<String> {
    let manifest_dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR")?);
    let rev = git_stdout(&manifest_dir, &["rev-parse", "--short=12", "HEAD"])?;
    watch_git_path(&manifest_dir, "HEAD");
    if let Some(symref) = git_stdout(&manifest_dir, &["symbolic-ref", "-q", "HEAD"]) {
        watch_git_path(&manifest_dir, &symref);
    }
    Some(rev)
}
