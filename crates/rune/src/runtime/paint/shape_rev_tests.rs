use std::cell::Cell;
use std::rc::Rc;

use crate::el::visual::{PassiveShapeMode, ShapeBuilder};
use crate::render::KIND_RECT;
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

fn surface_config(width: u32, height: u32) -> wgpu::SurfaceConfiguration {
    wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format: wgpu::TextureFormat::Bgra8UnormSrgb,
        width,
        height,
        present_mode: wgpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: 2,
        alpha_mode: wgpu::CompositeAlphaMode::Opaque,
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
fn shape_builder_rev_caches_recycles_and_holds_during_quiet_mode() {
    let rev = Rc::new(Cell::new(0u64));
    let calls = Rc::new(Cell::new(0usize));
    let seen_caps = Rc::new(std::cell::RefCell::new(Vec::<usize>::new()));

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

    // First Live resolve builds at rev 0 and allocates >= 32 op slots.
    let s0 = sb.resolve([100.0, 20.0], 1.0, PassiveShapeMode::Live).unwrap();
    let ptr0 = Rc::as_ptr(&s0);
    let cap0 = s0.ops.capacity();
    assert_eq!(s0.ops.len(), 1);
    assert!(cap0 >= 32);
    assert_eq!(calls.get(), 1);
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
    rt.core_mut().paint.keep.strict_check = true;
    rt.frame(0.0);
    let total_nodes = rt.core().tree.nodes.len();
    assert_eq!(total_nodes, 7);
    assert_eq!(calls.get(), 1);
    assert!(rect_widths(&rt).contains(&10.0));

    // Unchanged rev: entire tree is kept (debug verify mode passes with 0 mismatches).
    rt.frame(1.0 / 60.0);
    assert_eq!(calls.get(), 1);
    assert_eq!(rt.core().paint.keep.last_kept, total_nodes);
    assert_eq!(rt.core().paint.keep.check_mismatches, 0);

    // Also test with force_copy enabled (mirrors release keep_copy behavior).
    rt.core_mut().set_paint_keep_force_copy(true);
    rt.frame(1.0 / 60.0);
    assert_eq!(calls.get(), 1);
    assert_eq!(rt.core().paint.keep.last_kept, total_nodes);

    // Bumping rev is strictly passive: no view dirty, no commit, no wake, no animating.
    let commits_before = rt.stats.commits;
    rev.set(1);
    assert!(!rt.core().stale(), "mutating rev must not dirty view");
    assert!(!rt.core().live_pending(), "mutating rev must not trigger live wake");
    assert_eq!(rt.core().wake_deadline(), None, "mutating rev must not schedule timer wake");
    assert!(!rt.core().animating, "mutating rev must not set animating");

    // Next real frame: only root + chart-wrap + chart (3 nodes) repaint; all 4 sibling nodes copy!
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.commits, commits_before, "passive rev update must not trigger commit/layout");
    assert_eq!(calls.get(), 2);
    assert_eq!(rt.core().paint.keep.last_kept, 4, "unchanged sibling subtree (4 nodes) must be reused");
    assert!(rect_widths(&rt).contains(&25.0));

    // Re-enable debug verify pass and bump rev again: 0 strict PaintKeep mismatches.
    rt.core_mut().set_paint_keep_force_copy(false);
    rev.set(2);
    rt.frame(1.0 / 60.0);
    assert_eq!(calls.get(), 3);
    assert_eq!(rt.core().paint.keep.last_kept, 4);
    assert_eq!(rt.core().paint.keep.check_mismatches, 0);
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
        col()
            .w_full()
            .h_full()
            .child(el().w(st.label_w).h(12.0).fill(SIBLING))
            .child(el().w(100.0).h(20.0).shape_with_rev(Rc::clone(&rev), move |[_w, h], _, sh| {
                calls.set(calls.get() + 1);
                sh.rect([0.0, 0.0, 12.0 + rev.get() as f32 * 8.0, h], BAR_A)
            }))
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

    // Simulated quiet/speculative comparison step (Hold mode): must stay Unchanged!
    rt.core_mut().paint.passive_shape_mode = PassiveShapeMode::Hold;
    let animating = rt.frame(1.0 / 60.0);
    rt.core_mut().paint.passive_shape_mode = PassiveShapeMode::Live;
    assert!(
        presented.as_ref().unwrap().unchanged(&rt, &cfg, animating, None),
        "pending passive rev alone must not turn an Unchanged quiet frame into Drawn"
    );
    assert_eq!(calls.get(), 1, "Hold frame must not invoke shape builder");
    assert!(rt.core().has_dirty_versioned_shape(), "pending rev must survive skipped quiet frame");
    assert!(rect_widths(&rt).contains(&12.0));

    // A quiet frame where app state actually changes returns !unchanged, then on_quiet_will_draw
    // calls repaint_dirty_versioned_shapes() so the drawn frame includes the pending rev immediately.
    rt.update(|st, _| st.label_w = 50.0);
    rt.core_mut().paint.passive_shape_mode = PassiveShapeMode::Hold;
    let animating = rt.frame(1.0 / 60.0);
    rt.core_mut().paint.passive_shape_mode = PassiveShapeMode::Live;
    assert!(!presented.as_ref().unwrap().unchanged(&rt, &cfg, animating, None));
    assert!(rt.core_mut().repaint_dirty_versioned_shapes());
    assert!(!rt.core().has_dirty_versioned_shape());
    assert_eq!(calls.get(), 2);
    assert!(rect_widths(&rt).contains(&20.0));
}

