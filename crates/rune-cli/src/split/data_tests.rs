//! Unit tests for active data-segment coalescing in `rune split`.

use std::sync::Arc;

use wasmparser::{ElementItems, ElementKind, Operator, Parser, Payload, TypeRef, Validator};

use crate::split::abi::{MAIN_IMPORT_MODULE, SHARED_IMPORT_MODULE, SPLIT_POINTS_SECTION};
use crate::split::data::{
    coalesce_data_segments, collect_indexed_data_segments, write_data_section, write_element_section,
};
use crate::split::dense::{DenseBitSet, DenseMap};
use crate::split::graph::{Owner, build_split_plan};
use crate::split::names::DenseNames;
use crate::split::patch::{
    PatchMaps, encode_sleb128_i32_padded5, write_custom_section, write_section, write_sleb128_i64,
    write_str, write_uleb128_u32,
};
use crate::split::plan::ModulePlan;
use crate::split::reloc::{
    FuncEdgeArena, LinkingMetadata, ParsedData, ParsedDataKind, ParsedFuncBody, ParsedModule,
    parse_wasm_module,
};
use crate::split::split_wasm_bytes;

fn active(memory_index: u32, offset: u32, bytes: &[u8]) -> ParsedData {
    ParsedData {
        kind: ParsedDataKind::Active { memory_index, offset_expr: Vec::new(), offset_const: Some(offset) },
        data: bytes.to_vec(),
        range: 0..0,
        data_start_in_file: 0,
        relocs: Vec::new(),
    }
}

fn active_dynamic(memory_index: u32, bytes: &[u8]) -> ParsedData {
    ParsedData {
        kind: ParsedDataKind::Active { memory_index, offset_expr: vec![0x23, 0x00, 0x0B], offset_const: None },
        data: bytes.to_vec(),
        range: 0..0,
        data_start_in_file: 0,
        relocs: Vec::new(),
    }
}

fn passive(bytes: &[u8]) -> ParsedData {
    ParsedData {
        kind: ParsedDataKind::Passive,
        data: bytes.to_vec(),
        range: 0..0,
        data_start_in_file: 0,
        relocs: Vec::new(),
    }
}

fn empty_module(data_segments: Vec<ParsedData>) -> ParsedModule {
    ParsedModule {
        raw: Vec::new(),
        types: Vec::new(),
        imports: Vec::new(),
        num_imported_funcs: 0,
        num_imported_globals: 0,
        imported_funcs: Vec::new(),
        imported_globals: Vec::new(),
        defined_func_types: Vec::new(),
        defined_tables: Vec::new(),
        defined_memories: Vec::new(),
        defined_globals: Vec::new(),
        exports: Vec::new(),
        start_func: None,
        elements: Vec::new(),
        bodies: Vec::new(),
        edges: FuncEdgeArena::default(),
        data_segments,
        split_points: Vec::new(),
        has_split_points_section: false,
        linking: LinkingMetadata::default(),
        preserved_customs: Vec::new(),
        func_names: DenseNames::new(),
        global_names: DenseNames::new(),
        icf_redirects: Vec::new(),
    }
}

fn plan_for(owner: Owner, data_segments: Vec<u32>) -> ModulePlan {
    ModulePlan {
        name: "test".to_string(),
        owner,
        imported_funcs: Vec::new(),
        imported_globals: Vec::new(),
        import_memory: None,
        define_memory: None,
        import_table: None,
        define_table: None,
        defined_globals: Vec::new(),
        defined_funcs: Vec::new(),
        trampolines: Vec::new(),
        export_wrappers: Vec::new(),
        exports: Vec::new(),
        start_func: None,
        active_elements: Vec::new(),
        null_elements: Vec::new(),
        data_segments,
        manifest_imports: Vec::new(),
        split_point_symbols: Vec::new(),
        all_table_slots: Arc::new(DenseMap::new()),
    }
}

