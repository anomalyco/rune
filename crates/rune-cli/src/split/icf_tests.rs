//! Regression tests for whole-module relocation-aware safe ICF (`icf.rs`).

use std::collections::BTreeMap;

use wasmparser::{
    ElementItems, ElementKind, ExternalKind, KnownCustom, Name, Operator, Parser, Payload,
    TypeRef, Validator, WasmFeatures,
};

use crate::split::abi::SPLIT_POINTS_SECTION;
use crate::split::icf::{NormBuckets, fold_identical_funcs, fold_non_leaves};
use crate::split::patch::{
    encode_sleb128_i32_padded5, encode_uleb128_u32_padded5, write_custom_section, write_section,
    write_sleb128_i64, write_str, write_uleb128_u32,
};
use crate::split::reloc::parse_wasm_module;
use crate::split::split_wasm_bytes;

enum SymDef {
    Func { flags: u32, index: u32, name: String },
    Data { name: String, seg: u32, off: u32, size: u32 },
}

#[derive(Default)]
struct ModBuilder {
    types: Vec<Vec<u8>>,
    imports: Vec<(String, String, u8)>,
    defs: Vec<(u8, Vec<u8>, Vec<(u8, usize, u32, Option<i32>)>)>,
    exports: Vec<(String, u8, u32)>,
    table_min: u32,
    table_init: Option<Vec<u8>>,
    elems: Vec<(u32, Vec<u32>)>,
    passive_elems: Vec<Vec<u32>>,
    declared: Vec<u32>,
    has_mem: bool,
    data: Vec<(u32, Vec<u8>, Vec<(u8, usize, u32, Option<i32>)>)>,
    syms: Vec<SymDef>,
    splits: String,
    reverse_code_relocs: bool,
}

impl ModBuilder {
    fn add_func(&mut self, ty: u8, name: &str, body: Vec<u8>, relocs: Vec<(u8, usize, u32, Option<i32>)>) {
        let idx = self.imports.len() as u32 + self.defs.len() as u32;
        self.defs.push((ty, body, relocs));
        self.syms.push(SymDef::Func { flags: 0, index: idx, name: name.to_string() });
    }

    fn build(&self) -> Vec<u8> {
        let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
        let mut ord = 0u32;

        let mut sec = Vec::new();
        write_uleb128_u32(self.types.len() as u32, &mut sec);
        for ty in &self.types {
            sec.extend_from_slice(ty);
        }
        write_section(1, &sec, &mut wasm);
        ord += 1;

        if !self.imports.is_empty() {
            sec.clear();
            write_uleb128_u32(self.imports.len() as u32, &mut sec);
            for (m, n, ty) in &self.imports {
                write_str(m, &mut sec);
                write_str(n, &mut sec);
                sec.extend_from_slice(&[0x00, *ty]);
            }
            write_section(2, &sec, &mut wasm);
            ord += 1;
        }

        sec.clear();
        write_uleb128_u32(self.defs.len() as u32, &mut sec);
        for (ty, _, _) in &self.defs {
            sec.push(*ty);
        }
        write_section(3, &sec, &mut wasm);
        ord += 1;

        let tmin = self.table_min.max(1);
        sec.clear();
        if let Some(init) = &self.table_init {
            sec.extend_from_slice(&[0x01, 0x40, 0x00, 0x70, 0x00]);
            write_uleb128_u32(tmin, &mut sec);
            sec.extend_from_slice(init);
        } else {
            sec.extend_from_slice(&[0x01, 0x70, 0x00]);
            write_uleb128_u32(tmin, &mut sec);
        }
        write_section(4, &sec, &mut wasm);
        ord += 1;

        if self.has_mem || !self.data.is_empty() {
            write_section(5, &[0x01, 0x00, 0x01], &mut wasm);
            ord += 1;
        }

        sec.clear();
        write_uleb128_u32(self.exports.len() as u32, &mut sec);
        for (name, kind, idx) in &self.exports {
            write_str(name, &mut sec);
            sec.push(*kind);
            write_uleb128_u32(*idx, &mut sec);
        }
        write_section(7, &sec, &mut wasm);
        ord += 1;

        if !self.elems.is_empty() || !self.passive_elems.is_empty() || !self.declared.is_empty() {
            sec.clear();
            let count = self.elems.len() + self.passive_elems.len() + usize::from(!self.declared.is_empty());
            write_uleb128_u32(count as u32, &mut sec);
            for (base, funcs) in &self.elems {
                sec.extend_from_slice(&[0x00, 0x41]);
                write_sleb128_i64(i64::from(*base), &mut sec);
                sec.push(0x0B);
                write_uleb128_u32(funcs.len() as u32, &mut sec);
                for &f in funcs { write_uleb128_u32(f, &mut sec); }
            }
            for funcs in &self.passive_elems {
                sec.extend_from_slice(&[0x01, 0x00]);
                write_uleb128_u32(funcs.len() as u32, &mut sec);
                for &f in funcs { write_uleb128_u32(f, &mut sec); }
            }
            if !self.declared.is_empty() {
                sec.extend_from_slice(&[0x03, 0x00]);
                write_uleb128_u32(self.declared.len() as u32, &mut sec);
                for &f in &self.declared { write_uleb128_u32(f, &mut sec); }
            }
            write_section(9, &sec, &mut wasm);
            ord += 1;
        }

        let code_ord = ord;
        ord += 1;
        let mut code_relocs = Vec::new();
        sec.clear();
        write_uleb128_u32(self.defs.len() as u32, &mut sec);
        for (_, body, relocs) in &self.defs {
            write_uleb128_u32(body.len() as u32, &mut sec);
            let base = sec.len();
            sec.extend_from_slice(body);
            for &(ty, off, sym, addend) in relocs {
                code_relocs.push((ty, (base + off) as u32, sym, addend));
            }
        }
        write_section(10, &sec, &mut wasm);
        if self.reverse_code_relocs {
            code_relocs.reverse();
        }

        let mut data_ord = None;
        let mut data_relocs = Vec::new();
        if !self.data.is_empty() {
            data_ord = Some(ord);
            sec.clear();
            write_uleb128_u32(self.data.len() as u32, &mut sec);
            for (addr, payload, relocs) in &self.data {
                sec.extend_from_slice(&[0x00, 0x41]);
                write_sleb128_i64(i64::from(*addr), &mut sec);
                sec.push(0x0B);
                write_uleb128_u32(payload.len() as u32, &mut sec);
                let base = sec.len();
                sec.extend_from_slice(payload);
                for &(ty, off, sym, addend) in relocs {
                    data_relocs.push((ty, (base + off) as u32, sym, addend));
                }
            }
            write_section(11, &sec, &mut wasm);
        }

        let mut symtab = Vec::new();
        write_uleb128_u32(self.syms.len() as u32, &mut symtab);
        for sym in &self.syms {
            match sym {
                SymDef::Func { flags, index, name } => {
                    symtab.push(0);
                    write_uleb128_u32(*flags, &mut symtab);
                    write_uleb128_u32(*index, &mut symtab);
                    write_str(name, &mut symtab);
                }
                SymDef::Data { name, seg, off, size } => {
                    symtab.push(1);
                    write_uleb128_u32(0, &mut symtab);
                    write_str(name, &mut symtab);
                    write_uleb128_u32(*seg, &mut symtab);
                    write_uleb128_u32(*off, &mut symtab);
                    write_uleb128_u32(*size, &mut symtab);
                }
            }
        }
        let mut linking = Vec::new();
        write_uleb128_u32(2, &mut linking);
        linking.push(8);
        write_uleb128_u32(symtab.len() as u32, &mut linking);
        linking.extend_from_slice(&symtab);
        write_custom_section("linking", &linking, &mut wasm);
        write_custom_section("reloc.CODE", &encode_relocs(code_ord, &code_relocs), &mut wasm);
        if let Some(d_ord) = data_ord && !data_relocs.is_empty() {
            write_custom_section("reloc.DATA", &encode_relocs(d_ord, &data_relocs), &mut wasm);
        }
        write_custom_section(SPLIT_POINTS_SECTION, self.splits.as_bytes(), &mut wasm);
        Validator::new_with_features(WasmFeatures::all()).validate_all(&wasm).expect("valid fixture");
        wasm
    }
}

