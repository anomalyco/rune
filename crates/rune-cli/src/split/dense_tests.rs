//! Unit tests for `DenseBitSet`, `DenseMap`, `FuncEdgeArena`, and split index bounds.

use std::sync::Arc;

use wasmparser::{
    ExternalKind, KnownCustom, Name, Parser, Payload, RelocationEntry, RelocationType, SymbolFlags,
    ValType,
};

use crate::split::abi::SplitPoint;
use crate::split::dense::{
    DenseBitSet, DenseMap, FuncEdgeArena, SlotMap, check_dense_index, checked_dense_value,
};
use crate::split::graph::{Owner, build_split_plan};
use crate::split::names::{
    DenseNames, TRAMPOLINE_NAME_PREFIX, WRAPPER_NAME_PREFIX, emit_name_section,
};
use crate::split::patch::{write_custom_section, write_str, write_uleb128_u32};
use crate::split::plan::{ModulePlan, PlannedExportWrapper, PlannedFuncImport};
use crate::split::reloc::{
    BodyReloc, LinkingMetadata, LinkingSymbol, ParsedElemItem, ParsedElement, ParsedElementKind,
    ParsedExport,
    ParsedFuncBody, ParsedModule, parse_wasm_module,
};

fn empty_body() -> ParsedFuncBody {
    ParsedFuncBody {
        body_range: 0..0,
        ops_start: 0,
        direct_funcs: 0..0,
        direct_calls: 0..0,
        ref_funcs: 0..0,
        used_globals: 0..0,
        used_data: 0..0,
        used_tables: 0..0,
        used_types: 0..0,
        indirect_call_types: 0..0,
        uses_memory: false,
        uses_bulk_data: false,
        relocs: Vec::new(),
    }
}

fn minimal_split_module() -> ParsedModule {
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
        data_segments: Vec::new(),
        split_points: Vec::new(),
        has_split_points_section: true,
        linking: LinkingMetadata {
            present: true,
            symbols: Vec::new(),
            init_funcs: Vec::new(),
            has_code_reloc_section: true,
            has_data_reloc_section: false,
        },
        preserved_customs: Vec::new(),
        func_names: DenseNames::new(),
        global_names: DenseNames::new(),
        icf_redirects: Vec::new(),
    }
}

#[test]
fn bitset_insert_remove_len_and_word_boundaries() {
    let mut set = DenseBitSet::with_capacity_bits(1);
    assert!(set.is_empty());
    assert_eq!(set.len(), 0);
    assert!(!set.contains(0));
    assert!(!set.remove(128));

    let bits = [128u32, 63, 0, 64, 127, 65, 191, 192];
    for &b in &bits {
        assert!(set.insert(b), "first insert of {b} must return true");
        assert!(!set.insert(b), "duplicate insert of {b} must return false");
    }
    assert_eq!(set.len(), bits.len());
    assert!(!set.is_empty());
    assert_eq!(set.iter().collect::<Vec<_>>(), vec![0, 63, 64, 65, 127, 128, 191, 192]);

    assert!(!set.contains(1));
    assert!(!set.contains(62));
    assert!(!set.contains(126));
    assert!(!set.contains(129));
    assert!(!set.contains(999));

    assert!(set.remove(64));
    assert!(!set.remove(64));
    assert!(set.remove(192));
    assert_eq!(set.len(), 6);
    assert_eq!(set.iter().collect::<Vec<_>>(), vec![0, 63, 65, 127, 128, 191]);

    let mut cleared = DenseBitSet::new();
    cleared.insert(256);
    assert!(cleared.remove(256));
    assert_eq!(cleared, DenseBitSet::default());
    assert!(cleared.is_empty());
}

#[test]
fn bitset_union_difference_extend_and_into_iter() {
    let mut a: DenseBitSet = [0u32, 63, 64, 127].into_iter().collect();
    let b: DenseBitSet = [63u32, 64, 128, 200].into_iter().collect();
    assert_eq!(a.difference_iter(&b).collect::<Vec<_>>(), vec![0, 127]);
    assert_eq!(b.difference_iter(&a).collect::<Vec<_>>(), vec![128, 200]);

    a.union_with(&DenseBitSet::new());
    assert_eq!(a.len(), 4);
    a.union_with(&b);
    assert_eq!(a.len(), 6);
    assert_eq!(a.iter().collect::<Vec<_>>(), vec![0, 63, 64, 127, 128, 200]);

    let slice = [5u32, 128, 201];
    a.extend(&slice);
    assert_eq!(a.len(), 8);
    assert_eq!(a.into_iter().collect::<Vec<_>>(), vec![0, 5, 63, 64, 127, 128, 200, 201]);
}

