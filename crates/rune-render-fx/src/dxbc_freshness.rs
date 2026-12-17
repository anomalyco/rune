//! Build-time freshness checker verifying ALL 161 source-derived DXBC stage keys across
//! `rune-gpu` (`builtin_flat_dx12.dxbc` + `uber_dx12.dxbc` + `effects_dx12.dxbc`), `rune-fx` (`fx_dx12.dxbc`),
//! `rune-light` (`light_dx12.dxbc`), `rune-media-surface` (`surface_dx12.dxbc`), and `rune-media-av` (`grade_dx12.dxbc`),
//! plus disjoint core-vs-FX partition validation for `src/uber/pass_dxbc_hash.rs` and
//! `src/uber/fx_pass_dxbc_hash.rs`.

use std::collections::BTreeSet;
use std::path::Path;

use rune_render_core::precompiled_check::{self, ShaderTexts, StaleReport, UberShaders};
use crate::fx_precompiled_check::FxShaderTexts;
use crate::{
    check_dxbc_keys, extract_escaped_const, gi_section, glass_section, parse_spv_table_keys,
    read_lf_rel,
};

/// Extracts `@vertex` / `@fragment` / `@compute` entry point names directly from WGSL source.
fn wgsl_entry_points(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = src.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            let mut depth = 1u32;
            while i + 1 < bytes.len() && depth > 0 {
                if bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        if bytes[i] == b'@'
            && (src[i..].starts_with("@vertex")
                || src[i..].starts_with("@fragment")
                || src[i..].starts_with("@compute"))
        {
            let rest = &src[i..];
            if let Some(fn_pos) = rest.find("fn ") {
                let after = rest[fn_pos + 3..].trim_start();
                let name_len = after
                    .bytes()
                    .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
                    .count();
                if name_len > 0 {
                    out.push(after[..name_len].to_owned());
                    i += fn_pos + 3 + name_len;
                    continue;
                }
            }
        }
        i += 1;
    }
    out
}

