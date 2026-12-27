use crate::runtime::paint::PaintSlotExt as _;
use std::cell::Cell;
use std::rc::Rc;

use crate::{Color, Cx, El, Env, Runtime, el};

fn chart(rev: &Rc<Cell<u64>>, _: &mut Cx<Rc<Cell<u64>>>) -> El {
    let phase = Rc::clone(rev);
    let leaf = el()
        .key("chart")
        .size(80.0, 20.0)
        .shape_with_rev(Rc::clone(rev), move |[_, h], _, shape| {
            shape.rect([0.0, 0.0, 8.0 + phase.get() as f32, h], Color::WHITE)
        });
    crate::col().key("root").child(leaf)
}

#[test]
fn ordinary_draw_without_pointer_motion_reuses_paint() {
    let mut rt = Runtime::new(
        Rc::new(Cell::new(0)),
        chart,
        (80.0, 20.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let paint = rt.core().paint_count();
    rt.frame(0.016);
    assert_eq!(rt.core().paint_count(), paint);
    assert_eq!(rt.core().paint.fast.or_init().idle_build_skips, 1);
}

#[test]
fn ordinary_draw_splices_a_passive_chart_revision() {
    let rev = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(Rc::clone(&rev), chart, (80.0, 20.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let build = rt.core().tree.build_gen;
    rev.set(12);
    rt.frame(0.016);
    assert_eq!(rt.core().tree.build_gen, build);
    assert!(!rt.core().has_dirty_versioned_shape());
    assert_eq!(rt.core().cache_counts().paint_misses, 1);
    let mut fresh = Runtime::new(rev, chart, (80.0, 20.0), Env::new(true, 1.0));
    fresh.frame(0.0);
    assert_eq!(
        bytemuck::cast_slice::<_, u8>(&rt.core().instances),
        bytemuck::cast_slice::<_, u8>(&fresh.core().instances)
    );
}

#[cfg(feature = "media")]
#[test]
fn push_driven_native_surface_unblocks_idle_skip_active_shape_loop_step_and_upload_prefix() {
    use crate::native_surface::{NativeSurface, SurfaceFit, synthetic};
    use crate::render::upload::{BLOCK, same};
    use crate::{Cycle, LiveShape, LiveText, Shape, TextStyle, canvas_live, col, row, text};

    const BG: Color = Color {
        r: 0.1,
        g: 0.12,
        b: 0.16,
        a: 1.0,
    };
    const BAR: Color = Color {
        r: 0.25,
        g: 0.7,
        b: 0.45,
        a: 1.0,
    };
    const SPINNER_STOPS: &[(f32, f32)] = &[(0.0, 0.3), (0.5, 1.0), (1.0, 0.3)];

    struct Scene {
        surface: NativeSurface,
        ls: LiveShape,
        tail: LiveText,
    }

    fn view(st: &Scene, _: &mut Cx<Scene>) -> El {
        let mut prefix = col().key("prefix").w_full().gap(1.0);
        for idx in 0..40usize {
            prefix = prefix.child(
                row()
                    .key(format!("r-{idx}"))
                    .w_full()
                    .h(4.0)
                    .gap(2.0)
                    .fill(BG)
                    .child(el().key(format!("a-{idx}")).size(6.0, 3.0).fill(BAR))
                    .child(
                        el().key(format!("b-{idx}"))
                            .size(8.0, 3.0)
                            .fill(Color::WHITE),
                    ),
            );
        }
        col()
            .key("root")
            .size(320.0, 360.0)
            .fill(Color::BLACK)
            .child(prefix)
            .child(
                el().key("browser")
                    .size(160.0, 80.0)
                    .native_surface(&st.surface, SurfaceFit::Fit),
            )
            .child(canvas_live(&st.ls).key("live-shape").size(80.0, 20.0))
            .child(
                text("seed")
                    .key("tail")
                    .size(200.0, 18.0)
                    .font(TextStyle::new(11.0, 400.0))
                    .color(Color::WHITE)
                    .live_text(&st.tail),
            )
    }

    let surf = NativeSurface::new();
    surf.push_bytes(synthetic(8, 8, 1), 1).unwrap();
    let ls = LiveShape::new(Shape::new().rect([0.0, 0.0, 12.0, 16.0], BAR));
    let tail = LiveText::new("v0");
    let mut rt = Runtime::new(
        Scene {
            surface: surf.clone(),
            ls: ls.clone(),
            tail: tail.clone(),
        },
        view,
        (320.0, 360.0),
        Env::new(true, 1.0),
    );
    rt.set_live_visible(true);
    rt.frame(0.0);
    assert_eq!(rt.surfaces.len(), 1);
    assert!(!rt.core().has_pull_video_surface());

    // 1. Quiet frame hits try_skip_idle_build without re-running RuntimeCore::build().
    let paints0 = rt.core().paint_count();
    let build0 = rt.core().tree.build_gen;
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().paint_count(), paints0);
    assert_eq!(rt.core().tree.build_gen, build0);
    assert_eq!(rt.core().paint.fast.or_init().idle_build_skips, 1);

    // 2. Active LiveShape bump hits try_splice_active_shapes without full build().
    assert!(ls.set(Shape::new().rect([0.0, 0.0, 24.0, 16.0], BAR)));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().tree.build_gen, build0);
    assert_eq!(rt.core().paint.fast.or_init().active_shape_splices, 1);

    // 3. Tail update runs full build() and emits a certified UploadPrefixProof covering the prefix.
    let prev = rt.instances.clone();
    tail.set("v1 updated tail text");
    rt.frame(1.0 / 60.0);
    let proof = rt
        .core()
        .upload_prefix_proof(false)
        .expect("push-driven NativeSurface must emit UploadPrefixProof");
    assert!(
        proof.prefix_len >= BLOCK,
        "expected prefix_len >= {BLOCK} with NativeSurface mounted, got {}",
        proof.prefix_len
    );
    assert!(same(
        &rt.instances[..proof.prefix_len],
        &prev[..proof.prefix_len]
    ));

    // 4. Sibling spinner alongside a push-driven NativeSurface runs on loop_step.
    fn spinner_view(s: &NativeSurface, _: &mut Cx<NativeSurface>) -> El {
        col()
            .key("root")
            .size(200.0, 100.0)
            .fill(Color::BLACK)
            .child(
                el().key("surf")
                    .size(80.0, 60.0)
                    .native_surface(s, SurfaceFit::Fit),
            )
            .child(
                el().key("dot")
                    .size(16.0, 16.0)
                    .fill(Color::WHITE)
                    .a11y_hidden()
                    .cycle(Cycle {
                        period: 1.0,
                        phase: 0.0,
                        stops: SPINNER_STOPS,
                        still: 0.5,
                        fps: Cycle::DISPLAY_RATE,
                    }),
            )
    }
    let mut spin_rt = Runtime::new(surf, spinner_view, (200.0, 100.0), Env::new(true, 1.0));
    spin_rt.set_live_visible(true);
    spin_rt.set_system_reduced_motion(false);
    spin_rt.core_mut().wall_start = Some(crate::time::now());
    spin_rt.frame(0.0);
    let spin_paints = spin_rt.core().paint_count();
    let patched = spin_rt
        .core_mut()
        .loop_step(1.0 / 60.0)
        .expect("push-driven NativeSurface must allow loop_step");
    assert!(!patched.is_empty());
    assert_eq!(spin_rt.core().paint_count(), spin_paints);
    assert_eq!(spin_rt.surfaces.len(), 1);
}

#[cfg(feature = "media")]
#[test]
fn pull_video_surface_stays_gated_for_idle_skip_and_loop_step() {
    use crate::{Cycle, Player, SurfaceFit, col};

    const SPINNER_STOPS: &[(f32, f32)] = &[(0.0, 0.3), (0.5, 1.0), (1.0, 0.3)];

    fn video_view(p: &Player, _: &mut Cx<Player>) -> El {
        col()
            .key("root")
            .size(200.0, 100.0)
            .fill(Color::BLACK)
            .child(el().key("clip").size(80.0, 60.0).video(p, SurfaceFit::Fit))
    }

    let mut rt = Runtime::new(
        Player::file("missing.mp4"),
        video_view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.set_live_visible(true);
    rt.frame(0.0);
    assert!(rt.core().has_pull_video_surface());
    let paints0 = rt.core().paint_count();
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.core().paint.fast.or_init().idle_build_skips,
        0,
        "pull-driven video surface must not skip idle build"
    );
    assert!(rt.core().paint_count() > paints0);

    fn video_spinner_view(p: &Player, _: &mut Cx<Player>) -> El {
        col()
            .key("root")
            .size(200.0, 100.0)
            .fill(Color::BLACK)
            .child(el().key("clip").size(80.0, 60.0).video(p, SurfaceFit::Fit))
            .child(
                el().key("dot")
                    .size(16.0, 16.0)
                    .fill(Color::WHITE)
                    .a11y_hidden()
                    .cycle(Cycle {
                        period: 1.0,
                        phase: 0.0,
                        stops: SPINNER_STOPS,
                        still: 0.5,
                        fps: Cycle::DISPLAY_RATE,
                    }),
            )
    }

    let mut spin_rt = Runtime::new(
        Player::file("missing.mp4"),
        video_spinner_view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    spin_rt.set_live_visible(true);
    spin_rt.set_system_reduced_motion(false);
    spin_rt.core_mut().wall_start = Some(crate::time::now());
    spin_rt.frame(0.0);
    if spin_rt.core().needs_commit() {
        spin_rt.frame(1.0 / 60.0);
    }
    assert!(spin_rt.core().has_pull_video_surface());
    let err = spin_rt
        .core_mut()
        .loop_step(1.0 / 60.0)
        .expect_err("pull-driven video surface must stay gated out of loop_step");
    assert!(
        matches!(err, "a native surface" | "a live value"),
        "unexpected pull-video loop_step error: {err}"
    );
}

fn assert_same_instances(
    a: &[crate::render::Instance],
    b: &[crate::render::Instance],
    label: &str,
) {
    assert_eq!(
        bytemuck::cast_slice::<_, u8>(a),
        bytemuck::cast_slice::<_, u8>(b),
        "{label}: instances diverged (len {} vs {})",
        a.len(),
        b.len()
    );
}

const fn rgba(r: f32, g: f32, b: f32, a: f32) -> Color {
    Color { r, g, b, a }
}

fn expected_draw_rect(inst: &crate::render::Instance, size: (u32, u32)) -> [u32; 4] {
    let (x0, y0, x1, y1) = inst.damage_quad_bounds().expect("non-empty quad bounds");
    let c = inst.clip;
    let rx0 = (x0.max(c[0]) - 1.0).floor().max(0.0) as u32;
    let ry0 = (y0.max(c[1]) - 1.0).floor().max(0.0) as u32;
    let rx1 = (x1.min(c[2]) + 1.0).ceil().min(size.0 as f32) as u32;
    let ry1 = (y1.min(c[3]) + 1.0).ceil().min(size.1 as f32) as u32;
    [rx0, ry0, rx1 - rx0, ry1 - ry0]
}

fn settle_frames<S: 'static>(rt: &mut Runtime<S>) {
    rt.set_live_visible(true);
    let mut more = rt.frame(0.0);
    for _ in 0..8 {
        if !more {
            break;
        }
        more = rt.frame(1.0 / 120.0);
    }
    assert!(!more, "runtime failed to settle");
}

#[derive(Clone, Copy)]
struct KeepSnap {
    build_gen: u64,
    frames_built: u64,
    keep_begins: u64,
    last_kept: usize,
    paint_count: u64,
    patches: u64,
}

fn snap_keep<S: 'static>(rt: &Runtime<S>) -> KeepSnap {
    let c = rt.core();
    let k = c.paint.keep.or_init();
    KeepSnap {
        build_gen: c.tree.build_gen,
        frames_built: k.stats.frames_built,
        keep_begins: k.keep_begin_count,
        last_kept: k.last_kept,
        paint_count: c.paint_count(),
        patches: k.direct_live_fill_patches,
    }
}

fn assert_patched<S: 'static>(
    rt: &Runtime<S>,
    before: KeepSnap,
    misses: u32,
    tag: &str,
) -> KeepSnap {
    let now = snap_keep(rt);
    assert_eq!(now.patches, before.patches + 1, "{tag}: fast path must run");
    assert_eq!(now.build_gen, before.build_gen, "{tag}: must skip build()");
    assert_eq!(
        rt.core().last_frame_paint_passes(),
        0,
        "{tag}: 0 paint passes"
    );
    assert_eq!(
        now.keep_begins, before.keep_begins,
        "{tag}: keep_begin must not run"
    );
    assert_eq!(
        now.frames_built, before.frames_built,
        "{tag}: frames_built unchanged"
    );
    assert_eq!(
        now.last_kept, before.last_kept,
        "{tag}: last_kept genuinely unchanged"
    );
    assert_eq!(
        now.paint_count,
        before.paint_count + 1,
        "{tag}: paint_count advances"
    );
    assert_eq!(
        rt.frame_cache_counts().paint_misses,
        misses,
        "{tag}: paint_misses"
    );
    now
}

