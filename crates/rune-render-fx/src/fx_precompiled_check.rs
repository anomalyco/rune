//! FX-side precompiled DX12 shader and `fx_pass_dxbc_hash.rs` freshness checks (`5` FX `.wgsl`
//! files and `33` FX stage keys in `effects_dx12.dxbc` across `14` passes).

use std::path::Path;

use rune_render_core::precompiled_check::{
    StaleReport, abi_matches, blake3_hex, expected_abi_for, extract_const, read_lf, recorded_in,
};

/// Normalized LF FX WGSL sources embedded by `fx_wgsl_gen.rs.inc`.
pub(crate) struct FxShaderTexts {
    pub layer_blur: String,
    pub blur_atlas: String,
    pub blur_atlas_composite: String,
    pub backdrop_blur: String,
    pub backdrop_composite: String,
}

impl FxShaderTexts {
    pub(crate) fn load(fx_root: &Path, on_path: &mut dyn FnMut(&str)) -> Self {
        Self {
            layer_blur: read_lf(fx_root, "src/shaders/layer_blur.wgsl", on_path),
            blur_atlas: read_lf(fx_root, "src/shaders/blur_atlas.wgsl", on_path),
            blur_atlas_composite: read_lf(fx_root, "src/shaders/blur_atlas_composite.wgsl", on_path),
            backdrop_blur: read_lf(fx_root, "src/shaders/backdrop_blur.wgsl", on_path),
            backdrop_composite: read_lf(fx_root, "src/shaders/backdrop_composite.wgsl", on_path),
        }
    }
}

