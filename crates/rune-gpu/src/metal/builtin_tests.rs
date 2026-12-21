//! Unit tests for core `builtin_native*.metallib` vs lazy `effects_native*.metallib` sizing,
//! disjointness, and extensible `.metallib` registration (`builtin::register_builtin_library` and
//! `builtin::register_effects_metallib`).

use super::builtin;
use super::shader::source_hash;
use crate::BuiltinMetalFunction;

#[test]
fn core_and_effects_metallibs_are_valid_and_macos_core_stays_lean() {
    let core_macos = include_bytes!("../shaders/builtin_native.metallib");
    let core_ios = include_bytes!("../shaders/builtin_native_ios.metallib");
    let core_ios_sim = include_bytes!("../shaders/builtin_native_ios_sim.metallib");
    let fx_macos = include_bytes!("../shaders/effects_native.metallib");
    let fx_ios = include_bytes!("../shaders/effects_native_ios.metallib");
    let fx_ios_sim = include_bytes!("../shaders/effects_native_ios_sim.metallib");

    for (name, bytes) in [
        ("builtin_native.metallib", core_macos.as_slice()),
        ("builtin_native_ios.metallib", core_ios.as_slice()),
        ("builtin_native_ios_sim.metallib", core_ios_sim.as_slice()),
        ("effects_native.metallib", fx_macos.as_slice()),
        ("effects_native_ios.metallib", fx_ios.as_slice()),
        ("effects_native_ios_sim.metallib", fx_ios_sim.as_slice()),
    ] {
        assert!(
            bytes.starts_with(b"MTLB") && bytes.len() > 1024,
            "{name} must be a valid Metal library binary"
        );
    }

    // Splitting offscreen layer effects, backdrop-blur, and mipmap out of core trims macOS
    // builtin_native.metallib from ~416 KB down to ~60 KB; lock a strict < 100 KB ceiling.
    assert!(
        core_macos.len() < 100 * 1024,
        "core builtin_native.metallib grew to {} bytes (ceiling: {} bytes)",
        core_macos.len(),
        100 * 1024,
    );
    // iOS keeps uber (classic + windfoil) alongside the 8 flat-frame core shaders, while still
    // excluding effects, rune-fx, rune-light, and rune-media.
    assert!(
        core_ios.len() < 220 * 1024 && core_ios_sim.len() < 220 * 1024,
        "iOS core metallibs should exclude effects/fx/light/media (ios={}, ios_sim={})",
        core_ios.len(),
        core_ios_sim.len(),
    );
    assert!(
        !builtin::library_bytes().is_empty(),
        "active target core builtin metallib must be non-empty on Apple"
    );
    assert!(
        !builtin::effects_library_bytes().is_empty(),
        "active target effects metallib must be non-empty on Apple"
    );
}

