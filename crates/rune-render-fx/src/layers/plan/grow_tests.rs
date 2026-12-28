use super::*;
use crate::NO_CLIP;

#[derive(Clone, Copy)]
struct HeldTarget(super::super::Held);

impl Describe for HeldTarget {
    fn held(&self) -> super::super::Held {
        self.0
    }
}

fn held_of(size: [u32; 2], mips: bool, cache: Option<(u64, u64)>, last_used: u64) -> HeldTarget {
    let mipped = target_mipped(size, mips);
    HeldTarget(super::super::Held {
        size,
        bytes: target_base_bytes(size, 4, mipped),
        cache,
        last_used,
        content: [0.0; 2],
        mipped,
    })
}

fn layer_of(w: f32, h: f32, mips: bool, cache: Option<(u64, u64)>) -> Layer {
    let rect = [0.0, 0.0, w, h];
    Layer {
        begin: 0,
        end: 2,
        parent: None,
        edges: rect,
        vis: rect,
        clip: NO_CLIP,
        limit: NO_CLIP,
        fade: [0; 4],
        opacity: 0.5,
        blend: Blend::SourceOver,
        blend_mode: rune_core::BlendMode::Normal,
        isolated: false,
        filter: crate::LayerFilter::Linear,
        mips,
        blur: 0.0,
        blur_atlas: false,
        shader: None,
        mask: None,
        motion_blur: None,
        motion_blur_reach: [0.0; 2],
        scroll_fade_blur: None,
        drop_shadow: None,
        drop_shadow_reach: [0.0; 4], render_effect: None, render_effect_reach: [0.0; 4],
        fade_stops: None,
        support: 0.0,
        cache,
        cached_hit: false,
        planned: Planned::Inline,
        turn: None,
        free: false,
        hw_bilinear: false,
        frame: rect,
        hole: [0.0; 4],
        inline_cutout: super::super::cutout::InlineCutout::None, dither: Default::default(),
    }
}

fn step_single(
    planner: &mut Planner,
    slot: &mut Option<HeldTarget>,
    spare: &mut Vec<HeldTarget>,
    retained: &mut Vec<HeldTarget>,
    layer: Layer,
    stamp: u64,
) -> Vec<[u32; 2]> {
    if slot.as_ref().is_some_and(|t| t.0.cache.is_some()) {
        retained.push(slot.take().unwrap());
    }
    let slots = [*slot];
    let pools = Pools {
        slots: &slots,
        retained,
        spare,
        bpp: 4,
    };
    let budget = crate::layers::default_cache_budget_for_bpp(4);
    planner.decide(&[layer], &pools, budget, true, 4096, 16384);
    let mut created = Vec::new();
    for &mv in &planner.moves {
        match mv {
            Move::Park(0) => {
                if let Some(mut t) = slot.take() {
                    t.0.cache = None;
                    spare.push(t);
                }
            }
            Move::DropSlot(0) => *slot = None,
            Move::Set {
                slot: 0,
                from: Kept::Spare(at),
            } => *slot = Some(spare.swap_remove(at)),
            Move::Set {
                slot: 0,
                from: Kept::Retained(at),
            } => *slot = Some(retained.swap_remove(at)),
            Move::Create { slot: 0, size } => {
                created.push(size);
                *slot = Some(held_of(size, layer.mips, None, stamp));
            }
            Move::Drop(Kept::Spare(at)) => {
                spare.swap_remove(at);
            }
            Move::Drop(Kept::Retained(at)) => {
                retained.swap_remove(at);
            }
            _ => {}
        }
    }
    if let Some(t) = slot.as_mut() {
        t.0.last_used = stamp;
        if let Disposition::Render { cache, .. } = planner.dispositions[0] {
            t.0.cache = cache;
        }
    }
    created
}

#[test]
fn shrink_reuses_within_double_area_and_reallocates_past_cap_or_mips_change() {
    let mut planner = Planner::default();
    let mut slot = Some(held_of([1024, 512], false, None, 1));
    let mut spare = Vec::new();
    let mut retained = Vec::new();
    for (i, w) in [960.0, 896.0, 768.0, 512.0].into_iter().enumerate() {
        let created = step_single(
            &mut planner,
            &mut slot,
            &mut spare,
            &mut retained,
            layer_of(w, 512.0, false, None),
            i as u64 + 2,
        );
        assert!(created.is_empty(), "w={w} must reuse 1024x512: {created:?}");
    }
    assert_eq!(slot.unwrap().0.size, [1024, 512]);
    let shrunk = step_single(
        &mut planner,
        &mut slot,
        &mut spare,
        &mut retained,
        layer_of(511.0, 512.0, false, None),
        6,
    );
    assert_eq!(shrunk, vec![[512, 512]]);
    let mipped = step_single(
        &mut planner,
        &mut slot,
        &mut spare,
        &mut retained,
        layer_of(511.0, 512.0, true, None),
        7,
    );
    assert_eq!(mipped, vec![[512, 512]]);
    assert!(slot.unwrap().0.mipped);
}

