#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::el::{PassiveShapeMode, ShapeBuilder};
use crate::render::{KIND_GLYPH, KIND_RECT};
use crate::runtime::RuntimeCore;
use crate::window::Presented;
use crate::{Color, Cx, El, Env, Runtime, Shape, col, el, icon, row};

const BAR_A: Color = Color { r: 0.2, g: 0.7, b: 0.4, a: 1.0 };
const BAR_B: Color = Color { r: 0.85, g: 0.35, b: 0.25, a: 1.0 };
const SIBLING: Color = Color { r: 0.15, g: 0.2, b: 0.3, a: 1.0 };

static SPINNER_ARC: crate::Icon = crate::Icon {
    name: "shape-rev-test-arc",
    view: 16.0,
    body: r#"<path d="M8 2A6 6 0 0 1 13.258 10.89" stroke="currentColor" stroke-width="2" stroke-linecap="round" fill="none"/>"#,
};

fn surface_config(width: u32, height: u32) -> rune_gpu::SurfaceConfiguration {
    rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
        width,
        height,
        present_mode: rune_gpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: 2,
        alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: Default::default(),
    }
}

fn rect_widths<S: 'static>(rt: &Runtime<S>) -> Vec<f32> {
    rt.instances
        .iter()
        .filter(|q| q.params[1] == KIND_RECT)
        .map(|q| q.rect[2])
        .collect()
}

#[test]
fn shape_builder_rev_caches_recycles_holds_and_defers_dirty_clear_to_mark_live_painted() {
    let rev = Rc::new(Cell::new(0u64));
    let calls = Rc::new(Cell::new(0usize));
    let seen_caps = Rc::new(RefCell::new(Vec::<usize>::new()));

    let rev_c = Rc::clone(&rev);
    let calls_c = Rc::clone(&calls);
    let caps_c = Rc::clone(&seen_caps);
    let sb = ShapeBuilder::new_rev(Rc::clone(&rev), move |[w, h], _scale, mut shape| {
        calls_c.set(calls_c.get() + 1);
        caps_c.borrow_mut().push(shape.ops.capacity());
        if shape.ops.capacity() < 32 {
            shape = Shape::with_capacity(32);
        }
        let n = (rev_c.get() as usize % 8) + 1;
        for i in 0..n {
            shape = shape.rect([i as f32 * 4.0, 0.0, (w * 0.1).max(2.0), h], BAR_A);
        }
        shape
    });

    assert!(sb.is_versioned());
    assert!(sb.is_dirty(), "unpainted versioned builder starts dirty");

    // Live resolve builds at rev 0, allocates >= 32 op slots, and does NOT clear is_dirty()
    // (only `mark_live_painted` from the main window `finish_paint_frame` clears it).
    let s0 = sb.resolve([100.0, 20.0], 1.0, PassiveShapeMode::Live).unwrap();
    let ptr0 = Rc::as_ptr(&s0);
    let cap0 = s0.ops.capacity();
    assert_eq!(s0.ops.len(), 1);
    assert!(cap0 >= 32);
    assert_eq!(calls.get(), 1);
    assert!(sb.is_dirty(), "off-screen resolve must not mark builder live-painted");
    sb.mark_live_painted();
    assert!(!sb.is_dirty());

    // Equal (size, scale, rev) hits cache without calling builder.
    let s0_hit = sb.resolve([100.0, 20.0], 1.0, PassiveShapeMode::Live).unwrap();
    assert!(Rc::ptr_eq(&s0, &s0_hit));
    assert_eq!(calls.get(), 1);
    drop(s0_hit);
    drop(s0);

    // Bump rev to 1: Hold mode returns cached rev 0 without invoking builder and keeps dirty flag.
    rev.set(1);
    assert!(sb.is_dirty());
    assert_eq!(sb.effective_rev(PassiveShapeMode::Hold), 0);
    assert_eq!(sb.effective_rev(PassiveShapeMode::Live), 1);
    let held = sb.resolve([100.0, 20.0], 1.0, PassiveShapeMode::Hold).unwrap();
    assert_eq!(held.ops.len(), 1);
    assert_eq!(calls.get(), 1, "Hold mode must reuse rev 0 without calling build");
    assert!(sb.is_dirty(), "Hold mode must preserve pending revision");
    drop(held);

    // Next Live resolve rebuilds at rev 1, recycling BOTH the Rc box and Vec<Op> capacity.
    let s1 = sb.resolve([100.0, 20.0], 1.0, PassiveShapeMode::Live).unwrap();
    assert_eq!(calls.get(), 2);
    assert_eq!(s1.ops.len(), 2);
    assert_eq!(Rc::as_ptr(&s1), ptr0, "uniquely owned Rc<Shape> should be reused in place");
    assert_eq!(seen_caps.borrow()[1], cap0, "Vec<Op> capacity should be recycled into builder");
    assert!(sb.is_dirty(), "resolve alone must not clear dirty before mark_live_painted");
    sb.mark_live_painted();
    assert!(!sb.is_dirty());

    // Holding an external clone of s1 prevents in-place mutation and allocates safely.
    rev.set(2);
    let s2 = sb.resolve([100.0, 20.0], 1.0, PassiveShapeMode::Live).unwrap();
    assert_eq!(calls.get(), 3);
    assert_eq!(s1.ops.len(), 2, "external clone must stay untouched");
    assert_eq!(s2.ops.len(), 3);
    assert_ne!(Rc::as_ptr(&s2), Rc::as_ptr(&s1));
    assert_eq!(seen_caps.borrow()[2], 0, "shared cache entry must pass fresh empty Shape");
}

