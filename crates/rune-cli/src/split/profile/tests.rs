//! Unit tests for `rune split --instrument` and `rune split --profile`.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use wasmparser::{Operator, Parser, Payload, Validator};

use crate::args::{Command, parse};
use crate::split::abi::SPLIT_POINTS_SECTION;
use crate::split::manifest::finalize_manifest_dir;
use crate::split::patch::{
    encode_sleb128_i32_padded5, write_custom_section, write_section, write_sleb128_i64, write_str,
    write_uleb128_u32,
};
use crate::split::profile::{
    DEFAULT_MAX_CHUNK_BYTES, LOADER_SLOT_EXPORT, PROFILE_HASH_HI_EXPORT, PROFILE_HASH_LO_EXPORT,
    PROFILE_LEN_EXPORT, PROFILE_WORD_EXPORT, ProfileOptions, ProfileSpec,
    compute_profile_module_hash, encode_binary_profile, glob_match, instrument_wasm_bytes,
    matches_default_idle_keep, resolve_hot_funcs,
};
use crate::split::reloc::{ParsedElemItem, ParsedElementKind, parse_wasm_module_owned};
use crate::split::{SplitArgs, SplitMode, split_wasm_bytes_with_profile};

fn svec(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

fn push_body(
    sec_code: &mut Vec<u8>,
    code_relocs: &mut Vec<(u8, u32, u32, Option<i32>)>,
    body: &[u8],
    local_relocs: &[(u8, usize, u32, Option<i32>)],
) {
    write_uleb128_u32(body.len() as u32, sec_code);
    let base = sec_code.len();
    for &(ty, off, sym, addend) in local_relocs {
        code_relocs.push((ty, (base + off) as u32, sym, addend));
    }
    sec_code.extend_from_slice(body);
}

/// Builds a valid `--emit-relocs` WASM module with:
/// - 0: `main_entry` (exported) -> calls 1 (`hot_helper`), 2 (`cold_a`), 4 (`shrink_cache`), loads `main_vtable`
/// - 1: `hot_helper` -> 11
/// - 2: `cold_a` -> calls 3 (`cold_b`), loads `cold_a_data` + `shared_cold_data`
/// - 3: `cold_b` -> loads `cold_b_data` + `shared_cold_data`
/// - 4: `shrink_cache` -> 44
/// - 5: `cold_vtable_cb(i32) -> i32` (in `Table(0)` slot 1, referenced by `main_vtable`)
fn build_profile_fixture(split_points: Option<&str>, duplicate_cold_name: bool) -> Vec<u8> {
    let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
    let mut ord = 0u32;

    // Type (1): 0 = () -> i32, 1 = (i32) -> i32
    let mut sec_type = Vec::new();
    write_uleb128_u32(2, &mut sec_type);
    sec_type.extend_from_slice(&[0x60, 0x00, 0x01, 0x7F]);
    sec_type.extend_from_slice(&[0x60, 0x01, 0x7F, 0x01, 0x7F]);
    write_section(1, &sec_type, &mut wasm);
    ord += 1;

    // Function (3): 6 defined functions
    let mut sec_fn = Vec::new();
    write_uleb128_u32(6, &mut sec_fn);
    sec_fn.extend_from_slice(&[0, 0, 0, 0, 0, 1]);
    write_section(3, &sec_fn, &mut wasm);
    ord += 1;

    // Table (4): 1 funcref table, initial = 2
    write_section(4, &[0x01, 0x70, 0x00, 0x02], &mut wasm);
    ord += 1;

    // Memory (5): 1 memory, initial = 1
    write_section(5, &[0x01, 0x00, 0x01], &mut wasm);
    ord += 1;

    // Export (7): main_entry (func 0), memory (mem 0)
    let mut sec_exp = Vec::new();
    write_uleb128_u32(2, &mut sec_exp);
    write_str("main_entry", &mut sec_exp);
    sec_exp.extend_from_slice(&[0x00, 0x00]);
    write_str("memory", &mut sec_exp);
    sec_exp.extend_from_slice(&[0x02, 0x00]);
    write_section(7, &sec_exp, &mut wasm);
    ord += 1;

    // Element (9): Table(0)[1] = func 5 (cold_vtable_cb)
    write_section(9, &[0x01, 0x00, 0x41, 0x01, 0x0B, 0x01, 0x05], &mut wasm);
    ord += 1;

    let sym_main_vtable = 6u32;
    let sym_cold_a_data = 7u32;
    let sym_cold_b_data = 8u32;
    let sym_shared_data = 9u32;

    // Code (10)
    let code_ord = ord;
    let mut sec_code = Vec::new();
    let mut code_relocs = Vec::new();
    write_uleb128_u32(6, &mut sec_code);

    // 0: main_entry
    {
        let mut b = vec![0x00, 0x10, 0x01, 0x10, 0x02, 0x6A, 0x10, 0x04, 0x6A];
        let off = b.len() + 1;
        b.push(0x41);
        b.extend_from_slice(&encode_sleb128_i32_padded5(1024));
        b.extend_from_slice(&[0x28, 0x02, 0x00, 0x6A, 0x0B]);
        push_body(&mut sec_code, &mut code_relocs, &b, &[(4, off, sym_main_vtable, Some(0))]);
    }
    // 1: hot_helper
    push_body(&mut sec_code, &mut code_relocs, &[0x00, 0x41, 11, 0x0B], &[]);
    // 2: cold_a -> cold_b() + load(cold_a_data) + load(shared_cold_data)
    {
        let mut b = vec![0x00, 0x10, 0x03];
        let off_a = b.len() + 1;
        b.push(0x41);
        b.extend_from_slice(&encode_sleb128_i32_padded5(2048));
        b.extend_from_slice(&[0x28, 0x02, 0x00, 0x6A]);
        let off_s = b.len() + 1;
        b.push(0x41);
        b.extend_from_slice(&encode_sleb128_i32_padded5(4096));
        b.extend_from_slice(&[0x28, 0x02, 0x00, 0x6A, 0x0B]);
        push_body(
            &mut sec_code,
            &mut code_relocs,
            &b,
            &[(4, off_a, sym_cold_a_data, Some(0)), (4, off_s, sym_shared_data, Some(0))],
        );
    }
    // 3: cold_b -> load(cold_b_data) + load(shared_cold_data)
    {
        let mut b = vec![0x00];
        let off_b = b.len() + 1;
        b.push(0x41);
        b.extend_from_slice(&encode_sleb128_i32_padded5(3072));
        b.extend_from_slice(&[0x28, 0x02, 0x00]);
        let off_s = b.len() + 1;
        b.push(0x41);
        b.extend_from_slice(&encode_sleb128_i32_padded5(4096));
        b.extend_from_slice(&[0x28, 0x02, 0x00, 0x6A, 0x0B]);
        push_body(
            &mut sec_code,
            &mut code_relocs,
            &b,
            &[(4, off_b, sym_cold_b_data, Some(0)), (4, off_s, sym_shared_data, Some(0))],
        );
    }
    // 4: shrink_cache
    push_body(&mut sec_code, &mut code_relocs, &[0x00, 0x41, 44, 0x0B], &[]);
    // 5: cold_vtable_cb(x) -> x + 55
    push_body(&mut sec_code, &mut code_relocs, &[0x00, 0x20, 0x00, 0x41, 55, 0x6A, 0x0B], &[]);
    write_section(10, &sec_code, &mut wasm);
    ord += 1;

    // Data (11)
    let data_ord = ord;
    let mut main_vtable = vec![1, 0, 0, 0];
    main_vtable.extend_from_slice(b"MAIN_VTABLE_");
    let cold_a_data = vec![b'A'; 64];
    let cold_b_data = vec![b'B'; 64];
    let shared_data = b"SHARED_COLD_DATA".to_vec();
    let data_defs: [(i64, &str, &[u8]); 4] = [
        (1024, "main_vtable", &main_vtable),
        (2048, "cold_a_data", &cold_a_data),
        (3072, "cold_b_data", &cold_b_data),
        (4096, "shared_cold_data", &shared_data),
    ];
    let mut sec_data = Vec::new();
    let mut data_relocs: Vec<(u8, u32, u32, Option<i32>)> = Vec::new();
    write_uleb128_u32(data_defs.len() as u32, &mut sec_data);
    for (idx, (addr, _, payload)) in data_defs.iter().enumerate() {
        sec_data.extend_from_slice(&[0x00, 0x41]);
        write_sleb128_i64(*addr, &mut sec_data);
        sec_data.push(0x0B);
        write_uleb128_u32(payload.len() as u32, &mut sec_data);
        let payload_start = sec_data.len();
        sec_data.extend_from_slice(payload);
        if idx == 0 {
            // R_WASM_TABLE_INDEX_I32 (2) -> sym 5 (cold_vtable_cb)
            data_relocs.push((2, payload_start as u32, 5, None));
        }
    }
    write_section(11, &sec_data, &mut wasm);

    // linking (v2)
    let fn_names = if duplicate_cold_name {
        ["main_entry", "hot_helper", "dup_fn", "dup_fn", "shrink_cache", "cold_vtable_cb"]
    } else {
        ["main_entry", "hot_helper", "cold_a", "cold_b", "shrink_cache", "cold_vtable_cb"]
    };
    let mut symtab = Vec::new();
    write_uleb128_u32((fn_names.len() + data_defs.len()) as u32, &mut symtab);
    for (i, name) in fn_names.iter().enumerate() {
        symtab.push(0);
        write_uleb128_u32(0, &mut symtab);
        write_uleb128_u32(i as u32, &mut symtab);
        write_str(name, &mut symtab);
    }
    for (seg_idx, (_, name, payload)) in data_defs.iter().enumerate() {
        symtab.push(1);
        write_uleb128_u32(0, &mut symtab);
        write_str(name, &mut symtab);
        write_uleb128_u32(seg_idx as u32, &mut symtab);
        write_uleb128_u32(0, &mut symtab);
        write_uleb128_u32(payload.len() as u32, &mut symtab);
    }
    let mut linking = Vec::new();
    write_uleb128_u32(2, &mut linking);
    linking.push(8);
    write_uleb128_u32(symtab.len() as u32, &mut linking);
    linking.extend_from_slice(&symtab);
    write_custom_section("linking", &linking, &mut wasm);

    let write_relocs = |name: &str, target: u32, relocs: &[(u8, u32, u32, Option<i32>)], out: &mut Vec<u8>| {
        let mut buf = Vec::new();
        write_uleb128_u32(target, &mut buf);
        write_uleb128_u32(relocs.len() as u32, &mut buf);
        for &(ty, off, sym, addend) in relocs {
            buf.push(ty);
            write_uleb128_u32(off, &mut buf);
            write_uleb128_u32(sym, &mut buf);
            if let Some(a) = addend {
                write_sleb128_i64(i64::from(a), &mut buf);
            }
        }
        write_custom_section(name, &buf, out);
    };
    write_relocs("reloc.CODE", code_ord, &code_relocs, &mut wasm);
    write_relocs("reloc.DATA", data_ord, &data_relocs, &mut wasm);

    if let Some(sp) = split_points {
        write_custom_section(SPLIT_POINTS_SECTION, sp.as_bytes(), &mut wasm);
    }

    Validator::new().validate_all(&wasm).expect("fixture wasm must validate");
    wasm
}

fn active_table_slots(wasm: &[u8]) -> BTreeSet<u32> {
    let parsed = parse_wasm_module_owned(wasm.to_vec()).expect("parse emitted wasm");
    let mut out = BTreeSet::new();
    for elem in &parsed.elements {
        if let ParsedElementKind::Active { table_index: 0, offset_const: Some(base) } = elem.kind {
            for (i, item) in elem.funcs.iter().enumerate() {
                if matches!(item, ParsedElemItem::Func(_)) {
                    out.insert(base + i as u32);
                }
            }
        }
    }
    out
}

fn data_contains(wasm: &[u8], needle: &[u8]) -> bool {
    let parsed = parse_wasm_module_owned(wasm.to_vec()).expect("parse emitted wasm");
    parsed.data_segments.iter().any(|s| s.data.windows(needle.len()).any(|w| w == needle))
}

#[test]
fn glob_and_default_idle_keep_rules() {
    assert!(glob_match("*shrink_*", "rune::cache::shrink_to_fit"));
    assert!(glob_match("foo_?_bar", "foo_x_bar"));
    assert!(!glob_match("foo_?_bar", "foo_xy_bar"));
    assert!(glob_match("a*b*c", "axxxbyyyc"));
    assert!(!glob_match("a*b*c", "axxxbyyyd"));

    assert!(matches_default_idle_keep("shrink_cache"));
    assert!(matches_default_idle_keep("compact_arena"));
    assert!(matches_default_idle_keep("rest"));
    assert!(matches_default_idle_keep("rune::window::state::rest"));
    assert!(matches_default_idle_keep("rune::window::state::rest::tick"));
    assert!(matches_default_idle_keep("_ZN4rune6window5state4rest17h0123456789abcdefE"));
    assert!(matches_default_idle_keep("_RNvCs123_4rune4rest"));
    assert!(!matches_default_idle_keep("restore_state"));
    assert!(!matches_default_idle_keep("forest"));
    assert!(!matches_default_idle_keep("_ZN4rune14restaurant_fooE"));
}

#[test]
fn binary_and_text_profiles_validate_and_keep_duplicate_names() {
    let wasm = build_profile_fixture(None, true);
    let hash = compute_profile_module_hash(&wasm);
    let parsed = parse_wasm_module_owned(wasm.clone()).unwrap();

    // Binary round-trip (defs 0 and 1 hot).
    let bin = encode_binary_profile(hash, 6, &[0b00_0011]);
    let spec = ProfileSpec {
        profiles: vec![("start.prof".into(), bin)],
        default_keep: false,
        ..ProfileSpec::default()
    };
    let hot = resolve_hot_funcs(&parsed, hash, &spec).unwrap();
    assert_eq!(hot.iter().collect::<Vec<_>>(), vec![0, 1]);

    // Stale hash, wrong count, and truncated binary profiles fail loudly.
    let bad_hash = encode_binary_profile(hash ^ 1, 6, &[1]);
    assert!(resolve_hot_funcs(&parsed, hash, &ProfileSpec { profiles: vec![("b".into(), bad_hash)], ..ProfileSpec::default() }).is_err());
    let bad_count = encode_binary_profile(hash, 5, &[1]);
    assert!(resolve_hot_funcs(&parsed, hash, &ProfileSpec { profiles: vec![("b".into(), bad_count)], ..ProfileSpec::default() }).is_err());
    assert!(resolve_hot_funcs(&parsed, hash, &ProfileSpec { profiles: vec![("b".into(), b"RPROF\x01\x00\x00short".to_vec())], ..ProfileSpec::default() }).is_err());

    // Text profile: `sym:dup_fn` keeps BOTH defined functions sharing that name (2 and 3).
    let text = format!("# comment\nhash={hash:016x}\ndef:1\nsym:dup_fn\n");
    let hot_text = resolve_hot_funcs(
        &parsed,
        hash,
        &ProfileSpec {
            profiles: vec![("t.prof".into(), text.into_bytes())],
            default_keep: false,
            ..ProfileSpec::default()
        },
    )
    .unwrap();
    assert_eq!(hot_text.iter().collect::<Vec<_>>(), vec![1, 2, 3]);

    // Out-of-range idx/def rejected.
    assert!(resolve_hot_funcs(&parsed, hash, &ProfileSpec { profiles: vec![("t".into(), b"def:99\n".to_vec())], ..ProfileSpec::default() }).is_err());
    assert!(resolve_hot_funcs(&parsed, hash, &ProfileSpec { profiles: vec![("t".into(), b"idx:99\n".to_vec())], ..ProfileSpec::default() }).is_err());
}

#[test]
fn instrument_handles_multi_word_bitsets_and_rejects_double_instrument() {
    // 33 defined functions -> 2 i32 bitset words, exercising bit 31 (i32::MIN SLEB128).
    let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
    write_section(1, &[0x01, 0x60, 0x00, 0x00], &mut wasm);
    let mut sec_fn = Vec::new();
    write_uleb128_u32(33, &mut sec_fn);
    sec_fn.resize(sec_fn.len() + 33, 0);
    write_section(3, &sec_fn, &mut wasm);
    let mut sec_code = Vec::new();
    write_uleb128_u32(33, &mut sec_code);
    for _ in 0..33 {
        sec_code.extend_from_slice(&[0x02, 0x00, 0x0B]);
    }
    write_section(10, &sec_code, &mut wasm);
    write_custom_section("linking", &[0x02], &mut wasm);

    let (inst, summary) = instrument_wasm_bytes(&wasm).expect("instrument 33 funcs");
    assert_eq!(summary.defined_funcs, 33);
    assert_eq!(summary.instrumented_funcs, 33);
    assert_eq!(summary.bitset_words, 2);
    Validator::new().validate_all(&inst).expect("instrumented wasm validates");

    let parsed = parse_wasm_module_owned(inst.clone()).unwrap();
    assert_eq!(parsed.defined_globals.len(), 2);
    assert!(!parsed.linking.present, "linking section must be stripped");
    let exp_names: BTreeSet<&str> = parsed.exports.iter().map(|e| e.name.as_str()).collect();
    for required in [PROFILE_LEN_EXPORT, PROFILE_WORD_EXPORT, PROFILE_HASH_LO_EXPORT, PROFILE_HASH_HI_EXPORT] {
        assert!(exp_names.contains(required), "missing export {required}");
    }

    assert!(instrument_wasm_bytes(&inst).is_err(), "must refuse double instrumentation");
}

#[test]
fn profile_split_moves_cold_funcs_and_data_and_installs_table_stubs() {
    let wasm = build_profile_fixture(None, false);
    let hash = compute_profile_module_hash(&wasm);
    // Only main_entry (0) and hot_helper (1) ran; shrink_cache (4) kept by default idle rule.
    let spec = ProfileSpec {
        profiles: vec![("start.prof".into(), encode_binary_profile(hash, 6, &[0b00_0011]))],
        ..ProfileSpec::default()
    };
    let out = split_wasm_bytes_with_profile(&wasm, true, None, &spec).expect("profile split");
    assert_eq!(out.manifest.chunks.len(), 1);
    assert_eq!(out.manifest.chunks[0].name, "cold-0");
    assert!(out.manifest.shared.is_none());

    let main_bytes = &out.files["main.wasm"];
    let cold_bytes = &out.files[&out.manifest.chunks[0].file];
    Validator::new().validate_all(main_bytes).unwrap();
    Validator::new().validate_all(cold_bytes).unwrap();

    // main exports __rune_split_loader_slot and keeps main_vtable, while cold data moves to cold-0.
    let main_parsed = parse_wasm_module_owned(main_bytes.clone()).unwrap();
    assert!(main_parsed.exports.iter().any(|e| e.name == LOADER_SLOT_EXPORT));
    // Placeholder stubs call the host loader with (chunk_idx: i32, table_slot: i32) -> ().
    assert!(main_parsed.types.iter().any(|t| {
        t.params() == [wasmparser::ValType::I32, wasmparser::ValType::I32] && t.results().is_empty()
    }));
    assert!(data_contains(main_bytes, b"MAIN_VTABLE_"));
    assert!(!data_contains(main_bytes, b"AAAAAAAA"));
    assert!(!data_contains(main_bytes, b"BBBBBBBB"));
    assert!(data_contains(cold_bytes, b"AAAAAAAA"));
    assert!(data_contains(cold_bytes, b"BBBBBBBB"));
    assert!(data_contains(cold_bytes, b"SHARED_COLD_DATA"));

    // Every Table(0) slot overwritten by cold-0 (including vtable slot 1) has a placeholder in main.
    let main_slots = active_table_slots(main_bytes);
    let cold_slots = active_table_slots(cold_bytes);
    assert!(cold_slots.contains(&1));
    assert!(cold_slots.is_subset(&main_slots));

    // shrink_cache stayed in main (with --pre-opt name section).
    let main_names: BTreeSet<&str> = main_parsed.func_names.iter().map(|(_, n)| n).collect();
    assert!(main_names.contains("shrink_cache"));
    assert!(!main_names.contains("cold_a"));
    assert!(!main_names.contains("cold_vtable_cb"));

    // Plan slot_map matches every placeholder stub (existing Table(0)[1] vtable slot + dispatch slot).
    let parsed_in = parse_wasm_module_owned(wasm).unwrap();
    let hot = resolve_hot_funcs(&parsed_in, hash, &spec).unwrap();
    let plan = super::build_profile_split_plan(&parsed_in, &hot, spec.max_chunk_bytes).unwrap();
    let stub_slots: BTreeSet<u32> = plan.stubs.iter().map(|s| s.slot).collect();
    let mapped_slots: BTreeSet<u32> = plan.slot_map.iter().map(|e| e.slot).collect();
    assert_eq!(mapped_slots, stub_slots);
    assert_eq!(mapped_slots, cold_slots);
    let slot_to_entry: std::collections::BTreeMap<u32, (&str, &str)> = plan
        .slot_map
        .iter()
        .map(|e| (e.slot, (e.chunk.as_str(), e.symbol.as_str())))
        .collect();
    assert_eq!(slot_to_entry.get(&1), Some(&("cold-0", "cold_vtable_cb")));
    assert!(slot_to_entry.values().any(|&(c, s)| c == "cold-0" && s == "cold_a"));
    assert!(!slot_to_entry.values().any(|&(_, s)| s == "cold_b" || s == "hot_helper"));
}

#[test]
fn profile_split_respects_max_chunk_bytes_and_extracts_shared_data() {
    let wasm = build_profile_fixture(None, false);
    let hash = compute_profile_module_hash(&wasm);
    let spec = ProfileSpec {
        profiles: vec![("start.prof".into(), encode_binary_profile(hash, 6, &[0b00_0011]))],
        default_keep: false,
        max_chunk_bytes: 80,
        ..ProfileSpec::default()
    };
    let out = split_wasm_bytes_with_profile(&wasm, false, None, &spec).expect("multi-chunk split");
    assert!(out.manifest.chunks.len() >= 2, "expected multiple cold chunks, got {:?}", out.manifest.chunks);
    let shared = out.manifest.shared.as_ref().expect("shared_cold_data should move to shared");
    assert!(data_contains(&out.files[&shared.file], b"SHARED_COLD_DATA"));
    for bytes in out.files.values() {
        Validator::new().validate_all(bytes).unwrap();
    }
}

#[test]
fn profile_split_composes_with_explicit_split_points() {
    let wasm = build_profile_fixture(Some("cold_b\textra\n"), false);
    let hash = compute_profile_module_hash(&wasm);
    let spec = ProfileSpec {
        profiles: vec![("start.prof".into(), encode_binary_profile(hash, 6, &[0b00_0011]))],
        ..ProfileSpec::default()
    };
    let out = split_wasm_bytes_with_profile(&wasm, false, None, &spec).expect("composed split");
    let names: Vec<&str> = out.manifest.chunks.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, vec!["extra", "cold-0"]);
    for bytes in out.files.values() {
        Validator::new().validate_all(bytes).unwrap();
    }
}

