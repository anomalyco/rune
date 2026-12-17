//! Unit tests for `precompiled_check` (target gating, `RUNE_REQUIRE_PRECOMPILED_SHADERS`,
//! WGSL/hash/ABI extraction, clean-tree verification, missing-blob fallback, and synthetic perturbations).

use super::precompiled_check::{
    DXBC_PINNED_SPECS, GLYPH_BRANCH, OUTLINE_BRANCH, StaleReport, blake3_hex, env_flag_enabled,
    extract_const, format_require_error, parse_pinned_kind_decl, recorded_in, recorded_list_in,
    recorded_u64_in, target_checks_dxbc, target_checks_metallib, validate_pinned_marker,
};

#[test]
fn env_flag_enabled_truth_table() {
    for disabled in [
        None,
        Some(""),
        Some("   "),
        Some("\t\n"),
        Some("0"),
        Some(" 0 "),
        Some("false"),
        Some("FALSE"),
        Some("False"),
        Some("no"),
        Some("NO"),
        Some("No"),
        Some("off"),
        Some("OFF"),
        Some("Off"),
        Some("  false  "),
    ] {
        assert!(!env_flag_enabled(disabled), "expected disabled for {disabled:?}");
    }

    for enabled in [
        Some("1"),
        Some(" 1 "),
        Some("true"),
        Some("TRUE"),
        Some("yes"),
        Some("on"),
        Some("strict"),
    ] {
        assert!(env_flag_enabled(enabled), "expected enabled for {enabled:?}");
    }
}

#[test]
fn target_gating_matrix() {
    for os in ["linux", "wasm32", "android", "ios", "macos", "freebsd", ""] {
        assert!(!target_checks_dxbc(os), "DXBC must not be checked on {os:?}");
    }
    assert!(target_checks_dxbc("windows"));

    for os in ["linux", "wasm32", "android", "ios", "windows", ""] {
        for metal in [false, true] {
            for fallback in [false, true] {
                assert!(
                    !target_checks_metallib(os, metal, fallback),
                    "metallib must not be checked on {os:?} (metal={metal}, fallback={fallback})"
                );
            }
        }
    }
    assert!(!target_checks_metallib("macos", false, false));
    assert!(target_checks_metallib("macos", true, false));
    assert!(target_checks_metallib("macos", false, true));
    assert!(target_checks_metallib("macos", true, true));
}

#[test]
fn pure_parsing_and_formatting_helpers() {
    assert!(!GLYPH_BRANCH.is_empty() && OUTLINE_BRANCH.contains(GLYPH_BRANCH.trim()));
    assert_eq!(DXBC_PINNED_SPECS.len(), 7);
    assert_eq!(
        blake3_hex(b""),
        "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"
    );
    assert_eq!(
        recorded_in("pub const FOO: &str = \"abc123\";\nconst BAR: &str = \"xyz\";\n", "BAR"),
        "xyz"
    );
    assert_eq!(
        recorded_u64_in("pub const A: u64 = 0xbc5b_f311530ef8f0;\nconst B: u64 = 42;\n", "A"),
        Some(0xbc5b_f311_530e_f8f0)
    );
    assert_eq!(recorded_u64_in("const B: u64 = 42;\n", "B"), Some(42));
    assert_eq!(recorded_u64_in("const B: u64 = 42;\n", "MISSING"), None);
    assert_eq!(
        recorded_list_in("pub const LIST: [&str; 2] = [\"aa\", \"bb\"];\n", "LIST"),
        vec!["aa".to_owned(), "bb".to_owned()]
    );
    let src = "/*\nconst PRIV: &str = r#\"commented\"#;\n*/\n// /* not a block comment\nconst OTHER: &str = r#\"/* raw comment\"#;\nconst PRIV: &str = r#\"hello \"world\"\"#;\npub const PUB: &str = r\"plain\";\npub(crate) const CRATE: &str = r#\"crate_vis\"#;\npub(super) const SUPER: &str = r\"super_vis\";\npub(self) const SELF_VIS: &str = r\"self_vis\";\npub(in crate::foo) const PATH_VIS: &str = r#\"path_vis\"#;\npub(in super::bar) const SUPER_PATH_VIS: &str = r#\"super_path_vis\"#;\npub(in self::baz) const SELF_PATH_VIS: &str = r#\"self_path_vis\"#;\n";
    assert_eq!(extract_const(src, "PRIV"), "hello \"world\"");
    assert_eq!(extract_const(src, "PUB"), "plain");
    assert_eq!(extract_const(src, "CRATE"), "crate_vis");
    assert_eq!(extract_const(src, "SUPER"), "super_vis");
    assert_eq!(extract_const(src, "SELF_VIS"), "self_vis");
    assert_eq!(extract_const(src, "PATH_VIS"), "path_vis");
    assert_eq!(extract_const(src, "SUPER_PATH_VIS"), "super_path_vis");
    assert_eq!(extract_const(src, "SELF_PATH_VIS"), "self_path_vis");
    let decl = parse_pinned_kind_decl("// comment\nconst PINNED_KIND: f32 = -1.0; // trailing\n");
    assert_eq!(decl, "const PINNED_KIND: f32 = -1.0;");
    validate_pinned_marker(&format!("// clip\n{decl}"), &format!("// wf\n{decl}"), &decl);
    let mut report = StaleReport::default();
    report.messages.push("shader A stale".to_owned());
    report.messages.push("shader B missing".to_owned());
    let err = format_require_error(&report.messages);
    assert!(err.contains("RUNE_REQUIRE_PRECOMPILED_SHADERS"));
    assert!(err.contains("2 precompiled shader check(s) failed"));
    assert!(err.contains("shader A stale") && err.contains("shader B missing"));
}

