//! A retry or fallback pass must drop everything the abandoned pass staged, or rows it culled
//! and windows it picked leak into the tree the retry builds.

use super::*;
use crate::tok::TextStyle;

#[derive(Default)]
struct Form {
    edit: crate::TextEdit,
}

fn view(s: &Form, _: &mut crate::Cx<Form>) -> crate::El {
    crate::col().key("root").size(80.0, 60.0)
        .child(crate::text_input(&s.edit, TextStyle::new(14.0, 400.0)).key("field"))
}

/// A one-item windowed set, so a pass can stage item windows that a retry must drop.
struct Items;

impl crate::VirtualItems for Items {
    fn version(&self) -> u64 { 1 }
    fn keys(&self) -> Vec<String> { vec!["a".to_owned()] }
    fn build(&self, key: &str) -> crate::El { crate::el().key(key).size(8.0, 8.0) }
}

/// A culled row's field that cannot take focus must not enter the committed offscreen inputs
/// as a request: `sync_requested_focus` reads that map past the visible `!focus.disabled` gate.
#[test]
fn a_culled_row_collects_a_disabled_or_opted_out_field_unfocused() {
    let mut edit = crate::TextEdit::new("draft");
    edit.focused = true;
    let form = Form { edit };
    let disabled = crate::text_input(&form.edit, TextStyle::new(14.0, 400.0))
        .key("off")
        .disabled(true)
        .on_edit(|s: &mut Form| &mut s.edit);
    let opted_out = crate::text_input(&form.edit, TextStyle::new(14.0, 400.0))
        .key("skip")
        .focusable(false)
        .on_edit(|s: &mut Form| &mut s.edit);
    for (el, why) in [(disabled, "a disabled field"), (opted_out, "an opted-out field")] {
        let mut inputs = HashMap::default();
        collect_virtual_inputs(&el, "row", 0, false, false, &mut inputs);
        let collected: Vec<_> = inputs.values().collect();
        assert_eq!(collected.len(), 1, "{why} in a culled row is still collected for its edit access");
        assert!(!collected[0].edit.focused, "{why} in a culled row was collected as a focus request");
    }
}

#[test]
fn abandon_build_staging_clears_kept_lists_culled_rows_inputs_and_windows() {
    let mut rt = crate::Runtime::new(Form::default(), view, (80.0, 60.0), Env::default());
    rt.frame(0.0);
    let (core, app) = rt.split_mut();
    let mut input = None;
    core.tree.for_each_node_mut(|n| { if input.is_none() { input = n.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some()).and_then(|r| r.input.take()); } });
    let input = input.expect("the view has a field");
    let (mut m, _text) = core.measurement(&app, true);
    m.kept_lists.push(("list".to_owned(), Vec::new()));
    m.virtual_culled.insert("list/row".to_owned());
    m.virtual_inputs.insert("list/row/field".to_owned(), input);
    m.windowed.insert("list".to_owned(), Window {
        same: false,
        renamed: Vec::new(),
        pad_start: 0.0,
        pad_end: 0.0,
        horizontal: false,
        grid_columns: None,
    });

    // Stage one item window, then abandon the pass the way a retry does. Committing after it
    // mounts nothing: the staged keys went with the abandoned pass.
    let mut key_diagnostics = crate::input::key_diagnostics::KeyDiagnostics::non_strict();
    let mut culled = HashSet::default();
    let staged = m.virtual_items.populate_rebuild("items", std::rc::Rc::new(Items), false, None, &mut key_diagnostics, &mut culled);
    assert_eq!(staged.len(), 1, "the staged window builds its item");
    m.abandon_build_staging();
    m.virtual_items.commit_staged();

    assert!(m.kept_lists.is_empty(), "kept lists leaked into the retry");
    assert!(m.virtual_culled.is_empty(), "culled row paths leaked into the retry");
    assert!(m.virtual_inputs.is_empty(), "offscreen focused fields leaked into the retry");
    assert!(m.windowed.is_empty(), "picked windows leaked into the retry");
    assert!(m.virtual_items.mounted_keys("items").next().is_none(), "staged item windows leaked into the retry");
}