#[test]
fn dense_map_get_insert_len_and_ascending_iter() {
    let mut map = DenseMap::with_capacity(2);
    assert!(map.is_empty());
    assert_eq!(map.len(), 0);
    assert_eq!(map.get(0), None);
    assert_eq!(map.get(u32::MAX), None);
    assert!(!map.contains_key(0));

    assert_eq!(map.insert(10, 0), None);
    assert_eq!(map.insert(2, 42), None);
    assert_eq!(map.insert(0, 7), None);
    assert_eq!(map.insert(2, 99), Some(42));
    assert_eq!(map.len(), 3);
    assert!(!map.is_empty());
    assert_eq!(map.get(0), Some(7));
    assert_eq!(map.get(2), Some(99));
    assert_eq!(map.get(5), None);
    assert_eq!(map.get(10), Some(0));
    assert!(map.contains_key(10));
    assert!(!map.contains_key(11));
    assert_eq!(map.iter().collect::<Vec<_>>(), vec![(0, 7), (2, 99), (10, 0)]);
    assert_eq!(map.clone(), map);
}

#[test]
fn dense_map_and_slot_map_remove_reinsert_and_max_end() {
    let mut map = DenseMap::new();
    assert_eq!(map.remove(0), None);
    assert_eq!(map.remove(u32::MAX), None);
    map.insert(1, 10);
    map.insert(5, 50);
    map.insert(9, 90);
    assert_eq!(map.remove(3), None);
    assert_eq!(map.remove(5), Some(50));
    assert_eq!(map.remove(5), None);
    assert_eq!((map.len(), map.get(5), map.contains_key(5)), (2, None, false));
    assert_eq!(map.iter().collect::<Vec<_>>(), vec![(1, 10), (9, 90)]);
    let mut fresh = DenseMap::new();
    fresh.insert(1, 10);
    fresh.insert(9, 90);
    assert_eq!(map, fresh);
    assert_eq!(map.insert(5, 55), None);
    assert_eq!(map.remove(1), Some(10));
    assert_eq!(map.remove(5), Some(55));
    assert_eq!(map.remove(9), Some(90));
    assert!(map.is_empty());

    let mut slots = SlotMap::new(4);
    assert!(slots.is_empty() && slots.max_end == 0);
    slots.insert(2, 20);
    slots.insert(10, 100);
    slots.max_end = 11;
    assert_eq!(slots.remove(1), None);
    assert_eq!(slots.remove(12), None);
    assert_eq!(slots.remove(2), Some(20));
    assert_eq!(slots.iter().collect::<Vec<_>>(), vec![(10, 100)]);
    assert_eq!(slots.remove(10), Some(100));
    assert!(slots.is_empty() && slots.max_end == 11);
    slots.insert_null(2);
    assert!(slots.null_slots.contains(&2));
    slots.insert(2, 22);
    assert!(!slots.null_slots.contains(&2));
    slots.insert_null(2);
    assert_eq!(slots.remove(2), None);
    assert!(!slots.null_slots.contains(&2));
}

#[test]
#[should_panic(expected = "u32::MAX")]
fn dense_map_rejects_sentinel_value() {
    let mut map = DenseMap::new();
    map.insert(1, u32::MAX);
}

#[test]
fn func_edge_arena_preserves_spans_and_order() {
    let mut arena = FuncEdgeArena::default();
    let s0 = arena.lens();
    arena.direct_funcs.extend([3, 1, 3]);
    arena.direct_calls.push(11);
    arena.ref_funcs.push(12);
    arena.used_globals.push(13);
    arena.used_data.push(14);
    arena.used_tables.push(15);
    arena.used_types.push(16);
    arena.indirect_call_types.push(17);
    let f0 = arena.spans_since(s0);

    let s1 = arena.lens();
    arena.direct_funcs.push(9);
    let f1 = arena.spans_since(s1);

    assert_eq!(arena.direct_funcs(&f0[0]), &[3, 1, 3]);
    assert_eq!(arena.direct_calls(&f0[1]), &[11]);
    assert_eq!(arena.ref_funcs(&f0[2]), &[12]);
    assert_eq!(arena.used_globals(&f0[3]), &[13]);
    assert_eq!(arena.used_data(&f0[4]), &[14]);
    assert_eq!(arena.used_tables(&f0[5]), &[15]);
    assert_eq!(arena.used_types(&f0[6]), &[16]);
    assert_eq!(arena.indirect_call_types(&f0[7]), &[17]);

    assert_eq!(arena.direct_funcs(&f1[0]), &[9]);
    assert!(f1[1].is_empty());
    assert!(arena.direct_calls(&f1[1]).is_empty());
}

