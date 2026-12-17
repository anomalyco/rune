#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use std::cell::Cell;
use std::rc::Rc;

use crate::el::PassiveShapeMode;
use crate::render::Instance;
use crate::runtime::RuntimeCore;
use crate::{Color, Cx, El, Env, LiveShape, Runtime, Shape, canvas_live, col, el, text};

const BG: Color = Color { r: 0.1, g: 0.12, b: 0.16, a: 1.0 };
const BAR_A: Color = Color { r: 0.2, g: 0.75, b: 0.45, a: 1.0 };
const BAR_B: Color = Color { r: 0.9, g: 0.35, b: 0.2, a: 1.0 };
const SIBLING: Color = Color { r: 0.16, g: 0.2, b: 0.28, a: 1.0 };

fn fixed_bars(phase: u32, count: usize, width: f32, height: f32, color: Color, mut shape: Shape) -> Shape {
    let step = (width / (count.max(1) as f32 + 1.0)).max(2.0);
    for k in 0..count {
        let h_frac = 0.25 + (((phase as usize + k * 3) % 7) as f32) * 0.1;
        let bh = ((height - 4.0) * h_frac).max(2.0);
        let x = k as f32 * step + 1.0;
        let y = (height - bh - 1.0).max(1.0);
        shape = shape.rect([x, y, (step * 0.65).max(2.0), bh], color);
    }
    shape
}

fn assert_bit_identical<S: 'static>(actual: &Runtime<S>, expected: &Runtime<S>, label: &str) {
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(&actual.core().instances),
        bytemuck::cast_slice::<Instance, u8>(&expected.core().instances),
        "{label}: instances differ (actual len={}, expected len={})",
        actual.core().instances.len(),
        expected.core().instances.len(),
    );
    assert_eq!(actual.core().marks, expected.core().marks, "{label}: marks differ");
    assert_eq!(actual.core().surfaces.len(), expected.core().surfaces.len(), "{label}: surface count differs");
    assert_eq!(actual.core().hit.hits, expected.core().hit.hits, "{label}: hits differ");
    assert_eq!(actual.core().paint.drawn, expected.core().paint.drawn, "{label}: drawn rects differ");
}

