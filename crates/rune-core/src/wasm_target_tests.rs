//! Regression checks ensuring browser-only WebAssembly dependencies and `cfg` gates in the
//! foundation and companion crates target `all(target_arch = "wasm32", target_os = "unknown")`
//! rather than bare `target_arch = "wasm32"`, keeping non-browser `wasm32` targets (such as
//! `wasm32-wasip2`) free of `wasm-bindgen`, `js-sys`, `web-sys`, `rune-time`, and `wgpu/webgpu`.

#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;

#[cfg(not(target_arch = "wasm32"))]
const BROWSER_TABLE: &str =
    r#"[target.'cfg(all(target_arch = "wasm32", target_os = "unknown"))'.dependencies]"#;
#[cfg(not(target_arch = "wasm32"))]
const BARE_WASM_TABLE: &str = r#"[target.'cfg(target_arch = "wasm32")'.dependencies]"#;
#[cfg(not(target_arch = "wasm32"))]
const NON_BROWSER_TABLE: &str =
    r#"[target.'cfg(not(all(target_arch = "wasm32", target_os = "unknown")))'.dependencies]"#;
#[cfg(not(target_arch = "wasm32"))]
const BARE_NON_WASM_TABLE: &str = r#"[target.'cfg(not(target_arch = "wasm32"))'.dependencies]"#;
#[cfg(not(target_arch = "wasm32"))]
const LINUX_ANDROID_TABLE: &str =
    r#"[target.'cfg(any(target_os = "linux", target_os = "android"))'.dependencies]"#;

#[cfg(not(target_arch = "wasm32"))]
fn is_toml_key(line: &str, key: &str) -> bool {
    line.strip_prefix(key)
        .is_some_and(|rest| rest.trim_start().starts_with(['=', '.']))
}

#[cfg(not(target_arch = "wasm32"))]
fn has_unconditional_dep(manifest: &str, dep: &str) -> bool {
    let mut in_deps = false;
    for raw in manifest.lines() {
        let line = raw.trim();
        if line.starts_with('[') {
            in_deps = line == "[dependencies]";
        } else if in_deps && !line.starts_with('#') && is_toml_key(line, dep) {
            return true;
        }
    }
    false
}

