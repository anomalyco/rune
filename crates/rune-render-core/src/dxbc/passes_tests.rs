//! Unit tests for precompiled DX12 core pass bytecode lookup and freshness guards.

use super::*;

#[test]
fn dxbc_freshness_accepts_b3_sentinels_and_rejects_invalid() {
    let glyph_abi = crate::draw::compact_glyph::glyph_compact_abi_hash();
    let windfoil_abi = crate::variant::windfoil_abi_hash();
    let paired = [
        (
            "GLYPH_COMPACT",
            glyph_compact_blobs().expect("GLYPH_COMPACT DXBC"),
            glyph_abi,
            GLYPH_COMPACT_DXBC_WGSL_BLAKE3,
            GLYPH_COMPACT_DXBC_VS_BLAKE3,
            GLYPH_COMPACT_DXBC_FS_BLAKE3,
            GLYPH_COMPACT_DXBC_ABI_FNV64,
        ),
        (
            "GLYPH_COMPACT_LCD",
            glyph_compact_lcd_blobs().expect("GLYPH_COMPACT_LCD DXBC"),
            glyph_abi,
            GLYPH_COMPACT_LCD_DXBC_WGSL_BLAKE3,
            GLYPH_COMPACT_LCD_DXBC_VS_BLAKE3,
            GLYPH_COMPACT_LCD_DXBC_FS_BLAKE3,
            GLYPH_COMPACT_LCD_DXBC_ABI_FNV64,
        ),
        (
            "IMAGE_FAST",
            image_fast_blobs().expect("IMAGE_FAST DXBC"),
            windfoil_abi,
            IMAGE_FAST_DXBC_WGSL_BLAKE3,
            IMAGE_FAST_DXBC_VS_BLAKE3,
            IMAGE_FAST_DXBC_FS_BLAKE3,
            IMAGE_FAST_DXBC_ABI_FNV64,
        ),
    ];

    let alpha_vs_blob = alpha_vertex().expect("ALPHA_VERTEX DXBC");
    let alpha_fs_blob = alpha_fragment().expect("ALPHA_FRAGMENT DXBC");
    let alpha_vs = rune_core::blake3::hash(alpha_vs_blob).to_hex();
    let alpha_fs = rune_core::blake3::hash(alpha_fs_blob).to_hex();
    let standalone = [
        (
            "SURFACE_ALPHA",
            [alpha_vs_blob, alpha_fs_blob],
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
