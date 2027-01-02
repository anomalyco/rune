//! Unit tests for `--stable-names`, crate-grouped `cold-N` packing, and `--previous-layout` /
//! `--layout-out` sidecars (#12816).

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::PathBuf;

use wasmparser::Validator;

use crate::args::{Command, parse};
use crate::split::abi::SPLIT_POINTS_SECTION;
use crate::split::bridge::{MAIN_FUNC_BRIDGE_PREFIX, stable_bridge_name};
use crate::split::patch::{write_custom_section, write_section, write_str, write_uleb128_u32};
use crate::split::profile::{
    LAYOUT_HEADER, ProfileOptions, ProfileSpec, SLOTS_HEADER, SlotMapEntry,
    compute_profile_module_hash, encode_binary_profile, format_cold_layout, format_slot_map,
    parse_cold_layout, parse_slot_map, symbol_crate_group,
};
use crate::split::reloc::parse_wasm_module_owned;
use crate::split::{
    SplitArgs, SplitMode, SplitOptions, split_wasm_bytes_with_options,
    split_wasm_file_with_profile,
};

fn svec(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

/// Builds a minimal valid `--emit-relocs` Wasm module of `() -> i32` functions with `linking` v2
/// symbol names and an empty `reloc.CODE` section.
fn build_fn_module(funcs: &[(&str, Vec<u8>)], split_points: Option<&str>) -> Vec<u8> {
    let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
    let mut ord = 0u32;

    // Type (1): 0 = () -> i32
    write_section(1, &[0x01, 0x60, 0x00, 0x01, 0x7F], &mut wasm);
    ord += 1;

    // Function (3)
    let mut sec_fn = Vec::new();
    write_uleb128_u32(funcs.len() as u32, &mut sec_fn);
    for _ in funcs {
        write_uleb128_u32(0, &mut sec_fn);
    }
    write_section(3, &sec_fn, &mut wasm);
    ord += 1;

    // Table (4): funcref min 1
    write_section(4, &[0x01, 0x70, 0x00, 0x01], &mut wasm);
    ord += 1;

    // Export (7): main_entry (func 0) and __indirect_function_table (table 0)
    let mut sec_exp = Vec::new();
    write_uleb128_u32(2, &mut sec_exp);
    write_str("main_entry", &mut sec_exp);
    sec_exp.push(0x00);
    write_uleb128_u32(0, &mut sec_exp);
    write_str("__indirect_function_table", &mut sec_exp);
    sec_exp.push(0x01);
    write_uleb128_u32(0, &mut sec_exp);
    write_section(7, &sec_exp, &mut wasm);
    ord += 1;

    // Code (10)
    let code_ord = ord;
    let mut sec_code = Vec::new();
    write_uleb128_u32(funcs.len() as u32, &mut sec_code);
    for (_, body) in funcs {
        write_uleb128_u32(body.len() as u32, &mut sec_code);
        sec_code.extend_from_slice(body);
    }
    write_section(10, &sec_code, &mut wasm);

    // linking (v2)
    let mut symtab = Vec::new();
    write_uleb128_u32(funcs.len() as u32, &mut symtab);
    for (i, (name, _)) in funcs.iter().enumerate() {
        symtab.push(0); // SYMTAB_FUNCTION
        write_uleb128_u32(0, &mut symtab);
        write_uleb128_u32(i as u32, &mut symtab);
        write_str(name, &mut symtab);
    }
    let mut linking = Vec::new();
    write_uleb128_u32(2, &mut linking);
    linking.push(8); // WASM_SYMBOL_TABLE
    write_uleb128_u32(symtab.len() as u32, &mut linking);
    linking.extend_from_slice(&symtab);
    write_custom_section("linking", &linking, &mut wasm);

    // Empty reloc.CODE targeting the Code section.
    let mut reloc_code = Vec::new();
    write_uleb128_u32(code_ord, &mut reloc_code);
    write_uleb128_u32(0, &mut reloc_code);
    write_custom_section("reloc.CODE", &reloc_code, &mut wasm);

    if let Some(sp) = split_points {
        write_custom_section(SPLIT_POINTS_SECTION, sp.as_bytes(), &mut wasm);
    }

    Validator::new().validate_all(&wasm).expect("fixture wasm must validate");
    wasm
}

fn padded_const_body(val: u8, nops: usize) -> Vec<u8> {
    let mut b = Vec::with_capacity(4 + nops);
    b.push(0x00); // 0 locals
    for _ in 0..nops {
        b.push(0x01); // nop
    }
    b.push(0x41); // i32.const (val < 64 fits in 1-byte SLEB128)
    b.push(val);
    b.push(0x0B); // end
    b
}

#[test]
fn stable_bridge_name_is_deterministic_and_lengthens_on_collision() {
    let mut used = HashSet::new();
    let first = stable_bridge_name(MAIN_FUNC_BRIDGE_PREFIX, b"my_crate::helper", &mut used);
    assert!(first.starts_with("_m"));
    assert_eq!(first.len(), 2 + 6);
    assert!(first[2..].bytes().all(|b| b.is_ascii_alphanumeric()));

    // Pre-occupying the 6-char prefix forces lengthening to 7 chars (still base-62).
    let second = stable_bridge_name(MAIN_FUNC_BRIDGE_PREFIX, b"my_crate::helper", &mut used);
    assert_eq!(second.len(), first.len() + 1);
    assert!(second.starts_with(&first));

    // Fresh set reproduces the exact same 6-char name regardless of unrelated entries.
    let mut other = HashSet::new();
    let _ = stable_bridge_name(MAIN_FUNC_BRIDGE_PREFIX, b"aaa::unrelated", &mut other);
    assert_eq!(
        stable_bridge_name(MAIN_FUNC_BRIDGE_PREFIX, b"my_crate::helper", &mut other),
        first
    );
}

#[test]
fn stable_names_keeps_untouched_chunk_byte_identical_when_earlier_bridge_is_added() {
    let sp = "alpha_entry\talpha\nbeta_entry\tbeta\n";
    let wasm_a = build_fn_module(
        &[
            ("main_entry", vec![0x00, 0x10, 1, 0x1A, 0x10, 2, 0x1A, 0x10, 3, 0x0B]),
            ("helper_z", vec![0x00, 0x41, 10, 0x0B]),
            ("alpha_entry", vec![0x00, 0x41, 20, 0x0B]),
            ("beta_entry", vec![0x00, 0x10, 1, 0x41, 1, 0x6A, 0x0B]),
        ],
        Some(sp),
    );
    // Insert `helper_a` before `helper_z` and call it from `alpha_entry` only; `beta_entry` still
    // calls only `helper_z`.
    let wasm_b = build_fn_module(
        &[
            ("main_entry", vec![0x00, 0x10, 1, 0x1A, 0x10, 2, 0x1A, 0x10, 3, 0x1A, 0x10, 4, 0x0B]),
            ("helper_a", vec![0x00, 0x41, 7, 0x0B]),
            ("helper_z", vec![0x00, 0x41, 10, 0x0B]),
            ("alpha_entry", vec![0x00, 0x10, 1, 0x41, 20, 0x6A, 0x0B]),
            ("beta_entry", vec![0x00, 0x10, 2, 0x41, 1, 0x6A, 0x0B]),
        ],
        Some(sp),
    );

    // Default ranked mode shifts `helper_z` from `_m0` to `_m1`, rewriting `beta`.
    let ranked = SplitOptions::default();
    let r_a = split_wasm_bytes_with_options(&wasm_a, &ranked, None).unwrap();
    let r_b = split_wasm_bytes_with_options(&wasm_b, &ranked, None).unwrap();
    let r_beta_a = r_a.manifest.chunks.iter().find(|c| c.name == "beta").unwrap();
    let r_beta_b = r_b.manifest.chunks.iter().find(|c| c.name == "beta").unwrap();
    assert_ne!(r_beta_a.file, r_beta_b.file);

    // `--stable-names` keeps `beta`'s filename, hash, and raw bytes identical.
    let stable = SplitOptions { stable_names: true, ..SplitOptions::default() };
    let s_a = split_wasm_bytes_with_options(&wasm_a, &stable, None).unwrap();
    let s_b = split_wasm_bytes_with_options(&wasm_b, &stable, None).unwrap();
    let s_beta_a = s_a.manifest.chunks.iter().find(|c| c.name == "beta").unwrap();
    let s_beta_b = s_b.manifest.chunks.iter().find(|c| c.name == "beta").unwrap();
    assert_eq!(s_beta_a.file, s_beta_b.file);
    assert_eq!(s_beta_a.hash, s_beta_b.hash);
    assert_eq!(s_a.files[&s_beta_a.file], s_b.files[&s_beta_b.file]);
}

#[test]
fn symbol_crate_group_parses_demangled_legacy_and_v0_names() {
    assert_eq!(symbol_crate_group(None), "");
    assert_eq!(symbol_crate_group(Some("plain_c_fn")), "");
    assert_eq!(symbol_crate_group(Some("my_crate::sub::func")), "my_crate");
    assert_eq!(symbol_crate_group(Some("<my_crate::Foo as core::fmt::Debug>::fmt")), "my_crate");
    assert_eq!(symbol_crate_group(Some("_ZN8my_crate3sub4func17h0123456789abcdefE")), "my_crate");
    assert_eq!(
        symbol_crate_group(Some("_ZN43_$LT$my_crate..Foo$u20$as$u20$core..fmt$GT$3fmtE")),
        "my_crate"
    );
    assert_eq!(
        symbol_crate_group(Some("_RNvMsa_C6blake3NtB_10ChunkState6update")),
        "blake3"
    );
    assert_eq!(symbol_crate_group(Some("_RNvCs1234_8my_crate3foo")), "my_crate");
    assert_eq!(symbol_crate_group(Some("_RINvCs1_3foo3barINtB2_3BazEE")), "foo");
}

#[test]
fn crate_grouped_cold_packing_and_previous_layout_preserve_sibling_chunk() {
    // Each padded function costs (4 + nops + 16) = 20 + nops bytes.
    // With nops = 20 -> 40 bytes each; max_chunk_bytes = 90.
    // Build A: alpha::f1 (40), beta::g1 (40), beta::g2 (40).
    // Greedy-by-function would split beta across cold-0 [alpha::f1, beta::g1] and cold-1 [beta::g2].
    // Crate-grouped keeps alpha in cold-0 [alpha::f1] and beta together in cold-1 [beta::g1, beta::g2].
    let wasm_a = build_fn_module(
        &[
            ("main_entry", vec![0x00, 0x10, 1, 0x1A, 0x10, 2, 0x1A, 0x10, 3, 0x0B]),
            ("alpha::f1", padded_const_body(1, 20)),
            ("beta::g1", padded_const_body(2, 20)),
            ("beta::g2", padded_const_body(3, 20)),
        ],
        None,
    );
    let hash_a = compute_profile_module_hash(&wasm_a);
    let opts = SplitOptions { pre_opt: true, stable_names: true, ..SplitOptions::default() };
    let spec_a = ProfileSpec {
        profiles: vec![("a.prof".into(), encode_binary_profile(hash_a, 4, &[0b0001]))],
        default_keep: false,
        max_chunk_bytes: 90,
        ..ProfileSpec::default()
    };
    let out_a = split_wasm_bytes_with_options(&wasm_a, &opts, Some(&spec_a)).unwrap();
    assert_eq!(out_a.manifest.chunks.len(), 2);
    let chunk_syms = |bytes: &[u8]| -> BTreeSet<String> {
        parse_wasm_module_owned(bytes.to_vec())
            .unwrap()
            .func_names
            .iter()
            .map(|(_, n)| n.to_string())
            .collect()
    };
    assert_eq!(
        chunk_syms(&out_a.files[&out_a.manifest.chunks[0].file]),
        BTreeSet::from(["alpha::f1".to_string()])
    );
    assert_eq!(
        chunk_syms(&out_a.files[&out_a.manifest.chunks[1].file]),
        BTreeSet::from(["beta::g1".to_string(), "beta::g2".to_string()])
    );

    // Build B: add `alpha::f2` (40 bytes, called only by `alpha::f1`). `alpha` stays in `cold-0`
    // (80 <= 90) with no new cross-chunk dispatch slot, so `beta` in `cold-1` is byte-identical.
    let mut alpha_f1 = vec![0x00, 0x10, 4, 0x1A];
    alpha_f1.extend(std::iter::repeat_n(0x01, 17));
    alpha_f1.extend_from_slice(&[0x41, 1, 0x0B]);
    let wasm_b = build_fn_module(
        &[
            ("main_entry", vec![0x00, 0x10, 1, 0x1A, 0x10, 2, 0x1A, 0x10, 3, 0x0B]),
            ("alpha::f1", alpha_f1.clone()),
            ("beta::g1", padded_const_body(2, 20)),
            ("beta::g2", padded_const_body(3, 20)),
            ("alpha::f2", padded_const_body(4, 20)),
        ],
        None,
    );
    let hash_b = compute_profile_module_hash(&wasm_b);
    let spec_b = ProfileSpec {
        profiles: vec![("b.prof".into(), encode_binary_profile(hash_b, 5, &[0b00001]))],
        default_keep: false,
        max_chunk_bytes: 90,
        ..ProfileSpec::default()
    };
    let out_b = split_wasm_bytes_with_options(&wasm_b, &opts, Some(&spec_b)).unwrap();
    let beta_a = out_a.manifest.chunks.iter().find(|c| c.name == "cold-1").unwrap();
    let beta_b = out_b.manifest.chunks.iter().find(|c| c.name == "cold-1").unwrap();
    assert_eq!(beta_a.file, beta_b.file);
    assert_eq!(out_a.files[&beta_a.file], out_b.files[&beta_b.file]);

    // Build C: with `--previous-layout`, overflowing `alpha` into `cold-2` keeps `beta` pinned to
    // `cold-1` instead of renumbering it to `cold-2`.
    let layout_text = format_cold_layout(&[
        ("cold-0".into(), vec!["alpha::f1".into()]),
        ("cold-1".into(), vec!["beta::g1".into(), "beta::g2".into()]),
    ]);
    assert!(layout_text.starts_with(LAYOUT_HEADER));
    let prev: BTreeMap<String, String> = parse_cold_layout(&layout_text).unwrap();
    let wasm_c = build_fn_module(
        &[
            ("main_entry", vec![0x00, 0x10, 1, 0x1A, 0x10, 2, 0x1A, 0x10, 3, 0x0B]),
            ("alpha::f1", alpha_f1),
            ("beta::g1", padded_const_body(2, 20)),
            ("beta::g2", padded_const_body(3, 20)),
            ("alpha::f2", padded_const_body(4, 40)),
        ],
        None,
    );
    let hash_c = compute_profile_module_hash(&wasm_c);
    let spec_c = ProfileSpec {
        profiles: vec![("c.prof".into(), encode_binary_profile(hash_c, 5, &[0b00001]))],
        default_keep: false,
        max_chunk_bytes: 90,
        previous_layout: Some(prev.clone()),
        ..ProfileSpec::default()
    };
    let out_c = split_wasm_bytes_with_options(&wasm_c, &opts, Some(&spec_c)).unwrap();
    let beta_c = out_c.manifest.chunks.iter().find(|c| c.name == "cold-1").unwrap();
    assert_eq!(
        chunk_syms(&out_c.files[&beta_c.file]),
        BTreeSet::from(["beta::g1".to_string(), "beta::g2".to_string()])
    );
    assert!(out_c.manifest.chunks.iter().any(|c| c.name == "cold-2"));

    // Build D: adding a new cold crate `zeta::h1` grows `main`'s Table(0), yet `--stable-names`
    // clamps `cold-1`'s imported table limit so `beta` stays byte-identical to Build A.
    let wasm_d = build_fn_module(
        &[
            ("main_entry", vec![0x00, 0x10, 1, 0x1A, 0x10, 2, 0x1A, 0x10, 3, 0x1A, 0x10, 4, 0x0B]),
            ("alpha::f1", padded_const_body(1, 20)),
            ("beta::g1", padded_const_body(2, 20)),
            ("beta::g2", padded_const_body(3, 20)),
            ("zeta::h1", padded_const_body(5, 20)),
        ],
        None,
    );
    let hash_d = compute_profile_module_hash(&wasm_d);
    let spec_d = ProfileSpec {
        profiles: vec![("d.prof".into(), encode_binary_profile(hash_d, 5, &[0b00001]))],
        default_keep: false,
        max_chunk_bytes: 90,
        previous_layout: Some(prev),
        ..ProfileSpec::default()
    };
    let out_d = split_wasm_bytes_with_options(&wasm_d, &opts, Some(&spec_d)).unwrap();
    let beta_d = out_d.manifest.chunks.iter().find(|c| c.name == "cold-1").unwrap();
    assert_eq!(beta_a.file, beta_d.file);
    assert_eq!(out_a.files[&beta_a.file], out_d.files[&beta_d.file]);
}

#[test]
fn parse_cold_layout_rejects_malformed_and_unsafe_lines() {
    assert!(parse_cold_layout("cold-0\tfoo::bar\n").is_ok());
    assert!(parse_cold_layout("no_tab_here\n").is_err());
    assert!(parse_cold_layout("../evil\tfoo\n").is_err());
    assert!(parse_cold_layout("cold-abc\tfoo\n").is_err());
    assert!(parse_cold_layout("cold-0\t\n").is_err());
}

#[test]
fn parse_split_cli_flags_for_stable_names_and_layout_sidecars() {
    let parsed = parse(&svec(&[
        "rune", "split", "in.wasm", "-o", "dist",
        "--stable-names", "--profile", "a.prof",
        "--previous-layout", "prev.layout", "--layout-out=next.layout",
        "--slots-out=slots.tsv",
    ]))
    .unwrap();
    assert_eq!(
        parsed,
        Command::Split(SplitArgs {
            mode: SplitMode::SplitProfile {
                input: PathBuf::from("in.wasm"),
                out_dir: PathBuf::from("dist"),
                pre_opt: false,
                chunk_tag: None,
                profile: ProfileOptions {
                    profiles: vec![PathBuf::from("a.prof")],
                    keep: Vec::new(),
                    default_keep: true,
                    max_chunk_bytes: crate::split::profile::DEFAULT_MAX_CHUNK_BYTES,
                    previous_layout: Some(PathBuf::from("prev.layout")),
                    layout_out: Some(PathBuf::from("next.layout")),
                    slots_out: Some(PathBuf::from("slots.tsv")),
                },
            },
            manifest: None,
            stable_names: true,
        })
    );
    assert!(parse(&svec(&["rune", "split", "in.wasm", "-o", "dist", "--layout-out", "x"])).is_err());
    assert!(parse(&svec(&["rune", "split", "in.wasm", "-o", "dist", "--slots-out", "x"])).is_err());
    assert!(parse(&svec(&["rune", "split", "--finalize-manifest", "dist", "--slots-out", "x"])).is_err());
    assert!(parse(&svec(&["rune", "split", "--instrument", "in.wasm", "-o", "out.wasm", "--slots-out", "x"])).is_err());
    assert!(parse(&svec(&["rune", "split", "--finalize-manifest", "dist", "--stable-names"])).is_err());
    assert!(parse(&svec(&["rune", "split", "--instrument", "in.wasm", "-o", "out.wasm", "--stable-names"])).is_err());
    assert!(parse(&svec(&["rune", "split", "in.wasm", "-o", "dist", "--stable-names=true"])).is_err());
}

#[test]
fn parse_and_format_slot_map_round_trip_and_reject_malformed_lines() {
    let entries = vec![
        SlotMapEntry { slot: 2, chunk: "cold-0".into(), symbol: "alpha::cold_one".into() },
        SlotMapEntry { slot: 5, chunk: "cold-1".into(), symbol: "beta::cold_two".into() },
    ];
    let formatted = format_slot_map(&entries);
    assert!(formatted.starts_with(SLOTS_HEADER));
    let parsed = parse_slot_map(&formatted).unwrap();
    assert_eq!(
        parsed,
        BTreeMap::from([
            (2u32, ("cold-0".to_string(), "alpha::cold_one".to_string())),
            (5u32, ("cold-1".to_string(), "beta::cold_two".to_string())),
        ])
    );

    assert!(parse_slot_map("not_a_tab\n").is_err());
    assert!(parse_slot_map("2\tcold-0\n").is_err());
    assert!(parse_slot_map("abc\tcold-0\tfoo\n").is_err());
    assert!(parse_slot_map("2\t../evil\tfoo\n").is_err());
    assert!(parse_slot_map("2\tcold-0\t\n").is_err());
}

#[test]
fn slots_out_writes_every_placeholder_stub_slot_chunk_and_symbol() {
    // main_entry calls cold functions `alpha::f1` and `beta::g1`, while `beta::g2` is called only
    // from `beta::g1` (so `beta::g2` has no stub, while `alpha::f1` and `beta::g1` do).
    let wasm = build_fn_module(
        &[
            ("main_entry", vec![0x00, 0x10, 1, 0x1A, 0x10, 2, 0x0B]),
            ("alpha::f1", padded_const_body(1, 20)),
            ("beta::g1", vec![0x00, 0x10, 3, 0x0B]),
            ("beta::g2", padded_const_body(2, 20)),
        ],
        None,
    );
    let tmp = std::env::temp_dir().join(format!(
        "rune-cli-slots-out-{}-{}",
        std::process::id(),
        rune_core::time::system_now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&tmp).unwrap();
    let in_wasm = tmp.join("in.wasm");
    let prof_path = tmp.join("start.prof");
    let out_dir = tmp.join("dist");
    let layout_path = tmp.join("sidecars/layout.tsv");
    let slots_path = tmp.join("sidecars/slots.tsv");

    std::fs::write(&in_wasm, &wasm).unwrap();
    let hash = compute_profile_module_hash(&wasm);
    std::fs::write(&prof_path, encode_binary_profile(hash, 4, &[0b0001])).unwrap();

    let opts = ProfileOptions {
        profiles: vec![prof_path],
        keep: Vec::new(),
        default_keep: false,
        max_chunk_bytes: 4096,
        previous_layout: None,
        layout_out: Some(layout_path.clone()),
        slots_out: Some(slots_path.clone()),
    };
    split_wasm_file_with_profile(&in_wasm, &out_dir, false, None, None, &opts).unwrap();

    let layout_text = std::fs::read_to_string(&layout_path).unwrap();
    assert!(layout_text.starts_with(LAYOUT_HEADER));
    let layout_map = parse_cold_layout(&layout_text).unwrap();
    assert!(layout_map.contains_key("alpha::f1"));
    assert!(layout_map.contains_key("beta::g1"));
    assert!(layout_map.contains_key("beta::g2"));

    let slots_text = std::fs::read_to_string(&slots_path).unwrap();
    assert!(slots_text.starts_with(SLOTS_HEADER));
    let slot_map = parse_slot_map(&slots_text).unwrap();
    let syms: BTreeSet<&str> = slot_map.values().map(|(_, s)| s.as_str()).collect();
    assert_eq!(syms, BTreeSet::from(["alpha::f1", "beta::g1"]));
    for (chunk, sym) in slot_map.values() {
        assert_eq!(layout_map.get(sym), Some(chunk));
    }

    std::fs::remove_dir_all(&tmp).ok();
}
