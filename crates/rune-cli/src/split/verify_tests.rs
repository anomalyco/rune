//! Regression tests for orphan active data reloc closure, `ElementItems::Expressions`
//! `ref.null` slot preservation, and `--finalize-manifest` cross-module verification.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use wasmparser::{Operator, Parser, Payload, Validator};

use crate::split::abi::{MAIN_IMPORT_MODULE, SHARED_IMPORT_MODULE, SPLIT_POINTS_SECTION};
use crate::split::graph::build_split_plan;
use crate::split::manifest::finalize_manifest_dir;
use crate::split::patch::{
    encode_sleb128_i32_padded5, encode_uleb128_u32_padded5, write_custom_section, write_section,
    write_sleb128_i64, write_str, write_uleb128_u32,
};
use crate::split::plan::PlannedElemTarget;
use crate::split::reloc::{ParsedElemItem, parse_wasm_module};
use crate::split::verify::verify_split_module_set;
use crate::split::{split_wasm_bytes, split_wasm_file};

const WASM_HEADER: [u8; 8] = [0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];

struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "rune_split_verify_{tag}_{}_{}",
            std::process::id(),
            id
        ));
        fs::remove_dir_all(&path).ok();
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }
    fn path(&self) -> &std::path::Path {
        &self.0
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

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

fn push_func_sym(symtab: &mut Vec<Vec<u8>>, flags: u32, index: u32, name: Option<&str>) {
    let mut s = Vec::new();
    s.push(0); // SYMTAB_FUNCTION
    write_uleb128_u32(flags, &mut s);
    write_uleb128_u32(index, &mut s);
    if let Some(n) = name {
        write_str(n, &mut s);
    }
    symtab.push(s);
}

fn push_data_sym(symtab: &mut Vec<Vec<u8>>, name: &str, seg: u32, off: u32, size: u32) {
    let mut s = Vec::new();
    s.push(1); // SYMTAB_DATA
    write_uleb128_u32(0, &mut s);
    write_str(name, &mut s);
    write_uleb128_u32(seg, &mut s);
    write_uleb128_u32(off, &mut s);
    write_uleb128_u32(size, &mut s);
    symtab.push(s);
}

fn write_linking_section(symtab: &[Vec<u8>], wasm: &mut Vec<u8>) {
    let mut sub = Vec::new();
    write_uleb128_u32(symtab.len() as u32, &mut sub);
    for entry in symtab {
        sub.extend_from_slice(entry);
    }
    let mut linking = Vec::new();
    write_uleb128_u32(2, &mut linking);
    linking.push(8); // WASM_SYMBOL_TABLE
    write_uleb128_u32(sub.len() as u32, &mut linking);
    linking.extend_from_slice(&sub);
    write_custom_section("linking", &linking, wasm);
}

fn read_first_i32_const_in_defined_func(wasm: &[u8], def_idx: usize) -> i32 {
    let mut seen = 0usize;
    for payload in Parser::new(0).parse_all(wasm) {
        if let Payload::CodeSectionEntry(body) = payload.expect("parse wasm") {
            if seen == def_idx {
                for op in body.get_operators_reader().expect("ops") {
                    if let Operator::I32Const { value } = op.expect("op") {
                        return value;
                    }
                }
                panic!("no i32.const in defined func {def_idx}");
            }
            seen += 1;
        }
    }
    panic!("defined func {def_idx} not found");
}

#[test]
fn orphan_active_data_relocs_promote_transitive_targets_to_main() {
    let mut wasm = Vec::from(WASM_HEADER);
    let mut sec_ord = 0u32;

    // Type 0: () -> i32
    write_section(1, &[0x01, 0x60, 0x00, 0x01, 0x7F], &mut wasm);
    sec_ord += 1;

    // Import 0: env::host_cb () -> i32 (only referenced by orphan active data FunctionIndexI32)
    let mut sec_imp = Vec::new();
    write_uleb128_u32(1, &mut sec_imp);
    write_str("env", &mut sec_imp);
    write_str("host_cb", &mut sec_imp);
    sec_imp.extend_from_slice(&[0x00, 0x00]);
    write_section(2, &sec_imp, &mut wasm);
    sec_ord += 1;

    // Defined funcs (1..=7):
    // 1: main_entry () -> i32       (exported, calls split_alpha)
    // 2: split_alpha () -> i32      (split point for "alpha", calls alpha_only, reads alpha_data & alpha_target_data)
    // 3: alpha_only () -> i32       (must remain in chunk "alpha")
    // 4: unassigned_fn () -> i32    (only referenced by orphan_data FunctionIndexI32/FunctionOffsetI32; calls 5)
    // 5: transitive_fn () -> i32    (only called by 4; reads transitive_data)
    // 6: alpha_cb () -> i32         (Table(0) slot 1; referenced by alpha_data AND orphan_data TableIndexI32; calls 7)
    // 7: alpha_cb_dep () -> i32     (only called by 6)
    write_section(3, &[0x07, 0, 0, 0, 0, 0, 0, 0], &mut wasm);
    sec_ord += 1;

    // Table 0: funcref initial=2 (slot 1 = alpha_cb)
    write_section(4, &[0x01, 0x70, 0x00, 0x02], &mut wasm);
    sec_ord += 1;
    // Memory 0: initial=1
    write_section(5, &[0x01, 0x00, 0x01], &mut wasm);
    sec_ord += 1;

    // Export main_entry (1)
    let mut sec_exp = Vec::new();
    write_uleb128_u32(1, &mut sec_exp);
    write_str("main_entry", &mut sec_exp);
    sec_exp.extend_from_slice(&[0x00, 0x01]);
    write_section(7, &sec_exp, &mut wasm);
    sec_ord += 1;

    // Active element segment: table 0, offset 1 -> [alpha_cb(6)]
    write_section(9, &[0x01, 0x00, 0x41, 0x01, 0x0B, 0x01, 0x06], &mut wasm);
    sec_ord += 1;

    // Symbols:
    // 0..=7: funcs 0..=7
    // 8: alpha_data (seg 0), 9: alpha_target_data (seg 1), 10: transitive_data (seg 2), 11: orphan_data (seg 3)
    let (sym_alpha_data, sym_alpha_target, sym_trans_data) = (8u32, 9, 10);

    let code_ord = sec_ord;
    let mut sec_code = Vec::new();
    let mut code_relocs = Vec::new();
    write_uleb128_u32(7, &mut sec_code);

    // 1: main_entry -> call split_alpha(2)
    {
        let mut b = vec![0x00, 0x10];
        let o = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(2));
        b.push(0x0B);
        push_body(&mut sec_code, &mut code_relocs, &b, &[(0, o, 2, None)]);
    }
    // 2: split_alpha -> call alpha_only(3) + load(alpha_data) + load(alpha_target_data)
    {
        let mut b = vec![0x00, 0x10];
        let o_call = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(3));
        b.push(0x41);
        let o_d0 = b.len();
        b.extend_from_slice(&encode_sleb128_i32_padded5(1024));
        b.extend_from_slice(&[0x28, 0x02, 0x00, 0x6A, 0x41]);
        let o_d1 = b.len();
        b.extend_from_slice(&encode_sleb128_i32_padded5(1056));
        b.extend_from_slice(&[0x28, 0x02, 0x00, 0x6A, 0x0B]);
        push_body(
            &mut sec_code,
            &mut code_relocs,
            &b,
            &[(0, o_call, 3, None), (4, o_d0, sym_alpha_data, Some(0)), (4, o_d1, sym_alpha_target, Some(0))],
        );
    }
    // 3: alpha_only -> 11
    push_body(&mut sec_code, &mut code_relocs, &[0x00, 0x41, 11, 0x0B], &[]);
    // 4: unassigned_fn -> call transitive_fn(5)
    {
        let mut b = vec![0x00, 0x10];
        let o = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(5));
        b.push(0x0B);
        push_body(&mut sec_code, &mut code_relocs, &b, &[(0, o, 5, None)]);
    }
    // 5: transitive_fn -> load(transitive_data)
    {
        let mut b = vec![0x00, 0x41];
        let o = b.len();
        b.extend_from_slice(&encode_sleb128_i32_padded5(1088));
        b.extend_from_slice(&[0x28, 0x02, 0x00, 0x0B]);
        push_body(&mut sec_code, &mut code_relocs, &b, &[(4, o, sym_trans_data, Some(0))]);
    }
    // 6: alpha_cb -> call alpha_cb_dep(7)
    {
        let mut b = vec![0x00, 0x10];
        let o = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(7));
        b.push(0x0B);
        push_body(&mut sec_code, &mut code_relocs, &b, &[(0, o, 7, None)]);
    }
    // 7: alpha_cb_dep -> 77
    push_body(&mut sec_code, &mut code_relocs, &[0x00, 0x41, 77, 0x0B], &[]);
    write_section(10, &sec_code, &mut wasm);
    sec_ord += 1;

    // Data section: 4 active segments
    let data_ord = sec_ord;
    let mut sec_data = Vec::new();
    write_uleb128_u32(4, &mut sec_data);
    let mut push_active_seg = |addr: i64, bytes: &[u8]| -> u32 {
        sec_data.push(0x00);
        sec_data.push(0x41);
        write_sleb128_i64(addr, &mut sec_data);
        sec_data.push(0x0B);
        write_uleb128_u32(bytes.len() as u32, &mut sec_data);
        let base = sec_data.len() as u32;
        sec_data.extend_from_slice(bytes);
        base
    };
    let s0 = push_active_seg(1024, &1u32.to_le_bytes()); // alpha_data
    let _s1 = push_active_seg(1056, &0xCAFE_BABEu32.to_le_bytes()); // alpha_target_data
    let _s2 = push_active_seg(1088, &0x1234_5678u32.to_le_bytes()); // transitive_data
    let s3 = push_active_seg(1120, &[0u8; 24]); // orphan_data (6 x 4-byte relocs)
    write_section(11, &sec_data, &mut wasm);

    let mut symtab = Vec::new();
    push_func_sym(&mut symtab, 0x10, 0, None); // UNDEFINED (import name from ImportSection)
    push_func_sym(&mut symtab, 0, 1, Some("main_entry"));
    push_func_sym(&mut symtab, 0, 2, Some("split_alpha"));
    push_func_sym(&mut symtab, 0, 3, Some("alpha_only"));
    push_func_sym(&mut symtab, 0, 4, Some("unassigned_fn"));
    push_func_sym(&mut symtab, 0, 5, Some("transitive_fn"));
    push_func_sym(&mut symtab, 0, 6, Some("alpha_cb"));
    push_func_sym(&mut symtab, 0, 7, Some("alpha_cb_dep"));
    push_data_sym(&mut symtab, "alpha_data", 0, 0, 4);
    push_data_sym(&mut symtab, "alpha_target_data", 1, 0, 4);
    push_data_sym(&mut symtab, "transitive_data", 2, 0, 4);
    push_data_sym(&mut symtab, "orphan_data", 3, 0, 24);
    write_linking_section(&symtab, &mut wasm);

    // reloc.DATA:
    //   alpha_data+0: TableIndexI32 (2) -> alpha_cb (sym 6)
    //   orphan_data+0:  FunctionIndexI32 (26) -> unassigned_fn (sym 4)
    //   orphan_data+4:  FunctionOffsetI32 (8) -> unassigned_fn (sym 4), addend 0
    //   orphan_data+8:  FunctionIndexI32 (26) -> host_cb (sym 0)
    //   orphan_data+12: FunctionIndexI32 (26) -> split_alpha (sym 2) (split point!)
    //   orphan_data+16: TableIndexI32 (2) -> alpha_cb (sym 6)
    //   orphan_data+20: MemoryAddrI32 (5) -> alpha_target_data (sym 9), addend 0
    let data_relocs = vec![
        (2, s0, 6, None),
        (26, s3, 4, None),
        (8, s3 + 4, 4, Some(0)),
        (26, s3 + 8, 0, None),
        (26, s3 + 12, 2, None),
        (2, s3 + 16, 6, None),
        (5, s3 + 20, sym_alpha_target, Some(0)),
    ];
    write_custom_section("reloc.CODE", &encode_reloc_section(code_ord, &code_relocs), &mut wasm);
    write_custom_section("reloc.DATA", &encode_reloc_section(data_ord, &data_relocs), &mut wasm);
    write_custom_section(SPLIT_POINTS_SECTION, b"split_alpha\talpha\n", &mut wasm);

    Validator::new().validate_all(&wasm).expect("valid fixture wasm");

    let parsed = parse_wasm_module(&wasm).expect("parse fixture");
    let plan = build_split_plan(&parsed).expect("build split plan");
    let alpha = plan.chunks.iter().find(|c| c.name == "alpha").expect("alpha chunk");

    // Transitive reloc closure of orphan active data must be promoted to `main`.
    for f in [1u32, 4, 5, 6, 7] {
        assert!(plan.main.defined_funcs.contains(&f), "func {f} must be owned by main");
        assert!(!alpha.defined_funcs.contains(&f), "func {f} must not remain in alpha");
    }
    // Split point stays in `alpha` with a trampoline in `main`; unrelated `alpha_only` stays in `alpha`.
    assert!(alpha.defined_funcs.contains(&2));
    assert!(alpha.defined_funcs.contains(&3));
    assert!(!plan.main.defined_funcs.contains(&2));
    assert!(!plan.main.defined_funcs.contains(&3));
    assert!(plan.main.trampolines.iter().any(|&(f, _)| f == 2));
    assert!(plan.main.imported_funcs.iter().any(|imp| imp.input_func_idx == 0));

    // Data segments: orphan_data (3), alpha_target_data (1), transitive_data (2) in main; alpha_data (0) in alpha.
    for d in [1u32, 2, 3] {
        assert!(plan.main.data_segments.contains(&d), "data {d} must be owned by main");
        assert!(!alpha.data_segments.contains(&d), "data {d} must not remain in alpha");
    }
    assert!(alpha.data_segments.contains(&0));

    // `alpha_cb` (slot 1) is now initialized by `main`, not `alpha`.
    assert_eq!(plan.main.active_elements, vec![(1, PlannedElemTarget::Func(6))]);
    assert!(!alpha.active_elements.iter().any(|&(slot, _)| slot == 1));

    // Full split emission + cross-module verification must succeed cleanly.
    let out = split_wasm_bytes(&wasm, false).expect("split orphan active data module");
    let alpha_meta = &out.manifest.chunks[0];
    verify_split_module_set(
        &out.files[&out.manifest.main.file],
        None,
        &[(alpha_meta.name.as_str(), out.files[&alpha_meta.file].as_slice(), alpha_meta.split_points.as_slice())],
    )
    .expect("cross-module verification must pass");
}