fn assert_rebuilt<S: 'static>(rt: &Runtime<S>, before: KeepSnap, tag: &str) -> KeepSnap {
    let now = snap_keep(rt);
    assert!(now.build_gen > before.build_gen, "{tag}: must rebuild");
    assert!(
        now.keep_begins > before.keep_begins,
        "{tag}: keep_begin must run"
    );
    assert!(
        now.frames_built > before.frames_built,
        "{tag}: frames_built must grow"
    );
    assert!(
        rt.core().last_frame_paint_passes() >= 1,
        "{tag}: >= 1 paint pass"
    );
    assert_eq!(
        now.patches, before.patches,
        "{tag}: patch counter unchanged on rebuild"
    );
    now
}

struct DamagePair {
    size: (u32, u32),
    live: crate::window::damage::Damage,
    ref_d: crate::window::damage::Damage,
    prev_live: Vec<crate::render::Instance>,
    prev_ref: Vec<crate::render::Instance>,
}

impl DamagePair {
    fn new<S: 'static>(live_rt: &Runtime<S>, ref_rt: &Runtime<S>, size: (u32, u32)) -> Self {
        use crate::window::damage::{Damage, Plan};
        let mut pair = Self {
            size,
            live: Damage::default(),
            ref_d: Damage::default(),
            prev_live: Vec::new(),
            prev_ref: Vec::new(),
        };
        assert!(matches!(
            Self::plan_one(&mut pair.live, None, live_rt, size),
            Plan::All(_)
        ));
        assert!(matches!(
            Self::plan_one(&mut pair.ref_d, None, ref_rt, size),
            Plan::All(_)
        ));
        pair.prev_live = live_rt.instances().to_vec();
        pair.prev_ref = ref_rt.instances().to_vec();
        pair
    }

    fn plan_one<S: 'static>(
        dmg: &mut crate::window::damage::Damage,
        prev: Option<&[crate::render::Instance]>,
        rt: &Runtime<S>,
        size: (u32, u32),
    ) -> crate::window::damage::Plan {
        dmg.plan(
            prev,
            rt.instances(),
            size,
            rt.clear_color(),
            1,
            crate::window::damage::GlyphAtlas::of(&rt.text.atlas),
            rt.fade_stops(),
            true,
        )
    }

    fn step_part<S: 'static>(
        &mut self,
        live_rt: &Runtime<S>,
        ref_rt: &Runtime<S>,
        tag: &str,
    ) -> Vec<[u32; 4]> {
        let lp = Self::plan_one(&mut self.live, Some(&self.prev_live), live_rt, self.size);
        let rp = Self::plan_one(&mut self.ref_d, Some(&self.prev_ref), ref_rt, self.size);
        assert_eq!(lp, rp, "{tag}: damage plan mismatch");
        self.prev_live = live_rt.instances().to_vec();
        self.prev_ref = ref_rt.instances().to_vec();
        match lp {
            crate::window::damage::Plan::Part { draw, .. } => draw,
            other => panic!("{tag}: expected partial damage plan, got {other:?}"),
        }
    }
}