#[test]
fn measurement_shares_layout_seen_without_cloning_map_and_light_reuses_empty() {
    struct BoxState;

    fn box_view(_s: &BoxState, cx: &mut crate::Cx<BoxState>) -> crate::El {
        let _seen = cx.layout("panel");
        crate::col().key("root").size(200.0, 120.0).child(crate::el().key("panel").size(80.0, 40.0))
    }

    let mut rt = crate::Runtime::new(BoxState, box_view, (200.0, 120.0), Env::default());
    rt.frame(0.0);

    let (core, app) = rt.split_mut();
    let expected_rect = layout_read::seen_rect(&core.commit.layout_seen.rects, "panel");
    assert_eq!(expected_rect, Some([0.0, 0.0, 80.0, 40.0]));
    let committed_map_ptr: *const HashMap<String, Option<[f32; 4]>> = &*core.commit.layout_seen.rects;

    {
        let (m, _text) = core.measurement(&app, true);
        let m_map_ptr: *const HashMap<String, Option<[f32; 4]>> = &*m.layout_seen;
        assert!(
            std::ptr::eq(m_map_ptr, committed_map_ptr),
            "Full Measurement must share layout_seen Rc<HashMap> without cloning map entries",
        );
        assert_eq!(layout_read::seen_rect(&m.layout_seen, "panel"), expected_rect);
        let cx = m.fresh_cx();
        let cx_map_ptr: *const HashMap<String, Option<[f32; 4]>> = &*cx.layout;
        assert!(std::ptr::eq(cx_map_ptr, committed_map_ptr), "fresh_cx must share layout_seen Rc<HashMap>");
    }

    let light_ptr_a = {
        let (m, _text) = core.build_measurement(MeasureMode::Light {
            app: &app,
            content_sizing: crate::ContentSizing::Fixed,
            content_limits: (None, None),
        });
        assert!(m.layout_seen.is_empty());
        let ptr: *const HashMap<String, Option<[f32; 4]>> = &*m.layout_seen;
        ptr
    };
    let light_ptr_b = {
        let (m, _text) = core.build_measurement(MeasureMode::Light {
            app: &app,
            content_sizing: crate::ContentSizing::Fixed,
            content_limits: (None, None),
        });
        assert!(m.layout_seen.is_empty());
        let ptr: *const HashMap<String, Option<[f32; 4]>> = &*m.layout_seen;
        ptr
    };
    assert!(
        std::ptr::eq(light_ptr_a, light_ptr_b),
        "MeasureMode::Light must reuse a shared empty LayoutRects with zero per-call heap allocations",
    );
}

#[test]
fn non_committing_measure_reuses_spare_layout_accounts_bytes_and_drops_on_trim_and_rest() {
    fn list_view(_: &(), _: &mut crate::Cx<()>) -> crate::El {
        crate::col()
            .key("root")
            .w_full()
            .children((0..64).map(|i| crate::el().key(format!("r-{i}")).size(200.0, 12.0)))
    }

    let mut rt = crate::Runtime::new((), list_view, (240.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.core().commit.spare_layout.is_none());
    assert!(rt.core().commit.spare_tree.is_none());

    let h1 = rt.content_height();
    let stats1 = rt
        .core()
        .commit
        .spare_layout
        .as_ref()
        .expect("spare_layout retained after non-committing probe")
        .storage_stats();
    assert_eq!(stats1.live_nodes, 0, "stashed spare_layout must retain zero live nodes");
    assert!(stats1.slot_capacity >= rt.core().tree.live_len());
    assert!(stats1.total_retained_bytes > 0);
    let tree1 = rt
        .core()
        .commit
        .spare_tree
        .as_deref()
        .expect("spare_tree retained after non-committing probe");
    assert_eq!(tree1.live_len(), 0, "stashed spare_tree must retain zero live nodes");
    let tree1_cap = tree1.slots_capacity_for_test();
    let tree1_ptr = tree1.storage_ptr();
    assert!(tree1_cap >= rt.core().tree.live_len());
    let bytes_with_spare = rt.core().commit.layout_and_virtuals_bytes();

    let h2 = rt.content_height();
    assert_eq!(h1.to_bits(), h2.to_bits());
    let stats2 = rt.core().commit.spare_layout.as_ref().unwrap().storage_stats();
    assert_eq!(stats2.live_nodes, 0);
    assert_eq!(stats2.slot_capacity, stats1.slot_capacity);
    let tree2 = rt
        .core()
        .commit
        .spare_tree
        .as_deref()
        .expect("spare_tree retained after second probe");
    assert_eq!(tree2.live_len(), 0);
    assert_eq!(tree2.slots_capacity_for_test(), tree1_cap);
    assert_eq!(tree2.storage_ptr(), tree1_ptr);

    { let core = rt.core_mut(); core.commit.trim_unused(100.0, &mut core.tree, &mut core.scene); }
    assert!(rt.core().commit.spare_layout.is_none(), "trim_unused drops spare_layout");
    assert!(rt.core().commit.spare_tree.is_none(), "trim_unused drops spare_tree");
    assert!(rt.core().commit.layout_and_virtuals_bytes() < bytes_with_spare);

    let _ = rt.content_height();
    assert!(rt.core().commit.spare_layout.is_some());
    assert!(rt.core().commit.spare_tree.is_some());
    { let core = rt.core_mut(); core.commit.rest(&mut core.tree, &mut core.scene); }
    assert!(rt.core().commit.spare_layout.is_none(), "rest drops spare_layout");
    assert!(rt.core().commit.spare_tree.is_none(), "rest drops spare_tree");

    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = rt.content_height();
        assert!(rt.core().commit.spare_layout.is_some());
        assert!(rt.core().commit.spare_tree.is_some());
        rt.core_mut().on_memory_pressure(true, false);
        assert!(rt.core().commit.spare_layout.is_none(), "critical memory pressure drops spare_layout");
        assert!(rt.core().commit.spare_tree.is_none(), "critical memory pressure drops spare_tree");
    }
}

