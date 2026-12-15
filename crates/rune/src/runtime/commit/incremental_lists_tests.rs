//! Parity tests for incremental `refresh_node_flags`, incremental `NodeLists` across `memo_reused`
//! spans (including exiting tail and `prune_exited` / `rest` fallbacks), and `sync_requested_focus`.
use super::*;
use crate::el::{Align, Cursor, ScrollSnapType, Side};
use crate::{Color, Cx, El, Env, Live, Runtime, ScrollFade, ScrollSpec, TextEdit, TextStyle, col, el, memo, text, text_input};
use std::cell::Cell;
use std::rc::Rc;

const DT: f64 = 1.0 / 60.0;

#[derive(Debug, PartialEq)]
struct FlagsSnapshot {
    has_sticky: bool,
    has_dissolve: bool,
    has_raise: bool,
    has_paint_order: bool,
    has_above: bool,
    has_portal: bool,
    has_cache: bool,
    has_pixel_aspect: bool,
    has_drawn_layout: bool,
    has_mount: bool,
    has_unmount: bool,
    has_key_up: bool,
    has_any_press: bool,
    has_link_hover: bool,
    has_text_hover_offset: bool,
    has_link_help: bool,
    has_icon_help: bool,
    has_text_help: bool,
    has_pointer_lock: bool,
    has_hover_alone: bool,
    has_hover_share: bool,
    has_hover_change: bool,
    has_hover_group: bool,
    has_group_motion: bool,
    has_hover_scale: bool,
    has_group_scale: bool,
    has_hover_or_press_visuals: bool,
    has_live_pixels: bool,
    has_disabled: bool,
    has_explicit_cursor: bool,
    fade_stops: [f32; 2],
    versioned_shape_nodes: Vec<usize>,
    key_layers: Vec<usize>,
    above_overlays: Vec<usize>,
    span_y_nodes: Vec<usize>,
    inputs: Vec<usize>,
    default_buttons: Vec<usize>,
    escape_nodes: Vec<usize>,
    key_up_nodes: Vec<usize>,
    any_press_nodes: Vec<usize>,
    modal_nodes: Vec<usize>,
    portal_roots: Vec<usize>,
    has_pointer_move: bool,
    has_backdrop_boundary: bool,
    preorder: bool,
}

fn snapshot_flags(core: &RuntimeCore) -> FlagsSnapshot {
    let t = &core.tree;
    let idx = &t.input_indices;
    FlagsSnapshot {
        has_sticky: t.has_sticky,
        has_dissolve: t.has_dissolve,
        has_raise: t.has_raise,
        has_paint_order: t.has_paint_order,
        has_above: t.has_above,
        has_portal: t.has_portal,
        has_cache: t.has_cache,
        has_pixel_aspect: t.has_pixel_aspect,
        has_drawn_layout: t.has_drawn_layout,
        has_mount: t.has_mount,
        has_unmount: t.has_unmount,
        has_key_up: t.has_key_up,
        has_any_press: t.has_any_press,
        has_link_hover: t.has_link_hover,
        has_text_hover_offset: t.has_text_hover_offset,
        has_link_help: t.has_link_help,
        has_icon_help: t.has_icon_help,
        has_text_help: t.has_text_help,
        has_pointer_lock: t.has_pointer_lock,
        has_hover_alone: t.has_hover_alone,
        has_hover_share: t.has_hover_share,
        has_hover_change: t.has_hover_change,
        has_hover_group: t.has_hover_group,
        has_group_motion: t.has_group_motion,
        has_hover_scale: t.has_hover_scale,
        has_group_scale: t.has_group_scale,
        has_hover_or_press_visuals: t.has_hover_or_press_visuals,
        has_live_pixels: t.has_live_pixels,
        has_disabled: t.has_disabled,
        has_explicit_cursor: t.has_explicit_cursor,
        fade_stops: t.fade_stops,
        versioned_shape_nodes: t.versioned_shape_nodes.clone(),
        key_layers: idx.key_layers.clone(),
        above_overlays: idx.above_overlays.clone(),
        span_y_nodes: idx.span_y_nodes.clone(),
        inputs: idx.inputs.clone(),
        default_buttons: idx.default_buttons.clone(),
        escape_nodes: idx.escape_nodes.clone(),
        key_up_nodes: idx.key_up_nodes.clone(),
        any_press_nodes: idx.any_press_nodes.clone(),
        modal_nodes: idx.modal_nodes.clone(),
        portal_roots: idx.portal_roots.clone(),
        has_pointer_move: idx.has_pointer_move,
        has_backdrop_boundary: idx.has_backdrop_boundary,
        preorder: idx.preorder,
    }
}