fn check_source_entries(
    label: &str,
    table_keys: &BTreeSet<String>,
    sources: &[(&str, &str, &[&str])],
    report: &mut StaleReport,
) -> usize {
    let mut expected = Vec::new();
    for &(name, wgsl_src, variant_suffixes) in sources {
        let short_h = precompiled_check::blake3_hex(wgsl_src.as_bytes())[..32].to_owned();
        let eps = wgsl_entry_points(wgsl_src);
        for ep in &eps {
            expected.push((name, format!("{short_h}:{ep}")));
            for &suffix in variant_suffixes {
                expected.push((name, format!("{short_h}|{suffix}:{ep}")));
            }
        }
    }
    let count = expected.len();
    check_dxbc_keys(label, table_keys, &expected, report);
    count
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn check_all_dxbc_keys(
    core_root: &Path,
    root: &Path,
    wgsl: &ShaderTexts,
    fx_wgsl: &FxShaderTexts,
    uber: &UberShaders,
    dual_wgsl: &str,
    pinned_off: &str,
    report: &mut StaleReport,
    on_path: &mut dyn FnMut(&str),
) {
    let pin = |base: &str, kind: u32| {
        base.replacen(pinned_off, &format!("const PINNED_KIND: f32 = {kind}.0;"), 1)
    };
    let mut checked = 0usize;

    if root.join("../rune-gpu").is_dir() {
        let tbl = read_lf_rel(root, "../rune-gpu/src/builtin_dxbc/table.rs", on_path);
        let flat_k = parse_spv_table_keys(&tbl, "const FLAT_ENTRIES:");
        let uber_k = parse_spv_table_keys(&tbl, "const UBER_ENTRIES:");
        let eff_k = parse_spv_table_keys(&tbl, "const EFFECTS_ENTRIES:");
        let gc = format!("{}\n{}", wgsl.clip, wgsl.glyph_compact);
        let gcl = format!("enable dual_source_blending;\n{}\n{}", wgsl.clip, wgsl.glyph_compact_lcd);
        let gclu = format!("enable dual_source_blending;\n{}", wgsl.glyph_compact_lcd_unfaded);
        let gla = format!("enable dual_source_blending;\n{}\n{}", wgsl.clip, wgsl.glyph_lcd_atlas);
        let (p0, p1, pw2, pw6, p2, p7, p8) = (
            pin(&uber.classic, 0),
            pin(&uber.classic, 1),
            pin(&uber.windfoil, 2),
            pin(&uber.windfoil, 6),
            pin(&uber.classic, 2),
            pin(&uber.classic, 7),
            pin(&uber.classic, 8),
        );
        let damaged_rs = read_lf_rel(core_root, "src/damaged.rs", on_path);
        let pass_blit_rs = read_lf_rel(core_root, "src/pass/blit.rs", on_path);
        let ret_rs = read_lf_rel(core_root, "src/damaged/retained/blit.rs", on_path);
        let csd_rs = read_lf_rel(core_root, "src/csd_corners.rs", on_path);
        let csd = csd_rs
            .split_once("Some(\"rounded corners\"),\n                            r#\"")
            .and_then(|(_, r)| r.split_once("\"#"))
            .map_or("", |(b, _)| b);
        checked += check_source_entries(
            "flat",
            &flat_k,
            &[
                ("glyph_compact_unfaded", &wgsl.glyph_compact_unfaded, &[]),
                ("rect_fast", &wgsl.rect_fast, &[]),
            ],
            report,
        );
        checked += check_source_entries(
            "uber",
            &uber_k,
            &[
                ("uber (classic)", &uber.classic, &[]),
                ("uber (windfoil)", &uber.windfoil, &[]),
                ("uber (dual)", dual_wgsl, &[]),
                ("glyph_compact", &gc, &[]),
                ("glyph_compact_lcd", &gcl, &[]),
                ("glyph_compact_lcd_unfaded", &gclu, &[]),
                ("glyph_lcd_atlas", &gla, &[]),
                ("image_fast", &wgsl.image_fast, &[]),
                ("rect_opaque", &wgsl.rect_opaque, &[]),
                ("pin_c0", &p0, &[]),
                ("pin_c1", &p1, &[]),
                ("pin_w2", &pw2, &[]),
                ("pin_w6", &pw6, &[]),
                ("pin_c2", &p2, &[]),
                ("pin_c7", &p7, &[]),
                ("pin_c8", &p8, &[]),
                ("damage_blit", precompiled_check::extract_const(&damaged_rs, "BLIT_WGSL"), &[]),
                (
                    "backdrop_blit",
                    precompiled_check::extract_const(&pass_blit_rs, "BACKDROP_BLIT_WGSL"),
                    &[],
                ),
                ("damage_clear", precompiled_check::extract_const(&ret_rs, "CLEAR_WGSL"), &[]),
                ("csd_corners", csd, &[]),
                ("surface_alpha", &wgsl.surface_alpha, &[]),
            ],
            report,
        );

        let filter_rs = read_lf_rel(root, "src/backdrop_blur/filter.rs", on_path);
        let affine_rs = read_lf_rel(root, "src/layers/affine.rs", on_path);
        let mask_rs = read_lf_rel(root, "src/layers/mask.rs", on_path);
        let sfb_rs = read_lf_rel(root, "src/layers/scroll_fade_blur/wgsl.rs", on_path);
        let ds_rs = read_lf_rel(root, "src/layers/drop_shadow/wgsl.rs", on_path);
        let cutout_rs = read_lf_rel(root, "src/layers/cutout/wgsl.rs", on_path);
        let mb_rs = read_lf_rel(root, "src/layers/motion_blur/wgsl.rs", on_path);
        let mip_rs = read_lf_rel(root, "../rune-gpu/src/mipmap.rs", on_path);
        let sfb_g = precompiled_check::extract_const(&sfb_rs, "PROGRESSIVE_GAUSSIAN_WGSL");
        let bc = format!("{}\n{}", wgsl.clip, fx_wgsl.backdrop_composite);
        let bf = format!(
            "{}\n{}",
            wgsl.clip,
            precompiled_check::extract_const(&filter_rs, "FILTER_COMPOSITE_WGSL")
        );
        let bac = format!("{}\n{}", wgsl.clip, fx_wgsl.blur_atlas_composite);
        let dsc = format!(
            "{}\n{}",
            wgsl.clip,
            precompiled_check::extract_const(&ds_rs, "COMPOSITE_WGSL")
        );
        let sfb1 =
            format!("{}\n{sfb_g}", precompiled_check::extract_const(&sfb_rs, "BLUR_PASS_BODY_WGSL"));
        let sfbc = format!(
            "{}\n{}\n{sfb_g}",
            wgsl.clip,
            precompiled_check::extract_const(&sfb_rs, "COMPOSITE_BODY_WGSL")
        );
        let mk = format!("{}\n{}", wgsl.clip, precompiled_check::extract_const(&mask_rs, "WGSL"));
        let af = format!("{}\n{}", wgsl.clip, precompiled_check::extract_const(&affine_rs, "WGSL"));
        let cu = format!("{}\n{}", wgsl.clip, precompiled_check::extract_const(&cutout_rs, "WGSL"));
        let mb = format!("{}\n{}", wgsl.clip, precompiled_check::extract_const(&mb_rs, "WGSL"));
        let lb_vars: &[&str] = &[
            "ADDITIVE=0,MODE=0",
            "ADDITIVE=1,MODE=0",
            "ADDITIVE=0,MODE=2",
            "ADDITIVE=1,MODE=2",
            "ADDITIVE=0,MODE=3",
        ];
        let mut eff_srcs: Vec<(&str, &str, &[&str])> = vec![
            ("backdrop_blur", &fx_wgsl.backdrop_blur, &[]),
            ("backdrop_composite", &bc, &[]),
            ("backdrop_blur_filter", &bf, &[]),
            ("layer_blur", &fx_wgsl.layer_blur, lb_vars),
            ("blur_atlas", &fx_wgsl.blur_atlas, &[]),
            ("blur_atlas_composite", &bac, &[]),
            ("drop_shadow_blur", precompiled_check::extract_const(&ds_rs, "ALPHA_BLUR_WGSL"), &[]),
            ("drop_shadow_composite", &dsc, &[]),
            ("scroll_fade_blur_pass1", &sfb1, &[]),
            ("scroll_fade_blur_composite", &sfbc, &[]),
            ("mask", &mk, &[]),
            ("affine", &af, &[]),
            ("cutout", &cu, &[]),
            ("motion_blur", &mb, &[]),
            ("mipmap", precompiled_check::extract_const(&mip_rs, "DOWNSAMPLE_WGSL"), &[]),
        ];
        let (hdr_rs, vd_rs);
        if root.join("../rune-devtools/src/tooling/headless/hdr_encode.rs").is_file() {
            hdr_rs = read_lf_rel(root, "../rune-devtools/src/tooling/headless/hdr_encode.rs", on_path);
            vd_rs = read_lf_rel(root, "../rune-devtools/src/tooling/virtual_desktop/composite.rs", on_path);
            eff_srcs.push(("hdr_encode", precompiled_check::extract_const(&hdr_rs, "WGSL"), &[]));
            eff_srcs.push(("virtual_desktop", precompiled_check::extract_const(&vd_rs, "SHADER"), &[]));
        }
        checked += check_source_entries("effects", &eff_k, &eff_srcs, report);
    }

    if root.join("../rune-fx").is_dir() {
        let tbl = read_lf_rel(root, "../rune-fx/src/dxbc_table.rs", on_path);
        let keys = parse_spv_table_keys(&tbl, "const ENTRIES:");
        let common = read_lf_rel(root, "../rune-fx/src/shaders/common.wgsl", on_path);
        let mut joined: Vec<(&str, String)> = Vec::with_capacity(11);
        for n in ["glow", "pulse", "electric", "fire", "distort", "motion", "extras", "fill"] {
            let body = read_lf_rel(root, &format!("../rune-fx/src/shaders/{n}.wgsl"), on_path);
            joined.push((n, format!("{}\n{common}\n{body}", wgsl.clip)));
        }
        for n in ["mip", "blur", "firesim"] {
            let body = read_lf_rel(root, &format!("../rune-fx/src/shaders/{n}.wgsl"), on_path);
            joined.push((n, body));
        }
        let refs: Vec<(&str, &str, &[&str])> =
            joined.iter().map(|(n, s)| (*n, s.as_str(), &[][..])).collect();
        checked += check_source_entries("rune-fx", &keys, &refs, report);
    }

    if root.join("../rune-light").is_dir() {
        let tbl = read_lf_rel(root, "../rune-light/src/dxbc_table.rs", on_path);
        let keys = parse_spv_table_keys(&tbl, "const ENTRIES:");
        let lc = read_lf_rel(root, "../rune-light/src/shaders/common.wgsl", on_path);
        let gi = read_lf_rel(root, "../rune-light/src/shaders/gi.wgsl", on_path);
        let gl = read_lf_rel(root, "../rune-light/src/shaders/glass.wgsl", on_path);
        let joined = [
            ("gbuffer", format!("{lc}\n{}", read_lf_rel(root, "../rune-light/src/shaders/gbuffer.wgsl", on_path))),
            ("field", format!("{lc}\n{}", read_lf_rel(root, "../rune-light/src/shaders/field.wgsl", on_path))),
            ("shadow", format!("{lc}\n{}", read_lf_rel(root, "../rune-light/src/shaders/shadow.wgsl", on_path))),
            ("gi_scene", format!("{lc}\n{}", gi_section(&gi, "scene"))),
            ("gi_cascades", format!("{lc}\n{}", gi_section(&gi, "cascades"))),
            ("gi_fluence", format!("{lc}\n{}", gi_section(&gi, "fluence"))),
            ("composite", format!("{lc}\n{}", read_lf_rel(root, "../rune-light/src/shaders/composite.wgsl", on_path))),
            ("noop", format!("{lc}\n@compute @workgroup_size(1) fn noop() {{}}")),
            ("glass_pyr", glass_section(&gl, "pyramid")),
            ("glass", glass_section(&gl, "glass")),
        ];
        let refs: Vec<(&str, &str, &[&str])> =
            joined.iter().map(|(n, s)| (*n, s.as_str(), &[][..])).collect();
        checked += check_source_entries("rune-light", &keys, &refs, report);
    }

    if root.join("../rune-media-surface").is_dir() {
        let surface_tbl = read_lf_rel(root, "../rune-media-surface/src/dxbc_table.rs", on_path);
        let surface_keys = parse_spv_table_keys(&surface_tbl, "const ENTRIES:");
        let dmabuf_rs = read_lf_rel(root, "../rune-media-surface/src/native_surface/dmabuf_format.rs", on_path);
        let surface_joined = [
            ("video", read_lf_rel(root, "../rune-media-surface/src/native_surface/video.wgsl", on_path)),
            ("dmabuf_alpha", extract_escaped_const(&dmabuf_rs, "pub(crate) const ALPHA_FILL_WGSL: &str = \"")),
            ("dmabuf_swap", extract_escaped_const(&dmabuf_rs, "pub(crate) const SWAP_RB_WGSL: &str = \"")),
        ];
        let surface_refs: Vec<(&str, &str, &[&str])> =
            surface_joined.iter().map(|(n, s)| (*n, s.as_str(), &[][..])).collect();
        checked += check_source_entries("rune-media-surface", &surface_keys, &surface_refs, report);
    }

    if root.join("../rune-media-av").is_dir() {
        let grade_tbl = read_lf_rel(root, "../rune-media-av/src/grade/dxbc_table.rs", on_path);
        let grade_keys = parse_spv_table_keys(&grade_tbl, "const ENTRIES:");
        let grade_joined = [
            ("grade_single", read_lf_rel(root, "../rune-media-av/src/grade/pass_single.wgsl", on_path)),
            ("grade_lut", read_lf_rel(root, "../rune-media-av/src/grade/pass_lut.wgsl", on_path)),
            ("grade_dual", read_lf_rel(root, "../rune-media-av/src/grade/pass_dual.wgsl", on_path)),
            ("grade_external", read_lf_rel(root, "../rune-media-av/src/grade/pass_external.wgsl", on_path)),
        ];
        let grade_refs: Vec<(&str, &str, &[&str])> =
            grade_joined.iter().map(|(n, s)| (*n, s.as_str(), &[][..])).collect();
        checked += check_source_entries("rune-media-av", &grade_keys, &grade_refs, report);
    }

    if root.join("../rune-devtools/src/tooling/headless/hdr_encode.rs").is_file()
        && root.join("../rune-fx").is_dir()
        && root.join("../rune-light").is_dir()
        && root.join("../rune-media-surface").is_dir()
        && root.join("../rune-media-av").is_dir()
        && checked != 161
    {
        report.messages.push(format!(
            "DXBC freshness check verified {checked} stage entries, expected all 161"
        ));
    }
}

const CORE_STANDALONE_PASS_HASH_PREFIXES: &[&str] = &["ALPHA"];
const CORE_PAIRED_PASS_HASH_PREFIXES: &[&str] = &[
    "GLYPH_COMPACT",
    "RECT_OPAQUE",
    "RECT_FAST",
    "GLYPH_COMPACT_LCD",
    "GLYPH_LCD_ATLAS",
    "GLYPH_COMPACT_UNFADED",
    "GLYPH_COMPACT_LCD_UNFADED",
    "GLYPH_COMPACT_LCD_GRAY",
    "IMAGE_FAST",
];
const FX_STANDALONE_PASS_HASH_PREFIXES: &[&str] = &[
    "LAYER_BLUR",
    "BACKDROP_BLUR",
    "BACKDROP_COMPOSITE",
];
const FX_PAIRED_PASS_HASH_PREFIXES: &[&str] = &[
    "BLUR_ATLAS",
    "BLUR_ATLAS_COMPOSITE",
    "BACKDROP_FILTER_COMPOSITE",
    "AFFINE",
    "LAYER_MASK",
    "SCROLL_FADE_BLUR_PASS1",
    "SCROLL_FADE_BLUR_COMPOSITE",
    "DROP_SHADOW_ALPHA_BLUR",
    "DROP_SHADOW_COMPOSITE",
    "CUTOUT",
    "MOTION_BLUR",
];

fn parse_pub_const_names(src: &str, rel: &str, report: &mut StaleReport) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for line in src.lines() {
        let Some(rest) = line.trim_start().strip_prefix("pub const ") else {
            continue;
        };
        if let Some((ident, _)) = rest.split_once(':') {
            let name = ident.trim();
            if !name.is_empty() && !names.insert(name.to_owned()) {
                report.messages.push(format!("{rel} declares duplicate constant `{name}`"));
            }
        }
    }
    names
}

