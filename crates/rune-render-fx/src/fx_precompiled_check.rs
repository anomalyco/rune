//! FX-side precompiled DX12 shader and `fx_pass_dxbc_hash.rs` freshness checks (`5` FX `.wgsl`
//! files and `33` FX `.dxbc` stage files across `14` standalone, paired, and inline passes).

use std::path::Path;

use rune_render_core::precompiled_check::{
    StaleReport, abi_matches, blake3_hex, expected_abi_for, extract_const, opt_blob,
    opt_presence_expr, push_dxbc_static, read_lf, recorded_in,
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

    // 1. Standalone FX passes: LAYER_BLUR, BACKDROP_BLUR, BACKDROP_COMPOSITE.
    let layer_blur_h = blake3_hex(fx_wgsl.layer_blur.as_bytes());
    let backdrop_blur_h = blake3_hex(fx_wgsl.backdrop_blur.as_bytes());
    let backdrop_comp_h = blake3_hex(format!("{clip_wgsl}\n{}", fx_wgsl.backdrop_composite).as_bytes());
    let mut stale_fx_standalone = Vec::new();
    let mut collect_blobs = |name: &'static str, const_name: &str, wgsl_hash: &str, blobs: &[(&str, &str)]| {
        let mut all_present = true;
        for &(static_name, blob) in blobs {
            let (ok, expr) = opt_presence_expr(fx_root, blob, on_path);
            all_present &= ok;
            push_dxbc_static(&mut decls, fx_root, blob, static_name, &expr);
        }
        if !all_present || recorded_in(&fx_pass_hashes, const_name) != wgsl_hash {
            stale_fx_standalone.push(name);
        }
    };
    collect_blobs("layer_blur", "LAYER_BLUR_DXBC_WGSL_BLAKE3", &layer_blur_h, &[
        ("LAYER_BLUR_VS_DXBC", "shaders/dxbc/layer_blur.vs.dxbc"),
        ("LAYER_BLUR_FS0_DXBC", "shaders/dxbc/layer_blur.fs0.dxbc"),
        ("LAYER_BLUR_FS1_DXBC", "shaders/dxbc/layer_blur.fs1.dxbc"),
        ("LAYER_BLUR_FS2_DXBC", "shaders/dxbc/layer_blur.fs2.dxbc"),
        ("LAYER_BLUR_FS3_DXBC", "shaders/dxbc/layer_blur.fs3.dxbc"),
        ("LAYER_BLUR_FS4_DXBC", "shaders/dxbc/layer_blur.fs4.dxbc"),
    ]);
    collect_blobs("backdrop_blur", "BACKDROP_BLUR_DXBC_WGSL_BLAKE3", &backdrop_blur_h, &[
        ("BACKDROP_BLUR_VS_DXBC", "shaders/dxbc/backdrop_blur.vs.dxbc"),
        ("BACKDROP_BLUR_FS_DOWN_DXBC", "shaders/dxbc/backdrop_blur.fs_down.dxbc"),
        ("BACKDROP_BLUR_FS_UP_DXBC", "shaders/dxbc/backdrop_blur.fs_up.dxbc"),
    ]);
    collect_blobs("backdrop_composite", "BACKDROP_COMPOSITE_DXBC_WGSL_BLAKE3", &backdrop_comp_h, &[
        ("BACKDROP_COMPOSITE_VS_DXBC", "shaders/dxbc/backdrop_composite.vs.dxbc"),
        ("BACKDROP_COMPOSITE_FS_DXBC", "shaders/dxbc/backdrop_composite.fs.dxbc"),
    ]);
    decls.push_str(
        "#[cfg(target_os = \"windows\")]\npub(crate) const LAYER_BLUR_VS_DXBC_BYTES: &[u8] = &LAYER_BLUR_VS_DXBC;\n\
         #[cfg(target_os = \"windows\")]\npub(crate) const LAYER_BLUR_FS_DXBC_BYTES: [&[u8]; 5] = [&LAYER_BLUR_FS0_DXBC, &LAYER_BLUR_FS1_DXBC, &LAYER_BLUR_FS2_DXBC, &LAYER_BLUR_FS3_DXBC, &LAYER_BLUR_FS4_DXBC];\n\
         #[cfg(target_os = \"windows\")]\npub(crate) const BACKDROP_BLUR_DXBC_BYTES: [&[u8]; 3] = [&BACKDROP_BLUR_VS_DXBC, &BACKDROP_BLUR_FS_DOWN_DXBC, &BACKDROP_BLUR_FS_UP_DXBC];\n\
         #[cfg(target_os = \"windows\")]\npub(crate) const BACKDROP_COMPOSITE_DXBC_BYTES: [&[u8]; 2] = [&BACKDROP_COMPOSITE_VS_DXBC, &BACKDROP_COMPOSITE_FS_DXBC];\n",
    );
    if !stale_fx_standalone.is_empty() {
        report.messages.push(format!(
            "The precompiled DX12 FX standalone passes {stale_fx_standalone:?} are missing or stale against src/uber/fx_pass_dxbc_hash.rs, so Windows falls back to runtime WGSL compilation until `cargo run -p rune --example regen_dxbc` is run on Windows"
        ));
    }

    // 2. Paired FX passes (file-backed WGSL + VS/FS DXBC + ABI hash).
    let pass_abi_ok = |ident: &str, shared_abi: Option<u64>| {
        let name = format!("{ident}_DXBC_ABI_FNV64");
        let exp = expected_abi_for(expected_abis, &name).or(shared_abi);
        abi_matches(&fx_pass_hashes, &name, exp)
    };
    let paired_specs = [
        ("blur_atlas", "BLUR_ATLAS", blake3_hex(fx_wgsl.blur_atlas.as_bytes()), None),
        ("blur_atlas_composite", "BLUR_ATLAS_COMPOSITE", blake3_hex(format!("{clip_wgsl}\n{}", fx_wgsl.blur_atlas_composite).as_bytes()), uber_abi),
    ];
    let mut stale_fx_paired = Vec::new();
    for (stem, ident, wgsl_hash, shared_abi) in &paired_specs {
        let vs_rel = format!("shaders/dxbc/{stem}.vs.dxbc");
        let fs_rel = format!("shaders/dxbc/{stem}.fs.dxbc");
        let (vs_hash, vs_bytes) = opt_blob(fx_root, &vs_rel, on_path);
        let (fs_hash, fs_bytes) = opt_blob(fx_root, &fs_rel, on_path);
        if vs_hash.is_empty()
            || fs_hash.is_empty()
            || recorded_in(&fx_pass_hashes, &format!("{ident}_DXBC_WGSL_BLAKE3")) != wgsl_hash.as_str()
            || recorded_in(&fx_pass_hashes, &format!("{ident}_DXBC_VS_BLAKE3")) != vs_hash
            || recorded_in(&fx_pass_hashes, &format!("{ident}_DXBC_FS_BLAKE3")) != fs_hash
            || !pass_abi_ok(ident, *shared_abi)
        {
            stale_fx_paired.push(*stem);
        }
        push_dxbc_static(&mut decls, fx_root, &vs_rel, &format!("{ident}_VS_DXBC"), &vs_bytes);
        push_dxbc_static(&mut decls, fx_root, &fs_rel, &format!("{ident}_FS_DXBC"), &fs_bytes);
        decls.push_str(&format!(
            "#[cfg(target_os = \"windows\")]\npub(crate) const {ident}_DXBC_BYTES: [&[u8]; 2] = [&{ident}_VS_DXBC, &{ident}_FS_DXBC];\n\
             #[cfg(target_os = \"windows\")]\npub(crate) const {ident}_WGSL_BLAKE3: &str = \"{wgsl_hash}\";\n\
             #[cfg(target_os = \"windows\")]\npub(crate) const {ident}_VS_BLAKE3: &str = \"{vs_hash}\";\n\
             #[cfg(target_os = \"windows\")]\npub(crate) const {ident}_FS_BLAKE3: &str = \"{fs_hash}\";\n"
        ));
    }
    if !stale_fx_paired.is_empty() {
        report.messages.push(format!(
            "The precompiled DX12 FX passes {stale_fx_paired:?} are missing or stale against src/uber/fx_pass_dxbc_hash.rs, so Windows falls back to runtime WGSL compilation until `cargo run -p rune --example regen_dxbc` is run on Windows"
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
        let vs_rel = format!("shaders/dxbc/{stem}.vs.dxbc");
        let fs_rel = format!("shaders/dxbc/{stem}.fs.dxbc");
        let (vs_hash, vs_bytes) = opt_blob(fx_root, &vs_rel, on_path);
        let (fs_hash, fs_bytes) = opt_blob(fx_root, &fs_rel, on_path);
        if vs_hash.is_empty()
            || fs_hash.is_empty()
            || recorded_in(&fx_pass_hashes, &format!("{ident}_DXBC_WGSL_BLAKE3")) != wgsl_hash.as_str()
            || recorded_in(&fx_pass_hashes, &format!("{ident}_DXBC_VS_BLAKE3")) != vs_hash
            || recorded_in(&fx_pass_hashes, &format!("{ident}_DXBC_FS_BLAKE3")) != fs_hash
            || !pass_abi_ok(ident, *shared_abi)
        {
            stale_inline.push(*stem);
        }
        push_dxbc_static(&mut decls, fx_root, &vs_rel, &format!("{ident}_VS_DXBC"), &vs_bytes);
        push_dxbc_static(&mut decls, fx_root, &fs_rel, &format!("{ident}_FS_DXBC"), &fs_bytes);
        decls.push_str(&format!(
            "#[cfg(target_os = \"windows\")]\npub(crate) const {ident}_DXBC_BYTES: [&[u8]; 2] = [&{ident}_VS_DXBC, &{ident}_FS_DXBC];\n\
             #[cfg(target_os = \"windows\")]\npub(crate) const {ident}_VS_BLAKE3: &str = \"{vs_hash}\";\n\
             #[cfg(target_os = \"windows\")]\npub(crate) const {ident}_FS_BLAKE3: &str = \"{fs_hash}\";\n"
        ));
    }
    if !stale_inline.is_empty() {
        report.messages.push(format!(
            "The precompiled DX12 FX layer passes {stale_inline:?} ({{stem}}.{{vs,fs}}.dxbc) are missing or stale against src/uber/fx_pass_dxbc_hash.rs, so Windows falls back to runtime WGSL compilation until `cargo run -p rune --example regen_dxbc` is run on Windows"
        ));
    }

    decls
}