fn assert_incremental_matches_fresh<S: 'static>(rt: &mut Runtime<S>, label: &str, expect_summary_valid: bool) {
    let inc_flags = snapshot_flags(rt.core());
    let present_len = rt.core().commit.memo.present_len.min(rt.core().tree.nodes.len());
    let summary_matches = rt.core().commit.apply_scratch.prev_summary.matches(
        rt.core().tree.nodes_gen(),
        present_len,
        rt.core().tree.nodes.len(),
        rt.core().tree.nodes.as_ptr() as usize,
    );
    if expect_summary_valid {
        assert!(summary_matches, "{label}: expected prev_summary to match current tree after apply");
    }

    // Repeated `node_lists()` calls hit the pre-installed `Rc<NodeLists>` cache in O(1).
    let lists_a = rt.core_mut().node_lists();
    let lists_b = rt.core_mut().node_lists();
    assert!(Rc::ptr_eq(&lists_a, &lists_b), "{label}: expected node_lists() to return cached Rc");
    let fresh_lists = crate::runtime::node_lists::NodeLists::of(&rt.core().tree.nodes);
    assert_eq!(*lists_a, fresh_lists, "{label}: incremental NodeLists diverged from full fill");
    drop((lists_a, lists_b));

    // Compare incremental `refresh_node_flags_from_summary` return (`any_loop`) vs full scan.
    let inc_loop = rt.core_mut().refresh_node_flags_from_summary(present_len);
    let fresh_loop = rt.core_mut().refresh_node_flags();
    let fresh_flags = snapshot_flags(rt.core());
    assert_eq!(inc_flags, fresh_flags, "{label}: incremental TreeState flags / InputIndices diverged from full refresh_node_flags");
    assert_eq!(inc_loop, fresh_loop, "{label}: incremental any_loop diverged from full refresh_node_flags");
    let expected_loop = rt.core().tree.nodes.iter().any(|n| n.looping.is_some());
    assert_eq!(fresh_loop, expected_loop, "{label}: any_loop mismatch");
}