#[test]
fn uncached_growth_allocates_geometric_headroom_while_cached_and_mipped_stay_tight() {
    let mut planner = Planner::default();
    let mut slot = Some(held_of([1024, 512], false, None, 1));
    let mut spare = Vec::new();
    let mut retained = Vec::new();
    let mut created = Vec::new();
    for (i, w) in (1025u32..=1536).step_by(64).chain([1536]).enumerate() {
        created.extend(step_single(
            &mut planner,
            &mut slot,
            &mut spare,
            &mut retained,
            layer_of(w as f32, 512.0, false, None),
            i as u64 + 2,
        ));
    }
    assert_eq!(created, vec![[1536, 512]]);

    // Multi-bucket sweep from 768..=1280 allocates only at 1.5x steps (1152, 1728).
    let mut slot2 = Some(held_of([768, 512], false, None, 1));
    let mut spare2 = Vec::new();
    let mut created2 = Vec::new();
    for (i, w) in (768u32..=1280).enumerate() {
        created2.extend(step_single(
            &mut planner,
            &mut slot2,
            &mut spare2,
            &mut retained,
            layer_of(w as f32, 512.0, false, None),
            i as u64 + 2,
        ));
    }
    assert_eq!(created2, vec![[1152, 512], [1728, 512]]);

    // Cached and mipped layers stay tightly bucketed on growth.
    let mut c_slot = Some(held_of([1024, 512], false, Some((7, 1)), 1));
    let mut c_spare = Vec::new();
    let mut c_ret = Vec::new();
    let c_created = step_single(
        &mut planner,
        &mut c_slot,
        &mut c_spare,
        &mut c_ret,
        layer_of(1088.0, 512.0, false, Some((7, 2))),
        2,
    );
    assert_eq!(c_created, vec![[1088, 512]]);

    let mut m_slot = Some(held_of([1024, 512], true, None, 1));
    let mut m_spare = Vec::new();
    let m_created = step_single(
        &mut planner,
        &mut m_slot,
        &mut m_spare,
        &mut c_ret,
        layer_of(1088.0, 512.0, true, None),
        2,
    );
    assert_eq!(m_created, vec![[1088, 512]]);
}

#[test]
fn grow_target_size_respects_spare_cap_area_limit_aspect_flip_and_max_target() {
    let cap_8m = 8 * 1024 * 1024;
    // Keeps a parkable bucket inside spare_cap (1536x1344x4 = 7.875 MiB <= 8 MiB).
    assert_eq!(
        grow_target_size([1408, 1344], [1409, 1344], [1472, 1344], 16384, cap_8m, 4),
        [1536, 1344]
    );
    // Clamps when a bucket-rounded fixed axis leaves no room under the 2x area ceiling.
    assert_eq!(
        grow_target_size([1024, 128], [1025, 70], [1088, 128], 16384, cap_8m, 4),
        [1088, 128]
    );
    // Aspect-ratio flips (one axis shrinks while the other grows) and shrinks stay tight.
    assert_eq!(
        grow_target_size([1536, 1024], [1024, 1536], [1024, 1536], 16384, cap_8m, 4),
        [1024, 1536]
    );
    assert_eq!(
        grow_target_size([1024, 512], [511, 512], [512, 512], 16384, cap_8m, 4),
        [512, 512]
    );
    // Once the tight bucket itself exceeds spare_cap, 1.5x growth still applies within 2x area.
    assert_eq!(
        grow_target_size([1536, 1344], [1537, 1344], [1600, 1344], 16384, cap_8m, 4),
        [2304, 1344]
    );
    // Simultaneous two-axis growth that exceeds 2x area falls back to the tight bucket.
    assert_eq!(
        grow_target_size([1024, 960], [1025, 961], [1088, 1024], 16384, cap_8m, 4),
        [1088, 1024]
    );
    // Never exceeds max_target and stays safe when bpp == 0.
    assert_eq!(
        grow_target_size([1024, 512], [1025, 512], [1088, 512], 1200, cap_8m, 4),
        [1200, 512]
    );
    assert_eq!(
        grow_target_size([1024, 512], [1025, 512], [1088, 512], 16384, 0, 0),
        [1536, 512]
    );
}