fn assert_node_index_matches_tree(core: &RuntimeCore) {
    let tree = &core.tree;
    assert_eq!(tree.node_index.len(), tree.live_len(), "node_index len drifted from tree.nodes");
    assert!(tree.node_index.is_synced_len(tree.live_len()), "node_index must remain synced after probe discard");
    for (i, n) in tree.iter_slot_nodes() {
        assert_eq!(
            core.tree.slot_of_id(n.id),
            Some(i),
            "node_index entry mismatch at index {i} for {:?}",
            n.path
        );
    }
}

#[test]
fn non_committing_probe_preserves_virtual_list_keys_scroll_index_and_row_memo_eviction() {
    struct State {
        skip: usize,
        row0_h: f32,
    }

    fn list_view(s: &State, _: &mut crate::Cx<State>) -> crate::El {
        crate::col()
            .key("scroll")
            .size(160.0, 120.0)
            .scroll(crate::ScrollSpec { stick_bottom: false })
            .child(
                crate::col()
                    .key("rows")
                    .w_full()
                    .growth(crate::GrowthSpec::default())
                    .virtual_rows(
                        80 - s.skip,
                        40.0,
                        |s: &State, i| format!("row-{}", i + s.skip).into(),
                        |s: &State, i| {
                            let id = i + s.skip;
                            let h = if id == 0 { s.row0_h } else { 40.0 };
                            if id < 2 {
                                crate::memo(format!("drop-memo-{id}"), id, move || crate::el().w_full().h(h))
                            } else {
                                crate::el().w_full().h(h)
                            }
                        },
                    ),
            )
    }

    let check = |use_measure_content: bool| {
        let mut rt = crate::Runtime::new(State { skip: 0, row0_h: 40.0 }, list_view, (160.0, 120.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 55.0));
        rt.frame(1.0 / 60.0);
        let list_path = "scroll/rows";
        let scroll_id = rt.core().tree.path_ids["scroll"];
        let commits0 = rt.core().commit.commits;
        let keys0: Vec<String> = rt.core().commit.virtuals[list_path].keys.iter().map(|k| k.as_str().to_owned()).collect();
        let offset0 = rt.core().scroll.scrolls[&scroll_id].offset;
        assert_eq!(keys0.len(), 80);
        assert_eq!(rt.core().commit.memo_len(), 2);

        rt.update(|s, tx| {
            s.skip = 2;
            tx.instant();
        });
        #[cfg(not(target_arch = "wasm32"))]
        if use_measure_content {
            let _ = rt.measure_content();
        } else {
            let _ = rt.content_height();
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (use_measure_content, rt.content_height());
        }

        assert_eq!(rt.core().commit.commits, commits0);
        let keys_after_probe: Vec<String> =
            rt.core().commit.virtuals[list_path].keys.iter().map(|k| k.as_str().to_owned()).collect();
        assert_eq!(keys_after_probe, keys0, "probe must preserve virtual list keys before commit");
        assert_eq!(rt.core().scroll.scrolls[&scroll_id].offset, offset0, "probe must preserve scroll offset");
        assert_eq!(rt.core().commit.memo_len(), 2, "probe must not evict dropped row memos before commit");
        assert_node_index_matches_tree(rt.core());

        rt.frame(2.0 / 60.0);
        assert_eq!(rt.core().commit.commits, commits0 + 1);
        assert_eq!(rt.core().commit.virtuals[list_path].keys.len(), 78);
        assert_eq!(rt.core().commit.virtuals[list_path].keys[0].as_str(), "row-2");
        assert_eq!(rt.core().commit.memo_len(), 0, "subsequent real commit must evict dropped row memos");
    };

    check(false);
    #[cfg(not(target_arch = "wasm32"))]
    check(true);
}

