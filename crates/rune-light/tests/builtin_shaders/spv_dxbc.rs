//! Cross-platform, GPU-free SPIR-V and DXBC precompilation guards for built-in shaders.

use super::{builtin_shader_inventory, extract_raw_wgsl, windfoil_wgsl};

fn parse_spv_entries(src: &str, marker: &str) -> Vec<rune_gpu::BuiltinSpvEntry> {
    let block = src
        .split(marker)
        .nth(1)
        .and_then(|s| s.split("];").next())
        .unwrap_or_else(|| panic!("missing {marker:?}"));
    let mut entries = Vec::new();
    for line in block.lines() {
        let Some((_, after_key)) = line.split_once("key: \"") else {
            continue;
        };
        let (key, rest) = after_key
            .split_once('"')
            .expect("unterminated BuiltinSpvEntry key");
        let word_offset = rest
            .split_once("word_offset: ")
            .and_then(|(_, s)| s.split(',').next())
            .and_then(|s| s.trim().parse::<u32>().ok())
            .expect("invalid BuiltinSpvEntry word_offset");
        let word_len = rest
            .split_once("word_len: ")
            .and_then(|(_, s)| s.split([',', '}']).next())
            .and_then(|s| s.trim().parse::<u32>().ok())
            .expect("invalid BuiltinSpvEntry word_len");
        entries.push(rune_gpu::BuiltinSpvEntry {
            key: Box::leak(key.to_owned().into_boxed_str()),
            word_offset,
            word_len,
        });
    }
    entries
}

fn vulkan_extra_core_shaders() -> Vec<(&'static str, String)> {
    let clip = include_str!("../../../rune-render-core/src/shaders/clip.wgsl").replace("\r\n", "\n");
    let shader = include_str!("../../../rune-render-core/src/shaders/shader.wgsl").replace("\r\n", "\n");
    let outline = include_str!("../../../rune-render-core/src/shaders/outline.wgsl").replace("\r\n", "\n");
    let classic = format!("{clip}\n{shader}");
    let windfoil = windfoil_wgsl(&clip, &shader, &outline);
    let variant_rs = include_str!("../../../rune-render-core/src/variant.rs");
    let dual_entry = extract_raw_wgsl(variant_rs, "pub const DUAL_ENTRY: &str = r#\"");
    let dual_body = windfoil
        .replacen(
            "@fragment\nfn fs(i: Out) -> @location(0) vec4<f32> {",
            "fn fs_premul(i: Out) -> vec4<f32> {",
            1,
        )
        .replacen(
            "const OUTLINE_SUBPIXEL: bool = false;",
            "const OUTLINE_SUBPIXEL: bool = true;",
            1,
        );
    let dual = format!("enable dual_source_blending;\n{dual_body}\n{dual_entry}");
    let pin = |base: &str, kind: u32| {
        base.replacen(
            "const PINNED_KIND: f32 = -1.0;",
            &format!("const PINNED_KIND: f32 = {kind}.0;"),
            1,
        )
    };

    vec![
        ("rune/uber (dual)", dual),
        (
            "rune/glyph_compact_lcd.wgsl",
            format!(
                "enable dual_source_blending;\n{clip}\n{}",
                include_str!("../../../rune-render-core/src/shaders/glyph_compact_lcd.wgsl")
            ),
        ),
        (
            "rune/glyph_compact_lcd_unfaded.wgsl",
            format!(
                "enable dual_source_blending;\n{}",
                include_str!("../../../rune-render-core/src/shaders/glyph_compact_lcd_unfaded.wgsl")
            ),
        ),
        (
            "rune/glyph_lcd_atlas.wgsl",
            format!(
                "enable dual_source_blending;\n{clip}\n{}",
                include_str!("../../../rune-render-core/src/shaders/glyph_lcd_atlas.wgsl")
            ),
        ),
        (
            "rune/image_fast.wgsl",
            include_str!("../../../rune-render-core/src/shaders/image_fast.wgsl").to_owned(),
        ),
        (
            "rune/rect_opaque.wgsl",
            include_str!("../../../rune-render-core/src/shaders/rect_opaque.wgsl").to_owned(),
        ),
        (
            "rune/rect_fast.wgsl",
            include_str!("../../../rune-render-core/src/shaders/rect_fast.wgsl").to_owned(),
        ),
        ("rune/pinned_classic (k0 rect)", pin(&classic, 0)),
        ("rune/pinned_classic (k1 shadow)", pin(&classic, 1)),
        ("rune/pinned_windfoil (k2 glyph)", pin(&windfoil, 2)),
        ("rune/pinned_classic (k2 glyph_atlas)", pin(&classic, 2)),
        ("rune/pinned_classic (k7 image)", pin(&classic, 7)),
        ("rune/pinned_classic (k8 layer)", pin(&classic, 8)),
    ]
}

