use crate::el::{Visual, VisualCold};
use crate::render::{EffectBackdropDraw, Instance, Kind};
use crate::runtime::{Node, Runtime};
use crate::{Color, El, Env, col, effect, el, row};

#[test]
fn default_effect_backdrop_emits_zero_side_table_entries() {
    fn view(_: &(), _: &mut crate::Cx<()>) -> El {
        effect(1).size(80.0, 40.0).effect_backdrop(true)
    }
    let mut rt = Runtime::new((), view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(
        rt.core().effect_backdrops().is_empty(),
        "default El::effect_backdrop(true) must stay full-target and emit zero side-table entries",
    );
    assert!(
        rt.core().instances.iter().any(|i| i.kind() == Some(Kind::Effect) && i.params[0] != 0.0),
        "backdrop effect slot instance must still be emitted",
    );
}

#[test]
fn bounded_and_coalesce_builders_emit_sparse_side_table_entries() {
    fn view(_: &(), _: &mut crate::Cx<()>) -> El {
        row()
            .size(300.0, 100.0)
            .child(effect(1).size(60.0, 40.0).effect_backdrop(true).effect_backdrop_bounded(true))
            .child(
                effect(2)
                    .size(60.0, 40.0)
                    .effect_backdrop(true)
                    .effect_backdrop_bounded(true)
                    .effect_backdrop_coalesce(true),
            )
            // Coalesce without bounded stays full-target & unbatched (emits no entry).
            .child(effect(3).size(60.0, 40.0).effect_backdrop(true).effect_backdrop_coalesce(true))
    }
    let mut rt = Runtime::new((), view, (300.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let draws = rt.core().effect_backdrops();
    assert_eq!(draws.len(), 2, "only bounded backdrop slots emit EffectBackdropDraw entries");
    assert_eq!(draws[0], EffectBackdropDraw::bounded(draws[0].at));
    assert_eq!(draws[1], EffectBackdropDraw::coalesced(draws[1].at));
    for d in draws {
        let inst = &rt.core().instances[d.at as usize];
        assert_eq!(inst.kind(), Some(Kind::Effect));
        assert_ne!(inst.params[0], 0.0);
    }
}

#[test]
fn explicit_effect_backdrop_rect_scales_element_local_points_and_adds_bleed() {
    fn view(_: &(), _: &mut crate::Cx<()>) -> El {
        col().size(200.0, 200.0).padding(20.0).child(
            effect(7)
                .size(160.0, 140.0)
                .effect_backdrop(true)
                .effect_bleed(4.0)
                .effect_backdrop_rect([5.0, 10.0, 40.0, 25.0])
                .effect_backdrop_coalesce(true),
        )
    }
    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let draws = rt.core().effect_backdrops();
    assert_eq!(draws.len(), 1);
    let d = draws[0];
    assert!(d.coalesce);
    let inst = &rt.core().instances[d.at as usize];
    assert_eq!(inst.kind(), Some(Kind::Effect));
    // Element origin is (20, 20) pt -> (40, 40) px at scale 2.0; bleed is 4 pt -> 8 px.
    // Explicit local rect [5, 10, 40, 25] pt -> [10, 20, 80, 50] px relative to (40, 40) px.
    assert_eq!(d.rect_px, Some([42.0, 52.0, 138.0, 118.0]));

    // Non-finite rect does not bound or inject NaN.
    let non_finite = effect(8).effect_backdrop(true).effect_backdrop_rect([f32::NAN, 0.0, 10.0, 10.0]);
    let slot = non_finite.vis.cold.effect.expect("effect slot");
    assert!(!slot.backdrop_bounded);
    assert_eq!(slot.backdrop_rect, None);

    // Negative dimensions clamp to zero.
    let neg = effect(9).effect_backdrop(true).effect_backdrop_rect([2.0, 3.0, -5.0, -7.0]);
    let slot = neg.vis.cold.effect.expect("effect slot");
    assert!(slot.backdrop_bounded);
    assert_eq!(slot.backdrop_rect, Some([2.0, 3.0, 0.0, 0.0]));
}

#[test]
fn faded_and_applies_opacity_bounded_slots_index_exact_effect_instance() {
    fn view(_: &(), _: &mut crate::Cx<()>) -> El {
        row()
            .size(200.0, 100.0)
            .child(
                effect(10)
                    .size(60.0, 40.0)
                    .opacity(0.5)
                    .effect_backdrop(true)
                    .effect_backdrop_bounded(true),
            )
            .child(
                effect(11)
                    .size(60.0, 40.0)
                    .opacity(0.5)
                    .effect_backdrop(true)
                    .effect_applies_opacity(true)
                    .effect_backdrop_bounded(true)
                    .effect_backdrop_coalesce(true),
            )
    }
    let mut rt = Runtime::new((), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let draws = rt.core().effect_backdrops();
    assert_eq!(draws.len(), 2);
    for (idx, d) in draws.iter().enumerate() {
        let inst = &rt.core().instances[d.at as usize];
        assert_eq!(inst.kind(), Some(Kind::Effect), "entry {idx} must point at Kind::Effect");
        assert_ne!(inst.params[0], 0.0);
    }
    assert!(!draws[0].coalesce);
    assert!(draws[1].coalesce);
}

#[test]
fn effect_slot_equality_and_size_locks_hold() {
    let a = effect(1).effect_backdrop(true).effect_backdrop_bounded(true);
    let b = effect(1).effect_backdrop(true).effect_backdrop_bounded(false);
    let c = effect(1)
        .effect_backdrop(true)
        .effect_backdrop_bounded(true)
        .effect_backdrop_coalesce(true);
    let d = effect(1).effect_backdrop(true).effect_backdrop_rect([1.0, 2.0, 3.0, 4.0]);
    assert_ne!(a.vis.cold.effect, b.vis.cold.effect);
    assert_ne!(a.vis.cold.effect, c.vis.cold.effect);
    assert_ne!(a.vis.cold.effect, d.vis.cold.effect);

    assert_eq!(std::mem::size_of::<Instance>(), 128);
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<Visual>(), 32);
        assert!(std::mem::size_of::<VisualCold>() <= 128);
        assert_eq!(std::mem::size_of::<El>(), 160);
        assert_eq!(std::mem::size_of::<Node>(), 136);
    }
}

#[test]
fn isolated_walk_layer_fold_does_not_corrupt_live_effect_backdrops() {
    fn view(_: &(), _: &mut crate::Cx<()>) -> El {
        col()
            .size(200.0, 200.0)
            .child(el().size(200.0, 20.0).fill(Color::WHITE))
            .child(el().size(200.0, 20.0).fill(Color::BLACK))
            .child(
                effect(42)
                    .size(80.0, 40.0)
                    .effect_backdrop(true)
                    .effect_backdrop_bounded(true)
                    .effect_backdrop_coalesce(true),
            )
            // Isolated subtree whose single-child opacity layer folds at isolated index 0 via `end_layer`.
            .child(
                col()
                    .key("iso-fold")
                    .size(40.0, 40.0)
                    .opacity(0.5)
                    .child(el().size(40.0, 40.0).fill(Color::WHITE)),
            )
    }

    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let live_before = rt.core().effect_backdrops().to_vec();
    assert_eq!(live_before.len(), 1);
    let live_at = live_before[0].at as usize;
    assert!(live_at > 0, "live bounded backdrop slot must sit past isolated start index 0");
    assert_eq!(rt.core().instances[live_at].kind(), Some(Kind::Effect));

    let capture = rt
        .core_mut()
        .prepare_subtree_capture("iso-fold")
        .expect("isolated subtree capture");
    assert!(capture.effect_backdrops.is_empty(), "isolated subtree had no effect slots");
    assert_eq!(
        rt.core().effect_backdrops(),
        live_before.as_slice(),
        "folding a layer inside an isolated walk must never shift live outer effect_backdrops",
    );
    assert_eq!(
        rt.core().instances[rt.core().effect_backdrops()[0].at as usize].kind(),
        Some(Kind::Effect),
    );

    let scaled = rt.paint_at_scale(2.0).expect("scaled repaint");
    assert_eq!(
        rt.core().effect_backdrops(),
        live_before.as_slice(),
        "scaled isolated repaint must preserve live outer effect_backdrops",
    );
    assert_eq!(scaled.effect_backdrops.len(), 1);
    assert_eq!(
        scaled.instances[scaled.effect_backdrops[0].at as usize].kind(),
        Some(Kind::Effect),
    );
}