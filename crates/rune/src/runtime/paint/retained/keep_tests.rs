//! Unit tests for:
//! - `PaintKeep` hits on descendants strictly inside `El::retained_layer` captures (bit-exact
//!   instances, marks, hits, wheel hits, help hits, drop hits, and overlay hits vs full repaint,
//!   including streaming appends inside a scrollable retained layer and late drop-target fallback)
//! - `PaintKeep::by_id` 1-step lookahead (new id >= `prev_max_id`, single removed node at
//!   `cursor + 1`) and suffix-only `by_id` population parity.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use std::collections::HashMap;

use rune_motion::NodeId;
use rune_paint::Instance;

use crate::present::{PopulatedRange, RetainedLayerId, RetainedLayerSpec, ScrollConfig};
use crate::{Color, Cx, El, Env, Runtime, ScrollSpec, TextStyle, col, el, row, text};

const BG: Color = Color { r: 0.08, g: 0.09, b: 0.12, a: 1.0 };
const CARD: Color = Color { r: 0.16, g: 0.20, b: 0.28, a: 1.0 };
const ACCENT: Color = Color { r: 0.30, g: 0.62, b: 0.94, a: 1.0 };

fn instances_bytes(slice: &[Instance]) -> Vec<u8> {
    bytemuck::cast_slice::<Instance, u8>(slice).to_vec()
}

#[derive(Clone)]
struct StreamState {
    rows: Vec<(u64, String)>,
    clicks: usize,
}

fn stream_view(s: &StreamState, _: &mut Cx<StreamState>) -> El {
    let spec = RetainedLayerSpec::new(RetainedLayerId(42)).with_scroll(ScrollConfig::vertical(
        PopulatedRange::vertical(0.0, 1_200.0),
        0.0,
    ));
    let mut list = col().key("list").w_full().gap(6.0).padding(6.0);
    for (idx, (id, body)) in s.rows.iter().enumerate() {
        let mut card = row()
            .key(format!("msg-{id}"))
            .size(280.0, 34.0)
            .padding(4.0)
            .gap(6.0)
            .fill(CARD)
            .on_press(|st: &mut StreamState| st.clicks += 1)
            .child(
                text(body.clone())
                    .key(format!("txt-{id}"))
                    .font(TextStyle::new(13.0, 400.0))
                    .color(Color::WHITE),
            )
            .child(
                el().key(format!("help-{id}"))
                    .size(18.0, 18.0)
                    .fill(ACCENT)
                    .help(format!("Tooltip {id}")),
            )
            .child(
                el().key(format!("ov-{id}"))
                    .size(12.0, 12.0)
                    .hit(),
            );
        if idx == 1 {
            card = card.child(
                col()
                    .key(format!("nested-wheel-{id}"))
                    .size(40.0, 24.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().key(format!("nested-inner-{id}")).size(40.0, 60.0).fill(ACCENT)),
            );
        }
        list = list.child(card);
    }

    el().w_full().h_full().fill(BG).child(
        col()
            .key("chat-scroller")
            .absolute(12.0, 12.0)
            .size(300.0, 240.0)
            .fill(BG)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(list)
            .retained_layer(spec),
    )
}

