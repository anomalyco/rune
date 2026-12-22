//! Unit and end-to-end tests for frequency-ranked bijective base-62 bridge export naming.

use std::collections::{BTreeMap, HashSet};

use wasmparser::{ExternalKind, KnownCustom, Name, Parser, Payload, Validator};

use crate::CliError;
use crate::split::abi::{
    BUILD_ID_SECTION, MAIN_IMPORT_MODULE, MAIN_MODULE_NAME, SHARED_IMPORT_MODULE,
    SPLIT_POINTS_SECTION,
};
use crate::split::bridge::{
    GENERIC_WRAPPER_PREFIX, ImporterCounts, MAIN_FUNC_BRIDGE_PREFIX, ModuleStampCursor,
    count_generic_wrapper_ranks, encode_ranked_export_name, next_bridge_name, rank_by_symbol,
};
use crate::split::dense::DenseBitSet;
use crate::split::emit::{
    append_build_id_validated_in_place, read_build_id, stamp_build_id, strip_build_id_section,
    strip_build_id_section_in_place,
};
use crate::split::graph::{OwnerSlot, SplitPlan};
use crate::split::manifest::{run_parallel_lpt, try_run_parallel_lpt};
use crate::split::names::DenseNames;
use crate::split::patch::{
    encode_sleb128_i32_padded5, encode_uleb128_u32_padded5, sleb128_len, uleb128_len,
    write_custom_section, write_section, write_sleb128_i64, write_str, write_streamed_section,
    write_uleb128_u32,
};
use crate::split::plan::ModulePlan;
use crate::split::reloc::{ParsedModule, parse_wasm_module, parse_wasm_module_owned};
use crate::split::{split_wasm_bytes, split_wasm_bytes_with_tag, split_wasm_owned_with_tag};

#[test]
fn bijective_base62_boundaries_monotonicity_and_suffix_disjointness() {
    let cases = [
        (0u32, "0"),
        (9, "9"),
        (10, "A"),
        (35, "Z"),
        (36, "a"),
        (61, "z"),
        (62, "00"),
        (63, "01"),
        (123, "0z"),
        (124, "10"),
        (3_905, "zz"),
        (3_906, "000"),
        (3_907, "001"),
        (242_233, "zzz"),
        (242_234, "0000"),
        (u32::MAX, "3feEB3"),
    ];
    for (rank, expected) in cases {
        assert_eq!(encode_ranked_export_name("", rank), expected, "rank {rank}");
    }
    assert_eq!(encode_ranked_export_name("_m", 0), "_m0");
    assert_eq!(encode_ranked_export_name("_w", 61), "_wz");
    assert_eq!(encode_ranked_export_name("_h", 62), "_h00");

    let mut seen = HashSet::with_capacity(4_500);
    let mut prev_len = 0usize;
    for rank in 0..4_500u32 {
        let name = encode_ranked_export_name(MAIN_FUNC_BRIDGE_PREFIX, rank);
        assert!(name.starts_with(MAIN_FUNC_BRIDGE_PREFIX));
        assert!(name.as_bytes()[2..].iter().all(u8::is_ascii_alphanumeric), "{name}");
        assert!(name.len() >= prev_len, "length regressed at rank {rank}: {name}");
        prev_len = name.len();
        assert!(seen.insert(name), "duplicate primary name at rank {rank}");
    }
    // Disambiguation suffixes (`_1`, `_2`) insert `_` at index >= 3, disjoint from `[0-9A-Za-z]+`.
    for rank in [0u32, 61, 62, 123, 3_905, 3_906, 4_499] {
        let base = encode_ranked_export_name(MAIN_FUNC_BRIDGE_PREFIX, rank);
        assert!(!seen.contains(&format!("{base}_1")));
        assert!(!seen.contains(&format!("{base}_2")));
    }
}

#[test]
fn importer_counts_and_cursor_deduplicate_within_module_and_respect_limit() {
    let mut cursor = ModuleStampCursor::new();
    let s1 = cursor.stamp_for(OwnerSlot::Shared);
    assert_eq!(cursor.stamp_for(OwnerSlot::Shared), s1);
    let c0 = cursor.stamp_for(OwnerSlot::Chunk(0));
    assert_eq!(cursor.stamp_for(OwnerSlot::Chunk(0)), c0);
    let c2 = cursor.stamp_for(OwnerSlot::Chunk(2));
    assert!(s1 > 0 && c0 > s1 && c2 > c0);

    let mut counts = ImporterCounts::with_limit(4);
    counts.record(1, s1);
    counts.record(1, s1);
    counts.record_all(&[1, 2, 2], c0);
    counts.record(2, c2);
    counts.record(99, c2); // out of limit: ignored without growing
    assert_eq!((counts.count(0), counts.count(1), counts.count(2), counts.count(99)), (0, 2, 2, 0));
    assert_eq!(ImporterCounts::new().count(0), 0);
}

#[test]
fn rank_by_symbol_tie_breaks_unnamed_fallbacks_and_wrapper_rank_count() {
    let mut ids = DenseBitSet::new();
    for id in [0u32, 1, 2, 3, 4] {
        ids.insert(id);
    }
    let mut names = DenseNames::with_limit(5);
    names.insert(0, "beta".into());
    names.insert(1, "alpha".into());
    names.insert(2, "alpha".into());
    names.insert(3, "zeta".into());
    // id 4 intentionally unnamed

    let mut counts = ImporterCounts::with_limit(5);
    for stamp in 1..=3 {
        counts.record(3, stamp);
    }
    for stamp in 1..=2 {
        counts.record(0, stamp);
        counts.record(1, stamp);
        counts.record(2, stamp);
        counts.record(4, stamp);
    }
    assert_eq!(rank_by_symbol(&ids, &names, &counts), vec![3, 4, 1, 2, 0]);

    let mut used = HashSet::from(["_m0".to_string()]);
    let mut rank = 0u32;
    assert_eq!(next_bridge_name("_m", true, &mut rank, "__rune_main_fn_", 3, &mut used), "_m0_1");
    assert_eq!(next_bridge_name("_m", false, &mut rank, "__rune_main_fn_", 4, &mut used), "__rune_main_fn_4");
    assert_eq!(next_bridge_name("_m", true, &mut rank, "__rune_main_fn_", 1, &mut used), "_m1");
    assert_eq!(rank, 2);

    let wrappers = ["_h0", "_w0_1", "__rune_gen_9", "_w1", "__rune_host_0"];
    assert_eq!(count_generic_wrapper_ranks(wrappers.into_iter()), 2);
    assert_eq!(encode_ranked_export_name(GENERIC_WRAPPER_PREFIX, 2), "_w2");
}

#[derive(Default)]
struct Inspected {
    imports: Vec<(String, String)>,
    exports: BTreeMap<String, (ExternalKind, u32)>,
    func_names: BTreeMap<u32, String>,
}

