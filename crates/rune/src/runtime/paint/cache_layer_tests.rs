#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::*;

#[derive(Clone, Copy, Debug)]
enum Event { Paint, Zoom, CommitZoom, Wait, LoseRaster, Settle, Overflow, Nan }

#[derive(Clone, Copy)]
struct OldEntry {
    raster_scale: f32, seen_scale: f32, scale_changed_at: f64, env_scale: f32,
    was_live: bool, glyphs: usize, commit_gen: u64, paint_state_hash: u64,
}

#[derive(Clone, Copy, Default)]
struct Old { entry: Option<OldEntry>, static_scale: Option<(f32, f64)> }

// One cached solid rect: no live bindings, animated ancestors or checked descendants.
// The paint hash is constant. The renderer reports residency separately for each paint.
impl Old {
    fn paint(&mut self, eff_scale: f32, now: f64, commit_gen: u64, settled: bool, is_resident: bool) -> bool {
        let mut static_scale_settling = false;
        let moving = if eff_scale != 1.0 || self.static_scale.is_some() {
            let seen = self.static_scale.get_or_insert((eff_scale, f64::NEG_INFINITY));
            if settled {
                *seen = (eff_scale, f64::NEG_INFINITY);
            } else if (seen.0 - eff_scale).abs() > 1e-5 {
                *seen = (eff_scale, now);
            }
            let moving = now - seen.1 < 0.1;
            static_scale_settling |= moving;
            moving
        } else { false };
        let mut committed_scale_moving = false;
        if let Some(entry) = &mut self.entry && entry.commit_gen != commit_gen && (eff_scale - entry.raster_scale).abs() > 1e-4 {
            if (eff_scale - entry.seen_scale).abs() > 1e-4 {
                entry.seen_scale = eff_scale;
                entry.scale_changed_at = now;
            }
            committed_scale_moving = now - entry.scale_changed_at < 0.1;
            if committed_scale_moving {
                entry.was_live = true;
                static_scale_settling = true;
            }
        }
        // Dev only opens a cache whose estimated bounds fit in 4096 px; this 32 px box
        // estimates at `32 * scale`, so an infinite, NaN or enormous scale opens none, and
        // the entry stays as it was.
        if !committed_scale_moving && (32.0 * eff_scale).ceil() <= 4096.0 {
            let (raster_scale, seen_scale, scale_changed_at, elided, _) = if let Some(entry) = self.entry {
                let env_same = (1.0 - entry.env_scale).abs() <= 1e-4 && !settled;
                let (seen_scale, scale_changed_at) = if !env_same {
                    (eff_scale, f64::NEG_INFINITY)
                } else if (eff_scale - entry.seen_scale).abs() > 1e-4 {
                    (eff_scale, now)
                } else { (entry.seen_scale, entry.scale_changed_at) };
                let scale_diff = (eff_scale - entry.raster_scale).abs() > 1e-4;
                let same_commit = commit_gen == entry.commit_gen;
                let scale_settling = same_commit && scale_diff && env_same && is_resident && !entry.was_live
                    && (now - scale_changed_at < 0.1 || moving);
                static_scale_settling |= scale_settling;
                let content_same = same_commit && (!scale_diff || scale_settling);
                let can_elide = is_resident && !entry.was_live && content_same && 0 == entry.paint_state_hash;
                let raster_scale = if can_elide && scale_settling { entry.raster_scale } else { eff_scale };
                (raster_scale, seen_scale, scale_changed_at, can_elide, entry.glyphs)
            } else { (eff_scale, eff_scale, f64::NEG_INFINITY, false, 0) };
            if elided {
                let entry = self.entry.as_mut().unwrap();
                entry.seen_scale = seen_scale;
                entry.scale_changed_at = scale_changed_at;
            } else {
                self.entry = Some(OldEntry { raster_scale, seen_scale, scale_changed_at, env_scale: 1.0,
                    was_live: false, glyphs: 0, commit_gen, paint_state_hash: 0 });
            }
        }
        static_scale_settling
    }
}

fn fields(scale: ScaleSettle) -> (f32, f64) {
    match scale {
        ScaleSettle::Still(s) => (s, f64::NEG_INFINITY),
        ScaleSettle::Settling { scale, since } => (scale, since),
    }
}

/// Bit patterns, so an infinite or NaN observation compares equal to itself.
fn bits((scale, since): (f32, f64)) -> (u32, u64) {
    (scale.to_bits(), since.to_bits())
}