#[test]
fn direct_live_fill_patches_in_place_without_scanning_unchanged_siblings() {
    use crate::{Live, RetainedRegion};

    struct State {
        count: usize,
        last_mode: bool,
        handle: RetainedRegion,
        live: Option<Live<Color>>,
        color: Color,
        sibling_tick: u32,
        live_other: Live<f32>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let lamp = s
            .handle
            .view("host", |s: &State, _| {
                let sq = el().size(32.0, 32.0).key("lamp");
                match &s.live {
                    Some(c) => sq.live_fill(c),
                    None => sq.fill(s.color),
                }
            })
            .size(32.0, 32.0);
        let others = (0..s.count).map(|i| {
            let b = el().size(1.0, 1.0).key(format!("box-{i}"));
            if s.last_mode {
                b.absolute(48.0, 48.0)
            } else {
                b
            }
        });
        let badge_fill = if s.sibling_tick % 2 == 0 {
            Color::BLACK
        } else {
            Color::WHITE
        };
        let badge = el()
            .key("badge")
            .absolute(100.0, 0.0)
            .size(10.0, 10.0)
            .fill(badge_fill)
            .live_opacity(&s.live_other);
        let root = crate::col().key("root").w_full().h_full();
        let root = if s.last_mode {
            root.children(others).child(lamp)
        } else {
            root.child(lamp).children(others)
        };
        root.child(badge)
    }

    let make = |count: usize, last_mode: bool, use_live: bool, initial: Color| {
        let mut rt = Runtime::new(
            State {
                count,
                last_mode,
                handle: RetainedRegion::new(),
                live: use_live.then(|| Live::new(initial)),
                color: initial,
                sibling_tick: 0,
                live_other: Live::new(1.0),
            },
            view,
            (600.0, 500.0),
            Env::new(true, 1.25),
        );
        settle_frames(&mut rt);
        rt
    };
    let set_both = |lrt: &mut Runtime<State>, rrt: &mut Runtime<State>, c: Color| {
        lrt.state.live.as_ref().unwrap().set(c);
        assert!(!lrt.frame(1.0 / 120.0));
        rrt.update(|s, tx| {
            s.color = c;
            let _ = s.handle.invalidate();
            tx.instant();
        });
        assert!(!rrt.frame(1.0 / 120.0));
    };
    let bump_sibling = |lrt: &mut Runtime<State>, rrt: &mut Runtime<State>| {
        for rt in [lrt, rrt] {
            rt.update(|s, tx| {
                s.sibling_tick += 1;
                tx.instant();
            });
            assert!(!rt.frame(1.0 / 120.0));
        }
    };

    let size = (750u32, 625u32);
    let accent = rgba(0.2, 0.6, 0.9, 1.0);
    let semi_a = rgba(0.2, 0.6, 0.9, 0.5);
    let semi_b = rgba(0.9, 0.3, 0.1, 0.7);

    for last_mode in [false, true] {
        for count in [32usize, 1_000usize] {
            let mut lrt = make(count, last_mode, true, Color::BLACK);
            let mut rrt = make(count, last_mode, false, Color::BLACK);
            assert_same_instances(lrt.instances(), rrt.instances(), "initial");

            // Warm one ordinary sibling commit so `last_kept` starts genuinely nonzero.
            bump_sibling(&mut lrt, &mut rrt);
            assert_same_instances(lrt.instances(), rrt.instances(), "warmed");
            let min_kept = count.min(200);
            assert!(
                snap_keep(&lrt).last_kept >= min_kept,
                "expected nonzero last_kept"
            );
            let lamp_inst = lrt
                .instances()
                .iter()
                .find(|q| q.rect == [0.0, 0.0, 40.0, 40.0])
                .copied()
                .expect("32x32 lamp at 1.25x scale");
            let expected_lamp = expected_draw_rect(&lamp_inst, size);
            let mut dmg = DamagePair::new(&lrt, &rrt, size);

            // Ensure steady idle baseline before measuring direct live_fill updates.
            assert!(!lrt.frame(1.0 / 120.0));
            let mut snap = snap_keep(&lrt);
            assert_eq!(snap.patches, 0);

            for (step, color) in [Color::WHITE, accent, Color::BLACK, Color::WHITE]
                .into_iter()
                .enumerate()
            {
                let tag = format!("direct last={last_mode} n={count} step={step}");
                set_both(&mut lrt, &mut rrt, color);
                assert_same_instances(lrt.instances(), rrt.instances(), &tag);
                snap = assert_patched(&lrt, snap, 1, &tag);
                if step == 0 {
                    assert_eq!(snap.patches, 1);
                }
                let draw = dmg.step_part(&lrt, &rrt, &tag);
                assert!(
                    !draw.is_empty() && draw == vec![expected_lamp],
                    "{tag}: {draw:?}"
                );
            }

            // Same-color direct set stays on the skip path with zero misses and no patch.
            lrt.state.live.as_ref().unwrap().set(Color::WHITE);
            assert!(!lrt.frame(1.0 / 120.0));
            let now = snap_keep(&lrt);
            assert_eq!(
                (
                    now.build_gen,
                    now.paint_count,
                    now.patches,
                    now.keep_begins,
                    now.last_kept
                ),
                (
                    snap.build_gen,
                    snap.paint_count,
                    snap.patches,
                    snap.keep_begins,
                    snap.last_kept
                )
            );
            assert_eq!(lrt.core().last_frame_paint_passes(), 0);
            assert_eq!(lrt.frame_cache_counts().paint_misses, 0);
            assert_same_instances(lrt.instances(), rrt.instances(), "same-color noop");
            assert_eq!(dmg.step_part(&lrt, &rrt, "noop"), vec![[0, 0, 1, 1]]);

            // Opaque <-> translucent <-> transparent transitions:
            // opacity-class and cull crossings fail closed; translucent <-> translucent patches.
            let transitions = [
                ("opaque->translucent", semi_a, false),
                ("translucent->translucent", semi_b, true),
                ("translucent->transparent", Color::TRANSPARENT, false),
                ("transparent->translucent", semi_a, false),
                ("translucent->opaque", Color::WHITE, false),
                ("opaque->transparent", Color::TRANSPARENT, false),
                ("transparent->opaque", Color::WHITE, false),
                ("opaque->opaque-resume", accent, true),
            ];
            for (kind, color, expect_fast) in transitions {
                let tag = format!("{kind} last={last_mode} n={count}");
                set_both(&mut lrt, &mut rrt, color);
                assert_same_instances(lrt.instances(), rrt.instances(), &tag);
                snap = if expect_fast {
                    assert_patched(&lrt, snap, 1, &tag)
                } else {
                    assert_rebuilt(&lrt, snap, &tag)
                };
                assert_eq!(
                    dmg.step_part(&lrt, &rrt, &tag),
                    vec![expected_lamp],
                    "{tag}"
                );
            }

            // Following sibling commit triggers a real rebuild with zero PaintKeep mismatches.
            bump_sibling(&mut lrt, &mut rrt);
            snap = assert_rebuilt(&lrt, snap, "after sibling commit");
            assert_same_instances(lrt.instances(), rrt.instances(), "after sibling commit");
            #[cfg(debug_assertions)]
            assert_eq!(lrt.core().paint.keep.or_init().check_mismatches, 0);
            assert!(!dmg.step_part(&lrt, &rrt, "after sibling commit").is_empty());

            // Forced whole redraw (`off_once`) after a sibling change stays exact and resumes
            // the fast path on the next direct `live_fill` update.
            lrt.core_mut().paint.keep.or_insert().off_once = true;
            bump_sibling(&mut lrt, &mut rrt);
            snap = assert_rebuilt(&lrt, snap, "after whole redraw");
            assert_eq!(snap.last_kept, 0);
            assert_same_instances(lrt.instances(), rrt.instances(), "after whole redraw");
            assert!(!dmg.step_part(&lrt, &rrt, "after whole redraw").is_empty());

            set_both(&mut lrt, &mut rrt, Color::WHITE);
            assert_same_instances(lrt.instances(), rrt.instances(), "resume after whole");
            snap = assert_patched(&lrt, snap, 1, "resume after whole");
            assert_eq!(
                dmg.step_part(&lrt, &rrt, "resume after whole"),
                vec![expected_lamp]
            );

            // Coalesced non-fill live change must fall back to ordinary build().
            lrt.state.live.as_ref().unwrap().set(Color::BLACK);
            lrt.state.live_other.set(0.5);
            assert!(!lrt.frame(1.0 / 120.0));
            let _ = assert_rebuilt(&lrt, snap, "coalesced non-fill");
            rrt.update(|s, tx| {
                s.color = Color::BLACK;
                let _ = s.handle.invalidate();
                tx.instant();
            });
            rrt.state.live_other.set(0.5);
            assert!(!rrt.frame(1.0 / 120.0));
            assert_same_instances(lrt.instances(), rrt.instances(), "coalesced non-fill");
        }
    }
}