#[test]
fn two_windows_sharing_cloned_shape_builder_both_paint_shared_update() {
    struct WinA {
        shared_el: El,
    }
    struct WinB {
        shared_el: El,
        b_only: LiveShape,
    }

    fn view_a(st: &WinA, _: &mut Cx<WinA>) -> El {
        col().key("root-a").size(160.0, 80.0).fill(BG).child(st.shared_el.clone())
    }

    fn view_b(st: &WinB, _: &mut Cx<WinB>) -> El {
        col()
            .key("root-b")
            .size(160.0, 80.0)
            .fill(BG)
            .child(st.shared_el.clone())
            .child(canvas_live(&st.b_only).key("b-only").size(120.0, 24.0))
    }

    let make_fresh_b = |shared_sh: Shape, b_sh: Shape| {
        let shared_ls = LiveShape::new(shared_sh);
        let mut r = Runtime::new(
            WinB {
                shared_el: canvas_live(&shared_ls).key("shared").size(120.0, 24.0),
                b_only: LiveShape::new(b_sh),
            },
            view_b,
            (160.0, 80.0),
            Env::new(true, 1.0),
        );
        r.core_mut().track_marks = true;
        r.frame(0.0);
        r
    };

    let shared_ls = LiveShape::new(fixed_bars(0, 3, 120.0, 24.0, BAR_A, Shape::new()));
    let b_only_ls = LiveShape::new(fixed_bars(0, 2, 120.0, 24.0, BAR_B, Shape::new()));
    let shared_el = canvas_live(&shared_ls).key("shared").size(120.0, 24.0);

    let mut rt_a = Runtime::new(
        WinA { shared_el: shared_el.clone() },
        view_a,
        (160.0, 80.0),
        Env::new(true, 1.0),
    );
    let mut rt_b = Runtime::new(
        WinB { shared_el, b_only: b_only_ls.clone() },
        view_b,
        (160.0, 80.0),
        Env::new(true, 1.0),
    );
    rt_a.core_mut().track_marks = true;
    rt_b.core_mut().track_marks = true;
    rt_a.frame(0.0);
    rt_b.frame(0.0);

    // Confirm both windows mounted the exact same Rc<ShapeBuilder>.
    let sb_a = rt_a
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("shared"))
        .and_then(|n| n.vis.cold.get())
        .and_then(|vc| vc.shape_builder.as_ref())
        .expect("Window A shared ShapeBuilder");
    let sb_b = rt_b
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("shared"))
        .and_then(|n| n.vis.cold.get())
        .and_then(|vc| vc.shape_builder.as_ref())
        .expect("Window B shared ShapeBuilder");
    assert!(Rc::ptr_eq(sb_a, sb_b), "cloned El must share one Rc<ShapeBuilder>");

    let a_build0 = rt_a.core().tree.build_gen;
    let b_build0 = rt_b.core().tree.build_gen;

    // 1. Update shared shape AND B-only leaf; Window A paints first, advancing ShapeBuilder's
    //    shared revision. Window B must STILL splice BOTH leaves and match fresh pixels.
    let shared1 = fixed_bars(1, 3, 120.0, 24.0, BAR_A, Shape::new());
    let b1 = fixed_bars(1, 2, 120.0, 24.0, BAR_B, Shape::new());
    assert!(shared_ls.set(shared1.clone()));
    assert!(b_only_ls.set(b1.clone()));

    assert!(!rt_a.frame(1.0 / 60.0));
    assert_eq!(rt_a.core().tree.build_gen, a_build0);
    assert_eq!(rt_a.core().paint.fast.or_init().active_shape_splices, 1);
    assert!(!rt_a.core().has_dirty_active_shape());

    assert!(rt_b.core().has_dirty_active_shape(), "Window B must still see shared shape dirty");
    assert!(!rt_b.frame(1.0 / 60.0));
    assert_eq!(rt_b.core().tree.build_gen, b_build0);
    assert_eq!(rt_b.core().paint.fast.or_init().active_shape_splices, 1);
    assert_eq!(rt_b.core().cache_counts().paint_misses, 2, "Window B must splice both shared and b-only");
    assert!(!rt_b.core().has_dirty_active_shape());
    assert_bit_identical(&rt_b, &make_fresh_b(shared1, b1.clone()), "Window B after Window A painted shared+private");

    // 2. Update ONLY the shared shape; Window A paints first, Window B still repaints in Hold or Live.
    let shared2 = fixed_bars(2, 3, 120.0, 24.0, BAR_A, Shape::new());
    assert!(shared_ls.set(shared2.clone()));

    assert!(!rt_a.frame(1.0 / 60.0));
    assert_eq!(rt_a.core().paint.fast.or_init().active_shape_splices, 2);
    assert!(!rt_a.core().has_dirty_active_shape());

    assert!(rt_b.core().has_dirty_active_shape(), "Window B must still see shared-only update dirty");
    RuntimeCore::with_passive_shape_mode_in(&mut rt_b, Runtime::core_mut, PassiveShapeMode::Hold, |r| {
        assert!(!r.frame(1.0 / 60.0));
    });
    assert_eq!(rt_b.core().tree.build_gen, b_build0);
    assert_eq!(rt_b.core().paint.fast.or_init().active_shape_splices, 2);
    assert_eq!(rt_b.core().cache_counts().paint_misses, 1);
    assert!(!rt_b.core().has_dirty_active_shape());
    assert_bit_identical(&rt_b, &make_fresh_b(shared2, b1), "Window B after Window A painted shared-only");
}

