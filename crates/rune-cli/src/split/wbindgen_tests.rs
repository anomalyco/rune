//! Regression tests for `wasm-bindgen` descriptor classification, forwarding wrapper thunks,
//! `name` section global preservation, and extended-const active segment offsets.

use std::collections::{BTreeMap, BTreeSet};

use wasmparser::{
    ElementKind, ExternalKind, KnownCustom, Name, Operator, Parser, Payload, Validator,
    WasmFeatures,
};

use crate::split::abi::{MAIN_IMPORT_MODULE, SHARED_IMPORT_MODULE, SPLIT_POINTS_SECTION};
use crate::split::graph::{Owner, build_split_plan};
use crate::split::names::{TRAMPOLINE_NAME_PREFIX, WRAPPER_NAME_PREFIX};
use crate::split::plan::{PlannedElemTarget, compact_export_name, unique_export_name};
use crate::split::patch::{
    encode_sleb128_i32_padded5, encode_uleb128_u32_padded5, write_custom_section, write_section,
    write_sleb128_i64, write_str, write_uleb128_u32,
};
use crate::split::reloc::{ParsedDataKind, ParsedElementKind, parse_wasm_module};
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
            write_sleb128_i64(i64::from(a), &mut out);
        }
    }
    out
}

fn push_func_sym(symtab: &mut Vec<u8>, flags: u32, index: u32, name: Option<&str>) {
    symtab.push(0);
    write_uleb128_u32(flags, symtab);
    write_uleb128_u32(index, symtab);
    if let Some(n) = name {
        write_str(n, symtab);
    }
}

fn push_data_sym(symtab: &mut Vec<u8>, name: &str, seg: u32, off: u32, size: u32) {
    symtab.push(1);
    write_uleb128_u32(0, symtab);
    write_str(name, symtab);
    write_uleb128_u32(seg, symtab);
    write_uleb128_u32(off, symtab);
    write_uleb128_u32(size, symtab);
}

fn encode_name_map_sub(id: u8, entries: &[(u32, &str)]) -> Vec<u8> {
    let mut sub = Vec::new();
    write_uleb128_u32(entries.len() as u32, &mut sub);
    for &(idx, name) in entries {
        write_uleb128_u32(idx, &mut sub);
        write_str(name, &mut sub);
    }
    let mut out = vec![id];
    write_uleb128_u32(sub.len() as u32, &mut out);
    out.extend_from_slice(&sub);
    out
}

#[derive(Default)]
struct InspectedWasm {
    num_imported_funcs: u32,
    imports: Vec<(String, String)>,
    exports: BTreeMap<String, (ExternalKind, u32)>,
    active_elem_slots: BTreeSet<u32>,
    active_elem_entries: BTreeMap<u32, u32>,
    declared_elems: Vec<Vec<u32>>,
    body_ops: Vec<Vec<String>>,
    has_name_section: bool,
    func_names: BTreeMap<u32, String>,
    global_names: BTreeMap<u32, String>,
}

