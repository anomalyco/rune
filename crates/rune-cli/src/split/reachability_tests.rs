//! Targeted unit tests for splitter reachability, per-segment data isolation, linker-synthesized
//! / `.bss` / weak-undef relocation patching, and `--pre-opt` `name` custom-section emission.

use std::collections::BTreeMap;

use wasmparser::{
    ElementItems, ElementKind, ExternalKind, KnownCustom, Name, Operator, Parser, Payload,
    Validator, WasmFeatures,
};

use crate::split::abi::{MAIN_IMPORT_MODULE, SPLIT_POINTS_SECTION};
use crate::split::graph::{Owner, build_split_plan};
use crate::split::plan::PlannedElemTarget;
use crate::split::names::{TRAMPOLINE_NAME_PREFIX, WRAPPER_NAME_PREFIX};
use crate::split::bridge::encode_ranked_export_name;
use crate::split::patch::{
    encode_sleb128_i32_padded5, encode_uleb128_u32_padded5, write_custom_section, write_section,
    write_sleb128_i64, write_str, write_uleb128_u32,
};
use crate::split::reloc::{ParsedElemItem, parse_wasm_module};
use crate::split::split_wasm_bytes;

fn push_body(
    sec_code: &mut Vec<u8>,
    relocs: &mut Vec<(u8, u32, u32, Option<i32>)>,
    body: &[u8],
    local_relocs: &[(u8, usize, u32, Option<i32>)],
) {
    write_uleb128_u32(body.len() as u32, sec_code);
    let base = sec_code.len();
    sec_code.extend_from_slice(body);
    for &(ty, off, sym, addend) in local_relocs {
        relocs.push((ty, (base + off) as u32, sym, addend));
    }
}

fn encode_reloc_section(target_ord: u32, entries: &[(u8, u32, u32, Option<i32>)]) -> Vec<u8> {
    let mut out = Vec::new();
    write_uleb128_u32(target_ord, &mut out);
    write_uleb128_u32(entries.len() as u32, &mut out);
    for &(ty, off, sym, addend) in entries {
        out.push(ty);
        write_uleb128_u32(off, &mut out);
        write_uleb128_u32(sym, &mut out);
        if let Some(a) = addend {
            write_sleb128_i64(a as i64, &mut out);
        }
    }
    out
}

fn read_name_section(bytes: &[u8]) -> Option<BTreeMap<u32, String>> {
    Validator::new().validate_all(bytes).expect("valid wasm");
    for payload in Parser::new(0).parse_all(bytes) {
        if let Payload::CustomSection(custom) = payload.expect("parse wasm") {
            if let KnownCustom::Name(reader) = custom.as_known() {
                let mut names = BTreeMap::new();
                for sub in reader {
                    if let Name::Function(map) = sub.expect("name sub") {
                        let mut prev: Option<u32> = None;
                        for naming in map {
                            let naming = naming.expect("naming");
                            if let Some(p) = prev {
                                assert!(naming.index > p, "name indices must be strictly ascending");
                            }
                            prev = Some(naming.index);
                            names.insert(naming.index, naming.name.to_string());
                        }
                    }
                }
                return Some(names);
            }
        }
    }
    None
}