#[test]
fn streaming_memo_reuse_incremental_flags_and_node_lists_parity() {
    struct State {
        tokens: u32,
        live_op: Live<f32>,
        rect_slot: Live<[f32; 4]>,
        shape_rev: Rc<Cell<u64>>,
        edit: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let live_op = s.live_op.clone();
        let rect_slot = s.rect_slot.clone();
        let shape_rev = Rc::clone(&s.shape_rev);
        let stable_a = memo("stable-a", 1u32, move || {
            col().size(200.0, 120.0).scroll(ScrollSpec::default()).scroll_snap_type(ScrollSnapType::y_proximity()).children([
                el().key("sticky-hdr").size(200.0, 20.0).sticky_top(0.0).paint_order(2).raise(),
                el().key("drawn").size(80.0, 20.0).drawn_rect_into(&rect_slot).hover_scale(1.05).cursor(Cursor::Pointer),
                el().key("live-box").size(40.0, 20.0).live_opacity(&live_op),
                el().key("shape-box").size(40.0, 20.0).shape_with_rev(Rc::clone(&shape_rev), |_, _, sh| sh),
                el().key("spin").size(16.0, 16.0).looping(crate::LoopSpec::rotation(1.0)),
            ])
        });
        let stable_b = memo("stable-b", 2u32, || {
            col().size(180.0, 80.0).on_escape(|_: &mut State, _| {}).on_any_press(|_: &mut State, _, _, _| {}).children([
                el().key("disabled-item").size(40.0, 20.0).disabled(true),
                el().key("modal-box").size(60.0, 30.0).modal(false, |_: &mut State| {}),
                el().key("anchor-trig").size(40.0, 20.0),
                el().key("anchored-pop").size(40.0, 20.0).anchored("anchor-trig", Side::Bottom, Align::Start, 4.0),
                el().key("span-bg").pin(Some(0.0), Some(0.0), Some(0.0), None).span_y_of("anchor-trig"),
                el().key("bdrop-pop").size(20.0, 20.0).anchored_backdrop("anchor-trig").anchored_in("modal-box"),
            ])
        });
        col().w_full().h_full().children([
            stable_a,
            stable_b,
            text_input(&s.edit, TextStyle::new(12.0, 400.0)).key("inp").size(160.0, 24.0),
            text(format!("token-{}", s.tokens)).key("stream"),
        ])
    }

    let mut rt = Runtime::new(
        State {
            tokens: 0,
            live_op: Live::new(1.0),
            rect_slot: Live::new([0.0; 4]),
            shape_rev: Rc::new(Cell::new(1)),
            edit: TextEdit::new("hello"),
        },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );

    rt.frame(0.0);
    assert_incremental_matches_fresh(&mut rt, "initial commit", true);
    assert!(rt.core().tree.has_sticky);
    assert!(rt.core().tree.has_raise);
    assert!(rt.core().tree.has_paint_order);
    assert!(rt.core().tree.has_above);
    assert!(rt.core().tree.has_drawn_layout);
    assert!(rt.core().tree.has_any_press);
    assert!(rt.core().tree.has_hover_scale);
    assert!(rt.core().tree.has_disabled);
    assert!(rt.core().tree.has_explicit_cursor);
    assert_eq!(rt.core().tree.versioned_shape_nodes.len(), 1);
    assert_eq!(rt.core().tree.input_indices.inputs.len(), 1);
    assert_eq!(rt.core().tree.input_indices.modal_nodes.len(), 1);
    assert_eq!(rt.core().tree.input_indices.escape_nodes.len(), 1);
    assert_eq!(rt.core().tree.input_indices.span_y_nodes.len(), 1);
    assert!(rt.core().tree.input_indices.has_backdrop_boundary);

    let hits_before = rt.core().commit.memo_counts().0;
    for step in 1..=5 {
        rt.update(|s, _| s.tokens = step);
        rt.frame(DT);
        assert_incremental_matches_fresh(&mut rt, &format!("stream step {step}"), true);
    }
    assert!(rt.core().commit.memo_counts().0 > hits_before, "expected memo reuse hits across streaming commits");
}