/// Builds a valid `--emit-relocs` WASM module combining `main`-side code with two explicit
/// `#[rune::split]` chunks (`feat_x` and `feat_y`):
/// - 0: `main_entry` (exported) -> calls 1 (`main_hot`), 2 (`main_cold`), 3 (`feature_x_entry`), 7 (`feature_y_entry`)
/// - 1: `main_hot` -> 11
/// - 2: `main_cold` -> 22
/// - 3: `feature_x_entry` (`feat_x`) -> calls 4 (`feat_x_helper`), 5 (`feat_x_shrink_cache`), 6 (`feat_xy_shared`)
/// - 4: `feat_x_helper` -> loads `feat_x_data`
/// - 5: `feat_x_shrink_cache` -> 55 (matches default idle keep `shrink_*`, exclusive to `feat_x`)
/// - 6: `feat_xy_shared` -> loads `feat_xy_data` (shared by `feat_x` and `feat_y`, unreachable from `main`)
/// - 7: `feature_y_entry` (`feat_y`) -> calls 6 (`feat_xy_shared`)
fn build_explicit_profile_fixture() -> Vec<u8> {
    let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
    let mut ord = 0u32;

    // Type (1): 0 = () -> i32
    write_section(1, &[0x01, 0x60, 0x00, 0x01, 0x7F], &mut wasm);
    ord += 1;

    // Function (3): 8 defined functions of type 0
    let mut sec_fn = Vec::new();
    write_uleb128_u32(8, &mut sec_fn);
    sec_fn.resize(sec_fn.len() + 8, 0);
    write_section(3, &sec_fn, &mut wasm);
    ord += 1;

    // Table (4): 1 funcref table, initial = 1
    write_section(4, &[0x01, 0x70, 0x00, 0x01], &mut wasm);
    ord += 1;

    // Memory (5): 1 memory, initial = 1
    write_section(5, &[0x01, 0x00, 0x01], &mut wasm);
    ord += 1;

    // Export (7): main_entry (func 0), memory (mem 0)
    let mut sec_exp = Vec::new();
    write_uleb128_u32(2, &mut sec_exp);
    write_str("main_entry", &mut sec_exp);
    sec_exp.extend_from_slice(&[0x00, 0x00]);
    write_str("memory", &mut sec_exp);
    sec_exp.extend_from_slice(&[0x02, 0x00]);
    write_section(7, &sec_exp, &mut wasm);
    ord += 1;

    let sym_feat_x_data = 8u32;
    let sym_feat_xy_data = 9u32;

    // Code (10)
    let code_ord = ord;
    let mut sec_code = Vec::new();
    let mut code_relocs = Vec::new();
    write_uleb128_u32(8, &mut sec_code);

    // 0: main_entry -> main_hot() + main_cold() + feature_x_entry() + feature_y_entry()
    push_body(
        &mut sec_code,
        &mut code_relocs,
        &[0x00, 0x10, 0x01, 0x10, 0x02, 0x6A, 0x10, 0x03, 0x6A, 0x10, 0x07, 0x6A, 0x0B],
        &[],
    );
    // 1: main_hot
    push_body(&mut sec_code, &mut code_relocs, &[0x00, 0x41, 11, 0x0B], &[]);
    // 2: main_cold
    push_body(&mut sec_code, &mut code_relocs, &[0x00, 0x41, 22, 0x0B], &[]);
    // 3: feature_x_entry -> feat_x_helper() + feat_x_shrink_cache() + feat_xy_shared()
    push_body(
        &mut sec_code,
        &mut code_relocs,
        &[0x00, 0x10, 0x04, 0x10, 0x05, 0x6A, 0x10, 0x06, 0x6A, 0x0B],
        &[],
    );
    // 4: feat_x_helper -> load(feat_x_data)
    {
        let mut b = vec![0x00];
        let off = b.len() + 1;
        b.push(0x41);
        b.extend_from_slice(&encode_sleb128_i32_padded5(2048));
        b.extend_from_slice(&[0x28, 0x02, 0x00, 0x0B]);
        push_body(&mut sec_code, &mut code_relocs, &b, &[(4, off, sym_feat_x_data, Some(0))]);
    }
    // 5: feat_x_shrink_cache
    push_body(&mut sec_code, &mut code_relocs, &[0x00, 0x41, 55, 0x0B], &[]);
    // 6: feat_xy_shared -> load(feat_xy_data)
    {
        let mut b = vec![0x00];
        let off = b.len() + 1;
        b.push(0x41);
        b.extend_from_slice(&encode_sleb128_i32_padded5(3072));
        b.extend_from_slice(&[0x28, 0x02, 0x00, 0x0B]);
        push_body(&mut sec_code, &mut code_relocs, &b, &[(4, off, sym_feat_xy_data, Some(0))]);
    }
    // 7: feature_y_entry -> feat_xy_shared()
    push_body(&mut sec_code, &mut code_relocs, &[0x00, 0x10, 0x06, 0x0B], &[]);
    write_section(10, &sec_code, &mut wasm);

    // Data (11)
    let feat_x_data = b"FEAT_X_EXCLUSIVE_PAYLOAD_DATA___".to_vec();
    let feat_xy_data = b"FEAT_XY_SHARED_PAYLOAD_DATA_____".to_vec();
    let data_defs: [(i64, &str, &[u8]); 2] = [
        (2048, "feat_x_data", &feat_x_data),
        (3072, "feat_xy_data", &feat_xy_data),
    ];
    let mut sec_data = Vec::new();
    write_uleb128_u32(data_defs.len() as u32, &mut sec_data);
    for (addr, _, payload) in &data_defs {
        sec_data.extend_from_slice(&[0x00, 0x41]);
        write_sleb128_i64(*addr, &mut sec_data);
        sec_data.push(0x0B);
        write_uleb128_u32(payload.len() as u32, &mut sec_data);
        sec_data.extend_from_slice(payload);
    }
    write_section(11, &sec_data, &mut wasm);

    // linking (v2)
    let fn_names = [
        "main_entry",
        "main_hot",
        "main_cold",
        "feature_x_entry",
        "feat_x_helper",
        "feat_x_shrink_cache",
        "feat_xy_shared",
        "feature_y_entry",
    ];
    let mut symtab = Vec::new();
    write_uleb128_u32((fn_names.len() + data_defs.len()) as u32, &mut symtab);
    for (i, name) in fn_names.iter().enumerate() {
        symtab.push(0);
        write_uleb128_u32(0, &mut symtab);
        write_uleb128_u32(i as u32, &mut symtab);
        write_str(name, &mut symtab);
    }
    for (seg_idx, (_, name, payload)) in data_defs.iter().enumerate() {
        symtab.push(1);
        write_uleb128_u32(0, &mut symtab);
        write_str(name, &mut symtab);
        write_uleb128_u32(seg_idx as u32, &mut symtab);
        write_uleb128_u32(0, &mut symtab);
        write_uleb128_u32(payload.len() as u32, &mut symtab);
    }
    let mut linking = Vec::new();
    write_uleb128_u32(2, &mut linking);
    linking.push(8);
    write_uleb128_u32(symtab.len() as u32, &mut linking);
    linking.extend_from_slice(&symtab);
    write_custom_section("linking", &linking, &mut wasm);

    // reloc.CODE
    let mut reloc_buf = Vec::new();
    write_uleb128_u32(code_ord, &mut reloc_buf);
    write_uleb128_u32(code_relocs.len() as u32, &mut reloc_buf);
    for &(ty, off, sym, addend) in &code_relocs {
        reloc_buf.push(ty);
        write_uleb128_u32(off, &mut reloc_buf);
        write_uleb128_u32(sym, &mut reloc_buf);
        if let Some(a) = addend {
            write_sleb128_i64(i64::from(a), &mut reloc_buf);
        }
    }
    write_custom_section("reloc.CODE", &reloc_buf, &mut wasm);

    write_custom_section(
        SPLIT_POINTS_SECTION,
        b"feature_x_entry\tfeat_x\nfeature_y_entry\tfeat_y\n",
        &mut wasm,
    );

    Validator::new().validate_all(&wasm).expect("explicit fixture wasm must validate");
    wasm
}