fn inspect_wasm(bytes: &[u8]) -> InspectedWasm {
    Validator::new_with_features(WasmFeatures::all()).validate_all(bytes).expect("valid wasm");
    let mut info = InspectedWasm::default();
    for payload in Parser::new(0).parse_all(bytes) {
        match payload.expect("parse wasm") {
            Payload::ImportSection(r) => {
                for imp in r {
                    let imp = imp.expect("imp");
                    if matches!(imp.ty, wasmparser::TypeRef::Func(_)) {
                        info.num_imported_funcs += 1;
                    }
                    info.imports.push((imp.module.to_string(), imp.name.to_string()));
                }
            }
            Payload::ExportSection(r) => {
                for exp in r {
                    let exp = exp.expect("exp");
                    info.exports.insert(exp.name.to_string(), (exp.kind, exp.index));
                }
            }
            Payload::ElementSection(r) => {
                for elem in r {
                    let elem = elem.expect("elem");
                    match (elem.kind, elem.items) {
                        (ElementKind::Active { offset_expr, .. }, wasmparser::ElementItems::Functions(fs)) => {
                            let base = offset_expr.get_operators_reader().into_iter().find_map(|op| {
                                match op.expect("op") {
                                    Operator::I32Const { value } => Some(value as u32),
                                    _ => None,
                                }
                            });
                            if let Some(b) = base {
                                for (i, f) in fs.into_iter().enumerate() {
                                    let fn_idx = f.expect("elem fn");
                                    info.active_elem_slots.insert(b + i as u32);
                                    info.active_elem_entries.insert(b + i as u32, fn_idx);
                                }
                            }
                        }
                        (ElementKind::Declared, wasmparser::ElementItems::Functions(fs)) => {
                            info.declared_elems
                                .push(fs.into_iter().map(|f| f.expect("decl fn")).collect());
                        }
                        _ => {}
                    }
                }
            }
            Payload::CodeSectionEntry(body) => {
                let ops = body
                    .get_operators_reader()
                    .expect("ops")
                    .into_iter()
                    .map(|op| match op.expect("op") {
                        Operator::LocalGet { local_index } => format!("local.get {local_index}"),
                        Operator::Call { function_index } => format!("call {function_index}"),
                        Operator::End => "end".into(),
                        other => format!("{other:?}"),
                    })
                    .collect();
                info.body_ops.push(ops);
            }
            Payload::CustomSection(c) => {
                if let KnownCustom::Name(reader) = c.as_known() {
                    info.has_name_section = true;
                    let mut prev_sub = 0u8;
                    for sub in reader {
                        match sub.expect("name sub") {
                            Name::Function(map) => {
                                assert!(1 > prev_sub, "name subsections must be ascending");
                                prev_sub = 1;
                                read_ascending_name_map(map, &mut info.func_names);
                            }
                            Name::Global(map) => {
                                assert!(7 > prev_sub, "name subsections must be ascending");
                                prev_sub = 7;
                                read_ascending_name_map(map, &mut info.global_names);
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }
    info
}

fn read_ascending_name_map(map: wasmparser::NameMap<'_>, out: &mut BTreeMap<u32, String>) {
    let mut prev: Option<u32> = None;
    for naming in map {
        let naming = naming.expect("naming");
        if let Some(p) = prev {
            assert!(naming.index > p, "name map indices must be strictly ascending");
        }
        prev = Some(naming.index);
        out.insert(naming.index, naming.name.to_string());
    }
}

fn build_wbindgen_fixture(with_global_name_section: bool) -> Vec<u8> {
    let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
    let mut sec_ord = 0u32;

    // Types: 0: (i32)->(), 1: (i32, i32)->i32, 2: ()->()
    write_section(
        1,
        &[
            0x03, // count
            0x60, 0x01, 0x7F, 0x00, // 0
            0x60, 0x02, 0x7F, 0x7F, 0x01, 0x7F, // 1
            0x60, 0x00, 0x00, // 2
        ],
        &mut wasm,
    );
    sec_ord += 1;

    // Imports:
    // 0: __wbindgen_placeholder__::__wbindgen_describe (ty 0)
    // 1: __wbindgen_placeholder__::__wbindgen_describe_generic_import (ty 1)
    // 2: wbg::__wbg_host_fn (ty 0)
    let mut sec_imp = Vec::new();
    write_uleb128_u32(3, &mut sec_imp);
    for (m, n, ty) in [
        ("__wbindgen_placeholder__", "__wbindgen_describe", 0u8),
        ("__wbindgen_placeholder__", "__wbindgen_describe_generic_import", 1u8),
        ("A_wbg", "__wbg_host_fn", 0u8),
    ] {
        write_str(m, &mut sec_imp);
        write_str(n, &mut sec_imp);
        sec_imp.extend_from_slice(&[0x00, ty]);
    }
    write_section(2, &sec_imp, &mut wasm);
    sec_ord += 1;

    // Defined funcs (indices 3..=10):
    // 3: main_entry ()->()
    // 4: split_alpha ()->()           (split entry for "alpha")
    // 5: breaks_if_inlined (i32,i32)->i32  (chunk-only generic import shim, table slot 1)
    // 6: desc_helper ()->()           (calls __wbindgen_describe)
    // 7: orphan_desc ()->()           (table slot 2 only, calls __wbindgen_describe)
    // 8: __wbindgen_free (i32)->()    (exported, called by split_alpha)
    // 9: table_cb ()->()              (table slot 3, normal orphan runtime callback)
    // 10: __wbindgen_describe_bar ()->() (exported describe root calling desc_helper)
    let def_types = [2u8, 2, 1, 2, 2, 0, 2, 2];
    let mut sec_fn = vec![def_types.len() as u8];
    sec_fn.extend_from_slice(&def_types);
    write_section(3, &sec_fn, &mut wasm);
    sec_ord += 1;

    // Table 0 (funcref, initial 4), Memory 0 (initial 1), Global 0 (mut i32 = 65536)
    write_section(4, &[0x01, 0x70, 0x00, 0x04], &mut wasm);
    sec_ord += 1;
    write_section(5, &[0x01, 0x00, 0x01], &mut wasm);
    sec_ord += 1;
    let mut sec_glob = vec![0x01, 0x7F, 0x01, 0x41];
    write_sleb128_i64(65536, &mut sec_glob);
    sec_glob.push(0x0B);
    write_section(6, &sec_glob, &mut wasm);
    sec_ord += 1;

    // Exports (intentionally do NOT export global 0 so `name` subsection 7 is its sole name)
    let mut sec_exp = Vec::new();
    write_uleb128_u32(5, &mut sec_exp);
    for (name, kind, idx) in [
        ("main_entry", 0x00u8, 3u8),
        ("__wbindgen_free", 0x00, 8),
        ("__wbindgen_describe_bar", 0x00, 10),
        ("memory", 0x02, 0),
        ("__indirect_function_table", 0x01, 0),
    ] {
        write_str(name, &mut sec_exp);
        sec_exp.extend_from_slice(&[kind, idx]);
    }
    write_section(7, &sec_exp, &mut wasm);
    sec_ord += 1;

    // Active element segment: table 0, slot 1 -> [5, 7, 9]
    write_section(9, &[0x01, 0x00, 0x41, 0x01, 0x0B, 0x03, 0x05, 0x07, 0x09], &mut wasm);
    sec_ord += 1;

    let code_ord = sec_ord;
    let mut sec_code = vec![def_types.len() as u8];
    let mut relocs = Vec::new();
    // 3: main_entry -> call split_alpha(4)
    {
        let mut b = vec![0x00, 0x10];
        let o = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(4));
        b.push(0x0B);
        push_body(&mut sec_code, &mut relocs, &b, &[(0, o, 4, None)]);
    }
    // 4: split_alpha -> call breaks_if_inlined(5), drop, call __wbg_host_fn(2), call __wbindgen_free(8)
    {
        let mut b = vec![0x00, 0x41, 0x01, 0x41, 0x02, 0x10];
        let o_gen = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(5));
        b.extend_from_slice(&[0x1A, 0x41, 0x07, 0x10]);
        let o_host = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(2));
        b.extend_from_slice(&[0x41, 0x08, 0x10]);
        let o_free = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(8));
        b.push(0x0B);
        push_body(
            &mut sec_code,
            &mut relocs,
            &b,
            &[(0, o_gen, 5, None), (0, o_host, 2, None), (0, o_free, 8, None)],
        );
    }
    // 5: breaks_if_inlined -> call desc_helper(6), call __wbindgen_describe_generic_import(slot 1, local 0)
    {
        let mut b = vec![0x00, 0x10];
        let o_desc = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(6));
        b.push(0x41);
        let o_slot = b.len();
        b.extend_from_slice(&encode_sleb128_i32_padded5(1));
        b.extend_from_slice(&[0x20, 0x00, 0x10]);
        let o_mark = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(1));
        b.push(0x0B);
        push_body(
            &mut sec_code,
            &mut relocs,
            &b,
            &[(0, o_desc, 6, None), (1, o_slot, 5, None), (0, o_mark, 1, None)],
        );
    }
    // 6: desc_helper -> call __wbindgen_describe(0)
    {
        let mut b = vec![0x00, 0x41, 0x2A, 0x10];
        let o = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(0));
        b.push(0x0B);
        push_body(&mut sec_code, &mut relocs, &b, &[(0, o, 0, None)]);
    }
    // 7: orphan_desc -> call __wbindgen_describe(0)
    {
        let mut b = vec![0x00, 0x41, 0x09, 0x10];
        let o = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(0));
        b.push(0x0B);
        push_body(&mut sec_code, &mut relocs, &b, &[(0, o, 0, None)]);
    }
    // 8: __wbindgen_free, 9: table_cb
    push_body(&mut sec_code, &mut relocs, &[0x00, 0x0B], &[]);
    push_body(&mut sec_code, &mut relocs, &[0x00, 0x0B], &[]);
    // 10: __wbindgen_describe_bar -> call desc_helper(6)
    {
        let mut b = vec![0x00, 0x10];
        let o = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(6));
        b.push(0x0B);
        push_body(&mut sec_code, &mut relocs, &b, &[(0, o, 6, None)]);
    }
    write_section(10, &sec_code, &mut wasm);

    // Linking symtab (0..=10 matching func indices; global 0 omitted intentionally)
    let mut symtab = Vec::new();
    write_uleb128_u32(11, &mut symtab);
    for (idx, name) in [
        (0u32, Some("__wbindgen_describe")),
        (1, Some("__wbindgen_describe_generic_import")),
        (2, Some("__wbg_host_fn")),
    ] {
        push_func_sym(&mut symtab, 0x10 | 0x40, idx, name);
    }
    for (idx, name) in [
        (3u32, "main_entry"),
        (4, "split_alpha"),
        (5, "z_breaks_if_inlined"),
        (6, "desc_helper"),
        (7, "orphan_desc"),
        (8, "__wbindgen_free"),
        (9, "table_cb"),
        (10, "__wbindgen_describe_bar"),
    ] {
        push_func_sym(&mut symtab, 0, idx, Some(name));
    }
    let mut linking = Vec::new();
    write_uleb128_u32(2, &mut linking);
    linking.push(8);
    write_uleb128_u32(symtab.len() as u32, &mut linking);
    linking.extend_from_slice(&symtab);
    write_custom_section("linking", &linking, &mut wasm);
    write_custom_section("reloc.CODE", &encode_reloc_section(code_ord, &relocs), &mut wasm);
    write_custom_section(SPLIT_POINTS_SECTION, b"split_alpha\talpha\n", &mut wasm);

    if with_global_name_section {
        let payload = encode_name_map_sub(0x07, &[(0, "__stack_pointer")]);
        write_custom_section("name", &payload, &mut wasm);
    }

    Validator::new_with_features(WasmFeatures::all()).validate_all(&wasm).expect("valid wbindgen fixture");
    wasm
}