#[test]
fn loop_step_declines_when_versioned_shape_rev_changes_and_runs_when_clean() {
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
                move |[_w, h], _, sh| sh.rect([0.0, 0.0, 10.0 + rev.get() as f32 * 5.0, h], BAR_A),
            ))
    }

    let rev = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(St { rev: Rc::clone(&rev) }, view, (160.0, 100.0), Env::new(true, 1.0));
    rt.wall_start = Some(crate::time::now());
    assert!(rt.frame(0.0));

    // Clean versioned shape: loop_step succeeds normally.
    assert!(rt.core_mut().loop_step(1.0 / 60.0).is_ok());

    // Bumping rev causes loop_step in Live mode to decline so the chart glides on spinner frames.
    rev.set(1);
    assert_eq!(rt.core_mut().loop_step(1.0 / 60.0), Err("versioned shape changed"));

    // After an ordinary frame paints rev 1, loop_step resumes immediately.
    rt.frame(1.0 / 60.0);
    assert!(rect_widths(&rt).contains(&15.0));
    assert!(rt.core_mut().loop_step(1.0 / 60.0).is_ok());
}

#[test]
fn enclosing_cache_layer_invalidates_only_when_versioned_shape_rev_changes() {
    struct St {
        rev: Rc<Cell<u64>>,
        calls: Rc<Cell<usize>>,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let rev = Rc::clone(&st.rev);
        let calls = Rc::clone(&st.calls);
        col().w(120.0).h(40.0).cache().child(el().w(100.0).h(20.0).shape_with_rev(
            Rc::clone(&rev),
            move |[_w, h], _, sh| {
                calls.set(calls.get() + 1);
                sh.rect([0.0, 0.0, 14.0 + rev.get() as f32 * 10.0, h], BAR_A)
            },
        ))
    }

    let rev = Rc::new(Cell::new(0));
    let calls = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        St { rev: Rc::clone(&rev), calls: Rc::clone(&calls) },
        view,
        (160.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(calls.get(), 1);
    let cache_id = rt.core().tree.nodes[0].id;
    let sig0 = rt.core().paint.node_caches[&cache_id].signature;
    // Mark cache resident as the GPU renderer would after rasterizing frame 0.
    rt.core_mut().text.atlas.resident_caches.insert(cache_id.0, sig0);

    // Unchanged rev: enclosing El::cache elides painting cleanly.
    rt.frame(1.0 / 60.0);
    assert_eq!(calls.get(), 1);
    assert_eq!(rt.core().paint.node_caches[&cache_id].signature, sig0);

    // Bumping rev changes cache paint_hash -> cache repaints and produces a new signature.
    rev.set(1);
    rt.frame(1.0 / 60.0);
    assert_eq!(calls.get(), 2);
    let sig1 = rt.core().paint.node_caches[&cache_id].signature;
    assert_ne!(sig1, sig0, "enclosing El::cache must re-rasterize when passive rev changes");
}

#[test]
fn culled_versioned_shape_does_not_keep_declining_loop_step() {
    struct St {
        rev: Rc<Cell<u64>>,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let rev = Rc::clone(&st.rev);
        col()
            .w_full()
            .h_full()
            .child(
                icon(&SPINNER_ARC, 16.0)
                    .key("spin")
                    .color(Color::WHITE)
                    .looping(rune_motion::LoopSpec::rotation(1.0)),
            )
            // Zero-opacity container skips painting the versioned shape leaf.
            .child(el().w(80.0).h(20.0).opacity(0.0).child(
                el().w(80.0).h(20.0).shape_with_rev(Rc::clone(&rev), move |[_w, h], _, sh| {
                    sh.rect([0.0, 0.0, 10.0 + rev.get() as f32 * 5.0, h], BAR_A)
                }),
            ))
    }

    let rev = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(St { rev: Rc::clone(&rev) }, view, (160.0, 100.0), Env::new(true, 1.0));
    rt.wall_start = Some(crate::time::now());
    rt.frame(0.0);
    assert!(rt.core_mut().loop_step(1.0 / 60.0).is_ok());

    rev.set(1);
    assert_eq!(rt.core_mut().loop_step(1.0 / 60.0), Err("versioned shape changed"));
    // Live frame observes rev 1 even though leaf is hidden -> loop_step resumes.
    rt.frame(1.0 / 60.0);
    assert!(rt.core_mut().loop_step(1.0 / 60.0).is_ok());
}