#[test]
fn profile_split_keeps_recorded_explicit_chunk_code_and_data_out_of_main() {
    let wasm = build_explicit_profile_fixture();
    let hash = compute_profile_module_hash(&wasm);

    // Baseline recording: stops before opening `feat_x` (only `main_entry` and `main_hot` ran).
    let baseline_spec = ProfileSpec {
        profiles: vec![("boot.prof".into(), encode_binary_profile(hash, 8, &[0b0000_0011]))],
        ..ProfileSpec::default()
    };
    let baseline = split_wasm_bytes_with_profile(&wasm, true, None, &baseline_spec)
        .expect("baseline profile split");

    // Extended recording: opens `feat_x`, executing `feature_x_entry` (3), `feat_x_helper` (4),
    // `feat_x_shrink_cache` (5), and `feat_xy_shared` (6), plus an explicit `--keep` glob.
    let interaction_spec = ProfileSpec {
        profiles: vec![("interact.prof".into(), encode_binary_profile(hash, 8, &[0b0111_1011]))],
        keep: vec!["*feat_x*".into()],
        ..ProfileSpec::default()
    };
    let interaction = split_wasm_bytes_with_profile(&wasm, true, None, &interaction_spec)
        .expect("interaction profile split");

    for bytes in baseline.files.values().chain(interaction.files.values()) {
        Validator::new().validate_all(bytes).unwrap();
    }

    // Recording a feature behind `#[rune::split("feat_x")]` must leave `main.wasm` identical in
    // contents and size to a profile that stopped before the feature opened.
    assert_eq!(interaction.manifest.main.raw_bytes, baseline.manifest.main.raw_bytes);
    assert_eq!(interaction.files["main.wasm"], baseline.files["main.wasm"]);

    let main_bytes = &interaction.files["main.wasm"];
    let main_parsed = parse_wasm_module_owned(main_bytes.clone()).unwrap();
    let main_names: BTreeSet<&str> = main_parsed.func_names.iter().map(|(_, n)| n).collect();
    assert!(main_names.contains("main_entry"));
    assert!(main_names.contains("main_hot"));
    assert!(!main_names.contains("main_cold"));
    assert!(!main_names.contains("feat_x_helper"));
    assert!(!main_names.contains("feat_x_shrink_cache"));
    assert!(!main_names.contains("feat_xy_shared"));
    assert!(!data_contains(main_bytes, b"FEAT_X_EXCLUSIVE"));
    assert!(!data_contains(main_bytes, b"FEAT_XY_SHARED"));

    // Exclusive functions and data stay in `feat_x`; multi-explicit `feat_xy_shared` stays in `cold-0`.
    let feat_x_art = interaction
        .manifest
        .chunks
        .iter()
        .find(|c| c.name == "feat_x")
        .expect("feat_x chunk");
    let feat_x_bytes = &interaction.files[&feat_x_art.file];
    let feat_x_parsed = parse_wasm_module_owned(feat_x_bytes.clone()).unwrap();
    let feat_x_names: BTreeSet<&str> = feat_x_parsed.func_names.iter().map(|(_, n)| n).collect();
    assert!(feat_x_names.contains("feature_x_entry"));
    assert!(feat_x_names.contains("feat_x_helper"));
    assert!(feat_x_names.contains("feat_x_shrink_cache"));
    assert!(data_contains(feat_x_bytes, b"FEAT_X_EXCLUSIVE"));

    let cold_art = interaction
        .manifest
        .chunks
        .iter()
        .find(|c| c.name == "cold-0")
        .expect("cold-0 chunk");
    let cold_bytes = &interaction.files[&cold_art.file];
    let cold_parsed = parse_wasm_module_owned(cold_bytes.clone()).unwrap();
    let cold_names: BTreeSet<&str> = cold_parsed.func_names.iter().map(|(_, n)| n).collect();
    assert!(cold_names.contains("feat_xy_shared"));
    assert!(cold_names.contains("main_cold"));
    assert!(data_contains(cold_bytes, b"FEAT_XY_SHARED"));

    // Functions reached from `main_side` still move into `main` when recorded.
    let main_cold_hot_spec = ProfileSpec {
        profiles: vec![("with_main_cold.prof".into(), encode_binary_profile(hash, 8, &[0b0111_1111]))],
        ..ProfileSpec::default()
    };
    let with_main_cold = split_wasm_bytes_with_profile(&wasm, true, None, &main_cold_hot_spec)
        .expect("with main_cold split");
    let with_main_cold_parsed = parse_wasm_module_owned(with_main_cold.files["main.wasm"].clone()).unwrap();
    let with_main_cold_names: BTreeSet<&str> =
        with_main_cold_parsed.func_names.iter().map(|(_, n)| n).collect();
    assert!(with_main_cold_names.contains("main_cold"));
    assert!(!with_main_cold_names.contains("feat_x_helper"));
    assert!(!with_main_cold_names.contains("feat_x_shrink_cache"));
    assert!(!with_main_cold_names.contains("feat_xy_shared"));
}

