//! Unit tests for active data-segment coalescing in `rune split`.

use std::sync::Arc;

use crate::split::data::{coalesce_data_segments, collect_indexed_data_segments, write_data_section};
use crate::split::dense::{DenseBitSet, DenseMap};
use crate::split::graph::Owner;
use crate::split::names::DenseNames;
use crate::split::patch::PatchMaps;
use crate::split::plan::ModulePlan;
use crate::split::reloc::{FuncEdgeArena, LinkingMetadata, ParsedData, ParsedDataKind, ParsedFuncBody, ParsedModule};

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