#[test]
fn non_committing_probe_restores_node_index_after_same_length_node_id_replacement() {
    fn swap_view(swapped: &bool, _: &mut crate::Cx<bool>) -> crate::El {
        let key = if *swapped { "b" } else { "a" };
        crate::col().key("root").size(100.0, 60.0).child(crate::el().key(key).size(50.0, 30.0))
    }

    let mut rt = crate::Runtime::new(false, swap_view, (100.0, 60.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let a_id = rt.core().tree.path_ids["root/a"];
    let len0 = rt.core().tree.live_len();
    let next_id0 = rt.core().tree.next_id;
    let path_ids_len0 = rt.core().tree.path_ids.len();

    rt.update(|s, _| *s = true);
    let _ = rt.content_height();

    assert_eq!(rt.core().tree.live_len(), len0);
    assert_eq!(rt.core().tree.next_id, next_id0, "probe must not advance tree.next_id");
    assert_eq!(rt.core().tree.path_ids.len(), path_ids_len0, "probe must not leave entries in tree.path_ids");
    assert!(!rt.core().tree.path_ids.contains_key("root/b"), "uncommitted probe path leaked into path_ids");
    assert_node_index_matches_tree(rt.core());
    assert!(rt.core().tree.node_index.contains_key(&a_id));
}

#[test]
fn non_committing_probe_preserves_virtual_row_geometry_and_offsets() {
    fn grow_view(row0_h: &f32, _: &mut crate::Cx<f32>) -> crate::El {
        let _ = row0_h;
        crate::col()
            .key("scroll")
            .size(160.0, 120.0)
            .scroll(crate::ScrollSpec { stick_bottom: false })
            .child(
                crate::col()
                    .key("rows")
                    .w_full()
                    .growth(crate::GrowthSpec::default())
                    .virtual_rows(
                        24,
                        40.0,
                        |_: &f32, i| format!("row-{i}").into(),
                        |h: &f32, i| crate::el().w_full().h(if i == 0 { *h } else { 40.0 }),
                    ),
            )
    }

    let mut rt = crate::Runtime::new(40.0, grow_view, (160.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let list_path = "scroll/rows";
    let h0 = rt.core().commit.virtuals[list_path].measured_height(0);
    let off1 = rt.core().commit.virtuals[list_path].item_offset(1);
    let ext_gen0 = rt.core().commit.virtuals[list_path].extents_gen();
    assert_eq!(h0, Some(40.0));
    assert_eq!(off1, 40.0);

    rt.update(|h, tx| {
        *h = 64.0;
        tx.instant();
    });
    let _ = rt.content_height();
    assert_eq!(rt.core().commit.virtuals[list_path].measured_height(0), h0);
    assert_eq!(rt.core().commit.virtuals[list_path].item_offset(1), off1);
    assert_eq!(rt.core().commit.virtuals[list_path].extents_gen(), ext_gen0, "content_height must preserve extents_gen");
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = rt.measure_content();
        assert_eq!(rt.core().commit.virtuals[list_path].measured_height(0), h0);
        assert_eq!(rt.core().commit.virtuals[list_path].item_offset(1), off1);
        assert_eq!(rt.core().commit.virtuals[list_path].extents_gen(), ext_gen0, "measure_content must preserve extents_gen");
    }

    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().commit.virtuals[list_path].measured_height(0), Some(64.0));
    assert_eq!(rt.core().commit.virtuals[list_path].item_offset(1), 64.0);
    assert_ne!(rt.core().commit.virtuals[list_path].extents_gen(), ext_gen0);
}

#[test]
fn non_committing_probe_preserves_memo_cache_and_memo_reuse() {
    struct State {
        ver: u32,
        extra: bool,
    }

    fn memo_view(s: &State, _: &mut crate::Cx<State>) -> crate::El {
        let ver = s.ver;
        let mut root = crate::col().key("root").size(200.0, 160.0).child(
            crate::memo("card", ver, move || {
                crate::col()
                    .key("card")
                    .size(160.0, if ver == 0 { 40.0 } else { 80.0 })
                    .child(crate::text("hello").key("label"))
            }),
        );
        if s.extra {
            root = root.child(crate::memo("extra", 0u32, || {
                crate::col().key("extra").size(120.0, 24.0).child(crate::text("new").key("t"))
            }));
        }
        root
    }

    let mut rt = crate::Runtime::new(State { ver: 0, extra: false }, memo_view, (200.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let card_ver0 = rt.core().commit.memo.entries["card"].version;
    let card_id0 = rt.core().commit.memo.entries["card"].built.id;
    let memo_len0 = rt.core().commit.memo_len();
    let memo_builds0 = rt.core().commit.memo_builds();
    let memo_counts0 = rt.core().commit.memo_counts();
    let memo_pass0 = rt.core().commit.memo.pass;
    let mut flat_ids0: Vec<u64> = rt.core().commit.memo_reuse.flattened.keys().copied().collect();
    flat_ids0.sort_unstable();
    let sib_len0 = rt.core().commit.memo_reuse.flattened_siblings.len();
    let list_len0 = rt.core().commit.memo_reuse.flattened_lists.len();

    rt.update(|s, _| {
        s.ver = 1;
        s.extra = true;
    });
    let _ = rt.content_height();

    assert_eq!(rt.core().commit.memo_len(), memo_len0);
    assert_eq!(rt.core().commit.memo_builds(), memo_builds0);
    assert_eq!(rt.core().commit.memo_counts(), memo_counts0);
    assert_eq!(rt.core().commit.memo.pass, memo_pass0);
    assert!(!rt.core().commit.memo.entries.contains_key("extra"), "probe memo leaked into live MemoCache");
    assert_eq!(rt.core().commit.memo.entries["card"].version, card_ver0);
    assert_eq!(rt.core().commit.memo.entries["card"].built.id, card_id0);
    assert!(rt.core().commit.memo.dead_built_ids().is_empty());
    let mut flat_ids1: Vec<u64> = rt.core().commit.memo_reuse.flattened.keys().copied().collect();
    flat_ids1.sort_unstable();
    assert_eq!(flat_ids1, flat_ids0, "probe altered memo_reuse.flattened");
    assert_eq!(rt.core().commit.memo_reuse.flattened_siblings.len(), sib_len0);
    assert_eq!(rt.core().commit.memo_reuse.flattened_lists.len(), list_len0);

    rt.frame(1.0 / 60.0);
    assert_ne!(rt.core().commit.memo.entries["card"].version, card_ver0);
    assert_ne!(rt.core().commit.memo.entries["card"].built.id, card_id0);
    assert!(rt.core().commit.memo.entries.contains_key("extra"));
}

#[test]
fn non_committing_probe_preserves_key_diagnostics_and_warnings() {
    fn dup_view(mode: &u8, _: &mut crate::Cx<u8>) -> crate::El {
        let keys = match *mode {
            0 => ["dup-a", "dup-a"],
            1 => ["clean-a", "clean-b"],
            _ => ["dup-b", "dup-b"],
        };
        crate::col()
            .key("root")
            .size(120.0, 60.0)
            .children(keys.into_iter().map(|k| crate::el().key(k).size(20.0, 20.0)))
    }

    let mut rt = crate::Runtime::new(0u8, dup_view, (120.0, 60.0), Env::new(true, 1.0));
    rt.enable_key_warnings();
    rt.frame(0.0);
    let dups0 = rt.duplicate_keys().to_vec();
    let warns0 = rt.key_warnings().map(<[String]>::to_vec);
    assert_eq!(dups0.len(), 1);
    assert_eq!(dups0[0].key, "dup-a");

    // Clean pending view and differently duplicated pending view must not alter committed diagnostics.
    for mode in [1u8, 2u8] {
        rt.update(|m, _| *m = mode);
        let _ = rt.content_height();
        assert_eq!(rt.duplicate_keys(), dups0.as_slice(), "mode {mode}: duplicate_keys leaked across probe");
        assert_eq!(rt.key_warnings(), warns0.as_deref(), "mode {mode}: key_warnings leaked across probe");
    }

    rt.frame(1.0 / 60.0);
    assert_eq!(rt.duplicate_keys().len(), 1);
    assert_eq!(rt.duplicate_keys()[0].key, "dup-b");
}

#[cfg(not(panic = "abort"))]
#[test]
fn recovered_non_committing_probe_panic_does_not_persist_into_next_frame() {
    struct State {
        broken: bool,
    }

    fn panic_view(s: &State, _: &mut crate::Cx<State>) -> crate::El {
        if s.broken {
            panic!("recovered probe boom");
        }
        crate::col().key("root").size(160.0, 80.0).child(crate::el().key("ok").size(80.0, 40.0))
    }

    let mut rt = crate::Runtime::new(State { broken: false }, panic_view, (160.0, 80.0), Env::new(true, 1.0));
    rt.core_mut().commit.panic.set_enabled(true);
    rt.frame(0.0);
    let next_id0 = rt.core().tree.next_id;
    let path_ids_len0 = rt.core().tree.path_ids.len();
    assert!(!rt.core().is_panicked());
    assert!(rt.core().panic_report().is_none());
    assert!(rt.core().tree.path_ids.contains_key("root/ok"));

    rt.update(|s, _| s.broken = true);
    let _ = rt.content_height();

    assert!(!rt.core().is_panicked(), "recovered probe panic must not latch panic recovery state");
    assert!(rt.core().panic_report().is_none(), "recovered probe panic must not store a live PanicReport");
    assert!(!rt.core().commit.panic.caught_in_frame(), "recovered probe panic must not set caught_in_frame");
    assert_eq!(rt.core().tree.next_id, next_id0);
    assert_eq!(rt.core().tree.path_ids.len(), path_ids_len0);
    assert!(rt.core().tree.path_ids.contains_key("root/ok"));
    assert_node_index_matches_tree(rt.core());

    rt.update(|s, _| s.broken = false);
    rt.frame(1.0 / 60.0);
    assert!(!rt.core().is_panicked());
    assert!(rt.core().panic_report().is_none());
    assert!(rt.core().tree.path_ids.contains_key("root/ok"));
    assert!(!rt.core().tree.path_ids.contains_key("rune-panic-details"));
}

#[cfg(not(panic = "abort"))]
#[test]
fn unrecovered_non_committing_probe_panic_rolls_back_all_probe_state() {
    struct State {
        skip: usize,
        boom: bool,
    }

    fn boom_view(s: &State, _: &mut crate::Cx<State>) -> crate::El {
        let dup = if s.boom { "dup-b" } else { "dup-a" };
        crate::col()
            .key("root")
            .size(160.0, 120.0)
            .child(crate::el().key(dup).size(10.0, 10.0))
            .child(crate::el().key(dup).size(10.0, 10.0))
            .child(
                crate::col()
                    .key("scroll")
                    .size(160.0, 100.0)
                    .scroll(crate::ScrollSpec { stick_bottom: false })
                    .child(
                        crate::col()
                            .key("rows")
                            .w_full()
                            .growth(crate::GrowthSpec::default())
                            .virtual_rows(
                                80 - s.skip,
                                40.0,
                                |s: &State, i| format!("row-{}", i + s.skip).into(),
                                |s: &State, i| {
                                    if s.boom && i == 0 {
                                        panic!("unrecovered probe row boom");
                                    }
                                    crate::el().w_full().h(40.0)
                                },
                            ),
                    ),
            )
    }

    // Grab a real boxed InputSpec from the module's existing Form fixture so virtual_inputs is
    // deterministically populated before the probe's `abandon_build_staging` clears it.
    let mut form_rt = crate::Runtime::new(Form::default(), view, (80.0, 60.0), Env::default());
    form_rt.frame(0.0);
    let mut input = None;
    form_rt.core_mut().tree.for_each_node_mut(|n| {
        if input.is_none() {
            input = n.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some()).and_then(|r| r.input.take());
        }
    });
    let input = input.expect("form fixture has an input");

    let mut rt = crate::Runtime::new(State { skip: 0, boom: false }, boom_view, (160.0, 120.0), Env::new(true, 1.0));
    rt.enable_key_warnings();
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 55.0));
    rt.frame(1.0 / 60.0);
    rt.core_mut().commit.virtual_inputs.insert("root/scroll/rows/row-0/inp".to_owned(), input);

    let list_path = "root/scroll/rows";
    let scroll_id = rt.core().tree.path_ids["root/scroll"];
    let keys0: Vec<String> = rt.core().commit.virtuals[list_path].keys.iter().map(|k| k.as_str().to_owned()).collect();
    let offset0 = rt.core().scroll.scrolls[&scroll_id].offset;
    let dups0 = rt.duplicate_keys().to_vec();
    let warns0 = rt.key_warnings().map(<[String]>::to_vec);
    let next_id0 = rt.core().tree.next_id;
    let path_ids_len0 = rt.core().tree.path_ids.len();

    rt.update(|s, tx| {
        s.skip = 2;
        s.boom = true;
        tx.instant();
    });
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = rt.content_height();
    }));
    assert!(res.is_err(), "unrecovered probe panic must propagate");

    let keys_after: Vec<String> = rt.core().commit.virtuals[list_path].keys.iter().map(|k| k.as_str().to_owned()).collect();
    assert_eq!(keys_after, keys0, "unwind must roll back virtuals");
    assert_eq!(rt.core().scroll.scrolls[&scroll_id].offset, offset0, "unwind must roll back scroll offset");
    assert!(rt.core().commit.virtual_inputs.contains_key("root/scroll/rows/row-0/inp"), "unwind must restore virtual_inputs");
    assert_eq!(rt.duplicate_keys(), dups0.as_slice(), "unwind must restore duplicate_keys");
    assert_eq!(rt.key_warnings(), warns0.as_deref(), "unwind must restore key_warnings");
    assert_eq!(rt.core().tree.next_id, next_id0, "unwind must restore next_id");
    assert_eq!(rt.core().tree.path_ids.len(), path_ids_len0, "unwind must restore path_ids");
    assert_node_index_matches_tree(rt.core());

    // Also exercise an unwind on Pass 2 (after Pass 1 already flattened/solved new node identities).
    struct RetryState {
        boom: bool,
        calls: std::cell::Cell<u32>,
    }
    fn retry_view(s: &RetryState, _: &mut crate::Cx<RetryState>) -> crate::El {
        let n = s.calls.get() + 1;
        s.calls.set(n);
        if s.boom && n >= 2 {
            panic!("unrecovered probe pass2 boom");
        }
        let mut root = crate::col().key("root").size(160.0, 200.0);
        if s.boom {
            root = root.child(crate::el().key("probe-only").size(10.0, 10.0)).child(
                crate::col()
                    .key("scroll")
                    .size(160.0, 200.0)
                    .scroll(crate::ScrollSpec { stick_bottom: false })
                    .child(
                        crate::col()
                            .key("rows")
                            .w_full()
                            .growth(crate::GrowthSpec::default())
                            .virtual_rows(
                                300,
                                500.0,
                                |_: &RetryState, i| format!("r-{i}").into(),
                                |_: &RetryState, _| crate::el().w_full().h(1.0),
                            ),
                    ),
            );
        } else {
            root = root.child(crate::el().key("steady").size(10.0, 10.0));
        }
        root
    }

    let mut rrt = crate::Runtime::new(
        RetryState { boom: false, calls: std::cell::Cell::new(0) },
        retry_view,
        (160.0, 200.0),
        Env::new(true, 1.0),
    );
    rrt.frame(0.0);
    let r_next0 = rrt.core().tree.next_id;
    let r_paths0 = rrt.core().tree.path_ids.len();
    rrt.update(|s, _| {
        s.boom = true;
        s.calls.set(0);
    });
    let r_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = rrt.content_height();
    }));
    assert!(r_res.is_err(), "pass-2 probe panic must propagate");
    assert_eq!(rrt.core().tree.next_id, r_next0, "pass-2 unwind must restore next_id");
    assert_eq!(rrt.core().tree.path_ids.len(), r_paths0, "pass-2 unwind must restore path_ids");
    assert!(!rrt.core().tree.path_ids.contains_key("root/probe-only"), "pass-2 unwind must strip probe-only path_id");
    assert!(rrt.core().commit.virtuals.is_empty(), "pass-2 unwind must drop temporary probe virtual list");
    assert_node_index_matches_tree(rrt.core());
}

