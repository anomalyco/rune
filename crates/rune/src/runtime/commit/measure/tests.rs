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
    let input = core.tree.nodes.iter_mut().find_map(|n| n.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some()).and_then(|r| r.input.take())).expect("the view has a field");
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

    let h1 = rt.content_height();
    let stats1 = rt
        .core()
        .commit
        .spare_layout
        .as_ref()
        .expect("spare_layout retained after non-committing probe")
        .storage_stats();
    assert_eq!(stats1.live_nodes, 0, "stashed spare_layout must retain zero live nodes");
    assert!(stats1.slot_capacity >= rt.core().tree.nodes.len());
    assert!(stats1.total_retained_bytes > 0);
    let bytes_with_spare = rt.core().commit.layout_and_virtuals_bytes();

    let h2 = rt.content_height();
    assert_eq!(h1.to_bits(), h2.to_bits());
    let stats2 = rt.core().commit.spare_layout.as_ref().unwrap().storage_stats();
    assert_eq!(stats2.live_nodes, 0);
    assert_eq!(stats2.slot_capacity, stats1.slot_capacity);

    rt.core_mut().commit.trim_unused(100.0);
    assert!(rt.core().commit.spare_layout.is_none(), "trim_unused drops spare_layout");
    assert!(rt.core().commit.layout_and_virtuals_bytes() < bytes_with_spare);

    let _ = rt.content_height();
    assert!(rt.core().commit.spare_layout.is_some());
    rt.core_mut().commit.rest();
    assert!(rt.core().commit.spare_layout.is_none(), "rest drops spare_layout");

    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = rt.content_height();
        assert!(rt.core().commit.spare_layout.is_some());
        rt.core_mut().on_memory_pressure(true, false);
        assert!(rt.core().commit.spare_layout.is_none(), "critical memory pressure drops spare_layout");
    }
}

fn assert_node_index_matches_tree(core: &RuntimeCore) {
    let nodes = &core.tree.nodes;
    assert_eq!(core.tree.node_index.len(), nodes.len(), "node_index len drifted from tree.nodes");
    assert!(core.tree.node_index.is_synced_len(nodes.len()), "node_index must remain synced after probe discard");
    for (i, n) in nodes.iter().enumerate() {
        assert_eq!(
            core.tree.node_index.get(&n.id).copied(),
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
    let len0 = rt.core().tree.nodes.len();

    rt.update(|s, _| *s = true);
    let _ = rt.content_height();

    assert_eq!(rt.core().tree.nodes.len(), len0);
    assert_node_index_matches_tree(rt.core());
    assert!(rt.core().tree.node_index.contains_key(&a_id));
    if let Some(&b_id) = rt.core().tree.path_ids.get("root/b") {
        assert!(!rt.core().tree.node_index.contains_key(&b_id), "uncommitted probe NodeId leaked into node_index");
    }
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
    assert_eq!(h0, Some(40.0));
    assert_eq!(off1, 40.0);

    rt.update(|h, tx| {
        *h = 64.0;
        tx.instant();
    });
    let _ = rt.content_height();

    assert_eq!(rt.core().commit.virtuals[list_path].measured_height(0), h0);
    assert_eq!(rt.core().commit.virtuals[list_path].item_offset(1), off1);

    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().commit.virtuals[list_path].measured_height(0), Some(64.0));
    assert_eq!(rt.core().commit.virtuals[list_path].item_offset(1), 64.0);
}