#[test]
fn chunk_generic_import_shims_and_orphan_table_descriptors() {
    let wasm = build_wbindgen_fixture(false);
    let parsed = parse_wasm_module(&wasm).expect("parse fixture");
    let plan = build_split_plan(&parsed).expect("build plan");

    for expected in [3u32, 5, 6, 8, 9, 10] {
        assert!(plan.main.defined_funcs.contains(&expected), "main must own func {expected}");
    }
    assert!(!plan.main.defined_funcs.contains(&7), "orphan_desc must be dropped from main");
    assert_eq!(plan.main.active_elements, vec![(3, PlannedElemTarget::Func(9))], "only table_cb stays in slot 3");
    assert!(plan.dispatch_slots[&4] >= 4, "dispatch slot must not collide with slot 3");

    let alpha_plan =
        plan.chunks.iter().find(|c| c.owner == Owner::Chunk("alpha".into())).expect("alpha");
    assert_eq!(alpha_plan.defined_funcs, vec![4]);
    assert!(alpha_plan.active_elements.iter().all(|&(slot, _)| slot != 1 && slot != 2));

    let out = split_wasm_bytes(&wasm, true).expect("split");
    let main = inspect_wasm(&out.files["main.wasm"]);
    assert_eq!(main.active_elem_slots, BTreeSet::from([3u32]));

    // Separate compact bridge export alongside original `__wbindgen_free`.
    let free_orig = main.exports.get("__wbindgen_free").expect("orig __wbindgen_free");
    let free_bridge = compact_export_name("_m", "__wbindgen_free");
    let free_dedicated = main.exports.get(&free_bridge).expect("dedicated __wbindgen_free");
    assert_eq!(free_orig, free_dedicated);

    let host_bridge = compact_export_name("_h", "A_wbg\0__wbg_host_fn");
    let (host_kind, host_wrap_idx) = *main.exports.get(&host_bridge).expect("host bridge export");
    assert_eq!(host_kind, ExternalKind::Func);
    assert!(host_wrap_idx >= main.num_imported_funcs, "{host_bridge} must be a defined wrapper");
    let wbg_host_out = main
        .imports
        .iter()
        .position(|(m, n)| m == "A_wbg" && n == "__wbg_host_fn")
        .expect("host import") as u32;
    assert_ne!(wbg_host_out, 2, "host import index must genuinely remap from input 2");
    assert_eq!(
        main.body_ops[(host_wrap_idx - main.num_imported_funcs) as usize],
        vec!["local.get 0".to_string(), format!("call {wbg_host_out}"), "end".to_string()],
    );

    let gen_bridge = compact_export_name("_w", "z_breaks_if_inlined");
    let (gen_kind, gen_wrap_idx) = *main.exports.get(&gen_bridge).expect("gen bridge export");
    assert_eq!(gen_kind, ExternalKind::Func);
    assert!(gen_wrap_idx >= main.num_imported_funcs, "{gen_bridge} must be a defined wrapper");
    let gen_target_out = main
        .func_names
        .iter()
        .find_map(|(&idx, name)| (name == "z_breaks_if_inlined").then_some(idx))
        .expect("z_breaks_if_inlined in main");
    assert_ne!(gen_target_out, 5, "generic shim index must genuinely remap from input 5");
    assert_ne!(gen_wrap_idx, gen_target_out);
    assert_eq!(
        main.body_ops[(gen_wrap_idx - main.num_imported_funcs) as usize],
        vec![
            "local.get 0".to_string(),
            "local.get 1".to_string(),
            format!("call {gen_target_out}"),
            "end".to_string(),
        ],
    );
    assert_no_wrapper_calls_markers(&main, &[host_wrap_idx, gen_wrap_idx]);

    // Chunk imports only dedicated main exports and wrappers; zero descriptor artifacts.
    let alpha = inspect_wasm(&out.files[&out.manifest.chunks[0].file]);
    assert!(alpha.imports.contains(&(MAIN_IMPORT_MODULE.into(), host_bridge)));
    assert!(alpha.imports.contains(&(MAIN_IMPORT_MODULE.into(), gen_bridge)));
    assert!(alpha.imports.contains(&(MAIN_IMPORT_MODULE.into(), free_bridge)));
    assert!(!alpha.imports.iter().any(|(_, n)| n == "__wbindgen_free"));
    assert!(!alpha.imports.iter().any(|(m, _)| m == "__wbindgen_placeholder__"));
    assert!(!alpha.imports.iter().any(|(_, n)| n.contains("describe")));
    assert!(alpha.func_names.values().all(|n| !n.contains("describe")));
}