#[test]
fn main_coalesces_contiguous_and_small_empty_gaps_only() {
    let module = empty_module(vec![
        active(0, 100, &[1, 2]), // 0: main [100, 102)
        active(0, 102, &[3, 4]), // 1: main [102, 104) contiguous with 0
        active(0, 108, &[5]),    // 2: main [108, 109) 4B empty gap -> merged
        active(0, 112, &[9, 9]), // 3: chunk [112, 114) blocks gap [109, 116)
        active(0, 116, &[6]),    // 4: main [116, 117) NOT merged across chunk seg 3
        active(0, 140, &[7]),    // 5: main [140, 141) 23B gap > MAX_MAIN_GAP -> NOT merged
    ]);
    let plan = plan_for(Owner::Main, vec![0, 1, 2, 4, 5]);
    let groups = coalesce_data_segments(&module, &plan, &DenseBitSet::new());
    let members: Vec<&[u32]> = groups.iter().map(|g| groups.members(g)).collect();
    assert_eq!(members, vec![&[0, 1, 2][..], &[4][..], &[5][..]]);
    assert_eq!(groups.groups[0].base_offset, 100);
    assert_eq!(groups.groups[0].total_len, 9);

    let empty_map = DenseMap::new();
    let patch_maps = PatchMaps {
        module_name: "main",
        type_map: &empty_map,
        func_map: &empty_map,
        global_map: &empty_map,
        table_slots: &empty_map,
    };
    let mut encoded = Vec::new();
    write_data_section(&module, &groups, &patch_maps, &empty_map, &mut encoded).unwrap();
    // Section id 11, verify zero-padded bytes [1, 2, 3, 4, 0, 0, 0, 0, 5] appear in output.
    assert_eq!(encoded[0], 11);
    assert!(encoded.windows(9).any(|w| w == [1, 2, 3, 4, 0, 0, 0, 0, 5]));
}

#[test]
fn chunk_coalesces_exact_contiguous_only() {
    let module = empty_module(vec![
        active(0, 100, &[1, 2]),
        active(0, 102, &[3]),
        active(0, 106, &[4]),
    ]);
    let plan = plan_for(Owner::Chunk("settings".into()), vec![0, 1, 2]);
    let groups = coalesce_data_segments(&module, &plan, &DenseBitSet::new());
    let members: Vec<&[u32]> = groups.iter().map(|g| groups.members(g)).collect();
    assert_eq!(members, vec![&[0, 1][..], &[2][..]]);
}

#[test]
fn indexed_and_passive_segments_never_coalesce() {
    let module = empty_module(vec![
        active(0, 10, &[1]),
        active(0, 11, &[2]),
        active(0, 12, &[3]),
        passive(&[4]),
    ]);
    let indexed: DenseBitSet = [1u32].into_iter().collect();
    let plan = plan_for(Owner::Main, vec![0, 1, 2, 3]);
    let groups = coalesce_data_segments(&module, &plan, &indexed);
    let members: Vec<&[u32]> = groups.iter().map(|g| groups.members(g)).collect();
    assert_eq!(members, vec![&[0][..], &[1][..], &[2][..], &[3][..]]);
}

#[test]
fn dynamic_offset_disables_gap_bridging_for_that_memory() {
    let module = empty_module(vec![
        active(0, 10, &[1]),
        active(0, 11, &[2]),
        active(0, 14, &[3]),
        active_dynamic(0, &[4]),
    ]);
    let plan = plan_for(Owner::Main, vec![0, 1, 2, 3]);
    let groups = coalesce_data_segments(&module, &plan, &DenseBitSet::new());
    let members: Vec<&[u32]> = groups.iter().map(|g| groups.members(g)).collect();
    assert_eq!(members, vec![&[0, 1][..], &[2][..], &[3][..]]);
}

#[test]
fn overlapping_chunk_spans_block_main_gap_bridging() {
    let module = empty_module(vec![
        active(0, 20, &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]), // chunk [20, 30)
        active(0, 21, &[0]),                              // nested chunk [21, 22)
        active(0, 18, &[1, 2]),                           // main [18, 20)
        active(0, 30, &[3]),                              // main [30, 31) gap [20, 30) overlaps [20, 30)
    ]);
    let plan = plan_for(Owner::Main, vec![2, 3]);
    let groups = coalesce_data_segments(&module, &plan, &DenseBitSet::new());
    assert_eq!(groups.len(), 2);
}