#[test]
fn shape_builder_drops_cache_borrow_before_invoking_closure() {
    let slot: Rc<RefCell<Option<Rc<ShapeBuilder>>>> = Rc::new(RefCell::new(None));
    let depth = Rc::new(Cell::new(0usize));
    let rev = Rc::new(Cell::new(0u64));

    let slot_c = Rc::clone(&slot);
    let depth_c = Rc::clone(&depth);
    let sb = Rc::new(ShapeBuilder::new_rev(Rc::clone(&rev), move |[w, h], scale, sh| {
        let d = depth_c.get();
        depth_c.set(d + 1);
        if d == 0 {
            // Re-entrant resolve on the same ShapeBuilder must not panic with BorrowMutError.
            let inner = slot_c.borrow().as_ref().unwrap().resolve([w * 0.5, h], scale, PassiveShapeMode::Live);
            assert!(inner.is_some());
        }
        sh.rect([0.0, 0.0, w, h], BAR_A)
    }));
    *slot.borrow_mut() = Some(Rc::clone(&sb));

    let out = sb.resolve([80.0, 20.0], 1.0, PassiveShapeMode::Live).unwrap();
    assert_eq!(out.ops.len(), 1);
    assert_eq!(depth.get(), 2);
}

#[test]
fn offscreen_resolve_does_not_clear_window_dirty_flag_or_break_quiet_hold() {
    struct St {
        rev: Rc<Cell<u64>>,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let rev = Rc::clone(&st.rev);
        crate::memo::memo("chart-offscreen", 0u8, move || {
            let r = Rc::clone(&rev);
            el().w(100.0).h(20.0).shape_with_rev(rev, move |[_w, h], _, sh| {
                sh.rect([0.0, 0.0, 12.0 + r.get() as f32 * 8.0, h], BAR_A)
            })
        })
    }

    let rev = Rc::new(Cell::new(0));
    let cfg = surface_config(160, 60);
    let mut rt = Runtime::new(St { rev: Rc::clone(&rev) }, view, (160.0, 60.0), Env::new(true, 1.0));
    assert!(!rt.frame(0.0));
    let mut presented = None;
    Presented::record(&mut presented, &rt, &cfg, false);

    // Bump rev, then run an off-screen Peek resolve (as HTML export / drag preview / subtree capture do).
    rev.set(1);
    let idx = rt.core().tree.versioned_shape_nodes[0];
    let exported = rt.core().tree.nodes[idx]
        .vis
        .resolve_shape([100.0, 20.0], 1.0, PassiveShapeMode::Peek)
        .unwrap();
    assert!(matches!(exported.ops[0], crate::shape::Op::Rect { rect, .. } if rect[2] == 20.0));
    assert!(
        rt.core().has_dirty_versioned_shape(),
        "off-screen Peek resolve must leave the window's dirty passive rev intact"
    );

    // A quiet Hold frame after the off-screen Peek must still hit cached rev 0 -> Unchanged with 0 PaintKeep mismatches!
    let animating = RuntimeCore::with_passive_shape_mode_in(
        &mut rt,
        Runtime::core_mut,
        PassiveShapeMode::Hold,
        |r| r.frame(1.0 / 60.0),
    );
    assert!(presented.as_ref().unwrap().unchanged(&rt, &cfg, animating, None));
    assert!(rect_widths(&rt).contains(&12.0));
    assert!(rt.core().has_dirty_versioned_shape());
}