/// Cross-platform, GPU-free SPIR-V precompilation guard: verifies all 7 word-aligned `.spv`
/// archives, registers them with `rune_gpu::register_builtin_spv_library`, and asserts
/// `misses == 0` across every built-in shader (raw WGSL, CRLF WGSL, `"b3:<64-hex>"` sentinels,
/// and all 5 `layer_blur` pipeline-override variants).
#[test]
fn every_builtin_shader_has_precompiled_spv() {
    static FLAT_SPV: &rune_gpu::AlignedSpv<[u8]> = &rune_gpu::AlignedSpv(*include_bytes!(
        "../../../rune-gpu/src/shaders/builtin_flat_vulkan.spv"
    ));
    static UBER_SPV: &rune_gpu::AlignedSpv<[u8]> = &rune_gpu::AlignedSpv(*include_bytes!(
        "../../../rune-gpu/src/shaders/uber_vulkan.spv"
    ));
    static EFFECTS_SPV: &rune_gpu::AlignedSpv<[u8]> = &rune_gpu::AlignedSpv(*include_bytes!(
        "../../../rune-gpu/src/shaders/effects_vulkan.spv"
    ));
    static FX_SPV: &rune_gpu::AlignedSpv<[u8]> =
        &rune_gpu::AlignedSpv(*include_bytes!("../../../rune-fx/src/shaders/fx_vulkan.spv"));
    static LIGHT_SPV: &rune_gpu::AlignedSpv<[u8]> =
        &rune_gpu::AlignedSpv(*include_bytes!("../../src/shaders/light_vulkan.spv"));
    static SURFACE_SPV: &rune_gpu::AlignedSpv<[u8]> = &rune_gpu::AlignedSpv(*include_bytes!(
        "../../../rune-media-surface/shaders/vulkan/surface_vulkan.spv"
    ));
    static GRADE_SPV: &rune_gpu::AlignedSpv<[u8]> = &rune_gpu::AlignedSpv(*include_bytes!(
        "../../../rune-media-av/shaders/vulkan/grade_vulkan.spv"
    ));

    let gpu_table = include_str!("../../../rune-gpu/src/spv_table.rs");
    let fx_table = include_str!("../../../rune-fx/src/spv_table.rs");
    let light_table = include_str!("../../src/spv_table.rs");
    let surface_table = include_str!("../../../rune-media-surface/src/native_surface/spv_table.rs");
    let grade_table = include_str!("../../../rune-media-av/src/grade/spv_table.rs");

    let extract_hash = |src: &str, name: &str| -> String {
        let needle = format!("const {name}: &str = \"");
        let (_, rest) = src.split_once(&needle).unwrap_or_else(|| panic!("missing {name}"));
        let (val, _) = rest.split_once('"').expect("unterminated archive hash");
        val.to_owned()
    };
    let archives: [(&str, &'static rune_gpu::AlignedSpv<[u8]>, String, Vec<rune_gpu::BuiltinSpvEntry>); 7] = [
        ("builtin_flat_vulkan.spv", FLAT_SPV, extract_hash(gpu_table, "FLAT_ARCHIVE_BLAKE3"), parse_spv_entries(gpu_table, "const FLAT_ENTRIES:")),
        ("uber_vulkan.spv", UBER_SPV, extract_hash(gpu_table, "UBER_ARCHIVE_BLAKE3"), parse_spv_entries(gpu_table, "const UBER_ENTRIES:")),
        ("effects_vulkan.spv", EFFECTS_SPV, extract_hash(gpu_table, "EFFECTS_ARCHIVE_BLAKE3"), parse_spv_entries(gpu_table, "const EFFECTS_ENTRIES:")),
        ("fx_vulkan.spv", FX_SPV, extract_hash(fx_table, "ARCHIVE_BLAKE3"), parse_spv_entries(fx_table, "const ENTRIES:")),
        ("light_vulkan.spv", LIGHT_SPV, extract_hash(light_table, "ARCHIVE_BLAKE3"), parse_spv_entries(light_table, "const ENTRIES:")),
        ("surface_vulkan.spv", SURFACE_SPV, extract_hash(surface_table, "ARCHIVE_BLAKE3"), parse_spv_entries(surface_table, "const ENTRIES:")),
        ("grade_vulkan.spv", GRADE_SPV, extract_hash(grade_table, "ARCHIVE_BLAKE3"), parse_spv_entries(grade_table, "const ENTRIES:")),
    ];

    let mut all_table_keys = Vec::new();
    for (name, archive, expected_archive_hash, entries) in archives {
        let bytes = archive.as_bytes();
        let actual_archive_hash = rune_core::blake3::hash(bytes).to_hex().to_string();
        assert_eq!(
            actual_archive_hash, expected_archive_hash,
            "{name} payload BLAKE3 does not match recorded table hash"
        );
        assert_eq!((bytes.as_ptr() as usize) % 4, 0, "{name} must be 4-byte aligned");
        assert!(bytes.len() >= 20 && bytes.len() % 4 == 0, "{name} must have valid word length");
        assert_eq!(
            archive.as_words()[0],
            rune_gpu::builtin_spv::SPIRV_MAGIC,
            "{name} must start with SPIR-V magic 0x07230203"
        );
        assert!(!entries.is_empty(), "{name} table must not be empty");
        for pair in entries.windows(2) {
            assert!(pair[0].key < pair[1].key, "{name} entries must be strictly sorted");
        }
        for entry in &entries {
            let words = archive
                .slice_entry(*entry)
                .unwrap_or_else(|| panic!("{name}: invalid slice for key {:?}", entry.key));
            assert_eq!(words[0], rune_gpu::builtin_spv::SPIRV_MAGIC);
            assert_eq!(words[1], rune_gpu::builtin_spv::SPIRV_VERSION_1_3);
            all_table_keys.push(entry.key);
        }
        let leaked: &'static [rune_gpu::BuiltinSpvEntry] = Box::leak(entries.into_boxed_slice());
        rune_gpu::register_builtin_spv_library(archive, leaked);
    }

    let total_keys = all_table_keys.len();
    all_table_keys.sort();
    all_table_keys.dedup();
    assert_eq!(
        all_table_keys.len(),
        total_keys,
        "split SPIR-V tables must not have overlapping keys"
    );

    let mut misses = 0usize;
    let mut missing_labels = Vec::new();
    let mut check_lookup = |label: &str, wgsl: &str| {
        let Some(words) = rune_gpu::lookup_builtin_spv(wgsl) else {
            misses += 1;
            missing_labels.push(label.to_owned());
            return;
        };
        assert_eq!(words[0], rune_gpu::builtin_spv::SPIRV_MAGIC, "{label}: bad SPIR-V magic");
        assert_eq!(
            words[1],
            rune_gpu::builtin_spv::SPIRV_VERSION_1_3,
            "{label}: expected SPIR-V 1.3"
        );
        let sentinel = format!("b3:{}", rune_gpu::builtin_spv::source_hash(wgsl).to_hex());
        assert_eq!(
            rune_gpu::lookup_builtin_spv(&sentinel),
            Some(words),
            "{label}: b3 sentinel must resolve identically to raw WGSL"
        );
    };

    let mut layer_blur_wgsl = None;
    for (_group, label, wgsl) in builtin_shader_inventory() {
        if label == "rune/layer_blur.wgsl" {
            layer_blur_wgsl = Some(wgsl.clone());
        }
        check_lookup(label, &wgsl);
    }
    for (label, wgsl) in vulkan_extra_core_shaders() {
        check_lookup(label, &wgsl);
    }
    for (label, wgsl) in extra_archived_shaders() {
        check_lookup(label, &wgsl);
    }

    let lb = layer_blur_wgsl.expect("layer_blur.wgsl in inventory");
    for (mode, additive) in [(0.0, 0.0), (0.0, 1.0), (2.0, 0.0), (2.0, 1.0), (3.0, 0.0)] {
        let constants = [("MODE", mode), ("ADDITIVE", additive)];
        let Some(words) = rune_gpu::lookup_builtin_spv_with_constants(&lb, &constants) else {
            misses += 1;
            missing_labels.push(format!("rune/layer_blur.wgsl ({constants:?})"));
            continue;
        };
        assert_eq!(words[0], rune_gpu::builtin_spv::SPIRV_MAGIC);
        assert_eq!(words[1], rune_gpu::builtin_spv::SPIRV_VERSION_1_3);
    }

    assert_eq!(
        misses, 0,
        "{misses} built-in shaders missing precompiled SPIR-V ({missing_labels:?}); run scripts/precompile-spv-shaders.sh"
    );
    assert_eq!(
        all_table_keys.len(),
        72,
        "expected 67 built-in shaders + 5 layer_blur override variants = 72 SPIR-V entries (71 unique)"
    );
}

fn extract_escaped_wgsl(rs_src: &str, marker: &str) -> String {
    let lf = rs_src.replace("\r\n", "\n");
    let rest = lf
        .split_once(marker)
        .unwrap_or_else(|| panic!("missing escaped WGSL marker: {marker:?}"))
        .1;
    let mut out = String::new();
    let mut chars = rest.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => return out,
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
                Some('\n') => {
                    while let Some(&next) = chars.peek() {
                        if matches!(next, ' ' | '\t' | '\n' | '\r') {
                            chars.next();
                        } else {
                            break;
                        }
                    }
                }
                other => panic!("unsupported escape \\{other:?}"),
            },
            c => out.push(c),
        }
    }
    panic!("unterminated escaped WGSL string")
}