#[test]
fn pre_opt_name_section_preserves_global_stack_pointer_and_wrapper_names() {
    let wasm = build_wbindgen_fixture(true);

    let stripped = split_wasm_bytes(&wasm, false).expect("split stripped");
    for (file, bytes) in &stripped.files {
        assert!(!inspect_wasm(bytes).has_name_section, "{file} must omit name section");
    }

    let pre = split_wasm_bytes(&wasm, true).expect("split pre-opt");
    let main = inspect_wasm(&pre.files["main.wasm"]);
    assert!(main.has_name_section);
    assert_eq!(main.global_names.get(&0).map(String::as_str), Some("__stack_pointer"));
    assert!(main.func_names.values().any(|n| n == &format!("{WRAPPER_NAME_PREFIX}{}", compact_export_name("_h", "A_wbg\0__wbg_host_fn"))));
    assert!(main.func_names.values().any(|n| n == &format!("{WRAPPER_NAME_PREFIX}{}", compact_export_name("_w", "z_breaks_if_inlined"))));
    assert!(
        main.func_names.values().any(|n| n == &format!("{TRAMPOLINE_NAME_PREFIX}split_alpha"))
    );

    let alpha = inspect_wasm(&pre.files[&pre.manifest.chunks[0].file]);
    assert!(alpha.has_name_section);
    assert!(alpha.global_names.is_empty(), "chunks must not emit global name subsection");
}

#[test]
fn extended_const_global_offset_active_segments() {
    let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
    let mut sec_ord = 0u32;

    // Type 0: () -> i32
    write_section(1, &[0x01, 0x60, 0x00, 0x01, 0x7F], &mut wasm);
    sec_ord += 1;
    // Defined funcs: 0: main_entry, 1: split_alpha, 2: table_cb
    write_section(3, &[0x03, 0x00, 0x00, 0x00], &mut wasm);
    sec_ord += 1;
    // Table 0 (initial 6), Memory 0 (initial 1)
    write_section(4, &[0x01, 0x70, 0x00, 0x06], &mut wasm);
    sec_ord += 1;
    write_section(5, &[0x01, 0x00, 0x01], &mut wasm);
    sec_ord += 1;
    // Globals:
    // 0: imm i32 = 10
    // 1: imm i32 = global.get 0 * 2 (= 20)
    // 2..=6: chained imm i32 = global.get (i-1) + 1 (global 6 requires depth 6 > 4)
    let mut sec_glob = vec![0x07];
    sec_glob.extend_from_slice(&[0x7F, 0x00, 0x41, 0x0A, 0x0B]); // g0 = 10
    sec_glob.extend_from_slice(&[0x7F, 0x00, 0x23, 0x00, 0x41, 0x02, 0x6C, 0x0B]); // g1 = g0 * 2 = 20
    for g in 2u8..=6 {
        sec_glob.extend_from_slice(&[0x7F, 0x00, 0x23, g - 1, 0x41, 0x01, 0x6A, 0x0B]);
    }
    write_section(6, &sec_glob, &mut wasm);
    sec_ord += 1;

    // Export main_entry
    let mut sec_exp = vec![0x01];
    write_str("main_entry", &mut sec_exp);
    sec_exp.extend_from_slice(&[0x00, 0x00]);
    write_section(7, &sec_exp, &mut wasm);
    sec_ord += 1;

    // Active element: offset = global.get 0 - 5 (= 5) -> [table_cb (2)]
    write_section(
        9,
        &[0x01, 0x00, 0x23, 0x00, 0x41, 0x05, 0x6B, 0x0B, 0x01, 0x02],
        &mut wasm,
    );
    sec_ord += 1;

    let code_ord = sec_ord;
    let mut sec_code = vec![0x03];
    let mut relocs = Vec::new();
    // 0: main_entry -> load main_data (sym 3, off 32) + call split_alpha (1)
    {
        let mut b = vec![0x00, 0x41];
        let od = b.len();
        b.extend_from_slice(&encode_sleb128_i32_padded5(32));
        b.extend_from_slice(&[0x28, 0x02, 0x00, 0x10]);
        let oc = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(1));
        b.extend_from_slice(&[0x6A, 0x0B]);
        push_body(&mut sec_code, &mut relocs, &b, &[(4, od, 3, Some(0)), (0, oc, 1, None)]);
    }
    // 1: split_alpha -> load alpha_data (sym 4, off 64)
    {
        let mut b = vec![0x00, 0x41];
        let od = b.len();
        b.extend_from_slice(&encode_sleb128_i32_padded5(64));
        b.extend_from_slice(&[0x28, 0x02, 0x00, 0x0B]);
        push_body(&mut sec_code, &mut relocs, &b, &[(4, od, 4, Some(0))]);
    }
    // 2: table_cb -> 7
    push_body(&mut sec_code, &mut relocs, &[0x00, 0x41, 0x07, 0x0B], &[]);
    write_section(10, &sec_code, &mut wasm);

    // Data segments:
    // 0 (main): global.get 1 + 12 (= 32)
    // 1 (alpha): global.get 1 + 44 (= 64)
    // 2 (deep): global.get 6 + 0 (depth > 4 -> offset_const None)
    let mut sec_data = vec![0x03];
    sec_data.extend_from_slice(&[0x00, 0x23, 0x01, 0x41, 0x0C, 0x6A, 0x0B, 0x04, 1, 2, 3, 4]);
    sec_data.extend_from_slice(&[0x00, 0x23, 0x01, 0x41, 0x2C, 0x6A, 0x0B, 0x04, 5, 6, 7, 8]);
    sec_data.extend_from_slice(&[0x00, 0x23, 0x06, 0x41, 0x00, 0x6A, 0x0B, 0x04, 9, 0, 0, 0]);
    write_section(11, &sec_data, &mut wasm);

    let mut symtab = Vec::new();
    write_uleb128_u32(6, &mut symtab);
    push_func_sym(&mut symtab, 0, 0, Some("main_entry"));
    push_func_sym(&mut symtab, 0, 1, Some("split_alpha"));
    push_func_sym(&mut symtab, 0, 2, Some("table_cb"));
    push_data_sym(&mut symtab, "main_data", 0, 0, 4);
    push_data_sym(&mut symtab, "alpha_data", 1, 0, 4);
    push_data_sym(&mut symtab, "deep_data", 2, 0, 4);
    let mut linking = Vec::new();
    write_uleb128_u32(2, &mut linking);
    linking.push(8);
    write_uleb128_u32(symtab.len() as u32, &mut linking);
    linking.extend_from_slice(&symtab);
    write_custom_section("linking", &linking, &mut wasm);
    write_custom_section("reloc.CODE", &encode_reloc_section(code_ord, &relocs), &mut wasm);
    write_custom_section(SPLIT_POINTS_SECTION, b"split_alpha\talpha\n", &mut wasm);

    Validator::new_with_features(WasmFeatures::all()).validate_all(&wasm).expect("valid ext-const wasm");

    let parsed = parse_wasm_module(&wasm).expect("parse ext-const");
    assert!(matches!(
        parsed.elements[0].kind,
        ParsedElementKind::Active { table_index: 0, offset_const: Some(5) }
    ));
    assert!(matches!(parsed.data_segments[0].kind, ParsedDataKind::Active { offset_const: Some(32), .. }));
    assert!(matches!(parsed.data_segments[1].kind, ParsedDataKind::Active { offset_const: Some(64), .. }));
    assert!(matches!(parsed.data_segments[2].kind, ParsedDataKind::Active { offset_const: None, .. }));

    let plan = build_split_plan(&parsed).expect("plan ext-const");
    assert_eq!(plan.main.active_elements, vec![(5, PlannedElemTarget::Func(2))]);
    assert!(plan.dispatch_slots[&1] >= 6);

    let out = split_wasm_bytes(&wasm, false).expect("split ext-const");
    assert_eq!(inspect_wasm(&out.files["main.wasm"]).active_elem_slots, BTreeSet::from([5u32]));
    inspect_wasm(&out.files[&out.manifest.chunks[0].file]);
}

