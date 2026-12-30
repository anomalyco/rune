//! Parity and interaction tests for text hit registration when an enclosing opacity fade-out
//! crosses the hidden target threshold (`<= 0.001`) and reverses while still visibly painted.

use crate::{
    Color, Cx, El, Env, Link, LinkPaint, Runtime, TextStyle, col, text,
};
#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;

const DT: f64 = 1.0 / 60.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextKind {
    Selectable,
    TextHelp,
    HoverOffset,
    UnfocusableLink,
    SpanHover,
}

#[derive(Clone, Copy)]
struct State {
    open: bool,
    kind: TextKind,
    use_layer_opacity: bool,
}

fn build_text(kind: TextKind) -> El {
    let base = text("hello world")
        .key("label")
        .font(TextStyle::new(14.0, 400.0))
        .color(Color::WHITE);
    match kind {
        TextKind::Selectable => base.selectable(true),
        TextKind::TextHelp => base.text_help(0..5, "greeting"),
        TextKind::HoverOffset => base.on_hover_offset(|_: &mut State, _, _| {}),
        TextKind::UnfocusableLink => {
            base.link(Link::new(0..5, "https://example.com")).focusable(false)
        }
        TextKind::SpanHover => base.span_hover(0..5, LinkPaint::new().underline(Color::WHITE)),
    }
}

fn fade_view(s: &State, _: &mut Cx<State>) -> El {
    let alpha = if s.open { 1.0 } else { 0.0 };
    let wrapper = col().key("fade").size(220.0, 100.0);
    let wrapper = if s.use_layer_opacity {
        wrapper.layer_opacity(alpha)
    } else {
        wrapper.opacity(alpha)
    };
    col()
        .size(240.0, 120.0)
        .child(wrapper.child(col().key("inner").child(build_text(s.kind))))
}

fn new_triple<S: Clone + 'static>(
    state: S,
    view: fn(&S, &mut Cx<S>) -> El,
) -> (Runtime<S>, Runtime<S>, Runtime<S>) {
    let env = Env::new(true, 1.0);
    let mut strict = Runtime::new(state.clone(), view, (240.0, 120.0), env);
    let mut copy = Runtime::new(state.clone(), view, (240.0, 120.0), env);
    let mut fresh = Runtime::new(state, view, (240.0, 120.0), env);
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.set_system_reduced_motion(false);
    }
    strict.set_paint_keep_strict(true);
    copy.set_paint_keep_copies(true);
    (strict, copy, fresh)
}

fn step_triple<S: 'static>(
    strict: &mut Runtime<S>,
    copy: &mut Runtime<S>,
    fresh: &mut Runtime<S>,
    dt: f64,
) {
    strict.frame(dt);
    copy.frame(dt);
    fresh.paint.keep.or_insert().off_once = true;
    fresh.frame(dt);
}

fn label_id<S: 'static>(rt: &Runtime<S>) -> rune_motion::NodeId {
    let idx = rt
        .tree
        .find_slot(|n| n.key.as_deref() == Some("label"))
        .expect("label node");
    rt.tree.node(idx).id
}

fn has_expected_hit<S: 'static>(rt: &Runtime<S>, kind: TextKind) -> bool {
    let id = label_id(rt);
    match kind {
        TextKind::TextHelp => rt.hit.help_hits.iter().any(|(hid, _, _, _)| *hid == id),
        _ => rt.hit.hits.iter().any(|(hid, _)| *hid == id),
    }
}