fn extra_archived_shaders() -> Vec<(&'static str, String)> {
    let dmabuf = include_str!("../../../rune-media-surface/src/native_surface/dmabuf_format.rs");
    let hdr = include_str!("../../../rune-devtools/src/tooling/headless/hdr_encode.rs");
    let vd = include_str!("../../../rune-devtools/src/tooling/virtual_desktop/composite.rs");
    vec![
        ("rune/hdr_encode", extract_raw_wgsl(hdr, "pub const WGSL: &str = r#\"")),
        ("rune/virtual_desktop_composite", extract_raw_wgsl(vd, "pub const SHADER: &str = r#\"")),
        ("rune-media/dmabuf_alpha_fill", extract_escaped_wgsl(dmabuf, "pub(crate) const ALPHA_FILL_WGSL: &str = \"")),
        ("rune-media/dmabuf_swap_rb", extract_escaped_wgsl(dmabuf, "pub(crate) const SWAP_RB_WGSL: &str = \"")),
        ("rune-media/grade_single.wgsl", include_str!("../../../rune-media-av/src/grade/pass_single.wgsl").to_owned()),
        ("rune-media/grade_lut.wgsl", include_str!("../../../rune-media-av/src/grade/pass_lut.wgsl").to_owned()),
        ("rune-media/grade_dual.wgsl", include_str!("../../../rune-media-av/src/grade/pass_dual.wgsl").to_owned()),
        ("rune-media/grade_external.wgsl", include_str!("../../../rune-media-av/src/grade/pass_external.wgsl").to_owned()),
    ]
}

