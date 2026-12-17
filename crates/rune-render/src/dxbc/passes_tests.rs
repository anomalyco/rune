//! Unit tests for precompiled DX12 layer pass bytecode lookup, magic headers, and freshness guards.

use super::*;
use crate::fx_passes::*;

#[test]
fn layer_pass_dxbc_blobs_are_non_empty_valid_dxbc_and_fresh() {
    let passes: [(
        &str,
        [&[u8]; 2],
        bool,
        bool,
        &str,
        &str,
        &str,
        u64,
        u64,
        String,
    ); 4] = [
        (
            "drop_shadow_alpha_blur",
            DROP_SHADOW_ALPHA_BLUR,
            DROP_SHADOW_ALPHA_BLUR_ABI_MATCHES,
            DROP_SHADOW_ALPHA_BLUR_FRESH,
            DROP_SHADOW_ALPHA_BLUR_DXBC_WGSL_BLAKE3,
            DROP_SHADOW_ALPHA_BLUR_DXBC_VS_BLAKE3,
            DROP_SHADOW_ALPHA_BLUR_DXBC_FS_BLAKE3,
            DROP_SHADOW_ALPHA_BLUR_DXBC_ABI_FNV64,
            crate::layers::drop_shadow::drop_shadow_alpha_blur_abi_hash(),
            crate::layers::drop_shadow::ALPHA_BLUR_WGSL.to_owned(),
        ),
        (
            "drop_shadow_composite",
            DROP_SHADOW_COMPOSITE,
            DROP_SHADOW_COMPOSITE_ABI_MATCHES,
            DROP_SHADOW_COMPOSITE_FRESH,
            DROP_SHADOW_COMPOSITE_DXBC_WGSL_BLAKE3,
            DROP_SHADOW_COMPOSITE_DXBC_VS_BLAKE3,
            DROP_SHADOW_COMPOSITE_DXBC_FS_BLAKE3,
            DROP_SHADOW_COMPOSITE_DXBC_ABI_FNV64,
            crate::layers::drop_shadow::drop_shadow_composite_abi_hash(),
            crate::layers::drop_shadow::composite_source(),
        ),
        (
            "cutout",
            CUTOUT,
            CUTOUT_ABI_MATCHES,
            CUTOUT_FRESH,
            CUTOUT_DXBC_WGSL_BLAKE3,
            CUTOUT_DXBC_VS_BLAKE3,
            CUTOUT_DXBC_FS_BLAKE3,
            CUTOUT_DXBC_ABI_FNV64,
            crate::layers::cutout::cutout_abi_hash(),
            crate::layers::cutout::source(),
        ),
        (
            "motion_blur",
            MOTION_BLUR,
            MOTION_BLUR_ABI_MATCHES,
            MOTION_BLUR_FRESH,
            MOTION_BLUR_DXBC_WGSL_BLAKE3,
            MOTION_BLUR_DXBC_VS_BLAKE3,
            MOTION_BLUR_DXBC_FS_BLAKE3,
            MOTION_BLUR_DXBC_ABI_FNV64,
            crate::layers::motion_blur::motion_blur_abi_hash(),
            crate::layers::motion_blur::source(),
        ),
    ];

    for (name, [vs, fs], abi_matches, fresh, rec_wgsl, rec_vs, rec_fs, rec_abi, abi_now, wgsl) in
        &passes
    {
        assert!(!vs.is_empty(), "{name}.vs.dxbc must be non-empty");
        assert!(!fs.is_empty(), "{name}.fs.dxbc must be non-empty");
        assert!(
            vs.starts_with(b"DXBC"),
            "{name}.vs.dxbc must start with DXBC magic"
        );
        assert!(
            fs.starts_with(b"DXBC"),
            "{name}.fs.dxbc must start with DXBC magic"
        );
        assert!(*abi_matches, "{name} ABI hash must match recorded ABI");
        assert!(*fresh, "{name} precompiled DXBC must be fresh");
        assert_ne!(*abi_now, 0, "{name} ABI hash must be non-zero");
        assert!(
            glyph_compact_fresh_for(vs, fs, wgsl, *abi_now, rec_wgsl, rec_vs, rec_fs, *rec_abi),
            "{name} freshness check must accept shipped WGSL, blobs, and ABI",
        );
        assert!(
            !glyph_compact_fresh_for(
                vs,
                fs,
                "// mutated",
                *abi_now,
                rec_wgsl,
                rec_vs,
                rec_fs,
                *rec_abi
            ),
            "{name} freshness check must reject mutated WGSL",
        );
        assert!(
            !glyph_compact_fresh_for(
                b"DXBC_STALE",
                fs,
                wgsl,
                *abi_now,
                rec_wgsl,
                rec_vs,
                rec_fs,
                *rec_abi
            ),
            "{name} freshness check must reject mutated VS bytecode",
        );
        assert!(
            !glyph_compact_fresh_for(
                vs,
                b"DXBC_STALE",
                wgsl,
                *abi_now,
                rec_wgsl,
                rec_vs,
                rec_fs,
                *rec_abi
            ),
            "{name} freshness check must reject mutated FS bytecode",
        );
        assert!(
            !glyph_compact_fresh_for(
                vs,
                fs,
                wgsl,
                abi_now ^ 1,
                rec_wgsl,
                rec_vs,
                rec_fs,
                *rec_abi
            ),
            "{name} freshness check must reject mutated ABI",
        );
    }

    // All four new passes have distinct pipeline layouts (and differ from plain Windfoil uber).
    let abis = [
        crate::layers::drop_shadow::drop_shadow_alpha_blur_abi_hash(),
        crate::layers::drop_shadow::drop_shadow_composite_abi_hash(),
        crate::layers::cutout::cutout_abi_hash(),
        crate::layers::motion_blur::motion_blur_abi_hash(),
        crate::variant::windfoil_abi_hash(),
    ];
    for i in 0..abis.len() {
        for j in (i + 1)..abis.len() {
            assert_ne!(
                abis[i], abis[j],
                "ABI hashes at {i} and {j} must be distinct"
            );
        }
    }
}