#[test]
fn removing_flagged_nodes_flips_booleans_and_shrinks_lists_identically() {
    struct State {
        show_flags: bool,
        show_scroll_and_input: bool,
        tick: u32,
        rect_slot: Live<[f32; 4]>,
        live_op: Live<f32>,
        shape_rev: Rc<Cell<u64>>,
        edit: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let kept_memo = memo("kept-plain", 1u32, || {
            col().size(120.0, 40.0).children([text("plain-a"), text("plain-b")])
        });
        let mut root = col().w_full().h_full().child(kept_memo);
        if s.show_flags {
            let rect_slot = s.rect_slot.clone();
            let live_op = s.live_op.clone();
            let shape_rev = Rc::clone(&s.shape_rev);
            root = root.child(
                col().key("flagged").size(160.0, 80.0).on_escape(|_: &mut State, _| {}).on_any_press(|_: &mut State, _, _, _| {}).children([
                    el().key("st").size(60.0, 20.0).sticky_top(0.0).raise().paint_order(3).disabled(true).hover_group().hover_scale(1.1),
                    el().key("dr").size(60.0, 20.0).drawn_rect_into(&rect_slot).cursor(Cursor::Grab).live_opacity(&live_op),
                    el().key("sh").size(40.0, 20.0).shape_with_rev(shape_rev, |_, _, sh| sh),
                    el().key("lp").size(20.0, 20.0).looping(crate::LoopSpec::rotation(1.0)),
                    el().key("mod").size(40.0, 20.0).modal(false, |_: &mut State| {}),
                    el().key("anc").size(20.0, 20.0),
                    el().key("abv").size(20.0, 20.0).anchored("anc", Side::Bottom, Align::Start, 4.0),
                ]),
            );
        }
        if s.show_scroll_and_input {
            root = root.child(
                col().key("sc").size(160.0, 60.0).scroll(ScrollSpec::default()).child(
                    text_input(&s.edit, TextStyle::new(12.0, 400.0)).key("inp").size(120.0, 24.0),
                ),
            );
        }
        root.child(text(format!("tick-{}", s.tick)).key("tick"))
    }

    let mut rt = Runtime::new(
        State {
            show_flags: true,
            show_scroll_and_input: true,
            tick: 0,
            rect_slot: Live::new([0.0; 4]),
            live_op: Live::new(0.8),
            shape_rev: Rc::new(Cell::new(1)),
            edit: TextEdit::new("abc"),
        },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );

    rt.frame(0.0);
    assert_incremental_matches_fresh(&mut rt, "all flags present", true);
    assert!(rt.core().tree.has_sticky && rt.core().tree.has_raise && rt.core().tree.has_paint_order && rt.core().tree.has_drawn_layout);
    assert!(rt.core().tree.has_above && rt.core().tree.has_any_press && rt.core().tree.has_hover_group && rt.core().tree.has_hover_scale && rt.core().tree.has_disabled && rt.core().tree.has_explicit_cursor);

    rt.update(|s, tx| {
        s.show_flags = false;
        s.tick = 1;
        tx.instant();
    });
    rt.frame(DT);
    assert_incremental_matches_fresh(&mut rt, "flagged group removed", true);
    assert!(!rt.core().tree.has_sticky);
    assert!(!rt.core().tree.has_raise);
    assert!(!rt.core().tree.has_paint_order);
    assert!(!rt.core().tree.has_drawn_layout);
    assert!(!rt.core().tree.has_above);
    assert!(!rt.core().tree.has_any_press);
    assert!(!rt.core().tree.has_hover_group);
    assert!(!rt.core().tree.has_hover_scale);
    assert!(!rt.core().tree.has_disabled);
    assert!(!rt.core().tree.has_explicit_cursor);
    assert!(rt.core().tree.versioned_shape_nodes.is_empty());
    assert!(rt.core().tree.input_indices.modal_nodes.is_empty());
    assert!(rt.core().tree.input_indices.escape_nodes.is_empty());
    assert_eq!(rt.core().tree.input_indices.inputs.len(), 1);
    assert_eq!(rt.core_mut().node_lists().scrolls.len(), 1);

    rt.update(|s, tx| {
        s.show_scroll_and_input = false;
        s.tick = 2;
        tx.instant();
    });
    rt.frame(DT);
    assert_incremental_matches_fresh(&mut rt, "scroll and input removed", true);
    assert!(rt.core().tree.input_indices.inputs.is_empty());
    assert!(rt.core_mut().node_lists().scrolls.is_empty());
    assert!(rt.core_mut().node_lists().drawn_rect.is_empty());
    assert!(rt.core_mut().node_lists().live.is_empty());
}

