use std::sync::Arc;

use rune_font::{F2Dot14, FontRef};

use super::{
    FontSet, SvgFontData, TextCompileScratch, is_generic_family, normalized_weight_coords,
    shape_run_to_path,
};
use crate::{SvgOptions, render_svg_rgba};

fn load_repo_font(rel: &str) -> Option<Vec<u8>> {
    let path = format!("{}/{rel}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(path).ok()
}

fn count_opaque_red(rgba: &[u8]) -> usize {
    rgba.chunks_exact(4)
        .filter(|px| px[0] >= 200 && px[1] <= 30 && px[2] <= 30 && px[3] == 255)
        .count()
}

#[test]
fn generic_families_include_ui_variants() {
    for family in [
        "serif",
        "sans-serif",
        "monospace",
        "cursive",
        "fantasy",
        "system-ui",
        "ui-sans-serif",
        "ui-serif",
        "ui-monospace",
        "ui-rounded",
        "UI-Monospace",
        "UI-SANS-SERIF",
    ] {
        assert!(
            is_generic_family(family),
            "expected `{family}` to be treated as a generic CSS font family"
        );
    }
    assert!(!is_generic_family("Inter"));
    assert!(!is_generic_family("IBM Plex Mono"));
}

#[test]
fn monospace_prefers_fixed_pitch_face_and_falls_back_otherwise() {
    let Some(inter) = load_repo_font("../rune-text-fonts/assets/Inter-Regular.ttf") else {
        return;
    };
    let Some(mono) = load_repo_font("../rune-text-fonts/assets/IBMPlexMono-Regular.ttf") else {
        return;
    };

    let mut both = FontSet::new();
    both.add_font_bytes(inter.clone()).expect("load Inter");
    both.add_font_bytes(mono).expect("load IBM Plex Mono");
    both.set_fallback_family("Inter");

    let mono_face = both
        .select_face("monospace", 400, false)
        .expect("monospace");
    assert!(
        mono_face.is_fixed_pitch,
        "monospace should prefer fixed-pitch face"
    );

    let ui_mono_face = both
        .select_face("UnknownMono, ui-monospace", 400, false)
        .expect("ui-monospace");
    assert!(
        ui_mono_face.is_fixed_pitch,
        "ui-monospace should prefer fixed-pitch face"
    );

    for generic in ["ui-sans-serif", "ui-serif", "ui-rounded"] {
        let face = both
            .select_face(generic, 400, false)
            .expect("ui generic fallback");
        assert!(
            !face.is_fixed_pitch,
            "`{generic}` should resolve to the proportional fallback family"
        );
    }

    // Without any fixed-pitch face, monospace falls back to the regular fallback family.
    let mut proportional_only = FontSet::new();
    proportional_only.add_font_bytes(inter).expect("load Inter");
    proportional_only.set_fallback_family("Inter");
    let fb = proportional_only
        .select_face("monospace", 400, false)
        .expect("fallback face");
    assert!(!fb.is_fixed_pitch);
}

#[test]
fn variable_font_wght_normalizes_and_renders_bolder_weight() {
    let Some(var_bytes) = load_repo_font("../../themes/opencode/assets/fonts/InterVariable.ttf")
    else {
        return;
    };
    let font = FontRef::from_index(&var_bytes, 0).expect("parse InterVariable");

    let mut inline = [F2Dot14::ZERO; 8];
    let mut heap = Vec::new();
    assert!(
        normalized_weight_coords(&font, 400, &mut inline, &mut heap).is_empty(),
        "default weight 400 should take the empty-coords fast path"
    );

    let bold_coords = normalized_weight_coords(&font, 700, &mut inline, &mut heap);
    assert_eq!(bold_coords.len(), 2, "InterVariable exposes opsz + wght");
    assert_eq!(bold_coords[0], F2Dot14::ZERO, "opsz stays at default");
    assert!(
        bold_coords[1].0 > 0,
        "wght 700 normalizes above default 400"
    );

    let mut set = FontSet::new();
    set.add_font_bytes(var_bytes).expect("load InterVariable");
    set.set_fallback_family("Inter");
    let face = set.select_face("Inter", 700, false).expect("Inter face");

    let mut scratch = TextCompileScratch::new();
    let (path_400, adv_400, _, _) =
        shape_run_to_path(face, "HM", 64.0, 400, 0.0, 4.0, 56.0, &mut scratch).expect("shape 400");
    let (path_700, adv_700, _, _) =
        shape_run_to_path(face, "HM", 64.0, 700, 0.0, 4.0, 56.0, &mut scratch).expect("shape 700");
    assert!(path_400.is_some() && path_700.is_some());
    assert!(
        adv_400 > 0.0 && adv_700 > 0.0 && adv_700 >= adv_400,
        "expected positive variable advances with bold ({adv_700}) >= regular ({adv_400})"
    );

    let mut opts = SvgOptions::default();
    opts.fonts = Some(Arc::new(set));
    let svg_400 = br##"<svg xmlns="http://www.w3.org/2000/svg" width="128" height="80">
        <text x="8" y="64" font-family="Inter" font-weight="400" font-size="64" fill="#ff0000">HM</text>
    </svg>"##;
    let svg_700 = br##"<svg xmlns="http://www.w3.org/2000/svg" width="128" height="80">
        <text x="8" y="64" font-family="Inter" font-weight="700" font-size="64" fill="#ff0000">HM</text>
    </svg>"##;
    let (_, _, _, rgba_400) = render_svg_rgba(svg_400, 128, &opts).expect("render 400");
    let (_, _, _, rgba_700) = render_svg_rgba(svg_700, 128, &opts).expect("render 700");
    let ink_400 = count_opaque_red(&rgba_400);
    let ink_700 = count_opaque_red(&rgba_700);
    assert!(
        ink_700 > ink_400 && ink_400 > 0,
        "expected bold variable weight ink ({ink_700}) > regular ({ink_400}) > 0"
    );

    if let Some(static_bytes) = load_repo_font("../rune-text-fonts/assets/Inter-Regular.ttf") {
        let static_font = FontRef::from_index(&static_bytes, 0).expect("parse static Inter");
        assert!(
            normalized_weight_coords(&static_font, 700, &mut inline, &mut heap).is_empty(),
            "static fonts have no variation coordinates"
        );
    }
}

#[test]
fn add_static_font_bytes_borrows_slice_without_copying() {
    let mut set = FontSet::new();
    assert!(set.add_static_font_bytes(b"").is_err());
    assert!(set.add_static_font_bytes(b"not-a-font").is_err());
    assert!(set.is_empty());

    let Some(inter) = load_repo_font("../rune-text-fonts/assets/Inter-Regular.ttf") else {
        return;
    };
    let static_bytes: &'static [u8] = Box::leak(inter.into_boxed_slice());
    set.add_static_font_bytes(static_bytes)
        .expect("load static Inter");
    let face = set.select_face("Inter", 400, false).expect("Inter face");
    assert!(matches!(face.data, SvgFontData::Static(_)));
    assert!(std::ptr::eq(face.data.as_slice(), static_bytes));

    let mut scratch = TextCompileScratch::new();
    let (path, advance, _, _) =
        shape_run_to_path(face, "Hi", 32.0, 400, 0.0, 0.0, 24.0, &mut scratch)
            .expect("shape static Inter");
    assert!(path.is_some() && advance > 0.0);
}