#[test]
fn text_hits_drop_and_restore_when_fade_out_reverses_early() {
    let kinds = [
        TextKind::Selectable,
        TextKind::TextHelp,
        TextKind::HoverOffset,
        TextKind::UnfocusableLink,
        TextKind::SpanHover,
    ];
    for spatial in [false, true] {
        let _sp = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(spatial);
        for kind in kinds {
            for hide_frames in [1usize, 2] {
                let init = State { open: true, kind, use_layer_opacity: false };
                let (mut strict, mut copy, mut fresh) = new_triple(init, fade_view);
                step_triple(&mut strict, &mut copy, &mut fresh, 0.0);
                step_triple(&mut strict, &mut copy, &mut fresh, DT);
                assert!(
                    has_expected_hit(&copy, kind),
                    "spatial={spatial} {kind:?}: expected initial hit",
                );

                for r in [&mut strict, &mut copy, &mut fresh] {
                    r.update(|s, _| s.open = false);
                }
                for f in 0..hide_frames {
                    step_triple(&mut strict, &mut copy, &mut fresh, DT);
                    let tag = format!("spatial={spatial} {kind:?} hide={hide_frames} f={f}");
                    assert_eq!(strict.paint_keep_mismatches(), 0, "{tag}: strict mismatch");
                    super::tests::assert_matches_fresh(&mut copy, &mut fresh, &tag);
                    assert!(!has_expected_hit(&copy, kind), "{tag}: hit must drop on fade-out");
                }

                for r in [&mut strict, &mut copy, &mut fresh] {
                    r.update(|s, _| s.open = true);
                }
                for f in 0..30 {
                    step_triple(&mut strict, &mut copy, &mut fresh, DT);
                    let tag = format!("spatial={spatial} {kind:?} hide={hide_frames} back={f}");
                    assert_eq!(strict.paint_keep_mismatches(), 0, "{tag}: strict mismatch");
                    super::tests::assert_matches_fresh(&mut copy, &mut fresh, &tag);
                    assert!(has_expected_hit(&copy, kind), "{tag}: hit must return on reversal");
                }

                if kind == TextKind::Selectable {
                    let rect = copy
                        .elements()
                        .into_iter()
                        .find(|e| e.key.as_deref() == Some("label") && !e.exiting)
                        .expect("label element")
                        .rect;
                    let y = rect[1] + rect[3] * 0.5;
                    copy.pointer_move(rect[0] + 1.0, y);
                    copy.pointer_down(rect[0] + 1.0, y);
                    copy.pointer_move(rect[0] + rect[2] + 4.0, y);
                    copy.frame(DT);
                    copy.pointer_up(rect[0] + rect[2] + 4.0, y);
                    copy.frame(DT);
                    assert_eq!(
                        copy.selected_text().as_deref(),
                        Some("hello world"),
                        "spatial={spatial} hide={hide_frames}: text must be selectable after reversal",
                    );
                }
            }
        }
    }
}

#[test]
fn text_hits_update_on_zero_dt_opacity_and_layer_opacity_toggle() {
    let _sp = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    for use_layer_opacity in [false, true] {
        let init = State { open: true, kind: TextKind::Selectable, use_layer_opacity };
        let (mut strict, mut copy, mut fresh) = new_triple(init, fade_view);
        step_triple(&mut strict, &mut copy, &mut fresh, 0.0);
        step_triple(&mut strict, &mut copy, &mut fresh, DT);
        assert!(has_expected_hit(&copy, TextKind::Selectable));

        for (open, expect_hit) in [(false, false), (true, true)] {
            for r in [&mut strict, &mut copy, &mut fresh] {
                r.update(|s, _| s.open = open);
            }
            step_triple(&mut strict, &mut copy, &mut fresh, 0.0);
            let tag = format!("layer={use_layer_opacity} open={open}");
            assert_eq!(strict.paint_keep_mismatches(), 0, "{tag}: strict mismatch");
            super::tests::assert_matches_fresh(&mut copy, &mut fresh, &tag);
            assert_eq!(has_expected_hit(&copy, TextKind::Selectable), expect_hit, "{tag}");
        }
    }
}

#[test]
fn selectable_text_subtree_still_reuses_paint_keep_across_visible_fade() {
    let _sp = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    fn view(alpha: &f32, _: &mut Cx<f32>) -> El {
        col().size(240.0, 120.0).child(
            col().key("fade").size(220.0, 100.0).opacity(*alpha).child(
                col().key("inner").child(
                    text("hello world")
                        .key("label")
                        .font(TextStyle::new(14.0, 400.0))
                        .color(Color::WHITE)
                        .selectable(true),
                ),
            ),
        )
    }

    let (mut strict, mut copy, mut fresh) = new_triple(0.2_f32, view);
    step_triple(&mut strict, &mut copy, &mut fresh, 0.0);
    for alpha in [0.5_f32, 0.8, 1.0] {
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.update(|a, tx| {
                *a = alpha;
                tx.instant();
            });
        }
        step_triple(&mut strict, &mut copy, &mut fresh, DT);
        let tag = format!("alpha={alpha}");
        assert_eq!(strict.paint_keep_mismatches(), 0, "{tag}: strict mismatch");
        let inner = copy.tree.find_slot(|n| n.key.as_deref() == Some("inner")).expect("inner");
        let end = copy.paint.keep.or_init().recs[inner].end_from(inner);
        assert!(copy.paint_keep_last_kept() >= end - inner, "{tag}: expected subtree reuse");
        super::tests::assert_matches_fresh(&mut copy, &mut fresh, &tag);
        assert!(has_expected_hit(&copy, TextKind::Selectable), "{tag}: hit kept");
    }
}