#[test]
fn dense_index_and_value_bounds_reject_oob_and_sentinel() {
    assert!(check_dense_index(0, 1, "function").is_ok());
    assert!(check_dense_index(1, 1, "function").is_err());
    assert!(check_dense_index(0xFFFF_FFFE, 4, "function").is_err());
    assert_eq!(checked_dense_value(0, "slot").unwrap(), 0);
    assert_eq!(checked_dense_value((u32::MAX - 1) as usize, "slot").unwrap(), u32::MAX - 1);
    assert!(checked_dense_value(u32::MAX as usize, "slot").is_err());
}

#[test]
fn build_split_plan_rejects_out_of_range_indices_without_allocating() {
    const HUGE: u32 = 0xFFFF_FFFE;

    let mut bad_export = minimal_split_module();
    bad_export.exports.push(ParsedExport { name: "e".into(), kind: ExternalKind::Func, index: HUGE });
    assert!(build_split_plan(&bad_export).is_err());

    let mut bad_start = minimal_split_module();
    bad_start.start_func = Some(HUGE);
    assert!(build_split_plan(&bad_start).is_err());

    let mut bad_elem = minimal_split_module();
    bad_elem.elements.push(ParsedElement {
        kind: ParsedElementKind::Active { table_index: 0, offset_const: Some(1) },
        funcs: vec![ParsedElemItem::Func(HUGE)],
    });
    assert!(build_split_plan(&bad_elem).is_err());

    let mut overflow_null = minimal_split_module();
    overflow_null.elements.push(ParsedElement {
        kind: ParsedElementKind::Active { table_index: 0, offset_const: Some(u32::MAX) },
        funcs: vec![ParsedElemItem::Null],
    });
    assert!(build_split_plan(&overflow_null).is_err());

    let mut bad_call = minimal_split_module();
    bad_call.defined_func_types.push(0);
    bad_call.edges.direct_funcs.push(HUGE);
    let mut call_body = empty_body();
    call_body.direct_funcs = 0..1;
    bad_call.bodies.push(call_body);
    bad_call.exports.push(ParsedExport { name: "e".into(), kind: ExternalKind::Func, index: 0 });
    assert!(build_split_plan(&bad_call).is_err());

    let mut bad_reloc = minimal_split_module();
    bad_reloc.defined_func_types.push(0);
    bad_reloc.linking.symbols.push(LinkingSymbol::Func {
        flags: SymbolFlags::empty(),
        index: HUGE,
        name: None,
    });
    let mut reloc_body = empty_body();
    reloc_body.relocs.push(BodyReloc {
        entry: RelocationEntry { ty: RelocationType::FunctionIndexLeb, offset: 0, index: 0, addend: 0 },
        body_offset: 0,
    });
    bad_reloc.bodies.push(reloc_body);
    bad_reloc.exports.push(ParsedExport { name: "e".into(), kind: ExternalKind::Func, index: 0 });
    assert!(build_split_plan(&bad_reloc).is_err());

    let mut bad_global = minimal_split_module();
    bad_global.defined_func_types.push(0);
    bad_global.edges.used_globals.push(HUGE);
    let mut g_body = empty_body();
    g_body.used_globals = 0..1;
    bad_global.bodies.push(g_body);
    bad_global.split_points.push(SplitPoint { symbol: "chunk_fn".into(), logical_name: "alpha".into() });
    bad_global.linking.symbols.push(LinkingSymbol::Func {
        flags: SymbolFlags::empty(),
        index: 0,
        name: Some("chunk_fn".into()),
    });
    assert!(build_split_plan(&bad_global).is_err());
}

