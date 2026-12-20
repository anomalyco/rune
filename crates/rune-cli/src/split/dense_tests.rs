//! Unit tests for `DenseBitSet`, `DenseMap`, `FuncEdgeArena`, and split index bounds.

use std::collections::BTreeMap;
use std::sync::Arc;

use wasmparser::{ExternalKind, RelocationEntry, RelocationType, SymbolFlags};

use crate::split::abi::SplitPoint;
use crate::split::dense::{
    DenseBitSet, DenseMap, FuncEdgeArena, check_dense_index, checked_dense_value,
};
use crate::split::graph::build_split_plan;
use crate::split::reloc::{
    BodyReloc, LinkingMetadata, LinkingSymbol, ParsedElement, ParsedElementKind, ParsedExport,
    ParsedFuncBody, ParsedModule,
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
        func_names: BTreeMap::new(),
        global_names: BTreeMap::new(),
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
        funcs: vec![HUGE],
    });
    assert!(build_split_plan(&bad_elem).is_err());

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
