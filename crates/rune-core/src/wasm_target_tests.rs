//! Regression checks ensuring browser-only WebAssembly dependencies and `cfg` gates in the
//! foundation and companion crates target `all(target_arch = "wasm32", target_os = "unknown")`
//! rather than bare `target_arch = "wasm32"`, keeping non-browser `wasm32` targets (such as
//! `wasm32-wasip2`) free of `wasm-bindgen`, `js-sys`, `web-sys`, `web-time`, and `wgpu/webgpu`.

#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;

#[cfg(not(target_arch = "wasm32"))]
const BROWSER_TABLE: &str = r#"[target.'cfg(all(target_arch = "wasm32", target_os = "unknown"))'.dependencies]"#;
#[cfg(not(target_arch = "wasm32"))]
const BARE_WASM_TABLE: &str = r#"[target.'cfg(target_arch = "wasm32")'.dependencies]"#;
#[cfg(not(target_arch = "wasm32"))]
const VULKAN_TABLE: &str = r#"[target.'cfg(all(not(target_vendor = "apple"), not(target_arch = "wasm32"), not(target_os = "windows")))'.dependencies]"#;

#[cfg(not(target_arch = "wasm32"))]
fn read_crate_file(crate_name: &str, rel: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join(crate_name)
        .join(rel);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn foundation_manifests_gate_browser_deps_on_wasm32_unknown_os() {
    let crates = [
        "rune-core",
        "rune-staging",
        "rune-gpu",
        "rune-fx",
        "rune-light",
        "rune-i18n",
        "rune-spell",
        "rune-edit",
        "rune-kit",
    ];
    for name in crates {
        let manifest = read_crate_file(name, "Cargo.toml");
        assert!(
            !manifest.contains(BARE_WASM_TABLE),
            "crates/{name}/Cargo.toml must not use bare {BARE_WASM_TABLE}; scope browser deps to target_os = \"unknown\"",
        );
        assert!(
            manifest.contains(BROWSER_TABLE),
            "crates/{name}/Cargo.toml must declare {BROWSER_TABLE}",
        );
    }

    let spell = read_crate_file("rune-spell", "Cargo.toml");
    assert!(
        !spell.contains(r#"any(target_os = "linux", target_arch = "wasm32")"#),
        "crates/rune-spell/Cargo.toml must scope wasm32 hunspell deps to target_os = \"unknown\"",
    );

    let kit = read_crate_file("rune-kit", "Cargo.toml");
    assert!(
        kit.contains(r#"[target.'cfg(not(all(target_arch = "wasm32", target_os = "unknown")))'.dependencies]"#),
        "crates/rune-kit/Cargo.toml must enable wasmi on non-browser wasm32 targets",
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_manifests_keep_vulkan_excluded_on_all_wasm32_targets() {
    for name in ["rune-staging", "rune-gpu", "rune-fx", "rune-light"] {
        let manifest = read_crate_file(name, "Cargo.toml");
        assert!(
            manifest.contains(VULKAN_TABLE),
            "crates/{name}/Cargo.toml must keep Vulkan excluded for all wasm32 targets (including WASI)",
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn core_production_cfgs_do_not_conflate_wasm32_with_browser() {
    let files = [
        "src/dirs.rs",
        "src/env.rs",
        "src/latest.rs",
        "src/marks.rs",
        "src/prefs.rs",
        "src/prefs/store.rs",
        "src/task.rs",
        "src/task/queue.rs",
        "src/time.rs",
        "src/time/local.rs",
        "src/time/page_clock.rs",
    ];
    for rel in files {
        let src = read_crate_file("rune-core", rel);
        for (idx, raw) in src.lines().enumerate() {
            let line = raw.trim();
            if line.starts_with("//") {
                continue;
            }
            if !line.contains(r#"target_arch = "wasm32""#) {
                continue;
            }
            let is_browser_scoped = line.contains(r#"all(target_arch = "wasm32", target_os = "unknown")"#);
            let is_threaded_test_gate = rel == "src/latest.rs"
                && line.contains(r#"#[cfg(all(test, not(target_arch = "wasm32")))]"#);
            assert!(
                is_browser_scoped || is_threaded_test_gate,
                "crates/rune-core/{rel}:{} uses bare target_arch = \"wasm32\": {line}",
                idx + 1,
            );
        }
    }
}
