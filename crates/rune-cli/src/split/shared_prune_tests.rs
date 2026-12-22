//! Unit and end-to-end tests for safe-global, block-type, budgeted, and `shared` DAG demotion.

use std::collections::BTreeMap;

use wasmparser::{KnownCustom, Name, Parser, Payload, RelocationEntry, RelocationType, TypeRef, Validator};

use crate::split::abi::{
    MAIN_IMPORT_MODULE, MAIN_MODULE_NAME, SHARED_IMPORT_MODULE, SPLIT_POINTS_SECTION,
};
use crate::split::dense::DenseBitSet;
use crate::split::graph::OwnerSlot;
use crate::split::patch::{
    encode_sleb128_i32_padded5, encode_uleb128_u32_padded5, write_custom_section, write_section,
    write_sleb128_i64, write_str, write_uleb128_u32,
};
use crate::split::reloc::{BodyReloc, parse_wasm_module};
use crate::split::shared_prune::demote_tiny_shared_leaves;
use crate::split::split_wasm_bytes;

#[derive(Default)]
struct Inspected {
    import_func_count: u32,
    imports: Vec<(String, String)>,
    func_names: BTreeMap<u32, String>,
}

fn inspect(bytes: &[u8]) -> Inspected {
    Validator::new().validate_all(bytes).expect("valid wasm");
    let mut out = Inspected::default();
    for payload in Parser::new(0).parse_all(bytes) {
        match payload.expect("parse wasm") {
            Payload::ImportSection(r) => for imp in r {
                let imp = imp.expect("imp");
                if matches!(imp.ty, TypeRef::Func(_)) { out.import_func_count += 1; }
                out.imports.push((imp.module.to_string(), imp.name.to_string()));
            },
            Payload::CustomSection(c) => if let KnownCustom::Name(reader) = c.as_known() {
                for sub in reader {
                    if let Name::Function(map) = sub.expect("name sub") {
                        for n in map { let n = n.expect("fn name"); out.func_names.insert(n.index, n.name.to_string()); }
                    }
                }
            },
            _ => {}
        }
    }
    out
}

fn has_defined_fn(m: &Inspected, name: &str) -> bool {
    m.func_names.iter().any(|(&idx, n)| idx >= m.import_func_count && n == name)
}