#[test]
fn reordering_and_shifting_memo_reused_spans_keeps_indices_exact() {
    struct State {
        prefix_count: usize,
        swapped: bool,
        rect_slot: Live<[f32; 4]>,
        live_op: Live<f32>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let rect_slot = s.rect_slot.clone();
        let live_op = s.live_op.clone();
        let block_a = memo("blk-a", 1u32, move || {
            col().size(140.0, 50.0).scroll(ScrollSpec::default()).children([
                el().key("a-sticky").size(100.0, 16.0).sticky_top(0.0).raise(),
                el().key("a-drawn").size(80.0, 16.0).drawn_rect_into(&rect_slot),
            ])
        });
        let block_b = memo("blk-b", 2u32, move || {
            col().size(140.0, 50.0).on_escape(|_: &mut State, _| {}).children([
                el().key("b-live").size(60.0, 16.0).live_opacity(&live_op).hover_scale(1.05),
                el().key("b-ord").size(60.0, 16.0).paint_order(4).disabled(true),
            ])
        });
        let mut root = col().w_full().h_full();
        for i in 0..s.prefix_count {
            root = root.child(text(format!("prefix-{i}")).key(format!("p-{i}")));
        }
        if s.swapped {
            root = root.child(block_b).child(block_a);
        } else {
            root = root.child(block_a).child(block_b);
        }
        root
    }

    let mut rt = Runtime::new(
        State {
            prefix_count: 0,
            swapped: false,
            rect_slot: Live::new([0.0; 4]),
            live_op: Live::new(1.0),
        },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );

    rt.frame(0.0);
    assert_incremental_matches_fresh(&mut rt, "initial order", true);

    // Shift both memo spans right by inserting 3 prefix siblings.
    let hits_0 = rt.core().commit.memo_counts().0;
    rt.update(|s, tx| { s.prefix_count = 3; tx.instant(); });
    rt.frame(DT);
    let hits_1 = rt.core().commit.memo_counts().0;
    assert!(hits_1 >= hits_0 + 2, "expected both memo blocks to reuse across shift ({hits_0} -> {hits_1})");
    assert_incremental_matches_fresh(&mut rt, "shifted memo spans", true);

    // Swap block_a and block_b so both memo spans reuse in reversed old_start order.
    rt.update(|s, tx| { s.swapped = true; tx.instant(); });
    rt.frame(DT);
    let hits_2 = rt.core().commit.memo_counts().0;
    assert!(hits_2 >= hits_1 + 2, "expected both memo blocks to reuse in reversed order ({hits_1} -> {hits_2})");
    assert_incremental_matches_fresh(&mut rt, "swapped memo spans", true);

    // Shrink prefix back to 1 while swapped.
    rt.update(|s, tx| { s.prefix_count = 1; tx.instant(); });
    rt.frame(DT);
    let hits_3 = rt.core().commit.memo_counts().0;
    assert!(hits_3 >= hits_2 + 2, "expected both memo blocks to reuse on shift-back ({hits_2} -> {hits_3})");
    assert_incremental_matches_fresh(&mut rt, "shifted back while swapped", true);
}

#[test]
fn exiting_tail_nodes_and_prune_exited_and_rest_fallbacks_match_full_scan() {
    struct State {
        show_exit: bool,
        tick: u32,
        rect_slot: Live<[f32; 4]>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let kept = memo("kept-scroll", 1u32, || {
            col().size(120.0, 40.0).scroll(ScrollSpec::default()).child(text("scroll-body"))
        });
        let mut root = col().w_full().h_full().child(kept);
        if s.show_exit {
            let rect_slot = s.rect_slot.clone();
            root = root.child(
                col().key("leaving")
                    .size(100.0, 30.0)
                    .fill(Color::WHITE)
                    .raise()
                    .on_escape(|_: &mut State, _| {})
                    .drawn_rect_into(&rect_slot)
                    .transition(rune_motion::Transition::opacity()),
            );
        }
        root.child(text(format!("t-{}", s.tick)).key("tick"))
    }

    let mut rt = Runtime::new(
        State { show_exit: true, tick: 0, rect_slot: Live::new([0.0; 4]) },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );

    rt.frame(0.0);
    assert_incremental_matches_fresh(&mut rt, "before exit", true);
    assert!(rt.core().tree.has_raise);
    assert!(rt.core().tree.has_drawn_layout);
    assert_eq!(rt.core().tree.input_indices.escape_nodes.len(), 1);

    // Animated removal leaves the node in the exiting tail (`present_len < nodes.len()`).
    rt.update(|s, _| {
        s.show_exit = false;
        s.tick = 1;
    });
    rt.frame(DT);
    let present_len = rt.core().commit.memo.present_len;
    assert!(rt.core().tree.nodes.len() > present_len, "expected exiting tail node");
    assert_incremental_matches_fresh(&mut rt, "while exiting in tail", true);
    assert!(rt.core().tree.has_raise, "exiting tail node must still contribute raise flag");
    assert!(rt.core().tree.has_drawn_layout, "exiting tail node must still contribute drawn_layout flag");

    // Advance fixed-dt frames until the exit finishes and `prune_exited` drops the tail node.
    for _ in 0..180 {
        rt.frame(DT);
        if rt.core().tree.nodes.len() == rt.core().commit.memo.present_len {
            break;
        }
    }
    assert_eq!(rt.core().tree.nodes.len(), rt.core().commit.memo.present_len, "exit should have pruned");
    assert_incremental_matches_fresh(&mut rt, "after prune_exited", false);
    assert!(!rt.core().tree.has_raise);
    assert!(!rt.core().tree.has_drawn_layout);

    // Commit again after `prune_exited` and after `rest()`.
    rt.update(|s, _| s.tick = 2);
    rt.frame(DT);
    assert_incremental_matches_fresh(&mut rt, "commit after prune_exited", true);

    rt.core_mut().rest();
    rt.update(|s, _| s.tick = 3);
    rt.frame(DT);
    assert_incremental_matches_fresh(&mut rt, "commit after rest", true);
}