/// Builds a valid `--emit-relocs` fixture exercising:
/// - `call_indirect` type-matching a chunk-only `Future::poll` callback in table slot 2
/// - separate per-symbol data segments (as emitted under `--no-merge-data-segments`) for `main` vs `alpha`
/// - linker-synthesized (`symbol: None`) & `.bss` (`index >= data_segments.len()`) `MemoryAddr`s
/// - `UNDEFINED | BINDING_WEAK` function symbol in `TableIndexSleb` / `TableIndexI32`
/// - an input `name` custom section supplying a fallback name for a function unnamed in `linking`
fn build_reachability_fixture() -> Vec<u8> {
    let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
    let mut section_ord = 0u32;

    // Type 0: () -> i32, Type 1: (i32) -> i32 (shared by main_poll & chunk_poll!)
    let mut sec_type = Vec::new();
    write_uleb128_u32(2, &mut sec_type);
    sec_type.extend_from_slice(&[0x60, 0x00, 0x01, 0x7F]);
    sec_type.extend_from_slice(&[0x60, 0x01, 0x7F, 0x01, 0x7F]);
    write_section(1, &sec_type, &mut wasm);
    section_ord += 1;

    // Import 0: env::weak_missing (type 1) — referenced as UNDEFINED | BINDING_WEAK
    let mut sec_imp = Vec::new();
    write_uleb128_u32(1, &mut sec_imp);
    write_str("env", &mut sec_imp);
    write_str("weak_missing", &mut sec_imp);
    sec_imp.extend_from_slice(&[0x00, 0x01]);
    write_section(2, &sec_imp, &mut wasm);
    section_ord += 1;

    // Defined funcs (indices start at 1):
    // 1: main_entry () -> i32         (calls call_indirect type 1, reads main_sub, __heap_base, bss_lock, weak_missing slot, split_alpha)
    // 2: main_poll (i32) -> i32       (table slot 1, referenced by main_sub data reloc)
    // 3: split_alpha () -> i32        (split entry for chunk "alpha"; reads alpha_sub & chunk_poll slot)
    // 4: chunk_poll (i32) -> i32      (table slot 2, SAME type 1 as main_poll, ONLY referenced by alpha_sub!)
    // 5: chunk_poll_helper () -> i32  (called by chunk_poll; unnamed in linking, named only in input `name` section!)
    // 6: orphan_cb (i32) -> i32       (table slot 3, unreferenced anywhere -> must stay in Main via orphan_table)
    let def_types = [0u32, 1, 0, 1, 0, 1];
    let mut sec_fn = Vec::new();
    write_uleb128_u32(def_types.len() as u32, &mut sec_fn);
    for ty in def_types {
        write_uleb128_u32(ty, &mut sec_fn);
    }
    write_section(3, &sec_fn, &mut wasm);
    section_ord += 1;

    // Table 0: funcref initial=4 (slots 1..=3 populated)
    write_section(4, &[0x01, 0x70, 0x00, 0x04], &mut wasm);
    section_ord += 1;
    // Memory 0: initial=1
    write_section(5, &[0x01, 0x00, 0x01], &mut wasm);
    section_ord += 1;
    // Export main_entry (func 1), memory, __indirect_function_table
    let mut sec_exp = Vec::new();
    write_uleb128_u32(3, &mut sec_exp);
    write_str("main_entry", &mut sec_exp);
    sec_exp.extend_from_slice(&[0x00, 0x01]);
    write_str("memory", &mut sec_exp);
    sec_exp.extend_from_slice(&[0x02, 0x00]);
    write_str("__indirect_function_table", &mut sec_exp);
    sec_exp.extend_from_slice(&[0x01, 0x00]);
    write_section(7, &sec_exp, &mut wasm);
    section_ord += 1;

    // Active element segment: table 0, offset 1 -> [main_poll(2), chunk_poll(4), orphan_cb(6)]
    let mut sec_elem = Vec::new();
    write_uleb128_u32(1, &mut sec_elem);
    sec_elem.extend_from_slice(&[0x00, 0x41, 0x01, 0x0B, 0x03, 0x02, 0x04, 0x06]);
    write_section(9, &sec_elem, &mut wasm);
    section_ord += 1;

    // Symbol table indices (func 6 intentionally omitted from `linking` to test `name` fallback!):
    // 0: weak_missing (func 0, UNDEFINED | BINDING_WEAK = 0x11)
    // 1..=5: defined funcs 1..=5
    // 6: main_data (data seg 0, off 0, size 12)
    // 7: alpha_data (data seg 1, off 0, size 4)
    // 8: __heap_base (data, UNDEFINED / symbol: None)
    // 9: bss_once_lock (data seg 5 >= data_segments.len(), off 0, size 8)
    let (sym_weak, sym_main_data, sym_alpha_data, sym_heap_base, sym_bss) = (0u32, 6, 7, 8, 9);

    let code_ord = section_ord;
    let mut sec_code = Vec::new();
    let mut code_relocs: Vec<(u8, u32, u32, Option<i32>)> = Vec::new();
    write_uleb128_u32(def_types.len() as u32, &mut sec_code);

    // Func 1: main_entry
    {
        let mut b = vec![0x00];
        let mut r = Vec::new();
        // Push arg 7, then load table slot from main_data (addr 1024), then call_indirect type 1
        b.extend_from_slice(&[0x41, 0x07, 0x41]);
        let o_main_data = b.len();
        b.extend_from_slice(&encode_sleb128_i32_padded5(1024));
        r.push((4, o_main_data, sym_main_data, Some(0))); // MemoryAddrSleb
        b.extend_from_slice(&[0x28, 0x02, 0x00, 0x11]); // i32.load -> slot 1, call_indirect
        let o_ty = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(1));
        b.push(0x00);
        r.push((6, o_ty, 1, None)); // TypeIndexLeb
        // Pre-linked __heap_base = 65536 (must be preserved with 5-byte padded width!)
        b.push(0x41);
        let o_heap = b.len();
        b.extend_from_slice(&encode_sleb128_i32_padded5(65536));
        r.push((4, o_heap, sym_heap_base, Some(0)));
        b.push(0x6A);
        // Pre-linked .bss static = 70000 (must be preserved with 5-byte padded width!)
        b.push(0x41);
        let o_bss = b.len();
        b.extend_from_slice(&encode_sleb128_i32_padded5(70000));
        r.push((4, o_bss, sym_bss, Some(0)));
        b.push(0x6A);
        // UNDEFINED | BINDING_WEAK function table index (must resolve to slot 0!)
        b.push(0x41);
        let o_weak = b.len();
        b.extend_from_slice(&encode_sleb128_i32_padded5(99));
        r.push((1, o_weak, sym_weak, None)); // TableIndexSleb
        b.push(0x6A);
        // Direct call to split_alpha (func 3 -> trampoline in Main)
        b.push(0x10);
        let o_split = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(3));
        r.push((0, o_split, 3, None)); // FunctionIndexLeb
        b.extend_from_slice(&[0x6A, 0x0B]);
        push_body(&mut sec_code, &mut code_relocs, &b, &r);
    }
    // Func 2: main_poll(x) -> x + 1
    push_body(&mut sec_code, &mut code_relocs, &[0x00, 0x20, 0x00, 0x41, 0x01, 0x6A, 0x0B], &[]);
    // Func 3: split_alpha() -> load(alpha_data at 2048)
    {
        let mut b = vec![0x00, 0x41];
        let o = b.len();
        b.extend_from_slice(&encode_sleb128_i32_padded5(2048));
        b.extend_from_slice(&[0x28, 0x02, 0x00, 0x0B]);
        push_body(&mut sec_code, &mut code_relocs, &b, &[(4, o, sym_alpha_data, Some(0))]);
    }
    // Func 4: chunk_poll(x) -> x + chunk_poll_helper()
    {
        let mut b = vec![0x00, 0x20, 0x00, 0x10];
        let o = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(5));
        b.extend_from_slice(&[0x6A, 0x0B]);
        push_body(&mut sec_code, &mut code_relocs, &b, &[(0, o, 5, None)]);
    }
    // Func 5: chunk_poll_helper() -> 42
    push_body(&mut sec_code, &mut code_relocs, &[0x00, 0x41, 0x2A, 0x0B], &[]);
    // Func 6: orphan_cb(x) -> x
    push_body(&mut sec_code, &mut code_relocs, &[0x00, 0x20, 0x00, 0x0B], &[]);

    write_section(10, &sec_code, &mut wasm);
    section_ord += 1;

    // Data section: 2 separate active segments (as produced under --no-merge-data-segments):
    //   seg 0 at 1024 (main_data, 12 bytes):
    //     0..4:  TableIndexI32 -> main_poll (sym 2, slot 1)
    //     4..8:  MemoryAddrI32 -> __heap_base (pre-linked 65536, kept verbatim)
    //     8..12: TableIndexI32 -> weak_missing (sym 0 -> slot 0)
    //   seg 1 at 2048 (alpha_data, 4 bytes):
    //     0..4:  TableIndexI32 -> chunk_poll (sym 4, slot 2)
    let data_ord = section_ord;
    let mut sec_data = Vec::new();
    write_uleb128_u32(2, &mut sec_data);
    // Segment 0: main_data
    sec_data.push(0x00);
    sec_data.push(0x41);
    write_sleb128_i64(1024, &mut sec_data);
    sec_data.push(0x0B);
    write_uleb128_u32(12, &mut sec_data);
    let seg0_base = sec_data.len();
    sec_data.extend_from_slice(&1u32.to_le_bytes());
    sec_data.extend_from_slice(&65536u32.to_le_bytes());
    sec_data.extend_from_slice(&77u32.to_le_bytes());
    // Segment 1: alpha_data
    sec_data.push(0x00);
    sec_data.push(0x41);
    write_sleb128_i64(2048, &mut sec_data);
    sec_data.push(0x0B);
    write_uleb128_u32(4, &mut sec_data);
    let seg1_base = sec_data.len();
    sec_data.extend_from_slice(&2u32.to_le_bytes());
    write_section(11, &sec_data, &mut wasm);

    let data_relocs = vec![
        (2u8, seg0_base as u32, 2u32, None),
        (5u8, (seg0_base + 4) as u32, sym_heap_base, Some(0)),
        (2u8, (seg0_base + 8) as u32, sym_weak, None),
        (2u8, seg1_base as u32, 4u32, None),
    ];

    // Linking symbol table (10 symbols: 0..=9; func 6 has no linking symbol so input `name` is its only name!)
    let mut symtab = Vec::new();
    write_uleb128_u32(10, &mut symtab);
    // 0: weak_missing (UNDEFINED 0x10 | BINDING_WEAK 0x01 | EXPLICIT_NAME 0x40)
    symtab.push(0);
    write_uleb128_u32(0x10 | 0x01 | 0x40, &mut symtab);
    write_uleb128_u32(0, &mut symtab);
    write_str("weak_missing", &mut symtab);
    // 1..=5: defined funcs
    for (idx, name) in [
        (1u32, "main_entry"),
        (2, "main_poll"),
        (3, "split_alpha"),
        (4, "chunk_poll"),
        (5, "chunk_poll_helper"),
    ] {
        symtab.push(0);
        write_uleb128_u32(0, &mut symtab);
        write_uleb128_u32(idx, &mut symtab);
        write_str(name, &mut symtab);
    }
    // 6: main_data (seg 0, off 0, size 12)
    symtab.push(1);
    write_uleb128_u32(0, &mut symtab);
    write_str("main_data", &mut symtab);
    write_uleb128_u32(0, &mut symtab);
    write_uleb128_u32(0, &mut symtab);
    write_uleb128_u32(12, &mut symtab);
    // 7: alpha_data (seg 1, off 0, size 4)
    symtab.push(1);
    write_uleb128_u32(0, &mut symtab);
    write_str("alpha_data", &mut symtab);
    write_uleb128_u32(1, &mut symtab);
    write_uleb128_u32(0, &mut symtab);
    write_uleb128_u32(4, &mut symtab);
    // 9: __heap_base (UNDEFINED = 0x10 -> DefinedDataSymbol is None)
    symtab.push(1);
    write_uleb128_u32(0x10, &mut symtab);
    write_str("__heap_base", &mut symtab);
    // 10: bss_once_lock (seg 5 >= data_segments.len(), off 0, size 8)
    symtab.push(1);
    write_uleb128_u32(0, &mut symtab);
    write_str("bss_once_lock", &mut symtab);
    write_uleb128_u32(5, &mut symtab);
    write_uleb128_u32(0, &mut symtab);
    write_uleb128_u32(8, &mut symtab);

    let mut linking = Vec::new();
    write_uleb128_u32(2, &mut linking);
    linking.push(8);
    write_uleb128_u32(symtab.len() as u32, &mut linking);
    linking.extend_from_slice(&symtab);
    write_custom_section("linking", &linking, &mut wasm);

    write_custom_section("reloc.CODE", &encode_reloc_section(code_ord, &code_relocs), &mut wasm);
    write_custom_section("reloc.DATA", &encode_reloc_section(data_ord, &data_relocs), &mut wasm);
    write_custom_section(SPLIT_POINTS_SECTION, b"split_alpha\talpha\n", &mut wasm);

    Validator::new().validate_all(&wasm).expect("valid reachability fixture");
    wasm
}