#[test]
fn every_paint_cache_walk_matches_dev() {
    let mut rt = Runtime::new((), |_, _| crate::el().key("cache").size(32.0, 32.0).cache().fill(Color::WHITE),
        (64.0, 64.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let i = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("cache")).unwrap();
    let id = rt.tree.nodes[i].id;
    rt.paint.node_caches.or_insert().clear();
    rt.paint.static_scales.or_insert().clear();
    #[allow(clippy::too_many_arguments)]
    fn walk(rt: &mut Runtime<()>, i: usize, id: NodeId, old: Old, scale: f32, now: f64, generation: u64, depth: u32) {
        if depth == 5 { return; }
        let saved = rt.paint.node_caches.or_init().clone();
        let tracked = rt.paint.static_scales.or_init().clone();
        for event in [Event::Paint, Event::Zoom, Event::CommitZoom, Event::Wait, Event::LoseRaster, Event::Settle, Event::Overflow, Event::Nan] {
            rt.paint.node_caches.or_insert().clone_from(&saved);
            rt.paint.static_scales.or_insert().clone_from(&tracked);
            let mut old = old;
            // An overflowing commit reaches the cache at an infinite scale; the paints after
            // it return to a size the raster path can open at, so the reference's always-opens
            // model stays the one dev had.
            let commit = matches!(event, Event::CommitZoom | Event::Overflow | Event::Nan);
            let finite = if (-4.0..=4.0).contains(&scale) { scale } else { 1.5 };
            let scale = match event {
                Event::Zoom => 3.0 - finite,
                Event::CommitZoom => 3.0 - finite,
                Event::Overflow => f32::MAX,
                Event::Nan => f32::NAN,
                _ => finite,
            };
            let now = now + if matches!(event, Event::Wait) { 0.1 } else { 0.03125 };
            let generation = generation + commit as u64;
            let settled = matches!(event, Event::Settle);
            let resident = !matches!(event, Event::LoseRaster);
            // A nonzero cached glyph count makes reuse distinguishable from repainting this rect.
            rt.text.atlas.resident_caches.clear();
            if let Some(entry) = rt.paint.node_caches.or_insert().get_mut(&id) {
                entry.glyphs = 17;
                if resident { rt.text.atlas.resident_caches.insert(id.0, entry.signature); }
            }
            if let Some(entry) = &mut old.entry { entry.glyphs = 17; }
            rt.tree.nodes[i].cold_mut().static_scale = scale;
            rt.t = now;
            rt.settled = settled;
            rt.commit.set_commit_gen(generation);
            rt.build();
            let expected_frame = old.paint(scale, now, generation, settled, resident);
            assert_eq!(rt.paint.scale_frame.is_some(), expected_frame, "{event:?} at {now}");
            assert_eq!(rt.paint.static_scales.or_init().get(&id).copied().map(fields).map(bits), old.static_scale.map(bits));
            match (old.entry, rt.paint.node_caches.or_init().get(&id)) {
                (Some(e), Some(a)) => assert_eq!(
                    (a.raster_scale.to_bits(), bits(fields(a.scale)), a.env_scale.to_bits(), matches!(a.phase, RasterPhase::Live), a.glyphs, a.commit_gen),
                    (e.raster_scale.to_bits(), bits((e.seen_scale, e.scale_changed_at)), e.env_scale.to_bits(), e.was_live, e.glyphs, e.commit_gen),
                    "{event:?} at {now}"),
                (None, None) => {},
                (e, a) => panic!("{event:?} at {now}: a cache entry survived on one side only: {} / {}", e.is_some(), a.is_some()),
            }
            walk(rt, i, id, old, scale, now, generation, depth + 1);
        }
    }
    walk(&mut rt, i, id, Old::default(), 1.0, 0.0, 1, 0);
}

#[test]
fn a_scale_that_overflows_at_two_x_stops_asking_for_frames() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        crate::el().key("cache").size(32.0, 32.0).cache().fill(Color::WHITE)
    }
    // Committing `f32::MAX` on a 2× display overflows the scale the cache sees to infinity,
    // so an unchanged paint compares `∞ - ∞`, which is NaN.
    let mut rt = Runtime::new((), view, (64.0, 64.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let i = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("cache")).unwrap();
    let id = rt.tree.nodes[i].id;
    assert!(rt.paint.node_caches.or_init().contains_key(&id), "a cached raster to reuse");
    rt.tree.nodes[i].cold_mut().static_scale = f32::MAX;
    let (mut now, mut generation, mut frames) = (1.0, rt.commit.commit_gen(), 0);
    // A drag commits every frame.
    while now < 1.5 {
        now += 1.0 / 60.0;
        generation += 1;
        rt.t = now;
        rt.commit.set_commit_gen(generation);
        rt.build();
        if rt.paint.scale_frame.is_none() { break; }
        frames += 1;
    }
    assert!(frames < 12, "frames stop after the settle window, not every frame: {frames}");
    for _ in 0..5 {
        now += 1.0 / 60.0;
        generation += 1;
        rt.t = now;
        rt.commit.set_commit_gen(generation);
        rt.build();
        assert!(rt.paint.scale_frame.is_none(), "and stay stopped");
    }
}