#[test]
fn two_windows_sharing_cloned_shape_builder_non_recording_pass_still_repaints_window_b() {
    struct WinA {
        shared_el: El,
    }
    struct WinB {
        shared_el: El,
        launched: bool,
    }

    fn view_a(st: &WinA, _: &mut Cx<WinA>) -> El {
        col().key("root-a").size(160.0, 100.0).fill(BG).child(st.shared_el.clone())
    }

    fn view_b(st: &WinB, _: &mut Cx<WinB>) -> El {
        let mut root = col()
            .key("root-b")
            .size(160.0, 100.0)
            .fill(BG)
            .child(st.shared_el.clone())
            .child(el().key("src").size(60.0, 20.0).fill(SIBLING).child(text("go")))
            .child(el().key("gap").size(120.0, 20.0));
        if st.launched {
            root = root.child(el().key("dst").size(60.0, 20.0).fill(BAR_B).child(text("go")));
        }
        root
    }

    let make_fresh_b = |shared_sh: Shape, launched: bool| {
        let shared_ls = LiveShape::new(shared_sh);
        let mut r = Runtime::new(
            WinB {
                shared_el: canvas_live(&shared_ls).key("shared").size(120.0, 24.0),
                launched,
            },
            view_b,
            (160.0, 100.0),
            Env::new(true, 1.0),
        );
        r.core_mut().track_marks = true;
        r.frame(0.0);
        r
    };

    let shared_ls = LiveShape::new(fixed_bars(0, 3, 120.0, 24.0, BAR_A, Shape::new()));
    let shared_el = canvas_live(&shared_ls).key("shared").size(120.0, 24.0);

    let mut rt_a = Runtime::new(
        WinA { shared_el: shared_el.clone() },
        view_a,
        (160.0, 100.0),
        Env::new(true, 1.0),
    );
    let mut rt_b = Runtime::new(
        WinB { shared_el, launched: false },
        view_b,
        (160.0, 100.0),
        Env::new(true, 1.0),
    );
    rt_a.core_mut().track_marks = true;
    rt_b.core_mut().track_marks = true;
    rt_a.frame(0.0);
    rt_b.frame(0.0);

    let sb_a = rt_a
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("shared"))
        .and_then(|n| n.vis.cold.get())
        .and_then(|vc| vc.shape_builder.as_ref())
        .expect("Window A shared ShapeBuilder");
    let sb_b = rt_b
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("shared"))
        .and_then(|n| n.vis.cold.get())
        .and_then(|vc| vc.shape_builder.as_ref())
        .expect("Window B shared ShapeBuilder");
    assert!(Rc::ptr_eq(sb_a, sb_b), "cloned El must share one Rc<ShapeBuilder>");

    // 1. Force Window B through a real non-recording pass (`flying` active via `tx.launch`),
    //    which removes Window B's splice slot while keeping its per-window `painted_revs` entry.
    rt_b.update(|st, tx| {
        st.launched = true;
        tx.launch("src", "dst");
    });
    assert!(rt_b.frame(1.0 / 120.0), "launched flight starts animating");
    assert!(!rt_b.core().motion.flying.is_empty(), "flight must be airborne");
    assert!(!rt_b.core().paint.keep.or_init().is_recording(), "flying frame must be non-recording");
    let (shared_id_b, shared_epoch_b) = rt_b
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("shared"))
        .map(|n| (n.id, n.epoch))
        .expect("Window B shared node");
    assert!(
        !rt_b.core().paint.fast.or_init().has_shape_slot(shared_id_b),
        "non-recording pass must leave Window B's splice slot absent",
    );

    // Update shared shape and paint Window A first (advancing shared ShapeBuilder state).
    let shared1 = fixed_bars(1, 3, 120.0, 24.0, BAR_A, Shape::new());
    assert!(shared_ls.set(shared1.clone()));
    assert!(!rt_a.frame(1.0 / 60.0));
    assert!(!rt_a.core().has_dirty_active_shape());

    // Window B's splice slot is absent, yet its dedicated `painted_revs` table still reports dirty.
    assert!(
        rt_b.core().has_dirty_active_shape(),
        "Window B must still detect shared update dirty after a non-recording pass",
    );
    let b_build_before = rt_b.core().tree.build_gen;
    rt_b.frame(1.0 / 60.0);
    assert!(rt_b.core().tree.build_gen > b_build_before, "Window B must repaint via full build");
    assert!(!rt_b.core().has_dirty_active_shape(), "Window B is clean after repainting rev 1");
    for _ in 0..240 {
        if !rt_b.frame(1.0 / 60.0) {
            break;
        }
    }
    assert!(rt_b.core().motion.flying.is_empty(), "launched flight settled");
    assert_bit_identical(&rt_b, &make_fresh_b(shared1, true), "Window B after non-recording pass");

    // 2. Clear Window B's per-window state via `release_hidden()` so BOTH splice slot and
    //    `painted_revs` entry are absent, paint Window A first, and confirm Window B treats the
    //    missing entry as dirty (`None != Some(rev)`) rather than falling back to ShapeBuilder.
    rt_b.core_mut().release_hidden();
    assert!(!rt_b.core().paint.fast.or_init().has_shape_slot(shared_id_b));
    assert_eq!(rt_b.core().shape_painted_rev(shared_id_b, shared_epoch_b), None);

    let shared2 = fixed_bars(2, 3, 120.0, 24.0, BAR_A, Shape::new());
    assert!(shared_ls.set(shared2.clone()));
    assert!(!rt_a.frame(1.0 / 60.0));
    assert!(!rt_a.core().has_dirty_active_shape());

    assert!(
        rt_b.core().has_dirty_active_shape(),
        "Window B with missing painted_revs entry must treat shared shape as dirty",
    );
    let b_build_before2 = rt_b.core().tree.build_gen;
    assert!(!rt_b.frame(1.0 / 60.0));
    assert!(rt_b.core().tree.build_gen > b_build_before2);
    assert!(!rt_b.core().has_dirty_active_shape());
    assert_bit_identical(&rt_b, &make_fresh_b(shared2, true), "Window B after release_hidden");
}