#[test]
fn collect_indexed_detects_memory_init_and_data_drop() {
    // memory.init data=2 mem=0 (0xFC 0x08 0x02 0x00), data.drop data=5 (0xFC 0x09 0x05), end (0x0B)
    let raw = vec![0x00, 0xFC, 0x08, 0x02, 0x00, 0xFC, 0x09, 0x05, 0x0B];
    let mut module = empty_module((0..6).map(|_| passive(&[])).collect());
    module.raw = raw;
    module.bodies.push(ParsedFuncBody {
        body_range: 0..9,
        ops_start: 1,
        direct_funcs: 0..0,
        direct_calls: 0..0,
        ref_funcs: 0..0,
        used_globals: 0..0,
        used_data: 0..0,
        used_tables: 0..0,
        used_types: 0..0,
        indirect_call_types: 0..0,
        uses_memory: false,
        uses_bulk_data: true,
        relocs: Vec::new(),
    });
    let indexed = collect_indexed_data_segments(&module, &[0]).unwrap();
    let expected: DenseBitSet = [2u32, 5].into_iter().collect();
    assert_eq!(indexed, expected);
}

#[test]
fn collect_indexed_rejects_out_of_range_without_allocating() {
    // data.drop data=0xFFFF_FFFE (0xFC 0x09 0xFE 0xFF 0xFF 0xFF 0x0F), end (0x0B)
    let raw = vec![0x00, 0xFC, 0x09, 0xFE, 0xFF, 0xFF, 0xFF, 0x0F, 0x0B];
    let mut module = empty_module(vec![passive(&[])]);
    module.raw = raw;
    module.bodies.push(ParsedFuncBody {
        body_range: 0..9,
        ops_start: 1,
        direct_funcs: 0..0,
        direct_calls: 0..0,
        ref_funcs: 0..0,
        used_globals: 0..0,
        used_data: 0..0,
        used_tables: 0..0,
        used_types: 0..0,
        indirect_call_types: 0..0,
        uses_memory: false,
        uses_bulk_data: true,
        relocs: Vec::new(),
    });
    let err = collect_indexed_data_segments(&module, &[0]).unwrap_err();
    assert!(err.message.contains("out of range"), "{}", err.message);
}

#[test]
fn high_memory_index_uses_overflow_without_allocating() {
    const DYN_MEM: u32 = u32::MAX - 1;
    const HUGE_MEM: u32 = u32::MAX;
    let module = empty_module(vec![
        active(0, 10, &[1]),           // 0: mem 0 [10, 11)
        active(0, 13, &[2]),           // 1: mem 0 [13, 14) -> merged (2B empty gap)
        active(DYN_MEM, 10, &[3]),     // 2: dyn overflow mem [10, 11)
        active(DYN_MEM, 11, &[4]),     // 3: dyn overflow mem [11, 12) -> contiguous, merged
        active(DYN_MEM, 14, &[5]),     // 4: dyn overflow mem [14, 15) -> NOT merged (dynamic)
        active_dynamic(DYN_MEM, &[6]), // 5: disables gap bridging on DYN_MEM only
        active(HUGE_MEM, 20, &[7]),    // 6: overflow mem [20, 21)
        active(HUGE_MEM, 24, &[8]),    // 7: overflow mem [24, 25) -> merged (3B empty gap)
        active(HUGE_MEM, 26, &[9]),    // 8: chunk seg blocking [25, 28)
        active(HUGE_MEM, 28, &[10]),   // 9: overflow mem [28, 29) -> NOT merged across seg 8
    ]);
    let plan = plan_for(Owner::Main, vec![0, 1, 2, 3, 4, 5, 6, 7, 9]);
    let groups = coalesce_data_segments(&module, &plan, &DenseBitSet::new());
    let members: Vec<&[u32]> = groups.iter().map(|g| groups.members(g)).collect();
    assert_eq!(members, vec![&[0, 1][..], &[2, 3][..], &[4][..], &[5][..], &[6, 7][..], &[9][..]]);
    assert_eq!(groups.groups[4].total_len, 5);
}
fn encode_reloc_sec(target_ord: u32, entries: &[(u8, u32, u32, Option<i32>)]) -> Vec<u8> {
    let mut out = Vec::new();
    write_uleb128_u32(target_ord, &mut out);
    write_uleb128_u32(entries.len() as u32, &mut out);
    for &(ty, off, sym, addend) in entries {
        out.push(ty);
        write_uleb128_u32(off, &mut out);
        write_uleb128_u32(sym, &mut out);
        if let Some(a) = addend { write_sleb128_i64(a as i64, &mut out); }
    }
    out
}