#[test]
fn direct_live_fill_multi_clip_occlusion_and_custom_layer_bailout() {
    use crate::{BackdropBlur, ElementShader, Live, ShaderSpec};

    const PASS_WGSL: &str = "@fragment fn fs(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> { return textureSample(u_src, u_sampler, uv); }";
    const BG: Color = rgba(0.05, 0.05, 0.05, 1.0);
    const SIB: Color = rgba(0.1, 0.1, 0.1, 1.0);
    const OCC: Color = rgba(0.15, 0.15, 0.15, 1.0);
    const RED: Color = rgba(0.9, 0.2, 0.2, 1.0);
    const GREEN: Color = rgba(0.2, 0.85, 0.3, 1.0);
    const BLUE: Color = rgba(0.2, 0.4, 0.95, 1.0);
    const SEMI: Color = rgba(0.9, 0.8, 0.2, 0.5);

    #[derive(Clone, Copy)]
    enum CustomLayer {
        None,
        StaticShader,
        Backdrop,
    }

    struct State {
        use_live: bool,
        custom: CustomLayer,
        lamps: [(Live<Color>, Color); 6],
    }

    fn lamp(key: &str, x: f32, y: f32, use_live: bool, pair: &(Live<Color>, Color)) -> El {
        let sq = el().key(key).absolute(x, y).size(32.0, 32.0);
        if use_live {
            sq.live_fill(&pair.0)
        } else {
            sq.fill(pair.1)
        }
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = el()
            .key("root")
            .size(500.0, 300.0)
            .fill(BG)
            .child(lamp("a", 10.0, 10.0, s.use_live, &s.lamps[0]))
            .child(lamp("b", 200.0, 10.0, s.use_live, &s.lamps[1]))
            .child(lamp("c", 390.0, 10.0, s.use_live, &s.lamps[2]))
            .child(
                el().key("clip-wrap")
                    .absolute(10.0, 80.0)
                    .size(16.0, 32.0)
                    .clip_x()
                    .child(lamp("clipped", 0.0, 0.0, s.use_live, &s.lamps[3])),
            )
            .child(lamp("occ-full-lamp", 100.0, 100.0, s.use_live, &s.lamps[4]))
            // 72x72 occluders exceed `MIN_OCCLUDER_AREA` (4096 px² after 1 px AA margin).
            .child(
                el().key("occ-full")
                    .absolute(80.0, 80.0)
                    .size(72.0, 72.0)
                    .fill(OCC),
            )
            .child(lamp("occ-part-lamp", 220.0, 100.0, s.use_live, &s.lamps[5]))
            .child(
                el().key("occ-part")
                    .absolute(236.0, 80.0)
                    .size(72.0, 72.0)
                    .fill(OCC),
            )
            // 80 filled siblings exceed `MIN_UPLOAD_PREFIX_INSTANCES` (64).
            .children((0..80).map(|i| {
                el().key(format!("sib-{i}"))
                    .absolute(i as f32 * 2.0, 280.0)
                    .size(1.0, 1.0)
                    .fill(SIB)
            }));
        match s.custom {
            CustomLayer::None => {}
            CustomLayer::StaticShader => {
                root = root.child(
                    el().key("shader-sib")
                        .absolute(340.0, 200.0)
                        .size(24.0, 24.0)
                        .fill(Color::WHITE)
                        .shader(ElementShader::new(ShaderSpec::new(PASS_WGSL))),
                );
            }
            CustomLayer::Backdrop => {
                root = root.child(
                    el().key("glass-sib")
                        .absolute(340.0, 200.0)
                        .size(24.0, 24.0)
                        .fill(Color::WHITE.alpha(0.2))
                        .backdrop_blur(BackdropBlur::new(8.0).saturate(1.5)),
                );
            }
        }
        root
    }

    let make = |use_live: bool, custom: CustomLayer| {
        let lamps = std::array::from_fn(|_| (Live::new(Color::BLACK), Color::BLACK));
        let mut rt = Runtime::new(
            State {
                use_live,
                custom,
                lamps,
            },
            view,
            (500.0, 300.0),
            Env::new(true, 1.0),
        );
        settle_frames(&mut rt);
        rt
    };
    let set_many =
        |lrt: &mut Runtime<State>, rrt: &mut Runtime<State>, pairs: &[(usize, Color)]| {
            for &(i, c) in pairs {
                lrt.state.lamps[i].0.set(c);
            }
            assert!(!lrt.frame(1.0 / 120.0));
            rrt.update(|s, tx| {
                for &(i, c) in pairs {
                    s.lamps[i].1 = c;
                }
                tx.instant();
            });
            assert!(!rrt.frame(1.0 / 120.0));
        };

    let size = (500u32, 300u32);
    let mut lrt = make(true, CustomLayer::None);
    let mut rrt = make(false, CustomLayer::None);
    assert!(!lrt.core().paint.has_custom_layer_draws());
    assert!(
        lrt.instances().len()
            >= crate::runtime::paint::keep::scan::upload_prefix::MIN_UPLOAD_PREFIX_INSTANCES
    );
    assert_same_instances(lrt.instances(), rrt.instances(), "multi init");

    let rect_of = |r: [f32; 4]| {
        lrt.instances()
            .iter()
            .find(|q| q.rect == r)
            .copied()
            .expect("lamp instance")
    };
    let exp_a = expected_draw_rect(&rect_of([10.0, 10.0, 32.0, 32.0]), size);
    let exp_b = expected_draw_rect(&rect_of([200.0, 10.0, 32.0, 32.0]), size);
    let exp_c = expected_draw_rect(&rect_of([390.0, 10.0, 32.0, 32.0]), size);
    let inst_clip = rect_of([10.0, 80.0, 32.0, 32.0]);
    assert_eq!((inst_clip.clip[0], inst_clip.clip[2]), (10.0, 26.0));
    let exp_clip = expected_draw_rect(&inst_clip, size);

    let mut dmg = DamagePair::new(&lrt, &rrt, size);
    let mut snap = snap_keep(&lrt);

    // 1. Multiple simultaneous `live_fill` updates in one frame patch in place together.
    set_many(&mut lrt, &mut rrt, &[(0, RED), (1, GREEN), (2, BLUE)]);
    assert_same_instances(lrt.instances(), rrt.instances(), "multi 3");
    snap = assert_patched(&lrt, snap, 3, "multi 3");
    let mut draw = dmg.step_part(&lrt, &rrt, "multi 3");
    let mut expected = vec![exp_a, exp_b, exp_c];
    draw.sort_unstable();
    expected.sort_unstable();
    assert_eq!(draw, expected);

    // 2. Clipped `live_fill` stays on the fast path with clipped damage width (< 32).
    set_many(&mut lrt, &mut rrt, &[(3, RED)]);
    assert_same_instances(lrt.instances(), rrt.instances(), "clipped");
    snap = assert_patched(&lrt, snap, 1, "clipped");
    let draw = dmg.step_part(&lrt, &rrt, "clipped");
    assert_eq!(draw, vec![exp_clip]);
    assert!(
        draw[0][2] < 32,
        "clipped width must be < 32, got {}",
        draw[0][2]
    );

    // 3. Fully occluded `live_fill` collapses damage to the 1x1 unchanged present rect.
    set_many(&mut lrt, &mut rrt, &[(4, GREEN)]);
    assert_same_instances(lrt.instances(), rrt.instances(), "occ-full");
    snap = assert_patched(&lrt, snap, 1, "occ-full");
    assert_eq!(dmg.step_part(&lrt, &rrt, "occ-full"), vec![[0, 0, 1, 1]]);

    // 4. Partially occluded `live_fill` narrows damage to the exposed left strip (x1 <= 238).
    set_many(&mut lrt, &mut rrt, &[(5, BLUE)]);
    assert_same_instances(lrt.instances(), rrt.instances(), "occ-part");
    snap = assert_patched(&lrt, snap, 1, "occ-part");
    let draw = dmg.step_part(&lrt, &rrt, "occ-part");
    assert!(
        !draw.is_empty() && draw.iter().all(|r| r[0] + r[2] <= 238),
        "{draw:?}"
    );

    // 5. Mixed batch (opaque->opaque + opaque->translucent) fails closed atomically.
    set_many(&mut lrt, &mut rrt, &[(0, Color::WHITE), (1, SEMI)]);
    assert_same_instances(lrt.instances(), rrt.instances(), "mixed batch");
    let _ = assert_rebuilt(&lrt, snap, "mixed batch");

    // 6. Static shader and backdrop-blur siblings bail out of the direct-fill fast path.
    for custom in [CustomLayer::StaticShader, CustomLayer::Backdrop] {
        let mut lrt = make(true, custom);
        let mut rrt = make(false, custom);
        assert!(lrt.core().paint.has_custom_layer_draws());
        let s0 = snap_keep(&lrt);
        set_many(&mut lrt, &mut rrt, &[(0, RED)]);
        let _ = assert_rebuilt(&lrt, s0, "custom layer bailout");
        assert_same_instances(lrt.instances(), rrt.instances(), "custom layer bailout");
    }
}