fn assert_no_wrapper_calls_markers(main: &InspectedWasm, wrapper_indices: &[u32]) {
    let marker_calls: BTreeSet<String> = main
        .imports
        .iter()
        .enumerate()
        .filter(|(_, (m, n))| {
            m == "__wbindgen_placeholder__"
                && (n == "__wbindgen_describe" || n == "__wbindgen_describe_generic_import")
        })
        .map(|(i, _)| format!("call {i}"))
        .collect();
    for &w_idx in wrapper_indices {
        let ops = &main.body_ops[(w_idx - main.num_imported_funcs) as usize];
        assert!(
            ops.iter().all(|op| !marker_calls.contains(op)),
            "wrapper func {w_idx} must never call a wasm-bindgen marker import: {ops:?}",
        );
    }
}

fn push_linking(wasm: &mut Vec<u8>, symtab: &[u8]) {
    let mut linking = Vec::new();
    write_uleb128_u32(2, &mut linking);
    linking.push(8);
    write_uleb128_u32(symtab.len() as u32, &mut linking);
    linking.extend_from_slice(symtab);
    write_custom_section("linking", &linking, wasm);
}

fn build_mixed_marker_fixture(ref_helper_in_chunk: bool) -> Vec<u8> {
    let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
    write_section(1, &[0x02, 0x60, 0x01, 0x7F, 0x00, 0x60, 0x00, 0x00], &mut wasm);
    let mut imp = vec![0x02];
    for n in ["__wbindgen_describe", "__wbindgen_describe_generic_import"] {
        write_str("__wbindgen_placeholder__", &mut imp);
        write_str(n, &mut imp);
        imp.extend_from_slice(&[0x00, 0x00]);
    }
    write_section(2, &imp, &mut wasm);
    // 2: main_entry, 3: shared_helper (calls desc, called by main), 4: aliased (calls alias_callee),
    // 5: alias_callee (calls desc), 6: split_alpha, 7: ref_helper (non-split, ref.func 0 & 1, slot 2),
    // 8: orphan_pure (slot 3, pruned)
    write_section(3, &[0x07, 1, 1, 1, 1, 1, 1, 1], &mut wasm);
    write_section(4, &[0x01, 0x70, 0x00, 0x04], &mut wasm);
    let mut exp = vec![0x03];
    for (n, i) in [("main_entry", 2u8), ("__wbindgen_describe_alias", 4), ("runtime_alias", 4)] {
        write_str(n, &mut exp);
        exp.extend_from_slice(&[0x00, i]);
    }
    write_section(7, &exp, &mut wasm);
    write_section(
        9,
        &[0x02, 0x00, 0x41, 0x01, 0x0B, 0x03, 4, 7, 8, 0x03, 0x00, 0x02, 0, 1],
        &mut wasm,
    );
    let mut code = vec![0x07];
    let mut relocs = Vec::new();
    let push_call = |code: &mut Vec<u8>, relocs: &mut Vec<_>, target: u32, with_arg: bool| {
        let mut b = vec![0x00];
        if with_arg { b.extend_from_slice(&[0x41, 0x01]); }
        b.push(0x10);
        let o = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(target));
        b.push(0x0B);
        push_body(code, relocs, &b, &[(0, o, target, None)]);
    };
    if ref_helper_in_chunk {
        push_call(&mut code, &mut relocs, 3, false); // main_entry -> shared_helper
    } else {
        // main_entry -> shared_helper(3), ref_helper(7)
        let mut b = vec![0x00, 0x10];
        let o3 = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(3));
        b.push(0x10);
        let o7 = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(7));
        b.push(0x0B);
        push_body(&mut code, &mut relocs, &b, &[(0, o3, 3, None), (0, o7, 7, None)]);
    }
    push_call(&mut code, &mut relocs, 0, true);  // shared_helper -> __wbindgen_describe
    push_call(&mut code, &mut relocs, 5, false); // aliased -> alias_callee
    push_call(&mut code, &mut relocs, 0, true);  // alias_callee -> __wbindgen_describe
    if ref_helper_in_chunk {
        push_call(&mut code, &mut relocs, 7, false); // split_alpha -> ref_helper
    } else {
        push_body(&mut code, &mut relocs, &[0x00, 0x0B], &[]); // split_alpha
    }
    {
        // ref_helper (non-split!): ref.func 0; drop; ref.func 1; drop (NOT calling either marker!)
        let mut b = vec![0x00, 0xD2];
        let o0 = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(0));
        b.extend_from_slice(&[0x1A, 0xD2]);
        let o1 = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(1));
        b.extend_from_slice(&[0x1A, 0x0B]);
        push_body(&mut code, &mut relocs, &b, &[(0, o0, 0, None), (0, o1, 1, None)]);
    }
    push_call(&mut code, &mut relocs, 0, true); // orphan_pure -> __wbindgen_describe
    write_section(10, &code, &mut wasm);
    let mut symtab = Vec::new();
    write_uleb128_u32(9, &mut symtab);
    push_func_sym(&mut symtab, 0x10 | 0x40, 0, Some("__wbindgen_describe"));
    push_func_sym(&mut symtab, 0x10 | 0x40, 1, Some("__wbindgen_describe_generic_import"));
    for (i, n) in [(2, "main_entry"), (3, "shared_helper"), (4, "aliased"), (5, "alias_callee"), (6, "split_alpha"), (7, "ref_helper"), (8, "orphan_pure")] {
        push_func_sym(&mut symtab, 0, i, Some(n));
    }
    push_linking(&mut wasm, &symtab);
    write_custom_section("reloc.CODE", &encode_reloc_section(6, &relocs), &mut wasm);
    write_custom_section(SPLIT_POINTS_SECTION, b"split_alpha\talpha\n", &mut wasm);
    Validator::new_with_features(WasmFeatures::all()).validate_all(&wasm).expect("valid mixed fixture");
    wasm
}