#[test]
fn paint_keep_reuses_siblings_and_invalidates_only_versioned_shape_leaf() {
    struct St {
        rev: Rc<Cell<u64>>,
        calls: Rc<Cell<usize>>,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let rev = Rc::clone(&st.rev);
        let calls = Rc::clone(&st.calls);
        col()
            .w_full()
            .h_full()
            .child(
                // Unchanged sibling subtree (4 nodes: row + 3 leaves).
                row()
                    .key("sib-group")
                    .w_full()
                    .h(24.0)
                    .child(el().w(20.0).h(20.0).fill(SIBLING))
                    .child(el().w(20.0).h(20.0).fill(SIBLING))
                    .child(el().w(20.0).h(20.0).fill(SIBLING)),
            )
            .child(
                // Container + versioned shape leaf (2 nodes + root = 3 nodes on dirty path).
                row().key("chart-wrap").w_full().h(32.0).child(
                    el().key("chart")
                        .w(120.0)
                        .h(20.0)
                        .shape_with_rev(Rc::clone(&rev), move |[_w, h], _scale, shape| {
                            calls.set(calls.get() + 1);
                            let bar_w = 10.0 + (rev.get() as f32) * 15.0;
                            let color = if rev.get() % 2 == 0 { BAR_A } else { BAR_B };
                            shape.rect([0.0, 0.0, bar_w, h], color)
                        }),
                ),
            )
    }

    let rev = Rc::new(Cell::new(0));
    let calls = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        St { rev: Rc::clone(&rev), calls: Rc::clone(&calls) },
        view,
        (200.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().paint.keep.or_insert().strict_check = true;
    rt.frame(0.0);
    let total_nodes = rt.core().tree.nodes.len();
    assert_eq!(total_nodes, 7);
    assert_eq!(rt.core().tree.versioned_shape_nodes.len(), 1);
    assert_eq!(calls.get(), 1);
    assert!(rect_widths(&rt).contains(&10.0));

    // Unchanged rev: entire tree is kept (debug verify mode passes with 0 mismatches).
    rt.core_mut().clear_idle_stamp_for_test();
    rt.frame(1.0 / 60.0);
    assert_eq!(calls.get(), 1);
    assert_eq!(rt.core().paint.keep.or_init().last_kept, total_nodes);
    assert_eq!(rt.core().paint.keep.or_init().check_mismatches, 0);

    // Also test with force_copy enabled (mirrors release keep_copy behavior).
    rt.core_mut().set_paint_keep_force_copy(true);
    rt.core_mut().clear_idle_stamp_for_test();
    rt.frame(1.0 / 60.0);
    assert_eq!(calls.get(), 1);
    assert_eq!(rt.core().paint.keep.or_init().last_kept, total_nodes);

    // Bumping rev is strictly passive: no view dirty, no commit, no wake, no animating.
    let commits_before = rt.stats.commits;
    rev.set(1);
    assert!(!rt.core().stale(), "mutating rev must not dirty view");
    assert!(!rt.core().live_pending(), "mutating rev must not trigger live wake");
    assert_eq!(rt.core().wake_deadline(), None, "mutating rev must not schedule timer wake");
    assert!(!rt.core().animating, "mutating rev must not set animating");

    // Next real frame: only root + chart-wrap + chart (3 nodes) repaint; all 4 sibling nodes copy!
    rt.core_mut().clear_idle_stamp_for_test();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.commits, commits_before, "passive rev update must not trigger commit/layout");
    assert_eq!(calls.get(), 2);
    assert_eq!(rt.core().paint.keep.or_init().last_kept, 4, "unchanged sibling subtree (4 nodes) must be reused");
    assert!(rect_widths(&rt).contains(&25.0));

    // Re-enable debug verify pass and bump rev again: 0 strict PaintKeep mismatches.
    rt.core_mut().set_paint_keep_force_copy(false);
    rev.set(2);
    rt.core_mut().clear_idle_stamp_for_test();
    rt.frame(1.0 / 60.0);
    assert_eq!(calls.get(), 3);
    assert_eq!(rt.core().paint.keep.or_init().last_kept, 4);
    assert_eq!(rt.core().paint.keep.or_init().check_mismatches, 0);
    assert!(rect_widths(&rt).contains(&40.0));
}