#[test]
fn profile_split_orphan_table_caller_preserves_unrecorded_explicit_chunk_owner() {
    // Module with:
    // - 0: `main_entry` (exported) -> calls 1 (`feature_x_entry`)
    // - 1: `feature_x_entry` (`#[rune::split("feat_x")]`) -> calls 2 (`feat_x_helper`), 3 (`feat_x_only`)
    // - 2: `feat_x_helper` -> 22 (also called by orphan Table(0) slot function 4)
    // - 3: `feat_x_only` -> 33 (only reachable from `feature_x_entry`)
    // - 4: `orphan_table_cb` (in Table(0)[1], unreachable from `main_entry`) -> calls 2 (`feat_x_helper`)
    let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
    write_section(1, &[0x01, 0x60, 0x00, 0x01, 0x7F], &mut wasm);
    write_section(3, &[0x05, 0, 0, 0, 0, 0], &mut wasm);
    write_section(4, &[0x01, 0x70, 0x00, 0x02], &mut wasm);
    write_section(5, &[0x01, 0x00, 0x01], &mut wasm);

    let mut sec_exp = Vec::new();
    write_uleb128_u32(2, &mut sec_exp);
    write_str("main_entry", &mut sec_exp);
    sec_exp.extend_from_slice(&[0x00, 0x00]);
    write_str("memory", &mut sec_exp);
    sec_exp.extend_from_slice(&[0x02, 0x00]);
    write_section(7, &sec_exp, &mut wasm);

    // Element (9): Table(0)[1] = func 4 (`orphan_table_cb`)
    write_section(9, &[0x01, 0x00, 0x41, 0x01, 0x0B, 0x01, 0x04], &mut wasm);

    let mut sec_code = Vec::new();
    let mut code_relocs = Vec::new();
    write_uleb128_u32(5, &mut sec_code);
    push_body(&mut sec_code, &mut code_relocs, &[0x00, 0x10, 0x01, 0x0B], &[]);
    push_body(&mut sec_code, &mut code_relocs, &[0x00, 0x10, 0x02, 0x10, 0x03, 0x6A, 0x0B], &[]);
    push_body(&mut sec_code, &mut code_relocs, &[0x00, 0x41, 22, 0x0B], &[]);
    push_body(&mut sec_code, &mut code_relocs, &[0x00, 0x41, 33, 0x0B], &[]);
    push_body(&mut sec_code, &mut code_relocs, &[0x00, 0x10, 0x02, 0x0B], &[]);
    write_section(10, &sec_code, &mut wasm);

    let fn_names = [
        "main_entry",
        "feature_x_entry",
        "feat_x_helper",
        "feat_x_only",
        "orphan_table_cb",
    ];
    let mut symtab = Vec::new();
    write_uleb128_u32(fn_names.len() as u32, &mut symtab);
    for (i, name) in fn_names.iter().enumerate() {
        symtab.push(0);
        write_uleb128_u32(0, &mut symtab);
        write_uleb128_u32(i as u32, &mut symtab);
        write_str(name, &mut symtab);
    }
    let mut linking = Vec::new();
    write_uleb128_u32(2, &mut linking);
    linking.push(8);
    write_uleb128_u32(symtab.len() as u32, &mut linking);
    linking.extend_from_slice(&symtab);
    write_custom_section("linking", &linking, &mut wasm);
    // Empty `reloc.CODE` targeting Code section (ordinal 6: Type, Function, Table, Memory, Export, Element, Code).
    let mut reloc_buf = Vec::new();
    write_uleb128_u32(6, &mut reloc_buf);
    write_uleb128_u32(0, &mut reloc_buf);
    write_custom_section("reloc.CODE", &reloc_buf, &mut wasm);
    write_custom_section(SPLIT_POINTS_SECTION, b"feature_x_entry\tfeat_x\n", &mut wasm);
    Validator::new().validate_all(&wasm).expect("orphan fixture must validate");

    let hash = compute_profile_module_hash(&wasm);

    // Empty profile: unrecorded `feat_x_helper` must still land in `feat_x` (not `cold-0`).
    let empty_spec = ProfileSpec {
        profiles: vec![("empty.prof".into(), encode_binary_profile(hash, 5, &[0]))],
        default_keep: false,
        ..ProfileSpec::default()
    };
    let empty_out = split_wasm_bytes_with_profile(&wasm, true, None, &empty_spec)
        .expect("empty profile split");
    for bytes in empty_out.files.values() {
        Validator::new().validate_all(bytes).unwrap();
    }
    let feat_x_art = empty_out
        .manifest
        .chunks
        .iter()
        .find(|c| c.name == "feat_x")
        .expect("feat_x chunk");
    let feat_x_parsed = parse_wasm_module_owned(empty_out.files[&feat_x_art.file].clone()).unwrap();
    let feat_x_names: BTreeSet<&str> = feat_x_parsed.func_names.iter().map(|(_, n)| n).collect();
    assert!(feat_x_names.contains("feature_x_entry"));
    assert!(feat_x_names.contains("feat_x_helper"));
    assert!(feat_x_names.contains("feat_x_only"));

    // Recorded profile: `feat_x_helper` (reachable from orphan Table(0) slot) moves to `main`
    // (exported as bridge `_m0` for `feat_x`), while `feat_x_only` stays in `feat_x`.
    let recorded_spec = ProfileSpec {
        profiles: vec![("rec.prof".into(), encode_binary_profile(hash, 5, &[0b1_1111]))],
        default_keep: false,
        ..ProfileSpec::default()
    };
    let recorded_out = split_wasm_bytes_with_profile(&wasm, true, None, &recorded_spec)
        .expect("recorded profile split");
    for bytes in recorded_out.files.values() {
        Validator::new().validate_all(bytes).unwrap();
    }
    let main_parsed = parse_wasm_module_owned(recorded_out.files["main.wasm"].clone()).unwrap();
    let main_names: BTreeSet<&str> = main_parsed.func_names.iter().map(|(_, n)| n).collect();
    assert!(main_names.contains("orphan_table_cb"));
    assert!(main_parsed.exports.iter().any(|e| e.name == "_m0"));
    assert!(!main_names.contains("feat_x_only"));
    let rec_feat_x_art = recorded_out
        .manifest
        .chunks
        .iter()
        .find(|c| c.name == "feat_x")
        .expect("recorded feat_x chunk");
    let rec_feat_x_parsed =
        parse_wasm_module_owned(recorded_out.files[&rec_feat_x_art.file].clone()).unwrap();
    let rec_feat_x_defined: BTreeSet<&str> = rec_feat_x_parsed
        .func_names
        .iter()
        .filter(|&(f, _)| rec_feat_x_parsed.defined_func_offset(f).is_some())
        .map(|(_, n)| n)
        .collect();
    assert!(rec_feat_x_defined.contains("feature_x_entry"));
    assert!(rec_feat_x_defined.contains("feat_x_only"));
    assert!(!rec_feat_x_defined.contains("feat_x_helper"));
    assert!(rec_feat_x_parsed.imports.iter().any(|imp| imp.module == "m" && imp.name == "_m0"));
}