#[test]
fn build_split_plan_shares_table_slots_via_arc() {
    let mut module = minimal_split_module();
    module.defined_func_types = vec![0, 0];
    module.bodies = vec![empty_body(), empty_body()];
    module.exports.push(ParsedExport { name: "main_entry".into(), kind: ExternalKind::Func, index: 0 });
    module.split_points.push(SplitPoint { symbol: "chunk_fn".into(), logical_name: "alpha".into() });
    module.linking.symbols.push(LinkingSymbol::Func {
        flags: SymbolFlags::empty(),
        index: 1,
        name: Some("chunk_fn".into()),
    });
    let plan = build_split_plan(&module).unwrap();
    assert_eq!(plan.chunks.len(), 1);
    assert!(Arc::ptr_eq(&plan.main.all_table_slots, &plan.chunks[0].all_table_slots));
}

#[test]
fn dense_names_lookup_overflow_overwrite_and_merge() {
    let mut names = DenseNames::with_limit(4);
    assert!(names.is_empty());
    assert_eq!(names.len(), 0);
    assert_eq!(names.get(0), None);
    assert_eq!(names.get(u32::MAX), None);
    assert!(!names.contains_key(0));

    assert_eq!(names.insert(3, "f3".into()), None);
    assert_eq!(names.insert(1, "f1".into()), None);
    assert_eq!(names.insert(u32::MAX, "huge".into()), None);
    assert_eq!(names.insert(4, "edge".into()), None);
    assert_eq!(names.insert(1, "f1_new".into()), Some("f1".into()));
    assert_eq!(names.insert(u32::MAX, "huge_new".into()), Some("huge".into()));
    assert_eq!(names.len(), 4);
    assert!(!names.is_empty());
    assert_eq!(names.get(1), Some("f1_new"));
    assert_eq!(names.get(2), None);
    assert_eq!(names.get(4), Some("edge"));
    assert_eq!(names.get(u32::MAX), Some("huge_new"));
    assert!(names.contains_key(3));
    assert_eq!(
        names.iter().collect::<Vec<_>>(),
        vec![(1, "f1_new"), (3, "f3"), (4, "edge"), (u32::MAX, "huge_new")],
    );

    names.or_insert_with(1, || panic!("existing dense entry must not be overwritten"));
    names.or_insert_with(u32::MAX, || panic!("existing overflow entry must not be overwritten"));
    names.or_insert_with(0, || "f0".into());
    names.ensure_limit(6);

    let mut extra = DenseNames::new();
    extra.insert(3, "ignored".into());
    extra.insert(2, "f2".into());
    names.merge_missing(extra);
    assert_eq!(
        names.iter().collect::<Vec<_>>(),
        vec![(0, "f0"), (1, "f1_new"), (2, "f2"), (3, "f3"), (4, "edge"), (u32::MAX, "huge_new")],
    );

    let mut plain = DenseNames::new();
    for (k, v) in names.iter() {
        plain.insert(k, v.to_string());
    }
    assert_eq!(names, plain);
}

#[test]
fn parsed_module_indexes_interleaved_imports_and_sparse_names() {
    let mut wasm = vec![
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00,
        // Type section: () -> (), (i32) -> ()
        0x01, 0x08, 0x02, 0x60, 0x00, 0x00, 0x60, 0x01, 0x7F, 0x00,
        // Import section: func f0 (ty 1), global g0 (i32 const), mem, func f1 (ty 0), global g1 (i64 mut)
        0x02, 0x28, 0x05,
        0x01, b'm', 0x02, b'f', b'0', 0x00, 0x01,
        0x01, b'm', 0x02, b'g', b'0', 0x03, 0x7F, 0x00,
        0x01, b'm', 0x03, b'm', b'e', b'm', 0x02, 0x00, 0x01,
        0x01, b'n', 0x02, b'f', b'1', 0x00, 0x00,
        0x01, b'n', 0x02, b'g', b'1', 0x03, 0x7E, 0x01,
    ];
    let mut sub = Vec::new();
    write_uleb128_u32(2, &mut sub);
    write_uleb128_u32(0, &mut sub);
    write_str("named_f0", &mut sub);
    write_uleb128_u32(u32::MAX, &mut sub);
    write_str("oob_fn", &mut sub);
    let mut name_payload = vec![0x01];
    write_uleb128_u32(sub.len() as u32, &mut name_payload);
    name_payload.extend_from_slice(&sub);
    write_custom_section("name", &name_payload, &mut wasm);

    let parsed = parse_wasm_module(&wasm).expect("parse wasm");
    assert_eq!(parsed.num_imported_funcs, 2);
    assert_eq!(parsed.num_imported_globals, 2);
    let (f0, ty0) = parsed.imported_func(0).expect("f0");
    assert_eq!((f0.module.as_str(), f0.name.as_str(), ty0), ("m", "f0", 1));
    let (f1, ty1) = parsed.imported_func(1).expect("f1");
    assert_eq!((f1.module.as_str(), f1.name.as_str(), ty1), ("n", "f1", 0));
    assert!(parsed.imported_func(2).is_none());
    assert!(parsed.imported_func(u32::MAX).is_none());

    let (g0, gt0) = parsed.imported_global(0).expect("g0");
    assert_eq!((g0.module.as_str(), g0.name.as_str(), gt0.content_type, gt0.mutable), ("m", "g0", ValType::I32, false));
    let (g1, gt1) = parsed.imported_global(1).expect("g1");
    assert_eq!((g1.module.as_str(), g1.name.as_str(), gt1.content_type, gt1.mutable), ("n", "g1", ValType::I64, true));
    assert!(parsed.imported_global(2).is_none());
    assert_eq!(parsed.func_names.get(0), Some("named_f0"));
    assert_eq!(parsed.func_names.get(u32::MAX), Some("oob_fn"));
}