#[test]
fn call_indirect_type_match_and_per_segment_data_do_not_pull_chunk_body_into_main() {
    let wasm = build_reachability_fixture();
    let parsed = parse_wasm_module(&wasm).expect("parse fixture");
    let plan = build_split_plan(&parsed).expect("build split plan");

    // Main owns main_entry(1), main_poll(2), orphan_cb(6), and seg 0; NEVER split_alpha(3), chunk_poll(4), chunk_poll_helper(5), or seg 1!
    assert!(plan.main.defined_funcs.contains(&1));
    assert!(plan.main.defined_funcs.contains(&2));
    assert!(plan.main.defined_funcs.contains(&6), "orphan_table must retain unreferenced active table targets in Main");
    assert!(!plan.main.defined_funcs.contains(&4), "type-matching chunk_poll must NOT be pulled into Main");
    assert!(!plan.main.defined_funcs.contains(&5), "chunk_poll_helper must NOT be pulled into Main");
    assert_eq!(plan.main.data_segments, vec![0]);

    let alpha = plan.chunks.iter().find(|c| c.owner == Owner::Chunk("alpha".into())).expect("alpha chunk");
    assert!(alpha.defined_funcs.contains(&3));
    assert!(alpha.defined_funcs.contains(&4), "alpha_data segment must retain chunk_poll in alpha");
    assert!(alpha.defined_funcs.contains(&5), "chunk_poll_helper must stay in alpha");
    assert_eq!(alpha.data_segments, vec![1]);
}

#[test]
fn linker_synthesized_bss_and_weak_undef_relocs_preserve_linked_bytes_and_slot_zero() {
    let wasm = build_reachability_fixture();
    let out = split_wasm_bytes(&wasm, false).expect("split fixture");
    let main_bytes = &out.files["main.wasm"];
    Validator::new().validate_all(main_bytes).expect("valid main.wasm");

    let mut i32_consts = Vec::new();
    let mut data_payloads = Vec::new();
    for payload in Parser::new(0).parse_all(main_bytes) {
        match payload.expect("parse main") {
            Payload::CodeSectionEntry(body) => {
                let end = body.range().end;
                let ops: Vec<_> = body.get_operators_reader().unwrap().into_iter_with_offsets().map(|r| r.unwrap()).collect();
                for i in 0..ops.len() {
                    let (op, s) = &ops[i];
                    let e = ops.get(i + 1).map(|(_, n)| *n).unwrap_or(end);
                    if let Operator::I32Const { value } = op {
                        i32_consts.push((*value, e - s));
                    }
                }
            }
            Payload::DataSection(r) => {
                for seg in r {
                    data_payloads.push(seg.unwrap().data.to_vec());
                }
            }
            _ => {}
        }
    }

    assert!(i32_consts.contains(&(65536, 6)), "__heap_base linked bytes + 5-byte LEB width preserved: {i32_consts:?}");
    assert!(i32_consts.contains(&(70000, 6)), ".bss linked bytes + 5-byte LEB width preserved: {i32_consts:?}");
    assert!(i32_consts.contains(&(0, 6)), "UNDEFINED|WEAK table slot resolves to 0 with 5-byte LEB width: {i32_consts:?}");

    let seg = &data_payloads[0];
    assert_eq!(&seg[4..8], &65536u32.to_le_bytes(), "reloc.DATA __heap_base keeps linked bytes");
    assert_eq!(&seg[8..12], &0u32.to_le_bytes(), "reloc.DATA UNDEFINED|WEAK resolves to slot 0");
}