#[test]
fn core_and_effects_tables_are_sorted_unique_and_strictly_disjoint() {
    let macos_sources = builtin::macos_source_hashes();
    let ios_sources = builtin::ios_source_hashes();
    let effects_sources = builtin::effects_source_hashes();
    let macos_fns = builtin::macos_functions();
    let ios_fns = builtin::ios_functions();
    let effects_fns = builtin::effects_functions();

    assert_eq!(
        macos_sources.len(),
        8,
        "expected 8 flat-frame core macOS shaders (no effects/fx/light/media/uber)"
    );
    assert_eq!(
        ios_sources.len(),
        10,
        "expected 10 core iOS shaders (8 flat-frame core + 2 uber)"
    );
    assert_eq!(
        effects_sources.len(),
        15,
        "expected 15 lazy effects shaders (layers, blur-atlas, drop-shadow, scroll-fade-blur, backdrop-blur, mipmap)"
    );

    for (label, list) in [
        ("MACOS_SOURCES", macos_sources),
        ("IOS_SOURCES", ios_sources),
        ("EFFECTS_SOURCES", effects_sources),
    ] {
        for pair in list.windows(2) {
            assert!(
                pair[0] < pair[1],
                "{label} must be strictly sorted: {:?} >= {:?}",
                pair[0],
                pair[1]
            );
        }
    }
    for (label, list) in [
        ("MACOS_FUNCTIONS", macos_fns),
        ("IOS_FUNCTIONS", ios_fns),
        ("EFFECTS_FUNCTIONS", effects_fns),
    ] {
        assert!(!list.is_empty(), "{label} must not be empty");
        for pair in list.windows(2) {
            assert!(
                pair[0].0 < pair[1].0,
                "{label} must be strictly sorted by key: {:?} >= {:?}",
                pair[0].0,
                pair[1].0
            );
        }
    }

    // Every macOS core source/function must also exist in iOS, and iOS adds only the uber entries.
    for h in macos_sources {
        assert!(
            ios_sources.binary_search(h).is_ok(),
            "core shader {h} missing from IOS_SOURCES"
        );
    }
    for f in macos_fns {
        assert!(
            ios_fns.binary_search_by(|cand| cand.0.cmp(f.0)).is_ok(),
            "core function {} missing from IOS_FUNCTIONS",
            f.0
        );
    }
    assert!(
        ios_fns.len() > macos_fns.len(),
        "IOS_FUNCTIONS ({}) must include uber stages excluded from MACOS_FUNCTIONS ({})",
        ios_fns.len(),
        macos_fns.len()
    );

    // Zero overlap between Core (including iOS uber) and Effects sources and pipeline keys.
    for h in effects_sources {
        assert!(
            ios_sources.binary_search(h).is_err() && macos_sources.binary_search(h).is_err(),
            "effects shader {h} must not overlap core builtin_table.rs"
        );
    }
    for f in effects_fns {
        assert!(
            ios_fns.binary_search_by(|cand| cand.0.cmp(f.0)).is_err()
                && macos_fns.binary_search_by(|cand| cand.0.cmp(f.0)).is_err(),
            "effects pipeline key {} must not overlap core builtin_table.rs",
            f.0
        );
    }

    let mipmap_hash = source_hash(crate::mipmap::DOWNSAMPLE_WGSL);
    let short = builtin::short_hash(&mipmap_hash);
    assert!(
        !builtin::core_contains_source(&mipmap_hash),
        "DOWNSAMPLE_WGSL hash {short} must live in effects_table.rs, not core builtin_table.rs"
    );
    assert!(
        effects_sources.binary_search(&short.as_str()).is_ok(),
        "DOWNSAMPLE_WGSL hash {short} missing from effects_table::SOURCES"
    );
}