fn inspect(bytes: &[u8]) -> Inspected {
    Validator::new().validate_all(bytes).expect("valid wasm");
    let mut out = Inspected::default();
    for payload in Parser::new(0).parse_all(bytes) {
        match payload.expect("parse wasm") {
            Payload::ImportSection(r) => {
                for imp in r {
                    let imp = imp.expect("imp");
                    out.imports.push((imp.module.to_string(), imp.name.to_string()));
                }
            }
            Payload::ExportSection(r) => {
                for exp in r {
                    let exp = exp.expect("exp");
                    out.exports.insert(exp.name.to_string(), (exp.kind, exp.index));
                }
            }
            Payload::CustomSection(c) => {
                if let KnownCustom::Name(reader) = c.as_known() {
                    for sub in reader {
                        if let Name::Function(map) = sub.expect("name sub") {
                            for n in map {
                                let n = n.expect("fn name");
                                out.func_names.insert(n.index, n.name.to_string());
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn export_func_name<'a>(module: &'a Inspected, exp_name: &str) -> Option<&'a str> {
    let (_, idx) = module.exports.get(exp_name).unwrap_or_else(|| panic!("missing export {exp_name}"));
    module.func_names.get(idx).map(String::as_str)
}

fn push_body(code: &mut Vec<u8>, relocs: &mut Vec<(u32, u32)>, body: &[u8], calls: &[(usize, u32)]) {
    write_uleb128_u32(body.len() as u32, code);
    let base = code.len();
    code.extend_from_slice(body);
    for &(off, sym) in calls {
        relocs.push(((base + off) as u32, sym));
    }
}

fn build_multi_chunk_fixture() -> Vec<u8> {
    // 2 host imports (0: h_cold, 1: h_hot) + 9 defined funcs (2..=10), all () -> ().
    let (h_cold, h_hot) = (0u32, 1u32);
    let (entry, cold_a, warm_b, hot_c, sh_cold, sh_hot, alpha, beta, gamma) = (2, 3, 4, 5, 6, 7, 8, 9, 10);
    let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
    write_section(1, &[0x01, 0x60, 0x00, 0x00], &mut wasm); // ord 0: ty 0 = () -> ()
    let mut imp = vec![0x02];
    for name in ["h_cold", "h_hot"] {
        write_str("env", &mut imp);
        write_str(name, &mut imp);
        imp.extend_from_slice(&[0x00, 0x00]);
    }
    write_section(2, &imp, &mut wasm); // ord 1
    write_section(3, &[0x09, 0, 0, 0, 0, 0, 0, 0, 0, 0], &mut wasm); // ord 2
    write_section(4, &[0x01, 0x70, 0x00, 0x04], &mut wasm); // ord 3
    write_section(6, &[0x02, 0x7F, 0x00, 0x41, 0x01, 0x0B, 0x7F, 0x00, 0x41, 0x02, 0x0B], &mut wasm); // ord 4
    let mut exp = vec![0x01];
    write_str("main_entry", &mut exp);
    exp.extend_from_slice(&[0x00, entry as u8]);
    write_section(7, &exp, &mut wasm); // ord 5

    let (mut code, mut relocs) = (vec![0x09], Vec::new());
    let mut emit = |prefix: &[u8], targets: &[u32]| {
        let mut body = vec![0x00];
        body.extend_from_slice(prefix);
        let mut calls = Vec::new();
        for &t in targets {
            body.push(0x10);
            calls.push((body.len(), t));
            body.extend_from_slice(&encode_uleb128_u32_padded5(t));
        }
        body.push(0x0B);
        push_body(&mut code, &mut relocs, &body, &calls);
    };
    emit(&[], &[cold_a, warm_b, hot_c, alpha, beta, gamma]); // entry
    emit(&[0x41, 11, 0x1A], &[]); // cold_a (distinct body avoids ICF)
    emit(&[0x41, 22, 0x1A], &[]); // warm_b
    emit(&[0x41, 33, 0x1A], &[]); // hot_c
    let pad_sh = |v: u8| { let mut p = vec![0x01; 60]; p.extend_from_slice(&[0x41, v, 0x1A]); p };
    emit(&pad_sh(44), &[warm_b]); // sh_cold (> 64 B; stays in shared and imports warm_b)
    emit(&pad_sh(55), &[warm_b]); // sh_hot (> 64 B; same shared module -> warm_b counted once)
    // alpha calls cold_a 5x (1 module!), h_cold 3x (1 module!), reads g0 3x & g1 1x.
    emit(&[0x23, 0, 0x1A, 0x23, 0, 0x1A, 0x23, 0, 0x1A, 0x23, 1, 0x1A], &[cold_a, cold_a, cold_a, cold_a, cold_a, warm_b, hot_c, sh_cold, sh_hot, h_cold, h_cold, h_cold, h_hot]);
    // beta reads g1 1x (2 modules for g1 vs 1 for g0) and calls h_hot 1x (2 vs 1).
    emit(&[0x23, 1, 0x1A], &[hot_c, hot_c, sh_cold, sh_hot, h_hot]);
    // gamma calls hot_c (3 modules total) and sh_hot (3 modules total).
    emit(&[], &[hot_c, sh_hot]);
    write_section(10, &code, &mut wasm); // ord 6

    let mut symtab = vec![11u8];
    for (idx, name) in [(h_cold, "h_cold"), (h_hot, "h_hot")] {
        symtab.push(0);
        write_uleb128_u32(0x10 | 0x40, &mut symtab);
        write_uleb128_u32(idx, &mut symtab);
        write_str(name, &mut symtab);
    }
    for (idx, name) in [
        (entry, "main_entry"), (cold_a, "cold_a"), (warm_b, "warm_b"), (hot_c, "hot_c"),
        (sh_cold, "shared_cold"), (sh_hot, "shared_hot"),
        (alpha, "split_alpha"), (beta, "split_beta"), (gamma, "split_gamma"),
    ] {
        symtab.push(0);
        write_uleb128_u32(0, &mut symtab);
        write_uleb128_u32(idx, &mut symtab);
        write_str(name, &mut symtab);
    }
    let mut linking = vec![0x02, 0x08];
    write_uleb128_u32(symtab.len() as u32, &mut linking);
    linking.extend_from_slice(&symtab);
    write_custom_section("linking", &linking, &mut wasm);

    let mut reloc_sec = Vec::new();
    write_uleb128_u32(6, &mut reloc_sec);
    write_uleb128_u32(relocs.len() as u32, &mut reloc_sec);
    for (off, sym) in relocs {
        reloc_sec.push(0);
        write_uleb128_u32(off, &mut reloc_sec);
        write_uleb128_u32(sym, &mut reloc_sec);
    }
    write_custom_section("reloc.CODE", &reloc_sec, &mut wasm);
    write_custom_section(SPLIT_POINTS_SECTION, b"split_alpha\talpha\nsplit_beta\tbeta\nsplit_gamma\tgamma\n", &mut wasm);
    let mut g_sub = vec![0x02];
    for (idx, name) in [(0u32, "g_cold"), (1, "g_hot")] {
        write_uleb128_u32(idx, &mut g_sub);
        write_str(name, &mut g_sub);
    }
    let mut name_sec = vec![0x07];
    write_uleb128_u32(g_sub.len() as u32, &mut name_sec);
    name_sec.extend_from_slice(&g_sub);
    write_custom_section("name", &name_sec, &mut wasm);
    wasm
}

#[test]
fn multi_chunk_split_ranks_exports_by_distinct_importer_modules_not_call_count() {
    let wasm = build_multi_chunk_fixture();
    let out = split_wasm_bytes(&wasm, true).expect("split multi-chunk fixture");
    let main = inspect(&out.files["main.wasm"]);
    let shared = inspect(&out.files[&out.manifest.shared.as_ref().expect("shared").file]);
    let alpha_m = inspect(&out.files[&out.manifest.chunks[0].file]);
    let beta_m = inspect(&out.files[&out.manifest.chunks[1].file]);

    assert_eq!(export_func_name(&main, "_m0"), Some("hot_c"));
    assert_eq!(export_func_name(&main, "_m1"), Some("warm_b"));
    assert_eq!(export_func_name(&main, "_m2"), Some("cold_a"));
    assert_eq!(export_func_name(&shared, "_s0"), Some("shared_hot"));
    assert_eq!(export_func_name(&shared, "_s1"), Some("shared_cold"));

    assert!(shared.imports.contains(&(MAIN_IMPORT_MODULE.into(), "_m1".into())));
    assert!(!shared.imports.contains(&(MAIN_IMPORT_MODULE.into(), "_m0".into())));
    assert!(beta_m.imports.contains(&(MAIN_IMPORT_MODULE.into(), "_h0".into())));
    assert!(!beta_m.imports.contains(&(MAIN_IMPORT_MODULE.into(), "_h1".into())));
    assert!(beta_m.imports.contains(&(MAIN_IMPORT_MODULE.into(), "_g0".into())));
    assert!(!beta_m.imports.contains(&(MAIN_IMPORT_MODULE.into(), "_g1".into())));
    for expected in ["_h0", "_h1", "_g0", "_g1", "_m0", "_m1", "_m2"] {
        assert!(alpha_m.imports.contains(&(MAIN_IMPORT_MODULE.into(), expected.into())), "alpha missing {expected}");
    }
    assert!(alpha_m.imports.contains(&(SHARED_IMPORT_MODULE.into(), "_s0".into())));
    assert!(alpha_m.imports.contains(&(SHARED_IMPORT_MODULE.into(), "_s1".into())));
}

#[test]
fn append_build_id_validated_in_place_matches_stamp_build_id() {
    let wasm = build_multi_chunk_fixture();
    let split = split_wasm_bytes(&wasm, true).expect("split fixture");
    let mut minimal_with_custom = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
    write_custom_section("target_features", &[0x00], &mut minimal_with_custom);
    let main_canon = strip_build_id_section(&split.files["main.wasm"]).expect("strip main");
    let long_id = "a".repeat(200);
    let bases = [
        vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00],
        minimal_with_custom,
        main_canon,
    ];
    for base in &bases {
        for build_id in ["", "0123456789abcdef", long_id.as_str()] {
            let expected = stamp_build_id(base, build_id, MAIN_MODULE_NAME).expect("stamp");
            let mut in_place = base.clone();
            in_place.shrink_to_fit();
            append_build_id_validated_in_place(&mut in_place, build_id);
            assert_eq!(in_place, expected, "build_id len {}", build_id.len());
            Validator::new().validate_all(&in_place).expect("valid wasm");
            assert_eq!(read_build_id(&in_place).expect("read build id").as_deref(), Some(build_id));
        }
    }
    let mut stripped = strip_build_id_section(&split.files["main.wasm"]).expect("strip again");
    let (ptr_before, cap_before) = (stripped.as_ptr(), stripped.capacity());
    let next_id = "fedcba9876543210";
    let expected = stamp_build_id(&split.files["main.wasm"], next_id, MAIN_MODULE_NAME).expect("restamp");
    append_build_id_validated_in_place(&mut stripped, next_id);
    assert_eq!(stripped, expected);
    assert_eq!(stripped.capacity(), cap_before);
    assert!(std::ptr::eq(stripped.as_ptr(), ptr_before));
}

#[test]
fn parse_wasm_module_owned_matches_borrowed() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<ParsedModule>();
    assert_send_sync::<ModulePlan>();
    assert_send_sync::<SplitPlan>();
    assert_send_sync::<CliError>();

    let wasm = build_multi_chunk_fixture();
    let borrowed = parse_wasm_module(&wasm).expect("parse borrowed");
    let owned_input = wasm.clone();
    let expected_ptr = owned_input.as_ptr();
    let owned = parse_wasm_module_owned(owned_input).expect("parse owned");
    assert!(std::ptr::eq(owned.raw.as_ptr(), expected_ptr));
    assert_eq!(owned.raw, wasm);
    assert_eq!(owned.raw, borrowed.raw);
    assert_eq!(owned.types, borrowed.types);
    assert_eq!(owned.defined_func_types, borrowed.defined_func_types);
    assert_eq!(owned.split_points, borrowed.split_points);
    assert_eq!(owned.has_split_points_section, borrowed.has_split_points_section);
    assert_eq!(owned.icf_redirects, borrowed.icf_redirects);
    assert_eq!(format!("{owned:?}"), format!("{borrowed:?}"));

    let bad = b"not a wasm module";
    assert_eq!(parse_wasm_module_owned(bad.to_vec()).unwrap_err(), parse_wasm_module(bad).unwrap_err());
}

#[test]
fn split_wasm_owned_with_tag_matches_borrowed_deterministically() {
    let wasm = build_multi_chunk_fixture();
    for (pre_opt, tag, runs) in [(true, None, 4usize), (true, Some("webgl"), 2), (false, Some("webgpu"), 1)] {
        let borrowed = split_wasm_bytes_with_tag(&wasm, pre_opt, tag).expect("split borrowed");
        for _ in 0..runs {
            let owned = split_wasm_owned_with_tag(wasm.clone(), pre_opt, tag).expect("split owned");
            assert_eq!(owned.manifest, borrowed.manifest);
            assert_eq!(owned.files, borrowed.files);
        }
    }
    let err_borrowed = split_wasm_bytes_with_tag(&wasm, true, Some("BAD!")).unwrap_err();
    let err_owned = split_wasm_owned_with_tag(wasm, true, Some("BAD!")).unwrap_err();
    assert_eq!(err_owned, err_borrowed);
}

#[test]
fn run_parallel_lpt_preserves_order_and_try_returns_lowest_index_error() {
    assert!(run_parallel_lpt(&[], |idx| idx).is_empty());
    assert_eq!(run_parallel_lpt(&[42], |idx| idx + 10), vec![10]);

    let weights = [10u64, 100, 10, 50, 100, 0, 1, 50];
    let ordered = run_parallel_lpt(&weights, |idx| (idx, weights[idx]));
    let expected: Vec<(usize, u64)> = weights.iter().copied().enumerate().collect();
    assert_eq!(ordered, expected);

    let err_weights = [1u64, 1, 1, 1, 10_000, 1, 5_000];
    let err = try_run_parallel_lpt(&err_weights, |idx| match idx {
        1 | 4 | 6 => Err(CliError::new(format!("err-{idx}"))),
        _ => Ok(idx),
    })
    .unwrap_err();
    assert_eq!(err, CliError::new("err-1"));
    assert_eq!(try_run_parallel_lpt(&[3, 1, 2], |idx| Ok(idx * 2)).unwrap(), vec![0, 2, 4]);
}

#[test]
fn strip_build_id_section_in_place_matches_copying_and_leaves_errors_untouched() {
    const HDR: [u8; 8] = [0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
    let mut absent = HDR.to_vec();
    write_section(1, &[0x01, 0x60, 0x00, 0x00], &mut absent);
    write_custom_section("target_features", &[0x00], &mut absent);

    let mut trailing = absent.clone();
    write_custom_section(BUILD_ID_SECTION, b"0123456789abcdef", &mut trailing);

    let mut interior = HDR.to_vec();
    write_section(1, &[0x01, 0x60, 0x00, 0x00], &mut interior);
    write_custom_section(BUILD_ID_SECTION, b"fedcba9876543210", &mut interior);
    write_custom_section("target_features", &[0x00], &mut interior);

    let mut multiple = HDR.to_vec();
    write_custom_section(BUILD_ID_SECTION, b"first", &mut multiple);
    write_section(1, &[0x01, 0x60, 0x00, 0x00], &mut multiple);
    write_custom_section(BUILD_ID_SECTION, b"", &mut multiple);
    write_custom_section(BUILD_ID_SECTION, b"adjacent", &mut multiple);
    write_custom_section("target_features", &[0x01, b'x'], &mut multiple);
    write_custom_section(BUILD_ID_SECTION, b"last", &mut multiple);

    let mut padded = absent.clone();
    let mut bid_payload = Vec::new();
    write_str(BUILD_ID_SECTION, &mut bid_payload);
    bid_payload.extend_from_slice(b"padded");
    padded.push(0);
    padded.extend_from_slice(&encode_uleb128_u32_padded5(bid_payload.len() as u32));
    padded.extend_from_slice(&bid_payload);

    let split = split_wasm_bytes(&build_multi_chunk_fixture(), true).expect("split fixture");
    for input in [HDR.to_vec(), absent, trailing, interior, multiple, padded, split.files["main.wasm"].clone()] {
        let expected = strip_build_id_section(&input).expect("strip copy");
        let mut buf = input.clone();
        let (ptr, cap) = (buf.as_ptr(), buf.capacity());
        strip_build_id_section_in_place(&mut buf).expect("strip in place");
        assert_eq!(buf, expected);
        assert!(std::ptr::eq(buf.as_ptr(), ptr));
        assert_eq!(buf.capacity(), cap);
    }

    let mut with_one = HDR.to_vec();
    write_custom_section(BUILD_ID_SECTION, b"keep-on-err", &mut with_one);
    let mut with_two = with_one.clone();
    write_custom_section(BUILD_ID_SECTION, b"second-keep", &mut with_two);
    let malformed = [
        Vec::new(),
        HDR[..7].to_vec(),
        vec![0x00, 0x61, 0x73, 0x6D, 0x02, 0x00, 0x00, 0x00],
        [with_one.as_slice(), &[0x01, 0x80]].concat(),
        [with_one.as_slice(), &[0x00, 0x80, 0x80, 0x80, 0x80, 0x10]].concat(),
        [with_one.as_slice(), &[0x01, 0x05, 0x00, 0x00]].concat(),
        [with_one.as_slice(), &[0x00, 0x01, 0x80]].concat(),
        [with_one.as_slice(), &[0x00, 0x02, 0x05, b'a']].concat(),
        [with_two.as_slice(), &[0x01, 0x04, 0x00]].concat(),
    ];
    for bad in malformed {
        let expected_err = strip_build_id_section(&bad).unwrap_err();
        let mut buf = bad.clone();
        let (ptr, cap) = (buf.as_ptr(), buf.capacity());
        assert_eq!(strip_build_id_section_in_place(&mut buf).unwrap_err(), expected_err);
        assert_eq!(buf, bad);
        assert!(std::ptr::eq(buf.as_ptr(), ptr));
        assert_eq!(buf.capacity(), cap);
    }
}

#[test]
fn write_streamed_section_matches_write_section_across_uleb128_boundaries() {
    let mut enc = Vec::new();
    for v in [
        0u32, 1, 126, 127, 128, 129, 16_383, 16_384, 2_097_151, 2_097_152, 268_435_455,
        268_435_456, u32::MAX,
    ] {
        enc.clear();
        write_uleb128_u32(v, &mut enc);
        assert_eq!(uleb128_len(v), enc.len(), "uleb128_len({v})");
    }
    for v in [
        i64::MIN, i64::MIN + 1, -134_217_729, -134_217_728, -8_193, -8_192, -65, -64, -1, 0, 1,
        63, 64, 8_191, 8_192, 1_048_575, 1_048_576, 134_217_727, 134_217_728,
        i64::from(0x8000_0000u32), i64::from(u32::MAX), i64::MAX - 1, i64::MAX,
    ] {
        enc.clear();
        write_sleb128_i64(v, &mut enc);
        assert_eq!(sleb128_len(v), enc.len(), "sleb128_len({v})");
    }

    let prefix = b"PRE";
    for actual_len in [0usize, 1, 126, 127, 128, 129, 16_383, 16_384, 16_385] {
        let payload: Vec<u8> =
            (0..actual_len).map(|i| (i.wrapping_mul(37).wrapping_add(13) & 0xFF) as u8).collect();
        let mut expected = prefix.to_vec();
        write_section(10, &payload, &mut expected);
        for predicted in [0u32, 1, 127, 128, 16_383, 16_384, 2_097_152, u32::MAX] {
            let mut got = prefix.to_vec();
            write_streamed_section(10, predicted, &mut got, |buf, start| {
                assert_eq!(start, prefix.len() + 1 + uleb128_len(predicted));
                buf.extend_from_slice(&payload);
                Ok(())
            })
            .expect("stream section");
            assert_eq!(got, expected, "actual_len={actual_len} predicted={predicted}");
            assert_eq!(got.len(), prefix.len() + 1 + uleb128_len(actual_len as u32) + actual_len);
        }
    }

    let mut rollback = b"KEEP".to_vec();
    let err = write_streamed_section(10, 0, &mut rollback, |buf, _| {
        buf.extend_from_slice(&[1, 2, 3]);
        Err(CliError::new("boom"))
    })
    .unwrap_err();
    assert_eq!(err, CliError::new("boom"));
    assert_eq!(rollback, b"KEEP");
}

fn push_typed_body(
    code: &mut Vec<u8>,
    relocs: &mut Vec<(u8, u32, u32, Option<i32>)>,
    body: &[u8],
    local: &[(u8, usize, u32, Option<i32>)],
) {
    write_uleb128_u32(body.len() as u32, code);
    let base = code.len();
    code.extend_from_slice(body);
    for &(ty, off, sym, addend) in local {
        relocs.push((ty, (base + off) as u32, sym, addend));
    }
}

fn push_reloc_linking(
    wasm: &mut Vec<u8>,
    func_names: &[(u32, &str)],
    data_syms: &[(&str, u32, u32)],
    code_ord: u32,
    relocs: &[(u8, u32, u32, Option<i32>)],
    splits: &str,
) {
    let mut symtab = Vec::new();
    write_uleb128_u32((func_names.len() + data_syms.len()) as u32, &mut symtab);
    for &(idx, name) in func_names {
        symtab.push(0);
        write_uleb128_u32(0, &mut symtab);
        write_uleb128_u32(idx, &mut symtab);
        write_str(name, &mut symtab);
    }
    for &(name, seg, size) in data_syms {
        symtab.push(1);
        write_uleb128_u32(0, &mut symtab);
        write_str(name, &mut symtab);
        write_uleb128_u32(seg, &mut symtab);
        write_uleb128_u32(0, &mut symtab);
        write_uleb128_u32(size, &mut symtab);
    }
    let mut linking = vec![0x02, 0x08];
    write_uleb128_u32(symtab.len() as u32, &mut linking);
    linking.extend_from_slice(&symtab);
    write_custom_section("linking", &linking, wasm);

    let mut rel = Vec::new();
    write_uleb128_u32(code_ord, &mut rel);
    write_uleb128_u32(relocs.len() as u32, &mut rel);
    for &(ty, off, sym, addend) in relocs {
        rel.push(ty);
        write_uleb128_u32(off, &mut rel);
        write_uleb128_u32(sym, &mut rel);
        if let Some(a) = addend { write_sleb128_i64(i64::from(a), &mut rel); }
    }
    write_custom_section("reloc.CODE", &rel, wasm);
    write_custom_section(SPLIT_POINTS_SECTION, splits.as_bytes(), wasm);
}

#[test]
fn call_indirect_type_match_without_shared_reloc_omits_shared_import() {
    // Types: 0 = () -> (), 1 = (i32) -> ().
    // 0 main_entry (keeps main_cb in Main), 1 alpha (all 3 shared refs), 2 beta (TableIndexSleb
    // only), 3 gamma (call_indirect ty 1 -> main_cb only), 4 shared_cb (ty 1, slot 2),
    // 5 main_cb (ty 1, slot 1), 6 delta (MemoryAddrSleb only), 7 eps (direct call -> shared_big),
    // 8 shared_big (ty 0, > 64 B).
    let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
    write_section(1, &[0x02, 0x60, 0x00, 0x00, 0x60, 0x01, 0x7F, 0x00], &mut wasm); // ord 0
    write_section(3, &[0x09, 0, 0, 0, 0, 1, 1, 0, 0, 0], &mut wasm); // ord 1
    write_section(4, &[0x01, 0x70, 0x00, 0x08], &mut wasm); // ord 2
    write_section(5, &[0x01, 0x00, 0x01], &mut wasm); // ord 3
    let mut exp = vec![0x01];
    write_str("main_entry", &mut exp);
    exp.extend_from_slice(&[0x00, 0x00]);
    write_section(7, &exp, &mut wasm); // ord 4
    write_section(9, &[0x01, 0x00, 0x41, 0x01, 0x0B, 0x02, 0x05, 0x04], &mut wasm); // ord 5

    let (mut code, mut relocs) = (vec![0x09], Vec::new());
    let push_ops = |code: &mut Vec<u8>, relocs: &mut Vec<(u8, u32, u32, Option<i32>)>, tbl: Option<(i32, u32)>, data_sym: Option<u32>, tgts: &[u32]| {
        let (mut b, mut lr) = (vec![0x00], Vec::new());
        if let Some((slot, sym)) = tbl {
            b.push(0x41);
            lr.push((1, b.len(), sym, None));
            b.extend_from_slice(&encode_sleb128_i32_padded5(slot));
            b.push(0x1A);
        }
        if let Some(dsym) = data_sym {
            b.push(0x41);
            lr.push((4, b.len(), dsym, Some(0)));
            b.extend_from_slice(&encode_sleb128_i32_padded5(1024));
            b.extend_from_slice(&[0x28, 0x02, 0x00, 0x1A]);
        }
        for &t in tgts {
            b.push(0x10);
            lr.push((0, b.len(), t, None));
            b.extend_from_slice(&encode_uleb128_u32_padded5(t));
        }
        b.push(0x0B);
        push_typed_body(code, relocs, &b, &lr);
    };
    push_ops(&mut code, &mut relocs, Some((1, 5)), None, &[1, 2, 3, 6, 7]); // 0 main_entry
    push_ops(&mut code, &mut relocs, Some((2, 4)), Some(9), &[8]); // 1 alpha (all 3 shared refs)
    push_ops(&mut code, &mut relocs, Some((2, 4)), None, &[]); // 2 beta (TableIndexSleb -> shared_cb only)
    let mut gb = vec![0x00, 0x41, 0x07, 0x41];
    let g_tbl = gb.len();
    gb.extend_from_slice(&encode_sleb128_i32_padded5(1));
    gb.push(0x11);
    let g_ty = gb.len();
    gb.extend_from_slice(&encode_uleb128_u32_padded5(1));
    gb.extend_from_slice(&[0x00, 0x0B]);
    push_typed_body(&mut code, &mut relocs, &gb, &[(1, g_tbl, 5, None), (6, g_ty, 1, None)]); // 3 gamma
    push_typed_body(&mut code, &mut relocs, &[0x00, 0x41, 11, 0x1A, 0x0B], &[]); // 4 shared_cb
    push_typed_body(&mut code, &mut relocs, &[0x00, 0x41, 22, 0x1A, 0x0B], &[]); // 5 main_cb
    push_ops(&mut code, &mut relocs, None, Some(9), &[]); // 6 delta (MemoryAddrSleb -> shared_data only)
    push_ops(&mut code, &mut relocs, None, None, &[8]); // 7 eps (direct call -> shared_big only)
    let mut big = [0x01u8; 68];
    big[0] = 0x00;
    big[64..].copy_from_slice(&[0x41, 33, 0x1A, 0x0B]);
    push_typed_body(&mut code, &mut relocs, &big, &[]); // 8 shared_big
    write_section(10, &code, &mut wasm); // ord 6
    let mut data = vec![0x01, 0x00, 0x41];
    write_sleb128_i64(1024, &mut data);
    data.extend_from_slice(&[0x0B, 0x04, 1, 2, 3, 4]);
    write_section(11, &data, &mut wasm); // ord 7

    push_reloc_linking(
        &mut wasm,
        &[
            (0, "main_entry"), (1, "split_alpha"), (2, "split_beta"), (3, "split_gamma"),
            (4, "shared_cb"), (5, "main_cb"), (6, "split_delta"), (7, "split_eps"), (8, "shared_big"),
        ],
        &[("shared_data", 0, 4)],
        6,
        &relocs,
        "split_alpha\talpha\nsplit_beta\tbeta\nsplit_gamma\tgamma\nsplit_delta\tdelta\nsplit_eps\teps\n",
    );
    Validator::new().validate_all(&wasm).expect("valid indirect-type fixture");
    let out = split_wasm_bytes(&wasm, true).expect("split indirect-type fixture");
    assert!(out.manifest.shared.is_some());
    let has_shared = |name: &str| {
        out.manifest.chunks.iter().find(|c| c.name == name).expect("chunk").imports.iter().any(|m| m == "shared")
    };
    assert!(has_shared("alpha") && has_shared("beta"), "TableIndexSleb must keep shared");
    assert!(has_shared("delta"), "MemoryAddrSleb must keep shared");
    assert!(has_shared("eps"), "direct call to shared must keep shared");
    assert!(!has_shared("gamma"), "type-only call_indirect must omit shared");
}

#[test]
fn demotes_tiny_shared_leaves_and_keeps_pinned_or_large_or_wide_functions() {
    // Funcs (all () -> ()):
    //  0 main_entry, 1 main_helper
    //  2..=6: split_alpha, split_beta, split_gamma, split_delta, split_eps
    //  7 tiny_leaf (k=2: alpha, beta) -> demoted
    //  8 tiny_k3 (k=3: alpha x2, beta, gamma) -> demoted
    //  9 tiny_calls_main (k=2: alpha, beta; calls main_helper) -> demoted
    // 10 tiny_table (k=2: beta, gamma; active Table(0) slot 1) -> kept
    // 11 tiny_ref (k=2: beta, gamma; ref.func + declared elem) -> kept
    // 12 big_leaf (k=2: beta, gamma; > 64 B; calls shared_inner) -> kept
    // 13 fanout_4 (k=4: beta, gamma, delta, eps) -> kept
    // 14 uses_global (k=2: beta, gamma; global.get 0 = Shared slot 1) -> kept
    // 15 uses_data (k=2: beta, gamma; MemoryAddrSleb -> shared_data) -> kept
    // 16 shared_inner (k=2: beta, gamma; also called by big_leaf in Shared) -> kept
    // 17 exact_32 (k=2: alpha, beta; 32 B pure leaf) -> demoted
    // 18 over_65 (k=2: beta, gamma; 65 B pure leaf) -> kept
    let n = 19usize;
    let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
    write_section(1, &[0x01, 0x60, 0x00, 0x00], &mut wasm); // ord 0
    let mut fsec = vec![n as u8];
    fsec.resize(n + 1, 0);
    write_section(3, &fsec, &mut wasm); // ord 1
    write_section(4, &[0x01, 0x70, 0x00, 0x04], &mut wasm); // ord 2
    write_section(5, &[0x01, 0x00, 0x01], &mut wasm); // ord 3
    write_section(6, &[0x01, 0x7F, 0x00, 0x41, 0x01, 0x0B], &mut wasm); // ord 4
    let mut exp = vec![0x01];
    write_str("main_entry", &mut exp);
    exp.extend_from_slice(&[0x00, 0x00]);
    write_section(7, &exp, &mut wasm); // ord 5
    // Elem: active @1 [10], declared [11]
    write_section(9, &[0x02, 0x00, 0x41, 0x01, 0x0B, 0x01, 10, 0x03, 0x00, 0x01, 11], &mut wasm); // ord 6

    let (mut code, mut relocs) = (vec![n as u8], Vec::new());
    let mut emit = |pre: &[u8], tgts: &[u32], extra: &[(u8, usize, u32, Option<i32>)]| {
        let mut b = vec![0x00];
        b.extend_from_slice(pre);
        let mut lr: Vec<_> = extra.iter().map(|&(ty, o, s, a)| (ty, o + 1, s, a)).collect();
        for &t in tgts {
            b.push(0x10);
            lr.push((0, b.len(), t, None));
            b.extend_from_slice(&encode_uleb128_u32_padded5(t));
        }
        b.push(0x0B);
        push_typed_body(&mut code, &mut relocs, &b, &lr);
    };
    emit(&[], &[1, 2, 3, 4, 5, 6], &[]); // 0 main_entry
    emit(&[0x41, 1, 0x1A], &[], &[]); // 1 main_helper
    emit(&[], &[7, 8, 8, 9, 17], &[]); // 2 alpha (only demotable leaves!)
    emit(&[], &[7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18], &[]); // 3 beta
    emit(&[0xD2, 11, 0x1A], &[8, 10, 12, 13, 14, 15, 16, 18], &[]); // 4 gamma
    emit(&[], &[13], &[]); // 5 delta
    emit(&[], &[13], &[]); // 6 eps
    emit(&[0x41, 7, 0x1A], &[], &[]); // 7 tiny_leaf
    emit(&[0x41, 8, 0x1A], &[], &[]); // 8 tiny_k3
    emit(&[0x41, 9, 0x1A], &[1], &[]); // 9 tiny_calls_main
    emit(&[0x41, 10, 0x1A], &[], &[]); // 10 tiny_table
    emit(&[0x41, 11, 0x1A], &[], &[]); // 11 tiny_ref
    let mut big_pre = vec![0x01u8; 60];
    big_pre.extend_from_slice(&[0x41, 12, 0x1A]);
    emit(&big_pre, &[16], &[]); // 12 big_leaf (> 64 B)
    emit(&[0x41, 13, 0x1A], &[], &[]); // 13 fanout_4
    emit(&[0x23, 0x00, 0x1A], &[], &[]); // 14 uses_global
    let mut dp = vec![0x41];
    let doff = dp.len();
    dp.extend_from_slice(&encode_sleb128_i32_padded5(1024));
    dp.extend_from_slice(&[0x28, 0x02, 0x00, 0x1A]);
    emit(&dp, &[], &[(4, doff, 19, Some(0))]); // 15 uses_data
    emit(&[0x41, 16, 0x1A], &[], &[]); // 16 shared_inner
    let mut p32 = vec![0x01u8; 27];
    p32.extend_from_slice(&[0x41, 17, 0x1A]); // 1 + 27 + 3 + 1 = 32 B
    emit(&p32, &[], &[]); // 17 exact_32
    let mut p65 = vec![0x01u8; 60];
    p65.extend_from_slice(&[0x41, 18, 0x1A]); // 1 + 60 + 3 + 1 = 65 B
    emit(&p65, &[], &[]); // 18 over_65
    write_section(10, &code, &mut wasm); // ord 7
    let mut data = vec![0x01, 0x00, 0x41];
    write_sleb128_i64(1024, &mut data);
    data.extend_from_slice(&[0x0B, 0x04, 9, 8, 7, 6]);
    write_section(11, &data, &mut wasm); // ord 8

    let names = [
        (0, "main_entry"), (1, "main_helper"), (2, "split_alpha"), (3, "split_beta"),
        (4, "split_gamma"), (5, "split_delta"), (6, "split_eps"), (7, "tiny_leaf"),
        (8, "tiny_k3"), (9, "tiny_calls_main"), (10, "tiny_table"), (11, "tiny_ref"),
        (12, "big_leaf"), (13, "fanout_4"), (14, "uses_global"), (15, "uses_data"),
        (16, "shared_inner"), (17, "exact_32"), (18, "over_65"),
    ];
    push_reloc_linking(
        &mut wasm, &names, &[("shared_data", 0, 4)], 7, &relocs,
        "split_alpha\talpha\nsplit_beta\tbeta\nsplit_gamma\tgamma\nsplit_delta\tdelta\nsplit_eps\teps\n",
    );
    Validator::new().validate_all(&wasm).expect("valid demote fixture");
    let out = split_wasm_bytes(&wasm, true).expect("split demote fixture");
    let shared_m = inspect(&out.files[&out.manifest.shared.as_ref().expect("shared").file]);
    let alpha_meta = out.manifest.chunks.iter().find(|c| c.name == "alpha").expect("alpha");
    let alpha_m = inspect(&out.files[&alpha_meta.file]);
    let has = |m: &Inspected, name: &str| m.func_names.values().any(|n| n == name);

    assert_eq!(alpha_meta.imports, vec![MAIN_MODULE_NAME]);
    assert!(alpha_m.imports.iter().all(|(m, _)| m != SHARED_IMPORT_MODULE));
    assert!(alpha_m.imports.contains(&(MAIN_IMPORT_MODULE.into(), "_m0".into())));
    for moved in ["tiny_leaf", "tiny_k3", "tiny_calls_main", "exact_32"] {
        assert!(has(&alpha_m, moved), "alpha missing demoted {moved}");
        assert!(!has(&shared_m, moved), "shared still contains demoted {moved}");
    }
    for kept in ["tiny_table", "tiny_ref", "big_leaf", "fanout_4", "uses_global", "uses_data", "shared_inner", "over_65"] {
        assert!(has(&shared_m, kept), "shared dropped ineligible {kept}");
    }
}

#[test]
fn demoting_all_tiny_shared_leaves_omits_shared_chunk() {
    let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
    write_section(1, &[0x01, 0x60, 0x00, 0x00], &mut wasm); // ord 0
    write_section(3, &[0x04, 0, 0, 0, 0], &mut wasm); // ord 1
    write_section(4, &[0x01, 0x70, 0x00, 0x04], &mut wasm); // ord 2
    let mut exp = vec![0x01];
    write_str("main_entry", &mut exp);
    exp.extend_from_slice(&[0x00, 0x00]);
    write_section(7, &exp, &mut wasm); // ord 3
    let (mut code, mut relocs) = (vec![0x04], Vec::new());
    let mut emit = |pre: &[u8], tgts: &[u32]| {
        let (mut b, mut lr) = (vec![0x00], Vec::new());
        b.extend_from_slice(pre);
        for &t in tgts {
            b.push(0x10);
            lr.push((0, b.len(), t, None));
            b.extend_from_slice(&encode_uleb128_u32_padded5(t));
        }
        b.push(0x0B);
        push_typed_body(&mut code, &mut relocs, &b, &lr);
    };
    emit(&[], &[1, 2]); // 0 main_entry
    emit(&[0x41, 1, 0x1A], &[3]); // 1 split_alpha
    emit(&[0x41, 2, 0x1A], &[3]); // 2 split_beta
    emit(&[0x41, 3, 0x1A], &[]); // 3 only_leaf (5 B)
    write_section(10, &code, &mut wasm); // ord 4
    push_reloc_linking(
        &mut wasm,
        &[(0, "main_entry"), (1, "split_alpha"), (2, "split_beta"), (3, "only_leaf")],
        &[],
        4,
        &relocs,
        "split_alpha\talpha\nsplit_beta\tbeta\n",
    );
    Validator::new().validate_all(&wasm).expect("valid empty-shared fixture");
    let out = split_wasm_bytes(&wasm, true).expect("split empty-shared fixture");
    assert_eq!(out.manifest.shared, None);
    for chunk in &out.manifest.chunks {
        assert!(!chunk.imports.iter().any(|m| m == "shared"));
        let inspected = inspect(&out.files[&chunk.file]);
        assert!(inspected.func_names.values().any(|n| n == "only_leaf"));
    }
}

#[test]
fn global_sourced_call_indirect_tracks_const_chain_extended_imported_and_main_leaks() {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Leak { None, Import, ExportG1, MainReadG1, MainReadImport }

    let run = |leak: Leak, via_main_data: bool| {
        let has_imp = matches!(leak, Leak::Import | Leak::MainReadImport);
        let base = u8::from(has_imp);
        let (g_sp, g1, g2, g3, g4, g_zero) = (base, base + 1, base + 2, base + 3, base + 4, base + 5);
        // Types: 0 = () -> (), 1 = (i32) -> (), 2 = (i32, i32) -> (), 3 = (i32) -> () (dup of 1).
        // 0 main_entry, 1 main_cb (slot 1), 2 shared_cb (slot 2), 3 main_dispatch (ty 1),
        // 4..=13 alpha..delta_dup_ty, 14 m_read_call (slot 3, ty 0), 15 m_outer (->14), 16 m_safe,
        // 17 s_m1 (->14), 18 s_m2 (->15), 19 s_msafe (->16), 20 m_vdisp (call_indirect ty 0),
        // 21 s_dind (loads main_data -> call_indirect ty 0), 22 s_vdisp (->20), [23 gamma_imp].
        let n_fn = 23usize + usize::from(has_imp);
        let (mut wasm, mut ord) = (vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00], 0u32);
        write_section(1, &[4, 0x60, 0, 0, 0x60, 1, 0x7F, 0, 0x60, 2, 0x7F, 0x7F, 0, 0x60, 1, 0x7F, 0], &mut wasm);
        ord += 1;
        if has_imp {
            let mut imp = vec![0x01];
            write_str("env", &mut imp);
            write_str("imp_slot", &mut imp);
            imp.extend_from_slice(&[0x03, 0x7F, 0x00]); // imm i32 global 0
            write_section(2, &imp, &mut wasm);
            ord += 1;
        }
        let mut fsec = vec![n_fn as u8, 0, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        if has_imp { fsec.push(0); }
        write_section(3, &fsec, &mut wasm); ord += 1;
        write_section(4, &[0x01, 0x70, 0x00, 0x10], &mut wasm); ord += 1; // Table(0), min 16
        write_section(5, &[0x01, 0x00, 0x01], &mut wasm); ord += 1; // Memory(0), min 1
        let mut gsec = vec![6u8, 0x7F, 0x00, 0x41];
        write_sleb128_i64(1_048_576, &mut gsec); gsec.push(0x0B); // g_sp = 1_048_576
        gsec.extend_from_slice(&[0x7F, 0x00, 0x41, 0x02, 0x0B]); // g1 = 2 (imm)
        gsec.extend_from_slice(&[0x7F, 0x00, 0x23, g1, 0x0B]); // g2 = global.get g1 (transitive)
        gsec.extend_from_slice(&[0x7F, 0x00, 0x41, 0x01, 0x41, 0x01, 0x6A, 0x0B]); // g3 = 1 + 1 (ext-const)
        gsec.extend_from_slice(&[0x7F, 0x01, 0x41, 0x02, 0x0B]); // g4 = 2 (mut)
        gsec.extend_from_slice(&[0x7F, 0x00, 0x41, 0x00, 0x0B]); // g_zero = 0 (imm)
        write_section(6, &gsec, &mut wasm); ord += 1;
        let mut exp = vec![1 + u8::from(leak == Leak::ExportG1)];
        write_str("main_entry", &mut exp); exp.extend_from_slice(&[0x00, 0x00]);
        if leak == Leak::ExportG1 { write_str("leaked_slot", &mut exp); exp.extend_from_slice(&[0x03, g1]); }
        write_section(7, &exp, &mut wasm); ord += 1;
        write_section(9, &[0x01, 0x00, 0x41, 0x01, 0x0B, 0x03, 1, 2, 14], &mut wasm); ord += 1; // @1: main_cb, shared_cb, m_read_call
        let code_ord = ord;

        let (mut code, mut relocs) = (vec![n_fn as u8], Vec::new());
        let call_ind_g = |g: u8, ty: u8| vec![0x00, 0x41, 0x07, 0x23, g, 0x11, ty, 0x00, 0x0B];
        // 0: main_entry (keeps main_cb via TableIndexSleb and calls main_dispatch + all split points)
        let (mut mb, mut mlr, dsym) = (vec![0x00, 0x41], Vec::new(), n_fn as u32);
        mlr.push((1, mb.len(), 1, None)); mb.extend_from_slice(&encode_sleb128_i32_padded5(1)); mb.extend_from_slice(&[0x1A, 0x41]);
        mlr.push((4, mb.len(), dsym, Some(0))); mb.extend_from_slice(&encode_sleb128_i32_padded5(1024)); mb.extend_from_slice(&[0x28, 2, 0, 0x1A]);
        if leak == Leak::MainReadImport { mb.extend_from_slice(&[0x23, 0, 0x1A]); }
        mb.extend_from_slice(&[0x41, 0x01, 0x10]); mlr.push((0, mb.len(), 3, None)); mb.extend_from_slice(&encode_uleb128_u32_padded5(3));
        for f in 4..n_fn as u32 { if f != 14 { mb.push(0x10); mlr.push((0, mb.len(), f, None)); mb.extend_from_slice(&encode_uleb128_u32_padded5(f)); } }
        mb.push(0x0B); push_typed_body(&mut code, &mut relocs, &mb, &mlr);
        push_typed_body(&mut code, &mut relocs, &[0x00, 0x41, 1, 0x1A, 0x0B], &[]); // 1 main_cb
        push_typed_body(&mut code, &mut relocs, &[0x00, 0x41, 2, 0x1A, 0x0B], &[]); // 2 shared_cb
        push_typed_body(&mut code, &mut relocs, &[0x00, 0x41, 7, 0x20, 0, 0x11, 1, 0, 0x0B], &[]); // 3 main_dispatch
        for _ in 0..2 { // 4 alpha, 5 beta: TableIndexSleb -> shared_cb (slot 2)
            let mut b = vec![0x00, 0x41];
            let o = b.len(); b.extend_from_slice(&encode_sleb128_i32_padded5(2)); b.extend_from_slice(&[0x1A, 0x0B]);
            push_typed_body(&mut code, &mut relocs, &b, &[(1, o, 2, None)]);
        }
        for g in [g1, g2, g3, g4] { push_typed_body(&mut code, &mut relocs, &call_ind_g(g, 1), &[]); } // 6..=9
        let mut vm = vec![0x00, 0x23, g1, 0x10]; // 10 gamma_via_main (no call_indirect in chunk)
        let vo = vm.len(); vm.extend_from_slice(&encode_uleb128_u32_padded5(3)); vm.push(0x0B);
        push_typed_body(&mut code, &mut relocs, &vm, &[(0, vo, 3, None)]);
        let safe = |ty: u8| { // 11 delta_safe (ty 1), 13 delta_dup_ty (ty 3 alias)
            let mut b = vec![0x00, 0x23, g_sp, 0x1A, 0x23, g_zero, 0x1A, 0x41, 7, 0x41];
            let o = b.len(); b.extend_from_slice(&encode_sleb128_i32_padded5(1));
            b.extend_from_slice(&[0x11, ty, 0x00, 0x0B]); (b, o)
        };
        let (db, doff) = safe(1); push_typed_body(&mut code, &mut relocs, &db, &[(1, doff, 1, None)]); // 11 delta_safe
        push_typed_body(&mut code, &mut relocs, &[0x00, 0x41, 0, 0x41, 0, 0x41, 3, 0x11, 2, 0, 0x0B], &[]); // 12 eps_other_ty
        let (d2b, d2o) = safe(3); push_typed_body(&mut code, &mut relocs, &d2b, &[(1, d2o, 1, None)]); // 13 delta_dup_ty
        let call_one = |code: &mut Vec<u8>, relocs: &mut Vec<(u8, u32, u32, Option<i32>)>, tgt: u32| {
            let mut b = vec![0x00, 0x10];
            let o = b.len(); b.extend_from_slice(&encode_uleb128_u32_padded5(tgt)); b.push(0x0B);
            push_typed_body(code, relocs, &b, &[(0, o, tgt, None)]);
        };
        let mrc = if leak == Leak::MainReadG1 { call_ind_g(g1, 1) } else { vec![0x00, 0x41, 51, 0x1A, 0x0B] };
        push_typed_body(&mut code, &mut relocs, &mrc, &[]); // 14 m_read_call
        call_one(&mut code, &mut relocs, 14); // 15 m_outer (-> m_read_call)
        push_typed_body(&mut code, &mut relocs, &[0x00, 0x41, 52, 0x1A, 0x0B], &[]); // 16 m_safe
        for tgt in [14u32, 15, 16] { call_one(&mut code, &mut relocs, tgt); } // 17..=19
        push_typed_body(&mut code, &mut relocs, &[0x00, 0x41, 3, 0x11, 0, 0, 0x0B], &[]); // 20 m_vdisp
        let mut di = vec![0x00, 0x41]; let dio = di.len(); di.extend_from_slice(&encode_sleb128_i32_padded5(1024));
        di.extend_from_slice(&[0x28, 2, 0, 0x11, 0, 0, 0x0B]); push_typed_body(&mut code, &mut relocs, &di, &[(4, dio, dsym, Some(0))]); // 21 s_dind
        call_one(&mut code, &mut relocs, 20); // 22 s_vdisp
        if has_imp { push_typed_body(&mut code, &mut relocs, &call_ind_g(0, 1), &[]); } // 23 gamma_imp
        write_section(10, &code, &mut wasm); let data_ord = ord + 1;
        let mut dsec = vec![0x01, 0x00, 0x41]; write_sleb128_i64(1024, &mut dsec); dsec.extend_from_slice(&[0x0B, 0x04]);
        let d_off = dsec.len() as u32; dsec.extend_from_slice(&3u32.to_le_bytes()); write_section(11, &dsec, &mut wasm);

        let mut names = vec![
            (0, "main_entry"), (1, "main_cb"), (2, "shared_cb"), (3, "main_dispatch"), (4, "s_alpha"),
            (5, "s_beta"), (6, "s_gconst"), (7, "s_gchain"), (8, "s_gext"), (9, "s_gmut"),
            (10, "s_gmain"), (11, "s_delta"), (12, "s_eps"), (13, "s_ddup"), (14, "m_read_call"),
            (15, "m_outer"), (16, "m_safe"), (17, "s_m1"), (18, "s_m2"), (19, "s_msafe"),
            (20, "m_vdisp"), (21, "s_dind"), (22, "s_vdisp"),
        ];
        let mut splits = concat!(
            "s_alpha\talpha\ns_beta\tbeta\ns_gconst\tgconst\ns_gchain\tgchain\ns_gext\tgext\n",
            "s_gmut\tgmut\ns_gmain\tgmain\ns_delta\tdelta\ns_eps\teps\ns_ddup\tddup\n",
            "s_m1\tm1\ns_m2\tm2\ns_msafe\tmsafe\ns_dind\tdind\ns_vdisp\tvdisp\n",
        ).to_string();
        if has_imp { names.push((23, "s_gimp")); splits.push_str("s_gimp\tgimp\n"); }
        push_reloc_linking(&mut wasm, &names, &[("main_data", 0, 4)], code_ord, &relocs, &splits);
        if via_main_data {
            let mut dr = Vec::new(); write_uleb128_u32(data_ord, &mut dr); write_uleb128_u32(1, &mut dr);
            dr.push(2); write_uleb128_u32(d_off, &mut dr); write_uleb128_u32(14, &mut dr); // TableIndexI32 -> m_read_call
            write_custom_section("reloc.DATA", &dr, &mut wasm);
        }
        Validator::new().validate_all(&wasm).expect("valid global-indirect fixture");
        split_wasm_bytes(&wasm, true).expect("split global-indirect fixture")
    };

    let has = |out: &crate::split::SplitOutput, name: &str| {
        out.manifest.chunks.iter().find(|c| c.name == name).expect("chunk").imports.iter().any(|m| m == "shared")
    };
    let none = run(Leak::None, true);
    for c in ["alpha", "beta", "gconst", "gchain", "gext", "gmut", "gmain"] { assert!(has(&none, c), "none: {c}"); }
    for c in ["delta", "ddup", "eps", "m1", "m2", "msafe", "dind", "vdisp"] { assert!(!has(&none, c), "none: {c}"); }

    let imp = run(Leak::Import, true);
    assert!(has(&imp, "gimp"));
    for c in ["delta", "eps", "m1", "m2", "msafe", "dind", "vdisp"] { assert!(!has(&imp, c), "imp: {c}"); }

    for (label, leak) in [("export", Leak::ExportG1), ("main_read", Leak::MainReadG1), ("main_imp", Leak::MainReadImport)] {
        for via_data in [false, true] {
            let out = run(leak, via_data);
            assert!(has(&out, "delta") && has(&out, "ddup"), "{label}/{via_data}: delta/ddup");
            assert!(!has(&out, "eps") && !has(&out, "msafe"), "{label}/{via_data}: eps/msafe");
            let em = leak == Leak::MainReadG1;
            let ed = em && via_data;
            assert_eq!((has(&out, "m1"), has(&out, "m2")), (em, em), "{label}/{via_data}: m1/m2");
            assert_eq!((has(&out, "dind"), has(&out, "vdisp")), (ed, ed), "{label}/{via_data}: dind/vdisp");
        }
    }
}