#[test]
fn direct_live_color_patches_theme_batch_fill_border_and_text_in_place() {
    use crate::{FontSmoothing, Live, text};

    const ROWS: usize = 48; // Exceeds the old 32-node cap (48 containers + 48 text leaves = 96).
    struct State {
        use_live: bool,
        fill: (Live<Color>, Color),
        border: (Live<Color>, Color),
        ink: (Live<Color>, Color),
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        crate::col().key("root").size(300.0, 1200.0).children((0..ROWS).map(|i| {
            let label = text("Row").key(format!("t-{i}"));
            let label = if s.use_live { label.live_text_color(&s.ink.0) } else { label.color(s.ink.1) };
            let row = el().key(format!("r-{i}")).size(200.0, 20.0).border(1.0, s.border.1);
            let row = if s.use_live {
                row.live_fill(&s.fill.0).live_border(&s.border.0)
            } else {
                row.fill(s.fill.1)
            };
            row.child(label)
        }))
    }
    let (d_bg, d_bd, d_fg) = (rgba(0.1, 0.1, 0.12, 1.0), rgba(0.25, 0.25, 0.3, 1.0), rgba(0.9, 0.9, 0.92, 1.0));
    let (l_bg, l_bd, l_fg) = (rgba(0.96, 0.96, 0.98, 1.0), rgba(0.75, 0.76, 0.8, 1.0), rgba(0.12, 0.13, 0.16, 1.0));
    let make = |use_live: bool| {
        let mut rt = Runtime::new(
            State {
                use_live,
                fill: (Live::new(d_bg), d_bg),
                border: (Live::new(d_bd), d_bd),
                ink: (Live::new(d_fg), d_fg),
            },
            view,
            (300.0, 1200.0),
            Env::new(true, 1.0),
        );
        rt.set_font_smoothing(FontSmoothing::Off);
        settle_frames(&mut rt);
        rt
    };
    let mut lrt = make(true);
    let mut rrt = make(false);
    assert_same_instances(lrt.instances(), rrt.instances(), "theme init");
    let snap = snap_keep(&lrt);

    lrt.state.fill.0.set(l_bg);
    lrt.state.border.0.set(l_bd);
    lrt.state.ink.0.set(l_fg);
    assert!(!lrt.frame(1.0 / 120.0));
    rrt.update(|s, tx| {
        s.fill.1 = l_bg;
        s.border.1 = l_bd;
        s.ink.1 = l_fg;
        tx.instant();
    });
    assert!(!rrt.frame(1.0 / 120.0));
    assert_same_instances(lrt.instances(), rrt.instances(), "theme swap");
    let _ = assert_patched(&lrt, snap, (ROWS * 2) as u32, "theme swap 96 nodes");
}