#[test]
fn element_items_expressions_preserves_ref_null_slot_offsets_and_overwrites() {
    let mut wasm = Vec::from(WASM_HEADER);
    let mut sec_ord = 0u32;

    // Type 0: () -> i32
    write_section(1, &[0x01, 0x60, 0x00, 0x01, 0x7F], &mut wasm);
    sec_ord += 1;

    // Defined funcs (0..=4):
    // 0: main_entry () -> i32     (loads main_cb slot + calls split_alpha)
    // 1: main_cb () -> i32        (table slot 2 after a ref.null at slot 1)
    // 2: split_alpha () -> i32    (split point "alpha"; loads alpha_cb slot)
    // 3: alpha_cb () -> i32       (table slot 4 after a ref.null at slot 3)
    // 4: overwritten_cb () -> i32 (table slot 5, overwritten by second segment's ref.null!)
    write_section(3, &[0x05, 0, 0, 0, 0, 0], &mut wasm);
    sec_ord += 1;

    // Table 0: funcref initial=6 (slots 0..=5)
    write_section(4, &[0x01, 0x70, 0x00, 0x06], &mut wasm);
    sec_ord += 1;

    // Export main_entry (0)
    let mut sec_exp = Vec::new();
    write_uleb128_u32(1, &mut sec_exp);
    write_str("main_entry", &mut sec_exp);
    sec_exp.extend_from_slice(&[0x00, 0x00]);
    write_section(7, &sec_exp, &mut wasm);
    sec_ord += 1;

    // Element section using `ElementItems::Expressions` (segment flags = 0x04: active table 0, exprs):
    //   seg 0 at offset 1: [ref.null func, ref.func 1, ref.null func, ref.func 3, ref.func 4]
    //   seg 1 at offset 5: [ref.null func] (overwrites slot 5 with null)
    let mut sec_elem = Vec::new();
    write_uleb128_u32(2, &mut sec_elem);
    // seg 0
    sec_elem.extend_from_slice(&[0x04, 0x41, 0x01, 0x0B, 0x05]);
    sec_elem.extend_from_slice(&[0xD0, 0x70, 0x0B]); // slot 1: ref.null func
    sec_elem.extend_from_slice(&[0xD2, 0x01, 0x0B]); // slot 2: ref.func 1 (main_cb)
    sec_elem.extend_from_slice(&[0xD0, 0x70, 0x0B]); // slot 3: ref.null func
    sec_elem.extend_from_slice(&[0xD2, 0x03, 0x0B]); // slot 4: ref.func 3 (alpha_cb)
    sec_elem.extend_from_slice(&[0xD2, 0x04, 0x0B]); // slot 5: ref.func 4 (overwritten_cb)
    // seg 1
    sec_elem.extend_from_slice(&[0x04, 0x41, 0x05, 0x0B, 0x01]);
    sec_elem.extend_from_slice(&[0xD0, 0x70, 0x0B]); // slot 5: ref.null func
    write_section(9, &sec_elem, &mut wasm);
    sec_ord += 1;

    let code_ord = sec_ord;
    let mut sec_code = Vec::new();
    let mut code_relocs = Vec::new();
    write_uleb128_u32(5, &mut sec_code);

    // 0: main_entry -> (i32.const slot(main_cb)) + call split_alpha(2)
    {
        let mut b = vec![0x00, 0x41];
        let o_tab = b.len();
        b.extend_from_slice(&encode_sleb128_i32_padded5(2));
        b.push(0x10);
        let o_call = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(2));
        b.extend_from_slice(&[0x6A, 0x0B]);
        push_body(&mut sec_code, &mut code_relocs, &b, &[(1, o_tab, 1, None), (0, o_call, 2, None)]);
    }
    // 1: main_cb -> 10
    push_body(&mut sec_code, &mut code_relocs, &[0x00, 0x41, 10, 0x0B], &[]);
    // 2: split_alpha -> i32.const slot(alpha_cb)
    {
        let mut b = vec![0x00, 0x41];
        let o_tab = b.len();
        b.extend_from_slice(&encode_sleb128_i32_padded5(4));
        b.push(0x0B);
        push_body(&mut sec_code, &mut code_relocs, &b, &[(1, o_tab, 3, None)]);
    }
    // 3: alpha_cb -> 30
    push_body(&mut sec_code, &mut code_relocs, &[0x00, 0x41, 30, 0x0B], &[]);
    // 4: overwritten_cb -> 40
    push_body(&mut sec_code, &mut code_relocs, &[0x00, 0x41, 40, 0x0B], &[]);
    write_section(10, &sec_code, &mut wasm);

    let mut symtab = Vec::new();
    push_func_sym(&mut symtab, 0, 0, Some("main_entry"));
    push_func_sym(&mut symtab, 0, 1, Some("main_cb"));
    push_func_sym(&mut symtab, 0, 2, Some("split_alpha"));
    push_func_sym(&mut symtab, 0, 3, Some("alpha_cb"));
    push_func_sym(&mut symtab, 0, 4, Some("overwritten_cb"));
    write_linking_section(&symtab, &mut wasm);
    write_custom_section("reloc.CODE", &encode_reloc_section(code_ord, &code_relocs), &mut wasm);
    write_custom_section(SPLIT_POINTS_SECTION, b"split_alpha\talpha\n", &mut wasm);

    Validator::new().validate_all(&wasm).expect("valid expression-elements wasm");

    let parsed = parse_wasm_module(&wasm).expect("parse expression-elements wasm");
    assert_eq!(
        parsed.elements[0].funcs,
        vec![
            ParsedElemItem::Null,
            ParsedElemItem::Func(1),
            ParsedElemItem::Null,
            ParsedElemItem::Func(3),
            ParsedElemItem::Func(4),
        ]
    );
    assert_eq!(parsed.elements[1].funcs, vec![ParsedElemItem::Null]);

    let plan = build_split_plan(&parsed).expect("build split plan");
    let alpha = plan.chunks.iter().find(|c| c.name == "alpha").expect("alpha chunk");
    assert_eq!(plan.main.active_elements, vec![(2, PlannedElemTarget::Func(1))]);
    assert_eq!(plan.main.all_table_slots.get(1), Some(2));
    assert_eq!(plan.main.all_table_slots.get(3), Some(4));
    assert_eq!(plan.main.all_table_slots.get(4), None, "slot 5 overwritten by ref.null must be absent");
    assert!(!plan.main.defined_funcs.contains(&4), "overwritten_cb must not be treated as orphan active table entry");
    assert!(alpha.active_elements.contains(&(4, PlannedElemTarget::Func(3))));
    assert!(plan.dispatch_slots[&2] >= 6);

    let out = split_wasm_bytes(&wasm, false).expect("split expression-elements wasm");
    let main_idx_map: BTreeMap<u32, usize> =
        plan.main.defined_funcs.iter().enumerate().map(|(i, &f)| (f, i)).collect();
    let alpha_idx_map: BTreeMap<u32, usize> =
        alpha.defined_funcs.iter().enumerate().map(|(i, &f)| (f, i)).collect();
    assert_eq!(
        read_first_i32_const_in_defined_func(&out.files["main.wasm"], main_idx_map[&0]),
        2,
        "main_entry TableIndexSleb must resolve to unshifted slot 2"
    );
    assert_eq!(
        read_first_i32_const_in_defined_func(&out.files[&out.manifest.chunks[0].file], alpha_idx_map[&2]),
        4,
        "split_alpha TableIndexSleb must resolve to unshifted slot 4"
    );
}