#[test]
fn fill_diagram_active_update_fails_closed_without_mutating_outline_store() {
    struct DiagSt {
        ls: LiveShape,
    }

    fn diag_view(st: &DiagSt, _: &mut Cx<DiagSt>) -> El {
        col().key("root").size(80.0, 80.0).fill(BG).child(canvas_live(&st.ls).key("ls").size(60.0, 60.0))
    }

    let ls = LiveShape::new(Shape::new().rect([4.0, 4.0, 20.0, 20.0], BAR_A));
    let mut rt = Runtime::new(DiagSt { ls: ls.clone() }, diag_view, (80.0, 80.0), Env::new(true, 1.0));
    rt.core_mut().text.atlas.outlines.set_support(crate::text::outline::Support::Drawn);
    rt.frame(0.0);

    // Baseline 1-rect update splices cleanly without full build().
    let b0 = rt.core().tree.build_gen;
    assert!(ls.set(Shape::new().rect([8.0, 8.0, 24.0, 24.0], BAR_A)));
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(rt.core().tree.build_gen, b0);
    assert_eq!(rt.core().paint.fast.or_init().active_shape_splices, 1);
    assert!(!rt.core().text.atlas.outlines.has_records());
    assert_eq!(rt.core().text.atlas.outlines.diagram_texels_used(), 0);
    assert!(rt.core().text.atlas.outlines.diagram_cache().is_empty());

    // Switch to a 1-instance FillDiagram: speculative splice must reject BEFORE touching OutlineStore.
    let circle = crate::shape::DiagramPathSpec::ellipse([20.0, 20.0], 18.0, 18.0);
    let diag_shape = Shape::new().fill_diagram_path(circle, BAR_B);
    let outlines_gen0 = rt.core().text.atlas.outlines.generation();
    assert!(ls.set(diag_shape.clone()));
    assert!(!rt.core_mut().try_splice_active_shapes(), "FillDiagram must reject speculative splice");
    assert!(!rt.core().text.atlas.outlines.has_records(), "rejected splice must not install outline records");
    assert_eq!(rt.core().text.atlas.outlines.diagram_texels_used(), 0, "rejected splice must not consume diagram texels");
    assert!(rt.core().text.atlas.outlines.diagram_cache().is_empty(), "rejected splice must not populate diagram cache");
    assert_eq!(rt.core().text.atlas.outlines.generation(), outlines_gen0);

    // Frame falls back to full build(), renders analytic outline, and matches a fresh window bit-for-bit.
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(rt.core().tree.build_gen, b0 + 1);
    assert_eq!(rt.core().paint.fast.or_init().active_shape_splices, 1);
    assert!(rt.core().text.atlas.outlines.has_records());

    let mut fresh = Runtime::new(DiagSt { ls: LiveShape::new(diag_shape) }, diag_view, (80.0, 80.0), Env::new(true, 1.0));
    fresh.core_mut().text.atlas.outlines.set_support(crate::text::outline::Support::Drawn);
    fresh.frame(0.0);
    assert_bit_identical(&rt, &fresh, "FillDiagram fallback full build parity");
}