fn expected_pass_hash_names(standalone: &[&str], paired: &[&str]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for prefix in standalone {
        out.insert(format!("{prefix}_DXBC_WGSL_BLAKE3"));
    }
    for prefix in paired {
        out.insert(format!("{prefix}_DXBC_WGSL_BLAKE3"));
        out.insert(format!("{prefix}_DXBC_VS_BLAKE3"));
        out.insert(format!("{prefix}_DXBC_FS_BLAKE3"));
        out.insert(format!("{prefix}_DXBC_ABI_FNV64"));
    }
    out
}

/// Verifies that `src/uber/pass_dxbc_hash.rs` (core passes) and `src/uber/fx_pass_dxbc_hash.rs`
/// (FX passes) form an exact, disjoint partition of the standalone, paired, and inline pass
/// hashes with no duplicates, missing entries, or misplaced constants.
pub(crate) fn check_pass_hash_tables_partition(
    core_root: &Path,
    fx_root: &Path,
    report: &mut StaleReport,
    on_path: &mut dyn FnMut(&str),
) {
    const CORE_REL: &str = "src/uber/pass_dxbc_hash.rs";
    const FX_REL: &str = "src/uber/fx_pass_dxbc_hash.rs";
    let core_src = read_lf_rel(core_root, CORE_REL, on_path);
    let fx_src = read_lf_rel(fx_root, FX_REL, on_path);
    let core_actual = parse_pub_const_names(&core_src, CORE_REL, report);
    let fx_actual = parse_pub_const_names(&fx_src, FX_REL, report);

    for dup in core_actual.intersection(&fx_actual) {
        report.messages.push(format!(
            "Pass DXBC hash constant `{dup}` is duplicated in both {CORE_REL} and {FX_REL}"
        ));
    }

    let core_expected = expected_pass_hash_names(
        CORE_STANDALONE_PASS_HASH_PREFIXES,
        CORE_PAIRED_PASS_HASH_PREFIXES,
    );
    let fx_expected = expected_pass_hash_names(
        FX_STANDALONE_PASS_HASH_PREFIXES,
        FX_PAIRED_PASS_HASH_PREFIXES,
    );
    for (rel, actual, expected) in [
        (CORE_REL, &core_actual, &core_expected),
        (FX_REL, &fx_actual, &fx_expected),
    ] {
        let missing: Vec<&str> = expected.difference(actual).map(String::as_str).collect();
        if !missing.is_empty() {
            report.messages.push(format!("{rel} is missing pass hash constants: {missing:?}"));
        }
        let extra: Vec<&str> = actual.difference(expected).map(String::as_str).collect();
        if !extra.is_empty() {
            report.messages.push(format!("{rel} has unexpected pass hash constants: {extra:?}"));
        }
    }
}