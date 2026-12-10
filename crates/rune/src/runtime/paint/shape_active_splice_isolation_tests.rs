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
    assert_eq!(rt_a.core().paint.fast.active_shape_splices, 1);
    assert!(!rt_a.core().has_dirty_active_shape());

    assert!(rt_b.core().has_dirty_active_shape(), "Window B must still see shared shape dirty");
    assert!(!rt_b.frame(1.0 / 60.0));
    assert_eq!(rt_b.core().tree.build_gen, b_build0);
    assert_eq!(rt_b.core().paint.fast.active_shape_splices, 1);
    assert_eq!(rt_b.core().cache_counts().paint_misses, 2, "Window B must splice both shared and b-only");
    assert!(!rt_b.core().has_dirty_active_shape());
    assert_bit_identical(&rt_b, &make_fresh_b(shared1, b1.clone()), "Window B after Window A painted shared+private");

    // 2. Update ONLY the shared shape; Window A paints first, Window B still repaints in Hold or Live.
    let shared2 = fixed_bars(2, 3, 120.0, 24.0, BAR_A, Shape::new());
    assert!(shared_ls.set(shared2.clone()));

    assert!(!rt_a.frame(1.0 / 60.0));
    assert_eq!(rt_a.core().paint.fast.active_shape_splices, 2);
    assert!(!rt_a.core().has_dirty_active_shape());

    assert!(rt_b.core().has_dirty_active_shape(), "Window B must still see shared-only update dirty");
    RuntimeCore::with_passive_shape_mode_in(&mut rt_b, Runtime::core_mut, PassiveShapeMode::Hold, |r| {
        assert!(!r.frame(1.0 / 60.0));
    });
    assert_eq!(rt_b.core().tree.build_gen, b_build0);
    assert_eq!(rt_b.core().paint.fast.active_shape_splices, 2);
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
    assert!(!rt_b.core().paint.keep.is_recording(), "flying frame must be non-recording");
    let (shared_id_b, shared_epoch_b) = rt_b
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("shared"))
        .map(|n| (n.id, n.epoch))
        .expect("Window B shared node");
    assert!(
        !rt_b.core().paint.fast.has_shape_slot(shared_id_b),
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
    assert!(!rt_b.core().paint.fast.has_shape_slot(shared_id_b));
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
    assert_eq!(rt.core().paint.fast.active_shape_splices, 1);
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
    assert_eq!(rt.core().paint.fast.active_shape_splices, 1);
    assert!(rt.core().text.atlas.outlines.has_records());

    let mut fresh = Runtime::new(DiagSt { ls: LiveShape::new(diag_shape) }, diag_view, (80.0, 80.0), Env::new(true, 1.0));
    fresh.core_mut().text.atlas.outlines.set_support(crate::text::outline::Support::Drawn);
    fresh.frame(0.0);
    assert_bit_identical(&rt, &fresh, "FillDiagram fallback full build parity");
}