#[test]
fn loader_bridge_wasm_from_chunk_loader_is_valid_mvp_wasm() {
    const LOADER_BRIDGE_WASM: [u8; 48] = [
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00,
        0x01, 0x06, 0x01, 0x60, 0x02, 0x7F, 0x7F, 0x00,
        0x02, 0x07, 0x01, 0x01, 0x65, 0x01, 0x6C, 0x00, 0x00,
        0x03, 0x02, 0x01, 0x00,
        0x07, 0x05, 0x01, 0x01, 0x6C, 0x00, 0x01,
        0x0A, 0x0A, 0x01, 0x08, 0x00, 0x20, 0x00, 0x20, 0x01, 0x10, 0x00, 0x0B,
    ];
    Validator::new().validate_all(&LOADER_BRIDGE_WASM).expect("bridge wasm must validate");
}

#[test]
fn parse_split_cli_flags_for_instrument_and_profile() {
    let inst = parse(&svec(&["rune", "split", "--instrument", "in.wasm", "-o", "out.wasm"])).unwrap();
    assert_eq!(
        inst,
        Command::Split(SplitArgs {
            mode: SplitMode::Instrument {
                input: PathBuf::from("in.wasm"),
                output: PathBuf::from("out.wasm"),
            },
            manifest: None,
            stable_names: false,
        })
    );

    let prof = parse(&svec(&[
        "rune", "split", "in.wasm", "--out-dir", "dist",
        "--profile", "a.prof", "--profile=b.prof",
        "--keep", "*warm_*", "--no-default-keep",
        "--max-chunk-bytes", "4096", "--pre-opt",
    ]))
    .unwrap();
    assert_eq!(
        prof,
        Command::Split(SplitArgs {
            mode: SplitMode::SplitProfile {
                input: PathBuf::from("in.wasm"),
                out_dir: PathBuf::from("dist"),
                pre_opt: true,
                chunk_tag: None,
                profile: ProfileOptions {
                    profiles: vec![PathBuf::from("a.prof"), PathBuf::from("b.prof")],
                    keep: vec!["*warm_*".into()],
                    default_keep: false,
                    max_chunk_bytes: 4096,
                    previous_layout: None,
                    layout_out: None,
                    slots_out: None,
                },
            },
            manifest: None,
            stable_names: false,
        })
    );

    let prof_default = parse(&svec(&["rune", "split", "in.wasm", "-o", "dist", "--profile", "a.prof"])).unwrap();
    if let Command::Split(SplitArgs { mode: SplitMode::SplitProfile { profile, .. }, .. }) = prof_default {
        assert!(profile.default_keep);
        assert_eq!(profile.max_chunk_bytes, DEFAULT_MAX_CHUNK_BYTES);
    } else {
        panic!("expected SplitProfile");
    }

    assert!(parse(&svec(&["rune", "split", "in.wasm", "-o", "dist", "--keep", "*x*"])).is_err());
    assert!(parse(&svec(&["rune", "split", "in.wasm", "-o", "dist", "--profile", "a.prof", "--max-chunk-bytes", "0"])).is_err());
    assert!(parse(&svec(&["rune", "split", "--instrument", "in.wasm", "--out-dir", "dist"])).is_err());
    assert!(parse(&svec(&["rune", "split", "--finalize-manifest", "dist", "--profile", "a.prof"])).is_err());
}