#[test]
fn mixed_runtime_descriptor_reachability_and_ref_func_marker() {
    // 1. Chunk-side `ref.func` of a `__wbindgen_placeholder__` marker import MUST fail loudly
    //    rather than synthesizing a forwarding `call` wrapper to a compile-time marker.
    let chunk_ref_wasm = build_mixed_marker_fixture(true);
    let err = split_wasm_bytes(&chunk_ref_wasm, false)
        .expect_err("cross-chunk marker import reference must be rejected");
    let msg = format!("{err}");
    assert!(
        msg.contains("__wbindgen_placeholder__")
            && msg.contains("cannot be referenced across split-module boundaries"),
        "unexpected error message: {msg}",
    );

    // 2. Main-side non-call `ref.func` of markers, runtime-called describe helper, and
    //    runtime-aliased describe export must NOT be pruned or misclassified, and no wrapper
    //    may call either marker import.
    let main_ref_wasm = build_mixed_marker_fixture(false);
    let plan = build_split_plan(&parse_wasm_module(&main_ref_wasm).unwrap()).unwrap();
    for kept in [2u32, 3, 4, 5, 7] {
        assert!(plan.main.defined_funcs.contains(&kept), "runtime func {kept} must stay on main");
    }
    assert!(!plan.main.defined_funcs.contains(&8), "orphan_pure must be pruned");
    assert_eq!(
        plan.main.active_elements,
        vec![(1, PlannedElemTarget::Func(4)), (2, PlannedElemTarget::Func(7))],
        "ref_helper must NOT be misclassified/pruned from Table(0)",
    );
    assert!(plan.main.export_wrappers.is_empty(), "no forwarding wrappers expected");
    assert_eq!(plan.chunks[0].defined_funcs, vec![6]);

    let out = split_wasm_bytes(&main_ref_wasm, false).unwrap();
    let main = inspect_wasm(&out.files["main.wasm"]);
    assert_eq!(main.declared_elems, vec![vec![0, 1]]);
    assert_no_wrapper_calls_markers(&main, &[]);
    inspect_wasm(&out.files[&out.manifest.chunks[0].file]);

    // 2. Module WITHOUT marker imports: `__wbindgen_describe_fake` stays in Table(0).
    let mut no_mark = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
    write_section(1, &[0x01, 0x60, 0x00, 0x00], &mut no_mark);
    write_section(3, &[0x02, 0, 0], &mut no_mark);
    write_section(4, &[0x01, 0x70, 0x00, 0x02], &mut no_mark);
    let mut exp2 = vec![0x01];
    write_str("__wbindgen_describe_fake", &mut exp2);
    exp2.extend_from_slice(&[0x00, 0]);
    write_section(7, &exp2, &mut no_mark);
    write_section(9, &[0x01, 0x00, 0x41, 0x01, 0x0B, 0x01, 0], &mut no_mark);
    write_section(10, &[0x02, 0x02, 0x00, 0x0B, 0x02, 0x00, 0x0B], &mut no_mark);
    let mut st2 = vec![0x02];
    push_func_sym(&mut st2, 0, 0, Some("__wbindgen_describe_fake"));
    push_func_sym(&mut st2, 0, 1, Some("split_alpha"));
    push_linking(&mut no_mark, &st2);
    write_custom_section("reloc.CODE", &encode_reloc_section(5, &[]), &mut no_mark);
    write_custom_section(SPLIT_POINTS_SECTION, b"split_alpha\talpha\n", &mut no_mark);
    let plan2 = build_split_plan(&parse_wasm_module(&no_mark).unwrap()).unwrap();
    assert_eq!(plan2.main.active_elements, vec![(1, PlannedElemTarget::Func(0))]);
}