#[test]
fn pre_opt_emits_remapped_name_section_with_trampoline_prefix_and_fallback_and_non_pre_opt_strips() {
    let mut wasm = build_reachability_fixture();
    // Append an input `name` custom section naming func 6 (which is absent from `linking`).
    let mut sub = Vec::new();
    write_uleb128_u32(1, &mut sub);
    write_uleb128_u32(6, &mut sub);
    write_str("orphan_from_name_section", &mut sub);
    let mut payload = vec![0x01];
    write_uleb128_u32(sub.len() as u32, &mut payload);
    payload.extend_from_slice(&sub);
    write_custom_section("name", &payload, &mut wasm);

    // Direct `rune split` (pre_opt = false) MUST remain 100% stripped.
    let stripped = split_wasm_bytes(&wasm, false).expect("split stripped");
    for (file, bytes) in &stripped.files {
        assert_eq!(read_name_section(bytes), None, "{file} must have no `name` section when pre_opt=false");
    }

    // `rune split --pre-opt` MUST emit valid ascending remapped `name` sections with trampoline prefix
    // and carry forward `KnownCustom::Name` fallback names for functions omitted from `linking`.
    let pre = split_wasm_bytes(&wasm, true).expect("split pre-opt");
    let main_names = read_name_section(&pre.files["main.wasm"]).expect("main name section");
    assert!(main_names.values().any(|n| n == "main_entry"));
    assert!(main_names.values().any(|n| n == "main_poll"));
    assert!(
        main_names.values().any(|n| n == "orphan_from_name_section"),
        "KnownCustom::Name fallback must populate remapped main `name` section: {main_names:?}"
    );
    assert!(
        main_names.values().any(|n| n == &format!("{TRAMPOLINE_NAME_PREFIX}split_alpha")),
        "main trampoline must be prefixed with {TRAMPOLINE_NAME_PREFIX}: {main_names:?}"
    );
    assert!(!main_names.values().any(|n| n == "chunk_poll"));

    let alpha_file = &pre.manifest.chunks[0].file;
    let alpha_names = read_name_section(&pre.files[alpha_file]).expect("alpha name section");
    assert!(alpha_names.values().any(|n| n == "split_alpha"));
    assert!(alpha_names.values().any(|n| n == "chunk_poll"));
    assert!(alpha_names.values().any(|n| n == "chunk_poll_helper"));
}

#[derive(Default)]
struct CompactModule {
    exports: BTreeMap<String, (ExternalKind, u32)>,
    imports: Vec<(String, String)>,
    global_init_gets: Vec<Vec<u32>>,
    code_global_gets: Vec<Vec<u32>>,
    func_names: BTreeMap<u32, String>,
    global_names: BTreeMap<u32, String>,
}