#[test]
fn an_el_scale_animation_stops_asking_for_frames_when_it_lands() {
    fn view(k: &f32, _: &mut Cx<f32>) -> El {
        crate::col().size(64.0, 64.0).child(
            crate::el().key("box").size(32.0, 32.0).scale(*k).fill(Color::WHITE),
        )
    }
    let mut rt = Runtime::new(0.9f32, view, (64.0, 64.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("box")).unwrap().id;

    // Spring from 0.9 to 1.0: stops asking for frames on the frame P_SCALE lands.
    rt.update(|k, _| *k = 1.0);
    let mut animating_frames = 0usize;
    let mut landed_animating = None;
    for _ in 0..240 {
        let wants = rt.frame(1.0 / 60.0);
        if rt.scene.store().is_animating(id, P_SCALE) {
            animating_frames += 1;
        } else {
            landed_animating = Some(wants);
            break;
        }
    }
    assert!(animating_frames > 0, "P_SCALE spring animated before landing");
    assert_eq!(rt.scene.get(id, P_SCALE), Some(1.0));
    let mut tail_frames = usize::from(landed_animating.expect("P_SCALE landed"));
    while tail_frames < 30 && rt.frame(1.0 / 60.0) {
        tail_frames += 1;
    }
    assert_eq!(tail_frames, 0, "no trailing scale_settle frames after El::scale lands at 1.0");
    assert!(rt.paint.scale_frame.is_none());

    // Spring from 1.0 to 0.5 (whole-pixel scaled box): also lands with zero trailing frames.
    rt.update(|k, _| *k = 0.5);
    let mut animating_frames = 0usize;
    let mut landed_animating = None;
    for _ in 0..240 {
        let wants = rt.frame(1.0 / 60.0);
        if rt.scene.store().is_animating(id, P_SCALE) {
            animating_frames += 1;
        } else {
            landed_animating = Some(wants);
            break;
        }
    }
    assert!(animating_frames > 0, "P_SCALE spring animated toward 0.5");
    assert_eq!(rt.scene.get(id, P_SCALE), Some(0.5));
    let mut tail_frames = usize::from(landed_animating.expect("P_SCALE landed at 0.5"));
    while tail_frames < 30 && rt.frame(1.0 / 60.0) {
        tail_frames += 1;
    }
    assert_eq!(tail_frames, 0, "no trailing scale_settle frames after El::scale lands at 0.5");

    // A spring that finishes in a single large frame step also leaves no settle tail.
    rt.update(|k, _| *k = 1.0);
    assert!(!rt.frame(10.0), "single-step completion requests no follow-up frame");
    assert!(rt.paint.scale_frame.is_none());
}

#[test]
fn a_cached_el_scale_animation_stops_asking_for_frames_when_it_lands() {
    fn self_cached(k: &f32, _: &mut Cx<f32>) -> El {
        crate::col().size(64.0, 64.0).child(
            crate::el().key("scaled").size(32.0, 32.0).scale(*k).cache().fill(Color::WHITE),
        )
    }
    fn child_cached(k: &f32, _: &mut Cx<f32>) -> El {
        crate::col().size(64.0, 64.0).child(
            crate::el().key("scaled").size(64.0, 64.0).scale(*k).child(
                crate::el().key("cache").size(32.0, 32.0).cache().fill(Color::WHITE),
            ),
        )
    }
    for (name, view) in [("self", self_cached as fn(&f32, &mut Cx<f32>) -> El), ("child", child_cached)] {
        let mut rt = Runtime::new(0.9f32, view, (64.0, 64.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("scaled")).unwrap().id;
        rt.update(|k, _| *k = 1.0);
        let mut animating_frames = 0usize;
        let mut landed_animating = None;
        for _ in 0..240 {
            let wants = rt.frame(1.0 / 60.0);
            if rt.scene.store().is_animating(id, P_SCALE) {
                animating_frames += 1;
            } else {
                landed_animating = Some(wants);
                break;
            }
        }
        assert!(animating_frames > 0, "{name}: P_SCALE spring animated");
        assert_eq!(landed_animating, Some(false), "{name}: no trailing settle frames after landing");
        assert!(rt.paint.scale_frame.is_none(), "{name}: scale_frame cleared on landing");
    }
}

#[test]
fn an_app_stepped_el_scale_keeps_its_settle_window() {
    fn view(k: &f32, _: &mut Cx<f32>) -> El {
        crate::col().size(64.0, 64.0).child(
            crate::el().key("box").size(32.0, 32.0).scale(*k).scale_motion(rune_motion::Curve::Instant).fill(Color::WHITE),
        )
    }
    let mut rt = Runtime::new(0.9f32, view, (64.0, 64.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|k, _| *k = 1.0);
    assert!(rt.frame(1.0 / 60.0), "instant scale step enters the settle window");
    assert!(rt.paint.scale_settling());
    let mut frames = 1usize;
    while frames < 30 && rt.frame(1.0 / 60.0) {
        frames += 1;
    }
    assert!((2..=12).contains(&frames), "settle window runs for ~0.1 s then stops: {frames}");
}

/// A material element under `El::cache()` keeps its rect in `Runtime::system_materials` on
/// frames where only something outside the cache moves, with native materials off. The control
/// (a plain fill in the same place) shows that the cache would otherwise reuse its raster on
/// those frames, skipping the paint that lists material rects.
#[test]
fn a_material_under_a_cache_stays_listed_while_something_else_animates() {
    fn view(s: &(f32, bool), _: &mut Cx<(f32, bool)>) -> El {
        let card = crate::el().absolute(30.0, 20.0).size(120.0, 60.0).radius(18.0);
        let card = if s.1 { card.system_material(crate::SystemMaterial::Glass) } else { card.fill(Color::WHITE) };
        crate::el().size(200.0, 120.0)
            .child(crate::el().key("cache").size(200.0, 100.0).cache().child(card))
            .child(crate::el().key("dot").absolute(s.0, 100.0).size(10.0, 10.0).fill(Color::WHITE))
    }
    #[allow(clippy::type_complexity)]
    let run = |material: bool, check: &mut dyn FnMut(&Runtime<(f32, bool)>)| {
        let mut rt = Runtime::new((0.0_f32, material), view, (200.0, 120.0), Env { scale: 2.0, system_dark: true });
        rt.paint.set_native_materials(false);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        check(&rt);
        rt.update(|s, tx| { s.0 = 150.0; tx.motion(crate::Spring::new(0.3, 0.0)); });
        rt.frame(1.0 / 120.0);
        for _ in 0..3 {
            rt.frame(0.05);
            assert!(rt.animating, "the sibling is still moving");
            check(&rt);
        }
    };
    // Control: with a plain fill the cache keeps a raster across the sibling's motion.
    run(false, &mut |rt: &Runtime<(f32, bool)>| {
        let i = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("cache")).unwrap();
        assert!(rt.paint.node_caches.or_init().contains_key(&rt.tree.nodes[i].id), "the plain subtree is cached");
    });
    let mut first = None;
    run(true, &mut |rt: &Runtime<(f32, bool)>| {
        let now = rt.system_materials().to_vec();
        assert_eq!(now.len(), 1, "a cached ancestor must not hide the material's rect");
        assert_eq!(now[0].rect, [60.0, 40.0, 240.0, 120.0]);
        assert_eq!(*first.get_or_insert_with(|| now.clone()), now);
    });
}

/// Proves that a resident `El::cache()` subtree without any `El::system_material` still elides
/// its inner quads while a sibling animates, with zero `PaintKeep` mismatches.
#[test]
fn cached_subtree_without_material_elides_inner_quads_unchanged() {
    fn view(x: &f32, _: &mut Cx<f32>) -> El {
        crate::el().size(200.0, 120.0)
            .child(
                crate::el().key("plain-cache").size(160.0, 80.0).cache()
                    .child(crate::el().absolute(4.0, 4.0).size(40.0, 30.0).fill(Color::WHITE))
                    .child(crate::el().absolute(52.0, 4.0).size(40.0, 30.0).fill(Color::WHITE))
                    .child(crate::el().absolute(100.0, 4.0).size(40.0, 30.0).fill(Color::WHITE)),
            )
            .child(crate::el().key("mover").absolute(*x, 90.0).size(10.0, 10.0).fill(Color::WHITE))
    }
    let mut rt = Runtime::new(0.0_f32, view, (200.0, 120.0), Env { scale: 1.0, system_dark: true });
    rt.frame(0.0);
    let cache_id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("plain-cache")).unwrap().id;
    let first_instances = rt.instances.len();
    assert!(first_instances >= 5, "initial frame paints cached children + layer markers: {first_instances}");
    let sig = rt.paint.node_caches.or_init().get(&cache_id).expect("plain subtree must cache").signature;
    rt.text.atlas.resident_caches.insert(cache_id.0, sig);

    rt.update(|x, tx| { *x = 120.0; tx.motion(crate::Spring::new(0.3, 0.0)); });
    rt.frame(1.0 / 60.0);
    assert!(rt.animating);
    assert!(rt.system_materials().is_empty());
    assert!(rt.instances.len() < first_instances, "resident plain cache must elide inner children ({} vs {})", rt.instances.len(), first_instances);
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

/// A resident `El::cache()` subtree holding a fallback-only `El::system_material` (native
/// materials off) must still elide its inner quads when an unrelated sibling changes, while
/// keeping `Runtime::system_materials()` exact and complete.
#[test]
fn cached_subtree_with_fallback_material_reuses_cache_and_keeps_material_list() {
    fn view(x: &f32, _: &mut Cx<f32>) -> El {
        crate::el().size(200.0, 120.0)
            .child(
                crate::el().key("mat-cache").size(160.0, 80.0).cache()
                    .child(crate::el().absolute(10.0, 8.0).size(120.0, 48.0).radius(16.0).system_material(crate::SystemMaterial::Glass))
                    .child(crate::el().absolute(10.0, 60.0).size(40.0, 12.0).fill(Color::WHITE))
                    .child(crate::el().absolute(60.0, 60.0).size(40.0, 12.0).fill(Color::WHITE)),
            )
            .child(crate::el().key("mover").absolute(*x, 96.0).size(10.0, 10.0).fill(Color::WHITE))
    }
    let mut rt = Runtime::new(0.0_f32, view, (200.0, 120.0), Env { scale: 2.0, system_dark: true });
    rt.paint.set_native_materials(false);
    rt.frame(0.0);
    let cache_id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("mat-cache")).unwrap().id;
    let first_instances = rt.instances.len();
    let expected_materials = rt.system_materials().to_vec();
    assert_eq!(expected_materials.len(), 1);
    assert_eq!(expected_materials[0].rect, [20.0, 16.0, 240.0, 96.0]);
    let entry = rt.paint.node_caches.or_init().get(&cache_id).expect("fallback-only material subtree must cache");
    rt.text.atlas.resident_caches.insert(cache_id.0, entry.signature);

    // Animate an unrelated sibling outside the cache: inner quads must elide (3 inner quads -> 0),
    // leaving [KIND_LAYER, KIND_LAYER_END, mover] = 3 instances instead of rebuilding all 6.
    rt.update(|x, tx| { *x = 120.0; tx.motion(crate::Spring::new(0.3, 0.0)); });
    rt.frame(1.0 / 60.0);
    assert!(rt.animating);
    assert_eq!(rt.instances.len(), 3, "resident cached subtree with fallback material must elide inner quads (first frame had {first_instances}, got {})", rt.instances.len());
    assert_eq!(rt.system_materials(), expected_materials.as_slice(), "elided cache must still replay its material rect");
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

/// An elided `El::cache()` replays its recorded `MaterialDraw`s translated by the cache's
/// current origin, scaled during scale settle, and modulated by ancestor opacity (omitting draws
/// faded below 0.001). Turning `native_materials` on bypasses the cache so fills skip and shadow
/// holes cut live.
#[test]
fn elided_cached_material_tracks_ancestor_translation_scale_and_opacity() {
    type State = (crate::Live<[f32; 2]>, crate::Live<f32>, crate::Live<f32>);
    fn view(s: &State, _: &mut Cx<State>) -> El {
        crate::el().size(400.0, 240.0).child(
            crate::el().key("wrap").size(200.0, 120.0)
                .live_offset(&s.0)
                .live_scale(&s.1)
                .live_opacity(&s.2)
                .child(
                    crate::el().key("mat-cache").size(160.0, 80.0).cache()
                        .child(crate::el().absolute(10.0, 8.0).size(120.0, 48.0).radius(16.0).system_material(crate::SystemMaterial::Popover))
                        .child(crate::el().absolute(10.0, 60.0).size(40.0, 12.0).fill(Color::WHITE)),
                ),
        )
    }
    let off = crate::Live::new([0.0, 0.0]);
    let scale = crate::Live::new(1.0);
    let opacity = crate::Live::new(1.0);
    let mut rt = Runtime::new((off.clone(), scale.clone(), opacity.clone()), view, (400.0, 240.0), Env { scale: 2.0, system_dark: true });
    rt.paint.set_native_materials(false);
    rt.frame(0.0);
    let cache_id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("mat-cache")).unwrap().id;
    let sig = rt.paint.node_caches.or_init().get(&cache_id).expect("cached").signature;
    rt.text.atlas.resident_caches.insert(cache_id.0, sig);

    // 1. Translation via ancestor live_offset: inner quads elide and replayed rect shifts by (dx, dy) * 2.
    off.set([25.0, 15.0]);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.instances.len(), 2, "elided cache emits only [KIND_LAYER, KIND_LAYER_END]");
    assert_eq!(rt.system_materials().len(), 1);
    assert_eq!(rt.system_materials()[0].rect, [70.0, 46.0, 240.0, 96.0]);
    assert_eq!(rt.system_materials()[0].radius, 32.0);
    assert!((rt.system_materials()[0].opacity - 1.0).abs() < 1e-6);

    // 2. Ancestor live_opacity modulates replayed opacity, and 0.0 hides the draw completely.
    opacity.set(0.5);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.system_materials().len(), 1);
    assert!((rt.system_materials()[0].opacity - 0.5).abs() < 1e-6);
    opacity.set(0.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.system_materials().is_empty(), "fully dimmed ancestor suppresses replayed material");
    opacity.set(1.0);

    // 3. Ancestor live_scale during settle elides and scales replayed rect and radius by k = 1.5.
    scale.set(1.5);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.instances.len(), 2, "scale settle elides cached raster");
    assert_eq!(rt.system_materials().len(), 1);
    let m = rt.system_materials()[0];
    assert!((m.rect[2] - 360.0).abs() < 1e-3 && (m.rect[3] - 144.0).abs() < 1e-3, "scaled size: {:?}", m.rect);
    assert!((m.radius - 48.0).abs() < 1e-3, "scaled radius: {}", m.radius);

    // 4. Enabling native_materials bypasses the cache so native views draw live (no fallback fill).
    scale.set(1.0);
    rt.paint.set_native_materials(true);
    rt.frame(1.0 / 60.0);
    assert!(!rt.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Layer) && q.params[3] == 1.0),
        "native_materials=true must bypass cached raster and draw live");
    assert_eq!(rt.system_materials().len(), 1);
}