#[test]
#[should_panic(expected = "inline WGSL source missing")]
fn extract_const_rejects_malformed_visibility() {
    let _ = extract_const("pub(bogus) const FOO: &str = r#\"bad\"#;\n", "FOO");
}

#[test]
#[should_panic(expected = "inline WGSL source missing")]
fn extract_const_rejects_empty_in_path_visibility() {
    let _ = extract_const("pub(in crate::) const FOO: &str = r#\"bad\"#;\n", "FOO");
}

#[test]
#[should_panic(expected = "inline WGSL source missing")]
fn extract_const_rejects_bare_in_path_visibility() {
    let _ = extract_const("pub(in bogus) const FOO: &str = r#\"bad\"#;\n", "FOO");
}

#[test]
#[should_panic(expected = "inline WGSL source missing")]
fn extract_const_rejects_leading_colons_in_path_visibility() {
    let _ = extract_const("pub(in ::crate::foo) const FOO: &str = r#\"bad\"#;\n", "FOO");
}

#[test]
#[should_panic(expected = "inline WGSL source missing")]
fn extract_const_ignores_multiline_and_nested_block_comments() {
    let src = "/*\nconst FOO: &str = r#\"outer\"#;\n/* inner */\npub(crate) const FOO: &str = r#\"still_commented\"#;\n*/\n";
    let _ = extract_const(src, "FOO");
}

#[test]
#[should_panic(expected = "assembled Classic WGSL")]
fn validate_pinned_marker_rejects_duplicate_in_classic() {
    let decl = "const PINNED_KIND: f32 = -1.0;";
    validate_pinned_marker(&format!("{decl}\n{decl}"), decl, decl);
}