#[test]
fn retained_scroll_layer_keeps_descendants_bit_exact_during_streaming_appends() {
    let initial_rows = (0..6u64)
        .map(|i| (i, format!("Message #{i} steady content")))
        .collect::<Vec<_>>();
    let mut rt = Runtime::new(
        StreamState {
            rows: initial_rows,
            clicks: 0,
        },
        stream_view,
        (340.0, 280.0),
        Env::new(true, 1.5),
    );
    rt.set_paint_keep_strict(true);

    // Frame 0: cold paint records descendants tagged with the retained capture slot.
    let _ = rt.frame(0.0);
    let scroller_idx = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("chat-scroller"))
        .expect("scroller node");
    let msg0_idx = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("msg-0"))
        .expect("msg-0 node");
    assert!(
        !rt.core().paint.keep.or_init().recs[scroller_idx].keep(),
        "retained capture root must never be keepable so capture open/close always runs"
    );
    assert!(
        rt.core().paint.keep.or_init().recs[msg0_idx].keep(),
        "descendant strictly inside eligible retained layer must be keepable"
    );
    assert_ne!(
        rt.core().paint.keep.or_init().recs[msg0_idx].capture_slot(),
        0,
        "descendant PaintRec must be tagged with non-zero retained capture slot"
    );

    // Frame 1 (debug strict verify mode): mutate only the trailing streaming row and verify
    // `keep_check` passes with 0 mismatches while keeping unchanged rows inside the layer.
    rt.update(|s, _| {
        s.rows.last_mut().unwrap().1.push_str(" + token1");
    });
    let _ = rt.frame(1.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0, "strict verify inside retained layer must have 0 mismatches");
    assert!(
        rt.paint_keep_last_kept() >= 12,
        "unchanged rows inside retained scroll layer must hit PaintKeep (kept={})",
        rt.paint_keep_last_kept()
    );

    // Now enable real PaintKeep copy execution (`force_copy = true`) and stream both token edits
    // and newly appended rows, asserting bit-exact parity against a full fresh repaint on every step.
    rt.set_paint_keep_copies(true);
    for step in 2..6u64 {
        rt.update(|s, _| {
            if step % 2 == 0 {
                s.rows.last_mut().unwrap().1.push_str(&format!(" + tok{step}"));
            } else {
                let next_id = s.rows.len() as u64;
                s.rows.push((next_id, format!("Streamed row #{next_id}")));
            }
        });
        let _ = rt.frame(step as f64 / 60.0);
        assert_eq!(rt.paint_keep_mismatches(), 0);
        assert!(
            rt.paint_keep_last_kept() >= 12,
            "step {step}: expected PaintKeep copies inside retained layer, got {}",
            rt.paint_keep_last_kept()
        );

        let kept_instances = instances_bytes(&rt.core().instances);
        let kept_hits = rt.core().hit.hits.clone();
        let kept_wheels = rt.core().hit.wheel_hits.clone();
        let kept_helps = rt.core().hit.help_hits.clone();
        let kept_drops = rt.core().hit.drop_hits.clone();
        let kept_overlays = rt.core().hit.overlay_hits.clone();
        let kept_content = rt
            .present_layer_content(RetainedLayerId(42))
            .expect("retained content")
            .clone();

        // A second `build()` in the same frame forces PaintKeep off (full fresh repaint on the same atlas).
        rt.core_mut().build();
        assert!(!rt.core().paint.keep.or_init().on, "same-frame rebuild must run a full fresh repaint");

        let fresh_content = rt
            .present_layer_content(RetainedLayerId(42))
            .expect("fresh retained content");
        assert_eq!(
            kept_instances,
            instances_bytes(&rt.core().instances),
            "step {step}: composited instances must match full repaint bit-for-bit"
        );
        assert_eq!(
            instances_bytes(&kept_content.instances),
            instances_bytes(&fresh_content.instances),
            "step {step}: retained layer instances must match full repaint bit-for-bit"
        );
        assert_eq!(kept_hits, rt.core().hit.hits, "step {step}: base hits must match");
        assert_eq!(kept_wheels, rt.core().hit.wheel_hits, "step {step}: base wheel hits must match");
        assert_eq!(kept_helps, rt.core().hit.help_hits, "step {step}: base help hits must match");
        assert_eq!(kept_drops, rt.core().hit.drop_hits, "step {step}: base drop hits must match");
        assert_eq!(kept_overlays, rt.core().hit.overlay_hits, "step {step}: overlay hits must match");
        assert_eq!(kept_content.targets, fresh_content.targets, "step {step}: retained targets must match");
        assert_eq!(kept_content.wheel_targets, fresh_content.wheel_targets, "step {step}: retained wheel targets must match");
        assert_eq!(kept_content.help_targets, fresh_content.help_targets, "step {step}: retained help targets must match");
        assert_eq!(kept_content.overlay_local_rects, fresh_content.overlay_local_rects, "step {step}: retained overlay rects must match");
    }
}