fn push_sym_fn(symtab: &mut Vec<u8>, flags: u32, idx: u32, name: &str) {
    symtab.push(0);
    write_uleb128_u32(flags, symtab);
    write_uleb128_u32(idx, symtab);
    write_str(name, symtab);
}

fn push_sym_data(symtab: &mut Vec<u8>, name: &str, seg: u32, size: u32) {
    symtab.push(1);
    write_uleb128_u32(0, symtab);
    write_str(name, symtab);
    write_uleb128_u32(seg, symtab);
    write_uleb128_u32(0, symtab);
    write_uleb128_u32(size, symtab);
}

fn push_link_sec(wasm: &mut Vec<u8>, symtab: &[u8]) {
    let mut linking = Vec::new();
    write_uleb128_u32(2, &mut linking);
    linking.push(8);
    write_uleb128_u32(symtab.len() as u32, &mut linking);
    linking.extend_from_slice(symtab);
    write_custom_section("linking", &linking, wasm);
}

fn push_code_body(code: &mut Vec<u8>, relocs: &mut Vec<(u8, u32, u32, Option<i32>)>, body: &[u8], local: &[(u8, usize, u32, Option<i32>)]) {
    write_uleb128_u32(body.len() as u32, code);
    let base = code.len();
    code.extend_from_slice(body);
    for &(ty, off, sym, addend) in local { relocs.push((ty, (base + off) as u32, sym, addend)); }
}