fn build_minimal_module(
    types: &[&[u8]],
    imports: &[(&str, &str, &[u8])],
    def_func_types: &[u32],
    table_initial: Option<u32>,
    exports: &[(&str, u8, u32)],
    active_elems: &[(u32, &[Option<u32>])],
    bodies: &[&[u8]],
) -> Vec<u8> {
    let mut wasm = Vec::from(WASM_HEADER);
    if !types.is_empty() {
        let mut s = Vec::new();
        write_uleb128_u32(types.len() as u32, &mut s);
        for t in types {
            s.extend_from_slice(t);
        }
        write_section(1, &s, &mut wasm);
    }
    if !imports.is_empty() {
        let mut s = Vec::new();
        write_uleb128_u32(imports.len() as u32, &mut s);
        for &(m, n, desc) in imports {
            write_str(m, &mut s);
            write_str(n, &mut s);
            s.extend_from_slice(desc);
        }
        write_section(2, &s, &mut wasm);
    }
    if !def_func_types.is_empty() {
        let mut s = Vec::new();
        write_uleb128_u32(def_func_types.len() as u32, &mut s);
        for &ty in def_func_types {
            write_uleb128_u32(ty, &mut s);
        }
        write_section(3, &s, &mut wasm);
    }
    if let Some(init) = table_initial {
        let mut s = Vec::new();
        write_uleb128_u32(1, &mut s);
        s.extend_from_slice(&[0x70, 0x00]);
        write_uleb128_u32(init, &mut s);
        write_section(4, &s, &mut wasm);
    }
    if !exports.is_empty() {
        let mut s = Vec::new();
        write_uleb128_u32(exports.len() as u32, &mut s);
        for &(name, kind, idx) in exports {
            write_str(name, &mut s);
            s.push(kind);
            write_uleb128_u32(idx, &mut s);
        }
        write_section(7, &s, &mut wasm);
    }
    if !active_elems.is_empty() {
        let mut s = Vec::new();
        write_uleb128_u32(active_elems.len() as u32, &mut s);
        for &(offset, items) in active_elems {
            s.push(0x04); // active table 0, expressions
            s.push(0x41);
            write_sleb128_i64(offset as i64, &mut s);
            s.push(0x0B);
            write_uleb128_u32(items.len() as u32, &mut s);
            for item in items {
                match item {
                    Some(f) => {
                        s.push(0xD2);
                        write_uleb128_u32(*f, &mut s);
                        s.push(0x0B);
                    }
                    None => s.extend_from_slice(&[0xD0, 0x70, 0x0B]),
                }
            }
        }
        write_section(9, &s, &mut wasm);
    }
    if !bodies.is_empty() {
        let mut s = Vec::new();
        write_uleb128_u32(bodies.len() as u32, &mut s);
        for body in bodies {
            write_uleb128_u32(body.len() as u32, &mut s);
            s.extend_from_slice(body);
        }
        write_section(10, &s, &mut wasm);
    }
    Validator::new().validate_all(&wasm).expect("valid synthetic wasm");
    wasm
}

