//! Headless `Runtime`, `PaintKeep`, `El::cache`, `Damage`, and `cpu_boot` pixel tests for
//! `El::live_cutout_circle`.

#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use std::cell::Cell;
use std::time::Duration;

use super::*;
use crate::render::cpu_boot::{self, Scene, Target};
use crate::render::{KIND_LAYER, KIND_LAYER_END};
use crate::window::damage::{Damage, GlyphAtlas, Plan};
use crate::{Live, Tween};

const BACKDROP: Color = Color { r: 0.1, g: 0.7, b: 0.3, a: 1.0 };
const WHITE: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
const RED: Color = Color { r: 0.9, g: 0.2, b: 0.2, a: 1.0 };

fn layer_radii<S: 'static>(rt: &Runtime<S>) -> Vec<[f32; 4]> {
    rt.instances
        .iter()
        .filter(|i| i.params[1] == KIND_LAYER && i.params[3] != 1.0)
        .map(|i| i.radii)
        .collect()
}

fn layer_end_count<S: 'static>(rt: &Runtime<S>) -> usize {
    rt.instances.iter().filter(|i| i.params[1] == KIND_LAYER_END).count()
}

fn render_cpu<S: 'static>(rt: &Runtime<S>, w: u32, h: u32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (w, h), [0.0; 4]);
    cpu_boot::paint(&scene, &mut Target::new(&mut px, w, h), 1).expect("cpu_boot paints cutout");
    px
}

fn px(buf: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * w + x) * 4) as usize;
    [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
}

#[test]
fn live_cutout_circle_updates_two_holes_without_view_or_commit_and_renders() {
    struct State {
        a: Live<[f32; 4]>,
        b: Live<[f32; 4]>,
        bound: bool,
        views: Cell<u32>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        let mut card = col()
            .key("card")
            .absolute(10.0, 12.0)
            .size(100.0, 60.0)
            .fill(WHITE)
            .child(el().size(100.0, 60.0).fill(RED));
        if s.bound {
            card = card.live_cutout_circle(&s.a).live_cutout_circle(&s.b);
        }
        el().size(120.0, 84.0).fill(BACKDROP).child(card)
    }

    let state = State {
        a: Live::new([25.0, 30.0, 0.0, 0.0]),
        b: Live::new([75.0, 30.0, 0.0, 0.0]),
        bound: true,
        views: Cell::new(0),
    };
    let mut rt = Runtime::new(state, view, (120.0, 84.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);

    // Empty holes keep their layer markers while bound, with clean zero radii.
    assert_eq!(layer_radii(&rt), vec![[0.0; 4], [0.0; 4]]);
    assert_eq!(layer_end_count(&rt), 2);
    let before = render_cpu(&rt, 120, 84);
    let bg_px = px(&before, 120, 2, 2);
    let solid_px = px(&before, 120, 35, 42);
    assert_ne!(solid_px, bg_px, "zero-radius live cutout must leave card intact");

    // Paint-only binding must not declare geometric live_intent or MotionElement::LIVE.
    let info = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("card")).unwrap();
    assert_eq!(info.live_intent, 0);
    let mut motion_els = Vec::new();
    rt.motion_elements(&mut motion_els);
    let motion = motion_els
        .iter()
        .find(|m| rt.element_path(m.id).and_then(|p| p.1) == Some("card"))
        .unwrap();
    assert!(!motion.is(MotionElement::LIVE));

    // Growing both holes repaints immediately with zero view() rebuilds and zero commits.
    let (views, commits) = (rt.state.views.get(), rt.stats.commits);
    assert!(rt.state.a.set([25.0, 30.0, 8.0, 10.0]));
    assert!(rt.state.b.set([75.0, 30.0, 12.0, 14.0]));
    assert!(rt.live_pending());
    assert!(!rt.frame(1.0 / 120.0), "unsmoothed Live::set lands in one frame");
    assert_eq!((rt.state.views.get(), rt.stats.commits), (views, commits));
    assert_eq!(layer_radii(&rt), vec![[35.0, 42.0, 8.0, 10.0], [85.0, 42.0, 12.0, 14.0]]);
    assert_eq!(layer_end_count(&rt), 2);

    let after = render_cpu(&rt, 120, 84);
    assert_eq!(px(&after, 120, 35, 42), bg_px, "first live hole reveals backdrop");
    assert_eq!(px(&after, 120, 85, 42), bg_px, "second live hole reveals backdrop");
    assert_eq!(px(&after, 120, 60, 42), solid_px, "area between holes stays solid");

    // Unrelated rebuild preserves the last latched live holes.
    rt.invalidate();
    rt.frame(0.0);
    assert_eq!(layer_radii(&rt), vec![[35.0, 42.0, 8.0, 10.0], [85.0, 42.0, 12.0, 14.0]]);

    // Removing the bindings removes the cutout layers cleanly.
    rt.state.bound = false;
    rt.invalidate();
    rt.frame(0.0);
    assert!(layer_radii(&rt).is_empty());
}