#[cfg(not(target_arch = "wasm32"))]
fn read_crate_file(crate_name: &str, rel: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join(crate_name)
        .join(rel);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

#[cfg(not(target_arch = "wasm32"))]
fn assert_no_bare_wasm32_cfgs(crate_name: &str, files: &[&str]) {
    for rel in files {
        let src = read_crate_file(crate_name, rel);
        for (idx, raw) in src.lines().enumerate() {
            let line = raw.trim();
            if line.starts_with("//") {
                continue;
            }
            if !line.contains(r#"target_arch = "wasm32""#) {
                continue;
            }
            assert!(
                line.contains(r#"target_os = "unknown""#),
                "crates/{crate_name}/{rel}:{} uses bare target_arch = \"wasm32\": {line}",
                idx + 1,
            );
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn foundation_manifests_gate_browser_deps_on_wasm32_unknown_os() {
    let crates = [
        "rune-core",
        "rune-gpu",
        "rune-i18n",
        "rune-spell",
        "rune-edit",
        "rune-highlights",
        "rune-mermaid",
        "rune-kit-core",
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

    // `rune-fx` and `rune-light` delegate GPU and browser dependencies to `rune-gpu`
    // (migrated off `wgpu` alongside `rune-staging` in #7646), so they declare no
    // browser-only dependency table of their own — still reject bare `wasm32` tables.
    for name in ["rune-fx", "rune-light"] {
        let manifest = read_crate_file(name, "Cargo.toml");
        assert!(
            !manifest.contains(BARE_WASM_TABLE),
            "crates/{name}/Cargo.toml must not use bare {BARE_WASM_TABLE}; scope browser deps to target_os = \"unknown\"",
        );
    }

    let spell = read_crate_file("rune-spell", "Cargo.toml");
    assert!(
        !spell.contains(r#"any(target_os = "linux", target_arch = "wasm32")"#),
        "crates/rune-spell/Cargo.toml must scope wasm32 hunspell deps to target_os = \"unknown\"",
    );
    assert!(
        spell.contains(r#"[target.'cfg(target_os = "linux")'.dependencies]"#),
        "crates/rune-spell/Cargo.toml must keep spellbook on Linux only (offloaded to lazy spell.wasm on browser wasm32)",
    );

    let kit_core = read_crate_file("rune-kit-core", "Cargo.toml");
    assert!(
        kit_core.contains(NON_BROWSER_TABLE),
        "crates/rune-kit-core/Cargo.toml must enable wasmi on non-browser wasm32 targets",
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_manifests_keep_vulkan_excluded_on_all_wasm32_targets() {
    // `wgpu` was retired in #8098 (satellite crates migrated in #7646) and `ash`/`libloading`
    // were replaced by first-party direct Vulkan FFI over `libc::dlopen` in #8129.
    for name in ["rune-gpu", "rune-fx", "rune-light", "rune-media-surface", "rune-media-av"] {
        let manifest = read_crate_file(name, "Cargo.toml");
        for (dep, dep_feature) in [
            ("ash", "dep:ash"),
            ("libloading", "dep:libloading"),
            ("wgpu", "dep:wgpu"),
        ] {
            assert!(
                !manifest.lines().any(|raw| {
                    let line = raw.trim();
                    !line.starts_with('#') && (is_toml_key(line, dep) || line.contains(dep_feature))
                }),
                "crates/{name}/Cargo.toml must not depend on `{dep}` (Vulkan is direct FFI in rune-gpu)",
            );
        }
    }

    for name in ["rune-gpu", "rune-media-surface", "rune-media-av"] {
        let manifest = read_crate_file(name, "Cargo.toml");
        assert!(
            manifest.contains(LINUX_ANDROID_TABLE),
            "crates/{name}/Cargo.toml must gate Vulkan FFI `libc` under {LINUX_ANDROID_TABLE} so all wasm32 targets (including WASI) exclude it",
        );
        assert!(
            !has_unconditional_dep(&manifest, "libc"),
            "crates/{name}/Cargo.toml must not pull `libc` unconditionally into wasm32 targets",
        );
    }

    let gpu = read_crate_file("rune-gpu", "Cargo.toml");
    assert!(
        gpu.lines().any(|raw| raw.trim() == "direct-vulkan = []"),
        "crates/rune-gpu/Cargo.toml must keep `direct-vulkan` as a no-op alias without pulling Vulkan crates",
    );

    let gpu_lib = read_crate_file("rune-gpu", "src/lib.rs").replace("\r\n", "\n");
    assert!(
        gpu_lib.contains(
            "#[cfg(any(target_os = \"linux\", target_os = \"android\"))]\npub mod vulkan;"
        ),
        "crates/rune-gpu/src/lib.rs must gate `pub mod vulkan` on linux/android so all wasm32 targets (including WASI) exclude it",
    );
    assert!(
        gpu_lib.contains(
            "#[cfg(any(target_os = \"linux\", target_os = \"android\"))]\n#[doc(hidden)]\npub use crate::vulkan::vk_ffi as vk;"
        ),
        "crates/rune-gpu/src/lib.rs must gate `rune_gpu::vk` on linux/android so all wasm32 targets (including WASI) exclude it",
    );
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
        "src/prefs/storage.rs",
        "src/prefs/store.rs",
        "src/prefs/web_storage.rs",
        "src/task.rs",
        "src/task/queue.rs",
        "src/time.rs",
        "src/time/local.rs",
        "src/time/page_clock.rs",
        "src/time/web_timers.rs",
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
            let is_browser_scoped =
                line.contains(r#"all(target_arch = "wasm32", target_os = "unknown")"#);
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

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn phase2_manifests_gate_browser_deps_on_wasm32_unknown_os() {
    for name in ["rune-image", "rune-media-surface", "rune-media-av", "rune-text", "rune-embed"] {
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

    let image = read_crate_file("rune-image", "Cargo.toml");
    assert!(
        image.contains(NON_BROWSER_TABLE),
        "crates/rune-image/Cargo.toml must enable Rust raster decoders on non-browser wasm32 targets",
    );

    let text = read_crate_file("rune-text", "Cargo.toml");
    assert!(
        !text.contains("parley"),
        "crates/rune-text/Cargo.toml must not depend on parley or parley_engine",
    );
    assert!(
        !text.contains("fontique"),
        "crates/rune-text/Cargo.toml must not depend on fontique",
    );

    let psycho = read_crate_file("rune-psychoscript", "Cargo.toml");
    assert!(
        psycho.contains(BARE_NON_WASM_TABLE),
        "crates/rune-psychoscript/Cargo.toml must keep notify excluded across all wasm32 targets",
    );

    for name in ["rune-paint", "rune-headless", "rune-kit", "rune-notify"] {
        let manifest = read_crate_file(name, "Cargo.toml");
        assert!(
            !manifest.contains(BARE_WASM_TABLE),
            "crates/{name}/Cargo.toml must not declare bare {BARE_WASM_TABLE}",
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn phase2_browser_source_cfgs_do_not_conflate_wasm32_with_browser() {
    assert_no_bare_wasm32_cfgs(
        "rune-embed",
        &["src/lib.rs", "src/events.rs", "src/host.rs"],
    );

    assert_no_bare_wasm32_cfgs(
        "rune-spell",
        &[
            "src/lib.rs",
            "src/hunspell.rs",
            "src/web.rs",
            "src/wasm_host.rs",
            "src/wasm_state.rs",
            "src/wire.rs",
        ],
    );

    assert_no_bare_wasm32_cfgs(
        "rune-highlights",
        &[
            "src/lib.rs",
            "src/rt.rs",
            "src/session.rs",
            "src/session_tests.rs",
            "src/tests.rs",
            "src/wasm_host.rs",
            "src/web_state.rs",
            "src/web_state_tests.rs",
        ],
    );

    assert_no_bare_wasm32_cfgs(
        "rune-mermaid",
        &[
            "src/lib.rs",
            "src/error.rs",
            "src/style.rs",
            "src/wasm_host.rs",
            "src/web_state.rs",
            "src/web_state_tests.rs",
            "src/wire/mod.rs",
            "src/wire/tests.rs",
            "src/canvas/mod.rs",
            "src/canvas/model.rs",
            "src/canvas/drawing.rs",
            "src/canvas/scene.rs",
            "src/canvas/scenes.rs",
        ],
    );

    assert_no_bare_wasm32_cfgs(
        "rune-image",
        &[
            "src/animated/mod.rs",
            "src/animated/scan.rs",
            "src/animated/web.rs",
            "src/app_icon.rs",
            "src/atlas.rs",
            "src/atlas/upload.rs",
            "src/avif/mod.rs",
            "src/cache.rs",
            "src/decode.rs",
            "src/exr/mod.rs",
            "src/from_url.rs",
            "src/header.rs",
            "src/image.rs",
            "src/jxl/mod.rs",
            "src/limits.rs",
            "src/mips.rs",
            "src/pixels.rs",
            "src/scaled.rs",
            "src/shelf.rs",
        ],
    );

    assert_no_bare_wasm32_cfgs(
        "rune-media-av",
        &[
            "src/audio/clip/mod.rs",
            "src/recorder/mod.rs",
            "src/video/mod.rs",
            "src/video/phases.rs",
            "src/video/phases/model.rs",
            "src/video/player.rs",
            "src/video/web.rs",
            "src/video/web/state.rs",
        ],
    );

    // Native-surface browser `<video>` gates must target `target_os = "unknown"`, while
    // single-threaded CompletionWorker / synchronous Building gates stay across all `wasm32`.
    for rel in [
        "src/native_surface/mod.rs",
        "src/native_surface/hdr.rs",
        "src/native_surface/pipeline.rs",
        "src/native_surface/pipeline/external_texture.rs",
        "src/native_surface/pipeline/imported.rs",
        "src/native_surface/pipeline/importer.rs",
    ] {
        let src = read_crate_file("rune-media-surface", rel);
        for (idx, raw) in src.lines().enumerate() {
            let line = raw.trim();
            if line.starts_with("//") || !line.contains(r#"feature = "web-video""#) {
                continue;
            }
            assert!(
                line.contains(r#"target_os = "unknown""#),
                "crates/rune-media-surface/{rel}:{} must scope web-video cfg to target_os = \"unknown\": {line}",
                idx + 1,
            );
        }
    }

    assert_no_bare_wasm32_cfgs(
        "rune-text",
        &[
            "src/atlas/glyph_emit.rs",
            "src/layout/rich.rs",
            "src/layout/shape_styles.rs",
            "src/lib.rs",
            "src/measure.rs",
            "src/segmenter.rs",
            "src/system/config.rs",
            "src/system/fonts.rs",
        ],
    );

    assert_no_bare_wasm32_cfgs(
        "rune-text-raster",
        &[
            "src/icon/color.rs",
            "src/raster/bitmap.rs",
            "src/raster/coretext_match.rs",
            "src/raster/effects.rs",
        ],
    );

    assert_no_bare_wasm32_cfgs(
        "rune-text-fonts",
        &[
            "src/fonts.rs",
            "src/fonts/collate.rs",
            "src/fonts/default_fonts.rs",
            "src/fonts/face_weights.rs",
            "src/fonts/families.rs",
            "src/fonts/full_faces.rs",
            "src/fonts/shared_fonts.rs",
        ],
    );

    // `rune-psychoscript`: `Sources::from_dir` uses `std::fs`, which is available on WASI.
    let sources = read_crate_file("rune-psychoscript", "src/sources.rs");
    assert!(
        sources.contains(
            "#[cfg(not(all(target_arch = \"wasm32\", target_os = \"unknown\")))]\n    pub fn from_dir"
        ) || sources.contains(
            "#[cfg(not(all(target_arch = \"wasm32\", target_os = \"unknown\")))]\r\n    pub fn from_dir"
        ),
        "crates/rune-psychoscript/src/sources.rs must enable Sources::from_dir on non-browser wasm32 targets",
    );
}