#[test]
fn scroll_fade_stops_carry_removal_and_scratch_bytes_accounting() {
    struct State {
        show_fade: bool,
        tick: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().w_full().h_full();
        if s.show_fade {
            root = root.child(memo("fade-memo", 1u32, || {
                col().size(180.0, 80.0)
                    .scroll(ScrollSpec::default())
                    .scroll_fade(ScrollFade::feather(20.0).stops(&[(0.25, 0.16), (0.5, 0.5), (0.75, 0.84)]))
                    .children((0..4).map(|k| text(format!("line-{k}"))))
            }));
        }
        root.child(text(format!("tick-{}", s.tick)).key("tick"))
    }

    let mut rt = Runtime::new(State { show_fade: true, tick: 0 }, view, (320.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_incremental_matches_fresh(&mut rt, "fade stops initial", true);
    let initial_stops = rt.core().tree.fade_stops;
    assert_ne!(initial_stops, [0.0, 0.0], "explicit ScrollFade::stops should populate tree.fade_stops");
    assert!(rt.core().commit.apply_scratch.estimated_bytes() > 0, "ApplyScratch::estimated_bytes should account summary buffers");

    // Carry explicit fade stops across memo reuse.
    let hits_before = rt.core().commit.memo_counts().0;
    rt.update(|s, _| s.tick = 1);
    rt.frame(DT);
    assert!(rt.core().commit.memo_counts().0 > hits_before, "fade-memo should reuse");
    assert_incremental_matches_fresh(&mut rt, "fade stops carried across memo reuse", true);
    assert_eq!(rt.core().tree.fade_stops, initial_stops);

    // Removing the scroll container resets fade_stops back to [0.0, 0.0].
    rt.update(|s, tx| { s.show_fade = false; s.tick = 2; tx.instant(); });
    rt.frame(DT);
    assert_incremental_matches_fresh(&mut rt, "fade stops removed", true);
    assert_eq!(rt.core().tree.fade_stops, [0.0, 0.0]);
}

#[test]
fn sync_requested_focus_o1_paths_keep_input_requested_return_to_and_duplicate_paths() {
    struct State {
        tick: u32,
        popover_open: bool,
        show_inp_a: bool,
        show_dup: bool,
        inp_a: TextEdit,
        inp_b: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let memo_rows = memo("rows", 1u32, || {
            col().size(200.0, 80.0).children((0..12).map(|k| text(format!("item-{k}"))))
        });
        let mut root = col().w_full().h_full().children([
            memo_rows,
            el().key("trigger").size(80.0, 24.0).focusable(true).on_press(|_: &mut State| {}),
        ]);
        if s.show_inp_a {
            root = root.child(
                text_input(&s.inp_a, TextStyle::new(12.0, 400.0))
                    .key("inp-a")
                    .size(160.0, 24.0)
                    .on_edit(|s: &mut State| &mut s.inp_a),
            );
        }
        root = root.child(
            text_input(&s.inp_b, TextStyle::new(12.0, 400.0))
                .key("inp-b")
                .size(160.0, 24.0)
                .on_edit(|s: &mut State| &mut s.inp_b),
        );
        if s.show_dup {
            // Two siblings with duplicate key: `node_index` records the second (non-focusable),
            // exercising `any_node_at_path`'s duplicate-path fallback when focus is on `"dup"`.
            root = root
                .child(el().key("dup").size(60.0, 20.0).focusable(true).on_press(|_: &mut State| {}))
                .child(el().key("dup").size(60.0, 20.0));
        }
        if s.popover_open {
            root = root.child(
                col().key("popover").size(140.0, 60.0).focus_return("trigger").children([
                    el().key("pop-btn").size(80.0, 24.0).focusable(true).on_press(|_: &mut State| {}),
                ]),
            );
        }
        root.child(text(format!("tick-{}", s.tick)).key("tick"))
    }

    let mut rt = Runtime::new(
        State {
            tick: 0,
            popover_open: false,
            show_inp_a: true,
            show_dup: false,
            inp_a: TextEdit::new("alpha"),
            inp_b: TextEdit::new("beta"),
        },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );

    rt.frame(0.0);

    // 1. Programmatic `edit.focused = true` on `inp-a` steals focus cleanly (`requested` path).
    rt.update(|s, _| { s.inp_a.focused = true; s.tick = 1; });
    rt.frame(DT);
    assert!(rt.core().kbd.focus.path().is_some_and(|p| p.ends_with("inp-a")), "inp-a should take focus");

    // 2. Streaming commits with memo reuse keep focus on `inp-a` (`keep_focus` + `input_focused`).
    for step in 2..=4 {
        rt.update(|s, _| s.tick = step);
        rt.frame(DT);
        assert!(rt.core().kbd.focus.path().is_some_and(|p| p.ends_with("inp-a")), "inp-a should keep focus at step {step}");
    }

    // 3. Programmatically requesting focus on `inp-b` transfers focus cleanly (`was_focused` + `requested`).
    rt.update(|s, _| { s.inp_b.focused = true; s.tick = 5; });
    rt.frame(DT);
    assert!(rt.core().kbd.focus.path().is_some_and(|p| p.ends_with("inp-b")), "inp-b should take newly requested focus");

    // 4. Unmounting `inp-a` while `inp-b` is focused leaves `inp-b` focused cleanly (`record_unmounted_focused`).
    rt.update(|s, tx| { s.show_inp_a = false; s.tick = 6; tx.instant(); });
    rt.frame(DT);
    assert!(rt.core().kbd.focus.path().is_some_and(|p| p.ends_with("inp-b")), "inp-b should remain focused after inp-a unmounts");

    // 5. Open a `focus_return("trigger")` popover, focus `pop-btn` via keyboard, then close the popover:
    //    `restore` using sparse `prev_summary.flags.return_to` must restore focus to `trigger`.
    rt.update(|s, tx| { s.popover_open = true; s.tick = 7; tx.instant(); });
    rt.frame(DT);
    let pop_path = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("pop-btn")).unwrap().path.to_string();
    rt.core_mut().kbd.focus.step(crate::runtime::input::focus_machine::FocusEvent::Set { path: Some(pop_path), keyboard: true, keep_entry: false });
    rt.update(|s, tx| { s.tick = 8; tx.instant(); });
    rt.frame(DT);
    assert!(rt.core().kbd.focus.path().is_some_and(|p| p.ends_with("pop-btn")), "pop-btn should hold focus before close");

    rt.update(|s, tx| { s.popover_open = false; s.tick = 9; tx.instant(); });
    rt.frame(DT);
    assert!(
        rt.core().kbd.focus.path().is_some_and(|p| p.ends_with("trigger")),
        "closing focus_return popover should restore focus to trigger, got {:?}",
        rt.core().kbd.focus.path(),
    );

    // 6. Duplicate-key siblings: focus on the first `"dup"` survives commits even though `node_index`
    //    points to the second non-focusable `"dup"` sibling.
    rt.update(|s, tx| { s.show_dup = true; s.tick = 10; tx.instant(); });
    rt.frame(DT);
    let dup_path = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("dup")).unwrap().path.to_string();
    rt.core_mut().kbd.focus.step(crate::runtime::input::focus_machine::FocusEvent::Set { path: Some(dup_path), keyboard: true, keep_entry: false });
    rt.update(|s, tx| { s.tick = 11; tx.instant(); });
    rt.frame(DT);
    assert!(
        rt.core().kbd.focus.path().is_some_and(|p| p.ends_with("dup")),
        "duplicate-path fallback should preserve focus on first focusable dup sibling, got {:?}",
        rt.core().kbd.focus.path(),
    );
}