#[test]
fn runtime_table_ref_preserves_generic_shim_slot_via_wrapper() {
    let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
    write_section(1, &[0x02, 0x60, 0x01, 0x7F, 0x01, 0x7F, 0x60, 0x00, 0x00], &mut wasm);
    let mut imp = vec![0x01];
    write_str("__wbindgen_placeholder__", &mut imp);
    write_str("__wbindgen_describe_generic_import", &mut imp);
    imp.extend_from_slice(&[0x00, 0x00]);
    write_section(2, &imp, &mut wasm);
    // 1: main_entry, 2: live_shim (slot 1, ref'd by data), 3: dead_shim (slot 2, self-ref only), 4: split_alpha
    write_section(3, &[0x04, 1, 0, 0, 1], &mut wasm);
    write_section(4, &[0x01, 0x70, 0x00, 0x03], &mut wasm);
    write_section(5, &[0x01, 0x00, 0x01], &mut wasm);
    let mut exp = vec![0x01];
    write_str("main_entry", &mut exp);
    exp.extend_from_slice(&[0x00, 1]);
    write_section(7, &exp, &mut wasm);
    write_section(9, &[0x01, 0x00, 0x41, 0x01, 0x0B, 0x02, 2, 3], &mut wasm);
    let mut code = vec![0x04];
    let mut relocs = Vec::new();
    push_body(&mut code, &mut relocs, &[0x00, 0x0B], &[]); // main_entry
    for (sym, slot) in [(2u32, 1i32), (3, 2)] {
        let mut b = vec![0x00, 0x41];
        let os = b.len();
        b.extend_from_slice(&encode_sleb128_i32_padded5(slot));
        b.push(0x10);
        let oc = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(0));
        b.push(0x0B);
        push_body(&mut code, &mut relocs, &b, &[(1, os, sym, None), (0, oc, 0, None)]);
    }
    push_body(&mut code, &mut relocs, &[0x00, 0x0B], &[]); // split_alpha
    write_section(10, &code, &mut wasm);
    let mut data = vec![0x01, 0x00, 0x41, 0x10, 0x0B, 0x04];
    let d_off = data.len() as u32;
    data.extend_from_slice(&1u32.to_le_bytes());
    write_section(11, &data, &mut wasm);
    let mut symtab = vec![0x06];
    push_func_sym(&mut symtab, 0x10 | 0x40, 0, Some("__wbindgen_describe_generic_import"));
    for (i, n) in [(1, "main_entry"), (2, "z_live_shim"), (3, "dead_shim"), (4, "split_alpha")] {
        push_func_sym(&mut symtab, 0, i, Some(n));
    }
    push_data_sym(&mut symtab, "ptr_table", 0, 0, 4);
    push_linking(&mut wasm, &symtab);
    write_custom_section("reloc.CODE", &encode_reloc_section(7, &relocs), &mut wasm);
    write_custom_section("reloc.DATA", &encode_reloc_section(8, &[(2, d_off, 2, None)]), &mut wasm);
    write_custom_section(SPLIT_POINTS_SECTION, b"split_alpha\talpha\n", &mut wasm);

    let out = split_wasm_bytes(&wasm, true).unwrap();
    let main = inspect_wasm(&out.files["main.wasm"]);
    assert!(!main.active_elem_entries.contains_key(&2), "self-ref-only dead_shim must be pruned");
    let slot1_fn = *main.active_elem_entries.get(&1).expect("live_shim slot 1 must be preserved");
    assert!(slot1_fn >= main.num_imported_funcs);
    let live_out = main.func_names.iter().find_map(|(&i, n)| (n == "z_live_shim").then_some(i)).unwrap();
    assert_ne!(slot1_fn, live_out, "slot 1 must hold the forwarding wrapper, not raw shim");
    assert_eq!(
        main.body_ops[(slot1_fn - main.num_imported_funcs) as usize],
        vec!["local.get 0".to_string(), format!("call {live_out}"), "end".to_string()],
    );
}

#[test]
fn chunk_ref_func_emits_declarative_element_segment() {
    let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
    write_section(1, &[0x01, 0x60, 0x00, 0x00], &mut wasm);
    let mut imp = vec![0x01];
    write_str("env", &mut imp);
    write_str("host_fn", &mut imp);
    imp.extend_from_slice(&[0x00, 0x00]);
    write_section(2, &imp, &mut wasm);
    // 1: main_entry, 2: main_helper, 3: split_alpha (ref.func 1/2/0)
    write_section(3, &[0x03, 0, 0, 0], &mut wasm);
    let mut exp = vec![0x01];
    write_str("main_entry", &mut exp);
    exp.extend_from_slice(&[0x00, 1]);
    write_section(7, &exp, &mut wasm);
    write_section(9, &[0x01, 0x03, 0x00, 0x02, 0, 2], &mut wasm);
    let mut code = vec![0x03];
    let mut relocs = Vec::new();
    {
        let mut b = vec![0x00, 0x10];
        let o = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(2));
        b.push(0x0B);
        push_body(&mut code, &mut relocs, &b, &[(0, o, 2, None)]);
    }
    push_body(&mut code, &mut relocs, &[0x00, 0x0B], &[]);
    {
        // split_alpha: ref.func 2 (main_helper), ref.func 0 (host_fn), ref.func 2 (dup)
        let mut b = vec![0x00];
        let mut lr = Vec::new();
        for tgt in [2u32, 0, 2] {
            b.push(0xD2);
            let o = b.len();
            b.extend_from_slice(&encode_uleb128_u32_padded5(tgt));
            b.push(0x1A);
            lr.push((0, o, tgt, None));
        }
        b.push(0x0B);
        push_body(&mut code, &mut relocs, &b, &lr);
    }
    write_section(10, &code, &mut wasm);
    let mut symtab = vec![0x04];
    push_func_sym(&mut symtab, 0x10 | 0x40, 0, Some("host_fn"));
    for (i, n) in [(1, "main_entry"), (2, "main_helper"), (3, "split_alpha")] {
        push_func_sym(&mut symtab, 0, i, Some(n));
    }
    push_linking(&mut wasm, &symtab);
    write_custom_section("reloc.CODE", &encode_reloc_section(5, &relocs), &mut wasm);
    write_custom_section(SPLIT_POINTS_SECTION, b"split_alpha\talpha\n", &mut wasm);

    let out = split_wasm_bytes(&wasm, false).unwrap();
    let alpha = inspect_wasm(&out.files[&out.manifest.chunks[0].file]);
    assert_eq!(alpha.declared_elems, vec![vec![0, 1]]);
}