fn encode_relocs(target_ord: u32, entries: &[(u8, u32, u32, Option<i32>)]) -> Vec<u8> {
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

fn const_i32_body(val: i32) -> Vec<u8> {
    let mut b = vec![0x00, 0x41];
    write_sleb128_i64(i64::from(val), &mut b);
    b.push(0x0B);
    b
}

fn padded_const_i32_body(val: i32) -> Vec<u8> {
    let mut b = vec![0x00];
    b.resize(33, 0x01); // > 32 B so tiny-leaf demotion keeps folded pairs in `shared`.
    b.push(0x41);
    write_sleb128_i64(i64::from(val), &mut b);
    b.push(0x0B);
    b
}

fn call_sum_body(targets: &[(u32, Option<u32>)]) -> (Vec<u8>, Vec<(u8, usize, u32, Option<i32>)>) {
    let (mut b, mut r) = (vec![0x00], Vec::new());
    for (i, &(tgt, sym)) in targets.iter().enumerate() {
        b.push(0x10);
        if let Some(sym_idx) = sym {
            r.push((0, b.len(), sym_idx, None));
            b.extend_from_slice(&encode_uleb128_u32_padded5(tgt));
        } else {
            write_uleb128_u32(tgt, &mut b);
        }
        if i > 0 { b.push(0x6A); }
    }
    b.push(0x0B);
    (b, r)
}

fn sleb_reloc_body(ty: u8, placeholder: i32, sym: u32, addend: Option<i32>) -> (Vec<u8>, Vec<(u8, usize, u32, Option<i32>)>) {
    let mut b = vec![0x00, 0x41];
    let off = b.len();
    b.extend_from_slice(&encode_sleb128_i32_padded5(placeholder));
    b.push(0x0B);
    (b, vec![(ty, off, sym, addend)])
}

#[derive(Default)]
struct Inspect {
    num_imported_funcs: u32,
    defined_funcs: usize,
    exports: BTreeMap<String, (ExternalKind, u32)>,
    active_elems: BTreeMap<u32, u32>,
    data_payloads: Vec<Vec<u8>>,
    body_i32s: Vec<Vec<i32>>,
    body_calls: Vec<Vec<u32>>,
    func_names: BTreeMap<u32, String>,
}

fn inspect(bytes: &[u8]) -> Inspect {
    Validator::new().validate_all(bytes).expect("valid emitted wasm");
    let mut out = Inspect::default();
    for payload in Parser::new(0).parse_all(bytes) {
        match payload.expect("parse emitted") {
            Payload::ImportSection(r) => {
                for imp in r {
                    if matches!(imp.expect("imp").ty, TypeRef::Func(_)) {
                        out.num_imported_funcs += 1;
                    }
                }
            }
            Payload::ExportSection(r) => {
                for exp in r {
                    let exp = exp.expect("exp");
                    out.exports.insert(exp.name.to_string(), (exp.kind, exp.index));
                }
            }
            Payload::ElementSection(r) => {
                for elem in r {
                    let elem = elem.expect("elem");
                    if let (ElementKind::Active { offset_expr, .. }, ElementItems::Functions(fs)) =
                        (elem.kind, elem.items)
                        && let Some(base) = offset_expr.get_operators_reader().into_iter().find_map(|op| {
                            match op.expect("op") {
                                Operator::I32Const { value } => Some(value as u32),
                                _ => None,
                            }
                        })
                    {
                        for (i, f) in fs.into_iter().enumerate() {
                            out.active_elems.insert(base + i as u32, f.expect("elem fn"));
                        }
                    }
                }
            }
            Payload::CodeSectionEntry(body) => {
                out.defined_funcs += 1;
                let (mut i32s, mut calls) = (Vec::new(), Vec::new());
                for op in body.get_operators_reader().expect("ops") {
                    match op.expect("op") {
                        Operator::I32Const { value } => i32s.push(value),
                        Operator::Call { function_index } => calls.push(function_index),
                        _ => {}
                    }
                }
                out.body_i32s.push(i32s);
                out.body_calls.push(calls);
            }
            Payload::DataSection(r) => {
                for seg in r { out.data_payloads.push(seg.expect("seg").data.to_vec()); }
            }
            Payload::CustomSection(c) => {
                if let KnownCustom::Name(reader) = c.as_known() {
                    for sub in reader {
                        if let Name::Function(map) = sub.expect("name") {
                            for naming in map {
                                let n = naming.expect("naming");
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

#[test]
fn folds_identical_leaf_and_cross_chunk_helpers_and_dedups_main_exports() {
    let mut b = ModBuilder::default();
    b.types.push(vec![0x60, 0x00, 0x01, 0x7F]);
    let (eb, er) = call_sum_body(&[(1, Some(1)), (2, Some(2)), (3, Some(3)), (4, Some(4))]);
    b.add_func(0, "main_entry", eb, er);
    b.add_func(0, "m_dup_a", const_i32_body(42), vec![]);
    b.add_func(0, "m_dup_b", const_i32_body(42), vec![]);
    let (ab, ar) = call_sum_body(&[(1, Some(1)), (5, Some(5))]);
    b.add_func(0, "split_alpha", ab, ar);
    // Use an unrelocated `call 2` to exercise `icf_redirects` aliasing in `emit.rs`.
    let (bb, br) = call_sum_body(&[(2, None), (6, Some(6))]);
    b.add_func(0, "split_beta", bb, br);
    b.add_func(0, "a_leaf", padded_const_i32_body(99), vec![]);
    b.add_func(0, "b_leaf", padded_const_i32_body(99), vec![]);
    b.exports.push(("main_entry".into(), 0x00, 0));
    b.splits = "split_alpha\talpha\nsplit_beta\tbeta\n".into();
    let wasm = b.build();

    let mut parsed = parse_wasm_module(&wasm).unwrap();
    fold_identical_funcs(&mut parsed).unwrap();
    assert_eq!(parsed.icf_redirects, vec![(2, 1), (6, 5)]);

    let out = split_wasm_bytes(&wasm, false).unwrap();
    let main = inspect(&out.files["main.wasm"]);
    let shared = inspect(&out.files[&out.manifest.shared.as_ref().unwrap().file]);
    let alpha = inspect(&out.files[&out.manifest.chunks[0].file]);
    let beta = inspect(&out.files[&out.manifest.chunks[1].file]);
    assert_eq!(main.defined_funcs, 4); // main_entry + m_dup_a + 2 dispatch trampolines
    assert_eq!(shared.defined_funcs, 1); // folded a_leaf/b_leaf
    assert_eq!(alpha.defined_funcs, 1);
    assert_eq!(beta.defined_funcs, 1);
    assert_eq!(main.exports.keys().filter(|k| k.starts_with("_m")).count(), 1);
    assert_eq!(alpha.body_calls[0], beta.body_calls[0]);
}

#[test]
fn pins_all_address_taken_funcs_in_elems_ref_func_and_table_relocs() {
    let mut b = ModBuilder::default();
    b.types.push(vec![0x60, 0x00, 0x01, 0x7F]);
    let mut eb = vec![0x00, 0xD2, 0x07, 0x1A, 0x41];
    let oa = eb.len();
    eb.extend_from_slice(&encode_sleb128_i32_padded5(99));
    eb.push(0x41);
    let ob = eb.len();
    eb.extend_from_slice(&encode_sleb128_i32_padded5(88));
    eb.extend_from_slice(&[0x6A, 0x41]);
    let od = eb.len();
    eb.extend_from_slice(&encode_sleb128_i32_padded5(1024));
    eb.extend_from_slice(&[0x28, 0x02, 0x00, 0x6A, 0x10]);
    let oc = eb.len();
    eb.extend_from_slice(&encode_uleb128_u32_padded5(3));
    eb.extend_from_slice(&[0x6A, 0x10]);
    let ocl = eb.len();
    eb.extend_from_slice(&encode_uleb128_u32_padded5(11));
    eb.extend_from_slice(&[0x6A, 0x0B]);
    // 0: main_entry, 1/2: active Table(0) pair, 3: non-addr dup of 1/2, 4: dead ref to orphan 5,
    // 5: orphan active Table(0) (only dead reloc), 6: passive elem, 7: ref.func + declared,
    // 8: dup of 6, 9: dup of 7, 10: chunk dup of orphan 5, 11: closure adapter in Table(0),
    // 12: chunk dup of 11, 13: split_alpha.
    b.add_func(0, "main_entry", eb, vec![
        (1, oa, 1, None), (1, ob, 2, None), (4, od, 14, Some(0)), (0, oc, 3, None), (0, ocl, 11, None),
    ]);
    b.add_func(0, "elem_a", const_i32_body(7), vec![]);
    b.add_func(0, "elem_b", const_i32_body(7), vec![]);
    b.add_func(0, "elem_dup", const_i32_body(7), vec![]);
    let (db, dr) = sleb_reloc_body(1, 3, 5, None);
    b.add_func(0, "dead_orphan_ref", db, dr);
    b.add_func(0, "orphan_cb", const_i32_body(17), vec![]);
    b.add_func(0, "passive_a", const_i32_body(8), vec![]);
    b.add_func(0, "ref_a", const_i32_body(9), vec![]);
    b.add_func(0, "passive_dup", const_i32_body(8), vec![]);
    b.add_func(0, "ref_dup", const_i32_body(9), vec![]);
    b.add_func(0, "chunk_orphan_dup", const_i32_body(17), vec![]);
    b.add_func(0, "closure_adapter", const_i32_body(23), vec![]);
    b.add_func(0, "chunk_closure_dup", const_i32_body(23), vec![]);
    let (ab, ar) = call_sum_body(&[(10, Some(10)), (12, Some(12))]);
    b.add_func(0, "split_alpha", ab, ar);
    b.syms.push(SymDef::Data { name: "vtable".into(), seg: 0, off: 0, size: 8 });
    b.table_min = 5;
    b.elems.push((1, vec![1, 2, 5, 11]));
    b.passive_elems.push(vec![6]);
    b.declared.push(7);
    let mut payload = Vec::new();
    payload.extend_from_slice(&99u32.to_le_bytes());
    payload.extend_from_slice(&88u32.to_le_bytes());
    b.data.push((1024, payload, vec![(2, 0, 1, None), (2, 4, 2, None)]));
    b.exports.push(("main_entry".into(), 0x00, 0));
    b.splits = "split_alpha\talpha\n".into();
    let wasm = b.build();

    let mut parsed = parse_wasm_module(&wasm).unwrap();
    fold_identical_funcs(&mut parsed).unwrap();
    assert!(parsed.icf_redirects.is_empty(), "address-taken func folded: {:?}", parsed.icf_redirects);

    let out = split_wasm_bytes(&wasm, false).unwrap();
    let main = inspect(&out.files["main.wasm"]);
    let alpha = inspect(&out.files[&out.manifest.chunks[0].file]);
    // Distinct `funcref` identity (`table.get(1) !== table.get(2)`), orphan & closure kept on main.
    assert_ne!(main.active_elems.get(&1), main.active_elems.get(&2));
    assert!(main.active_elems.contains_key(&3));
    assert!(main.active_elems.contains_key(&4));
    assert_eq!(main.exports.keys().filter(|k| k.starts_with("_m")).count(), 0);
    assert_eq!(alpha.defined_funcs, 3); // split_alpha + chunk_orphan_dup + chunk_closure_dup
    let entry_def = (main.exports["main_entry"].1 - main.num_imported_funcs) as usize;
    assert_eq!(main.body_i32s[entry_def], vec![1, 2, 1024]);
    assert_eq!(&main.data_payloads[0][0..4], &1u32.to_le_bytes());
    assert_eq!(&main.data_payloads[0][4..8], &2u32.to_le_bytes());

    // Standalone `TableIndexSleb` relocation (without an element segment) must also pin its target.
    let mut t = ModBuilder::default();
    t.types.push(vec![0x60, 0x00, 0x01, 0x7F]);
    let (tb, tr) = sleb_reloc_body(1, 0, 1, None);
    t.add_func(0, "main_entry", tb, tr);
    t.add_func(0, "trel_target", const_i32_body(31), vec![]);
    t.add_func(0, "trel_dup", const_i32_body(31), vec![]);
    t.add_func(0, "split_alpha", const_i32_body(1), vec![]);
    t.exports.push(("main_entry".into(), 0x00, 0));
    t.splits = "split_alpha\talpha\n".into();
    let mut tp = parse_wasm_module(&t.build()).unwrap();
    fold_identical_funcs(&mut tp).unwrap();
    assert!(tp.icf_redirects.is_empty());
}

#[test]
fn skips_folding_when_table_has_ref_func_initializer() {
    let build = |table_init: Vec<u8>| {
        let mut b = ModBuilder::default();
        b.types.push(vec![0x60, 0x00, 0x01, 0x7F]);
        let (mut eb, mut er) = call_sum_body(&[(1, Some(1)), (2, Some(2))]);
        eb.splice(1..1, [0xD2, 0x03, 0x1A]); // keep `d_target` declared in emitted main
        for rel in &mut er { rel.1 += 3; }
        b.add_func(0, "a_main", eb, er);
        b.add_func(0, "b_dup_a", const_i32_body(55), vec![]);
        b.add_func(0, "c_dup_b", const_i32_body(55), vec![]);
        b.add_func(0, "d_target", const_i32_body(66), vec![]);
        b.add_func(0, "split_alpha", const_i32_body(1), vec![]);
        b.table_min = 2;
        b.table_init = Some(table_init);
        b.declared = vec![3];
        b.exports.push(("a_main".into(), 0x00, 0));
        b.exports.push(("d_target".into(), 0x00, 3));
        b.splits = "split_alpha\talpha\n".into();
        b.build()
    };

    // `ref.func 3; end` skips folding completely so `d_target` remains at output index 3.
    let ref_wasm = build(vec![0xD2, 0x03, 0x0B]);
    let mut parsed_ref = parse_wasm_module(&ref_wasm).unwrap();
    fold_identical_funcs(&mut parsed_ref).unwrap();
    assert!(parsed_ref.icf_redirects.is_empty());
    let main_ref = inspect(&split_wasm_bytes(&ref_wasm, false).unwrap().files["main.wasm"]);
    assert_eq!(main_ref.defined_funcs, 4);

    // `ref.null func; end` still allows folding `c_dup_b -> b_dup_a`.
    let null_wasm = build(vec![0xD0, 0x70, 0x0B]);
    let mut parsed_null = parse_wasm_module(&null_wasm).unwrap();
    fold_identical_funcs(&mut parsed_null).unwrap();
    assert_eq!(parsed_null.icf_redirects, vec![(2, 1)]);
}

#[test]
fn pins_exports_split_entries_wbindgen_describe_and_func_offset() {
    let mut b = ModBuilder::default();
    b.types.push(vec![0x60, 0x00, 0x01, 0x7F]); // 0: () -> i32
    b.types.push(vec![0x60, 0x01, 0x7F, 0x00]); // 1: (i32) -> ()
    b.imports.push(("__wbindgen_placeholder__".into(), "__wbindgen_describe".into(), 1));
    b.syms.push(SymDef::Func { flags: 0x10 | 0x40, index: 0, name: "__wbindgen_describe".into() });
    b.add_func(0, "exp_a", const_i32_body(11), vec![]);
    b.add_func(0, "exp_b", const_i32_body(11), vec![]);
    b.add_func(0, "int_a", const_i32_body(11), vec![]);
    b.add_func(0, "split_a", const_i32_body(22), vec![]);
    b.add_func(0, "split_b", const_i32_body(22), vec![]);
    let mut desc = vec![0x00, 0x41, 0x01, 0x10];
    let od = desc.len();
    desc.extend_from_slice(&encode_uleb128_u32_padded5(0));
    desc.extend_from_slice(&[0x41, 0x00, 0x0B]);
    b.add_func(0, "desc_a", desc.clone(), vec![(0, od, 0, None)]);
    b.add_func(0, "desc_b", desc, vec![(0, od, 0, None)]);
    b.add_func(0, "off_a", const_i32_body(33), vec![]);
    b.add_func(0, "off_b", const_i32_body(33), vec![]);
    let (mut eb, mut er) = call_sum_body(&[(3, Some(3)), (6, Some(6)), (7, Some(7)), (8, Some(8)), (9, Some(9))]);
    eb.splice(1..1, [0x44, 0, 0, 0, 0, 0, 0, 0, 0, 0x1A]);
    for rel in &mut er { rel.1 += 10; }
    er.push((8, 2, 8, Some(0))); // FunctionOffsetI32 -> off_a (inside f64.const payload)
    b.add_func(0, "main_entry", eb, er);
    b.exports.extend([
        ("exp_a".into(), 0x00, 1),
        ("exp_b".into(), 0x00, 2),
        ("main_entry".into(), 0x00, 10),
    ]);
    b.splits = "split_a\talpha\nsplit_b\tbeta\n".into();
    let wasm = b.build();

    let mut parsed = parse_wasm_module(&wasm).unwrap();
    fold_identical_funcs(&mut parsed).unwrap();
    assert!(parsed.icf_redirects.is_empty(), "pinned funcs folded: {:?}", parsed.icf_redirects);
    split_wasm_bytes(&wasm, false).unwrap();
}

#[test]
fn multipass_chain_self_recursion_memory_addr_and_duplicate_types() {
    let mut b = ModBuilder::default();
    b.types.push(vec![0x60, 0x00, 0x01, 0x7F]);
    b.types.push(vec![0x60, 0x00, 0x01, 0x7F]);
    let (eb, er) = call_sum_body(&[
        (5, Some(5)), (6, Some(6)), (7, Some(7)), (8, Some(8)), (9, Some(9)), (10, Some(10)),
    ]);
    b.add_func(0, "main_entry", eb, er);
    b.add_func(0, "leaf_a", const_i32_body(123), vec![]);
    b.add_func(1, "leaf_b", const_i32_body(123), vec![]);
    for (name, tgt) in [("mid_a", 1), ("mid_b", 2), ("top_a", 3), ("top_b", 4), ("rec_a", 7), ("rec_b", 8)] {
        let (cb, cr) = call_sum_body(&[(tgt, Some(tgt))]);
        b.add_func(0, name, cb, cr);
    }
    let (ma_b, ma_r) = sleb_reloc_body(4, 2048, 12, Some(4));
    let (mb_b, mb_r) = sleb_reloc_body(4, 9999, 12, Some(4));
    b.add_func(0, "mem_a", ma_b, ma_r);
    b.add_func(0, "mem_b", mb_b, mb_r);
    b.add_func(0, "split_alpha", const_i32_body(1), vec![]);
    b.syms.push(SymDef::Data { name: "buf".into(), seg: 0, off: 0, size: 16 });
    b.data.push((2048, vec![0u8; 16], vec![]));
    b.exports.push(("main_entry".into(), 0x00, 0));
    b.splits = "split_alpha\talpha\n".into();
    b.reverse_code_relocs = true;
    let wasm = b.build();

    let mut parsed = parse_wasm_module(&wasm).unwrap();
    fold_identical_funcs(&mut parsed).unwrap();
    assert_eq!(parsed.icf_redirects, vec![(2, 1), (4, 3), (6, 5), (8, 7), (10, 9)]);
    let main = inspect(&split_wasm_bytes(&wasm, false).unwrap().files["main.wasm"]);
    assert_eq!(main.defined_funcs, 6);
    assert!(main.body_i32s.contains(&vec![2052]));
}

#[test]
fn canonical_name_selection_and_weak_undef_relocs() {
    let mut b = ModBuilder::default();
    b.types.push(vec![0x60, 0x00, 0x01, 0x7F]);
    b.imports.push(("env".into(), "weak_imp".into(), 0));
    b.syms.push(SymDef::Func { flags: 0x10 | 0x01 | 0x40, index: 0, name: "weak_a".into() });
    let (eb, er) = call_sum_body(&[(8, Some(8)), (10, Some(10)), (11, Some(11)), (12, Some(12)), (13, Some(13))]);
    b.add_func(0, "main_entry", eb, er);
    b.add_func(0, "web_split::settings::dup", padded_const_i32_body(10), vec![]);
    b.add_func(0, "web_split::dashboard::dup", padded_const_i32_body(10), vec![]);
    b.add_func(0, "core::ptr::drop_in_place<web_split::settings::A>", padded_const_i32_body(20), vec![]);
    b.add_func(0, "core::ptr::drop_in_place<web_split::dashboard::B>", padded_const_i32_body(20), vec![]);
    b.add_func(0, "core::ops::noop", padded_const_i32_body(30), vec![]);
    b.add_func(0, "web_split::dashboard::noop", padded_const_i32_body(30), vec![]);
    b.add_func(0, "main_keep", const_i32_body(40), vec![]);
    b.add_func(0, "web_split::settings::keep", const_i32_body(40), vec![]);
    let (cwa_b, cwa_r) = call_sum_body(&[(0, Some(0))]);
    let (cwb_b, cwb_r) = call_sum_body(&[(0, Some(16))]);
    b.add_func(0, "call_wa", cwa_b, cwa_r);
    b.add_func(0, "call_wb", cwb_b, cwb_r);
    let (twa_b, twa_r) = sleb_reloc_body(1, 9, 0, None);
    let (twb_b, twb_r) = sleb_reloc_body(1, 5, 16, None);
    b.add_func(0, "tbl_wa", twa_b, twa_r);
    b.add_func(0, "tbl_wb", twb_b, twb_r);
    let (ab, ar) = call_sum_body(&[(2, Some(2)), (4, Some(4)), (6, Some(6)), (9, Some(9))]);
    let (bb, br) = call_sum_body(&[(3, Some(3)), (5, Some(5)), (7, Some(7))]);
    b.add_func(0, "split_alpha", ab, ar);
    b.add_func(0, "split_beta", bb, br);
    b.syms.push(SymDef::Func { flags: 0x10 | 0x01 | 0x40, index: 0, name: "weak_b".into() });
    b.exports.push(("main_entry".into(), 0x00, 1));
    b.splits = "split_alpha\talpha\nsplit_beta\tbeta\n".into();
    let wasm = b.build();

    let mut parsed = parse_wasm_module(&wasm).unwrap();
    fold_identical_funcs(&mut parsed).unwrap();
    assert_eq!(parsed.icf_redirects, vec![(3, 2), (5, 4), (7, 6), (9, 8), (13, 12)]);

    let out = split_wasm_bytes(&wasm, true).unwrap();
    let main = inspect(&out.files["main.wasm"]);
    let shared = inspect(&out.files[&out.manifest.shared.as_ref().unwrap().file]);
    assert!(shared.func_names.values().any(|n| n == "__rune_icf_2"));
    assert!(shared.func_names.values().any(|n| n == "__rune_icf_4"));
    assert!(shared.func_names.values().any(|n| n == "core::ops::noop"));
    assert!(!shared.func_names.values().any(|n| n.contains("settings") || n.contains("dashboard")));
    assert!(main.func_names.values().any(|n| n == "main_keep"));
    assert!(!main.func_names.values().any(|n| n.contains("settings")));
}

fn call_add_const_body(target: u32, addend: i32) -> Vec<u8> {
    let mut b = vec![0x00, 0x10];
    write_uleb128_u32(target, &mut b);
    b.push(0x41);
    write_sleb128_i64(i64::from(addend), &mut b);
    b.extend_from_slice(&[0x6A, 0x0B]);
    b
}

fn ref_func_body(raw_target: u32, sym: Option<u32>) -> (Vec<u8>, Vec<(u8, usize, u32, Option<i32>)>) {
    let (mut b, mut r) = (vec![0x00, 0xD2], Vec::new());
    if let Some(sym_idx) = sym {
        r.push((0, b.len(), sym_idx, None));
        b.extend_from_slice(&encode_uleb128_u32_padded5(raw_target));
    } else {
        write_uleb128_u32(raw_target, &mut b);
    }
    b.extend_from_slice(&[0x1A, 0x41, 0x07, 0x0B]);
    (b, r)
}

#[test]
fn incremental_cascade_skips_untouched_bodies_and_tracks_transitive_chains() {
    // 1/2 call 5/6 (which fold on pass 0); 3/4 are untouched and reused across pass 1.
    let mut b = ModBuilder::default();
    b.types.push(vec![0x60, 0x00, 0x01, 0x7F]);
    let (eb, er) = call_sum_body(&[(1, Some(1)), (2, Some(2)), (3, Some(3)), (4, Some(4))]);
    b.add_func(0, "main_entry", eb, er);
    for (name, tgt) in [("a_first", 5), ("a_second", 6)] {
        let (cb, cr) = call_sum_body(&[(tgt, None)]);
        b.add_func(0, name, cb, cr);
    }
    b.add_func(0, "untouched_c", call_add_const_body(0, 99), vec![]);
    b.add_func(0, "untouched_d", call_add_const_body(0, 100), vec![]);
    for name in ["b_first", "b_second"] {
        let (cb, cr) = call_sum_body(&[(0, None)]);
        b.add_func(0, name, cb, cr);
    }
    b.add_func(0, "split_alpha", const_i32_body(1), vec![]);
    b.exports.push(("main_entry".into(), 0x00, 0));
    b.splits = "split_alpha\talpha\n".into();
    let wasm = b.build();

    let direct = parse_wasm_module(&wasm).unwrap();
    let mut canon: Vec<u32> = (0..8).collect();
    let normalized = fold_non_leaves(&direct, &[0], &[1, 2, 3, 4, 5, 6], &mut canon).unwrap();
    assert_eq!(canon, vec![0, 1, 1, 3, 4, 5, 5, 7]);
    assert_eq!(normalized, 7); // 6 on pass 0 + only `a_second` (2) on pass 1; pass 2 exits early

    let mut parsed = parse_wasm_module(&wasm).unwrap();
    fold_identical_funcs(&mut parsed).unwrap();
    assert_eq!(parsed.icf_redirects, vec![(2, 1), (6, 5)]);
    split_wasm_bytes(&wasm, false).unwrap();

    // Forward-only pass-0 cascade leaves zero dirty callers, so pass 1 breaks immediately.
    let mut f = ModBuilder::default();
    f.types.push(vec![0x60, 0x00, 0x01, 0x7F]);
    let (feb, fer) = call_sum_body(&[(3, Some(3)), (4, Some(4))]);
    f.add_func(0, "main_entry", feb, fer);
    for name in ["low_a", "low_b"] {
        let (cb, cr) = call_sum_body(&[(0, None)]);
        f.add_func(0, name, cb, cr);
    }
    f.add_func(0, "hi_a", call_add_const_body(1, 5), vec![]);
    f.add_func(0, "hi_b", call_add_const_body(2, 5), vec![]);
    f.add_func(0, "split_alpha", const_i32_body(1), vec![]);
    f.exports.push(("main_entry".into(), 0x00, 0));
    f.splits = "split_alpha\talpha\n".into();
    let fwasm = f.build();
    let fdirect = parse_wasm_module(&fwasm).unwrap();
    let mut fcanon: Vec<u32> = (0..6).collect();
    assert_eq!(fold_non_leaves(&fdirect, &[0], &[1, 2, 3, 4], &mut fcanon).unwrap(), 4);
    assert_eq!(fcanon, vec![0, 1, 1, 3, 3, 5]);

    // Transitive + intra-pass fold: 4->3 and 6->5 (pass 0), 3->2 and 8->7 (pass 1), 7->1 (pass 2).
    let mut t = ModBuilder::default();
    t.types.push(vec![0x60, 0x00, 0x01, 0x7F]);
    let (teb, ter) = call_sum_body(&[(1, Some(1)), (7, Some(7)), (8, Some(8))]);
    t.add_func(0, "main_entry", teb, ter);
    t.add_func(0, "top_a", call_add_const_body(4, 9), vec![]);
    for (name, tgt) in [("mid_a", 5), ("mid_b", 6), ("mid_c", 6), ("low_a", 0), ("low_b", 0)] {
        let (cb, cr) = call_sum_body(&[(tgt, None)]);
        t.add_func(0, name, cb, cr);
    }
    t.add_func(0, "top_b", call_add_const_body(4, 9), vec![]);
    t.add_func(0, "top_c", call_add_const_body(2, 9), vec![]);
    t.add_func(0, "split_alpha", const_i32_body(1), vec![]);
    t.exports.push(("main_entry".into(), 0x00, 0));
    t.splits = "split_alpha\talpha\n".into();
    let twasm = t.build();

    let tdirect = parse_wasm_module(&twasm).unwrap();
    let mut tcanon: Vec<u32> = (0..10).collect();
    assert_eq!(fold_non_leaves(&tdirect, &[0], &[1, 2, 3, 4, 5, 6, 7, 8], &mut tcanon).unwrap(), 12);
    assert_eq!(tcanon, vec![0, 1, 2, 2, 2, 5, 5, 1, 1, 9]);

    let mut tparsed = parse_wasm_module(&twasm).unwrap();
    fold_identical_funcs(&mut tparsed).unwrap();
    assert_eq!(tparsed.icf_redirects, vec![(3, 2), (4, 2), (6, 5), (7, 1), (8, 1)]);
    split_wasm_bytes(&twasm, false).unwrap();
}

#[test]
fn reloc_symbol_ref_func_and_self_recursion_incremental_parity() {
    // Raw `call 0` operands hide targets 5/6 from `direct_funcs`, forcing detection via `body.relocs`.
    let mut b = ModBuilder::default();
    b.types.push(vec![0x60, 0x00, 0x01, 0x7F]);
    let (eb, er) = call_sum_body(&[(1, Some(1)), (2, Some(2)), (3, Some(3)), (4, Some(4))]);
    b.add_func(0, "main_entry", eb, er);
    for (name, sym) in [("rel_a", 5), ("rel_b", 6)] {
        let (cb, cr) = call_sum_body(&[(0, Some(sym))]);
        b.add_func(0, name, cb, cr);
    }
    let (ra_b, ra_r) = call_sum_body(&[(3, Some(3)), (5, Some(5))]);
    let (rb_b, rb_r) = call_sum_body(&[(4, Some(4)), (6, Some(6))]);
    b.add_func(0, "rec_a", ra_b, ra_r);
    b.add_func(0, "rec_b", rb_b, rb_r);
    for name in ["b_a", "b_b"] {
        let (cb, cr) = call_sum_body(&[(0, Some(0))]);
        b.add_func(0, name, cb, cr);
    }
    b.add_func(0, "split_alpha", const_i32_body(1), vec![]);
    b.exports.push(("main_entry".into(), 0x00, 0));
    b.splits = "split_alpha\talpha\n".into();
    let wasm = b.build();

    let direct = parse_wasm_module(&wasm).unwrap();
    assert_eq!(direct.edges.direct_funcs(&direct.bodies[1].direct_funcs), &[0u32]);
    assert_eq!(direct.edges.direct_funcs(&direct.bodies[2].direct_funcs), &[0u32]);
    let mut canon: Vec<u32> = (0..8).collect();
    assert_eq!(fold_non_leaves(&direct, &[0], &[1, 2, 3, 4, 5, 6], &mut canon).unwrap(), 8);
    assert_eq!(canon, vec![0, 1, 1, 3, 3, 5, 5, 7]);

    let mut parsed = parse_wasm_module(&wasm).unwrap();
    fold_identical_funcs(&mut parsed).unwrap();
    assert_eq!(parsed.icf_redirects, vec![(2, 1), (4, 3), (6, 5)]);
    split_wasm_bytes(&wasm, false).unwrap();

    // `RefFunc` targets stay pinned in safe ICF, while `fold_non_leaves` detects both direct and
    // `FunctionIndexLeb`-relocated `ref.func` callees when their targets fold.
    let mut r = ModBuilder::default();
    r.types.push(vec![0x60, 0x00, 0x01, 0x7F]);
    let (reb, rer) = call_sum_body(&[(1, Some(1)), (2, Some(2)), (3, Some(3)), (4, Some(4))]);
    r.add_func(0, "main_entry", reb, rer);
    for (name, raw, sym) in [("ref_dir_a", 5, None), ("ref_dir_b", 6, None), ("ref_rel_a", 0, Some(5)), ("ref_rel_b", 0, Some(6))] {
        let (cb, cr) = ref_func_body(raw, sym);
        r.add_func(0, name, cb, cr);
    }
    for name in ["target_a", "target_b"] {
        let (cb, cr) = call_sum_body(&[(0, Some(0))]);
        r.add_func(0, name, cb, cr);
    }
    r.add_func(0, "split_alpha", const_i32_body(1), vec![]);
    r.declared = vec![0, 5, 6];
    r.exports.push(("main_entry".into(), 0x00, 0));
    r.splits = "split_alpha\talpha\n".into();
    let rwasm = r.build();

    let mut rsafe = parse_wasm_module(&rwasm).unwrap();
    fold_identical_funcs(&mut rsafe).unwrap();
    assert!(rsafe.icf_redirects.is_empty());

    let rdirect = parse_wasm_module(&rwasm).unwrap();
    assert_eq!(rdirect.edges.direct_funcs(&rdirect.bodies[3].direct_funcs), &[0u32]);
    assert_eq!(rdirect.edges.direct_funcs(&rdirect.bodies[4].direct_funcs), &[0u32]);
    let mut rcanon: Vec<u32> = (0..8).collect();
    assert_eq!(fold_non_leaves(&rdirect, &[0], &[1, 2, 3, 4, 5, 6], &mut rcanon).unwrap(), 8);
    assert_eq!(rcanon, vec![0, 1, 1, 3, 3, 5, 5, 7]);
}

#[test]
fn flat_norm_buckets_resolves_hash_collision_chains_and_reuses_after_clear() {
    fn append(buf: &mut Vec<u8>, bytes: &[u8]) -> (usize, usize) {
        let start = buf.len();
        buf.extend_from_slice(bytes);
        (start, buf.len())
    }

    const HASH: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut buf = Vec::new();
    let (a1, b1, c1) = (append(&mut buf, b"alpha"), append(&mut buf, b"beta!"), append(&mut buf, b"gamma"));
    let (a2, b2, c2) = (append(&mut buf, b"alpha"), append(&mut buf, b"beta!"), append(&mut buf, b"gamma"));

    let mut buckets = NormBuckets::with_capacity(4);
    assert_eq!(buckets.find_or_insert(HASH, (1, a1.0, a1.1), &buf), None);
    assert_eq!(buckets.find_or_insert(HASH, (2, b1.0, b1.1), &buf), None);
    assert_eq!(buckets.find_or_insert(HASH, (3, c1.0, c1.1), &buf), None);
    assert_eq!(buckets.find_or_insert(HASH, (4, a2.0, a2.1), &buf), Some(1));
    assert_eq!(buckets.find_or_insert(HASH, (5, b2.0, b2.1), &buf), Some(2));
    assert_eq!(buckets.find_or_insert(HASH, (6, c2.0, c2.1), &buf), Some(3));
    assert_eq!(buckets.find_or_insert(HASH ^ 1, (7, a2.0, a2.1), &buf), None);

    buckets.clear();
    assert_eq!(buckets.find_or_insert(HASH, (10, b1.0, b1.1), &buf), None);
    assert_eq!(buckets.find_or_insert(HASH, (11, a1.0, a1.1), &buf), None);
    assert_eq!(buckets.find_or_insert(HASH, (12, b2.0, b2.1), &buf), Some(10));
    assert_eq!(buckets.find_or_insert(HASH, (13, a2.0, a2.1), &buf), Some(11));
}