#[test]
fn emit_name_section_orders_dedups_and_streams_prefixes() {
    let mut module = minimal_split_module();
    module.func_names = DenseNames::with_limit(4);
    module.func_names.insert(0, "imp_sym".into());
    module.func_names.insert(2, "def_fn".into());
    module.func_names.insert(3, "split_target".into());
    module.global_names = DenseNames::with_limit(2);
    module.global_names.insert(0, "g_sym".into());

    let plan = ModulePlan {
        name: "main".into(),
        owner: Owner::Main,
        imported_funcs: vec![
            PlannedFuncImport { input_func_idx: 0, module: "m".into(), name: "raw0".into(), input_type_idx: 0 },
            PlannedFuncImport { input_func_idx: 1, module: "m".into(), name: "raw1".into(), input_type_idx: 0 },
        ],
        imported_globals: Vec::new(),
        import_memory: None,
        define_memory: None,
        import_table: None,
        define_table: None,
        defined_globals: vec![1, 0],
        defined_funcs: vec![2],
        trampolines: vec![(3, 7)],
        export_wrappers: vec![PlannedExportWrapper { export_name: "w0".into(), target_input_func: 2 }],
        exports: Vec::new(),
        start_func: None,
        active_elements: Vec::new(),
        null_elements: Vec::new(),
        data_segments: Vec::new(),
        manifest_imports: Vec::new(),
        split_point_symbols: Vec::new(),
        all_table_slots: Arc::new(DenseMap::new()),
    };

    let mut func_map = DenseMap::new();
    func_map.insert(0, 2);
    func_map.insert(1, 3);
    func_map.insert(2, 1);
    func_map.insert(3, 0);
    let mut global_map = DenseMap::new();
    global_map.insert(0, 4);
    global_map.insert(1, 2);

    let mut bytes = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
    // Wrapper overwrites `def_fn` at output index 1 (matching `BTreeMap::insert` last-wins).
    emit_name_section(&module, &plan, &func_map, &[1], &global_map, &mut bytes);

    let (mut funcs, mut globals) = (Vec::new(), Vec::new());
    for payload in Parser::new(0).parse_all(&bytes) {
        if let Payload::CustomSection(c) = payload.expect("payload")
            && let KnownCustom::Name(reader) = c.as_known()
        {
            for sub in reader {
                match sub.expect("name sub") {
                    Name::Function(map) => {
                        for n in map {
                            let n = n.expect("fn name");
                            funcs.push((n.index, n.name.to_string()));
                        }
                    }
                    Name::Global(map) => {
                        for n in map {
                            let n = n.expect("global name");
                            globals.push((n.index, n.name.to_string()));
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    assert_eq!(
        funcs,
        vec![
            (0, format!("{TRAMPOLINE_NAME_PREFIX}split_target")),
            (1, format!("{WRAPPER_NAME_PREFIX}w0")),
            (2, "imp_sym".into()),
            (3, "raw1".into()),
        ],
    );
    assert_eq!(globals, vec![(4, "g_sym".into())]);
}