fn build_many_cold_and_named_profile_fixture(cold_count: u32) -> Vec<u8> {
    // Defined funcs: 0 = main_entry (hot), 1 = code_entry (explicit "code"),
    // 2 = lists_entry (explicit "lists"), 3..3+cold_count = distinct cold_N funcs.
    let total_funcs = 3 + cold_count;
    let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
    let mut ord = 0u32;

    // Type (1): 0 = () -> i32
    write_section(1, &[0x01, 0x60, 0x00, 0x01, 0x7F], &mut wasm);
    ord += 1;

    // Function (3): all type 0
    let mut sec_fn = Vec::new();
    write_uleb128_u32(total_funcs, &mut sec_fn);
    sec_fn.resize(sec_fn.len() + total_funcs as usize, 0);
    write_section(3, &sec_fn, &mut wasm);
    ord += 1;

    // Table (4): 1 funcref table, initial = 1
    write_section(4, &[0x01, 0x70, 0x00, 0x01], &mut wasm);
    ord += 1;

    // Memory (5): 1 memory, initial = 1
    write_section(5, &[0x01, 0x00, 0x01], &mut wasm);
    ord += 1;

    // Export (7): main_entry (func 0), memory (mem 0)
    let mut sec_exp = Vec::new();
    write_uleb128_u32(2, &mut sec_exp);
    write_str("main_entry", &mut sec_exp);
    sec_exp.extend_from_slice(&[0x00, 0x00]);
    write_str("memory", &mut sec_exp);
    sec_exp.extend_from_slice(&[0x02, 0x00]);
    write_section(7, &sec_exp, &mut wasm);
    ord += 1;

    // Code (10)
    let code_ord = ord;
    let mut sec_code = Vec::new();
    let mut code_relocs = Vec::new();
    write_uleb128_u32(total_funcs, &mut sec_code);

    // 0: main_entry calls every explicit and cold function and sums them.
    {
        let mut body = vec![0x00, 0x41, 0x00];
        let mut relocs = Vec::new();
        for f in 1..total_funcs {
            body.push(0x10);
            let off = body.len();
            // Padded 5-byte uleb128 for R_WASM_FUNCTION_INDEX_LEB (0)
            let mut v = f;
            for j in 0..5 {
                let mut byte = (v & 0x7F) as u8;
                v >>= 7;
                if j < 4 {
                    byte |= 0x80;
                }
                body.push(byte);
            }
            relocs.push((0u8, off, f, None));
            body.push(0x6A); // i32.add
        }
        body.push(0x0B);
        push_body(&mut sec_code, &mut code_relocs, &body, &relocs);
    }

    // 1..total_funcs: distinct bodies (return 100 + f) so ICF never folds them.
    for f in 1..total_funcs {
        let mut body = vec![0x00, 0x41];
        write_sleb128_i64(i64::from(100 + f), &mut body);
        body.push(0x0B);
        push_body(&mut sec_code, &mut code_relocs, &body, &[]);
    }
    write_section(10, &sec_code, &mut wasm);

    // linking (v2)
    let mut symtab = Vec::new();
    write_uleb128_u32(total_funcs, &mut symtab);
    for f in 0..total_funcs {
        let name = match f {
            0 => "main_entry".to_string(),
            1 => "code_entry".to_string(),
            2 => "lists_entry".to_string(),
            n => format!("crate_{:02}::cold_{}", n - 3, n - 3),
        };
        symtab.push(0);
        write_uleb128_u32(0, &mut symtab);
        write_uleb128_u32(f, &mut symtab);
        write_str(&name, &mut symtab);
    }
    let mut linking = Vec::new();
    write_uleb128_u32(2, &mut linking);
    linking.push(8);
    write_uleb128_u32(symtab.len() as u32, &mut linking);
    linking.extend_from_slice(&symtab);
    write_custom_section("linking", &linking, &mut wasm);

    let mut reloc_sec = Vec::new();
    write_uleb128_u32(code_ord, &mut reloc_sec);
    write_uleb128_u32(code_relocs.len() as u32, &mut reloc_sec);
    for &(ty, off, sym, _) in &code_relocs {
        reloc_sec.push(ty);
        write_uleb128_u32(off, &mut reloc_sec);
        write_uleb128_u32(sym, &mut reloc_sec);
    }
    write_custom_section("reloc.CODE", &reloc_sec, &mut wasm);
    write_custom_section(SPLIT_POINTS_SECTION, b"code_entry\tcode\nlists_entry\tlists\n", &mut wasm);

    Validator::new().validate_all(&wasm).expect("multi-cold fixture must validate");
    wasm
}