/// When Wayland compositor blur mode (`wayland_blur_materials`) is active, an `El::system_material`
/// inside `El::cache()` draws live so `PaintState::wayland_material_blurs()` stays complete with
/// its exact rect and ancestor clip on every frame, including when switching from a previously
/// cached fallback raster.
#[test]
fn cached_material_stays_in_wayland_blur_region_when_wayland_mode_is_active() {
    fn view(x: &f32, _: &mut Cx<f32>) -> El {
        crate::el().size(200.0, 120.0)
            .child(
                crate::el().key("mat-cache").size(160.0, 80.0).cache()
                    .child(
                        crate::el().absolute(10.0, 8.0).size(120.0, 48.0).radius(16.0)
                            .fill(Color { r: 0.1, g: 0.1, b: 0.12, a: 0.7 })
                            .system_material(crate::SystemMaterial::Popover),
                    ),
            )
            .child(crate::el().key("mover").absolute(*x, 96.0).size(10.0, 10.0).fill(Color::WHITE))
    }
    let mut rt = Runtime::new(0.0_f32, view, (200.0, 120.0), Env { scale: 2.0, system_dark: true });
    // First cache as fallback-only (wayland_blur_materials off).
    rt.frame(0.0);
    let cache_id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("mat-cache")).unwrap().id;
    let sig = rt.paint.node_caches.or_init().get(&cache_id).expect("fallback caches").signature;
    rt.text.atlas.resident_caches.insert(cache_id.0, sig);
    assert!(rt.paint.wayland_material_blurs().is_empty());

    // Turn Wayland blur mode on and animate an unrelated sibling: the cached raster is bypassed
    // and both `system_materials()` and `wayland_material_blurs()` stay populated every frame.
    assert!(rt.paint.set_wayland_blur_materials(true));
    rt.update(|x, tx| { *x = 120.0; tx.motion(crate::Spring::new(0.3, 0.0)); });
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
        assert!(rt.animating);
        assert_eq!(rt.system_materials().len(), 1);
        assert_eq!(rt.paint.wayland_material_blurs().len(), 1);
        assert_eq!(rt.paint.wayland_material_blurs()[0].rect, [20.0, 16.0, 240.0, 96.0]);
        assert_eq!(rt.paint.wayland_material_blurs()[0].radius, 32.0);
    }
}