#[test]
fn two_cloned_nodes_sharing_shape_builder_in_one_window_survive_mid_paint_bump() {
    struct St {
        shared_el: El,
        ls_bump: LiveShape,
        bump_armed: Rc<Cell<bool>>,
        tick: u32,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let ls_bump = st.ls_bump.clone();
        let bump_armed = Rc::clone(&st.bump_armed);
        col()
            .key("root")
            .size(160.0, 96.0)
            .fill(BG)
            .child(st.shared_el.clone().key("clone-1"))
            .child(st.shared_el.clone().key("clone-2"))
            .child(
                el().key("trigger")
                    .size(120.0, 20.0)
                    .fill(if st.tick % 2 == 0 { SIBLING } else { BG })
                    .shape_with(move |_, _| {
                        if bump_armed.replace(false) {
                            // Mid-paint bump after both clones resolved rev 1 and before
                            // `finish_versioned_shape_frame()` runs: neither clone may record rev 2.
                            assert!(ls_bump.set(fixed_bars(2, 3, 120.0, 24.0, BAR_A, Shape::new())));
                        }
                        Shape::new()
                    }),
            )
    }

    let make_fresh = |sh: Shape, tick: u32| {
        let ls = LiveShape::new(sh);
        let shared_el = canvas_live(&ls).size(120.0, 24.0);
        let mut r = Runtime::new(
            St { shared_el, ls_bump: ls, bump_armed: Rc::new(Cell::new(false)), tick },
            view,
            (160.0, 96.0),
            Env::new(true, 1.0),
        );
        r.core_mut().track_marks = true;
        r.frame(0.0);
        r
    };

    let shared_ls = LiveShape::new(fixed_bars(0, 3, 120.0, 24.0, BAR_A, Shape::new()));
    let shared_el = canvas_live(&shared_ls).size(120.0, 24.0);
    let bump_armed = Rc::new(Cell::new(false));
    let mut rt = Runtime::new(
        St {
            shared_el,
            ls_bump: shared_ls.clone(),
            bump_armed: Rc::clone(&bump_armed),
            tick: 0,
        },
        view,
        (160.0, 96.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().track_marks = true;
    rt.frame(0.0);

    let (id1, epoch1, sb1) = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("clone-1"))
        .map(|n| {
            let sb = Rc::clone(
                n.vis
                    .cold
                    .get()
                    .and_then(|vc| vc.shape_builder.as_ref())
                    .expect("clone-1 ShapeBuilder"),
            );
            (n.id, n.epoch, sb)
        })
        .expect("clone-1 node");
    let (id2, epoch2, sb2) = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("clone-2"))
        .map(|n| {
            let sb = Rc::clone(
                n.vis
                    .cold
                    .get()
                    .and_then(|vc| vc.shape_builder.as_ref())
                    .expect("clone-2 ShapeBuilder"),
            );
            (n.id, n.epoch, sb)
        })
        .expect("clone-2 node");
    assert_ne!(id1, id2);
    assert!(Rc::ptr_eq(&sb1, &sb2), "cloned nodes in one window must share one Rc<ShapeBuilder>");

    // Advance to rev 1 and force a full build whose later sibling bumps shared_ls to rev 2 mid-paint.
    let rev1 = fixed_bars(1, 3, 120.0, 24.0, BAR_A, Shape::new());
    let rev2 = fixed_bars(2, 3, 120.0, 24.0, BAR_A, Shape::new());
    assert!(shared_ls.set(rev1.clone()));
    bump_armed.set(true);
    rt.update(|st, tx| {
        tx.instant();
        st.tick = 1;
    });
    assert!(!rt.frame(1.0 / 60.0));
    assert!(!bump_armed.get(), "mid-paint bump hook must have fired");
    assert_eq!(shared_ls.rev(), 2);
    assert_eq!(rt.core().shape_painted_rev(id1, epoch1), Some(1));
    assert_eq!(
        rt.core().shape_painted_rev(id2, epoch2),
        Some(1),
        "second cloned node must record rev 1 before the shared snapshot is cleared",
    );
    assert!(rt.core().has_dirty_active_shape());
    assert!(sb1.is_dirty(), "shared ShapeBuilder::last_painted_rev must remain at rev 1");
    assert_bit_identical(&rt, &make_fresh(rev1, 1), "mid-paint bump frame emitted rev 1 on both clones");

    // Follow-up frame repaints BOTH clones to rev 2 and settles clean.
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(rt.core().shape_painted_rev(id1, epoch1), Some(2));
    assert_eq!(rt.core().shape_painted_rev(id2, epoch2), Some(2));
    assert!(!rt.core().has_dirty_active_shape());
    assert!(!sb1.is_dirty());
    assert_bit_identical(&rt, &make_fresh(rev2, 1), "follow-up frame painted rev 2 on both clones");

    // Resting active update splices BOTH cloned nodes cleanly in one pass.
    let rev3 = fixed_bars(3, 3, 120.0, 24.0, BAR_A, Shape::new());
    let build_before_splice = rt.core().tree.build_gen;
    assert!(shared_ls.set(rev3.clone()));
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(rt.core().tree.build_gen, build_before_splice);
    assert_eq!(rt.core().paint.fast.or_init().active_shape_splices, 1);
    assert_eq!(rt.core().cache_counts().paint_misses, 2, "both cloned nodes must splice to rev 3");
    assert_eq!(rt.core().shape_painted_rev(id1, epoch1), Some(3));
    assert_eq!(rt.core().shape_painted_rev(id2, epoch2), Some(3));
    assert!(!rt.core().has_dirty_active_shape());
    assert_bit_identical(&rt, &make_fresh(rev3, 1), "active splice updated both cloned nodes to rev 3");
}