#[test]
fn chunk_and_shared_data_func_index_relocs_wire_bridges_after_promotion() {
    // funcs: 0 env::chunk_host, 1 main_entry, 2 split_alpha, 3 split_beta,
    //        4 alpha_promoted (promoted from alpha -> main by orphan seg 0),
    //        5 shared_promoted (promoted from shared -> main by orphan seg 0),
    //        6 shared_fn (kept in shared via seg 2).
    // NO direct call in split_alpha or split_beta to 0, 3, 4, 5, or 6!
    let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
    write_section(1, &[0x01, 0x60, 0x00, 0x01, 0x7F], &mut wasm); // ord 0: () -> i32
    let mut imp = vec![0x01];
    write_str("env", &mut imp);
    write_str("chunk_host", &mut imp);
    imp.extend_from_slice(&[0x00, 0x00]); // func 0
    write_section(2, &imp, &mut wasm); // ord 1
    write_section(3, &[0x06, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00], &mut wasm); // ord 2: 1..=6
    write_section(4, &[0x01, 0x70, 0x00, 0x02], &mut wasm); // ord 3: table 0
    write_section(5, &[0x01, 0x00, 0x01], &mut wasm); // ord 4: memory 0
    let mut exp = vec![0x01];
    write_str("main_entry", &mut exp);
    exp.extend_from_slice(&[0x00, 0x01]);
    write_section(7, &exp, &mut wasm); // ord 5

    let (mut code, mut crelocs) = (vec![0x06], Vec::new());
    push_code_body(&mut code, &mut crelocs, &[0x00, 0x41, 1, 0x0B], &[]); // 1: main_entry
    {
        // 2: split_alpha loads alpha_data (sym 7, @2048) + shared_data (sym 8, @3072)
        let mut b = vec![0x00, 0x41];
        let o1 = b.len();
        b.extend_from_slice(&encode_sleb128_i32_padded5(2048));
        b.extend_from_slice(&[0x28, 0x02, 0x00, 0x41]);
        let o2 = b.len();
        b.extend_from_slice(&encode_sleb128_i32_padded5(3072));
        b.extend_from_slice(&[0x28, 0x02, 0x00, 0x6A, 0x0B]);
        push_code_body(&mut code, &mut crelocs, &b, &[(4, o1, 7, Some(0)), (4, o2, 8, Some(0))]);
    }
    {
        // 3: split_beta loads shared_data (sym 8, @3072)
        let mut b = vec![0x00, 0x41];
        let o2 = b.len();
        b.extend_from_slice(&encode_sleb128_i32_padded5(3072));
        b.extend_from_slice(&[0x28, 0x02, 0x00, 0x0B]);
        push_code_body(&mut code, &mut crelocs, &b, &[(4, o2, 8, Some(0))]);
    }
    for v in [44u8, 55, 66] { push_code_body(&mut code, &mut crelocs, &[0x00, 0x41, v, 0x0B], &[]); }
    write_section(10, &code, &mut wasm); // ord 6

    // seg 0 @1024 (orphan, 8B): FunctionIndexI32 -> alpha_promoted(4), shared_promoted(5)
    // seg 1 @2048 (alpha, 16B): FunctionIndexI32 -> alpha_promoted(4), chunk_host(0), shared_fn(6), split_beta(3)
    // seg 2 @3072 (shared, 8B): FunctionIndexI32 -> shared_fn(6), shared_promoted(5)
    let mut data = vec![0x03];
    let mut bases = Vec::new();
    for (off, len) in [(1024i64, 8u32), (2048, 16), (3072, 8)] {
        data.extend_from_slice(&[0x00, 0x41]);
        write_sleb128_i64(off, &mut data);
        data.push(0x0B);
        write_uleb128_u32(len, &mut data);
        bases.push(data.len() as u32);
        data.resize(data.len() + len as usize, 0xCC);
    }
    write_section(11, &data, &mut wasm); // ord 7
    let drelocs = [
        (26u8, bases[0], 4, None), (26, bases[0] + 4, 5, None),
        (26, bases[1], 4, None), (26, bases[1] + 4, 0, None), (26, bases[1] + 8, 6, None), (26, bases[1] + 12, 3, None),
        (26, bases[2], 6, None), (26, bases[2] + 4, 5, None),
    ];
    let mut symtab = vec![9];
    push_sym_fn(&mut symtab, 0x10 | 0x40, 0, "chunk_host");
    for (i, n) in [(1, "main_entry"), (2, "split_alpha"), (3, "split_beta"), (4, "alpha_promoted"), (5, "shared_promoted"), (6, "shared_fn")] {
        push_sym_fn(&mut symtab, 0, i, n);
    }
    push_sym_data(&mut symtab, "alpha_data", 1, 16);
    push_sym_data(&mut symtab, "shared_data", 2, 8);
    push_link_sec(&mut wasm, &symtab);
    write_custom_section("reloc.CODE", &encode_reloc_sec(6, &crelocs), &mut wasm);
    write_custom_section("reloc.DATA", &encode_reloc_sec(7, &drelocs), &mut wasm);
    write_custom_section(SPLIT_POINTS_SECTION, b"split_alpha\talpha\nsplit_beta\tbeta\n", &mut wasm);
    Validator::new().validate_all(&wasm).expect("valid fixture");

    let plan = build_split_plan(&parse_wasm_module(&wasm).expect("parse")).expect("plan");
    assert!(plan.main.defined_funcs.contains(&4) && plan.main.defined_funcs.contains(&5));
    assert!(plan.main.imported_funcs.iter().any(|i| i.input_func_idx == 0));
    let shared_plan = plan.shared.as_ref().expect("shared chunk");
    assert_eq!(shared_plan.defined_funcs, vec![6]);
    assert_eq!(shared_plan.data_segments, vec![2]);
    let sh_bridge = shared_plan.imported_funcs.iter().find(|i| i.input_func_idx == 5).expect("shared imports shared_promoted");
    assert_eq!(sh_bridge.module, MAIN_IMPORT_MODULE);
    let alpha_plan = plan.chunks.iter().find(|c| c.owner == Owner::Chunk("alpha".into())).expect("alpha");
    assert_eq!(alpha_plan.data_segments, vec![1]);
    let a_prom = alpha_plan.imported_funcs.iter().find(|i| i.input_func_idx == 4).expect("alpha imports alpha_promoted");
    let a_host = alpha_plan.imported_funcs.iter().find(|i| i.input_func_idx == 0).expect("alpha imports chunk_host");
    let a_sh = alpha_plan.imported_funcs.iter().find(|i| i.input_func_idx == 6).expect("alpha imports shared_fn");
    assert_eq!((a_prom.module.as_str(), a_host.module.as_str(), a_sh.module.as_str()), (MAIN_IMPORT_MODULE, MAIN_IMPORT_MODULE, SHARED_IMPORT_MODULE));
    assert!(alpha_plan.trampolines.iter().any(|&(f, _)| f == 3) && alpha_plan.import_table.is_some());

    let out = split_wasm_bytes(&wasm, true).expect("split succeeds");
    let inspect = |bytes: &[u8]| {
        Validator::new().validate_all(bytes).expect("valid emitted wasm");
        let (mut fn_imports, mut has_tbl_imp, mut first_data) = (Vec::new(), false, Vec::new());
        let mut num_fn_defs = 0u32;
        for p in Parser::new(0).parse_all(bytes) {
            match p.expect("parse") {
                Payload::ImportSection(r) => for i in r {
                    let i = i.expect("imp");
                    match i.ty {
                        TypeRef::Func(_) => fn_imports.push((i.module.to_string(), i.name.to_string())),
                        TypeRef::Table(_) => has_tbl_imp = true,
                        _ => {}
                    }
                },
                Payload::FunctionSection(r) => num_fn_defs = r.count(),
                Payload::DataSection(r) => first_data = r.into_iter().next().unwrap().unwrap().data.to_vec(),
                _ => {}
            }
        }
        (fn_imports, has_tbl_imp, num_fn_defs, first_data)
    };
    inspect(&out.files["main.wasm"]);
    let (sh_imps, _, _, sh_data) = inspect(&out.files[&out.manifest.shared.as_ref().expect("shared").file]);
    let (a_imps, a_tbl, a_defs, a_data) = inspect(&out.files[&out.manifest.chunks.iter().find(|c| c.name == "alpha").unwrap().file]);
    inspect(&out.files[&out.manifest.chunks.iter().find(|c| c.name == "beta").unwrap().file]);
    assert!(a_tbl && a_defs == 2); // split_alpha + split_beta trampoline
    let idx_of = |imps: &[(String, String)], m: &str, n: &str| imps.iter().position(|(im, iname)| im == m && iname == n).unwrap() as u32;
    let word = |buf: &[u8], o: usize| u32::from_le_bytes(buf[o..o + 4].try_into().unwrap());
    let tramp_beta = a_imps.len() as u32 + 1;
    assert_eq!(
        (word(&a_data, 0), word(&a_data, 4), word(&a_data, 8), word(&a_data, 12)),
        (idx_of(&a_imps, MAIN_IMPORT_MODULE, &a_prom.name), idx_of(&a_imps, MAIN_IMPORT_MODULE, &a_host.name), idx_of(&a_imps, SHARED_IMPORT_MODULE, &a_sh.name), tramp_beta),
    );
    assert_eq!(
        (word(&sh_data, 0), word(&sh_data, 4)),
        (sh_imps.len() as u32, idx_of(&sh_imps, MAIN_IMPORT_MODULE, &sh_bridge.name)),
    );
}