#[cfg(not(panic = "abort"))]
#[test]
fn non_committing_probe_panic_preserves_committed_panic_boundary() {
    struct State {
        card_broken: bool,
        probe_boom: bool,
        probe_card: bool,
        card_runs: std::cell::Cell<u32>,
    }

    fn b_view(s: &State, _: &mut crate::Cx<State>) -> crate::El {
        let card = crate::panic_boundary(
            "card",
            0u32,
            || {
                s.card_runs.set(s.card_runs.get() + 1);
                if s.card_broken {
                    panic!("card boom");
                }
                crate::el().key("card-ok").size(40.0, 20.0)
            },
            |_| crate::el().key("card-fb").size(40.0, 20.0),
        );
        let mut root = crate::col().key("root").size(160.0, 80.0).child(card);
        if s.probe_card {
            root = root.child(crate::panic_boundary(
                "probe-card",
                0u32,
                || panic!("probe boundary boom"),
                |_| crate::el().key("probe-card-fb").size(20.0, 20.0),
            ));
        }
        if s.probe_boom {
            panic!("unrelated probe boom");
        }
        root.child(crate::el().key("sib-ok").size(20.0, 20.0))
    }

    let mut rt = crate::Runtime::new(
        State {
            card_broken: true,
            probe_boom: false,
            probe_card: false,
            card_runs: std::cell::Cell::new(0),
        },
        b_view,
        (160.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.core().commit.panic.has_tracked_boundary("card"));
    assert_eq!(rt.core().commit.panic.tracked_boundary_count(), 1);
    assert_eq!(rt.state.card_runs.get(), 1);

    // Clear the underlying fault while keeping reset key 0 so "card" must stay latched unless
    // its committed boundary entry is lost.
    rt.update(|s, _| {
        s.card_broken = false;
        s.probe_card = true;
        s.probe_boom = false;
    });
    let _ = rt.content_height();
    assert!(rt.core().commit.panic.has_tracked_boundary("card"));
    assert!(!rt.core().commit.panic.has_tracked_boundary("probe-card"));
    assert_eq!(rt.core().commit.panic.tracked_boundary_count(), 1);

    // Recovered probe panic must preserve the committed boundary.
    rt.core_mut().commit.panic.set_enabled(true);
    rt.update(|s, _| s.probe_boom = true);
    let _ = rt.content_height();
    assert!(!rt.core().is_panicked());
    assert!(rt.core().commit.panic.has_tracked_boundary("card"));
    assert_eq!(rt.core().commit.panic.tracked_boundary_count(), 1);

    // Unrecovered unwinding probe panic must also preserve the committed boundary.
    rt.core_mut().commit.panic.set_enabled(false);
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = rt.content_height();
    }));
    assert!(res.is_err());
    assert!(rt.core().commit.panic.has_tracked_boundary("card"));
    assert_eq!(rt.core().commit.panic.tracked_boundary_count(), 1);

    // Next real frame still observes the latched "card" boundary without re-running its body.
    rt.update(|s, _| {
        s.probe_boom = false;
        s.probe_card = false;
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.core().commit.panic.has_tracked_boundary("card"));
    assert_eq!(rt.state.card_runs.get(), 1, "committed panic boundary stayed latched across probe panics");
}