#[test]
fn core_lookup_excludes_effects_and_register_effects_metallib_resolves_lazily() {
    let core_key = builtin::macos_functions()[0].0;
    let effects_key = builtin::effects_functions()[0].0;
    let mipmap_hash = source_hash(crate::mipmap::DOWNSAMPLE_WGSL);

    // Core-only lookup resolves flat-frame core entries in slot 0 and never matches effects.
    let (core_slot, core_bytes, core_entry) =
        builtin::core_lookup_key(core_key).expect("core key must resolve in core table");
    assert_eq!(core_slot, 0);
    assert!(std::ptr::eq(core_bytes, builtin::library_bytes()));
    assert!(std::ptr::eq(
        builtin::library_bytes(),
        builtin::library_bytes()
    ));
    assert!(std::ptr::eq(
        builtin::effects_library_bytes(),
        builtin::effects_library_bytes(),
    ));
    assert!(std::ptr::eq(
        builtin::effects_source_hashes(),
        builtin::effects_source_hashes(),
    ));
    assert!(std::ptr::eq(
        builtin::effects_functions(),
        builtin::effects_functions(),
    ));
    assert_eq!(core_entry.0, core_key);
    assert!(
        builtin::core_lookup_key(effects_key).is_none(),
        "effects key must not reside in core builtin_table.rs"
    );
    assert!(
        !builtin::core_contains_source(&mipmap_hash),
        "effects source must not reside in core SOURCES"
    );

    // Registering effects is idempotent (exact single entry even under parallel tests) and makes
    // effects sources & pipeline keys resolve on a stable non-core slot.
    builtin::register_effects_metallib();
    let (slot_first, bytes_first, entry_first) = builtin::lookup_key(effects_key)
        .expect("effects key must resolve after register_effects_metallib()");
    builtin::register_effects_metallib();
    assert_eq!(
        builtin::registered_occurrences_for_sources(builtin::effects_source_hashes()),
        1,
        "register_effects_metallib must register effects_table exactly once"
    );
    assert_eq!(
        builtin::registered_occurrences(
            builtin::effects_library_bytes(),
            builtin::effects_source_hashes(),
            builtin::effects_functions(),
        ),
        1,
        "register_effects_metallib must register canonical static effects slices"
    );

    assert!(
        builtin::known(&mipmap_hash),
        "DOWNSAMPLE_WGSL must be known after register_effects_metallib()"
    );
    let (slot, bytes, entry) = builtin::lookup_key(effects_key)
        .expect("effects key must resolve after repeated register_effects_metallib()");
    assert!(
        slot >= 1,
        "effects library must occupy a non-core slot (got {slot})"
    );
    assert_eq!(slot, slot_first);
    assert!(std::ptr::eq(bytes, bytes_first));
    assert!(std::ptr::eq(bytes, builtin::effects_library_bytes()));
    assert_eq!(entry.0, entry_first.0);
    assert_eq!(bytes.len(), builtin::effects_library_bytes().len());
    assert!(bytes.starts_with(b"MTLB"));
    assert_eq!(entry.0, effects_key);
    for expected in builtin::effects_functions() {
        let (fn_slot, fn_bytes, resolved) = builtin::lookup_key(expected.0)
            .unwrap_or_else(|| panic!("effects key {} missing after registration", expected.0));
        assert_eq!(fn_slot, slot);
        assert!(std::ptr::eq(fn_bytes, bytes));
        assert_eq!(resolved.1, expected.1);
    }
}

#[test]
fn register_builtin_library_is_idempotent_and_resolves_registered_entries() {
    static DUMMY_METALLIB: &[u8] = b"MTLBdummy-test-library";
    static DUMMY_SOURCES: &[&str] = &["aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"];
    static DUMMY_FUNCTIONS: &[BuiltinMetalFunction] = &[(
        "kffffffffffffffffffffffffffffffff",
        "m0000::fs_dummy",
        &[],
        [0, 0, 0],
        &[],
    )];

    // Empty metallib or empty function table is ignored.
    builtin::register_builtin_library(&[], DUMMY_SOURCES, DUMMY_FUNCTIONS);
    builtin::register_builtin_library(DUMMY_METALLIB, DUMMY_SOURCES, &[]);
    assert_eq!(
        builtin::registered_occurrences(DUMMY_METALLIB, DUMMY_SOURCES, DUMMY_FUNCTIONS),
        0
    );
    assert!(builtin::lookup_key("kffffffffffffffffffffffffffffffff").is_none());

    builtin::register_builtin_library(DUMMY_METALLIB, DUMMY_SOURCES, DUMMY_FUNCTIONS);
    assert_eq!(
        builtin::registered_occurrences(DUMMY_METALLIB, DUMMY_SOURCES, DUMMY_FUNCTIONS),
        1
    );

    // Registering the same static slices again must be a no-op.
    builtin::register_builtin_library(DUMMY_METALLIB, DUMMY_SOURCES, DUMMY_FUNCTIONS);
    assert_eq!(
        builtin::registered_occurrences(DUMMY_METALLIB, DUMMY_SOURCES, DUMMY_FUNCTIONS),
        1
    );

    let (slot, bytes, entry) = builtin::lookup_key("kffffffffffffffffffffffffffffffff")
        .expect("registered key must resolve through lookup_key");
    assert!(
        slot >= 1,
        "registered crate-local library must occupy a non-core slot"
    );
    assert!(std::ptr::eq(bytes, DUMMY_METALLIB));
    assert_eq!(entry.1, "m0000::fs_dummy");
}

