//! Manifest wiring and fallback checks for `rune-font`'s opt-out `autohint`, `tt-hinting`, and
//! `aat` Cargo features (anomalyco/rune#9761).

#[cfg(any(
    not(feature = "tt-hinting"),
    not(feature = "aat"),
    not(all(
        feature = "autohint",
        not(all(target_arch = "wasm32", target_os = "unknown"))
    ))
))]
mod common;

fn line_starting<'a>(manifest: &'a str, prefix: &str, label: &str) -> &'a str {
    manifest
        .lines()
        .find(|line| line.trim_start().starts_with(prefix))
        .unwrap_or_else(|| panic!("missing `{prefix}` in {label}"))
}

fn table_block<'a>(manifest: &'a str, header: &str, label: &str) -> &'a str {
    manifest
        .split(header)
        .nth(1)
        .and_then(|rest| rest.split("\n[").next())
        .unwrap_or_else(|| panic!("missing {header} in {label}"))
}

#[test]
fn font_feature_gates_are_default_on_and_not_implied_by_text_full_or_web_browser() {
    let root = include_str!("../../../Cargo.toml").replace("\r\n", "\n");
    let font = include_str!("../Cargo.toml").replace("\r\n", "\n");
    let text = include_str!("../../rune-text/Cargo.toml").replace("\r\n", "\n");
    let rune = include_str!("../../rune/Cargo.toml").replace("\r\n", "\n");

    let ws_deps = table_block(&root, "[workspace.dependencies]", "Cargo.toml");
    assert_eq!(
        line_starting(ws_deps, "rune-font = ", "Cargo.toml").trim(),
        r#"rune-font = { path = "crates/rune-font", default-features = false }"#,
    );

    let font_features = table_block(&font, "[features]", "crates/rune-font/Cargo.toml");
    let font_default = line_starting(font_features, "default = [", "crates/rune-font/Cargo.toml");
    for feat in ["autohint", "tt-hinting", "aat"] {
        assert!(
            font_default.contains(&format!(r#""{feat}""#)),
            "rune-font default must include `{feat}`: {font_default}"
        );
        assert_eq!(
            line_starting(
                font_features,
                &format!("{feat} = "),
                "crates/rune-font/Cargo.toml"
            )
            .trim(),
            format!("{feat} = []"),
        );
    }

    let text_features = table_block(&text, "[features]", "crates/rune-text/Cargo.toml");
    let text_default = line_starting(text_features, "default = [", "crates/rune-text/Cargo.toml");
    let text_web = line_starting(text_features, "web-browser = [", "crates/rune-text/Cargo.toml");
    let text_full_block = text_features
        .split("text-full = [")
        .nth(1)
        .and_then(|rest| rest.split(']').next())
        .expect("rune-text text-full list");
    for feat in ["aat", "autohint", "tt-hinting"] {
        assert!(
            text_default.contains(&format!(r#""{feat}""#)),
            "rune-text default: {feat}"
        );
        assert!(
            !text_web.contains(&format!(r#""{feat}""#)),
            "rune-text web-browser: {feat}"
        );
        assert!(
            !text_full_block.contains(feat),
            "rune-text text-full must not imply {feat}"
        );
        assert_eq!(
            line_starting(
                text_features,
                &format!("{feat} = "),
                "crates/rune-text/Cargo.toml"
            )
            .trim(),
            format!(r#"{feat} = ["text-full", "rune-font?/{feat}"]"#),
        );
    }

    let rune_features = table_block(&rune, "[features]", "crates/rune/Cargo.toml");
    let rune_default = line_starting(rune_features, "default = [", "crates/rune/Cargo.toml");
    let rune_full = line_starting(rune_features, "text-full = [", "crates/rune/Cargo.toml");
    let rune_web = line_starting(rune_features, "web-browser = [", "crates/rune/Cargo.toml");
    for feat in ["aat", "autohint", "tt-hinting"] {
        assert!(
            rune_default.contains(&format!(r#""{feat}""#)),
            "rune default: {feat}"
        );
        assert!(
            !rune_full.contains(&format!(r#""{feat}""#)),
            "rune text-full: {feat}"
        );
        assert!(
            !rune_web.contains(&format!(r#""{feat}""#)),
            "rune web-browser: {feat}"
        );
        assert_eq!(
            line_starting(rune_features, &format!("{feat} = "), "crates/rune/Cargo.toml").trim(),
            format!(r#"{feat} = ["text-full", "rune-text/{feat}"]"#),
        );
    }
}

#[cfg(any(
    not(feature = "tt-hinting"),
    not(feature = "aat"),
    not(all(
        feature = "autohint",
        not(all(target_arch = "wasm32", target_os = "unknown"))
    ))
))]
fn fixture_sfnt() -> Vec<u8> {
    use rune_font::{SFNT_TRUETYPE, Tag, tags};

    let mut tables = common::base_tables(2, &[('A', 1)], &[500, 500]);
    tables.push((tags::LOCA, vec![0u8; 6]));
    tables.push((tags::GLYF, Vec::new()));
    tables.push((tags::FPGM, vec![0x00]));
    tables.push((Tag::new(*b"morx"), vec![0, 2, 0, 0, 0, 0, 0, 0]));
    common::build_sfnt(SFNT_TRUETYPE, tables)
}

#[cfg(not(feature = "tt-hinting"))]
#[test]
fn disabled_tt_hinting_falls_back_to_unhinted_outlines() {
    use rune_font::{
        FontRef, GlyphId, GlyphScratch, HintInstance, HintMode, outline_glyph_hinted,
        outline_glyph_scaled,
    };

    let bytes = fixture_sfnt();
    let font = FontRef::from_data(&bytes).expect("fixture SFNT");
    let mut scratch = GlyphScratch::new();
    for mode in [HintMode::Vertical, HintMode::Mono, HintMode::SmoothLcd] {
        let inst = HintInstance::new(&font, 16.0, &[], mode).expect("hint instance");
        assert_eq!(inst.mode(), mode);
        assert_eq!(inst.effective_mode(), HintMode::None);
        assert!(!inst.is_enabled());
        assert_eq!(inst.rounded_ppem(), 0);
        assert_eq!(inst.scale(), 0);
        assert_eq!(inst.function_count(), 0);
        let (mut s_hint, mut s_raw) = (common::Sink::default(), common::Sink::default());
        let hinted = outline_glyph_hinted(&font, &inst, GlyphId(1), &mut scratch, &mut s_hint)
            .expect("unhinted fallback");
        let scaled = outline_glyph_scaled(&font, GlyphId(1), &[], 0.016, &mut scratch, &mut s_raw)
            .expect("scaled outline");
        assert_eq!(hinted, scaled);
        assert_eq!(s_hint.cmds, s_raw.cmds);
    }
}

#[cfg(not(all(
    feature = "autohint",
    not(all(target_arch = "wasm32", target_os = "unknown"))
)))]
#[test]
fn disabled_autohint_falls_back_to_unhinted_outlines() {
    use rune_font::{
        AutoHintMetrics, FontRef, GlyphId, GlyphScratch, HintInstance, HintMode, autohint_points,
        outline_glyph_hinted, outline_glyph_scaled,
    };

    let bytes = fixture_sfnt();
    let font = FontRef::from_data(&bytes).expect("fixture SFNT");
    let inst = HintInstance::new(&font, 16.0, &[], HintMode::AutoLight).expect("hint instance");
    assert_eq!(inst.effective_mode(), HintMode::None);
    assert!(!inst.uses_autohint());
    assert!(inst.autohint_metrics().is_none());
    assert!(!inst.is_enabled());

    let metrics = AutoHintMetrics::from_font(&font, 16.0, &[]);
    assert!(metrics.blue_zones().is_empty());
    let mut pts = [(1.0_f32, 2.25_f32)];
    autohint_points(&metrics, &mut pts, &[true], &[(0, 1)]);
    assert_eq!(pts, [(1.0, 2.25)]);

    let mut scratch = GlyphScratch::new();
    let (mut s_hint, mut s_raw) = (common::Sink::default(), common::Sink::default());
    let hinted = outline_glyph_hinted(&font, &inst, GlyphId(1), &mut scratch, &mut s_hint)
        .expect("unhinted fallback");
    let scaled = outline_glyph_scaled(&font, GlyphId(1), &[], 0.016, &mut scratch, &mut s_raw)
        .expect("scaled outline");
    assert_eq!(hinted, scaled);
    assert_eq!(s_hint.cmds, s_raw.cmds);
}

#[cfg(not(feature = "aat"))]
#[test]
fn disabled_aat_skips_morx_kerx_and_trak() {
    use rune_font::{Direction, FontRef, ShapePlan, ShaperData, tags};

    let bytes = fixture_sfnt();
    let font = FontRef::from_data(&bytes).expect("fixture SFNT");
    let data = ShaperData::new(&font);
    assert!(!data.has_morx() && !data.has_kerx() && !data.has_trak());
    let plan =
        ShapePlan::new(&font, tags::LATN, None, Direction::Ltr, &[], &[]).expect("shape plan");
    assert!(!plan.has_morx() && !plan.has_kerx() && !plan.has_trak());
}