#[test]
fn passive_hold_with_missing_local_painted_rev_does_not_inherit_other_window_rev() {
    struct WinA {
        shared_el: El,
    }
    struct WinB {
        shared_el: El,
    }

    fn view_a(st: &WinA, _: &mut Cx<WinA>) -> El {
        col().key("root-a").size(160.0, 80.0).fill(BG).child(st.shared_el.clone())
    }

    fn view_b(st: &WinB, _: &mut Cx<WinB>) -> El {
        col().key("root-b").size(160.0, 80.0).fill(BG).child(st.shared_el.clone())
    }

    let make_fresh_b = |rev_val: u64| {
        let rev = Rc::new(Cell::new(rev_val));
        let rev_draw = Rc::clone(&rev);
        let shared_el = el().key("shared-passive").size(120.0, 24.0).shape_with_rev(
            rev,
            move |[w, h], _, sh| fixed_bars(rev_draw.get() as u32, 3, w, h, BAR_A, sh),
        );
        let mut r = Runtime::new(WinB { shared_el }, view_b, (160.0, 80.0), Env::new(true, 1.0));
        r.core_mut().track_marks = true;
        r.frame(0.0);
        r
    };

    let rev = Rc::new(Cell::new(0u64));
    let rev_draw = Rc::clone(&rev);
    let shared_el = el().key("shared-passive").size(120.0, 24.0).shape_with_rev(
        Rc::clone(&rev),
        move |[w, h], _, sh| fixed_bars(rev_draw.get() as u32, 3, w, h, BAR_A, sh),
    );

    let mut rt_a = Runtime::new(WinA { shared_el: shared_el.clone() }, view_a, (160.0, 80.0), Env::new(true, 1.0));
    let mut rt_b = Runtime::new(WinB { shared_el }, view_b, (160.0, 80.0), Env::new(true, 1.0));
    rt_a.core_mut().track_marks = true;
    rt_b.core_mut().track_marks = true;
    rt_a.frame(0.0);
    rt_b.frame(0.0);

    let sb_a = rt_a
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("shared-passive"))
        .and_then(|n| n.vis.cold.get())
        .and_then(|vc| vc.shape_builder.as_ref())
        .expect("Window A passive ShapeBuilder");
    let (id_b, epoch_b, sb_b) = rt_b
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("shared-passive"))
        .map(|n| {
            let sb = n
                .vis
                .cold
                .get()
                .and_then(|vc| vc.shape_builder.as_ref())
                .expect("Window B passive ShapeBuilder");
            (n.id, n.epoch, sb)
        })
        .expect("Window B passive node");
    assert!(Rc::ptr_eq(sb_a, sb_b), "cloned passive El must share one Rc<ShapeBuilder>");
    assert_eq!(rt_b.core().shape_painted_rev(id_b, epoch_b), Some(0));

    // Drop Window B's local painted_revs entry, bump passive rev to 1, and live-paint Window A
    // so shared ShapeBuilder::last_painted_rev advances to Some(1).
    rt_b.core_mut().release_hidden();
    assert_eq!(rt_b.core().shape_painted_rev(id_b, epoch_b), None);
    rev.set(1);
    assert!(!rt_a.frame(1.0 / 60.0));
    assert!(!rt_a.core().has_dirty_versioned_shape());

    // A passive Hold pass on Window B must NOT populate its missing local painted_revs entry from
    // shared ShapeBuilder::last_painted_rev via effective_rev(Hold).
    RuntimeCore::with_passive_shape_mode_in(&mut rt_b, Runtime::core_mut, PassiveShapeMode::Hold, |r| {
        assert!(!r.frame(1.0 / 60.0));
    });
    let epoch_b = rt_b.core().tree.nodes.iter().find(|n| n.id == id_b).expect("rebuilt Window B passive node").epoch;
    assert_eq!(
        rt_b.core().shape_painted_rev(id_b, epoch_b),
        None,
        "Hold pass must leave missing local passive painted_revs entry unrecorded",
    );
    assert!(rt_b.core().has_dirty_passive_shape(), "Window B must remain dirty until Live paint");
    assert!(rt_b.core().has_dirty_versioned_shape());

    // Promoting Window B in Live mode records rev 1 locally and matches a fresh window bit-for-bit.
    assert!(rt_b.core_mut().repaint_dirty_versioned_shapes());
    assert_eq!(rt_b.core().shape_painted_rev(id_b, epoch_b), Some(1));
    assert!(!rt_b.core().has_dirty_passive_shape());
    assert!(!rt_b.core().has_dirty_versioned_shape());
    assert_bit_identical(&rt_b, &make_fresh_b(1), "Window B after Live promotion matches rev 1");

    // With an existing same-epoch local entry (Some(1)), bumping rev to 2 + painting Window A +
    // running Hold on Window B keeps local painted_revs at Some(1) until Window B promotes.
    rev.set(2);
    assert!(!rt_a.frame(1.0 / 60.0));
    RuntimeCore::with_passive_shape_mode_in(&mut rt_b, Runtime::core_mut, PassiveShapeMode::Hold, |r| {
        assert!(!r.frame(1.0 / 60.0));
    });
    assert_eq!(rt_b.core().shape_painted_rev(id_b, epoch_b), Some(1));
    assert!(rt_b.core().has_dirty_passive_shape());
    assert!(rt_b.core_mut().repaint_dirty_versioned_shapes());
    assert_eq!(rt_b.core().shape_painted_rev(id_b, epoch_b), Some(2));
    assert!(!rt_b.core().has_dirty_passive_shape());
    assert_bit_identical(&rt_b, &make_fresh_b(2), "Window B after second Live promotion matches rev 2");
}
