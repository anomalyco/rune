//! Joins the uber shader's WGSL once, when Rune builds.
//!
//! Classic is `clip.wgsl` and `shader.wgsl`; Windfoil (render/variant.rs) is Classic with
//! `outline.wgsl`'s glyph branch put before shader.wgsl's atlas branch, then outline.wgsl. Each
//! file's `\r\n` is read as `\n`, so a checkout with CRLF line endings (Git for Windows'
//! `core.autocrlf=true`) builds the same text, and the same hashes, as an LF one. The text and its
//! BLAKE3 go to `$OUT_DIR/uber_wgsl.rs` (render/uber_wgsl.rs includes it). Precompiled DX12 and
//! Metal staleness checks run only for targets and features that actually ship those shaders; when
//! `RUNE_REQUIRE_PRECOMPILED_SHADERS` is enabled, any stale or missing shader or mismatched layout
//! hash for the active target fails the build instead of emitting a `cargo::warning`.
//!
//! Canonical constants and ABI parameters from `src/shaders/*.wgsl` are parsed by
//! `crates/rune-paint/build.rs` into `rune_paint::shader_consts`, so Rust mirrors share one source
//! of truth with WGSL without perturbing the precompiled shader bytes or hashes.

use std::path::Path;

#[path = "src/precompiled_check.rs"]
mod precompiled_check;
#[path = "src/wgsl_minify.rs"]
mod wgsl_minify;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=src/precompiled_check.rs");
    println!("cargo::rerun-if-changed=src/wgsl_minify.rs");
    println!("cargo::rerun-if-env-changed=RUNE_REQUIRE_PRECOMPILED_SHADERS");
    println!("cargo::rustc-check-cfg=cfg(rune_require_precompiled_shaders)");

    let mut rerun = |path: &str| {
        println!("cargo::rerun-if-changed={path}");
    };
    let root = Path::new(".");
    let wgsl = precompiled_check::ShaderTexts::load(root, &mut rerun);
    let uber = wgsl.assemble_uber();
    let pinned_off = precompiled_check::parse_pinned_kind_decl(&wgsl.shader);
    precompiled_check::validate_pinned_marker(&uber.classic, &uber.windfoil, &pinned_off);

    let target_os = std::env::var_os("CARGO_CFG_TARGET_OS")
        .and_then(|v| v.into_string().ok())
        .unwrap_or_default();
    let has_metal_backend = std::env::var_os("CARGO_FEATURE_METAL_BACKEND").is_some();
    let has_wgpu_metal_fallback = std::env::var_os("CARGO_FEATURE_WGPU_METAL_FALLBACK").is_some();
    let require_val =
        std::env::var_os("RUNE_REQUIRE_PRECOMPILED_SHADERS").and_then(|v| v.into_string().ok());
    let require_precompiled = precompiled_check::env_flag_enabled(require_val.as_deref());
    if require_precompiled {
        println!("cargo::rustc-cfg=rune_require_precompiled_shaders");
    }

    let mut report = precompiled_check::StaleReport::default();
    let dxbc_decls = if precompiled_check::target_checks_dxbc(&target_os) {
        precompiled_check::check_dxbc(root, &wgsl, &uber, &pinned_off, &[], &mut report, &mut rerun)
    } else {
        String::new()
    };
    let metallib_decls = if precompiled_check::target_checks_metallib(
        &target_os,
        has_metal_backend,
        has_wgpu_metal_fallback,
    ) {
        precompiled_check::check_metallib(
            root,
            &uber.classic_hash,
            &uber.windfoil_hash,
            has_metal_backend,
            has_wgpu_metal_fallback,
            &[],
            &mut report,
            &mut rerun,
        )
    } else {
        let uber_expr = precompiled_check::opt_file_expr(root, "src/shaders/uber.metallib");
        format!(
            "#[cfg(any(any(test, feature = \"test-hooks\"), all(target_os = \"macos\", feature = \"wgpu-metal-fallback\")))]\npub(crate) const UBER_METALLIB_BYTES: &[u8] = {uber_expr};\n"
        )
    };

    if !report.messages.is_empty() {
        if require_precompiled {
            let err = precompiled_check::format_require_error(&report.messages);
            eprintln!("{err}");
            panic!("{err}");
        }
        for msg in &report.messages {
            println!("cargo::warning={msg}");
        }
    }

    let is_wasm = std::env::var_os("CARGO_CFG_TARGET_ARCH").as_deref()
        == Some(std::ffi::OsStr::new("wasm32"));
    let embed = |src: &str| {
        if is_wasm {
            wgsl_minify::minify(src)
        } else {
            src.to_owned()
        }
    };
    let clip_embed = embed(&wgsl.clip);
    let shader_embed = embed(&wgsl.shader);
    let outline_embed = embed(&wgsl.outline);
    let layer_blur_embed = embed(&wgsl.layer_blur);
    let blur_atlas_embed = embed(&wgsl.blur_atlas);
    let blur_atlas_composite_embed = embed(&wgsl.blur_atlas_composite);
    let backdrop_blur_embed = embed(&wgsl.backdrop_blur);
    let backdrop_composite_embed = embed(&wgsl.backdrop_composite);
    let surface_alpha_embed = embed(&wgsl.surface_alpha);
    let image_fast_embed = embed(&wgsl.image_fast);
    let glyph_compact_embed = embed(&wgsl.glyph_compact);
    let glyph_compact_unfaded_embed = embed(&wgsl.glyph_compact_unfaded);
    let rect_opaque_embed = embed(&wgsl.rect_opaque);
    let rect_fast_embed = embed(&wgsl.rect_fast);
    let glyph_compact_lcd_embed = embed(&wgsl.glyph_compact_lcd);
    let glyph_compact_lcd_unfaded_embed = embed(&wgsl.glyph_compact_lcd_unfaded);
    let glyph_lcd_atlas_embed = embed(&wgsl.glyph_lcd_atlas);

    let glyph_branch = if is_wasm {
        wgsl_minify::minify(precompiled_check::GLYPH_BRANCH)
    } else {
        precompiled_check::GLYPH_BRANCH.to_owned()
    };
    let outline_branch = if is_wasm {
        wgsl_minify::minify(precompiled_check::OUTLINE_BRANCH)
    } else {
        precompiled_check::OUTLINE_BRANCH.to_owned()
    };
    assert!(
        shader_embed.matches(&glyph_branch).count() == 1,
        "embedded shader.wgsl must hold Windfoil's anchor `{glyph_branch}` exactly once"
    );

    let Some(out_os) = std::env::var_os("OUT_DIR") else {
        panic!("cargo sets OUT_DIR");
    };
    let out = Path::new(&out_os).to_owned();
    let write = |name: &str, text: &str| {
        std::fs::write(out.join(name), text).unwrap_or_else(|e| panic!("{name}: {e}"))
    };
    // Embed each shader source once (minified on wasm32, normalized LF on native) and assemble
    // Classic/Windfoil at shader-creation time instead of duplicating clip.wgsl and shader.wgsl.
    write("clip.wgsl", &clip_embed);
    write("shader.wgsl", &shader_embed);
    write("outline.wgsl", &outline_embed);
    write("layer_blur.wgsl", &layer_blur_embed);
    write("blur_atlas.wgsl", &blur_atlas_embed);
    write("blur_atlas_composite.wgsl", &blur_atlas_composite_embed);
    write("backdrop_blur.wgsl", &backdrop_blur_embed);
    write("backdrop_composite.wgsl", &backdrop_composite_embed);
    write("surface_alpha.wgsl", &surface_alpha_embed);
    write("image_fast.wgsl", &image_fast_embed);
    write("glyph_compact.wgsl", &glyph_compact_embed);
    write("glyph_compact_unfaded.wgsl", &glyph_compact_unfaded_embed);
    write("rect_opaque.wgsl", &rect_opaque_embed);
    write("rect_fast.wgsl", &rect_fast_embed);
    write("glyph_compact_lcd.wgsl", &glyph_compact_lcd_embed);
    write("glyph_compact_lcd_unfaded.wgsl", &glyph_compact_lcd_unfaded_embed);
    write("glyph_lcd_atlas.wgsl", &glyph_lcd_atlas_embed);

    let classic_hash = &uber.classic_hash;
    let windfoil_hash = &uber.windfoil_hash;
    let b3 = |src: &str| format!("b3:{}", precompiled_check::blake3_hex(src.as_bytes()));
    let classic_b3 = format!("b3:{classic_hash}");
    let windfoil_b3 = format!("b3:{windfoil_hash}");
    let layer_blur_b3 = b3(&wgsl.layer_blur);
    let blur_atlas_b3 = b3(&wgsl.blur_atlas);
    let blur_atlas_composite_b3 = b3(&format!("{}\n{}", wgsl.clip, wgsl.blur_atlas_composite));
    let backdrop_blur_b3 = b3(&wgsl.backdrop_blur);
    let surface_alpha_b3 = b3(&wgsl.surface_alpha);
    let glyph_compact_b3 = b3(&format!("{}\n{}", wgsl.clip, wgsl.glyph_compact));
    let glyph_compact_unfaded_b3 = b3(&wgsl.glyph_compact_unfaded);
    let glyph_compact_lcd_b3 =
        b3(&format!("enable dual_source_blending;\n{}\n{}", wgsl.clip, wgsl.glyph_compact_lcd));
    let glyph_compact_lcd_unfaded_b3 =
        b3(&format!("enable dual_source_blending;\n{}", wgsl.glyph_compact_lcd_unfaded));
    let glyph_lcd_atlas_b3 =
        b3(&format!("enable dual_source_blending;\n{}\n{}", wgsl.clip, wgsl.glyph_lcd_atlas));

    // WGSL-compiler-free Apple builds resolve built-in shaders strictly from precompiled
    // `.metallib` libraries keyed by BLAKE3, so omit raw WGSL text for standalone/assembled
    // shaders and emit `"b3:<64-hex>"` sentinels instead (keeping `CLIP` and
    // `BACKDROP_COMPOSITE` raw for external runtime concatenations and `CLIP_WGSL`; Thin LTO
    // strips them whenever unused).
    const LEAN_APPLE_CFG: &str = r#"all(target_vendor = "apple", feature = "metal-backend", not(feature = "metal-wgsl-compiler"), not(feature = "wgpu-metal-fallback"), not(feature = "gles"), not(feature = "test-gpu-noop"), not(test), not(feature = "test-hooks"))"#;

    write(
        "uber_wgsl.rs",
        &format!(
            "/// Shared clip helpers (`clip.wgsl`), embedded once.\n\
         pub(crate) const CLIP: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/clip.wgsl\"));\n\
         /// Backdrop composite shader body (`backdrop_composite.wgsl`), embedded once.\n\
         pub(crate) const BACKDROP_COMPOSITE: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/backdrop_composite.wgsl\"));\n\
         /// Uber shader body (`shader.wgsl`), embedded once when runtime WGSL compilation is enabled.\n\
         #[cfg(not({LEAN_APPLE_CFG}))]\n\
         pub(crate) const SHADER: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/shader.wgsl\"));\n\
         /// Windfoil outline glyph shader (`outline.wgsl`), embedded once when runtime WGSL compilation is enabled.\n\
         #[cfg(not({LEAN_APPLE_CFG}))]\n\
         pub(crate) const OUTLINE: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/outline.wgsl\"));\n\
         /// Layer blur shader (`layer_blur.wgsl`), embedded once (or pre-hashed sentinel on lean Apple).\n\
         #[cfg(not({LEAN_APPLE_CFG}))]\n\
         pub(crate) const LAYER_BLUR: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/layer_blur.wgsl\"));\n\
         #[cfg({LEAN_APPLE_CFG})]\n\
         pub(crate) const LAYER_BLUR: &str = \"{layer_blur_b3}\";\n\
         /// Batched blur atlas pass shader (`blur_atlas.wgsl`), embedded once (or pre-hashed sentinel on lean Apple).\n\
         #[cfg(not({LEAN_APPLE_CFG}))]\n\
         pub(crate) const BLUR_ATLAS: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/blur_atlas.wgsl\"));\n\
         #[cfg({LEAN_APPLE_CFG})]\n\
         pub(crate) const BLUR_ATLAS: &str = \"{blur_atlas_b3}\";\n\
         /// Batched blur atlas composite shader (`blur_atlas_composite.wgsl`, or pre-hashed sentinel on lean Apple).\n\
         #[cfg(not({LEAN_APPLE_CFG}))]\n\
         pub(crate) const BLUR_ATLAS_COMPOSITE: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/blur_atlas_composite.wgsl\"));\n\
         #[cfg({LEAN_APPLE_CFG})]\n\
         pub(crate) const BLUR_ATLAS_COMPOSITE: &str = \"{blur_atlas_composite_b3}\";\n\
         /// Backdrop blur shader (`backdrop_blur.wgsl`), embedded once (or pre-hashed sentinel on lean Apple).\n\
         #[cfg(not({LEAN_APPLE_CFG}))]\n\
         pub(crate) const BACKDROP_BLUR: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/backdrop_blur.wgsl\"));\n\
         #[cfg({LEAN_APPLE_CFG})]\n\
         pub(crate) const BACKDROP_BLUR: &str = \"{backdrop_blur_b3}\";\n\
         /// Surface alpha shader (`surface_alpha.wgsl`), embedded once (or pre-hashed sentinel on lean Apple).\n\
         #[cfg(not({LEAN_APPLE_CFG}))]\n\
         pub(crate) const SURFACE_ALPHA: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/surface_alpha.wgsl\"));\n\
         #[cfg({LEAN_APPLE_CFG})]\n\
         pub(crate) const SURFACE_ALPHA: &str = \"{surface_alpha_b3}\";\n\
         /// Specialized fast-path `Kind::Image` shader (`image_fast.wgsl`), embedded on pinned-pipeline and test targets.\n\
         #[cfg(any(target_os = \"windows\", target_os = \"android\", target_os = \"linux\", test, feature = \"test-hooks\"))]\n\
         pub(crate) const IMAGE_FAST: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/image_fast.wgsl\"));\n\
         /// Specialized 24 B compact gray-glyph shader (`glyph_compact.wgsl`, or pre-hashed sentinel on lean Apple).\n\
         #[cfg(not({LEAN_APPLE_CFG}))]\n\
         pub(crate) const GLYPH_COMPACT: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/glyph_compact.wgsl\"));\n\
         #[cfg({LEAN_APPLE_CFG})]\n\
         pub(crate) const GLYPH_COMPACT: &str = \"{glyph_compact_b3}\";\n\
         /// Standalone SIMD32 unfaded 24 B compact gray-glyph shader (`glyph_compact_unfaded.wgsl`).\n\
         #[cfg(not({LEAN_APPLE_CFG}))]\n\
         pub(crate) const GLYPH_COMPACT_UNFADED: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/glyph_compact_unfaded.wgsl\"));\n\
         #[cfg({LEAN_APPLE_CFG})]\n\
         pub(crate) const GLYPH_COMPACT_UNFADED: &str = \"{glyph_compact_unfaded_b3}\";\n\
         /// Write-only flat opaque `Kind::Rect` shader (`rect_opaque.wgsl`), embedded on pinned-pipeline and test targets.\n\
         #[cfg(any(target_os = \"windows\", target_os = \"android\", target_os = \"linux\", test, feature = \"test-hooks\"))]\n\
         pub(crate) const RECT_OPAQUE: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/rect_opaque.wgsl\"));\n\
         /// Fast solid/circular-rounded `Kind::Rect` shader (`rect_fast.wgsl`), embedded on pinned-pipeline and test targets.\n\
         #[cfg(any(target_os = \"windows\", target_os = \"android\", target_os = \"linux\", test, feature = \"test-hooks\"))]\n\
         pub(crate) const RECT_FAST: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/rect_fast.wgsl\"));\n\
         /// Specialized 24 B compact LCD-glyph shader (`glyph_compact_lcd.wgsl`, or pre-hashed sentinel on lean Apple).\n\
         #[cfg(not({LEAN_APPLE_CFG}))]\n\
         pub(crate) const GLYPH_COMPACT_LCD: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/glyph_compact_lcd.wgsl\"));\n\
         #[cfg({LEAN_APPLE_CFG})]\n\
         pub(crate) const GLYPH_COMPACT_LCD: &str = \"{glyph_compact_lcd_b3}\";\n\
         /// Standalone SIMD32 unfaded 24 B compact LCD-glyph shader (`glyph_compact_lcd_unfaded.wgsl`, or pre-hashed sentinel on lean Apple).\n\
         #[cfg(not({LEAN_APPLE_CFG}))]\n\
         pub(crate) const GLYPH_COMPACT_LCD_UNFADED: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/glyph_compact_lcd_unfaded.wgsl\"));\n\
         #[cfg({LEAN_APPLE_CFG})]\n\
         pub(crate) const GLYPH_COMPACT_LCD_UNFADED: &str = \"{glyph_compact_lcd_unfaded_b3}\";\n\
         /// Specialized outline-free dual-source LCD atlas shader (`glyph_lcd_atlas.wgsl`, or pre-hashed sentinel on lean Apple).\n\
         #[cfg(not({LEAN_APPLE_CFG}))]\n\
         pub(crate) const GLYPH_LCD_ATLAS: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/glyph_lcd_atlas.wgsl\"));\n\
         #[cfg({LEAN_APPLE_CFG})]\n\
         pub(crate) const GLYPH_LCD_ATLAS: &str = \"{glyph_lcd_atlas_b3}\";\n\
         /// Anchor inside [`SHADER`] replaced by [`OUTLINE_BRANCH`] when assembling Windfoil.\n\
         #[cfg(not({LEAN_APPLE_CFG}))]\n\
         pub(crate) const GLYPH_BRANCH: &str = {glyph_branch:?};\n\
         #[cfg(not({LEAN_APPLE_CFG}))]\n\
         pub(crate) const OUTLINE_BRANCH: &str = {outline_branch:?};\n\
         #[cfg({LEAN_APPLE_CFG})]\n\
         pub(crate) const CLASSIC_B3: &str = \"{classic_b3}\";\n\
         #[cfg({LEAN_APPLE_CFG})]\n\
         pub(crate) const WINDFOIL_B3: &str = \"{windfoil_b3}\";\n\
         /// BLAKE3 of raw Classic WGSL, which only macOS ships a library for.\n\
         #[doc(hidden)]\n\
         pub const CLASSIC_BLAKE3: &str = \"{classic_hash}\";\n\
         /// BLAKE3 of raw Windfoil WGSL, which Windows and macOS ship bytecode for.\n\
         #[doc(hidden)]\n\
         pub const WINDFOIL_BLAKE3: &str = \"{windfoil_hash}\";\n\
         {metallib_decls}{dxbc_decls}"
        ),
    );
}