#[derive(Default)]
struct WasmBuilder {
    types: Vec<Vec<u8>>,
    imp_globals: Vec<(&'static str, &'static str, u8)>,
    globals: Vec<(u8, Vec<u8>)>,
    table_min: u32,
    active_elems: Vec<(u32, Vec<u32>)>,
    funcs: Vec<(u32, &'static str, Vec<u8>, Vec<(u8, usize, u32, Option<i32>)>)>,
    global_syms: Vec<(u32, &'static str)>,
    exports: Vec<(&'static str, u8, u32)>,
    splits: &'static str,
}

impl WasmBuilder {
    fn add_fn(&mut self, ty: u32, name: &'static str, body: Vec<u8>, relocs: Vec<(u8, usize, u32, Option<i32>)>) { self.funcs.push((ty, name, body, relocs)); }

    fn build(&self) -> Vec<u8> {
        let (mut wasm, mut ord) = (vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00], 0u32);
        let mut tsec = Vec::new();
        write_uleb128_u32(self.types.len() as u32, &mut tsec);
        for t in &self.types { tsec.extend_from_slice(t); }
        write_section(1, &tsec, &mut wasm); ord += 1;
        if !self.imp_globals.is_empty() {
            let mut isec = Vec::new();
            write_uleb128_u32(self.imp_globals.len() as u32, &mut isec);
            for &(m, n, mutb) in &self.imp_globals {
                write_str(m, &mut isec); write_str(n, &mut isec);
                isec.extend_from_slice(&[0x03, 0x7F, mutb]);
            }
            write_section(2, &isec, &mut wasm); ord += 1;
        }
        let mut fsec = Vec::new();
        write_uleb128_u32(self.funcs.len() as u32, &mut fsec);
        for (ty, _, _, _) in &self.funcs { write_uleb128_u32(*ty, &mut fsec); }
        write_section(3, &fsec, &mut wasm); ord += 1;
        if self.table_min > 0 {
            let mut tab = vec![0x01, 0x70, 0x00];
            write_uleb128_u32(self.table_min, &mut tab);
            write_section(4, &tab, &mut wasm); ord += 1;
        }
        if !self.globals.is_empty() {
            let mut gsec = Vec::new();
            write_uleb128_u32(self.globals.len() as u32, &mut gsec);
            for (mutb, init) in &self.globals {
                gsec.extend_from_slice(&[0x7F, *mutb]);
                gsec.extend_from_slice(init);
            }
            write_section(6, &gsec, &mut wasm); ord += 1;
        }
        let mut esec = Vec::new();
        write_uleb128_u32(self.exports.len() as u32, &mut esec);
        for &(name, kind, idx) in &self.exports {
            write_str(name, &mut esec); esec.push(kind); write_uleb128_u32(idx, &mut esec);
        }
        write_section(7, &esec, &mut wasm); ord += 1;
        if !self.active_elems.is_empty() {
            let mut el = Vec::new();
            write_uleb128_u32(self.active_elems.len() as u32, &mut el);
            for (off, funcs) in &self.active_elems {
                el.extend_from_slice(&[0x00, 0x41]);
                write_sleb128_i64(i64::from(*off), &mut el); el.push(0x0B);
                write_uleb128_u32(funcs.len() as u32, &mut el);
                for &f in funcs { write_uleb128_u32(f, &mut el); }
            }
            write_section(9, &el, &mut wasm); ord += 1;
        }
        let (code_ord, mut code, mut relocs) = (ord, Vec::new(), Vec::new());
        write_uleb128_u32(self.funcs.len() as u32, &mut code);
        for (_, _, body, local) in &self.funcs {
            write_uleb128_u32(body.len() as u32, &mut code);
            let base = code.len();
            code.extend_from_slice(body);
            for &(ty, off, sym, addend) in local { relocs.push((ty, (base + off) as u32, sym, addend)); }
        }
        write_section(10, &code, &mut wasm);
        let mut symtab = Vec::new();
        write_uleb128_u32((self.funcs.len() + self.global_syms.len()) as u32, &mut symtab);
        for (idx, (_, name, _, _)) in self.funcs.iter().enumerate() {
            symtab.push(0); write_uleb128_u32(0, &mut symtab);
            write_uleb128_u32(idx as u32, &mut symtab); write_str(name, &mut symtab);
        }
        for &(g_idx, name) in &self.global_syms {
            symtab.push(2); write_uleb128_u32(0, &mut symtab);
            write_uleb128_u32(g_idx, &mut symtab); write_str(name, &mut symtab);
        }
        let mut linking = vec![0x02, 0x08];
        write_uleb128_u32(symtab.len() as u32, &mut linking);
        linking.extend_from_slice(&symtab);
        write_custom_section("linking", &linking, &mut wasm);
        let mut rel = Vec::new();
        write_uleb128_u32(code_ord, &mut rel);
        write_uleb128_u32(relocs.len() as u32, &mut rel);
        for (ty, off, sym, addend) in relocs {
            rel.push(ty); write_uleb128_u32(off, &mut rel); write_uleb128_u32(sym, &mut rel);
            if let Some(a) = addend { write_sleb128_i64(i64::from(a), &mut rel); }
        }
        write_custom_section("reloc.CODE", &rel, &mut wasm);
        write_custom_section(SPLIT_POINTS_SECTION, self.splits.as_bytes(), &mut wasm);
        wasm
    }
}

fn call_body(tag: i64, tgts: &[u32], pad: usize) -> (Vec<u8>, Vec<(u8, usize, u32, Option<i32>)>) {
    let mut b = vec![0x00];
    b.resize(1 + pad, 0x01);
    b.push(0x41); write_sleb128_i64(tag, &mut b); b.push(0x1A);
    let mut r = Vec::new();
    for &t in tgts {
        b.push(0x10); r.push((0, b.len(), t, None));
        b.extend_from_slice(&encode_uleb128_u32_padded5(t));
    }
    b.push(0x0B);
    (b, r)
}

fn sized_leaf(tag: i64, total_bytes: usize) -> Vec<u8> {
    let mut tail = vec![0x41];
    write_sleb128_i64(tag, &mut tail);
    tail.extend_from_slice(&[0x1A, 0x0B]);
    let mut b = vec![0x00];
    b.resize(total_bytes - tail.len(), 0x01);
    b.extend_from_slice(&tail);
    assert_eq!(b.len(), total_bytes);
    b
}

fn i32_init(val: i64) -> Vec<u8> {
    let mut v = vec![0x41]; write_sleb128_i64(val, &mut v); v.push(0x0B); v
}

#[test]
fn demotes_stack_pointer_and_multivalue_block_helpers_and_drops_shared() {
    let mut b = WasmBuilder { table_min: 4, splits: "split_alpha\talpha\nsplit_beta\tbeta\n", ..Default::default() };
    // ty 0: ()->(), ty 1: (i64)->i64 (unused -> forces ty 2 remap to 1), ty 2: ()->(i32, i32)
    b.types = vec![vec![0x60, 0, 0], vec![0x60, 1, 0x7E, 1, 0x7E], vec![0x60, 0, 2, 0x7F, 0x7F]];
    // g0: unused i32 = 0 (forces g1 __stack_pointer remap to 0), g1: mut i32 = 1_048_576
    b.globals = vec![(0, i32_init(0)), (1, i32_init(1_048_576))];
    b.global_syms = vec![(1, "__stack_pointer")]; // sym 5 (funcs 0..5)

    for (tag, name, tgts) in [(0, "main_entry", &[1u32, 2][..]), (1, "split_alpha", &[3, 4]), (2, "split_beta", &[3, 4])] {
        let (body, rel) = call_body(tag, tgts, 0);
        b.add_fn(0, name, body, rel);
    }
    // 3: sp_helper uses both GlobalIndexLeb (7) and unrelocated global.get/set on g1
    let mut sp = vec![0x00, 0x23];
    let o_get = sp.len(); sp.extend_from_slice(&encode_uleb128_u32_padded5(1));
    sp.extend_from_slice(&[0x41, 0x10, 0x6B, 0x24]);
    let o_set = sp.len(); sp.extend_from_slice(&encode_uleb128_u32_padded5(1));
    sp.extend_from_slice(&[0x23, 0x01, 0x41, 0x10, 0x6A, 0x24, 0x01, 0x0B]);
    b.add_fn(0, "sp_helper", sp, vec![(7, o_get, 5, None), (7, o_set, 5, None)]);

    // 4: mv_helper uses both TypeIndexLeb (6) and unrelocated multi-value block (ty 2)
    let mut mv = vec![0x00, 0x02];
    let o_ty = mv.len(); mv.extend_from_slice(&encode_uleb128_u32_padded5(2));
    mv.extend_from_slice(&[0x41, 0x03, 0x41, 0x04, 0x0B, 0x1A, 0x1A, 0x02, 0x02, 0x41, 0x05, 0x41, 0x06, 0x0B, 0x1A, 0x1A, 0x0B]);
    b.add_fn(0, "mv_helper", mv, vec![(6, o_ty, 2, None)]);
    b.exports = vec![("main_entry", 0x00, 0)];

    let wasm = b.build();
    Validator::new().validate_all(&wasm).expect("valid fixture");
    let out = split_wasm_bytes(&wasm, true).expect("split succeeds");
    assert_eq!(out.manifest.shared, None);
    for chunk in &out.manifest.chunks {
        assert_eq!(chunk.imports, [MAIN_MODULE_NAME]);
        let m = inspect(&out.files[&chunk.file]);
        assert!(m.imports.contains(&(MAIN_IMPORT_MODULE.into(), "__stack_pointer".into())));
        assert!(has_defined_fn(&m, "sp_helper") && has_defined_fn(&m, "mv_helper"));
    }
}

#[test]
fn pins_shared_or_unknown_globals_and_indirect_calls_and_enforces_caller_budgets() {
    // g0: imported imm i32 (Unknown while slot 2 is Shared), g1: imm 2 (Shared slot),
    // g2: imm global.get g1 (transitive), g3: mut 1_048_576 (safe), g4: split guard global.
    let mut b = WasmBuilder { table_min: 4, splits: "split_alpha\talpha\nsplit_beta\tbeta\nsplit_gamma\tgamma\n", ..Default::default() };
    b.types = vec![vec![0x60, 0, 0]];
    b.imp_globals = vec![("env", "imp_slot", 0)];
    b.globals = vec![(0, i32_init(2)), (0, vec![0x23, 0x01, 0x0B]), (1, i32_init(1_048_576)), (0, i32_init(9))];
    b.active_elems = vec![(2, vec![4])]; // slot 2 -> shared_cb

    let (mb, mr) = call_body(0, &[1, 2, 3], 0);
    let mut tgts = vec![5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18];
    let (mut ab, mut ar) = call_body(1, &tgts, 0);
    ab.pop(); ab.push(0x41); ar.push((1, ab.len(), 4, None));
    ab.extend_from_slice(&encode_sleb128_i32_padded5(2)); ab.extend_from_slice(&[0x1A, 0x0B]);
    tgts.push(4);
    let (bb, br) = call_body(2, &tgts, 0);
    let (gb, gr) = call_body(3, &[13, 14, 15, 16], 0);
    b.add_fn(0, "main_entry", mb, mr); b.add_fn(0, "split_alpha", ab, ar);
    b.add_fn(0, "split_beta", bb, br); b.add_fn(0, "split_gamma", gb, gr);
    b.add_fn(0, "shared_cb", sized_leaf(4, 8), vec![]);
    for (i, (name, g)) in [("g_imp", 0u8), ("g_slot", 1), ("g_chain", 2)].into_iter().enumerate() {
        b.add_fn(0, name, vec![0x00, 0x41, (10 + i) as u8, 0x1A, 0x23, g, 0x1A, 0x0B], vec![]);
    }
    b.add_fn(0, "ci_fn", vec![0x00, 0x41, 0x02, 0x11, 0x00, 0x00, 0x0B], vec![]);
    for (i, (name, sz)) in [
        ("k2_48", 48usize), ("k2_64", 64), ("k2_65", 65), ("k2_80", 80),
        ("k3_28", 28), ("k3_32", 32), ("k3_33", 33), ("k3_40", 40),
    ].into_iter().enumerate() {
        b.add_fn(0, name, sized_leaf(20 + i as i64, sz), vec![]);
    }
    b.add_fn(0, "g_safe", vec![0x00, 0x41, 0x2A, 0x1A, 0x23, 0x03, 0x1A, 0x0B], vec![]);
    b.add_fn(0, "g_guard", vec![0x00, 0x41, 0x2B, 0x1A, 0x23, 0x04, 0x1A, 0x0B], vec![]);
    b.exports = vec![("main_entry", 0x00, 0), ("__rune_split_guard_test", 0x03, 4)];

    let out = split_wasm_bytes(&b.build(), true).expect("split succeeds");
    let shared_m = inspect(&out.files[&out.manifest.shared.as_ref().expect("shared").file]);
    let alpha_m = inspect(&out.files[&out.manifest.chunks.iter().find(|c| c.name == "alpha").unwrap().file]);
    for moved in ["k2_48", "k2_64", "k3_28", "k3_32", "g_safe"] {
        assert!(has_defined_fn(&alpha_m, moved) && !has_defined_fn(&shared_m, moved), "expected demoted: {moved}");
    }
    for kept in ["shared_cb", "g_imp", "g_slot", "g_chain", "g_guard", "ci_fn", "k2_65", "k2_80", "k3_33", "k3_40"] {
        assert!(has_defined_fn(&shared_m, kept) && !has_defined_fn(&alpha_m, kept), "expected kept: {kept}");
    }
}

#[test]
fn demotes_closed_dags_and_pins_overflow_budget_and_cycles() {
    let mut b = WasmBuilder { table_min: 4, splits: "split_alpha\talpha\nsplit_beta\tbeta\nsplit_gamma\tgamma\nsplit_delta\tdelta\n", ..Default::default() };
    b.types = vec![vec![0x60, 0, 0]];
    let specs: &[(&str, &[u32], usize)] = &[
        ("main_entry", &[1, 2, 3, 4], 0), ("split_alpha", &[5, 7, 9, 11, 13, 14], 0),
        ("split_beta", &[5, 7, 9, 11, 13, 14], 0), ("split_gamma", &[8, 10], 0), ("split_delta", &[8], 0),
        ("p_ok", &[6], 0), ("l_ok", &[], 0),         // 2-hop DAG (k=2) -> both demoted
        ("p_ovf", &[8], 0), ("l_ovf", &[], 0),       // union hits 4 chunks -> both pinned
        ("p_bud", &[10], 0), ("l_bud", &[], 35),     // l_bud = 40 B (> 32 B for k=3) -> both pinned
        ("cyc_a", &[12], 0), ("cyc_b", &[11], 0),    // 2-node cycle -> both pinned
        ("self_rec", &[13], 0),                      // self-loop -> pinned
        ("p_big", &[15], 61), ("l_down", &[], 0),    // p_big = 72 B (> 64 B) -> both pinned
    ];
    for (idx, &(name, tgts, pad)) in specs.iter().enumerate() {
        let (body, rel) = call_body(idx as i64, tgts, pad);
        b.add_fn(0, name, body, rel);
    }
    b.exports = vec![("main_entry", 0x00, 0)];

    let out = split_wasm_bytes(&b.build(), true).expect("split succeeds");
    let shared_m = inspect(&out.files[&out.manifest.shared.as_ref().expect("shared").file]);
    let kept_dag = ["p_ovf", "l_ovf", "p_bud", "l_bud", "cyc_a", "cyc_b", "self_rec", "p_big", "l_down"];
    for cname in ["alpha", "beta"] {
        let cm = inspect(&out.files[&out.manifest.chunks.iter().find(|c| c.name == cname).unwrap().file]);
        assert!(has_defined_fn(&cm, "p_ok") && has_defined_fn(&cm, "l_ok"), "{cname} missing p_ok/l_ok");
        assert!(cm.imports.iter().any(|(m, _)| m == SHARED_IMPORT_MODULE));
        for kept in kept_dag { assert!(!has_defined_fn(&cm, kept), "{cname} defined kept {kept}"); }
    }
    assert!(!has_defined_fn(&shared_m, "p_ok") && !has_defined_fn(&shared_m, "l_ok"));
    for kept in kept_dag { assert!(has_defined_fn(&shared_m, kept), "expected kept: {kept}"); }
}

#[test]
fn demotes_single_caller_up_to_128_bytes_and_pins_main_dead_and_i32_global_relocs() {
    let mut b = WasmBuilder { table_min: 2, splits: "chunk_a\talpha\n", ..Default::default() };
    b.types = vec![vec![0x60, 0, 0]];
    b.globals = vec![(0, i32_init(0))];
    b.global_syms = vec![(0, "g0")]; // sym 10 (funcs 0..10)
    let (mb, mr) = call_body(0, &[5], 0);
    let (ab, ar) = call_body(1, &[2, 3, 4, 8, 9], 0);
    let (mpb, mpr) = call_body(5, &[6], 0);
    let (dub, dur) = call_body(7, &[8], 0);
    b.add_fn(0, "main_entry", mb, mr); b.add_fn(0, "chunk_a", ab, ar);
    b.add_fn(0, "s_96", sized_leaf(2, 96), vec![]); b.add_fn(0, "s_128", sized_leaf(3, 128), vec![]);
    b.add_fn(0, "s_129", sized_leaf(4, 129), vec![]); b.add_fn(0, "main_p", mpb, mpr);
    b.add_fn(0, "main_l", sized_leaf(6, 8), vec![]); b.add_fn(0, "dead_u", dub, dur);
    b.add_fn(0, "dead_l", sized_leaf(8, 8), vec![]);
    b.add_fn(0, "g_i32", vec![0x00, 0x43, 0, 0, 0, 0, 0x1A, 0x0B], vec![]); // f32.const payload
    b.exports = vec![("main_entry", 0x00, 0)];
    let mut module = parse_wasm_module(&b.build()).expect("parse");
    module.bodies[9].relocs.push(BodyReloc {
        entry: RelocationEntry { ty: RelocationType::GlobalIndexI32, offset: 0, index: 10, addend: 0 },
        body_offset: 2,
    });

    let mut split_set = DenseBitSet::new();
    split_set.insert(1);
    let mut slots = [
        OwnerSlot::Main, OwnerSlot::Chunk(0),
        OwnerSlot::Shared, OwnerSlot::Shared, OwnerSlot::Shared, OwnerSlot::Shared,
        OwnerSlot::Shared, OwnerSlot::Shared, OwnerSlot::Shared, OwnerSlot::Shared,
    ];
    let mut shared = vec![2, 3, 4, 5, 6, 7, 8, 9];
    let mut func_off = vec![0usize, 1];
    let mut chunk_funcs = vec![1u32];
    demote_tiny_shared_leaves(&module, &split_set, &[0], &mut slots, &mut shared, &mut func_off, &mut chunk_funcs);

    assert_eq!(shared, [4, 5, 6, 7, 8, 9]);
    assert_eq!(chunk_funcs, [1, 2, 3]);
    assert!(slots[2] == OwnerSlot::Unassigned && slots[3] == OwnerSlot::Unassigned);
    assert!(slots[4] == OwnerSlot::Shared && slots[6] == OwnerSlot::Shared && slots[8] == OwnerSlot::Shared && slots[9] == OwnerSlot::Shared);
}

#[test]
fn pins_call_ref_return_call_ref_misplaced_reloc_and_decode_error() {
    let mut b = WasmBuilder { table_min: 2, splits: "split_alpha\talpha\nsplit_beta\tbeta\n", ..Default::default() };
    b.types = vec![vec![0x60, 0, 0], vec![0x60, 1, 0x7E, 1, 0x7E]];
    for (tag, name, tgts) in [(0, "main_entry", &[1u32, 2][..]), (1, "split_alpha", &[3, 4]), (2, "split_beta", &[3, 4])] {
        let (body, rel) = call_body(tag, tgts, 0);
        b.add_fn(0, name, body, rel);
    }
    b.add_fn(0, "cr_fn", vec![0x00, 0x41, 0x2C, 0x1A, 0x00, 0x14, 0x00, 0x0B], vec![]);  // unreachable; call_ref 0
    b.add_fn(0, "rcr_fn", vec![0x00, 0x41, 0x2D, 0x1A, 0x00, 0x15, 0x00, 0x0B], vec![]); // unreachable; return_call_ref 0
    b.exports = vec![("main_entry", 0x00, 0)];
    let wasm = b.build();
    Validator::new().validate_all(&wasm).expect("valid call_ref fixture");
    let out = split_wasm_bytes(&wasm, true).expect("split succeeds");
    let shared_m = inspect(&out.files[&out.manifest.shared.as_ref().expect("shared").file]);
    for name in ["cr_fn", "rcr_fn"] { assert!(has_defined_fn(&shared_m, name), "expected kept: {name}"); }
    for cname in ["alpha", "beta"] {
        let cm = inspect(&out.files[&out.manifest.chunks.iter().find(|c| c.name == cname).unwrap().file]);
        assert!(cm.imports.iter().any(|(m, _)| m == SHARED_IMPORT_MODULE));
        for name in ["cr_fn", "rcr_fn"] { assert!(!has_defined_fn(&cm, name), "{cname} defined {name}"); }
    }

    // Direct check: TypeIndexLeb after interior 0x02 payload byte in f32.const and truncated op stream stay pinned.
    let mut d = WasmBuilder { table_min: 2, splits: "chunk_a\talpha\n", ..Default::default() };
    d.types = vec![vec![0x60, 0, 0]];
    let (mb, mr) = call_body(0, &[1], 0);
    let (ab, ar) = call_body(1, &[2, 3], 0);
    d.add_fn(0, "main_entry", mb, mr); d.add_fn(0, "chunk_a", ab, ar);
    d.add_fn(0, "bad_reloc", vec![0x00, 0x43, 0x02, 0, 0, 0, 0x1A, 0x0B], vec![]);
    d.add_fn(0, "bad_decode", sized_leaf(3, 8), vec![]);
    d.exports = vec![("main_entry", 0x00, 0)];
    let dwasm = d.build();
    Validator::new().validate_all(&dwasm).expect("valid direct fixture");
    let mut module = parse_wasm_module(&dwasm).expect("parse");
    module.bodies[2].relocs.push(BodyReloc {
        entry: RelocationEntry { ty: RelocationType::TypeIndexLeb, offset: 0, index: 0, addend: 0 },
        body_offset: 3, // preceded by 0x02 payload byte inside f32.const, not a `block` opcode
    });
    let op_start = module.bodies[3].ops_start;
    module.raw[op_start] = 0x10;
    module.bodies[3].body_range.end = op_start + 1;
    let mut split_set = DenseBitSet::new(); split_set.insert(1);
    let mut slots = [OwnerSlot::Main, OwnerSlot::Chunk(0), OwnerSlot::Shared, OwnerSlot::Shared];
    let (mut shared, mut func_off, mut chunk_funcs) = (vec![2u32, 3], vec![0usize, 1], vec![1u32]);
    demote_tiny_shared_leaves(&module, &split_set, &[0], &mut slots, &mut shared, &mut func_off, &mut chunk_funcs);
    assert_eq!(shared, [2, 3]);
    assert_eq!(chunk_funcs, [1]);
}