#[test]
fn verify_split_module_set_catches_linkage_drift_and_table_collisions() {
    let ty_void_i32 = &[0x60, 0x00, 0x01, 0x7F][..];
    let ty_i32_i32 = &[0x60, 0x01, 0x7F, 0x01, 0x7F][..];
    let body_const_1 = &[0x00, 0x41, 0x01, 0x0B][..];
    let body_id = &[0x00, 0x20, 0x00, 0x0B][..];

    // Valid baseline: main exports `_m0` (()->i32) and table initial=4 with [Some(0), None] at offset 1.
    // shared imports `m::_m0`, exports `_s0` (()->i32), populates slot 2 (which main left as ref.null!).
    // alpha imports `m::_m0`, `h::_s0`, `m::__indirect_function_table`, exports `split_alpha`, populates slot 3.
    let main_ok = build_minimal_module(
        &[ty_void_i32],
        &[],
        &[0],
        Some(4),
        &[("_m0", 0x00, 0), ("__indirect_function_table", 0x01, 0)],
        &[(1, &[Some(0), None])],
        &[body_const_1],
    );
    let shared_ok = build_minimal_module(
        &[ty_void_i32],
        &[(MAIN_IMPORT_MODULE, "_m0", &[0x00, 0x00]), (MAIN_IMPORT_MODULE, "__indirect_function_table", &[0x01, 0x70, 0x00, 0x04])],
        &[0],
        None,
        &[("_s0", 0x00, 1)],
        &[(2, &[Some(1)])],
        &[body_const_1],
    );
    let alpha_ok = build_minimal_module(
        &[ty_void_i32],
        &[
            (MAIN_IMPORT_MODULE, "_m0", &[0x00, 0x00]),
            (SHARED_IMPORT_MODULE, "_s0", &[0x00, 0x00]),
            (MAIN_IMPORT_MODULE, "__indirect_function_table", &[0x01, 0x70, 0x00, 0x04]),
        ],
        &[0],
        None,
        &[("split_alpha", 0x00, 2)],
        &[(3, &[Some(2)])],
        &[body_const_1],
    );
    let sp = vec!["split_alpha".to_string()];

    // Baseline succeeds (including `main`'s `ref.null` at slot 2 being populated by `shared`).
    verify_split_module_set(&main_ok, Some(&shared_ok), &[("alpha", &alpha_ok, &sp)])
        .expect("valid post-opt module set must pass");

    // 1. Missing `main` export `_m0`.
    let main_missing_exp = build_minimal_module(
        &[ty_void_i32],
        &[],
        &[0],
        Some(4),
        &[("__indirect_function_table", 0x01, 0)],
        &[(1, &[Some(0)])],
        &[body_const_1],
    );
    let err = verify_split_module_set(&main_missing_exp, Some(&shared_ok), &[("alpha", &alpha_ok, &sp)]).unwrap_err();
    assert!(err.message.contains("_m0") && err.message.contains("missing"), "unexpected: {}", err.message);

    // 2. Signature mismatch on `main` export `_m0` ((i32)->i32 instead of ()->i32).
    let main_bad_sig = build_minimal_module(
        &[ty_i32_i32],
        &[],
        &[0],
        Some(4),
        &[("_m0", 0x00, 0), ("__indirect_function_table", 0x01, 0)],
        &[(1, &[Some(0)])],
        &[body_id],
    );
    let err = verify_split_module_set(&main_bad_sig, Some(&shared_ok), &[("alpha", &alpha_ok, &sp)]).unwrap_err();
    assert!(err.message.contains("_m0") && err.message.contains("does not match"), "unexpected: {}", err.message);

    // 3. Missing `shared` export `_s0` (or missing `shared` altogether).
    let err = verify_split_module_set(&main_ok, None, &[("alpha", &alpha_ok, &sp)]).unwrap_err();
    assert!(err.message.contains("_s0") && err.message.contains("shared"), "unexpected: {}", err.message);

    // 4. Missing declared `split_points` export on chunk.
    let err = verify_split_module_set(&main_ok, Some(&shared_ok), &[("alpha", &alpha_ok, &["missing_entry".into()])]).unwrap_err();
    assert!(err.message.contains("missing_entry"), "unexpected: {}", err.message);

    // 5. Active Table(0) non-null collision between `main` (slot 1) and `alpha` (slot 1).
    let alpha_collides = build_minimal_module(
        &[ty_void_i32],
        &[
            (MAIN_IMPORT_MODULE, "_m0", &[0x00, 0x00]),
            (SHARED_IMPORT_MODULE, "_s0", &[0x00, 0x00]),
            (MAIN_IMPORT_MODULE, "__indirect_function_table", &[0x01, 0x70, 0x00, 0x04]),
        ],
        &[0],
        None,
        &[("split_alpha", 0x00, 2)],
        &[(1, &[Some(2)])],
        &[body_const_1],
    );
    let err = verify_split_module_set(&main_ok, Some(&shared_ok), &[("alpha", &alpha_collides, &sp)]).unwrap_err();
    assert!(err.message.contains("slot 1") && err.message.contains("collides"), "unexpected: {}", err.message);

    // 6. Active Table(0) `ref.null` overwrite of `main`'s live slot 1 by `alpha`.
    let alpha_null_clobber = build_minimal_module(
        &[ty_void_i32],
        &[
            (MAIN_IMPORT_MODULE, "_m0", &[0x00, 0x00]),
            (SHARED_IMPORT_MODULE, "_s0", &[0x00, 0x00]),
            (MAIN_IMPORT_MODULE, "__indirect_function_table", &[0x01, 0x70, 0x00, 0x04]),
        ],
        &[0],
        None,
        &[("split_alpha", 0x00, 2)],
        &[(1, &[None])],
        &[body_const_1],
    );
    let err = verify_split_module_set(&main_ok, Some(&shared_ok), &[("alpha", &alpha_null_clobber, &sp)]).unwrap_err();
    assert!(err.message.contains("slot 1") && err.message.contains("collides"), "unexpected: {}", err.message);

    // 7. Out-of-bounds active Table(0) slot (>= main table initial size 4).
    let alpha_oob = build_minimal_module(
        &[ty_void_i32],
        &[
            (MAIN_IMPORT_MODULE, "_m0", &[0x00, 0x00]),
            (SHARED_IMPORT_MODULE, "_s0", &[0x00, 0x00]),
            (MAIN_IMPORT_MODULE, "__indirect_function_table", &[0x01, 0x70, 0x00, 0x04]),
        ],
        &[0],
        None,
        &[("split_alpha", 0x00, 2)],
        &[(4, &[Some(2)])],
        &[body_const_1],
    );
    let err = verify_split_module_set(&main_ok, Some(&shared_ok), &[("alpha", &alpha_oob, &sp)]).unwrap_err();
    assert!(err.message.contains("slot 4") && err.message.contains("initial size 4"), "unexpected: {}", err.message);

    // 8. `shared` is lazy-loaded and can instantiate after an independent chunk; a `shared`
    // `ref.null` write at slot 3 must collide with `alpha`'s live write at slot 3.
    let shared_null_slot3 = build_minimal_module(
        &[ty_void_i32],
        &[(MAIN_IMPORT_MODULE, "_m0", &[0x00, 0x00]), (MAIN_IMPORT_MODULE, "__indirect_function_table", &[0x01, 0x70, 0x00, 0x04])],
        &[0],
        None,
        &[("_s0", 0x00, 1)],
        &[(2, &[Some(1), None])],
        &[body_const_1],
    );
    let err = verify_split_module_set(&main_ok, Some(&shared_null_slot3), &[("alpha", &alpha_ok, &sp)]).unwrap_err();
    assert!(err.message.contains("slot 3") && err.message.contains("shared"), "unexpected: {}", err.message);

    // 9. Duplicate `m::__indirect_function_table` imports: active element on the second table
    // index (table 1) must still be checked for collisions against `main`'s live slot 1.
    let mut alpha_dup_tab = Vec::from(WASM_HEADER);
    write_section(1, &[0x01, 0x60, 0x00, 0x01, 0x7F], &mut alpha_dup_tab);
    let mut imp_sec = Vec::new();
    write_uleb128_u32(3, &mut imp_sec);
    for &(m, n, d) in &[
        (MAIN_IMPORT_MODULE, "_m0", &[0x00u8, 0x00][..]),
        (MAIN_IMPORT_MODULE, "__indirect_function_table", &[0x01, 0x70, 0x00, 0x04]),
        (MAIN_IMPORT_MODULE, "__indirect_function_table", &[0x01, 0x70, 0x00, 0x04]),
    ] {
        write_str(m, &mut imp_sec);
        write_str(n, &mut imp_sec);
        imp_sec.extend_from_slice(d);
    }
    write_section(2, &imp_sec, &mut alpha_dup_tab);
    write_section(3, &[0x01, 0x00], &mut alpha_dup_tab);
    let mut exp_sec = Vec::new();
    write_uleb128_u32(1, &mut exp_sec);
    write_str("split_alpha", &mut exp_sec);
    exp_sec.extend_from_slice(&[0x00, 0x01]);
    write_section(7, &exp_sec, &mut alpha_dup_tab);
    // Active element segment flags = 0x02 (explicit table index 1), offset 1 -> [func 1]
    write_section(9, &[0x01, 0x02, 0x01, 0x41, 0x01, 0x0B, 0x00, 0x01, 0x01], &mut alpha_dup_tab);
    write_section(10, &[0x01, 0x04, 0x00, 0x41, 0x01, 0x0B], &mut alpha_dup_tab);
    Validator::new().validate_all(&alpha_dup_tab).expect("valid dup-table chunk");
    let err = verify_split_module_set(&main_ok, None, &[("alpha", &alpha_dup_tab, &sp)]).unwrap_err();
    assert!(err.message.contains("slot 1") && err.message.contains("collides"), "unexpected: {}", err.message);

    // 10. Non-null non-`ref.func` expression (`global.get` of an immutable funcref global) on
    // `main`'s `__indirect_function_table` must be treated as a live write, not a null hole.
    let mut main_global_elem = Vec::from(WASM_HEADER);
    write_section(1, &[0x01, 0x60, 0x00, 0x01, 0x7F], &mut main_global_elem);
    write_section(3, &[0x01, 0x00], &mut main_global_elem);
    write_section(4, &[0x01, 0x70, 0x00, 0x04], &mut main_global_elem);
    // Global 0: immutable funcref initialized to `ref.func 0`
    write_section(6, &[0x01, 0x70, 0x00, 0xD2, 0x00, 0x0B], &mut main_global_elem);
    let mut m_exp = Vec::new();
    write_uleb128_u32(2, &mut m_exp);
    write_str("_m0", &mut m_exp);
    m_exp.extend_from_slice(&[0x00, 0x00]);
    write_str("__indirect_function_table", &mut m_exp);
    m_exp.extend_from_slice(&[0x01, 0x00]);
    write_section(7, &m_exp, &mut main_global_elem);
    // Active element segment flags = 0x04 (active table 0, exprs), offset 1 -> [global.get 0]
    write_section(9, &[0x01, 0x04, 0x41, 0x01, 0x0B, 0x01, 0x23, 0x00, 0x0B], &mut main_global_elem);
    write_section(10, &[0x01, 0x04, 0x00, 0x41, 0x01, 0x0B], &mut main_global_elem);
    Validator::new().validate_all(&main_global_elem).expect("valid global.get elem main");
    let err = verify_split_module_set(&main_global_elem, Some(&shared_ok), &[("alpha", &alpha_collides, &sp)]).unwrap_err();
    assert!(err.message.contains("slot 1") && err.message.contains("collides"), "unexpected: {}", err.message);
}