#[test]
fn transparent_clear_shader_hits_precompiled_metallib_key() {
    use super::shader::{EntryPointResources, Ir, Point, ShaderStage};
    // Exact WGSL from crates/rune-render-core/src/damaged/retained/blit.rs (CLEAR_WGSL)
    // and ShaderRuntimeChecks::checked() must produce keys present in MACOS_FUNCTIONS.
    let checks_dbg = format!("{:?}", crate::types::ShaderRuntimeChecks::checked());
    assert!(
        checks_dbg.contains("ray_query_initialization_tracking: true")
            && checks_dbg.contains("task_shader_dispatch_tracking: true")
            && checks_dbg.contains("mesh_shader_primitive_indices_clamp: true"),
        "ShaderRuntimeChecks Debug format drifted and would invalidate precompiled .metallib keys: {checks_dbg}"
    );
    let clear_wgsl = r#"
@vertex fn vs(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let points = array(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
    return vec4(points[index], 0.0, 1.0);
}
@fragment fn fs() -> @location(0) vec4<f32> {
    return vec4<f32>(0.0, 0.0, 0.0, 0.0);
}
"#;
    let hash = source_hash(clear_wgsl);
    assert!(
        builtin::known(&hash),
        "clear.wgsl hash {} must be in builtin MACOS_SOURCES",
        hash.to_hex()
    );
    let ir = Ir::for_key_test(clear_wgsl, crate::types::ShaderRuntimeChecks::checked());
    let empty = EntryPointResources::default();
    let vs_key = builtin::key(&ir, &Point { kind: ShaderStage::Vertex, entry: Some("vs"), constants: &[] }, &empty, false);
    let fs_key = builtin::key(&ir, &Point { kind: ShaderStage::Fragment, entry: Some("fs"), constants: &[] }, &empty, false);
    assert!(builtin::has_function_key(&vs_key), "missing precompiled clear vs key {vs_key}");
    assert!(builtin::has_function_key(&fs_key), "missing precompiled clear fs key {fs_key}");
}

#[test]
fn builtin_key_is_inline_copy_and_matches_legacy_format_and_btree_debug() {
    use std::collections::BTreeMap;

    use super::builtin::BuiltinKey;
    use super::shader::{
        BindExternalTextureTarget, BindSamplerTarget, BindTarget, EntryPointResources, Ir, Point,
        ResourceBinding, ShaderStage, Slot,
    };
    use crate::types::ShaderRuntimeChecks;

    fn legacy_debug(
        resources: BTreeMap<ResourceBinding, BindTarget>,
        immediates_buffer: Option<Slot>,
        sizes_buffer: Option<Slot>,
    ) -> (String, String) {
        #[derive(Debug)]
        struct EntryPointResources {
            resources: BTreeMap<ResourceBinding, BindTarget>,
            immediates_buffer: Option<Slot>,
            sizes_buffer: Option<Slot>,
        }
        let legacy = EntryPointResources { resources, immediates_buffer, sizes_buffer };
        assert!(legacy.resources.len() <= 64);
        assert_eq!(legacy.immediates_buffer, immediates_buffer);
        assert_eq!(legacy.sizes_buffer, sizes_buffer);
        (format!("{legacy:?}"), format!("{legacy:#?}"))
    }

    assert_eq!(std::mem::size_of::<BuiltinKey>(), 33);
    assert_eq!(std::mem::align_of::<BuiltinKey>(), 1);

    let sample_entries = [
        (ResourceBinding { group: 1, binding: 4 }, BindTarget {
            external_texture: Some(BindExternalTextureTarget { planes: [1, 2, 3], params: 4 }),
            ..Default::default()
        }),
        (ResourceBinding { group: 0, binding: 0 }, BindTarget {
            buffer: Some(1),
            mutable: false,
            ..Default::default()
        }),
        (ResourceBinding { group: 0, binding: 2 }, BindTarget {
            sampler: Some(BindSamplerTarget::Resource(0)),
            ..Default::default()
        }),
        (ResourceBinding { group: 0, binding: 0 }, BindTarget {
            buffer: Some(2),
            mutable: true,
            ..Default::default()
        }),
        (ResourceBinding { group: 0, binding: 1 }, BindTarget {
            texture: Some(0),
            ..Default::default()
        }),
    ];

    let mut populated = EntryPointResources {
        immediates_buffer: Some(0),
        sizes_buffer: Some(5),
        ..Default::default()
    };
    let mut populated_map = BTreeMap::new();
    for (binding, target) in sample_entries {
        populated.insert(binding, target.clone());
        populated_map.insert(binding, target);
    }
    assert_eq!(populated.resources.len(), 4);
    assert!(!populated.resources.spilled());
    let (pop_dbg, pop_pretty) = legacy_debug(populated_map, Some(0), Some(5));
    assert_eq!(format!("{populated:?}"), pop_dbg);
    assert_eq!(format!("{populated:#?}"), pop_pretty);

    let mut spilled = EntryPointResources::default();
    let mut spilled_map = BTreeMap::new();
    for (step, idx) in [9u32, 3, 0, 7, 5, 8, 1, 6, 4, 2, 3, 9, 0].into_iter().enumerate() {
        let binding = ResourceBinding { group: idx / 5, binding: idx % 5 };
        let target = BindTarget {
            buffer: Some(step as u8),
            mutable: step % 2 == 1,
            ..Default::default()
        };
        spilled.insert(binding, target.clone());
        spilled_map.insert(binding, target);
    }
    assert_eq!(spilled.resources.len(), 10);
    assert!(spilled.resources.spilled());
    let mut asc = EntryPointResources::default();
    for (&binding, target) in &spilled_map {
        asc.insert(binding, target.clone());
    }
    assert_eq!(spilled, asc);
    let (spill_dbg, spill_pretty) = legacy_debug(spilled_map, None, None);
    assert_eq!(format!("{spilled:?}"), spill_dbg);
    assert_eq!(format!("{spilled:#?}"), spill_pretty);

    let empty = EntryPointResources::default();
    let (empty_dbg, empty_pretty) = legacy_debug(BTreeMap::new(), None, None);
    assert_eq!(format!("{empty:?}"), empty_dbg);
    assert_eq!(format!("{empty:#?}"), empty_pretty);

    let empty_constants: &[(&str, f64)] = &[];
    let some_constants: &[(&str, f64)] = &[("mode", 2.0), ("scale", 0.5)];
    for (kind, entry, constants, checks, points, resources, res_dbg) in [
        (ShaderStage::Vertex, None, empty_constants, ShaderRuntimeChecks::checked(), false, &empty, &empty_dbg),
        (ShaderStage::Fragment, Some("fs_main"), some_constants, ShaderRuntimeChecks::checked(), true, &populated, &pop_dbg),
        (ShaderStage::Compute, Some("cs"), empty_constants, ShaderRuntimeChecks::unchecked(), false, &spilled, &spill_dbg),
    ] {
        let ir = Ir::for_key_test("@compute @workgroup_size(1) fn cs() {}", checks);
        let point = Point { kind, entry, constants };
        let key = builtin::key(&ir, &point, resources, points);
        let copied: BuiltinKey = key;
        let mut hasher = rune_core::blake3::Hasher::new();
        hasher.update(ir.hash.as_bytes());
        hasher.update(
            format!("{kind:?}|{entry:?}|{constants:?}|{checks:?}|{points}|{res_dbg}").as_bytes(),
        );
        let expected = format!("k{}", &hasher.finalize().to_hex()[..32]);
        assert_eq!(key.as_str(), expected.as_str());
        assert_eq!(copied.as_str(), expected.as_str());
        let deref_str: &str = &key;
        assert_eq!(deref_str, expected.as_str());
        assert_eq!(format!("{key}"), expected);
        assert_eq!(format!("{key:?}"), format!("{expected:?}"));
        assert_eq!(key, copied);
    }
}
