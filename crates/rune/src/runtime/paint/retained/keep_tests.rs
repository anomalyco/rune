//! Unit tests for:
//! - `PaintKeep` hits on descendants strictly inside `El::retained_layer` captures (bit-exact
//!   instances, marks, hits, wheel hits, help hits, drop hits, and overlay hits vs full repaint,
//!   including streaming appends inside a scrollable retained layer and late drop-target fallback)
//! - `PaintKeep::by_id` 1-step lookahead (new id >= `prev_max_id`, single removed node at
//!   `cursor + 1`) and suffix-only `by_id` population parity.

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
        !rt.core().paint.keep.recs[scroller_idx].keep,
        "retained capture root must never be keepable so capture open/close always runs"
    );
    assert!(
        rt.core().paint.keep.recs[msg0_idx].keep,
        "descendant strictly inside eligible retained layer must be keepable"
    );
    assert_ne!(
        rt.core().paint.keep.recs[msg0_idx].capture_slot,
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
        assert!(!rt.core().paint.keep.on, "same-frame rebuild must run a full fresh repaint");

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
        !rt.core().paint.keep.recs[steady_idx].keep,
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
    assert!(rt.core().paint.keep.by_id.is_empty());

    // Frame 2: append 2 brand-new rows (`id.0 >= prev_max_id`) -> 1-step new-id fast path skips `by_id`.
    rt.update(|s, _| {
        s.ids.push(100);
        s.ids.push(101);
    });
    let _ = rt.frame(2.0 / 60.0);
    assert!(
        rt.core().paint.keep.by_id.is_empty(),
        "appending new nodes (id >= prev_max_id) must not populate by_id"
    );
    assert_eq!(
        rt.core().paint.keep.old,
        reference_old_indices(&rt.core().tree.nodes, &rt.core().paint.keep.prev),
        "append frame `old` indices must match full-map reference"
    );

    // Frame 3: remove 1 middle row -> 1-step `cursor + 1` lookahead skips `by_id`.
    rt.update(|s, _| {
        s.ids.remove(12);
    });
    let _ = rt.frame(3.0 / 60.0);
    assert!(
        rt.core().paint.keep.by_id.is_empty(),
        "removing a single node must resolve via cursor+1 lookahead without populating by_id"
    );
    assert_eq!(
        rt.core().paint.keep.old,
        reference_old_indices(&rt.core().tree.nodes, &rt.core().paint.keep.prev),
        "single-removal frame `old` indices must match full-map reference"
    );

    // Frame 4: swap two adjacent rows near the end -> falls back to `by_id` over ONLY the unvisited
    // suffix (`by_id.len() < prev.len()`), while still matching full-map lookup 100% identically.
    rt.update(|s, _| {
        let len = s.ids.len();
        s.ids.swap(len - 3, len - 2);
    });
    let _ = rt.frame(4.0 / 60.0);
    let by_id_len = rt.core().paint.keep.by_id.len();
    let prev_len = rt.core().paint.keep.prev.len();
    assert!(
        by_id_len > 0 && by_id_len < prev_len / 2,
        "late swap must populate only the unvisited suffix of by_id (got {by_id_len} of {prev_len})"
    );
    assert_eq!(
        rt.core().paint.keep.old,
        reference_old_indices(&rt.core().tree.nodes, &rt.core().paint.keep.prev),
        "late-swap frame `old` indices must match full-map reference"
    );
    assert_eq!(rt.paint_keep_mismatches(), 0);
}