#[test]
fn weak_undef_data_reloc_does_not_alias_func0_and_chunk_data_relocs_plan_exports() {
    // No imported funcs (`num_imported_funcs == 0`), so defined func 0 is `alpha_only`.
    // A weak-undefined symbol with index 0 in `orphan_data` must NOT promote `alpha_only` (func 0).
    // Meanwhile `alpha_data` carries `FunctionIndexI32` (to `promoted_fn` pulled into `main` by
    // `orphan_data`), `FunctionOffsetI32` (to `split_beta`), and `GlobalIndexI32` (to global 0).
    let mut wasm = Vec::from(WASM_HEADER);
    let mut sec_ord = 0u32;
    write_section(1, &[0x01, 0x60, 0x00, 0x01, 0x7F], &mut wasm); sec_ord += 1;
    // Defined funcs (0..=4):
    // 0: alpha_only, 1: main_entry, 2: split_alpha, 3: split_beta, 4: promoted_fn
    write_section(3, &[0x05, 0, 0, 0, 0, 0], &mut wasm); sec_ord += 1;
    write_section(4, &[0x01, 0x70, 0x00, 0x02], &mut wasm); sec_ord += 1;
    write_section(5, &[0x01, 0x00, 0x01], &mut wasm); sec_ord += 1;
    // Global 0: immutable i32 = 99 (referenced only by alpha_data's GlobalIndexI32!)
    write_section(6, &[0x01, 0x7F, 0x00, 0x41, 99, 0x0B], &mut wasm); sec_ord += 1;
    let mut sec_exp = Vec::new();
    write_uleb128_u32(1, &mut sec_exp);
    write_str("main_entry", &mut sec_exp);
    sec_exp.extend_from_slice(&[0x00, 0x01]);
    write_section(7, &sec_exp, &mut wasm); sec_ord += 1;

    let code_ord = sec_ord;
    let mut sec_code = Vec::new();
    let mut code_relocs = Vec::new();
    write_uleb128_u32(5, &mut sec_code);
    // 0: alpha_only -> 10
    push_body(&mut sec_code, &mut code_relocs, &[0x00, 0x41, 10, 0x0B], &[]);
    // 1: main_entry -> call split_alpha(2) + call split_beta(3)
    {
        let mut b = vec![0x00, 0x10];
        let o2 = b.len(); b.extend_from_slice(&encode_uleb128_u32_padded5(2));
        b.push(0x10);
        let o3 = b.len(); b.extend_from_slice(&encode_uleb128_u32_padded5(3));
        b.extend_from_slice(&[0x6A, 0x0B]);
        push_body(&mut sec_code, &mut code_relocs, &b, &[(0, o2, 2, None), (0, o3, 3, None)]);
    }
    // 2: split_alpha -> call alpha_only(0) + load(alpha_data at 1024)
    {
        let mut b = vec![0x00, 0x10];
        let o0 = b.len(); b.extend_from_slice(&encode_uleb128_u32_padded5(0));
        b.push(0x41);
        let od = b.len(); b.extend_from_slice(&encode_sleb128_i32_padded5(1024));
        b.extend_from_slice(&[0x28, 0x02, 0x00, 0x6A, 0x0B]);
        push_body(&mut sec_code, &mut code_relocs, &b, &[(0, o0, 0, None), (4, od, 6, Some(0))]);
    }
    // 3: split_beta -> 30
    push_body(&mut sec_code, &mut code_relocs, &[0x00, 0x41, 30, 0x0B], &[]);
    // 4: promoted_fn -> 40
    push_body(&mut sec_code, &mut code_relocs, &[0x00, 0x41, 40, 0x0B], &[]);
    write_section(10, &sec_code, &mut wasm); sec_ord += 1;

    let data_ord = sec_ord;
    let mut sec_data = Vec::new();
    write_uleb128_u32(2, &mut sec_data);
    let mut push_seg = |addr: i64, bytes: &[u8]| -> u32 {
        sec_data.push(0x00); sec_data.push(0x41); write_sleb128_i64(addr, &mut sec_data); sec_data.push(0x0B);
        write_uleb128_u32(bytes.len() as u32, &mut sec_data);
        let base = sec_data.len() as u32;
        sec_data.extend_from_slice(bytes);
        base
    };
    let s0 = push_seg(1024, &[0u8; 12]); // alpha_data: FuncIdx(promoted_fn), FuncOff(split_beta), GlobalIdx(g0)
    let s1 = push_seg(1056, &[0u8; 8]); // orphan_data: TableIdx(weak_undef idx=0), FuncIdx(promoted_fn)
    write_section(11, &sec_data, &mut wasm);

    // Symtab: 0..=4 defined funcs 0..=4; 5: weak_undef func idx=0; 6: alpha_data; 7: orphan_data; 8: global 0
    let mut symtab = Vec::new();
    push_func_sym(&mut symtab, 0, 0, Some("alpha_only"));
    push_func_sym(&mut symtab, 0, 1, Some("main_entry"));
    push_func_sym(&mut symtab, 0, 2, Some("split_alpha"));
    push_func_sym(&mut symtab, 0, 3, Some("split_beta"));
    push_func_sym(&mut symtab, 0, 4, Some("promoted_fn"));
    push_func_sym(&mut symtab, 0x11, 0, None); // UNDEFINED | BINDING_WEAK, index=0!
    push_data_sym(&mut symtab, "alpha_data", 0, 0, 12);
    push_data_sym(&mut symtab, "orphan_data", 1, 0, 8);
    let mut gsym = vec![2u8]; // SYMTAB_GLOBAL
    write_uleb128_u32(0, &mut gsym); write_uleb128_u32(0, &mut gsym); write_str("g0", &mut gsym);
    symtab.push(gsym);
    write_linking_section(&symtab, &mut wasm);

    let data_relocs = vec![
        (26, s0, 4, None),       // FunctionIndexI32 -> promoted_fn
        (8, s0 + 4, 3, Some(0)), // FunctionOffsetI32 -> split_beta
        (13, s0 + 8, 8, None),   // GlobalIndexI32 -> g0
        (2, s1, 5, None),        // TableIndexI32 -> weak_undef(index=0)
        (26, s1 + 4, 4, None),   // FunctionIndexI32 -> promoted_fn
    ];
    write_custom_section("reloc.CODE", &encode_reloc_section(code_ord, &code_relocs), &mut wasm);
    write_custom_section("reloc.DATA", &encode_reloc_section(data_ord, &data_relocs), &mut wasm);
    write_custom_section(SPLIT_POINTS_SECTION, b"split_alpha\talpha\nsplit_beta\tbeta\n", &mut wasm);
    Validator::new().validate_all(&wasm).expect("valid weak-undef/chunk-data fixture");

    let parsed = parse_wasm_module(&wasm).expect("parse fixture");
    let plan = build_split_plan(&parsed).expect("build split plan");
    let alpha = plan.chunks.iter().find(|c| c.name == "alpha").expect("alpha chunk");
    assert!(alpha.defined_funcs.contains(&0), "weak-undef idx 0 must not pull alpha_only (func 0) into main");
    assert!(!plan.main.defined_funcs.contains(&0));
    assert!(plan.main.defined_funcs.contains(&4), "orphan_data must promote promoted_fn to main");
    assert!(alpha.imported_funcs.iter().any(|i| i.input_func_idx == 4), "alpha must import main's promoted_fn");
    assert!(alpha.imported_globals.iter().any(|g| g.input_global_idx == 0), "alpha must import g0 for reloc.DATA");
    assert!(alpha.trampolines.iter().any(|&(f, _)| f == 3), "alpha must emit trampoline for split_beta FunctionOffsetI32");

    let out = split_wasm_bytes(&wasm, false).expect("split weak-undef/chunk-data module");
    let verify_chunks: Vec<(&str, &[u8], &[String])> = out
        .manifest
        .chunks
        .iter()
        .map(|c| (c.name.as_str(), out.files[&c.file].as_slice(), c.split_points.as_slice()))
        .collect();
    verify_split_module_set(&out.files[&out.manifest.main.file], None, &verify_chunks)
        .expect("cross-module verification must pass");
}