#[derive(Debug, PartialEq, Eq)]
struct RollbackSnapshot {
    slot_cap: usize,
    live_len: usize,
    present_count: usize,
    root_slot: Option<usize>,
    app_root: usize,
    exiting_slots: Vec<usize>,
    alive_bits: Vec<u64>,
    topo: Vec<crate::runtime::types::SlotTopo>,
    root_origins: Vec<[u32; 2]>,
    local_overrides: Vec<(u64, [u32; 4])>,
    alive_nodes: Vec<(usize, rune_motion::NodeId, Option<usize>, rune_layout::SlotId, u32, u8, String)>,
    layout_slot_len: usize,
    layout_live_count: usize,
    layout_exiting_count: usize,
    layout_boxes: Vec<(usize, [u32; 8])>,
}

fn snapshot_tree_and_layout(core: &RuntimeCore) -> RollbackSnapshot {
    let tree = &core.tree;
    let layout = &core.commit.layout;
    let mut local_overrides: Vec<(u64, [u32; 4])> = tree
        .local_overrides
        .iter()
        .map(|(id, r)| (id.0, [r.x, r.y, r.w, r.h].map(f32::to_bits)))
        .collect();
    local_overrides.sort_unstable_by_key(|&(id, _)| id);
    let alive_nodes = tree
        .iter_slot_nodes()
        .map(|(slot, n)| {
            (slot, n.id, n.parent(), n.taffy, n.epoch, n.geom_flags.0, n.path.as_str().to_owned())
        })
        .collect();
    let layout_boxes = tree
        .iter_slot_nodes()
        .map(|(slot, n)| {
            let b = layout.box_layout(n.taffy);
            let bits = [b.x, b.y, b.w, b.h, b.inset[0], b.inset[1], b.inset[2], b.inset[3]]
                .map(f32::to_bits);
            (slot, bits)
        })
        .collect();
    RollbackSnapshot {
        slot_cap: tree.slot_cap(),
        live_len: tree.live_len(),
        present_count: tree.present_count(),
        root_slot: tree.root_slot(),
        app_root: tree.app_root(),
        exiting_slots: tree.exiting_slots_slice().to_vec(),
        alive_bits: tree.alive_bits().to_vec(),
        topo: tree.topo().to_vec(),
        root_origins: tree.root_origins.iter().map(|o| o.map(f32::to_bits)).collect(),
        local_overrides,
        alive_nodes,
        layout_slot_len: layout.slot_len(),
        layout_live_count: layout.live_count(),
        layout_exiting_count: layout.exiting_count(),
        layout_boxes,
    }
}