fn prim(kind: f32, p0: f32, p2: f32) -> Instance {
    Instance { rect: [10.0, 20.0, 40.0, 30.0], params: [p0, kind, p2, 0.0], clip: [0.0, 0.0, 400.0, 400.0], ..bytemuck::Zeroable::zeroed() }
}

/// dev's per-primitive reach in `close_cached_layer`, transcribed.
fn dev_reach(inst: &Instance) -> [f32; 4] {
    let mut rect = inst.rect;
    if inst.kind() == Some(crate::render::Kind::Glyph) && inst.params[0] != 0.0 {
        let (sin, cos) = inst.params[0].sin_cos();
        let width = cos.abs() * rect[2] + sin.abs() * rect[3];
        let height = sin.abs() * rect[2] + cos.abs() * rect[3];
        rect = [rect[0] + (rect[2] - width) * 0.5, rect[1] + (rect[3] - height) * 0.5, width, height];
    }
    let grow = match inst.kind() {
        Some(crate::render::Kind::Glyph) => 0.0,
        Some(crate::render::Kind::Shadow) => inst.params[2] * 3.0 + 1.0,
        Some(crate::render::Kind::Effect) => inst.params[2] + 1.0,
        Some(crate::render::Kind::Rect | crate::render::Kind::Gradient | crate::render::Kind::Dashed | crate::render::Kind::Radial) => 1.0 + inst.params[2] * 2.0,
        _ => 1.0,
    };
    [
        (rect[0] - grow).max(inst.clip[0]),
        (rect[1] - grow).max(inst.clip[1]),
        (rect[0] + rect[2] + grow).min(inst.clip[2]),
        (rect[1] + rect[3] + grow).min(inst.clip[3]),
    ]
}

const CARD: [f32; 4] = [10.0, 20.0, 50.0, 50.0];

#[test]
fn cached_bounds_reach_as_dev_for_every_unbanded_primitive() {
    use crate::render::{KIND_BACKDROP_BLUR, KIND_DASHED, KIND_GRADIENT, KIND_IMAGE, KIND_INSET, KIND_RADIAL, KIND_SEGMENT, KIND_TRIANGLE};
    for q in [
        prim(KIND_RECT, 1.0, 0.5), prim(KIND_RECT, 0.0, 12.0), prim(KIND_GRADIENT, 0.0, 3.0), prim(KIND_DASHED, 2.0, 1.0),
        prim(KIND_RADIAL, 0.0, 0.5), prim(KIND_SHADOW, 0.0, 6.0), prim(KIND_INSET, 4.0, 2.0), prim(KIND_GLYPH, 0.0, 0.0),
        prim(KIND_GLYPH, 0.7, 0.0), prim(KIND_SEGMENT, 1.5, 1.0), prim(KIND_TRIANGLE, 7.0, 0.0), prim(KIND_IMAGE, 0.0, 5.0),
        prim(KIND_EFFECT, 1.0, 24.0), prim(KIND_BACKDROP_BLUR, 6.0, 0.0), Instance { clip: [12.0, 0.0, 30.0, 400.0], ..prim(KIND_RECT, 0.0, 2.0) },
    ] {
        let d = dev_reach(&q);
        let want = if d[2] > d[0] && d[3] > d[1] {
            [CARD[0].min(d[0]), CARD[1].min(d[1]), CARD[2].max(d[2]), CARD[3].max(d[3])]
        } else { CARD };
        assert_eq!(cached_bounds(CARD, &[q]), want, "{:?}", q.params);
    }
}

#[test]
fn a_band_of_a_big_shadow_sizes_the_cache_by_its_window() {
    // One band of a 6000 px shadow (`runtime/bands.rs`): it draws only `[0, 0, 100, 50]`.
    let band = Instance { rect: [-2000.0, 0.0, 6000.0, 50.0], uv: [2000.0, 0.0, -2100.0, 50.0], ..prim(KIND_SHADOW, 0.0, 4.0) };
    let band = Instance { clip: crate::render::NO_CLIP, ..band };
    let card = [0.0, 0.0, 100.0, 100.0];
    assert_eq!(cached_bounds(card, &[band]), card);
    let d = dev_reach(&band);
    assert!(d[2] - d[0] > crate::render::MAX_CACHE_DIM as f32, "dev sized it past the cache's limit, so it never cached: {d:?}");
}

fn scrolled_card_signatures(card: fn() -> El) -> (u64, u64) {
    fn view(card: &fn() -> El, _: &mut Cx<fn() -> El>) -> El {
        crate::el().size(200.0, 200.0).child(
            crate::el().key("list").size(200.0, 200.0).scroll(crate::ScrollSpec { stick_bottom: false }).child(
                crate::el().size(200.0, 800.0).child(crate::el().key("card").absolute(10.0, 100.0).size(60.0, 24.0).cache().child(card())),
            ),
        )
    }
    let mut rt = Runtime::new(card, view, (200.0, 200.0), Env { scale: 1.0, system_dark: true });
    for _ in 0..60 { if !rt.frame(1.0 / 60.0) { break; } }
    let id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("card")).unwrap().id;
    let before = rt.paint.node_caches.or_init().get(&id).expect("card caches").signature;
    rt.update(|_, tx| { tx.scroll_to_y("list", 40.0); });
    for _ in 0..120 { rt.frame(1.0 / 60.0); }
    let card_y = rt.paint.drawn[rt.tree.nodes.iter().position(|n| n.id == id).unwrap()][1];
    assert_eq!(card_y, 60.0, "the card scrolled up 40 points");
    (before, rt.paint.node_caches.or_init().get(&id).expect("card stays cached").signature)
}