#[test]
fn active_table0_non_null_non_ref_func_expr_is_rejected_cleanly() {
    let mut wasm = Vec::from(WASM_HEADER);
    write_section(1, &[0x01, 0x60, 0x00, 0x01, 0x7F], &mut wasm);
    write_section(3, &[0x02, 0, 0], &mut wasm);
    write_section(4, &[0x01, 0x70, 0x00, 0x02], &mut wasm);
    write_section(6, &[0x01, 0x70, 0x00, 0xD2, 0x00, 0x0B], &mut wasm); // immutable funcref global 0
    let mut sec_exp = Vec::new();
    write_uleb128_u32(1, &mut sec_exp);
    write_str("main_entry", &mut sec_exp);
    sec_exp.extend_from_slice(&[0x00, 0x00]);
    write_section(7, &sec_exp, &mut wasm);
    // Active Table(0) element segment with `global.get 0` expression (not ref.null, not ref.func)
    write_section(9, &[0x01, 0x04, 0x41, 0x01, 0x0B, 0x01, 0x23, 0x00, 0x0B], &mut wasm);
    let mut sec_code = Vec::new();
    let mut relocs = Vec::new();
    write_uleb128_u32(2, &mut sec_code);
    push_body(&mut sec_code, &mut relocs, &[0x00, 0x41, 1, 0x0B], &[]);
    push_body(&mut sec_code, &mut relocs, &[0x00, 0x41, 2, 0x0B], &[]);
    write_section(10, &sec_code, &mut wasm);
    let mut symtab = Vec::new();
    push_func_sym(&mut symtab, 0, 0, Some("main_entry"));
    push_func_sym(&mut symtab, 0, 1, Some("split_alpha"));
    write_linking_section(&symtab, &mut wasm);
    write_custom_section("reloc.CODE", &encode_reloc_section(6, &relocs), &mut wasm);
    write_custom_section(SPLIT_POINTS_SECTION, b"split_alpha\talpha\n", &mut wasm);
    Validator::new().validate_all(&wasm).expect("valid global.get active elem wasm");

    let parsed = parse_wasm_module(&wasm).expect("parse wasm");
    assert_eq!(parsed.elements[0].funcs, vec![ParsedElemItem::OtherExpr]);
    let err = build_split_plan(&parsed).unwrap_err();
    assert!(err.message.contains("unsupported non-null element expression"), "unexpected: {}", err.message);
}