#[test]
fn imported_table_emits_explicit_ref_null_overwrites_and_local_table_omits_them() {
    let build = |imported_table: bool| {
        let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
        let mut ord = 0u32;
        write_section(1, &[0x01, 0x60, 0x00, 0x01, 0x7F], &mut wasm); ord += 1;
        let mut imp = vec![1 + u8::from(imported_table)];
        write_str("env", &mut imp); write_str("imp_fn", &mut imp); imp.extend_from_slice(&[0x03, 0x70, 0x00]); // global 0
        if imported_table {
            write_str("env", &mut imp); write_str("tbl", &mut imp); imp.extend_from_slice(&[0x01, 0x70, 0x00, 0x01]);
        }
        write_section(2, &imp, &mut wasm); ord += 1;
        write_section(3, &[0x05, 0x00, 0x00, 0x00, 0x00, 0x00], &mut wasm); ord += 1; // 0..=4
        if !imported_table { write_section(4, &[0x01, 0x70, 0x00, 0x01], &mut wasm); ord += 1; }
        let mut exp = vec![0x01];
        write_str("main_entry", &mut exp); exp.extend_from_slice(&[0x00, 0x00]);
        write_section(7, &exp, &mut wasm); ord += 1;
        // seg 0 @0: [null, get 0, ref 2, ref 3, null, null, null, null]
        // seg 1 @3: [null, ref 4, null, null, get 0]
        // Result: funcs={2:2, 4:4}, nulls=[0, 3, 5, 6], other=[1, 7], max_end=8
        let elem = [
            0x02,
            0x04, 0x41, 0x00, 0x0B, 0x08,
            0xD0, 0x70, 0x0B, 0x23, 0x00, 0x0B, 0xD2, 0x02, 0x0B, 0xD2, 0x03, 0x0B,
            0xD0, 0x70, 0x0B, 0xD0, 0x70, 0x0B, 0xD0, 0x70, 0x0B, 0xD0, 0x70, 0x0B,
            0x04, 0x41, 0x03, 0x0B, 0x05,
            0xD0, 0x70, 0x0B, 0xD2, 0x04, 0x0B, 0xD0, 0x70, 0x0B, 0xD0, 0x70, 0x0B, 0x23, 0x00, 0x0B,
        ];
        write_section(9, &elem, &mut wasm); ord += 1;
        let code_ord = ord;
        let mut code = vec![0x05];
        for v in 0u8..5 { code.extend_from_slice(&[0x04, 0x00, 0x41, v, 0x0B]); }
        write_section(10, &code, &mut wasm);
        let mut symtab = vec![5];
        for (i, n) in [(0, "main_entry"), (1, "split_alpha"), (2, "main_cb"), (3, "cleared_cb"), (4, "restored_cb")] {
            push_sym_fn(&mut symtab, 0, i, n);
        }
        push_link_sec(&mut wasm, &symtab);
        write_custom_section("reloc.CODE", &encode_reloc_sec(code_ord, &[]), &mut wasm);
        write_custom_section(SPLIT_POINTS_SECTION, b"split_alpha\talpha\n", &mut wasm);
        Validator::new().validate_all(&wasm).expect("valid table fixture");
        wasm
    };
    let read_elems = |bytes: &[u8]| {
        Validator::new().validate_all(bytes).expect("valid emitted wasm");
        let (mut func_slots, mut null_runs) = (Vec::new(), Vec::new());
        for p in Parser::new(0).parse_all(bytes) {
            if let Payload::ElementSection(r) = p.expect("parse") {
                for e in r {
                    let e = e.expect("elem");
                    let ElementKind::Active { table_index, offset_expr } = e.kind else { continue };
                    assert_eq!(table_index.unwrap_or(0), 0);
                    let base = match offset_expr.get_operators_reader().read().unwrap() { Operator::I32Const { value } => value as u32, _ => unreachable!() };
                    match e.items {
                        ElementItems::Functions(fs) => for (i, _) in fs.into_iter().enumerate() { func_slots.push(base + i as u32); },
                        ElementItems::Expressions(_, exprs) => {
                            let mut count = 0u32;
                            for ex in exprs {
                                let ops: Vec<_> = ex.unwrap().get_operators_reader().into_iter().map(Result::unwrap).collect();
                                assert!(matches!(ops.as_slice(), [Operator::RefNull { .. }, Operator::End]), "{ops:?}");
                                count += 1;
                            }
                            null_runs.push((base, count));
                        }
                    }
                }
            }
        }
        (func_slots, null_runs)
    };

    let imp_wasm = build(true);
    let imp_plan = build_split_plan(&parse_wasm_module(&imp_wasm).unwrap()).unwrap();
    assert!(imp_plan.main.import_table.is_some());
    assert_eq!(imp_plan.main.null_elements, vec![0, 3, 5, 6]);
    assert!(imp_plan.chunks[0].null_elements.is_empty());
    assert_eq!(imp_plan.dispatch_slots[&1], 8);
    let imp_out = split_wasm_bytes(&imp_wasm, false).expect("split imported table");
    assert_eq!(read_elems(&imp_out.files["main.wasm"]), (vec![2, 4], vec![(0, 1), (3, 1), (5, 2)]));
    assert_eq!(read_elems(&imp_out.files[&imp_out.manifest.chunks[0].file]), (vec![8], vec![]));

    let loc_wasm = build(false);
    let loc_plan = build_split_plan(&parse_wasm_module(&loc_wasm).unwrap()).unwrap();
    assert!(loc_plan.main.import_table.is_none() && loc_plan.main.null_elements.is_empty());
    let loc_out = split_wasm_bytes(&loc_wasm, false).expect("split local table");
    assert_eq!(read_elems(&loc_out.files["main.wasm"]), (vec![2, 4], vec![]));
}
#[test]
fn element_section_encodes_high_bit_slot_as_signed_i32_and_init_table_emits_nulls() {
    let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
    write_section(1, &[0x01, 0x60, 0x00, 0x00], &mut wasm);
    write_section(3, &[0x01, 0x00], &mut wasm);
    write_section(4, &[0x01, 0x70, 0x00, 0x01], &mut wasm);
    let mut sec = Vec::new();
    let elem_start = wasm.len();
    write_element_section(&[(0x8000_0000, 0)], &DenseBitSet::new(), &[0x8000_0000], &mut sec, &mut wasm);
    let elem_bytes = wasm[elem_start..].to_vec();
    write_section(10, &[0x01, 0x02, 0x00, 0x0B], &mut wasm);
    Validator::new().validate_all(&wasm).expect("valid high-bit element offset wasm");
    assert!(elem_bytes.windows(7).any(|w| w == [0x00, 0x41, 0x80, 0x80, 0x80, 0x80, 0x78]), "{elem_bytes:02x?}");
    assert!(elem_bytes.windows(7).any(|w| w == [0x04, 0x41, 0x80, 0x80, 0x80, 0x80, 0x78]), "{elem_bytes:02x?}");

    // Locally defined Table(0) with explicit `ref.func 0` initializer must keep `ref.null` overwrites.
    let mut init_wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
    write_section(1, &[0x01, 0x60, 0x00, 0x00], &mut init_wasm); // ord 0
    write_section(3, &[0x02, 0x00, 0x00], &mut init_wasm); // ord 1: 0 aaa_main, 1 split_alpha
    write_section(4, &[0x01, 0x40, 0x00, 0x70, 0x00, 0x02, 0xD2, 0x00, 0x0B], &mut init_wasm); // ord 2
    let mut exp = vec![0x01];
    write_str("aaa_main", &mut exp);
    exp.extend_from_slice(&[0x00, 0x00]);
    write_section(7, &exp, &mut init_wasm); // ord 3
    // ord 4: active 0x04 @0: [ref.null func, ref.func 0]
    write_section(9, &[0x01, 0x04, 0x41, 0x00, 0x0B, 0x02, 0xD0, 0x70, 0x0B, 0xD2, 0x00, 0x0B], &mut init_wasm);
    write_section(10, &[0x02, 0x02, 0x00, 0x0B, 0x02, 0x00, 0x0B], &mut init_wasm); // ord 5
    let mut symtab = vec![2];
    push_sym_fn(&mut symtab, 0, 0, "aaa_main");
    push_sym_fn(&mut symtab, 0, 1, "split_alpha");
    push_link_sec(&mut init_wasm, &symtab);
    write_custom_section("reloc.CODE", &encode_reloc_sec(5, &[]), &mut init_wasm);
    write_custom_section(SPLIT_POINTS_SECTION, b"split_alpha\talpha\n", &mut init_wasm);
    Validator::new().validate_all(&init_wasm).expect("valid init-table fixture");

    let plan = build_split_plan(&parse_wasm_module(&init_wasm).unwrap()).unwrap();
    assert!(plan.main.import_table.is_none() && plan.main.define_table.as_ref().is_some_and(|t| t.init_expr.is_some()));
    assert_eq!(plan.main.null_elements, vec![0]);
    assert!(plan.chunks[0].null_elements.is_empty());
    let out = split_wasm_bytes(&init_wasm, false).expect("split init-table");
    let main = &out.files["main.wasm"];
    Validator::new().validate_all(main).expect("valid emitted init-table main");
    let (mut has_init, mut null_runs) = (false, Vec::new());
    for p in Parser::new(0).parse_all(main) {
        match p.expect("parse") {
            Payload::TableSection(r) => for t in r {
                has_init |= matches!(t.unwrap().init, wasmparser::TableInit::Expr(_));
            },
            Payload::ElementSection(r) => for e in r {
                let e = e.expect("elem");
                if let (ElementKind::Active { offset_expr, .. }, ElementItems::Expressions(_, ex)) = (e.kind, e.items) {
                    let base = match offset_expr.get_operators_reader().read().unwrap() { Operator::I32Const { value } => value as u32, _ => unreachable!() };
                    null_runs.push((base, ex.count()));
                }
            },
            _ => {}
        }
    }
    assert!(has_init && null_runs == vec![(0, 1)], "has_init={has_init} null_runs={null_runs:?}");
}