#[test]
fn dxbc_freshness_accepts_b3_sentinels_and_rejects_invalid() {
    let glyph_abi = crate::draw::compact_glyph::glyph_compact_abi_hash();
    let windfoil_abi = crate::variant::windfoil_abi_hash();
    let paired = [
        (
            "GLYPH_COMPACT",
            GLYPH_COMPACT,
            glyph_abi,
            GLYPH_COMPACT_DXBC_WGSL_BLAKE3,
            GLYPH_COMPACT_DXBC_VS_BLAKE3,
            GLYPH_COMPACT_DXBC_FS_BLAKE3,
            GLYPH_COMPACT_DXBC_ABI_FNV64,
        ),
        (
            "GLYPH_COMPACT_LCD",
            GLYPH_COMPACT_LCD,
            glyph_abi,
            GLYPH_COMPACT_LCD_DXBC_WGSL_BLAKE3,
            GLYPH_COMPACT_LCD_DXBC_VS_BLAKE3,
            GLYPH_COMPACT_LCD_DXBC_FS_BLAKE3,
            GLYPH_COMPACT_LCD_DXBC_ABI_FNV64,
        ),
        (
            "IMAGE_FAST",
            IMAGE_FAST,
            windfoil_abi,
            IMAGE_FAST_DXBC_WGSL_BLAKE3,
            IMAGE_FAST_DXBC_VS_BLAKE3,
            IMAGE_FAST_DXBC_FS_BLAKE3,
            IMAGE_FAST_DXBC_ABI_FNV64,
        ),
    ];

    let backdrop_vs = rune_core::blake3::hash(BACKDROP_BLUR[0]).to_hex();
    let backdrop_fs = rune_core::blake3::hash(BACKDROP_BLUR[1]).to_hex();
    let alpha_vs = rune_core::blake3::hash(ALPHA_VERTEX).to_hex();
    let alpha_fs = rune_core::blake3::hash(ALPHA_FRAGMENT).to_hex();
    let standalone = [
        (
            "BACKDROP_BLUR",
            [BACKDROP_BLUR[0], BACKDROP_BLUR[1]],
            1u64,
            BACKDROP_BLUR_DXBC_WGSL_BLAKE3,
            backdrop_vs.as_str(),
            backdrop_fs.as_str(),
            1u64,
        ),
        (
            "SURFACE_ALPHA",
            [ALPHA_VERTEX, ALPHA_FRAGMENT],
            1u64,
            ALPHA_DXBC_WGSL_BLAKE3,
            alpha_vs.as_str(),
            alpha_fs.as_str(),
            1u64,
        ),
    ];

    for (name, [vs, fs], abi_now, rec_wgsl, rec_vs, rec_fs, rec_abi) in
        paired.into_iter().chain(standalone)
    {
        let valid = format!("b3:{rec_wgsl}");
        assert!(compiled_from(&valid, rec_wgsl, name), "{name} compiled_from must accept b3 sentinel");
        assert!(
            glyph_compact_fresh_for(vs, fs, &valid, abi_now, rec_wgsl, rec_vs, rec_fs, rec_abi),
            "{name} glyph_compact_fresh_for must accept b3 sentinel",
        );

        let flipped = if rec_wgsl.starts_with('0') { '1' } else { '0' };
        let bad_cases = [
            format!("b3:{flipped}{}", &rec_wgsl[1..]),
            format!("b3:{}", rec_wgsl.to_ascii_uppercase()),
            format!("b3:{}", &rec_wgsl[..63]),
            format!("b3:{rec_wgsl}0"),
            format!("b3:{rec_wgsl}\n"),
            format!("b3:g{}", &rec_wgsl[1..]),
            format!("B3:{rec_wgsl}"),
            format!("b3{rec_wgsl}"),
            "b3:".to_owned(),
        ];
        for bad in &bad_cases {
            assert!(!compiled_from(bad, rec_wgsl, name), "{name} compiled_from must reject {bad:?}");
            assert!(
                !glyph_compact_fresh_for(vs, fs, bad, abi_now, rec_wgsl, rec_vs, rec_fs, rec_abi),
                "{name} glyph_compact_fresh_for must reject {bad:?}",
            );
        }
    }
}