#[test]
fn a_scrolled_cached_card_of_strokes_and_fills_keeps_its_signature() {
    fn strokes() -> El {
        let shape = crate::Shape::new()
            .line([2.0, 3.0], [50.0, 18.0], 1.5, crate::LineCap::Round, Color::WHITE)
            .fill(vec![[4.0, 18.0], [20.0, 4.0], [36.0, 18.0]], Color::WHITE);
        crate::el().size(60.0, 24.0).shape(shape)
    }
    fn boxes() -> El {
        crate::el().size(60.0, 24.0).fill(Color::WHITE).radius(4.0).child(crate::el().size(20.0, 10.0).fill(Color::BLACK))
    }
    let (a, b) = scrolled_card_signatures(boxes);
    assert_eq!(a, b, "boxes were already relative on dev");
    let (a, b) = scrolled_card_signatures(strokes);
    assert_eq!(a, b, "a stroke's ends and a fill's corners move with the card");
}

#[test]
fn cached_material_clipped_out_with_shadow_is_not_listed_on_paint_or_elide_and_reappears_in_view() {
    let view = |off: &crate::Live<[f32; 2]>, _: &mut Cx<crate::Live<[f32; 2]>>| {
        crate::el().size(200.0, 120.0).child(
            crate::el().absolute(0.0, 60.0).size(200.0, 60.0).clip_rounded(0.0).child(
                crate::el().key("mover").size(200.0, 60.0).live_offset(off).child(
                    crate::el().key("mat-cache").absolute(30.0, -70.0).size(120.0, 60.0).cache()
                        .radius(18.0)
                        .shadow(8.0, 24.0, Color::BLACK.alpha(0.4))
                        .system_material(crate::SystemMaterial::Popover),
                ),
            ),
        )
    };
    let off = crate::Live::new([0.0, 0.0]);
    let mut rt = Runtime::new(off.clone(), view, (200.0, 120.0), Env { scale: 2.0, system_dark: true });
    rt.paint.set_native_materials(false);

    // Frame 1 (RasterPass::Paint): card is wholly above the clip while its shadow reaches in.
    rt.frame(0.0);
    assert!(rt.system_materials().is_empty(), "paint pass must not list clipped-out cached material");
    assert!(rt.paint.windows_material_draws().is_empty(), "paint pass must not list clipped-out cached Windows draw");
    let cache_id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("mat-cache")).unwrap().id;
    let sig = rt.paint.node_caches.or_init().get(&cache_id).expect("cached").signature;
    rt.text.atlas.resident_caches.insert(cache_id.0, sig);

    // Frame 2 (RasterPass::Elide): still above the clip with shadow reaching in.
    off.set([0.0, 2.0]);
    rt.frame(1.0 / 60.0);
    assert!(rt.system_materials().is_empty(), "elide pass must not list clipped-out cached material");

    // Frame 3 (RasterPass::Elide): translate into the clip -> material reappears at its live rect.
    off.set([0.0, 80.0]);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.system_materials().len(), 1, "elide pass must list cached material once it enters the clip");
    assert_eq!(rt.system_materials()[0].rect, [60.0, 140.0, 240.0, 120.0]);
    assert_eq!(rt.paint.windows_material_draws().len(), 1);

    // Frame 4 (RasterPass::Elide): translate back above the clip -> unlisted again.
    off.set([0.0, 0.0]);
    rt.frame(1.0 / 60.0);
    assert!(rt.system_materials().is_empty(), "elide pass must drop cached material once it leaves the clip");
    assert!(rt.paint.windows_material_draws().is_empty());
}

/// A loop reduced motion holds, dropped by an element inside `El::cache()`, comes to rest in the
/// cached picture too: the commit's frame paints it at rest, and the cache keeps that raster.
/// Each frame's raster is marked resident, as a renderer does.
#[test]
fn a_held_loop_dropped_inside_a_cache_rests_in_the_cached_picture() {
    use rune_motion::LoopSpec;
    const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
    type S = (u8, bool);
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.reduced_motion(true);
        let mut held = crate::el().key("held").absolute(10.0, 10.0).size(20.0, 8.0).fill(RED);
        if s.1 {
            held = if s.0 == 0 { held.looping(LoopSpec::scale(1.0, 0.0, 0.5, 1.0)) } else { held.looping(LoopSpec::slide(1.4, [0.0, 0.0], [2.0, 0.0])) };
        }
        let working = crate::el().key("working").absolute(170.0, 100.0).size(8.0, 8.0).fill(Color::WHITE).a11y_hidden()
            .looping(LoopSpec::cycle(crate::Cycle { period: 1.0, phase: 0.0, stops: &[(0.0, 0.2), (0.5, 1.0), (1.0, 0.2)], still: 0.5, fps: 30.0 }).essential(true));
        crate::el().size(200.0, 120.0)
            .child(crate::el().key("cache").size(160.0, 80.0).cache().child(held)
                .child(crate::el().absolute(100.0, 10.0).size(20.0, 20.0).fill(Color::WHITE)))
            .child(working)
    }
    // The red bar as paint last emitted it: `None` on a frame the cache reused its raster.
    fn bar(rt: &Runtime<S>) -> Option<[f32; 4]> {
        rt.instances.iter().find(|q| q.kind() == Some(crate::render::Kind::Rect) && q.fill[0] > 0.9 && q.fill[1] < 0.1 && q.fill[3] > 0.9).map(|q| q.rect)
    }
    fn frame(rt: &mut Runtime<S>, dt: f64) -> Option<[f32; 4]> {
        rt.frame(dt);
        let id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("cache")).unwrap().id;
        if let Some(sig) = rt.paint.node_caches.or_init().get(&id).map(|c| c.signature) {
            rt.text.atlas.resident_caches.insert(id.0, sig);
        }
        bar(rt)
    }
    for kind in 0..2u8 {
        let mut rested = Runtime::new((kind, false), view, (200.0, 120.0), Env::new(true, 1.0));
        let rest = frame(&mut rested, 0.0).expect("the bar paints");

        let mut rt = Runtime::new((kind, true), view, (200.0, 120.0), Env::new(true, 1.0));
        let held = frame(&mut rt, 0.0).expect("the bar paints");
        assert_ne!(held, rest, "kind {kind}: the held pose is not the resting one");
        assert_eq!(frame(&mut rt, 1.0 / 60.0), None, "kind {kind}: held still, the cache reuses its raster");

        rt.update(|s, _| s.1 = false);
        // The raster shows the bar as paint last emitted it.
        let mut shown = held;
        let mut painted = 0;
        for _ in 0..60 {
            if let Some(now) = frame(&mut rt, 1.0 / 60.0) {
                shown = now;
                painted += 1;
            }
        }
        assert!(painted >= 1, "kind {kind}: the commit's frame repaints the cache");
        assert_eq!(shown, rest, "kind {kind}: the cached picture ends at the resting pose");
        assert_eq!(frame(&mut rt, 1.0 / 60.0), None, "kind {kind}: rested, the cache reuses its raster again");
        assert_eq!(rt.paint_keep_mismatches(), 0);
    }
}