#[test]
fn quiet_hold_keeps_idle_frame_unchanged_and_preserves_pending_rev_for_next_draw() {
    struct St {
        rev: Rc<Cell<u64>>,
        calls: Rc<Cell<usize>>,
        label_w: f32,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let rev = Rc::clone(&st.rev);
        let calls = Rc::clone(&st.calls);
        // Memoize the chart so updating `label_w` reuses the existing ShapeBuilder and Hold hits cache.
        let chart = crate::memo::memo("memo-chart", 0u8, move || {
            let r = Rc::clone(&rev);
            el().w(100.0).h(20.0).shape_with_rev(rev, move |[_w, h], _, sh| {
                calls.set(calls.get() + 1);
                sh.rect([0.0, 0.0, 12.0 + r.get() as f32 * 8.0, h], BAR_A)
            })
        });
        col()
            .w_full()
            .h_full()
            .child(el().w(st.label_w).h(12.0).fill(SIBLING))
            .child(chart)
    }

    let rev = Rc::new(Cell::new(0));
    let calls = Rc::new(Cell::new(0));
    let cfg = surface_config(200, 80);
    let mut rt = Runtime::new(
        St { rev: Rc::clone(&rev), calls: Rc::clone(&calls), label_w: 30.0 },
        view,
        (200.0, 80.0),
        Env::new(true, 1.0),
    );
    assert!(!rt.frame(0.0));
    assert_eq!(calls.get(), 1);
    assert!(rect_widths(&rt).contains(&12.0));

    let mut presented = None;
    Presented::record(&mut presented, &rt, &cfg, false);

    // Passive rev advances while idle.
    rev.set(1);
    assert!(rt.core().has_dirty_versioned_shape());

    // Quiet/speculative comparison step (Hold mode): must stay Unchanged without invoking builder.
    let animating = RuntimeCore::with_passive_shape_mode_in(
        &mut rt,
        Runtime::core_mut,
        PassiveShapeMode::Hold,
        |r| r.frame(1.0 / 60.0),
    );
    assert!(
        presented.as_ref().unwrap().unchanged(&rt, &cfg, animating, None),
        "pending passive rev alone must not turn an Unchanged quiet frame into Drawn"
    );
    assert_eq!(calls.get(), 1, "Hold frame must not invoke shape builder");
    assert!(rt.core().has_dirty_versioned_shape(), "pending rev must survive skipped quiet frame");
    assert!(rect_widths(&rt).contains(&12.0));

    // A quiet frame where app state actually changes returns !unchanged without invoking the
    // memoized chart builder during Hold, then repaint_dirty_versioned_shapes() draws rev 1.
    rt.update(|st, _| st.label_w = 50.0);
    let animating = RuntimeCore::with_passive_shape_mode_in(
        &mut rt,
        Runtime::core_mut,
        PassiveShapeMode::Hold,
        |r| r.frame(1.0 / 60.0),
    );
    assert!(!presented.as_ref().unwrap().unchanged(&rt, &cfg, animating, None));
    assert_eq!(calls.get(), 1, "Hold step must still reuse cached rev 0 even when sibling changed");
    assert!(rect_widths(&rt).contains(&12.0));
    assert!(rt.core_mut().repaint_dirty_versioned_shapes());
    assert!(!rt.core().has_dirty_versioned_shape());
    assert_eq!(calls.get(), 2, "Live repaint must build rev 1 exactly once");
    assert!(rect_widths(&rt).contains(&20.0));
    // Single-frame PaintKeep counts must not double-count both builds.
    let total_nodes = rt.core().tree.nodes.len() as u32;
    let k = rt.core().paint.keep.or_init();
    assert_eq!(k.frame_hits + k.frame_misses, total_nodes);
}