fn inspect_compact(bytes: &[u8]) -> CompactModule {
    Validator::new().validate_all(bytes).expect("valid wasm");
    let mut out = CompactModule::default();
    for payload in Parser::new(0).parse_all(bytes) {
        match payload.expect("parse wasm") {
            Payload::ImportSection(r) => {
                for imp in r {
                    let imp = imp.expect("imp");
                    out.imports.push((imp.module.to_string(), imp.name.to_string()));
                }
            }
            Payload::GlobalSection(r) => {
                for g in r {
                    let g = g.expect("global");
                    let gets = g.init_expr.get_operators_reader().into_iter().filter_map(|op| {
                        match op.expect("op") {
                            Operator::GlobalGet { global_index } => Some(global_index),
                            _ => None,
                        }
                    }).collect();
                    out.global_init_gets.push(gets);
                }
            }
            Payload::ExportSection(r) => {
                for exp in r {
                    let exp = exp.expect("exp");
                    out.exports.insert(exp.name.to_string(), (exp.kind, exp.index));
                }
            }
            Payload::CodeSectionEntry(body) => {
                let gets = body.get_operators_reader().expect("ops").into_iter().filter_map(|op| {
                    match op.expect("op") {
                        Operator::GlobalGet { global_index } => Some(global_index),
                        _ => None,
                    }
                }).collect();
                out.code_global_gets.push(gets);
            }
            Payload::CustomSection(c) => {
                if let KnownCustom::Name(reader) = c.as_known() {
                    for sub in reader {
                        match sub.expect("name sub") {
                            Name::Function(map) => for n in map {
                                let n = n.expect("fn name");
                                out.func_names.insert(n.index, n.name.to_string());
                            },
                            Name::Global(map) => for n in map {
                                let n = n.expect("global name");
                                out.global_names.insert(n.index, n.name.to_string());
                            },
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn push_linking_symtab(wasm: &mut Vec<u8>, symtab: &[u8]) {
    let mut linking = Vec::new();
    write_uleb128_u32(2, &mut linking);
    linking.push(8);
    write_uleb128_u32(symtab.len() as u32, &mut linking);
    linking.extend_from_slice(symtab);
    write_custom_section("linking", &linking, wasm);
}

fn push_func_sym(symtab: &mut Vec<u8>, flags: u32, idx: u32, name: Option<&str>) {
    symtab.push(0);
    write_uleb128_u32(flags, symtab);
    write_uleb128_u32(idx, symtab);
    if let Some(n) = name {
        write_str(n, symtab);
    }
}

#[test]
fn compact_host_and_generic_wrappers_are_index_invariant_and_avoid_collisions() {
    let host_name = encode_ranked_export_name("_h", 0);
    let gen_name = encode_ranked_export_name("_w", 0);
    let tbl_gen_name = encode_ranked_export_name("_w", 1);
    assert_eq!((host_name.as_str(), gen_name.as_str(), tbl_gen_name.as_str()), ("_h0", "_w0", "_w1"));
    for (prefix, name) in [("_h", &host_name), ("_w", &gen_name), ("_w", &tbl_gen_name)] {
        assert!(name.len() == 3 && name.starts_with(prefix), "{name}");
        assert!(name.as_bytes()[2..].iter().all(u8::is_ascii_alphanumeric), "{name}");
    }

    let build = |prepend_unrelated: bool, collide: bool| -> Vec<u8> {
        let shift = u32::from(prepend_unrelated);
        let (imp_desc, imp_ping) = (shift, shift + 1);
        let (entry, alpha, gen_shim, tbl_shim) = (shift + 2, shift + 3, shift + 4, shift + 5);
        let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
        // ord 0: ty 0 = () -> (), ty 1 = (i32) -> i32
        write_section(1, &[0x02, 0x60, 0x00, 0x00, 0x60, 0x01, 0x7F, 0x01, 0x7F], &mut wasm);
        let mut imp = vec![2 + shift as u8];
        if prepend_unrelated {
            write_str("env", &mut imp);
            write_str("aaa_extra", &mut imp);
            imp.extend_from_slice(&[0x00, 0x00]);
        }
        write_str("__wbindgen_placeholder__", &mut imp);
        write_str("__wbindgen_describe_generic_import", &mut imp);
        imp.extend_from_slice(&[0x00, 0x01]);
        write_str("env", &mut imp);
        write_str("ping", &mut imp);
        imp.extend_from_slice(&[0x00, 0x00]);
        write_section(2, &imp, &mut wasm); // ord 1
        write_section(3, &[0x04, 0x00, 0x00, 0x01, 0x01], &mut wasm); // ord 2
        write_section(4, &[0x01, 0x70, 0x00, 0x04], &mut wasm); // ord 3
        let mut exp = vec![1 + if collide { 2 } else { 0 }];
        write_str("main_entry", &mut exp);
        exp.extend_from_slice(&[0x00, entry as u8]);
        if collide {
            for name in [&host_name, &gen_name] {
                write_str(name, &mut exp);
                exp.extend_from_slice(&[0x00, entry as u8]);
            }
        }
        write_section(7, &exp, &mut wasm); // ord 4
        write_section(9, &[0x01, 0x00, 0x41, 0x01, 0x0B, 0x01, tbl_shim as u8], &mut wasm); // ord 5
        let (mut code, mut relocs) = (vec![0x04], Vec::new());
        {
            let mut b = vec![0x00];
            if prepend_unrelated {
                b.extend_from_slice(&[0x10, 0x00]);
            }
            b.push(0x10);
            let o_a = b.len();
            b.extend_from_slice(&encode_uleb128_u32_padded5(alpha));
            b.push(0x41);
            let o_t = b.len();
            b.extend_from_slice(&encode_sleb128_i32_padded5(1));
            b.extend_from_slice(&[0x1A, 0x0B]);
            push_body(&mut code, &mut relocs, &b, &[(0, o_a, alpha, None), (1, o_t, tbl_shim, None)]);
        }
        {
            let mut b = vec![0x00, 0x10];
            let o_p = b.len();
            b.extend_from_slice(&encode_uleb128_u32_padded5(imp_ping));
            b.extend_from_slice(&[0x41, 0x01, 0x10]);
            let o_g = b.len();
            b.extend_from_slice(&encode_uleb128_u32_padded5(gen_shim));
            b.extend_from_slice(&[0x1A, 0x0B]);
            push_body(&mut code, &mut relocs, &b, &[(0, o_p, imp_ping, None), (0, o_g, gen_shim, None)]);
        }
        for _ in 0..2 {
            let mut b = vec![0x00, 0x20, 0x00, 0x10];
            let o_d = b.len();
            b.extend_from_slice(&encode_uleb128_u32_padded5(imp_desc));
            b.push(0x0B);
            push_body(&mut code, &mut relocs, &b, &[(0, o_d, imp_desc, None)]);
        }
        write_section(10, &code, &mut wasm); // ord 6
        let mut symtab = vec![6 + shift as u8];
        if prepend_unrelated {
            push_func_sym(&mut symtab, 0x10 | 0x40, 0, Some("aaa_extra"));
        }
        push_func_sym(&mut symtab, 0x10 | 0x40, imp_desc, Some("__wbindgen_describe_generic_import"));
        push_func_sym(&mut symtab, 0x10 | 0x40, imp_ping, Some("ping"));
        for (idx, name) in [(entry, "main_entry"), (alpha, "split_alpha"), (gen_shim, "my_gen_shim"), (tbl_shim, "tbl_only_shim")] {
            push_func_sym(&mut symtab, 0, idx, Some(name));
        }
        push_linking_symtab(&mut wasm, &symtab);
        write_custom_section("reloc.CODE", &encode_reloc_section(6, &relocs), &mut wasm);
        write_custom_section(SPLIT_POINTS_SECTION, b"split_alpha\talpha\n", &mut wasm);
        wasm
    };

    let out0 = split_wasm_bytes(&build(false, false), true).expect("split baseline");
    let out1 = split_wasm_bytes(&build(true, false), true).expect("split shifted");
    let main0 = inspect_compact(&out0.files["main.wasm"]);
    let main1 = inspect_compact(&out1.files["main.wasm"]);
    assert!(main0.exports.contains_key(&host_name) && main0.exports.contains_key(&gen_name));
    assert!(main1.exports.contains_key(&host_name) && main1.exports.contains_key(&gen_name));
    assert!(!main0.exports.keys().any(|k| k.starts_with("__rune_host_") || k.starts_with("__rune_gen_")));
    for expected in [&host_name, &gen_name, &tbl_gen_name] {
        let wrap = format!("{WRAPPER_NAME_PREFIX}{expected}");
        assert!(main0.func_names.values().any(|n| n == &wrap), "missing wrapper name {wrap}");
    }
    assert!(!main0.func_names.values().any(|n| n.contains("__rune_host_") || n.contains("__rune_gen_")));
    assert_eq!(out0.manifest.chunks[0].file, out1.manifest.chunks[0].file, "unchanged chunk hash must stay stable");
    assert_eq!(out0.files[&out0.manifest.chunks[0].file], out1.files[&out1.manifest.chunks[0].file]);
    let alpha0 = inspect_compact(&out0.files[&out0.manifest.chunks[0].file]);
    assert!(alpha0.imports.contains(&(MAIN_IMPORT_MODULE.into(), host_name.clone())));
    assert!(alpha0.imports.contains(&(MAIN_IMPORT_MODULE.into(), gen_name.clone())));

    let out_c = split_wasm_bytes(&build(false, true), false).expect("split collided");
    let alpha_c = inspect_compact(&out_c.files[&out_c.manifest.chunks[0].file]);
    assert!(alpha_c.imports.contains(&(MAIN_IMPORT_MODULE.into(), format!("{host_name}_1"))));
    assert!(alpha_c.imports.contains(&(MAIN_IMPORT_MODULE.into(), format!("{gen_name}_1"))));
}

#[test]
fn prunes_unreferenced_split_guard_globals_and_remaps_kept_indices() {
    let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
    write_section(1, &[0x01, 0x60, 0x00, 0x01, 0x7F], &mut wasm); // ord 0: () -> i32
    let mut imp = vec![0x01];
    write_str("env", &mut imp);
    write_str("imp_g", &mut imp);
    imp.extend_from_slice(&[0x03, 0x7F, 0x00]); // global 0: imported imm i32
    write_section(2, &imp, &mut wasm); // ord 1
    write_section(3, &[0x02, 0x00, 0x00], &mut wasm); // ord 2: main_entry(0), split_alpha(1)
    write_section(4, &[0x01, 0x70, 0x00, 0x02], &mut wasm); // ord 3
    // Defined globals 1..=7 (all constants < 64 for 1-byte unsigned SLEB128).
    let globs = [
        0x07,
        0x7F, 0x00, 0x41, 11, 0x0B, // 1: dead guard -> pruned
        0x7F, 0x00, 0x41, 22, 0x0B, // 2: guard read by main_entry -> kept (out 1)
        0x7F, 0x00, 0x41, 33, 0x0B, // 3: guard read by global 4 init -> kept (out 2)
        0x7F, 0x00, 0x23, 0x03, 0x0B, // 4: real_g = global.get 3 -> kept (out 3, init get 2)
        0x7F, 0x01, 0x41, 55, 0x0B, // 5: after_g (relocated) -> kept (out 4)
        0x7F, 0x00, 0x41, 60, 0x0B, // 6: dead guard -> pruned
        0x7F, 0x00, 0x41, 61, 0x0B, // 7: guard read by split_alpha -> kept (out 5)
    ];
    write_section(6, &globs, &mut wasm); // ord 4
    let mut exp = vec![0x08];
    write_str("main_entry", &mut exp);
    exp.extend_from_slice(&[0x00, 0x00]);
    for (name, idx) in [
        ("__rune_split_guard_dead_a", 1u8),
        ("__rune_split_guard_live", 2),
        ("__rune_split_guard_chain", 3),
        ("real_g", 4),
        ("after_g", 5),
        ("__rune_split_guard_dead_b", 6),
        ("__rune_split_guard_chunk", 7),
    ] {
        write_str(name, &mut exp);
        exp.extend_from_slice(&[0x03, idx]);
    }
    write_section(7, &exp, &mut wasm); // ord 5
    let (mut code, mut relocs) = (vec![0x02], Vec::new());
    {
        let mut b = vec![0x00, 0x23, 0x02, 0x23];
        let g5_off = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(5));
        b.extend_from_slice(&[0x6A, 0x10]);
        let call_off = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(1));
        b.extend_from_slice(&[0x6A, 0x0B]);
        push_body(&mut code, &mut relocs, &b, &[(7, g5_off, 2, None), (0, call_off, 1, None)]);
    }
    push_body(&mut code, &mut relocs, &[0x00, 0x23, 0x07, 0x0B], &[]);
    write_section(10, &code, &mut wasm); // ord 6
    let mut symtab = vec![0x03];
    push_func_sym(&mut symtab, 0, 0, Some("main_entry"));
    push_func_sym(&mut symtab, 0, 1, Some("split_alpha"));
    symtab.push(2); // SYMTAB_GLOBAL
    write_uleb128_u32(0, &mut symtab);
    write_uleb128_u32(5, &mut symtab);
    write_str("after_g", &mut symtab);
    push_linking_symtab(&mut wasm, &symtab);
    write_custom_section("reloc.CODE", &encode_reloc_section(6, &relocs), &mut wasm);
    write_custom_section(SPLIT_POINTS_SECTION, b"split_alpha\talpha\n", &mut wasm);

    let plan = build_split_plan(&parse_wasm_module(&wasm).expect("parse")).expect("plan");
    assert_eq!(plan.main.defined_globals, vec![2, 3, 4, 5, 7]);
    let out = split_wasm_bytes(&wasm, true).expect("split guards");
    let main = inspect_compact(&out.files["main.wasm"]);
    assert_eq!(main.global_init_gets.len(), 5);
    assert_eq!(main.global_init_gets[2], vec![2]);
    assert_eq!(main.exports.get("real_g"), Some(&(ExternalKind::Global, 3)));
    assert_eq!(main.exports.get("after_g"), Some(&(ExternalKind::Global, 4)));
    let chunk_g = encode_ranked_export_name("_g", 0);
    assert_eq!(main.exports.get(&chunk_g), Some(&(ExternalKind::Global, 5)));
    assert!(!main.exports.keys().any(|k| k.starts_with("__rune_split_guard_")));
    assert_eq!(main.code_global_gets[0], vec![1, 4]);
    assert_eq!(main.global_names.get(&3).map(String::as_str), Some("real_g"));
    assert_eq!(main.global_names.get(&4).map(String::as_str), Some("after_g"));
    assert!(!main.global_names.values().any(|n| n.starts_with("__rune_split_guard_dead")));
    let alpha = inspect_compact(&out.files[&out.manifest.chunks[0].file]);
    assert!(alpha.imports.contains(&(MAIN_IMPORT_MODULE.into(), chunk_g)));
}

#[test]
fn dynamic_data_offset_pins_preceding_guard_globals_and_prunes_trailing() {
    let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
    write_section(1, &[0x01, 0x60, 0x00, 0x00], &mut wasm); // ord 0: () -> ()
    let mut imp = vec![0x01];
    write_str("env", &mut imp);
    write_str("base", &mut imp);
    imp.extend_from_slice(&[0x03, 0x7F, 0x00]); // global 0: imported imm i32
    write_section(2, &imp, &mut wasm); // ord 1
    write_section(3, &[0x02, 0x00, 0x00], &mut wasm); // ord 2
    write_section(4, &[0x01, 0x70, 0x00, 0x02], &mut wasm); // ord 3
    write_section(5, &[0x01, 0x00, 0x01], &mut wasm); // ord 4
    let globs = [
        0x03,
        0x7F, 0x00, 0x41, 11, 0x0B, // 1: dead guard before dynamic ref -> pinned
        0x7F, 0x00, 0x23, 0x00, 0x0B, // 2: dyn_off = global.get 0 (non-const) -> kept at 2
        0x7F, 0x00, 0x41, 33, 0x0B, // 3: dead guard after dynamic ref -> pruned
    ];
    write_section(6, &globs, &mut wasm); // ord 5
    let mut exp = vec![0x04];
    write_str("main_entry", &mut exp);
    exp.extend_from_slice(&[0x00, 0x00]);
    for (name, idx) in [("__rune_split_guard_before", 1u8), ("dyn_off", 2), ("__rune_split_guard_after", 3)] {
        write_str(name, &mut exp);
        exp.extend_from_slice(&[0x03, idx]);
    }
    write_section(7, &exp, &mut wasm); // ord 6
    let (mut code, mut relocs) = (vec![0x02], Vec::new());
    let mut b = vec![0x00, 0x10];
    let o = b.len();
    b.extend_from_slice(&encode_uleb128_u32_padded5(1));
    b.push(0x0B);
    push_body(&mut code, &mut relocs, &b, &[(0, o, 1, None)]);
    push_body(&mut code, &mut relocs, &[0x00, 0x0B], &[]);
    write_section(10, &code, &mut wasm); // ord 7
    write_section(11, &[0x01, 0x00, 0x23, 0x02, 0x0B, 0x01, 0x42], &mut wasm); // ord 8
    let mut symtab = vec![0x02];
    push_func_sym(&mut symtab, 0, 0, Some("main_entry"));
    push_func_sym(&mut symtab, 0, 1, Some("split_alpha"));
    push_linking_symtab(&mut wasm, &symtab);
    write_custom_section("reloc.CODE", &encode_reloc_section(7, &relocs), &mut wasm);
    write_custom_section(SPLIT_POINTS_SECTION, b"split_alpha\talpha\n", &mut wasm);

    let plan = build_split_plan(&parse_wasm_module(&wasm).expect("parse")).expect("plan");
    assert_eq!(plan.main.defined_globals, vec![1, 2]);
    let out = split_wasm_bytes(&wasm, false).expect("split dynamic");
    let main = inspect_compact(&out.files["main.wasm"]);
    assert_eq!(main.global_init_gets.len(), 2);
    assert_eq!(main.exports.get("dyn_off"), Some(&(ExternalKind::Global, 2)));
}
fn push_data_sym(symtab: &mut Vec<u8>, name: &str, seg: u32, off: u32, size: u32) {
    symtab.push(1);
    write_uleb128_u32(0, symtab);
    write_str(name, symtab);
    write_uleb128_u32(seg, symtab);
    write_uleb128_u32(off, symtab);
    write_uleb128_u32(size, symtab);
}

#[test]
fn orphan_active_data_closes_relocs_and_registers_main_host_and_trampoline() {
    let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
    write_section(1, &[0x01, 0x60, 0x00, 0x01, 0x7F], &mut wasm); // ord 0: () -> i32
    let mut imp = vec![0x01];
    write_str("env", &mut imp);
    write_str("orphan_host", &mut imp);
    imp.extend_from_slice(&[0x00, 0x00]); // func 0
    write_section(2, &imp, &mut wasm); // ord 1
    write_section(3, &[0x05, 0x00, 0x00, 0x00, 0x00, 0x00], &mut wasm); // ord 2: 1..=5
    write_section(4, &[0x01, 0x70, 0x00, 0x02], &mut wasm); // ord 3: table 0
    write_section(5, &[0x01, 0x00, 0x01], &mut wasm); // ord 4: memory 0
    let mut exp = vec![0x01];
    write_str("main_entry", &mut exp);
    exp.extend_from_slice(&[0x00, 0x01]);
    write_section(7, &exp, &mut wasm); // ord 5
    write_section(9, &[0x01, 0x00, 0x41, 0x01, 0x0B, 0x01, 0x04], &mut wasm); // ord 6: slot 1 -> chunk_cb

    let (mut code, mut crelocs) = (vec![0x05], Vec::new());
    push_body(&mut code, &mut crelocs, &[0x00, 0x41, 0x01, 0x0B], &[]); // 1: main_entry (no split call)
    {
        // 2: split_alpha -> call chunk_fn(3), call chunk_stay(5), load chunk_data(6), ref chunk_cb(4)
        let mut b = vec![0x00, 0x10];
        let o3 = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(3));
        b.push(0x10);
        let o5 = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(5));
        b.extend_from_slice(&[0x6A, 0x41]);
        let od = b.len();
        b.extend_from_slice(&encode_sleb128_i32_padded5(2048));
        b.extend_from_slice(&[0x28, 0x02, 0x00, 0x6A, 0x41]);
        let ot = b.len();
        b.extend_from_slice(&encode_sleb128_i32_padded5(1));
        b.extend_from_slice(&[0x6A, 0x0B]);
        push_body(&mut code, &mut crelocs, &b, &[(0, o3, 3, None), (0, o5, 5, None), (4, od, 6, Some(0)), (1, ot, 4, None)]);
    }
    push_body(&mut code, &mut crelocs, &[0x00, 0x41, 0x0B, 0x0B], &[]); // 3: chunk_fn
    for (addr, sym) in [(3072i32, 7u32), (4096, 8)] {
        let mut b = vec![0x00, 0x41];
        let o = b.len();
        b.extend_from_slice(&encode_sleb128_i32_padded5(addr));
        b.extend_from_slice(&[0x28, 0x02, 0x00, 0x0B]);
        push_body(&mut code, &mut crelocs, &b, &[(4, o, sym, Some(0))]); // 4: chunk_cb, 5: chunk_stay
    }
    write_section(10, &code, &mut wasm); // ord 7

    let mut data = vec![0x04, 0x00, 0x41];
    write_sleb128_i64(1024, &mut data);
    data.push(0x0B);
    write_uleb128_u32(24, &mut data);
    let s0 = data.len() as u32;
    data.extend_from_slice(&[0xAA; 24]);
    for (off, val) in [(2048i64, 11u32), (3072, 22), (4096, 33)] {
        data.extend_from_slice(&[0x00, 0x41]);
        write_sleb128_i64(off, &mut data);
        data.extend_from_slice(&[0x0B, 0x04]);
        data.extend_from_slice(&val.to_le_bytes());
    }
    write_section(11, &data, &mut wasm); // ord 8
    let drelocs = [
        (26u8, s0, 3, None), (26, s0 + 4, 0, None), (26, s0 + 8, 2, None),
        (8, s0 + 12, 3, Some(0)), (2, s0 + 16, 4, None), (5, s0 + 20, 6, Some(0)),
    ];
    let mut symtab = vec![9];
    push_func_sym(&mut symtab, 0x10 | 0x40, 0, Some("orphan_host"));
    for (idx, name) in [(1, "main_entry"), (2, "split_alpha"), (3, "chunk_fn"), (4, "chunk_cb"), (5, "chunk_stay")] {
        push_func_sym(&mut symtab, 0, idx, Some(name));
    }
    push_data_sym(&mut symtab, "chunk_data", 1, 0, 4);
    push_data_sym(&mut symtab, "chain_data", 2, 0, 4);
    push_data_sym(&mut symtab, "stay_data", 3, 0, 4);
    push_linking_symtab(&mut wasm, &symtab);
    write_custom_section("reloc.CODE", &encode_reloc_section(7, &crelocs), &mut wasm);
    write_custom_section("reloc.DATA", &encode_reloc_section(8, &drelocs), &mut wasm);
    write_custom_section(SPLIT_POINTS_SECTION, b"split_alpha\talpha\n", &mut wasm);
    Validator::new().validate_all(&wasm).expect("valid orphan fixture");

    let plan = build_split_plan(&parse_wasm_module(&wasm).expect("parse")).expect("plan");
    assert!(plan.main.defined_funcs.contains(&3) && plan.main.defined_funcs.contains(&4));
    assert!(!plan.main.defined_funcs.contains(&2) && !plan.main.defined_funcs.contains(&5));
    assert_eq!(plan.main.data_segments, vec![0, 1, 2]);
    assert!(plan.main.imported_funcs.iter().any(|i| i.input_func_idx == 0));
    assert!(plan.main.trampolines.iter().any(|&(f, _)| f == 2));
    assert!(plan.chunks[0].defined_funcs.contains(&2) && plan.chunks[0].defined_funcs.contains(&5));
    assert!(!plan.chunks[0].defined_funcs.contains(&3) && !plan.chunks[0].defined_funcs.contains(&4));
    assert_eq!(plan.chunks[0].data_segments, vec![3]);
    let bridge = plan.chunks[0].imported_funcs.iter().find(|i| i.input_func_idx == 3).expect("chunk_fn bridge");
    assert_eq!(bridge.module, MAIN_IMPORT_MODULE);

    let out = split_wasm_bytes(&wasm, true).expect("split orphan fixture");
    let main = inspect_compact(&out.files["main.wasm"]);
    let alpha = inspect_compact(&out.files[&out.manifest.chunks[0].file]);
    assert!(main.imports.contains(&("env".into(), "orphan_host".into())));
    assert!(alpha.imports.contains(&(MAIN_IMPORT_MODULE.into(), bridge.name.clone())));
    let find_fn = |want: &str| *main.func_names.iter().find(|(_, n)| n.as_str() == want).expect(want).0;
    let (chunk_fn_out, tramp_out) = (find_fn("chunk_fn"), find_fn(&format!("{TRAMPOLINE_NAME_PREFIX}split_alpha")));
    let (mut code_start, mut def_idx, mut chunk_fn_off, mut seg0) = (0usize, 0u32, 0u32, Vec::new());
    for payload in Parser::new(0).parse_all(&out.files["main.wasm"]) {
        match payload.expect("parse main") {
            Payload::CodeSectionStart { range, .. } => code_start = range.start,
            Payload::CodeSectionEntry(body) => {
                if 1 + def_idx == chunk_fn_out { chunk_fn_off = (body.range().start - code_start) as u32; }
                def_idx += 1;
            }
            Payload::DataSection(r) => seg0 = r.into_iter().next().unwrap().unwrap().data.to_vec(),
            _ => {}
        }
    }
    let word = |o: usize| u32::from_le_bytes(seg0[o..o + 4].try_into().unwrap());
    assert_eq!((word(0), word(4), word(8), word(12), word(16), word(20)), (chunk_fn_out, 0, tramp_out, chunk_fn_off, 1, 2048));
    assert!(chunk_fn_off > 0);
}

#[test]
fn element_expressions_preserve_slots_clear_overwrites_and_advance_dispatch_base() {
    let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
    write_section(1, &[0x01, 0x60, 0x00, 0x01, 0x7F], &mut wasm); // ord 0: () -> i32
    let mut imp = vec![0x01];
    write_str("env", &mut imp);
    write_str("imp_fn", &mut imp);
    imp.extend_from_slice(&[0x03, 0x70, 0x00]); // global 0: imported imm funcref
    write_section(2, &imp, &mut wasm); // ord 1
    write_section(3, &[0x06, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00], &mut wasm); // ord 2: 0..=5
    write_section(4, &[0x01, 0x70, 0x00, 0x01], &mut wasm); // ord 3: initial 1 (< max_end 7)
    write_section(6, &[0x02, 0x70, 0x00, 0xD2, 0x04, 0x0B, 0x70, 0x00, 0x23, 0x01, 0x0B], &mut wasm); // ord 4: g1=ref 4, g2=get 1
    let mut exp = vec![0x01];
    write_str("main_entry", &mut exp);
    exp.extend_from_slice(&[0x00, 0x00]);
    write_section(7, &exp, &mut wasm); // ord 5
    // Seg 0 @ slot 1: [ref.null, global.get 2, global.get 0, ref.func 2, ref.func 3, ref.func 5]
    // Seg 1 @ slot 6: [ref.null] (clears cleared_cb while leaving max_end = 7)
    let elem = [
        0x02,
        0x04, 0x41, 0x01, 0x0B, 0x06,
        0xD0, 0x70, 0x0B, 0x23, 0x02, 0x0B, 0x23, 0x00, 0x0B,
        0xD2, 0x02, 0x0B, 0xD2, 0x03, 0x0B, 0xD2, 0x05, 0x0B,
        0x04, 0x41, 0x06, 0x0B, 0x01, 0xD0, 0x70, 0x0B,
    ];
    write_section(9, &elem, &mut wasm); // ord 6
    let (mut code, mut relocs) = (vec![0x06], Vec::new());
    for sym in [3u32, 2] {
        let mut b = vec![0x00, 0x41];
        let o = b.len();
        b.extend_from_slice(&encode_sleb128_i32_padded5(0));
        b.push(0x0B);
        push_body(&mut code, &mut relocs, &b, &[(1, o, sym, None)]); // 0: main_entry, 1: split_alpha
    }
    for v in 20u8..24 { push_body(&mut code, &mut relocs, &[0x00, 0x41, v, 0x0B], &[]); }
    write_section(10, &code, &mut wasm); // ord 7
    let mut symtab = vec![6];
    for (i, n) in [(0, "main_entry"), (1, "split_alpha"), (2, "chunk_cb"), (3, "main_cb"), (4, "glob_cb"), (5, "cleared_cb")] {
        push_func_sym(&mut symtab, 0, i, Some(n));
    }
    push_linking_symtab(&mut wasm, &symtab);
    write_custom_section("reloc.CODE", &encode_reloc_section(7, &relocs), &mut wasm);
    write_custom_section(SPLIT_POINTS_SECTION, b"split_alpha\talpha\n", &mut wasm);
    Validator::new_with_features(WasmFeatures::all()).validate_all(&wasm).expect("valid elem-expr fixture");

    let parsed = parse_wasm_module(&wasm).expect("parse elem-expr");
    use ParsedElemItem::{Func, Null, Other};
    assert_eq!(parsed.elements[0].funcs, vec![Null, Func(4), Other, Func(2), Func(3), Func(5)]);
    assert_eq!(parsed.elements[1].funcs, vec![Null]);
    let plan = build_split_plan(&parsed).expect("plan elem-expr");
    assert_eq!(plan.main.active_elements, vec![(2, PlannedElemTarget::Func(4)), (5, PlannedElemTarget::Func(3))]);
    assert_eq!(plan.dispatch_slots[&1], 7);
    assert!(!plan.main.defined_funcs.contains(&5));
    assert_eq!(plan.chunks[0].active_elements, vec![(4, PlannedElemTarget::Func(2)), (7, PlannedElemTarget::Func(1))]);

    let out = split_wasm_bytes(&wasm, false).expect("split elem-expr");
    let read_slots_and_export_i32 = |bytes: &[u8], export_name: &str| {
        Validator::new().validate_all(bytes).expect("valid emitted wasm");
        let (mut slots, mut target, mut def_idx, mut val) = (Vec::new(), None, 0u32, None);
        for p in Parser::new(0).parse_all(bytes) {
            match p.expect("parse") {
                Payload::ExportSection(r) => for e in r {
                    let e = e.expect("exp");
                    if e.kind == ExternalKind::Func && e.name == export_name { target = Some(e.index); }
                },
                Payload::ElementSection(r) => for e in r {
                    let e = e.expect("elem");
                    if let (ElementKind::Active { offset_expr, .. }, ElementItems::Functions(fs)) = (e.kind, e.items) {
                        let base = match offset_expr.get_operators_reader().read().unwrap() { Operator::I32Const { value } => value as u32, _ => unreachable!() };
                        for (i, _) in fs.into_iter().enumerate() { slots.push(base + i as u32); }
                    }
                },
                Payload::CodeSectionEntry(body) => {
                    if target == Some(def_idx) {
                        for op in body.get_operators_reader().unwrap() {
                            if let Operator::I32Const { value } = op.unwrap() { val = Some(value); break; }
                        }
                    }
                    def_idx += 1;
                }
                _ => {}
            }
        }
        (slots, val)
    };
    assert_eq!(read_slots_and_export_i32(&out.files["main.wasm"], "main_entry"), (vec![2, 5], Some(5)));
    assert_eq!(read_slots_and_export_i32(&out.files[&out.manifest.chunks[0].file], "split_alpha"), (vec![4, 7], Some(4)));
}