#[cfg(not(target_arch = "wasm32"))]
mod fs_tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::super::precompiled_check::{
        DXBC_PINNED_SPECS, GLYPH_BRANCH, ShaderTexts, StaleReport, blake3_hex, check_dxbc,
        check_metallib, parse_pinned_kind_decl, validate_pinned_marker,
    };

    static TMP_SEQ: AtomicUsize = AtomicUsize::new(0);
    const TEST_UBER_ABI: u64 = 0x1111_2222_3333_4444;
    const TEST_COMPACT_ABI: u64 = 0x5555_6666_7777_8888;
    const TEST_PASS_ABI: u64 = 0x9999_aaaa_bbbb_cccc;

    struct TempTree(PathBuf);

    impl TempTree {
        fn new(label: &str) -> Self {
            let id = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "rune_precompiled_check_{label}_{}_{id}",
                std::process::id()
            ));
            drop(std::fs::remove_dir_all(&dir));
            std::fs::create_dir_all(&dir).expect("create temp tree");
            Self(dir)
        }

        fn write(&self, rel: &str, bytes: &[u8]) {
            let path = self.0.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("create parent dirs");
            }
            std::fs::write(&path, bytes).expect("write fixture file");
        }

        fn remove(&self, rel: &str) {
            drop(std::fs::remove_file(self.0.join(rel)));
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempTree {
        fn drop(&mut self) {
            drop(std::fs::remove_dir_all(&self.0));
        }
    }

    /// Builds a minimal, fully fresh synthetic `rune-render` tree so every staleness perturbation
    /// can be tested deterministically in isolation.
    fn make_fresh_fixture(label: &str) -> TempTree {
        let tree = TempTree::new(label);
        let clip = "// clip";
        let shader = format!("const PINNED_KIND: f32 = -1.0;\n{GLYPH_BRANCH}\n}}\n");
        let outline = "// outline";
        for (rel, body) in [
            ("src/shaders/clip.wgsl", clip),
            ("src/shaders/shader.wgsl", shader.as_str()),
            ("src/shaders/outline.wgsl", outline),
            ("src/shaders/layer_blur.wgsl", "// layer_blur"),
            ("src/shaders/blur_atlas.wgsl", "// blur_atlas"),
            ("src/shaders/blur_atlas_composite.wgsl", "// blur_atlas_composite"),
            ("src/shaders/backdrop_blur.wgsl", "// backdrop_blur"),
            ("src/shaders/backdrop_composite.wgsl", "// backdrop_composite"),
            ("src/shaders/surface_alpha.wgsl", "// surface_alpha"),
            ("src/shaders/image_fast.wgsl", "// image_fast"),
            ("src/shaders/glyph_compact.wgsl", "// glyph_compact"),
            ("src/shaders/glyph_compact_unfaded.wgsl", "// glyph_compact_unfaded"),
            ("src/shaders/rect_opaque.wgsl", "// rect_opaque"),
            ("src/shaders/rect_fast.wgsl", "// rect_fast"),
            ("src/shaders/glyph_compact_lcd.wgsl", "// glyph_compact_lcd"),
            ("src/shaders/glyph_compact_lcd_unfaded.wgsl", "// glyph_compact_lcd_unfaded"),
            ("src/shaders/glyph_lcd_atlas.wgsl", "// glyph_lcd_atlas"),
        ] {
            tree.write(rel, body.as_bytes());
        }

        tree.write(
            "src/backdrop_blur/filter.rs",
            b"pub const FILTER_COMPOSITE_WGSL: &str = r#\"// filter\"#;\n",
        );
        tree.write("src/layers/affine.rs", b"pub const WGSL: &str = r#\"// affine\"#;\n");
        tree.write("src/layers/mask.rs", b"pub const WGSL: &str = r#\"// mask\"#;\n");
        tree.write(
            "src/layers/scroll_fade_blur/wgsl.rs",
            b"const PROGRESSIVE_GAUSSIAN_WGSL: &str = r#\"// gauss\"#;\n\
              const BLUR_PASS_BODY_WGSL: &str = r#\"// pass1\"#;\n\
              const COMPOSITE_BODY_WGSL: &str = r#\"// comp\"#;\n",
        );
        tree.write(
            "src/layers/drop_shadow/wgsl.rs",
            b"pub const ALPHA_BLUR_WGSL: &str = r#\"// ds_blur\"#;\n\
              pub const COMPOSITE_WGSL: &str = r#\"// ds_comp\"#;\n",
        );
        tree.write("src/layers/cutout/wgsl.rs", b"pub const WGSL: &str = r#\"// cutout\"#;\n");
        tree.write(
            "src/layers/motion_blur/wgsl.rs",
            b"pub const WGSL: &str = r#\"// motion_blur\"#;\n",
        );

        let wgsl = ShaderTexts::load(tree.path(), &mut |_| {});
        let uber = wgsl.assemble_uber();
        let pinned_off = parse_pinned_kind_decl(&wgsl.shader);
        validate_pinned_marker(&uber.classic, &uber.windfoil, &pinned_off);

        for rel in [
            "src/shaders/uber_native.metallib",
            "src/shaders/uber_windfoil_native.metallib",
        ] {
            tree.write(rel, b"MTLB");
        }
        tree.write(
            "src/uber/metallib_hash.rs",
            format!(
                "pub const UBER_WGSL_BLAKE3: &str = \"{}\";\npub const UBER_ABI_FNV64: u64 = {TEST_UBER_ABI:#018x};\n",
                uber.classic_hash
            )
            .as_bytes(),
        );
        tree.write(
            "src/uber/windfoil_hash.rs",
            format!(
                "pub const WINDFOIL_WGSL_BLAKE3: &str = \"{}\";\npub const WINDFOIL_ABI_FNV64: u64 = {TEST_UBER_ABI:#018x};\n",
                uber.windfoil_hash
            )
            .as_bytes(),
        );

        let blob_hash = blake3_hex(b"DXBC");
        tree.write(
            "src/uber/dxbc_hash.rs",
            format!(
                "pub const UBER_DXBC_WGSL_BLAKE3: &str = \"{}\";\npub const UBER_DXBC_ABI_FNV64: u64 = {TEST_UBER_ABI:#018x};\n",
                uber.windfoil_hash
            )
            .as_bytes(),
        );
        let pinned_wgsl: Vec<String> = DXBC_PINNED_SPECS
            .iter()
            .map(|&(kind, classic_src, _tag)| {
                let base = if classic_src { &uber.classic } else { &uber.windfoil };
                let h = blake3_hex(
                    base.replacen(&pinned_off, &format!("const PINNED_KIND: f32 = {kind}.0;"), 1)
                        .as_bytes(),
                );
                format!("\"{h}\"")
            })
            .collect();
        let pinned_fs: Vec<String> = DXBC_PINNED_SPECS.iter().map(|_| format!("\"{blob_hash}\"")).collect();
        tree.write(
            "src/uber/dxbc_pinned_hash.rs",
            format!(
                "pub const UBER_DXBC_PINNED_WGSL_BLAKE3: [&str; 7] = [{}];\n\
                 pub const UBER_DXBC_PINNED_FS_BLAKE3: [&str; 7] = [{}];\n\
                 pub const UBER_DXBC_PINNED_VS_BLAKE3: &str = \"{blob_hash}\";\n",
                pinned_wgsl.join(", "),
                pinned_fs.join(", "),
            )
            .as_bytes(),
        );

        for name in [
            "alpha.vs.dxbc", "alpha.fs.dxbc", "layer_blur.vs.dxbc", "layer_blur.fs0.dxbc",
            "layer_blur.fs1.dxbc", "layer_blur.fs2.dxbc", "layer_blur.fs3.dxbc",
            "layer_blur.fs4.dxbc", "backdrop_blur.vs.dxbc", "backdrop_blur.fs_down.dxbc",
            "backdrop_blur.fs_up.dxbc", "backdrop_composite.vs.dxbc", "backdrop_composite.fs.dxbc",
        ] {
            tree.write(&format!("shaders/dxbc/{name}"), b"DXBC");
        }

        let mut core_pass_file = format!(
            "pub const ALPHA_DXBC_WGSL_BLAKE3: &str = \"{}\";\n",
            blake3_hex(wgsl.surface_alpha.as_bytes()),
        );
        let mut fx_pass_file = format!(
            "pub const LAYER_BLUR_DXBC_WGSL_BLAKE3: &str = \"{}\";\n\
             pub const BACKDROP_BLUR_DXBC_WGSL_BLAKE3: &str = \"{}\";\n\
             pub const BACKDROP_COMPOSITE_DXBC_WGSL_BLAKE3: &str = \"{}\";\n",
            blake3_hex(wgsl.layer_blur.as_bytes()),
            blake3_hex(wgsl.backdrop_blur.as_bytes()),
            blake3_hex(format!("{clip}\n{}", wgsl.backdrop_composite).as_bytes()),
        );
        let glyph_compact_h = blake3_hex(format!("{clip}\n{}", wgsl.glyph_compact).as_bytes());
        let paired_and_inline = [
            ("glyph_compact", "GLYPH_COMPACT", glyph_compact_h.clone(), TEST_COMPACT_ABI, false),
            ("rect_opaque", "RECT_OPAQUE", blake3_hex(wgsl.rect_opaque.as_bytes()), TEST_UBER_ABI, false),
            ("rect_fast", "RECT_FAST", blake3_hex(wgsl.rect_fast.as_bytes()), TEST_UBER_ABI, false),
            ("glyph_compact_lcd", "GLYPH_COMPACT_LCD", blake3_hex(format!("enable dual_source_blending;\n{clip}\n{}", wgsl.glyph_compact_lcd).as_bytes()), TEST_COMPACT_ABI, false),
            ("glyph_lcd_atlas", "GLYPH_LCD_ATLAS", blake3_hex(format!("enable dual_source_blending;\n{clip}\n{}", wgsl.glyph_lcd_atlas).as_bytes()), TEST_UBER_ABI, false),
            ("blur_atlas", "BLUR_ATLAS", blake3_hex(wgsl.blur_atlas.as_bytes()), TEST_PASS_ABI, true),
            ("blur_atlas_composite", "BLUR_ATLAS_COMPOSITE", blake3_hex(format!("{clip}\n{}", wgsl.blur_atlas_composite).as_bytes()), TEST_UBER_ABI, true),
            ("glyph_compact_unfaded", "GLYPH_COMPACT_UNFADED", blake3_hex(wgsl.glyph_compact_unfaded.as_bytes()), TEST_COMPACT_ABI, false),
            ("glyph_compact_lcd_unfaded", "GLYPH_COMPACT_LCD_UNFADED", blake3_hex(format!("enable dual_source_blending;\n{}", wgsl.glyph_compact_lcd_unfaded).as_bytes()), TEST_COMPACT_ABI, false),
            ("image_fast", "IMAGE_FAST", blake3_hex(wgsl.image_fast.as_bytes()), TEST_UBER_ABI, false),
            ("backdrop_filter_composite", "BACKDROP_FILTER_COMPOSITE", blake3_hex(format!("{clip}\n// filter").as_bytes()), TEST_PASS_ABI, true),
            ("affine", "AFFINE", blake3_hex(format!("{clip}\n// affine").as_bytes()), TEST_UBER_ABI, true),
            ("layer_mask", "LAYER_MASK", blake3_hex(format!("{clip}\n// mask").as_bytes()), TEST_PASS_ABI, true),
            ("scroll_fade_blur_pass1", "SCROLL_FADE_BLUR_PASS1", blake3_hex(b"// pass1\n// gauss"), TEST_PASS_ABI, true),
            ("scroll_fade_blur_composite", "SCROLL_FADE_BLUR_COMPOSITE", blake3_hex(format!("{clip}\n// comp\n// gauss").as_bytes()), TEST_PASS_ABI, true),
            ("drop_shadow_alpha_blur", "DROP_SHADOW_ALPHA_BLUR", blake3_hex(b"// ds_blur"), TEST_PASS_ABI, true),
            ("drop_shadow_composite", "DROP_SHADOW_COMPOSITE", blake3_hex(format!("{clip}\n// ds_comp").as_bytes()), TEST_PASS_ABI, true),
            ("cutout", "CUTOUT", blake3_hex(format!("{clip}\n// cutout").as_bytes()), TEST_PASS_ABI, true),
            ("motion_blur", "MOTION_BLUR", blake3_hex(format!("{clip}\n// motion_blur").as_bytes()), TEST_PASS_ABI, true),
        ];
        for (stem, ident, wgsl_h, abi, is_fx) in paired_and_inline {
            tree.write(&format!("shaders/dxbc/{stem}.vs.dxbc"), b"DXBC");
            tree.write(&format!("shaders/dxbc/{stem}.fs.dxbc"), b"DXBC");
            let target = if is_fx { &mut fx_pass_file } else { &mut core_pass_file };
            target.push_str(&format!(
                "pub const {ident}_DXBC_WGSL_BLAKE3: &str = \"{wgsl_h}\";\n\
                 pub const {ident}_DXBC_VS_BLAKE3: &str = \"{blob_hash}\";\n\
                 pub const {ident}_DXBC_FS_BLAKE3: &str = \"{blob_hash}\";\n\
                 pub const {ident}_DXBC_ABI_FNV64: u64 = {abi:#018x};\n"
            ));
        }
        tree.write("shaders/dxbc/glyph_compact_lcd_gray.fs.dxbc", b"DXBC");
        core_pass_file.push_str(&format!(
            "pub const GLYPH_COMPACT_LCD_GRAY_DXBC_WGSL_BLAKE3: &str = \"{glyph_compact_h}\";\n\
             pub const GLYPH_COMPACT_LCD_GRAY_DXBC_VS_BLAKE3: &str = \"{blob_hash}\";\n\
             pub const GLYPH_COMPACT_LCD_GRAY_DXBC_FS_BLAKE3: &str = \"{blob_hash}\";\n\
             pub const GLYPH_COMPACT_LCD_GRAY_DXBC_ABI_FNV64: u64 = {TEST_COMPACT_ABI:#018x};\n"
        ));
        tree.write("src/uber/pass_dxbc_hash.rs", core_pass_file.as_bytes());
        tree.write("src/uber/fx_pass_dxbc_hash.rs", fx_pass_file.as_bytes());
        tree
    }

    fn run_dxbc(root: &Path, expected_abis: &[(&str, u64)]) -> (StaleReport, String) {
        let wgsl = ShaderTexts::load(root, &mut |_| {});
        let uber = wgsl.assemble_uber();
        let pinned_off = parse_pinned_kind_decl(&wgsl.shader);
        validate_pinned_marker(&uber.classic, &uber.windfoil, &pinned_off);
        let mut report = StaleReport::default();
        let decls = check_dxbc(root, &wgsl, &uber, &pinned_off, expected_abis, &mut report, &mut |_| {});
        assert!(decls.contains("PINNED_WGSL_BLAKE3"));
        (report, decls)
    }

    fn run_metallib(
        root: &Path,
        metal_backend: bool,
        wgpu_fallback: bool,
        expected_abis: &[(&str, u64)],
    ) -> (StaleReport, String) {
        let wgsl = ShaderTexts::load(root, &mut |_| {});
        let uber = wgsl.assemble_uber();
        let mut report = StaleReport::default();
        let decls = check_metallib(
            root,
            &uber.classic_hash,
            &uber.windfoil_hash,
            metal_backend,
            wgpu_fallback,
            expected_abis,
            &mut report,
            &mut |_| {},
        );
        (report, decls)
    }

    #[test]
    fn checked_in_tree_has_zero_stale_shaders() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        if !root.join("src/shaders/shader.wgsl").is_file() {
            return;
        }
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        let wf_abi = Some(crate::variant::windfoil_abi_hash());
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let wf_abi: Option<u64> = None;
        let dxbc_abis: Vec<(&str, u64)> = [
            ("GLYPH_COMPACT_DXBC_ABI_FNV64", crate::draw::compact_glyph::glyph_compact_abi_hash()),
            ("BLUR_ATLAS_DXBC_ABI_FNV64", crate::layers::blur_atlas::blur_atlas_abi_hash()),
            ("BACKDROP_FILTER_COMPOSITE_DXBC_ABI_FNV64", crate::backdrop_blur::filter::backdrop_filter_composite_abi_hash()),
            ("LAYER_MASK_DXBC_ABI_FNV64", crate::layers::mask::layer_mask_abi_hash()),
            ("SCROLL_FADE_BLUR_PASS1_DXBC_ABI_FNV64", crate::layers::scroll_fade_blur::scroll_fade_blur_pass1_abi_hash()),
            ("SCROLL_FADE_BLUR_COMPOSITE_DXBC_ABI_FNV64", crate::layers::scroll_fade_blur::scroll_fade_blur_composite_abi_hash()),
            ("DROP_SHADOW_ALPHA_BLUR_DXBC_ABI_FNV64", crate::layers::drop_shadow::drop_shadow_alpha_blur_abi_hash()),
            ("DROP_SHADOW_COMPOSITE_DXBC_ABI_FNV64", crate::layers::drop_shadow::drop_shadow_composite_abi_hash()),
            ("CUTOUT_DXBC_ABI_FNV64", crate::layers::cutout::cutout_abi_hash()),
            ("MOTION_BLUR_DXBC_ABI_FNV64", crate::layers::motion_blur::motion_blur_abi_hash()),
        ]
        .into_iter()
        .chain(wf_abi.map(|abi| ("UBER_DXBC_ABI_FNV64", abi)))
        .collect();
        let metal_abis: Vec<(&str, u64)> = [("UBER_ABI_FNV64", crate::metallib::uber_abi_hash())]
            .into_iter()
            .chain(wf_abi.map(|abi| ("WINDFOIL_ABI_FNV64", abi)))
            .collect();

        let (dxbc_report, _) = run_dxbc(root, &dxbc_abis);
        assert!(
            dxbc_report.messages.is_empty(),
            "checked-in DX12 shaders should be fresh: {:#?}",
            dxbc_report.messages
        );
        let (metal_report, _) = run_metallib(root, true, true, &metal_abis);
        assert!(
            metal_report.messages.is_empty(),
            "checked-in Metal shaders should be fresh: {:#?}",
            metal_report.messages
        );
    }

    #[test]
    fn synthetic_perturbations_catch_stale_dxbc_and_metallib() {
        let tree = make_fresh_fixture("perturb");
        assert!(run_dxbc(tree.path(), &[]).0.messages.is_empty());
        assert!(run_metallib(tree.path(), true, true, &[]).0.messages.is_empty());

        tree.write("src/layers/affine.rs", b"pub const WGSL: &str = r#\"// affine v2\"#;\n");
        tree.write(
            "src/layers/scroll_fade_blur/wgsl.rs",
            b"const PROGRESSIVE_GAUSSIAN_WGSL: &str = r#\"// gauss\"#;\n\
              const BLUR_PASS_BODY_WGSL: &str = r#\"// pass1 v2\"#;\n\
              const COMPOSITE_BODY_WGSL: &str = r#\"// comp\"#;\n",
        );
        tree.write("src/shaders/surface_alpha.wgsl", b"// surface_alpha v2");
        tree.write("src/shaders/backdrop_blur.wgsl", b"// backdrop_blur v2");
        tree.write("src/shaders/rect_fast.wgsl", b"// rect_fast v2");
        let orig_pinned = std::fs::read_to_string(tree.path().join("src/uber/dxbc_pinned_hash.rs")).unwrap();
        let bad_pinned = orig_pinned.replacen("UBER_DXBC_PINNED_WGSL_BLAKE3: [&str; 7] = [\"", "UBER_DXBC_PINNED_WGSL_BLAKE3: [&str; 7] = [\"stale_", 1);
        tree.write("src/uber/dxbc_pinned_hash.rs", bad_pinned.as_bytes());
        let (dxbc_stale, _) = run_dxbc(tree.path(), &[]);
        assert!(dxbc_stale.messages.iter().any(|m| m.contains("affine") && m.contains("/fx_pass_dxbc_hash.rs")));
        assert!(dxbc_stale.messages.iter().any(|m| m.contains("scroll_fade_blur_pass1") && m.contains("/fx_pass_dxbc_hash.rs")));
        assert!(dxbc_stale.messages.iter().any(|m| m.contains("backdrop_blur") && m.contains("/fx_pass_dxbc_hash.rs")));
        assert!(dxbc_stale.messages.iter().any(|m| m.contains("alpha") && m.contains("/pass_dxbc_hash.rs")));
        assert!(dxbc_stale.messages.iter().any(|m| m.contains("rect_fast") && m.contains("/pass_dxbc_hash.rs")));
        assert!(dxbc_stale.messages.iter().any(|m| m.contains("k0")));
    }

    #[test]
    fn synthetic_layout_abi_mismatch_is_caught() {
        let tree = make_fresh_fixture("abi");
        let wrong_abi = 0xdead_beef_cafe_babe;

        // Live layout change (expected ABI differs from recorded hash) fails both DXBC and Metal.
        let (dxbc_uber_abi, _) = run_dxbc(tree.path(), &[("UBER_DXBC_ABI_FNV64", wrong_abi)]);
        assert!(dxbc_uber_abi.messages.iter().any(|m| m.contains("UBER_DXBC_ABI_FNV64")));

        let (dxbc_pass_abi, _) = run_dxbc(tree.path(), &[("BLUR_ATLAS_DXBC_ABI_FNV64", wrong_abi)]);
        assert!(dxbc_pass_abi.messages.iter().any(|m| m.contains("blur_atlas")));

        let (metal_abi, _) = run_metallib(tree.path(), true, true, &[("UBER_ABI_FNV64", wrong_abi), ("WINDFOIL_ABI_FNV64", wrong_abi)]);
        assert!(metal_abi.messages.iter().any(|m| m.contains("UBER_ABI_FNV64")));
        assert!(metal_abi.messages.iter().any(|m| m.contains("WINDFOIL_ABI_FNV64")));

        // Zeroed recorded ABI or shared-layout drift is caught in both core and FX tables.
        let orig_pass = std::fs::read_to_string(tree.path().join("src/uber/pass_dxbc_hash.rs")).unwrap();
        let bad_pass = orig_pass.replace(
            &format!("RECT_FAST_DXBC_ABI_FNV64: u64 = {TEST_UBER_ABI:#018x}"),
            "RECT_FAST_DXBC_ABI_FNV64: u64 = 0x0000000000000000",
        );
        tree.write("src/uber/pass_dxbc_hash.rs", bad_pass.as_bytes());
        let orig_fx = std::fs::read_to_string(tree.path().join("src/uber/fx_pass_dxbc_hash.rs")).unwrap();
        let bad_fx = orig_fx
            .replace(
                &format!("BLUR_ATLAS_DXBC_ABI_FNV64: u64 = {TEST_PASS_ABI:#018x}"),
                "BLUR_ATLAS_DXBC_ABI_FNV64: u64 = 0x0000000000000000",
            )
            .replace(
                &format!("AFFINE_DXBC_ABI_FNV64: u64 = {TEST_UBER_ABI:#018x}"),
                "AFFINE_DXBC_ABI_FNV64: u64 = 0x0000000000000000",
            );
        tree.write("src/uber/fx_pass_dxbc_hash.rs", bad_fx.as_bytes());
        let (zero_report, _) = run_dxbc(tree.path(), &[]);
        assert!(zero_report.messages.iter().any(|m| m.contains("rect_fast") && m.contains("/pass_dxbc_hash.rs")));
        assert!(zero_report.messages.iter().any(|m| m.contains("blur_atlas") && m.contains("/fx_pass_dxbc_hash.rs")));
        assert!(zero_report.messages.iter().any(|m| m.contains("affine") && m.contains("/fx_pass_dxbc_hash.rs")));
    }

    #[test]
    fn pass_hash_partition_catches_duplicates_and_misplaced_consts() {
        let tree = make_fresh_fixture("partition");
        let mut clean = StaleReport::default();
        super::super::dxbc_freshness::check_pass_hash_tables_partition(
            tree.path(),
            &mut clean,
            &mut |_| {},
        );
        assert!(clean.messages.is_empty(), "fresh partition should pass: {:#?}", clean.messages);

        let fx_orig = std::fs::read_to_string(tree.path().join("src/uber/fx_pass_dxbc_hash.rs")).unwrap();
        let dup_line = "pub const ALPHA_DXBC_WGSL_BLAKE3: &str = \"0\";\n";
        tree.write("src/uber/fx_pass_dxbc_hash.rs", format!("{fx_orig}{dup_line}").as_bytes());
        let mut dup_report = StaleReport::default();
        super::super::dxbc_freshness::check_pass_hash_tables_partition(
            tree.path(),
            &mut dup_report,
            &mut |_| {},
        );
        assert!(dup_report.messages.iter().any(|m| m.contains("ALPHA_DXBC_WGSL_BLAKE3") && m.contains("duplicated")));
        assert!(dup_report.messages.iter().any(|m| m.contains("fx_pass_dxbc_hash.rs") && m.contains("unexpected")));

        let without_layer_blur: String = fx_orig
            .lines()
            .filter(|l| !l.contains("LAYER_BLUR_DXBC_WGSL_BLAKE3"))
            .map(|l| format!("{l}\n"))
            .collect();
        tree.write("src/uber/fx_pass_dxbc_hash.rs", without_layer_blur.as_bytes());
        let mut missing_report = StaleReport::default();
        super::super::dxbc_freshness::check_pass_hash_tables_partition(
            tree.path(),
            &mut missing_report,
            &mut |_| {},
        );
        assert!(missing_report.messages.iter().any(|m| {
            m.contains("fx_pass_dxbc_hash.rs")
                && m.contains("missing")
                && m.contains("LAYER_BLUR_DXBC_WGSL_BLAKE3")
        }));
    }

    #[test]
    fn missing_blobs_emit_empty_slices_instead_of_include_bytes() {
        let tree = make_fresh_fixture("missing");
        tree.remove("shaders/dxbc/alpha.vs.dxbc");
        tree.remove("shaders/dxbc/layer_blur.fs2.dxbc");
        tree.remove("src/shaders/uber_windfoil_native.metallib");
        let (metal_report, metal_decls) = run_metallib(tree.path(), true, false, &[]);
        assert!(metal_report.messages.iter().any(|m| m.contains("uber_windfoil_native.metallib")));
        assert!(metal_decls.contains("UBER_WINDFOIL_NATIVE_METALLIB_BYTES: &[u8] = b\"\";"));
    }
}