#[test]
fn live_cutout_circle_handles_edge_cases_and_chaining_with_static_cutouts() {
    struct State {
        hole: Live<[f32; 4]>,
        mode: u8,
        views: Cell<u32>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        let base = el().key("card").absolute(10.0, 10.0).size(80.0, 80.0).fill(WHITE);
        let card = match s.mode {
            0 => base.live_cutout_circle(&s.hole),
            // Static before and after live.
            1 => base
                .cutout_circle([5.0, 6.0], 2.0, 3.0)
                .live_cutout_circle(&s.hole)
                .cutout_circles([([70.0, 70.0], 4.0, 5.0)]),
            // Trailing cutout_circle replaces earlier live cutout.
            _ => base.live_cutout_circle(&s.hole).cutout_circle([40.0, 40.0], 6.0, 7.0),
        };
        el().size(120.0, 120.0).child(card)
    }

    // NaN initial value encodes to zero -> empty hole, no NaN in stream.
    let mut rt = Runtime::new(
        State { hole: Live::new([f32::NAN, 10.0, 4.0, 5.0]), mode: 0, views: Cell::new(0) },
        view,
        (120.0, 120.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    // On a single-leaf element, an empty `[0.0; 4]` layer folds away cleanly on close.
    assert!(layer_radii(&rt).is_empty());

    let (views, commits) = (rt.state.views.get(), rt.stats.commits);

    // Negative inner clamps to 0; outer < inner clamps to inner; scaled by 2x.
    rt.state.hole.set([20.0, 30.0, -5.0, 4.0]);
    rt.frame(1.0 / 120.0);
    assert_eq!(layer_radii(&rt), vec![[60.0, 80.0, 0.0, 8.0]]);

    rt.state.hole.set([20.0, 30.0, 6.0, 2.0]);
    rt.frame(1.0 / 120.0);
    assert_eq!(layer_radii(&rt), vec![[60.0, 80.0, 12.0, 12.0]]);

    // Both radii negative -> empty hole (folded away on a single leaf).
    rt.state.hole.set([20.0, 30.0, -10.0, -1.0]);
    rt.frame(1.0 / 120.0);
    assert!(layer_radii(&rt).is_empty());

    // NaN set is rejected and preserves the previous value.
    rt.state.hole.set([20.0, 30.0, 3.0, 5.0]);
    rt.frame(1.0 / 120.0);
    assert!(!rt.state.hole.set([20.0, 30.0, f32::NAN, 5.0]));
    rt.frame(1.0 / 120.0);
    assert_eq!(layer_radii(&rt), vec![[60.0, 80.0, 6.0, 10.0]]);

    // ±INFINITY stays strictly finite even at 2x display scale.
    assert!(rt.state.hole.set([20.0, 30.0, f32::INFINITY, f32::INFINITY]));
    rt.frame(1.0 / 120.0);
    let inf_radii = layer_radii(&rt);
    assert_eq!(inf_radii.len(), 1);
    assert!(inf_radii[0].iter().all(|v| v.is_finite()), "expected finite radii, got {inf_radii:?}");
    assert!(inf_radii[0][3] > 1e6);

    assert!(rt.state.hole.set([20.0, 30.0, f32::NEG_INFINITY, f32::NEG_INFINITY]));
    rt.frame(1.0 / 120.0);
    assert!(layer_radii(&rt).is_empty());
    assert_eq!((rt.state.views.get(), rt.stats.commits), (views, commits));

    // Mixing static and live cutouts preserves slot order; updating live slot leaves static alone.
    rt.state.hole.set([25.0, 25.0, 8.0, 9.0]);
    rt.state.mode = 1;
    rt.invalidate();
    rt.frame(0.0);
    assert_eq!(
        layer_radii(&rt),
        vec![[30.0, 32.0, 4.0, 6.0], [70.0, 70.0, 16.0, 18.0], [160.0, 160.0, 8.0, 10.0]],
    );

    // Trailing cutout_circle replaces the live binding (and drops its track).
    rt.state.mode = 2;
    rt.invalidate();
    rt.frame(0.0);
    assert_eq!(layer_radii(&rt), vec![[100.0, 100.0, 12.0, 14.0]]);
    rt.state.hole.set([1.0, 1.0, 20.0, 22.0]);
    rt.frame(1.0 / 120.0);
    assert_eq!(layer_radii(&rt), vec![[100.0, 100.0, 12.0, 14.0]]);
}

#[test]
fn live_cutout_circle_supports_smooth_reduced_motion_and_tween() {
    struct State {
        smooth: Live<[f32; 4]>,
        tween: Tween<[f32; 4]>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .size(200.0, 200.0)
            .child(
                el().key("s")
                    .size(100.0, 100.0)
                    .fill(WHITE)
                    .live_cutout_circle(s.smooth.smooth(Spring::new(0.25, 0.0))),
            )
            .child(el().key("t").size(100.0, 100.0).fill(WHITE).live_cutout_circle(&s.tween))
    }

    let mut rt = Runtime::new(
        State {
            smooth: Live::new([50.0, 50.0, 0.0, 0.0]),
            tween: Tween::linear([20.0, 20.0, 0.0, 0.0], [20.0, 20.0, 10.0, 12.0], Duration::from_millis(200)),
        },
        view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.state.smooth.set([50.0, 50.0, 40.0, 44.0]);
    assert!(rt.frame(0.1), "smoothed cutout and tween should still be moving");
    let mid = layer_radii(&rt);
    assert_eq!(mid.len(), 2);
    // Centre stays pinned at (50, 50) while growing from radius 0.
    assert!((mid[0][0] - 50.0).abs() < 1e-3 && (mid[0][1] - 50.0).abs() < 1e-3, "mid={mid:?}");
    assert!(mid[0][3] > 0.0 && mid[0][3] < 44.0, "expected intermediate smooth radius, got {mid:?}");
    assert!(mid[1][3] > 0.0 && mid[1][3] < 12.0, "expected intermediate tween radius, got {mid:?}");

    for _ in 0..120 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    let done = layer_radii(&rt);
    assert!((done[0][2] - 40.0).abs() < 0.05 && (done[0][3] - 44.0).abs() < 0.05, "done={done:?}");
    assert!((done[1][2] - 10.0).abs() < 0.05 && (done[1][3] - 12.0).abs() < 0.05, "done={done:?}");

    // Reduced motion lands smoothed cutout immediately (PropClass::Shape).
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);
    rt.state.smooth.set([30.0, 30.0, 5.0, 6.0]);
    rt.frame(1.0 / 120.0);
    let reduced = layer_radii(&rt);
    assert_eq!(reduced[0], [30.0, 30.0, 5.0, 6.0]);
}

#[test]
fn live_cutout_circle_invalidates_damage_paint_keep_and_cache_layer() {
    use crate::runtime::paint::cache_layer::RasterPhase;

    struct State {
        hole: Live<[f32; 4]>,
        cached_hole: Live<[f32; 4]>,
        views: Cell<u32>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        el().size(400.0, 400.0)
            .fill(BACKDROP)
            .child(
                el().key("static-sibling")
                    .absolute(0.0, 0.0)
                    .size(40.0, 40.0)
                    .fill(WHITE),
            )
            .child(
                col()
                    .key("card")
                    .absolute(20.0, 60.0)
                    .size(80.0, 60.0)
                    .fill(WHITE)
                    .live_cutout_circle(&s.hole)
                    .child(el().size(80.0, 60.0).fill(RED)),
            )
            .child(
                col()
                    .key("cached")
                    .absolute(200.0, 60.0)
                    .size(80.0, 60.0)
                    .cache()
                    .child(el().key("inner").size(80.0, 60.0).fill(WHITE).live_cutout_circle(&s.cached_hole)),
            )
    }

    let size = (400u32, 400u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let mut rt = Runtime::new(
        State {
            hole: Live::new([40.0, 30.0, 0.0, 0.0]),
            cached_hole: Live::new([40.0, 30.0, 4.0, 6.0]),
            views: Cell::new(0),
        },
        view,
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    // Warm PaintKeep with one idle frame.
    rt.frame(1.0 / 120.0);
    let (views, commits) = (rt.state.views.get(), rt.stats.commits);

    let mut damage = Damage::default();
    let _ = damage.plan(None, &rt.instances, size, clear, 1, GlyphAtlas::of(&rt.text.atlas), rt.fade_stops(), true);
    let prev = rt.instances.clone();

    // Mutate `hole`: PaintKeep must not serve the stale zero-radius marker, and Damage must cover
    // the card's [20, 60, 80, 60] bounds.
    rt.state.hole.set([40.0, 30.0, 15.0, 18.0]);
    rt.frame(1.0 / 120.0);
    assert_eq!((rt.state.views.get(), rt.stats.commits), (views, commits));
    assert_eq!(layer_radii(&rt)[0], [60.0, 90.0, 15.0, 18.0]);

    let plan = damage.plan(Some(&prev), &rt.instances, size, clear, 1, GlyphAtlas::of(&rt.text.atlas), rt.fade_stops(), true);
    match plan {
        Plan::Part { draw, .. } => {
            let covers = draw.iter().any(|r| r[0] <= 20 && r[1] <= 60 && r[0] + r[2] >= 100 && r[1] + r[3] >= 120);
            assert!(covers, "partial damage {draw:?} must cover card [20, 60, 80, 60]");
        }
        Plan::All(_) => {}
        other => panic!("expected All or Part damage when live cutout grows, got {other:?}"),
    }

    // Mutate `cached_hole` while its raster is resident: `.cache()` signature and paint_hash must change.
    let cache_id = rt
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some("cached"))
        .expect("missing cached node")
        .id;
    let cache_state = |rt: &Runtime<State>| -> (u64, u64) {
        let entry = rt.paint.node_caches.or_init().get(&cache_id).expect("cached layer entry");
        let paint_hash = match entry.phase {
            RasterPhase::Raster { paint_hash } => paint_hash,
            RasterPhase::Live => panic!("expected RasterPhase::Raster, found Live"),
        };
        (entry.signature, paint_hash)
    };
    let (sig0, hash0) = cache_state(&rt);
    rt.text.atlas.resident_caches.insert(cache_id.0, sig0);
    rt.state.cached_hole.set([40.0, 30.0, 20.0, 22.0]);
    rt.frame(1.0 / 120.0);
    assert_eq!((rt.state.views.get(), rt.stats.commits), (views, commits));
    let (sig1, hash1) = cache_state(&rt);
    assert_ne!(sig1, sig0, ".cache() signature must change when live_cutout_circle updates");
    assert_ne!(hash1, hash0, ".cache() paint_hash must change when live_cutout_circle updates");
}

#[test]
fn live_cutout_circle_freezes_on_exit_and_clears_on_resurrection_without_binding() {
    struct State {
        hole: Live<[f32; 4]>,
        shown: bool,
        use_live: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = el().size(120.0, 120.0);
        if s.shown {
            let base = el()
                .key("dialog")
                .size(80.0, 80.0)
                .fill(WHITE)
                .transition(Transition::opacity())
                .motion(Spring::new(0.4, 0.0));
            let dialog = if s.use_live {
                base.live_cutout_circle(&s.hole)
            } else {
                base.cutout_circle([10.0, 10.0], 2.0, 3.0)
            };
            root = root.child(dialog);
        }
        root
    }

    let mut rt = Runtime::new(
        State { hole: Live::new([40.0, 40.0, 12.0, 14.0]), shown: true, use_live: true },
        view,
        (120.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(layer_radii(&rt), vec![[40.0, 40.0, 12.0, 14.0]]);

    // Start exit: the retiring node keeps its last presented cutout and ignores later Live::set.
    rt.state.shown = false;
    rt.invalidate();
    rt.frame(0.05);
    rt.state.hole.set([40.0, 40.0, 30.0, 32.0]);
    rt.frame(0.02);
    assert!(
        layer_radii(&rt).contains(&[40.0, 40.0, 12.0, 14.0]),
        "exiting dialog should keep its frozen cutout, got {:?}",
        layer_radii(&rt),
    );

    // Resurrect with a static cutout at slot 0: the stale live track must be dropped.
    rt.state.shown = true;
    rt.state.use_live = false;
    rt.invalidate();
    rt.frame(0.0);
    assert!(
        layer_radii(&rt).contains(&[10.0, 10.0, 2.0, 3.0]),
        "resurrected dialog must use static cutout, got {:?}",
        layer_radii(&rt),
    );
    assert!(!layer_radii(&rt).contains(&[40.0, 40.0, 12.0, 14.0]));
}