#[test]
fn folded_opaque_clip_fade_layer_shifts_backdrop_filter_draw_index_and_preserves_trailing_sibling() {
    use crate::render::{BACKDROP_FILTER_PARAM, pack_u64_f32};
    fn view(_: &(), _: &mut Cx<()>) -> El {
        // The opaque middle node inside `clip_fade` has a sub-cull fill (`0.0001 <= 0.0005`), so
        // `check_soft_fade_isolate_cold` opens an opaque isolating `Kind::Layer` with zero own
        // emitted primitives around its lone `backdrop_blur` child, which `end_layer` then folds.
        crate::el()
            .size(200.0, 120.0)
            .child(crate::el().absolute(0.0, 0.0).size(200.0, 120.0).fill(Color::WHITE))
            .child(
                crate::el()
                    .absolute(0.0, 70.0)
                    .size(40.0, 40.0)
                    .backdrop_blur(crate::BackdropBlur::new(4.0).saturate(0.4)),
            )
            .child(
                crate::el().absolute(0.0, 0.0).size(100.0, 60.0).clip_fade(12.0, 0.0, 12.0, 0.0).child(
                    crate::el().absolute(0.0, 0.0).size(60.0, 40.0).fill(Color::WHITE.alpha(0.0001)).child(
                        crate::el()
                            .absolute(0.0, 0.0)
                            .size(60.0, 40.0)
                            .backdrop_blur(crate::BackdropBlur::new(8.0).saturate(1.5)),
                    ),
                ),
            )
            .child(
                // Unfiltered trailing blur occupies the folded blur's pre-fold index (`3`), ahead
                // of the filtered trailing blur (`4`), keeping the leading filtered sibling (`1`).
                crate::el()
                    .absolute(120.0, 70.0)
                    .size(40.0, 40.0)
                    .backdrop_blur(crate::BackdropBlur::new(5.0)),
            )
            .child(
                crate::el()
                    .absolute(120.0, 0.0)
                    .size(60.0, 40.0)
                    .backdrop_blur(crate::BackdropBlur::new(6.0).brightness(1.2)),
            )
    }
    let mut rt = Runtime::new((), view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(
        rt.instances.len(),
        5,
        "bg + 3 filtered + 1 unfiltered backdrop blurs with no leftover folded layer markers",
    );
    assert!(
        !rt.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Layer) || i.kind() == Some(crate::render::Kind::LayerEnd)),
        "opaque single-child clip_fade layer must fold",
    );
    assert_ne!(rt.instances[2].fade, [0; 4], "folded backdrop blur must inherit the clip_fade ramp");
    let unfiltered = rt.instances[3];
    assert_eq!(unfiltered.kind(), Some(crate::render::Kind::BackdropBlur), "unfiltered trailing blur must emit Kind::BackdropBlur");
    assert_eq!(unfiltered.params[2], 0.0, "unfiltered trailing blur must not carry filter tag");
    assert_eq!(unfiltered.uv, [0.0; 4], "unfiltered trailing blur must not carry a filter hash");
    assert_eq!(unfiltered.rect, [120.0, 70.0, 40.0, 40.0]);
    let filters = rt.backdrop_filters();
    assert_eq!(filters.len(), 3);
    assert_eq!([filters[0].instance, filters[1].instance, filters[2].instance], [1, 2, 4]);
    assert!(!filters.iter().any(|d| d.instance == 3), "unfiltered blur must have no entry in backdrop_filters");
    assert_ne!(filters[0].state_hash, filters[1].state_hash);
    assert_ne!(filters[1].state_hash, filters[2].state_hash);
    assert_ne!(filters[0].state_hash, filters[2].state_hash);
    for (idx, draw) in filters.iter().enumerate() {
        let inst = rt.instances[draw.instance as usize];
        assert_eq!(inst.kind(), Some(crate::render::Kind::BackdropBlur), "filter {idx} must point at Kind::BackdropBlur");
        assert_eq!(inst.params[2], BACKDROP_FILTER_PARAM, "filter {idx} must carry filter tag");
        assert_eq!(inst.uv, pack_u64_f32(draw.state_hash), "filter {idx} hash must match instance uv");
    }
    assert_eq!(rt.instances[1].rect, [0.0, 70.0, 40.0, 40.0]);
    assert_eq!(rt.instances[2].rect, [0.0, 0.0, 60.0, 40.0]);
    assert_eq!(rt.instances[4].rect, [120.0, 0.0, 60.0, 40.0]);
}