fn extract_stub_chunk_and_slot_calls(main_wasm: &[u8]) -> Vec<(u32, u32)> {
    let mut loader_slot: Option<u32> = None;
    let mut imported_funcs = 0u32;
    let mut bodies: Vec<Vec<Operator<'_>>> = Vec::new();
    let mut loader_export_func: Option<u32> = None;

    for payload in Parser::new(0).parse_all(main_wasm) {
        match payload.expect("parse main wasm") {
            Payload::ImportSection(reader) => {
                for imp in reader {
                    if matches!(imp.expect("import").ty, wasmparser::TypeRef::Func(_)) {
                        imported_funcs += 1;
                    }
                }
            }
            Payload::ExportSection(reader) => {
                for exp in reader {
                    let exp = exp.expect("export");
                    if exp.name == LOADER_SLOT_EXPORT {
                        loader_export_func = Some(exp.index);
                    }
                }
            }
            Payload::CodeSectionEntry(body) => {
                let ops: Vec<Operator<'_>> = body
                    .get_operators_reader()
                    .expect("ops reader")
                    .into_iter()
                    .map(|op| op.expect("op"))
                    .collect();
                bodies.push(ops);
            }
            _ => {}
        }
    }

    if let Some(f_idx) = loader_export_func
        && let Some(ops) = bodies.get((f_idx - imported_funcs) as usize)
        && let Some(Operator::I32Const { value }) = ops.first()
    {
        loader_slot = Some(*value as u32);
    }
    let loader_slot = loader_slot.expect("main.wasm should export __rune_split_loader_slot");

    let mut pairs = Vec::new();
    for ops in &bodies {
        if let [
            Operator::I32Const { value: chunk_idx },
            Operator::I32Const { value: target_slot },
            Operator::I32Const { value: call_loader_slot },
            Operator::CallIndirect { .. },
            ..,
        ] = ops.as_slice()
            && *call_loader_slot as u32 == loader_slot
        {
            pairs.push((*chunk_idx as u32, *target_slot as u32));
        }
    }
    pairs
}