#[test]
fn finalize_manifest_dir_rejects_broken_post_opt_exports_without_mutating_files() {
    // Build a valid pre-opt split directory, then overwrite `main.wasm` with a valid wasm that
    // dropped its bridge exports; `--finalize-manifest` must reject it and leave manifest/chunks intact.
    let tmp = TempDir::new("finalize-broken");
    let input = tmp.path().join("app.wasm");
    let out_dir = tmp.path().join("dist");

    // Reuse a minimal split-ready module with one main helper imported by chunk `alpha`.
    let mut wasm = Vec::from(WASM_HEADER);
    write_section(1, &[0x01, 0x60, 0x00, 0x01, 0x7F], &mut wasm);
    write_section(3, &[0x03, 0, 0, 0], &mut wasm);
    write_section(4, &[0x01, 0x70, 0x00, 0x02], &mut wasm);
    let mut sec_exp = Vec::new();
    write_uleb128_u32(1, &mut sec_exp);
    write_str("main_entry", &mut sec_exp);
    sec_exp.extend_from_slice(&[0x00, 0x00]);
    write_section(7, &sec_exp, &mut wasm);
    let code_ord = 4u32;
    let mut sec_code = Vec::new();
    let mut relocs = Vec::new();
    write_uleb128_u32(3, &mut sec_code);
    // 0: main_entry -> call helper(1) + call split_alpha(2)
    {
        let mut b = vec![0x00, 0x10];
        let o1 = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(1));
        b.push(0x10);
        let o2 = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(2));
        b.extend_from_slice(&[0x6A, 0x0B]);
        push_body(&mut sec_code, &mut relocs, &b, &[(0, o1, 1, None), (0, o2, 2, None)]);
    }
    // 1: main_helper -> 7
    push_body(&mut sec_code, &mut relocs, &[0x00, 0x41, 7, 0x0B], &[]);
    // 2: split_alpha -> call main_helper(1)
    {
        let mut b = vec![0x00, 0x10];
        let o1 = b.len();
        b.extend_from_slice(&encode_uleb128_u32_padded5(1));
        b.push(0x0B);
        push_body(&mut sec_code, &mut relocs, &b, &[(0, o1, 1, None)]);
    }
    write_section(10, &sec_code, &mut wasm);
    let mut symtab = Vec::new();
    push_func_sym(&mut symtab, 0, 0, Some("main_entry"));
    push_func_sym(&mut symtab, 0, 1, Some("main_helper"));
    push_func_sym(&mut symtab, 0, 2, Some("split_alpha"));
    write_linking_section(&symtab, &mut wasm);
    write_custom_section("reloc.CODE", &encode_reloc_section(code_ord, &relocs), &mut wasm);
    write_custom_section(SPLIT_POINTS_SECTION, b"split_alpha\talpha\n", &mut wasm);
    fs::write(&input, &wasm).unwrap();

    let pre = split_wasm_file(&input, &out_dir, true, None).expect("pre-opt split");
    let manifest_before = fs::read_to_string(out_dir.join("split-manifest.json")).unwrap();
    let alpha_path = out_dir.join(&pre.chunks[0].file);
    assert!(alpha_path.is_file());

    // Replace `main.wasm` with a valid wasm missing the `_m*` bridge export.
    let broken_main = build_minimal_module(
        &[&[0x60, 0x00, 0x01, 0x7F]],
        &[],
        &[0],
        Some(4),
        &[("__indirect_function_table", 0x01, 0)],
        &[],
        &[&[0x00, 0x41, 0x00, 0x0B]],
    );
    fs::write(out_dir.join(&pre.main.file), &broken_main).unwrap();

    let err = finalize_manifest_dir(&out_dir, None).unwrap_err();
    assert!(err.message.contains("missing from `main` exports"), "unexpected: {}", err.message);
    assert_eq!(fs::read_to_string(out_dir.join("split-manifest.json")).unwrap(), manifest_before);
    assert!(alpha_path.is_file(), "chunk file must remain untouched on verification failure");
}