#[test]
fn discard_measured_rolls_back_full_retained_and_probe() {
    use crate::runtime::commit::relayout::CommitKind;

    struct State {
        items: Vec<(u32, f32)>,
        region_count: usize,
        region: crate::RetainedRegion,
    }

    fn rollback_view(s: &State, _: &mut crate::Cx<State>) -> crate::El {
        let panel = s
            .region
            .view("panel", |s: &State, _| {
                crate::row()
                    .key("body")
                    .w_full()
                    .h_full()
                    .gap(4.0)
                    .children((0..s.region_count).map(|i| {
                        crate::el().key(format!("rc-{i}")).size(12.0, 12.0).fill(crate::Color::WHITE)
                    }))
            })
            .size(220.0, 36.0);
        crate::col()
            .key("root")
            .size(240.0, 200.0)
            .child(panel)
            .children(s.items.iter().map(|&(id, h)| {
                crate::el().key(format!("item-{id}")).size(160.0, h).fill(crate::Color::WHITE)
            }))
    }

    let make_rt = |region_count: usize| {
        let mut rt = crate::Runtime::new(
            State {
                items: vec![(0, 20.0), (1, 20.0), (2, 20.0), (3, 20.0)],
                region_count,
                region: crate::RetainedRegion::new(),
            },
            rollback_view,
            (240.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt
    };

    // (a) Full Rebuild with free-slot reuse, updates, insertions, and removals.
    {
        let mut rt = make_rt(1);
        rt.update(|s, tx| {
            s.items.retain(|&(id, _)| id != 1);
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
        let snap = snapshot_tree_and_layout(rt.core());
        rt.update(|s, tx| {
            s.items = vec![(0, 34.0), (4, 18.0), (2, 20.0), (5, 22.0)];
            tx.instant();
        });
        let mut tx = crate::Tx::default();
        tx.instant();
        let (core, app) = rt.split_mut();
        let measured = core.measure_pass(&app, &tx, true);
        assert_eq!(measured.kind, CommitKind::Rebuild);
        core.discard_measured(measured);
        assert_eq!(snapshot_tree_and_layout(rt.core()), snap, "full rebuild rollback");
        assert_node_index_matches_tree(rt.core());
    }

    // (b) Retained partial commit with variable-size grow and shrink changes.
    for (from, to, label) in [(1usize, 4usize, "retained grow"), (4, 1, "retained shrink")] {
        let mut rt = make_rt(from);
        let snap = snapshot_tree_and_layout(rt.core());
        let _ = rt.update_retained(|s, tx| {
            s.region_count = to;
            tx.instant();
            s.region.invalidate();
        });
        let mut tx = crate::Tx::default();
        tx.instant();
        let (core, app) = rt.split_mut();
        core.commit.set_state_unchanged(true);
        let measured = core.measure_commit(&app, &tx);
        assert_eq!(measured.kind, CommitKind::Retained, "{label}: expected Retained");
        core.discard_measured(measured);
        assert_eq!(snapshot_tree_and_layout(rt.core()), snap, "{label} rollback");
        assert_node_index_matches_tree(rt.core());
    }

    // (c) Non-committing probe leaves committed state untouched and stashes spare_tree.
    {
        let mut rt = make_rt(1);
        assert!(rt.core().commit.spare_tree.is_none());
        let snap = snapshot_tree_and_layout(rt.core());
        rt.update(|s, tx| {
            s.items = vec![(0, 42.0), (9, 16.0)];
            s.region_count = 3;
            tx.instant();
        });
        let mut tx = crate::Tx::default();
        tx.instant();
        let (core, app) = rt.split_mut();
        let measured = core.measure_pass(&app, &tx, false);
        assert_eq!(measured.kind, CommitKind::Rebuild);
        core.discard_measured(measured);
        assert_eq!(snapshot_tree_and_layout(rt.core()), snap, "probe rollback");
        assert!(rt.core().commit.spare_tree.is_some(), "probe must stash spare_tree");
        assert_node_index_matches_tree(rt.core());
    }
}