#[test]
fn finalize_manifest_preserves_profile_chunk_order_and_stub_indices() {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let tmp_dir = std::env::temp_dir().join(format!(
        "rune-cli-profile-finalize-{}-{}",
        std::process::id(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&tmp_dir).unwrap();
    struct CleanDir(PathBuf);
    impl Drop for CleanDir {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }
    let _guard = CleanDir(tmp_dir.clone());

    let wasm = build_many_cold_and_named_profile_fixture(11);
    let hash = compute_profile_module_hash(&wasm);
    // Only func 0 (main_entry) ran during startup.
    let spec = ProfileSpec {
        profiles: vec![("start.prof".into(), encode_binary_profile(hash, 14, &[0b0001]))],
        default_keep: false,
        max_chunk_bytes: 25,
        ..ProfileSpec::default()
    };
    let out = split_wasm_bytes_with_profile(&wasm, true, None, &spec).expect("profile split");
    let expected_names = vec![
        "code", "lists", "cold-0", "cold-1", "cold-2", "cold-3", "cold-4", "cold-5", "cold-6",
        "cold-7", "cold-8", "cold-9", "cold-10",
    ];
    let pre_names: Vec<&str> = out.manifest.chunks.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(pre_names, expected_names);

    for (file, bytes) in &out.files {
        fs::write(tmp_dir.join(file), bytes).unwrap();
    }
    fs::write(tmp_dir.join("split-manifest.json"), out.manifest.to_json_string().unwrap()).unwrap();

    // Unmodified finalize keeps exact chunk order and build_id.
    let fin_same = finalize_manifest_dir(&tmp_dir, None).expect("finalize unmodified");
    let fin_same_names: Vec<&str> = fin_same.chunks.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(fin_same_names, expected_names);
    assert_eq!(fin_same.build_id, out.manifest.build_id);

    // Simulate post-opt change to cold-10, then finalize again.
    let cold10_idx = expected_names.iter().position(|&n| n == "cold-10").unwrap();
    let old_cold10_file = fin_same.chunks[cold10_idx].file.clone();
    let mut cold10_bytes = fs::read(tmp_dir.join(&old_cold10_file)).unwrap();
    write_custom_section("opt_sim", b"optimized", &mut cold10_bytes);
    Validator::new().validate_all(&cold10_bytes).unwrap();
    fs::write(tmp_dir.join(&old_cold10_file), &cold10_bytes).unwrap();

    let fin = finalize_manifest_dir(&tmp_dir, None).expect("finalize after opt");
    let fin_names: Vec<&str> = fin.chunks.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(fin_names, expected_names);
    assert_ne!(fin.build_id, fin_same.build_id);
    assert_ne!(fin.chunks[cold10_idx].file, old_cold10_file);

    // Every placeholder stub in main.wasm must still point to the finalized chunk owning its slot.
    let main_bytes = fs::read(tmp_dir.join(&fin.main.file)).unwrap();
    let stubs = extract_stub_chunk_and_slot_calls(&main_bytes);
    assert_eq!(stubs.len(), 11, "expected 11 cold stubs, got {stubs:?}");
    for (chunk_idx, target_slot) in stubs {
        let entry = fin
            .chunks
            .get(chunk_idx as usize)
            .unwrap_or_else(|| panic!("stub chunk_idx {chunk_idx} out of range"));
        let chunk_bytes = fs::read(tmp_dir.join(&entry.file)).unwrap();
        let slots = active_table_slots(&chunk_bytes);
        assert!(
            slots.contains(&target_slot),
            "stub ({chunk_idx}, {target_slot}) mapped to `{}` which populates slots {slots:?}",
            entry.name
        );
    }
}