#[test]
fn retained_layer_keep_preserves_marks_and_handles_late_drop_fallback() {
    struct State {
        label: String,
        enable_drop: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut inner = col()
            .key("retained-card")
            .size(220.0, 120.0)
            .padding(8.0)
            .gap(6.0)
            .fill(CARD)
            .child(
                row()
                    .key("steady-row")
                    .size(180.0, 28.0)
                    .fill(ACCENT)
                    .on_press(|_: &mut State| {})
                    .help("Steady")
                    .hit()
                    .child(text("Steady label").key("steady-txt").color(Color::WHITE)),
            )
            .child(
                text(s.label.clone())
                    .key("changing-txt")
                    .color(Color::WHITE),
            );
        if s.enable_drop {
            inner = inner.child(
                el().key("drop-zone")
                    .size(100.0, 24.0)
                    .fill(ACCENT)
                    .on_drop_text(|_: &mut State, _, _| {}),
            );
        }
        el().w_full()
            .h_full()
            .fill(BG)
            .child(inner.retained_layer(RetainedLayerSpec::new(RetainedLayerId(7))))
    }

    let mut rt = Runtime::new(
        State {
            label: "v1".to_owned(),
            enable_drop: false,
        },
        view,
        (260.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().track_marks = true;
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);

    let _ = rt.frame(0.0);
    assert!(
        rt.present_layer_content(RetainedLayerId(7))
            .and_then(|c| c.marks.as_ref())
            .is_some(),
        "track_marks must populate retained content.marks"
    );

    // Frame 1: mutate sibling text -> `steady-row` copies from retained content including marks.
    rt.update(|s, _| s.label = "v2".to_owned());
    let _ = rt.frame(1.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    assert!(rt.paint_keep_last_kept() >= 2, "steady-row must copy inside retained layer");

    let kept_marks = rt.core().marks.clone();
    let kept_inst = instances_bytes(&rt.core().instances);
    rt.core_mut().build();
    assert_eq!(kept_inst, instances_bytes(&rt.core().instances));
    assert_eq!(kept_marks, rt.core().marks);

    // Frame 2: mount a drop target inside the retained layer -> triggers late fallback via
    // `drop_hits > drop_start`, while `steady-row` may still copy prior to fallback close.
    rt.update(|s, _| s.enable_drop = true);
    let _ = rt.frame(2.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    assert!(
        rt.present_layer_content(RetainedLayerId(7)).is_none(),
        "drop target inside retained layer must trigger fallback"
    );
    let fb_inst = instances_bytes(&rt.core().instances);
    let fb_drops = rt.core().hit.drop_hits.clone();
    assert!(!fb_drops.is_empty(), "fallback must preserve drop_hits");
    let steady_idx = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("steady-row"))
        .expect("steady-row");
    assert!(
        !rt.core().paint.keep.or_init().recs[steady_idx].keep(),
        "late fallback must invalidate kept descendant records for the next frame"
    );

    rt.core_mut().build();
    assert_eq!(fb_inst, instances_bytes(&rt.core().instances));
    assert_eq!(fb_drops, rt.core().hit.drop_hits);
}

fn reference_old_indices(nodes: &[crate::runtime::types::Node], prev: &[super::super::keep::PaintRec]) -> Vec<u32> {
    let map: HashMap<NodeId, u32> = prev
        .iter()
        .enumerate()
        .map(|(o, r)| (r.id, o as u32))
        .collect();
    nodes
        .iter()
        .map(|n| map.get(&n.id).copied().unwrap_or(u32::MAX))
        .collect()
}

#[test]
fn by_id_lookahead_and_suffix_population_match_full_map_lookup() {
    struct ListState {
        ids: Vec<u64>,
    }
    fn view(s: &ListState, _: &mut Cx<ListState>) -> El {
        let mut root = col().key("root").w_full().h_full().fill(BG);
        for &id in &s.ids {
            root = root.child(el().key(format!("item-{id}")).size(80.0, 12.0).fill(CARD));
        }
        root
    }

    let mut rt = Runtime::new(
        ListState {
            ids: (0..24u64).collect(),
        },
        view,
        (200.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);

    // Frame 0 & Frame 1: steady baseline -> cursor hits every node, `by_id` stays empty.
    let _ = rt.frame(0.0);
    let _ = rt.frame(1.0 / 60.0);
    assert!(rt.core().paint.keep.or_init().by_id.is_empty());

    // Frame 2: append 2 brand-new rows (`id.0 >= prev_max_id`) -> 1-step new-id fast path skips `by_id`.
    rt.update(|s, _| {
        s.ids.push(100);
        s.ids.push(101);
    });
    let _ = rt.frame(2.0 / 60.0);
    assert!(
        rt.core().paint.keep.or_init().by_id.is_empty(),
        "appending new nodes (id >= prev_max_id) must not populate by_id"
    );
    assert_eq!(
        rt.core().paint.keep.or_init().old,
        reference_old_indices(&rt.core().tree.nodes, &rt.core().paint.keep.or_init().prev),
        "append frame `old` indices must match full-map reference"
    );

    // Frame 3: remove 1 middle row -> 1-step `cursor + 1` lookahead skips `by_id`.
    rt.update(|s, tx| {
        s.ids.remove(12);
        tx.instant();
    });
    let _ = rt.frame(3.0 / 60.0);
    assert!(
        rt.core().paint.keep.or_init().by_id.is_empty(),
        "removing a single node must resolve via cursor+1 lookahead without populating by_id"
    );
    assert_eq!(
        rt.core().paint.keep.or_init().old,
        reference_old_indices(&rt.core().tree.nodes, &rt.core().paint.keep.or_init().prev),
        "single-removal frame `old` indices must match full-map reference"
    );

    // Frame 4: swap two adjacent rows near the end -> falls back to `by_id` over ONLY the unvisited
    // suffix (`by_id.len() < prev.len()`), while still matching full-map lookup 100% identically.
    rt.update(|s, _| {
        let len = s.ids.len();
        s.ids.swap(len - 3, len - 2);
    });
    let _ = rt.frame(4.0 / 60.0);
    let by_id_len = rt.core().paint.keep.or_init().by_id.len();
    let prev_len = rt.core().paint.keep.or_init().prev.len();
    assert!(
        by_id_len > 0 && by_id_len < prev_len / 2,
        "late swap must populate only the unvisited suffix of by_id (got {by_id_len} of {prev_len})"
    );
    assert_eq!(
        rt.core().paint.keep.or_init().old,
        reference_old_indices(&rt.core().tree.nodes, &rt.core().paint.keep.or_init().prev),
        "late-swap frame `old` indices must match full-map reference"
    );
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

#[test]
fn retained_capture_root_isolation_fold_unmarks_single_child() {
    struct IsoState {
        alpha: f32,
        tick: u32,
    }
    fn view(s: &IsoState, _: &mut Cx<IsoState>) -> El {
        el().w_full()
            .h_full()
            .fill(BG)
            .child(
                el().key("iso-root")
                    .size(140.0, 60.0)
                    .layer_opacity(s.alpha)
                    .child(el().key("lone-child").size(100.0, 40.0).fill(ACCENT))
                    .retained_layer(RetainedLayerSpec::new(RetainedLayerId(51))),
            )
            .child(text(format!("t={}", s.tick)).key("iso-tick").color(Color::WHITE))
    }

    let mut rt = Runtime::new(
        IsoState { alpha: 0.5, tick: 0 },
        view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);

    let _ = rt.frame(0.0);
    let child_idx = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("lone-child"))
        .expect("lone-child");
    let content0 = rt
        .present_layer_content(RetainedLayerId(51))
        .expect("retained iso layer");
    assert_eq!(
        content0.instances.len(),
        1,
        "isolation layer on capture root must fold into its single child primitive"
    );
    assert!(
        !rt.core().paint.keep.or_init().recs[child_idx].keep(),
        "folding capture root isolation layer must unmark and invalidate its single child"
    );

    rt.set_paint_keep_copies(true);
    rt.update(|s, _| {
        s.alpha = 0.25;
        s.tick += 1;
    });
    let _ = rt.frame(1.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    let kept_inst = instances_bytes(&rt.core().instances);
    let kept_retained = instances_bytes(
        &rt.present_layer_content(RetainedLayerId(51))
            .expect("retained iso layer frame 1")
            .instances,
    );
    rt.core_mut().build();
    assert_eq!(kept_inst, instances_bytes(&rt.core().instances));
    assert_eq!(
        kept_retained,
        instances_bytes(
            &rt.present_layer_content(RetainedLayerId(51))
                .expect("fresh iso layer")
                .instances
        )
    );
}

#[test]
fn moving_keyed_subtree_into_out_of_and_between_retained_layers_stays_strict_exact() {
    struct MoveState {
        mode: u8,
        tick: u32,
    }
    fn view(s: &MoveState, _: &mut Cx<MoveState>) -> El {
        let mover = || {
            row()
                .key("mover")
                .size(120.0, 28.0)
                .fill(CARD)
                .on_press(|st: &mut MoveState| st.tick += 1)
                .help("Moved tooltip")
                .hit()
                .child(text("Moving payload").key("mover-txt").color(Color::WHITE))
        };
        let mut layer_a = col().key("layer-a").size(140.0, 48.0).fill(BG);
        let mut layer_b = col().key("layer-b").size(140.0, 48.0).fill(BG);
        if s.mode == 1 {
            layer_a = layer_a.child(mover());
        } else if s.mode == 2 {
            layer_b = layer_b.child(mover());
        }
        let mut root = col()
            .w_full()
            .h_full()
            .gap(6.0)
            .fill(BG)
            .child(text(format!("tick-{}", s.tick)).key("ticker").color(Color::WHITE))
            .child(layer_a.retained_layer(RetainedLayerSpec::new(RetainedLayerId(10))))
            .child(layer_b.retained_layer(RetainedLayerSpec::new(RetainedLayerId(20))));
        if s.mode == 0 || s.mode == 3 {
            root = root.child(mover());
        }
        root
    }

    let mut rt = Runtime::new(
        MoveState { mode: 0, tick: 0 },
        view,
        (220.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    let _ = rt.frame(0.0);

    let sequence = [0u8, 1, 1, 2, 2, 3, 3];
    for (step, &next_mode) in sequence.iter().enumerate() {
        let same_container = step == 0 || sequence[step - 1] == next_mode;
        let copy_mode = step % 2 == 1;
        rt.set_paint_keep_copies(copy_mode);
        rt.update(|s, tx| {
            s.mode = next_mode;
            s.tick += 1;
            tx.instant();
        });
        let _ = rt.frame((step + 1) as f64 / 60.0);
        assert_eq!(rt.paint_keep_mismatches(), 0, "step {step} mode {next_mode}");
        if same_container {
            assert!(
                rt.paint_keep_last_kept() >= 2,
                "step {step} staying in mode {next_mode} must keep mover subtree (kept={})",
                rt.paint_keep_last_kept()
            );
        }
        let kept_inst = instances_bytes(&rt.core().instances);
        let kept_hits = rt.core().hit.hits.clone();
        let kept_helps = rt.core().hit.help_hits.clone();
        let kept_overlays = rt.core().hit.overlay_hits.clone();
        rt.core_mut().build();
        assert_eq!(kept_inst, instances_bytes(&rt.core().instances), "step {step} instances");
        assert_eq!(kept_hits, rt.core().hit.hits, "step {step} hits");
        assert_eq!(kept_helps, rt.core().hit.help_hits, "step {step} helps");
        assert_eq!(kept_overlays, rt.core().hit.overlay_hits, "step {step} overlays");
    }
}

#[test]
fn retained_scroll_shift_and_unseen_nowrap_text_stay_strict_exact() {
    struct ScrollShiftState {
        pop_max_y: f32,
        tick: u32,
    }
    fn view(s: &ScrollShiftState, _: &mut Cx<ScrollShiftState>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(61)).with_scroll(
            ScrollConfig::vertical(PopulatedRange::vertical(0.0, s.pop_max_y), 0.0),
        );
        let mut list = col().key("shift-list").w_full().gap(4.0).padding(4.0);
        for i in 0..10u32 {
            list = list.child(
                row()
                    .key(format!("srow-{i}"))
                    .size(200.0, 26.0)
                    .fill(CARD)
                    .on_press(|st: &mut ScrollShiftState| st.tick += 1)
                    .child(
                        text(format!("Scroll row #{i}"))
                            .key(format!("stxt-{i}"))
                            .font(TextStyle::new(12.0, 400.0))
                            .color(Color::WHITE),
                    ),
            );
        }
        list = list.child(
            el().key("nowrap-box")
                .size(12.0, 22.0)
                .child(
                    text("Very long nowrap text that overflows horizontally beyond its tiny box")
                        .key("nowrap-txt")
                        .font(TextStyle::new(12.0, 400.0))
                        .color(Color::WHITE)
                        .line_layouts(vec![crate::text::LineLayout {
                            first_line_x: 0.0,
                            wrap_x: 0.0,
                            nowrap: true,
                        }]),
                ),
        );
        el().w_full()
            .h_full()
            .fill(BG)
            .child(
                col()
                    .key("shift-scroller")
                    .absolute(8.0, 8.0)
                    .size(220.0, 120.0)
                    .fill(BG)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(list)
                    .retained_layer(spec),
            )
            .child(text(format!("t={}", s.tick)).key("shift-tick").color(Color::WHITE))
    }

    let mut rt = Runtime::new(
        ScrollShiftState {
            pop_max_y: 260.0,
            tick: 0,
        },
        view,
        (260.0, 180.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    let _ = rt.frame(0.0);

    // Frame 1 (strict verify mode): scroll and grow populated range (`cull_rect_px` changes).
    rt.update(|s, tx| {
        s.pop_max_y = 600.0;
        s.tick += 1;
        tx.scroll_to_y("shift-scroller", 40.0);
    });
    let _ = rt.frame(1.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0, "scroll shift strict verify must pass");
    assert!(rt.paint_keep_last_kept() > 0, "scroll shift inside retained layer must keep rows");

    // Frame 2 (real copy mode): scroll further and expand cull window again, verify bit-exact parity.
    rt.set_paint_keep_copies(true);
    rt.update(|s, tx| {
        s.pop_max_y = 900.0;
        s.tick += 1;
        tx.scroll_to_y("shift-scroller", 80.0);
    });
    let _ = rt.frame(2.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    assert!(rt.paint_keep_last_kept() > 0);
    let kept_inst = instances_bytes(&rt.core().instances);
    let kept_content = rt
        .present_layer_content(RetainedLayerId(61))
        .expect("retained scroll content")
        .clone();
    rt.core_mut().build();
    let fresh_content = rt
        .present_layer_content(RetainedLayerId(61))
        .expect("fresh scroll content");
    assert_eq!(kept_inst, instances_bytes(&rt.core().instances));
    assert_eq!(
        instances_bytes(&kept_content.instances),
        instances_bytes(&fresh_content.instances)
    );
    assert_eq!(kept_content.targets, fresh_content.targets);
}

#[test]
fn retained_layer_keeps_gpu_dot_cycle_descendant_and_repaints_on_scroll_shift() {
    use crate::{Cycle, DotCycle, DotCycleDot};

    const STOPS: &[(f32, f32)] = &[(0.0, 1.0), (0.5, 0.2), (1.0, 1.0)];
    static DOTS: [DotCycleDot; 4] = [
        DotCycleDot {
            x: 2.0,
            y: 2.0,
            size: 3.0,
            radius: 0.5,
            still: 0.5,
            cycle: Some(Cycle { period: 1.0, phase: 0.0, stops: STOPS, still: 0.5, fps: 30.0 }),
        },
        DotCycleDot {
            x: 10.0,
            y: 2.0,
            size: 3.0,
            radius: 0.5,
            still: 0.5,
            cycle: Some(Cycle { period: 1.0, phase: 0.25, stops: STOPS, still: 0.5, fps: 30.0 }),
        },
        DotCycleDot {
            x: 2.0,
            y: 10.0,
            size: 3.0,
            radius: 0.5,
            still: 0.5,
            cycle: Some(Cycle { period: 1.0, phase: 0.5, stops: STOPS, still: 0.5, fps: 30.0 }),
        },
        DotCycleDot {
            x: 10.0,
            y: 10.0,
            size: 3.0,
            radius: 0.5,
            still: 0.5,
            cycle: None,
        },
    ];

    struct DotState {
        label: String,
    }
    fn view(s: &DotState, _: &mut Cx<DotState>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(71)).with_scroll(
            ScrollConfig::vertical(PopulatedRange::vertical(0.0, 600.0), 0.0),
        );
        let dot_row = row()
            .key("dot-row")
            .size(200.0, 28.0)
            .fill(CARD)
            .child(
                el().key("dot-spinner")
                    .size(16.0, 16.0)
                    .pixel_snap(false)
                    .dot_cycle(DotCycle {
                        view: 16.0,
                        color: ACCENT,
                        fps: 30.0,
                        dots: &DOTS,
                        essential: false,
                    }),
            );
        let list = col()
            .key("dot-list")
            .w_full()
            .gap(6.0)
            .padding(6.0)
            .child(dot_row)
            .child(
                row()
                    .key("dot-label-row")
                    .size(200.0, 28.0)
                    .fill(CARD)
                    .child(text(s.label.clone()).key("dot-label").color(Color::WHITE)),
            )
            .child(el().key("dot-spacer").size(200.0, 260.0).fill(BG));
        el().w_full().h_full().fill(BG).child(
            col()
                .key("dot-scroller")
                .absolute(8.0, 8.0)
                .size(240.0, 120.0)
                .fill(BG)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list)
                .retained_layer(spec),
        )
    }

    let mut rt = Runtime::new(
        DotState {
            label: "frame-0".to_owned(),
        },
        view,
        (280.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    let _ = rt.frame(0.0);

    // Frame 1: unshifted keep copies `dot-row` and resamples its GPU dots at the new clock.
    rt.set_paint_keep_copies(true);
    rt.update(|s, _| s.label = "frame-1".to_owned());
    let _ = rt.frame(1.0 / 30.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    assert!(
        rt.paint_keep_last_kept() >= 2,
        "unshifted dot-row inside retained layer must copy & resample GPU dots (kept={})",
        rt.paint_keep_last_kept()
    );
    let kept_inst = instances_bytes(&rt.core().instances);
    let kept_retained = instances_bytes(
        &rt.present_layer_content(RetainedLayerId(71))
            .expect("retained dot content")
            .instances,
    );
    rt.core_mut().build();
    assert_eq!(kept_inst, instances_bytes(&rt.core().instances));
    assert_eq!(
        kept_retained,
        instances_bytes(
            &rt.present_layer_content(RetainedLayerId(71))
                .expect("fresh dot content")
                .instances
        )
    );

    // Frame 2: scroll shifts the retained viewport; `dot-row` must repaint fresh so viewport-edge
    // wake visibility stays exact while matching a full repaint bit-for-bit.
    rt.update(|_, tx| tx.scroll_to_y("dot-scroller", 30.0));
    let _ = rt.frame(2.0 / 30.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    let shifted_inst = instances_bytes(&rt.core().instances);
    rt.core_mut().build();
    assert_eq!(shifted_inst, instances_bytes(&rt.core().instances));
}

#[test]
fn unseen_offscreen_text_rows_and_partial_clipped_text_preserve_paint_keep_in_virtual_capture() {
    struct VirtState { tick: u32 }
    fn view(s: &VirtState, _: &mut Cx<VirtState>) -> El {
        let body: String = (0..40)
            .map(|k| format!("Paragraph line {k:02} spanning across the capture cull boundary"))
            .collect::<Vec<_>>()
            .join("\n");
        let spec = RetainedLayerSpec::new(RetainedLayerId(81)).with_scroll(
            ScrollConfig::vertical(PopulatedRange::vertical(0.0, 2400.0), 0.0),
        );
        let list = col().key("vlist").w_full().growth(crate::GrowthSpec::default())
            .virtual_overscan(0.25, 0.25)
            .virtual_rows(
                40,
                40.0,
                |_: &VirtState, i| format!("vr-{i}").into(),
                move |_: &VirtState, i| {
                    if i == 3 {
                        row().w_full().gap(6.0)
                            .child(el().key("tall-badge").size(28.0, 24.0).fill(ACCENT)
                                .child(text("OK").key("tall-badge-txt").color(Color::WHITE)))
                            .child(text(body.clone()).key("tall-para").w(170.0).wrap()
                                .font(TextStyle::new(12.0, 400.0)).color(Color::WHITE))
                    } else {
                        row().size(200.0, 36.0).fill(CARD)
                            .child(text(format!("Virtual text row #{i}")).key(format!("vtxt-{i}"))
                                .font(TextStyle::new(12.0, 400.0)).color(Color::WHITE))
                    }
                },
            );
        el().w_full().h_full().fill(BG)
            .child(col().key("vscroller").absolute(8.0, 8.0).size(220.0, 140.0).fill(BG)
                .scroll(ScrollSpec { stick_bottom: false }).child(list).retained_layer(spec))
            .child(text(format!("t={}", s.tick)).key("vtick").color(Color::WHITE))
    }

    let mut rt = Runtime::new(VirtState { tick: 0 }, view, (260.0, 200.0), Env::new(true, 1.0));
    rt.set_paint_keep_strict(true);
    let _ = rt.frame(0.0);
    for _ in 0..4 { if !rt.frame(1.0 / 60.0) { break; } }

    let tall_row_idx = rt.core().tree.nodes.iter()
        .position(|n| n.key.as_deref() == Some("vr-3")).expect("vr-3 mounted");
    assert!(
        rt.core().paint.keep.or_init().recs[tall_row_idx].keep(),
        "omitted clipped text lines outside cull_rect_px must not clear PaintRec::keep on ancestor row"
    );
    let cov0 = rt.present_layer_content(RetainedLayerId(81)).expect("retained content").painted_coverage;

    // Frame 1 (unshifted tick): tall-row copies cleanly AND preserves exact PaintedCoverage.
    rt.set_paint_keep_copies(true);
    rt.update(|s, _| s.tick += 1);
    let _ = rt.frame(1.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    assert!(rt.paint_keep_last_kept() > 0, "unshifted virtual capture must reuse PaintKeep");
    let cov1 = rt.present_layer_content(RetainedLayerId(81)).expect("kept content").painted_coverage;
    assert_eq!(cov1.painted_interval, cov0.painted_interval, "unshifted copy must replay partial coverage");

    // Frame 2: scroll down so clipped text lines enter view while clean siblings and unseen
    // offscreen text rows stay PaintKeep-reusable with stable virtual `cull_rect_px`.
    rt.update(|s, tx| { s.tick += 1; tx.scroll_to_instant("vscroller", 0.0, 32.0); });
    let _ = rt.frame(2.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    assert!(rt.paint_keep_last_kept() > 0, "scrolled virtual rows must reuse PaintKeep");
    let kept_inst = instances_bytes(&rt.core().instances);
    let kept_content = rt.present_layer_content(RetainedLayerId(81)).expect("scrolled content").clone();
    rt.core_mut().build();
    let fresh_content = rt.present_layer_content(RetainedLayerId(81)).expect("fresh scrolled content");
    assert_eq!(kept_inst, instances_bytes(&rt.core().instances));
    assert_eq!(instances_bytes(&kept_content.instances), instances_bytes(&fresh_content.instances));
}

#[test]
fn localized_retained_fallback_retry_preserves_paint_keep_for_unrelated_clean_subtrees() {
    struct RetryState { trigger_fade_retry: bool, tick: u32 }
    fn view(s: &RetryState, _: &mut Cx<RetryState>) -> El {
        let mut inner = el().key("retry-inner").absolute(0.0, -2.0).size(140.0, 120.0);
        inner = if s.trigger_fade_retry {
            inner.clip_fade(0.0, 24.0, 0.0, 0.0).child(
                el().absolute(0.0, 1.0).size(140.0, 119.0).clip_fade(0.0, 0.0, 0.0, 0.0)
                    .child(el().size(40.0, 40.0).fill(ACCENT)),
            )
        } else {
            inner.child(el().size(40.0, 40.0).fill(ACCENT))
        };
        el().w_full().h_full().fill(BG)
            .child(col().key("clean-sidebar").absolute(0.0, 0.0).size(80.0, 140.0).fill(CARD)
                .child(text("Sidebar").key("sb-title").color(Color::WHITE))
                .child(text("Steady item").key("sb-item").color(Color::WHITE)))
            .child(el().key("retry-host").absolute(90.0, 40.0).size(140.0, 120.0)
                .clip_fade(0.0, 0.0, 0.0, 0.0)
                .child(inner.retained_layer(RetainedLayerSpec::new(RetainedLayerId(82)))))
            .child(text(format!("t={}", s.tick)).key("rtick").color(Color::WHITE))
    }

    let mut rt = Runtime::new(
        RetryState { trigger_fade_retry: false, tick: 0 }, view, (260.0, 200.0), Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    let _ = rt.frame(0.0);

    // Frame 1: localized fallback retry on RetainedLayerId(82) keeps PaintKeep on for clean-sidebar.
    rt.update(|s, _| { s.trigger_fade_retry = true; s.tick += 1; });
    let _ = rt.frame(1.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    assert!(
        rt.core().paint.present.as_deref()
            .is_some_and(|b| b.fallback_fresh_ids.iter().any(|&(id, _)| id == RetainedLayerId(82))),
        "expected localized retained fallback retry on RetainedLayerId(82)"
    );
    assert!(
        rt.paint_keep_last_kept() >= 3,
        "clean-sidebar must stay PaintKeep-reused across localized fallback retry (kept={})",
        rt.paint_keep_last_kept()
    );
    let retry_inst = instances_bytes(&rt.core().instances);
    rt.core_mut().build();
    assert_eq!(retry_inst, instances_bytes(&rt.core().instances));
}

#[test]
fn localized_retained_fallback_retry_preserves_unrelated_folded_owner() {
    use crate::runtime::paint::keep::{SCAN_CLEAN, SCAN_LAYOUT_CAND};
    struct RetryState { trigger_fade_retry: bool, tick: u32 }
    fn view(s: &RetryState, _: &mut Cx<RetryState>) -> El {
        let mut inner = el().key("retry-inner").absolute(0.0, -2.0).size(140.0, 120.0);
        inner = if s.trigger_fade_retry {
            inner.clip_fade(0.0, 24.0, 0.0, 0.0).child(
                el().absolute(0.0, 1.0).size(140.0, 119.0).clip_fade(0.0, 0.0, 0.0, 0.0)
                    .child(el().size(40.0, 40.0).fill(ACCENT)),
            )
        } else {
            inner.child(el().size(40.0, 40.0).fill(ACCENT))
        };
        let fold_wrap = col().key("fold-wrap").absolute(0.0, 40.0).size(40.0, 20.0)
            .layer_opacity(0.5)
            .child(crate::memo("fold-box", (), || {
                el().key("fold-box").size(40.0, 20.0).fill(Color::WHITE)
            }));
        el().w_full().h_full().fill(BG)
            .child(fold_wrap)
            .child(el().key("retry-host").absolute(90.0, 40.0).size(140.0, 120.0)
                .clip_fade(0.0, 0.0, 0.0, 0.0)
                .child(inner.retained_layer(RetainedLayerSpec::new(RetainedLayerId(83)))))
            .child(text(format!("t={}", s.tick)).key("rtick").color(Color::WHITE))
    }
    let key_idx = |rt: &Runtime<RetryState>, key: &str| {
        rt.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some(key)).unwrap()
    };

    let mut rt = Runtime::new(
        RetryState { trigger_fade_retry: false, tick: 0 }, view, (260.0, 200.0), Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    let _ = rt.frame(0.0);
    let (wi0, bi0) = (key_idx(&rt, "fold-wrap"), key_idx(&rt, "fold-box"));
    assert!(rt.core().paint.keep.or_init().recs[wi0].keep(), "folding owner stays keepable");
    assert!(!rt.core().paint.keep.or_init().recs[bi0].keep(), "folded child loses keep");

    rt.update(|s, _| { s.trigger_fade_retry = true; s.tick += 1; });
    let _ = rt.frame(1.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    assert!(rt.core().last_frame_paint_passes() >= 2, "expected a retained fallback retry pass");
    assert!(
        rt.core().paint.present.as_deref()
            .is_some_and(|b| b.fallback_fresh_ids.iter().any(|&(id, _)| id == RetainedLayerId(83))),
        "expected localized retained fallback retry on RetainedLayerId(83)"
    );
    let (wi, bi, ri) = (key_idx(&rt, "fold-wrap"), key_idx(&rt, "fold-box"), key_idx(&rt, "retry-host"));
    let k = rt.core().paint.keep.or_init();
    assert!(k.on, "PaintKeep must stay active across localized retained retry");
    assert!(k.scan_flag(wi, SCAN_CLEAN), "unrelated folded owner must stay SCAN_CLEAN on retry");
    assert!(!k.scan_flag(bi, SCAN_CLEAN), "folded child stays stripped after retry");
    assert!(!k.scan_flag(ri, SCAN_CLEAN) && !k.scan_flag(0, SCAN_CLEAN), "retried ancestors invalidate");
    assert!(k.scan_flags.iter().all(|&f| (f & SCAN_LAYOUT_CAND) == 0), "retry clears SCAN_LAYOUT_CAND");
    assert!(k.recs[wi].kept_copy(), "unrelated folded owner must be copied on retry");
    assert!(k.recs[wi].keep() && !k.recs[bi].keep(), "keep bits preserved after retry");
    let retry_inst = instances_bytes(&rt.core().instances);
    rt.core_mut().build();
    assert_eq!(retry_inst, instances_bytes(&rt.core().instances));
}