#[test]
fn compact_bridge_exports_are_stable_omit_guards_and_handle_collisions() {
    let m_name = compact_export_name("_m", "main_helper");
    let s_name = compact_export_name("_s", "shared_util");
    let g_name = compact_export_name("_g", "internal_tls_slot");
    assert_eq!((m_name.as_str(), s_name.as_str(), g_name.as_str()), ("_mHsiBWzYr", "_s1cyzZlJG", "_gJoRe5eV0"));
    for (prefix, name) in [("_m", &m_name), ("_s", &s_name), ("_g", &g_name)] {
        assert!(name.len() == 10 && name.starts_with(prefix), "{name}");
        assert!(name.as_bytes()[2..].iter().all(u8::is_ascii_alphanumeric), "{name}");
    }
    let mut used = BTreeSet::new();
    assert_eq!(unique_export_name(&m_name, &mut used), m_name);
    assert_eq!(unique_export_name(&m_name, &mut used), format!("{m_name}_1"));
    assert_eq!(unique_export_name(&m_name, &mut used), format!("{m_name}_2"));

    let build = |pad: u32, collide_main: bool, reverse_relocs: bool| -> Vec<u8> {
        let n = 5 + pad;
        let (entry, helper, shared, alpha, beta) = (pad, pad + 1, pad + 2, pad + 3, pad + 4);
        let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
        write_section(1, &[0x01, 0x60, 0x00, 0x00], &mut wasm); // ord 0: () -> ()
        let mut funcs = vec![0u8; n as usize + 1];
        funcs[0] = n as u8;
        write_section(3, &funcs, &mut wasm); // ord 1
        write_section(4, &[0x01, 0x70, 0x00, 0x04], &mut wasm); // ord 2
        write_section(5, &[0x01, 0x00, 0x01], &mut wasm); // ord 3
        let globs = [0x03, 0x7F, 0x01, 0x41, 0x00, 0x0B, 0x7F, 0x01, 0x41, 0x07, 0x0B, 0x7F, 0x00, 0x41, 0x10, 0x0B];
        write_section(6, &globs, &mut wasm); // ord 4
        let mut exp = vec![3 + u8::from(collide_main)];
        for (name, kind, idx) in [("main_entry", 0x00u8, entry as u8), ("memory", 0x02, 0), ("__rune_split_guard_alpha_deadbeef", 0x03, 2)] {
            write_str(name, &mut exp);
            exp.extend_from_slice(&[kind, idx]);
        }
        if collide_main {
            write_str(&m_name, &mut exp);
            exp.extend_from_slice(&[0x00, entry as u8]);
        }
        write_section(7, &exp, &mut wasm); // ord 5
        let (mut code, mut relocs) = (vec![n as u8], Vec::new());
        let push_calls = |c: &mut Vec<u8>, r: &mut Vec<(u8, u32, u32, Option<i32>)>, pre: &[u8], tgts: &[u32]| {
            let (mut b, mut lr) = (vec![0x00], Vec::new());
            b.extend_from_slice(pre);
            for &t in tgts {
                b.push(0x10);
                lr.push((0, b.len(), t, None));
                b.extend_from_slice(&encode_uleb128_u32_padded5(t));
            }
            b.push(0x0B);
            push_body(c, r, &b, &lr);
        };
        for _ in 0..pad { push_body(&mut code, &mut relocs, &[0x00, 0x0B], &[]); }
        push_calls(&mut code, &mut relocs, &[], &[helper, alpha, beta]);
        push_body(&mut code, &mut relocs, &[0x00, 0x41, 0x01, 0x1A, 0x0B], &[]);
        push_body(&mut code, &mut relocs, &[0x00, 0x41, 0x02, 0x1A, 0x0B], &[]);
        push_calls(&mut code, &mut relocs, &[0x23, 0x01, 0x1A], &[helper, shared]);
        push_calls(&mut code, &mut relocs, &[], &[shared]);
        write_section(10, &code, &mut wasm); // ord 6
        let mut symtab = vec![n as u8];
        for i in 0..pad { push_func_sym(&mut symtab, 0, i, Some("pad_fn")); }
        for (i, name) in [(entry, "main_entry"), (helper, "main_helper"), (shared, "shared_util"), (alpha, "split_alpha"), (beta, "split_beta")] {
            push_func_sym(&mut symtab, 0, i, Some(name));
        }
        push_linking(&mut wasm, &symtab);
        if reverse_relocs { relocs.reverse(); }
        write_custom_section("reloc.CODE", &encode_reloc_section(6, &relocs), &mut wasm);
        write_custom_section(SPLIT_POINTS_SECTION, b"split_alpha\talpha\nsplit_beta\tbeta\n", &mut wasm);
        write_custom_section("name", &encode_name_map_sub(0x07, &[(0, "__stack_pointer"), (1, "internal_tls_slot")]), &mut wasm);
        wasm
    };

    for (pad, rev) in [(0, false), (1, true)] {
        let out = split_wasm_bytes(&build(pad, false, rev), true).unwrap();
        let main = inspect_wasm(&out.files["main.wasm"]);
        let shared = inspect_wasm(&out.files[&out.manifest.shared.as_ref().unwrap().file]);
        let alpha = inspect_wasm(&out.files[&out.manifest.chunks[0].file]);
        assert!(main.exports.contains_key(&m_name) && main.exports.contains_key(&g_name));
        assert!(main.exports.contains_key("__stack_pointer"));
        assert!(!main.exports.contains_key("internal_tls_slot"));
        assert!(!main.exports.contains_key("__rune_split_guard_alpha_deadbeef"));
        assert!(main.func_names.values().any(|n| n == "main_helper"));
        assert!(main.global_names.values().any(|n| n == "internal_tls_slot"));
        assert!(shared.exports.contains_key(&s_name));
        assert!(alpha.imports.contains(&(MAIN_IMPORT_MODULE.into(), m_name.clone())));
        assert!(alpha.imports.contains(&(MAIN_IMPORT_MODULE.into(), g_name.clone())));
        assert!(alpha.imports.contains(&(SHARED_IMPORT_MODULE.into(), s_name.clone())));
    }
    let collided = split_wasm_bytes(&build(0, true, false), false).unwrap();
    let alpha_c = inspect_wasm(&collided.files[&collided.manifest.chunks[0].file]);
    assert!(alpha_c.imports.contains(&(MAIN_IMPORT_MODULE.into(), format!("{m_name}_1"))));
}