/// Checks all FX DX12 precompiled shader groups (`src/uber/fx_pass_dxbc_hash.rs`) and returns the
/// `#[cfg(target_os = "windows")]` constant declarations for `fx_wgsl_gen.rs.inc`.
pub(crate) fn check_dxbc_fx(
    fx_root: &Path,
    clip_wgsl: &str,
    fx_wgsl: &FxShaderTexts,
    uber_abi: Option<u64>,
    expected_abis: &[(&str, u64)],
    report: &mut StaleReport,
    on_path: &mut dyn FnMut(&str),
) -> String {
    let mut decls = String::new();
    let fx_pass_hashes = read_lf(fx_root, "src/uber/fx_pass_dxbc_hash.rs", on_path);

    // 1. Standalone FX passes: LAYER_BLUR, BACKDROP_BLUR, BACKDROP_COMPOSITE (bytecode lives in
    //    `rune-gpu` `effects_dx12.dxbc`).
    let layer_blur_h = blake3_hex(fx_wgsl.layer_blur.as_bytes());
    let backdrop_blur_h = blake3_hex(fx_wgsl.backdrop_blur.as_bytes());
    let backdrop_comp_h = blake3_hex(format!("{clip_wgsl}\n{}", fx_wgsl.backdrop_composite).as_bytes());
    let mut stale_fx_standalone = Vec::new();
    for (name, const_name, wgsl_hash) in [
        ("layer_blur", "LAYER_BLUR_DXBC_WGSL_BLAKE3", layer_blur_h.as_str()),
        ("backdrop_blur", "BACKDROP_BLUR_DXBC_WGSL_BLAKE3", backdrop_blur_h.as_str()),
        ("backdrop_composite", "BACKDROP_COMPOSITE_DXBC_WGSL_BLAKE3", backdrop_comp_h.as_str()),
    ] {
        if recorded_in(&fx_pass_hashes, const_name) != wgsl_hash {
            stale_fx_standalone.push(name);
        }
    }
    let lb_short = &layer_blur_h[..32];
    let bb_short = &backdrop_blur_h[..32];
    let bc_short = &backdrop_comp_h[..32];
    decls.push_str(&format!(
        "#[cfg(target_os = \"windows\")]\npub(crate) const LAYER_BLUR_VS_DXBC_KEY: &str = \"{lb_short}:vs\";\n\
         #[cfg(target_os = \"windows\")]\npub(crate) const LAYER_BLUR_FS_DXBC_KEYS: [&str; 5] = [\"{lb_short}|ADDITIVE=0,MODE=0:fs\", \"{lb_short}|ADDITIVE=1,MODE=0:fs\", \"{lb_short}|ADDITIVE=0,MODE=2:fs\", \"{lb_short}|ADDITIVE=1,MODE=2:fs\", \"{lb_short}|ADDITIVE=0,MODE=3:fs\"];\n\
         #[cfg(target_os = \"windows\")]\npub(crate) const BACKDROP_BLUR_DXBC_KEYS: [&str; 3] = [\"{bb_short}:vs\", \"{bb_short}:fs_down\", \"{bb_short}:fs_up\"];\n\
         #[cfg(target_os = \"windows\")]\npub(crate) const BACKDROP_COMPOSITE_DXBC_KEYS: [&str; 2] = [\"{bc_short}:vs\", \"{bc_short}:fs\"];\n",
    ));
    if !stale_fx_standalone.is_empty() {
        report.messages.push(format!(
            "The precompiled DX12 FX standalone passes {stale_fx_standalone:?} are stale against src/uber/fx_pass_dxbc_hash.rs, so Windows falls back to runtime WGSL compilation until `scripts/precompile-dxbc-shaders.ps1` and `src/uber/fx_pass_dxbc_hash.rs` are updated"
        ));
    }

    // 2. Paired FX passes (file-backed WGSL + archive stage keys + ABI hash).
    let pass_abi_ok = |ident: &str, shared_abi: Option<u64>| {
        let name = format!("{ident}_DXBC_ABI_FNV64");
        let exp = expected_abi_for(expected_abis, &name).or(shared_abi);
        abi_matches(&fx_pass_hashes, &name, exp)
    };
    let paired_specs = [
        ("blur_atlas", "BLUR_ATLAS", "vs_blur_atlas", "fs_blur_atlas", blake3_hex(fx_wgsl.blur_atlas.as_bytes()), None),
        ("blur_atlas_composite", "BLUR_ATLAS_COMPOSITE", "vs_blur_atlas_composite", "fs_blur_atlas_composite", blake3_hex(format!("{clip_wgsl}\n{}", fx_wgsl.blur_atlas_composite).as_bytes()), uber_abi),
    ];
    let mut stale_fx_paired = Vec::new();
    for (stem, ident, vs_entry, fs_entry, wgsl_hash, shared_abi) in &paired_specs {
        if recorded_in(&fx_pass_hashes, &format!("{ident}_DXBC_WGSL_BLAKE3")) != wgsl_hash.as_str()
            || recorded_in(&fx_pass_hashes, &format!("{ident}_DXBC_VS_BLAKE3")).is_empty()
            || recorded_in(&fx_pass_hashes, &format!("{ident}_DXBC_FS_BLAKE3")).is_empty()
            || !pass_abi_ok(ident, *shared_abi)
        {
            stale_fx_paired.push(*stem);
        }
        let short = &wgsl_hash[..32];
        decls.push_str(&format!(
            "#[cfg(target_os = \"windows\")]\npub(crate) const {ident}_DXBC_KEYS: [&str; 2] = [\"{short}:{vs_entry}\", \"{short}:{fs_entry}\"];\n\
             #[cfg(target_os = \"windows\")]\npub(crate) const {ident}_WGSL_BLAKE3: &str = \"{wgsl_hash}\";\n"
        ));
    }
    if !stale_fx_paired.is_empty() {
        report.messages.push(format!(
            "The precompiled DX12 FX passes {stale_fx_paired:?} are stale against src/uber/fx_pass_dxbc_hash.rs, so Windows falls back to runtime WGSL compilation until `scripts/precompile-dxbc-shaders.ps1` and `src/uber/fx_pass_dxbc_hash.rs` are updated"
        ));
    }

    // 3. All 9 inline FX passes (each checked against its extracted inline WGSL + VS/FS DXBC + ABI hash).
    let filter_rs = read_lf(fx_root, "src/backdrop_blur/filter.rs", on_path);
    let affine_rs = read_lf(fx_root, "src/layers/affine.rs", on_path);
    let mask_rs = read_lf(fx_root, "src/layers/mask.rs", on_path);
    let sfb_rs = read_lf(fx_root, "src/layers/scroll_fade_blur/wgsl.rs", on_path);
    let ds_rs = read_lf(fx_root, "src/layers/drop_shadow/wgsl.rs", on_path);
    let cutout_rs = read_lf(fx_root, "src/layers/cutout/wgsl.rs", on_path);
    let mb_rs = read_lf(fx_root, "src/layers/motion_blur/wgsl.rs", on_path);
    let sfb_gauss = extract_const(&sfb_rs, "PROGRESSIVE_GAUSSIAN_WGSL");

    let inline_specs = [
        ("backdrop_filter_composite", "BACKDROP_FILTER_COMPOSITE", blake3_hex(format!("{clip_wgsl}\n{}", extract_const(&filter_rs, "FILTER_COMPOSITE_WGSL")).as_bytes()), None),
        ("affine", "AFFINE", blake3_hex(format!("{clip_wgsl}\n{}", extract_const(&affine_rs, "WGSL")).as_bytes()), uber_abi),
        ("layer_mask", "LAYER_MASK", blake3_hex(format!("{clip_wgsl}\n{}", extract_const(&mask_rs, "WGSL")).as_bytes()), None),
        ("scroll_fade_blur_pass1", "SCROLL_FADE_BLUR_PASS1", blake3_hex(format!("{}\n{sfb_gauss}", extract_const(&sfb_rs, "BLUR_PASS_BODY_WGSL")).as_bytes()), None),
        ("scroll_fade_blur_composite", "SCROLL_FADE_BLUR_COMPOSITE", blake3_hex(format!("{clip_wgsl}\n{}\n{sfb_gauss}", extract_const(&sfb_rs, "COMPOSITE_BODY_WGSL")).as_bytes()), None),
        ("drop_shadow_alpha_blur", "DROP_SHADOW_ALPHA_BLUR", blake3_hex(extract_const(&ds_rs, "ALPHA_BLUR_WGSL").as_bytes()), None),
        ("drop_shadow_composite", "DROP_SHADOW_COMPOSITE", blake3_hex(format!("{clip_wgsl}\n{}", extract_const(&ds_rs, "COMPOSITE_WGSL")).as_bytes()), None),
        ("cutout", "CUTOUT", blake3_hex(format!("{clip_wgsl}\n{}", extract_const(&cutout_rs, "WGSL")).as_bytes()), None),
        ("motion_blur", "MOTION_BLUR", blake3_hex(format!("{clip_wgsl}\n{}", extract_const(&mb_rs, "WGSL")).as_bytes()), None),
    ];
    let mut stale_inline = Vec::new();
    for (stem, ident, wgsl_hash, shared_abi) in &inline_specs {
        if recorded_in(&fx_pass_hashes, &format!("{ident}_DXBC_WGSL_BLAKE3")) != wgsl_hash.as_str()
            || recorded_in(&fx_pass_hashes, &format!("{ident}_DXBC_VS_BLAKE3")).is_empty()
            || recorded_in(&fx_pass_hashes, &format!("{ident}_DXBC_FS_BLAKE3")).is_empty()
            || !pass_abi_ok(ident, *shared_abi)
        {
            stale_inline.push(*stem);
        }
        let short = &wgsl_hash[..32];
        decls.push_str(&format!(
            "#[cfg(target_os = \"windows\")]\npub(crate) const {ident}_DXBC_KEYS: [&str; 2] = [\"{short}:vs\", \"{short}:fs\"];\n"
        ));
    }
    if !stale_inline.is_empty() {
        report.messages.push(format!(
            "The precompiled DX12 FX layer passes {stale_inline:?} are stale against src/uber/fx_pass_dxbc_hash.rs, so Windows falls back to runtime WGSL compilation until `scripts/precompile-dxbc-shaders.ps1` and `src/uber/fx_pass_dxbc_hash.rs` are updated"
        ));
    }

    decls
}