fn parse_dxbc_entries(src: &str, marker: &str) -> Vec<rune_gpu::BuiltinDxbcEntry> {
    let block = src
        .split(marker)
        .nth(1)
        .and_then(|s| s.split("];").next())
        .unwrap_or_else(|| panic!("missing {marker:?}"));
    let mut entries = Vec::new();
    for line in block.lines() {
        let Some((_, after_key)) = line.split_once("key: \"") else {
            continue;
        };
        let (key, rest) = after_key.split_once('"').expect("unterminated DXBC key");
        let byte_offset = rest
            .split_once("byte_offset: ")
            .and_then(|(_, s)| s.split(',').next())
            .and_then(|s| s.trim().parse::<u32>().ok())
            .expect("invalid BuiltinDxbcEntry byte_offset");
        let byte_len = rest
            .split_once("byte_len: ")
            .and_then(|(_, s)| s.split([',', '}']).next())
            .and_then(|s| s.trim().parse::<u32>().ok())
            .expect("invalid BuiltinDxbcEntry byte_len");
        entries.push(rune_gpu::BuiltinDxbcEntry {
            key: Box::leak(key.to_owned().into_boxed_str()),
            byte_offset,
            byte_len,
        });
    }
    entries
}

/// Cross-platform, GPU-free DXBC precompilation guard: verifies all 7 `.dxbc` archives,
/// payload BLAKE3 hashes, sorted stage keys, and lookup resolution across all 67 built-in shaders.
#[test]
fn every_builtin_shader_has_precompiled_dxbc() {
    static FLAT_DXBC: &[u8] = include_bytes!("../../../rune-gpu/src/shaders/builtin_flat_dx12.dxbc");
    static UBER_DXBC: &[u8] = include_bytes!("../../../rune-gpu/src/shaders/uber_dx12.dxbc");
    static EFFECTS_DXBC: &[u8] = include_bytes!("../../../rune-gpu/src/shaders/effects_dx12.dxbc");
    static FX_DXBC: &[u8] = include_bytes!("../../../rune-fx/src/shaders/fx_dx12.dxbc");
    static LIGHT_DXBC: &[u8] = include_bytes!("../../src/shaders/light_dx12.dxbc");
    static SURFACE_DXBC: &[u8] = include_bytes!("../../../rune-media-surface/shaders/dxbc/surface_dx12.dxbc");
    static GRADE_DXBC: &[u8] = include_bytes!("../../../rune-media-av/shaders/dxbc/grade_dx12.dxbc");

    let gpu_table = include_str!("../../../rune-gpu/src/builtin_dxbc/table.rs");
    let fx_table = include_str!("../../../rune-fx/src/dxbc_table.rs");
    let light_table = include_str!("../../src/dxbc_table.rs");
    let surface_table = include_str!("../../../rune-media-surface/src/dxbc_table.rs");
    let grade_table = include_str!("../../../rune-media-av/src/grade/dxbc_table.rs");

    let extract_hash = |src: &str, name: &str| -> String {
        let needle = format!("const {name}: &str = \"");
        let (_, rest) = src.split_once(&needle).unwrap_or_else(|| panic!("missing {name}"));
        let (val, _) = rest.split_once('"').expect("unterminated archive hash");
        val.to_owned()
    };

    let archives = [
        ("builtin_flat_dx12.dxbc", FLAT_DXBC, extract_hash(gpu_table, "FLAT_ARCHIVE_BLAKE3"), parse_dxbc_entries(gpu_table, "const FLAT_ENTRIES:")),
        ("uber_dx12.dxbc", UBER_DXBC, extract_hash(gpu_table, "UBER_ARCHIVE_BLAKE3"), parse_dxbc_entries(gpu_table, "const UBER_ENTRIES:")),
        ("effects_dx12.dxbc", EFFECTS_DXBC, extract_hash(gpu_table, "EFFECTS_ARCHIVE_BLAKE3"), parse_dxbc_entries(gpu_table, "const EFFECTS_ENTRIES:")),
        ("fx_dx12.dxbc", FX_DXBC, extract_hash(fx_table, "ARCHIVE_BLAKE3"), parse_dxbc_entries(fx_table, "const ENTRIES:")),
        ("light_dx12.dxbc", LIGHT_DXBC, extract_hash(light_table, "ARCHIVE_BLAKE3"), parse_dxbc_entries(light_table, "const ENTRIES:")),
        ("surface_dx12.dxbc", SURFACE_DXBC, extract_hash(surface_table, "ARCHIVE_BLAKE3"), parse_dxbc_entries(surface_table, "const ENTRIES:")),
        ("grade_dx12.dxbc", GRADE_DXBC, extract_hash(grade_table, "ARCHIVE_BLAKE3"), parse_dxbc_entries(grade_table, "const ENTRIES:")),
    ];

    let mut all_keys = Vec::new();
    for (name, bytes, expected_hash, entries) in archives {
        assert_eq!(rune_gpu::builtin_dxbc::archive_blake3_hex(bytes), expected_hash, "{name} BLAKE3 mismatch");
        assert_eq!(&bytes[..4], rune_gpu::builtin_dxbc::DXBC_MAGIC, "{name} missing DXBC magic");
        assert!(!entries.is_empty(), "{name} table empty");
        for pair in entries.windows(2) {
            assert!(pair[0].key < pair[1].key, "{name} entries must be strictly sorted");
        }
        for entry in &entries {
            let blob = entry.slice_from(bytes).unwrap_or_else(|| panic!("{name}: invalid slice {:?}", entry.key));
            assert_eq!(&blob[..4], rune_gpu::builtin_dxbc::DXBC_MAGIC);
            all_keys.push(entry.key);
        }
        let leaked: &'static [rune_gpu::BuiltinDxbcEntry] = Box::leak(entries.into_boxed_slice());
        rune_gpu::register_builtin_dxbc_library(bytes, leaked);
    }

    let total = all_keys.len();
    all_keys.sort();
    all_keys.dedup();
    assert_eq!(all_keys.len(), total, "split DXBC tables must not overlap");
    assert_eq!(all_keys.len(), 161, "expected all 161 precompiled DXBC SM 5.1 stage entries across 68 built-in shaders");
}