#[test]
fn isolated_walk_layer_fold_preserves_live_backdrop_filters() {
    use crate::render::{BACKDROP_FILTER_PARAM, pack_u64_f32};
    fn view(_: &(), _: &mut Cx<()>) -> El {
        crate::el()
            .size(200.0, 160.0)
            .child(crate::el().absolute(0.0, 0.0).size(200.0, 160.0).fill(Color::WHITE))
            .child(
                crate::el()
                    .absolute(0.0, 0.0)
                    .size(60.0, 40.0)
                    .backdrop_blur(crate::BackdropBlur::new(8.0).saturate(1.5)),
            )
            .child(
                crate::col()
                    .key("iso-fold")
                    .absolute(0.0, 50.0)
                    .size(40.0, 40.0)
                    .opacity(0.5)
                    .child(crate::el().size(40.0, 40.0).fill(Color::BLACK)),
            )
    }
    let mut rt = Runtime::new((), view, (200.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let live_before = rt.backdrop_filters().to_vec();
    assert_eq!(live_before.len(), 1);
    assert_eq!(live_before[0].instance, 1);

    let capture = rt.core_mut().prepare_subtree_capture("iso-fold").expect("subtree capture");
    assert_eq!(capture.instances.len(), 1, "isolated single-child opacity layer must fold at index 0");
    assert!(capture.backdrop_filters.is_empty());
    assert_eq!(rt.backdrop_filters(), live_before.as_slice());
    let inst = rt.instances[rt.backdrop_filters()[0].instance as usize];
    assert_eq!(inst.kind(), Some(crate::render::Kind::BackdropBlur));
    assert_eq!(inst.params[2], BACKDROP_FILTER_PARAM);
    assert_eq!(inst.uv, pack_u64_f32(live_before[0].state_hash));
}

#[test]
fn resident_cache_commit_truncation_prunes_inner_mask_drop_shadow_and_shader_draws_while_keeping_outer_and_siblings() {
    use crate::render::{
        LAYER_DROP_SHADOW_PARAM, LAYER_MASK_PARAM, LAYER_SHADER_PARAM, pack_u64_f32,
    };
    fn make_shader() -> crate::ElementShader {
        const PASS_WGSL: &str =
            "@fragment fn fs_main() -> @location(0) vec4<f32> { return vec4<f32>(1.0, 1.0, 1.0, 1.0); }";
        crate::ElementShader::new(crate::ShaderSpec::new(PASS_WGSL))
    }
    fn view(_: &(), _: &mut Cx<()>) -> El {
        crate::el()
            .size(300.0, 200.0)
            .child(
                crate::el().absolute(0.0, 0.0).size(30.0, 20.0).fill(Color::WHITE)
                    .mask_linear(0.0, [(0.0, 0.0), (1.0, 1.0)]),
            )
            .child(
                crate::el().absolute(34.0, 0.0).size(30.0, 20.0).fill(Color::WHITE)
                    .drop_shadow(0.0, 4.0, 8.0, Color::BLACK),
            )
            .child(
                crate::el().absolute(68.0, 0.0).size(30.0, 20.0).fill(Color::WHITE)
                    .shader(make_shader()),
            )
            .child(
                crate::el().absolute(0.0, 30.0).size(140.0, 80.0)
                    .mask_linear(0.0, [(0.0, 0.0), (1.0, 1.0)])
                    .drop_shadow(0.0, 4.0, 8.0, Color::BLACK)
                    .shader(make_shader())
                    .child(
                        crate::el().key("cache").absolute(4.0, 4.0).size(120.0, 60.0).cache()
                            .child(
                                crate::el().absolute(0.0, 0.0).size(30.0, 20.0).fill(Color::WHITE)
                                    .mask_linear(0.0, [(0.0, 0.0), (1.0, 1.0)]),
                            )
                            .child(
                                crate::el().absolute(34.0, 0.0).size(30.0, 20.0).fill(Color::WHITE)
                                    .drop_shadow(0.0, 4.0, 8.0, Color::BLACK),
                            )
                            .child(
                                crate::el().absolute(68.0, 0.0).size(30.0, 20.0).fill(Color::WHITE)
                                    .shader(make_shader()),
                            ),
                    ),
            )
            .child(crate::el().key("empty-cache").absolute(150.0, 30.0).size(20.0, 20.0).cache())
            .child(
                crate::el().absolute(0.0, 120.0).size(30.0, 20.0).fill(Color::WHITE)
                    .mask_linear(0.0, [(0.0, 0.0), (1.0, 1.0)]),
            )
            .child(
                crate::el().absolute(34.0, 120.0).size(30.0, 20.0).fill(Color::WHITE)
                    .drop_shadow(0.0, 4.0, 8.0, Color::BLACK),
            )
            .child(
                crate::el().absolute(68.0, 120.0).size(30.0, 20.0).fill(Color::WHITE)
                    .shader(make_shader()),
            )
    }
    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.layer_masks().len(), 4);
    assert_eq!(rt.layer_drop_shadows().len(), 4);
    assert_eq!(rt.element_shaders().len(), 4);

    let cache_id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("cache")).unwrap().id;
    let empty_id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("empty-cache")).unwrap().id;
    assert!(!rt.paint.node_caches.or_init().contains_key(&empty_id));
    let sig = {
        let entry = rt.paint.node_caches.or_insert().get_mut(&cache_id).expect("cache entry");
        entry.glyphs = 123_456;
        entry.signature
    };
    rt.text.atlas.resident_caches.insert(cache_id.0, sig);

    // Bump `commit_gen` so `NodeCache::open` runs `RasterPass::Paint` instead of `Elide`,
    // repaints the identical subtree, matches `resident_caches`, and truncates `start + 1..`.
    rt.commit.set_commit_gen(rt.commit.commit_gen() + 1);
    rt.build();

    let entry = rt.paint.node_caches.or_init().get(&cache_id).expect("cache entry retained");
    assert_eq!(entry.glyphs, 0, "expected RasterPass::Paint (sentinel cleared), not Elide");
    assert_eq!(entry.signature, sig);
    let cache_start = rt
        .instances
        .iter()
        .position(|i| i.kind() == Some(crate::render::Kind::Layer) && i.params[3] == 1.0 && i.radii == pack_u64_f32(cache_id.0))
        .expect("sealed cache marker");
    assert_eq!(rt.instances[cache_start + 1].kind(), Some(crate::render::Kind::LayerEnd), "resident body must truncate");

    let check = |label: &str, items: Vec<(u32, u64)>, param: f32| {
        assert_eq!(items.len(), 3, "{label}: inner draw pruned, leading + outer + trailing kept");
        assert!(items[0].0 < cache_start as u32 && items[1].0 < cache_start as u32, "{label}: prefix kept");
        assert!(items[2].0 > cache_start as u32 + 1, "{label}: trailing sibling kept past truncated cache");
        for (idx, (at, hash)) in items.into_iter().enumerate() {
            let inst = rt.instances[at as usize];
            assert_eq!(inst.kind(), Some(crate::render::Kind::Layer), "{label}[{idx}] must target Kind::Layer");
            assert_eq!(inst.params[3], param, "{label}[{idx}] must target matching effect tag");
            assert_eq!(inst.uv, pack_u64_f32(hash), "{label}[{idx}] state_hash must match marker uv");
        }
    };
    check("masks", rt.layer_masks().iter().map(|d| (d.layer_instance, d.state_hash)).collect(), LAYER_MASK_PARAM);
    check("drop_shadows", rt.layer_drop_shadows().iter().map(|d| (d.layer_instance, d.state_hash)).collect(), LAYER_DROP_SHADOW_PARAM);
    check("shaders", rt.element_shaders().iter().map(|d| (d.layer_instance, d.state_hash)).collect(), LAYER_SHADER_PARAM);
}