#[test]
fn unmemoized_view_rebuild_carries_last_painted_rev_for_same_rc_cell() {
    struct St {
        rev: Rc<Cell<u64>>,
        tick: u32,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let rev = Rc::clone(&st.rev);
        let _ = st.tick;
        el().key("chart").w(100.0).h(20.0).shape_with_rev(Rc::clone(&rev), move |[_w, h], _, sh| {
            sh.rect([0.0, 0.0, 12.0 + rev.get() as f32 * 8.0, h], BAR_A)
        })
    }

    let rev = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(St { rev: Rc::clone(&rev), tick: 0 }, view, (120.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(!rt.core().has_dirty_versioned_shape());

    // Bump rev and force an unmemoized view rebuild under Hold mode: new ShapeBuilder shares the
    // same Rc<Cell<u64>>, so commit must carry last_painted_rev == Some(0) across the swap!
    rev.set(1);
    rt.update(|st, _| st.tick += 1);
    RuntimeCore::with_passive_shape_mode_in(&mut rt, Runtime::core_mut, PassiveShapeMode::Hold, |r| {
        r.frame(1.0 / 60.0);
    });
    let idx = rt.core().tree.versioned_shape_nodes[0];
    let sb = rt.core().tree.nodes[idx].vis.cold.get().unwrap().shape_builder.as_ref().unwrap();
    assert_eq!(sb.effective_rev(PassiveShapeMode::Hold), 0, "carried last_painted_rev must stay 0");
    assert!(rt.core().has_dirty_versioned_shape());
}

#[test]
fn loop_step_declines_when_versioned_shape_rev_changes_and_quiet_repaint_keeps_loop_pose() {
    struct St {
        rev: Rc<Cell<u64>>,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let rev = Rc::clone(&st.rev);
        col()
            .w_full()
            .h_full()
            .padding(8.0)
            .child(
                icon(&SPINNER_ARC, 16.0)
                    .key("spin")
                    .color(Color::WHITE)
                    .looping(rune_motion::LoopSpec::rotation(1.0)),
            )
            .child(el().key("chart").w(80.0).h(20.0).shape_with_rev(
                Rc::clone(&rev),
                move |[_w, h], _, sh| {
                    let r = rev.get();
                    let sh = sh.rect([0.0, 0.0, 10.0 + r as f32 * 5.0, h], BAR_A);
                    if r > 0 { sh.rect([20.0, 0.0, 2.0, h], BAR_B) } else { sh }
                },
            ))
    }

    let glyph_turn = |rt: &Runtime<St>| {
        rt.instances
            .iter()
            .find(|q| q.params[1] == KIND_GLYPH)
            .expect("spinner glyph")
            .params[0]
    };

    let rev = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(St { rev: Rc::clone(&rev) }, view, (160.0, 100.0), Env::new(true, 1.0));
    rt.wall_start = Some(crate::time::now());
    assert!(rt.frame(0.0));
    let turn0 = glyph_turn(&rt);

    // Clean versioned shape: loop_step succeeds normally.
    assert!(rt.core_mut().loop_step(1.0 / 60.0).is_ok());

    // A length-changing rev bump declines loop_step in Live mode so Hold + quiet repaint handles it.
    rev.set(1);
    assert_eq!(rt.core_mut().loop_step(1.0 / 60.0), Err("versioned shape changed"));

    // Simulate WindowFrame::step_quiet when dirty: skip loop_step, run clock_advance/frame in Hold
    // (advancing scene loop poses), then on_quiet_will_draw runs repaint_dirty_versioned_shapes().
    RuntimeCore::with_passive_shape_mode_in(&mut rt, Runtime::core_mut, PassiveShapeMode::Hold, |r| {
        r.frame(0.1);
    });
    let turn_after_hold = glyph_turn(&rt);
    assert_ne!(turn_after_hold, turn0, "Hold clock_advance must advance spinner rotation");
    assert!(rect_widths(&rt).contains(&10.0), "Hold step holds old chart rev 0");

    assert!(rt.core_mut().repaint_dirty_versioned_shapes());
    assert_eq!(glyph_turn(&rt), turn_after_hold, "Live repaint must preserve the updated spinner pose");
    assert!(rect_widths(&rt).contains(&15.0), "Live repaint must draw new chart rev 1");
    assert!(rt.core_mut().loop_step(1.0 / 60.0).is_ok());
}

#[test]
fn enclosing_cache_layer_invalidates_for_single_and_shared_rev_sibling_charts() {
    struct St {
        rev: Rc<Cell<u64>>,
        calls_a: Rc<Cell<usize>>,
        calls_b: Rc<Cell<usize>>,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let rev_a = Rc::clone(&st.rev);
        let rev_b = Rc::clone(&st.rev);
        let calls_a = Rc::clone(&st.calls_a);
        let calls_b = Rc::clone(&st.calls_b);
        // Layout produces cache node + two sibling versioned charts with default paint props
        // sharing one Rc<Cell<u64>> (including node IDs 3 & 4 inside a wrapper row).
        col()
            .w(200.0)
            .h(60.0)
            .cache()
            .child(
                row()
                    .w(200.0)
                    .h(40.0)
                    .child(el().w(80.0).h(20.0).shape_with_rev(Rc::clone(&rev_a), move |[_w, h], _, sh| {
                        calls_a.set(calls_a.get() + 1);
                        let w = 14.0 + ((rev_a.get() ^ (rev_a.get() >> 60)) & 0x1f) as f32;
                        sh.rect([0.0, 0.0, w, h], BAR_A)
                    }))
                    .child(el().w(80.0).h(20.0).shape_with_rev(Rc::clone(&rev_b), move |[_w, h], _, sh| {
                        calls_b.set(calls_b.get() + 1);
                        let w = 18.0 + ((rev_b.get() ^ (rev_b.get() >> 60)) & 0x1f) as f32;
                        sh.rect([0.0, 0.0, w, h], BAR_B)
                    })),
            )
    }

    let rev = Rc::new(Cell::new(0u64));
    let calls_a = Rc::new(Cell::new(0));
    let calls_b = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        St { rev: Rc::clone(&rev), calls_a: Rc::clone(&calls_a), calls_b: Rc::clone(&calls_b) },
        view,
        (220.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!((calls_a.get(), calls_b.get()), (1, 1));
    // Verify the two sibling charts actually occupy node IDs 3 and 4 (the FxHash additive cancellation pair).
    let ids: Vec<u64> = rt
        .core()
        .tree
        .versioned_shape_nodes
        .iter()
        .map(|&i| rt.core().tree.nodes[i].id.0)
        .collect();
    assert_eq!(ids, vec![3, 4]);

    let cache_id = rt.core().tree.nodes[0].id;
    let sig0 = rt.core().paint.node_caches.or_init()[&cache_id].signature;
    rt.core_mut().text.atlas.resident_caches.insert(cache_id.0, sig0);

    // Unchanged rev: enclosing El::cache elides painting cleanly.
    rt.frame(1.0 / 60.0);
    assert_eq!((calls_a.get(), calls_b.get()), (1, 1));
    assert_eq!(rt.core().paint.node_caches.or_init()[&cache_id].signature, sig0);

    // rev 0 -> 1 must NOT cancel between sibling node IDs 3 and 4!
    rev.set(1);
    rt.frame(1.0 / 60.0);
    assert_eq!((calls_a.get(), calls_b.get()), (2, 2));
    let sig1 = rt.core().paint.node_caches.or_init()[&cache_id].signature;
    assert_ne!(sig1, sig0, "sibling shared-rev 0 -> 1 must invalidate enclosing El::cache");
    rt.core_mut().text.atlas.resident_caches.insert(cache_id.0, sig1);

    // Flipping bit 63 (0 -> 1 << 63) must NOT cancel in additive sibling folding either!
    rev.set(0);
    rt.frame(1.0 / 60.0);
    let sig_zero = rt.core().paint.node_caches.or_init()[&cache_id].signature;
    rt.core_mut().text.atlas.resident_caches.insert(cache_id.0, sig_zero);
    rev.set(1u64 << 63);
    rt.frame(1.0 / 60.0);
    assert_eq!((calls_a.get(), calls_b.get()), (4, 4));
    let sig_hi = rt.core().paint.node_caches.or_init()[&cache_id].signature;
    assert_ne!(sig_hi, sig_zero, "sibling shared-rev 0 -> (1 << 63) must invalidate enclosing El::cache");
}

#[test]
fn versioned_shape_nodes_tracks_mount_and_unmount_and_culled_loop_step() {
    struct St {
        show: bool,
        hidden: bool,
        rev: Rc<Cell<u64>>,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let mut root = col().w_full().h_full().child(
            icon(&SPINNER_ARC, 16.0)
                .key("spin")
                .color(Color::WHITE)
                .looping(rune_motion::LoopSpec::rotation(1.0)),
        );
        if st.show {
            let rev = Rc::clone(&st.rev);
            let chart = el().key("chart").w(80.0).h(20.0).shape_with_rev(
                Rc::clone(&rev),
                move |[_w, h], _, sh| sh.rect([0.0, 0.0, 10.0 + rev.get() as f32 * 5.0, h], BAR_A),
            );
            root = root.child(if st.hidden { el().opacity(0.0).child(chart) } else { chart });
        }
        root
    }

    let rev = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        St { show: false, hidden: true, rev: Rc::clone(&rev) },
        view,
        (160.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.wall_start = Some(crate::time::now());
    rt.frame(0.0);
    assert!(rt.core().tree.versioned_shape_nodes.is_empty());

    // Mount hidden (zero-opacity) versioned shape: tracked in versioned_shape_nodes.
    rt.update(|st, tx| {
        tx.instant();
        st.show = true;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().tree.versioned_shape_nodes.len(), 1);
    assert!(rt.core_mut().loop_step(1.0 / 60.0).is_ok());

    // Bumping rev declines once; after a Live frame observes rev 1, loop_step resumes even while culled.
    rev.set(1);
    assert_eq!(rt.core_mut().loop_step(1.0 / 60.0), Err("versioned shape changed"));
    rt.frame(1.0 / 60.0);
    assert!(rt.core_mut().loop_step(1.0 / 60.0).is_ok());

    // Unmount with instant exit: versioned_shape_nodes returns to empty.
    rt.update(|st, tx| {
        tx.instant();
        st.show = false;
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.core().tree.versioned_shape_nodes.is_empty());
    assert!(!rt.core().has_dirty_versioned_shape());

    // Re-mount visible with an exit fade, then unmount without tx.instant() so prune_exited runs.
    rt.update(|st, tx| {
        tx.instant();
        st.hidden = false;
        st.show = true;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().tree.versioned_shape_nodes.len(), 1);
    rt.update(|st, _| st.show = false);
    for _ in 0..120 {
        rt.frame(1.0 / 30.0);
        if rt.core().tree.versioned_shape_nodes.is_empty() {
            break;
        }
    }
    assert!(rt.core().tree.versioned_shape_nodes.is_empty(), "prune_exited must clear unmounted versioned shape");
    assert!(!rt.core().has_dirty_versioned_shape());
}

#[test]
fn with_passive_shape_mode_restores_live_after_panic() {
    let mut rt = Runtime::new((), |_, _| el().size(10.0, 10.0), (40.0, 40.0), Env::new(true, 1.0));
    assert_eq!(rt.core().paint.passive_shape_mode, PassiveShapeMode::Live);
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        RuntimeCore::with_passive_shape_mode_in(&mut rt, Runtime::core_mut, PassiveShapeMode::Hold, |r| {
            assert_eq!(r.core().paint.passive_shape_mode, PassiveShapeMode::Hold);
            panic!("simulated panic in quiet step");
        });
    }));
    assert!(res.is_err());
    assert_eq!(
        rt.core().paint.passive_shape_mode,
        PassiveShapeMode::Live,
        "drop guard must restore PassiveShapeMode::Live after unwind"
    );
}

#[test]
fn shape_builder_resolve_staged_into_recycles_uniquely_owned_and_protects_shared() {
    let rev = Rc::new(Cell::new(0u64));
    let calls = Rc::new(Cell::new(0usize));
    let seen = Rc::new(RefCell::new(Vec::<(usize, Option<[f32; 2]>, bool)>::new()));

    let rev_c = Rc::clone(&rev);
    let calls_c = Rc::clone(&calls);
    let seen_c = Rc::clone(&seen);
    let sb = ShapeBuilder::new_rev(Rc::clone(&rev), move |[w, h], _scale, mut shape| {
        calls_c.set(calls_c.get() + 1);
        seen_c
            .borrow_mut()
            .push((shape.ops.capacity(), shape.view_box, shape.fixed_arity));
        if shape.ops.capacity() < 32 {
            shape = Shape::with_capacity(32);
        }
        let r = rev_c.get() as f32;
        shape
            .view_box(w, h)
            .with_fixed_arity()
            .rect([0.0, 0.0, 10.0 + r * 2.0, h], BAR_A)
            .rect([40.0, 0.0, 12.0 + r * 3.0, h], BAR_A)
    });

    // Seed initial cached shape (buffer A).
    let s0 = sb.resolve([100.0, 20.0], 1.0, PassiveShapeMode::Live).unwrap();
    let rc_ptr_a = Rc::as_ptr(&s0);
    let ops_ptr_a = s0.ops.as_ptr();
    sb.mark_live_painted();
    drop(s0);

    // Stage rev 1 without a spare (buffer B): Hold cache stays on buffer A until commit.
    rev.set(1);
    let (r1, opt1) = sb.resolve_staged_into([100.0, 20.0], 1.0, PassiveShapeMode::Live, None);
    let s1 = opt1.unwrap();
    let rc_ptr_b = Rc::as_ptr(&s1);
    let ops_ptr_b = s1.ops.as_ptr();
    assert_eq!(r1, 1);
    assert!(sb.is_dirty());
    let held0 = sb.resolve([100.0, 20.0], 1.0, PassiveShapeMode::Hold).unwrap();
    assert_eq!(Rc::as_ptr(&held0), rc_ptr_a);
    assert_eq!(calls.get(), 2, "Hold must hit cached rev 0 after resolve_staged_into");
    drop(held0);

    // Committing buffer B evicts uniquely owned buffer A for reuse.
    let spare_a = sb
        .commit_staged_returning([100.0, 20.0], 1.0, r1, Some(s1))
        .expect("uniquely owned cached shape should be returned on commit");
    assert_eq!(Rc::as_ptr(&spare_a), rc_ptr_a);
    assert_eq!(spare_a.ops.as_ptr(), ops_ptr_a);
    assert!(!sb.is_dirty());

    // Stage rev 2 into spare_a: exact Rc box and ops buffer pointer are reused, fields cleared.
    rev.set(2);
    let (r2, opt2) = sb.resolve_staged_into([100.0, 20.0], 1.0, PassiveShapeMode::Live, Some(spare_a));
    let s2 = opt2.unwrap();
    assert_eq!(r2, 2);
    assert_eq!(Rc::as_ptr(&s2), rc_ptr_a, "staged resolve must reuse uniquely owned Rc");
    assert_eq!(s2.ops.as_ptr(), ops_ptr_a, "staged resolve must reuse uniquely owned ops buffer");
    let (in_cap, in_vb, in_fixed) = seen.borrow()[2];
    assert!(in_cap >= 32);
    assert_eq!(in_vb, None, "recycled Shape must clear view_box");
    assert!(!in_fixed, "recycled Shape must clear fixed_arity");
    let spare_b = sb
        .commit_staged_returning([100.0, 20.0], 1.0, r2, Some(s2))
        .expect("evicted buffer B should be returned on commit");
    assert_eq!(Rc::as_ptr(&spare_b), rc_ptr_b);

    // Stage rev 3 into spare_b (completes ping-pong). Hold an external clone of cached rev 2 so
    // commit_staged_returning does not hand back a shared Rc<Shape>.
    rev.set(3);
    let (r3, opt3) = sb.resolve_staged_into([100.0, 20.0], 1.0, PassiveShapeMode::Live, Some(spare_b));
    let s3 = opt3.unwrap();
    assert_eq!(Rc::as_ptr(&s3), rc_ptr_b);
    assert_eq!(s3.ops.as_ptr(), ops_ptr_b);
    let shared_rev2 = sb.resolve([100.0, 20.0], 1.0, PassiveShapeMode::Hold).unwrap();
    assert_eq!(Rc::as_ptr(&shared_rev2), rc_ptr_a);
    assert!(
        sb.commit_staged_returning([100.0, 20.0], 1.0, r3, Some(s3)).is_none(),
        "shared cached Rc<Shape> must not be evicted as recyclable"
    );

    // Passing a shared spare (strong_count > 1) must allocate fresh without mutating it in place.
    rev.set(4);
    let ops_before = shared_rev2.ops.clone();
    let (r4, opt4) = sb.resolve_staged_into(
        [100.0, 20.0],
        1.0,
        PassiveShapeMode::Live,
        Some(Rc::clone(&shared_rev2)),
    );
    let s4 = opt4.unwrap();
    assert_eq!(r4, 4);
    assert_ne!(Rc::as_ptr(&s4), Rc::as_ptr(&shared_rev2));
    assert_eq!(shared_rev2.ops, ops_before, "shared spare ops must remain intact");
    assert_eq!(shared_rev2.view_box, Some([100.0, 20.0]));
    assert!(shared_rev2.fixed_arity);
}
