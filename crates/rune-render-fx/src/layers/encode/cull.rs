//! Partial-damage inline scissor clamping and offscreen layer damage-rect filtering.

use rune_alloc::SmallVec;

use super::super::blur_atlas::PageCaptureMode;
use super::super::plan::Disposition;
use super::super::*;

/// Computes the effective scissor `[x, y, w, h]` for a `Disposition::Inline` clip inside
/// `(origin, size)` intersected with `outer` and `bound`, returning `None` when empty or non-finite.
pub(super) fn inline_clip_scissor(
    clip: [f32; 4],
    origin: [f32; 2],
    size: [u32; 2],
    outer: Option<[u32; 4]>,
    bound: Option<[u32; 4]>,
) -> Option<[u32; 4]> {
    if !clip.iter().all(|v| v.is_finite()) || !origin.iter().all(|v| v.is_finite()) {
        return None;
    }
    let (cx0, cy0) = (clip[0].max(origin[0]), clip[1].max(origin[1]));
    let (cx1, cy1) = (
        clip[2].min(origin[0] + size[0] as f32),
        clip[3].min(origin[1] + size[1] as f32),
    );
    if !(cx1 > cx0 && cy1 > cy0) {
        return None;
    }
    let (mut x0, mut y0) = (
        ((cx0 - origin[0]).floor().clamp(0.0, size[0] as f32)) as u32,
        ((cy0 - origin[1]).floor().clamp(0.0, size[1] as f32)) as u32,
    );
    let (mut x1, mut y1) = (
        ((cx1 - origin[0]).ceil().clamp(0.0, size[0] as f32)) as u32,
        ((cy1 - origin[1]).ceil().clamp(0.0, size[1] as f32)) as u32,
    );
    for [ox, oy, ow, oh] in [outer, bound].into_iter().flatten() {
        (x0, y0, x1, y1) = (
            x0.max(ox),
            y0.max(oy),
            x1.min(ox.saturating_add(ow)),
            y1.min(oy.saturating_add(oh)),
        );
    }
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some([x0, y0, x1 - x0, y1 - y0])
}

#[inline]
fn intersect_clip_f32(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    if b == NO_CLIP {
        return a;
    }
    if !b.iter().all(|v| v.is_finite()) {
        return NO_CLIP;
    }
    if a == NO_CLIP {
        b
    } else {
        [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])]
    }
}

#[inline]
fn bounds_intersect_damage(bounds: [f32; 4], rects: &[[u32; 4]]) -> bool {
    if !bounds.iter().all(|v| v.is_finite()) {
        return true;
    }
    if !(bounds[2] > bounds[0] && bounds[3] > bounds[1]) {
        return false;
    }
    rects.iter().any(|&[rx, ry, rw, rh]| {
        rw > 0
            && rh > 0
            && bounds[0] < rx.saturating_add(rw) as f32 + 1.0
            && bounds[2] > rx as f32 - 1.0
            && bounds[1] < ry.saturating_add(rh) as f32 + 1.0
            && bounds[3] > ry as f32 - 1.0
    })
}

/// Conservative screen-space composite bounds `[x0, y0, x1, y1]` of an offscreen layer (including
/// `GROW_FLAT`, blur, motion-blur, drop-shadow, forward transform, and inline clips), or `None` on
/// non-finite input (fail closed).
fn offscreen_composite_bounds(l: &Layer, rect: [f32; 4], parent_clip: [f32; 4]) -> Option<[f32; 4]> {
    if !rect.iter().all(|v| v.is_finite()) || !l.clip.iter().all(|v| v.is_finite()) {
        return None;
    }
    let grow = shader_consts::GROW_FLAT;
    let blur_pad = if l.blur.is_finite() && l.blur > 0.0 {
        (3.0 * l.blur).ceil()
    } else {
        0.0
    };
    let (rx, ry) = (l.motion_blur_reach[0].max(0.0), l.motion_blur_reach[1].max(0.0));
    let [dsl, dst, dsr, dsb] = l.drop_shadow_reach.map(|v| v.max(0.0));
    let raw = [
        rect[0] - grow - blur_pad - rx - dsl,
        rect[1] - grow - blur_pad - ry - dst,
        rect[0] + rect[2] + grow + blur_pad + rx + dsr,
        rect[1] + rect[3] + grow + blur_pad + ry + dsb,
    ];
    let turned = match l.turn {
        Some(lt) => {
            let tb = lt.forward_bounds(raw);
            [tb[0] - rx - dsl, tb[1] - ry - dst, tb[2] + rx + dsr, tb[3] + ry + dsb]
        }
        None => raw,
    };
    if !turned.iter().all(|v| v.is_finite()) {
        return None;
    }
    let eff_clip = intersect_clip_f32(parent_clip, l.clip);
    if eff_clip == NO_CLIP {
        return Some(turned);
    }
    if !(eff_clip[2] > eff_clip[0] && eff_clip[3] > eff_clip[1]) {
        return Some([0.0; 4]);
    }
    let clipped = [
        turned[0].max(eff_clip[0] - 1.0),
        turned[1].max(eff_clip[1] - 1.0),
        turned[2].min(eff_clip[2] + 1.0),
        turned[3].min(eff_clip[3] + 1.0),
    ];
    Some(if clipped[2] <= clipped[0] || clipped[3] <= clipped[1] {
        [0.0; 4]
    } else {
        clipped
    })
}

/// Returns `true` when an active blur-atlas page runs Pass 0 capture (including a delayed-only
/// cohort clear with empty `tiles` and non-empty `cohort_layout`) or a Direct/Reduced blur pass.
/// Mirrors `blur_atlas/encode.rs`.
#[inline]
fn blur_atlas_page_needs_encode(
    has_tiles: bool,
    has_cohorts: bool,
    capture_mode: PageCaptureMode,
    skip_blur: bool,
    direct_count: u32,
    reduced_count: u32,
) -> bool {
    (has_tiles || has_cohorts)
        && (capture_mode != PageCaptureMode::Skip
            || (!skip_blur && (direct_count > 0 || reduced_count > 0)))
}

/// Fast zero-allocation pre-check returning `true` only when at least one offscreen `Render`
/// target, `Tiled` tile, `ScrollFadeBlur` strip, or active blur-atlas page requires encoding.
fn has_dirty_offscreen_work(
    dispositions: &[Disposition],
    render_dirty: impl Fn(usize) -> bool,
    tiled_dirty: impl Fn(usize) -> bool,
    sfb_dirty: impl Fn(usize) -> bool,
    blur_atlas_dirty: bool,
) -> bool {
    if blur_atlas_dirty {
        return true;
    }
    for (i, &disposition) in dispositions.iter().enumerate() {
        let dirty = match disposition {
            Disposition::Skip
            | Disposition::Inline
            | Disposition::InlineCutout(_)
            | Disposition::Cached { .. }
            | Disposition::BlurAtlas { .. } => false,
            Disposition::Render { .. } => render_dirty(i),
            Disposition::Tiled { .. } => tiled_dirty(i),
            Disposition::ScrollFadeBlur { .. } => sfb_dirty(i),
        };
        if dirty {
            return true;
        }
    }
    false
}

/// Returns `true` when `fx` has any offscreen target, tile, strip, or blur-atlas page to encode.
pub(super) fn layers_have_dirty_offscreen_work(fx: &Layers) -> bool {
    let blur_atlas_dirty = fx.blur_atlas.active_pages().iter().any(|page| {
        blur_atlas_page_needs_encode(
            !page.tiles.is_empty(),
            !page.cohort_layout.is_empty(),
            page.capture_mode,
            page.skip_blur,
            page.direct_count,
            page.reduced_count,
        )
    });
    let len = fx.plan.len().min(fx.planner.dispositions.len());
    has_dirty_offscreen_work(
        &fx.planner.dispositions[..len],
        |i| fx.targets.get(i).and_then(Option::as_ref).is_some_and(|t| !t.skip_render),
        |i| fx.tiled.get(i).is_some_and(|al| al.tiles.iter().any(|t| t.needs_render)),
        |i| {
            fx.scroll_fade_blur
                .get(i)
                .is_some_and(|a| a.strips.iter().flatten().any(|st| !st.skip_render))
        },
        blur_atlas_dirty,
    )
}

/// Computes offscreen isolation depth across both `Render`/`Tiled`/`ScrollFadeBlur` targets and
/// `BlurAtlas` pages so post-order encoding (`max_depth -> 0`) has zero dependency cycles.
pub(super) fn compute_node_depths(fx: &Layers) -> (SmallVec<u16, 64>, u16) {
    let mut node_depth: SmallVec<u16, 64> = SmallVec::with_capacity(fx.plan.len());
    let mut max_depth = 0u16;
    for (i, l) in fx.plan.iter().enumerate() {
        let mut d = match l.parent {
            Some(p) => {
                let pd = node_depth[p];
                let p_off = matches!(
                    fx.planner.dispositions.get(p),
                    Some(
                        Disposition::Render { .. }
                            | Disposition::Cached { .. }
                            | Disposition::Tiled { .. }
                            | Disposition::ScrollFadeBlur { .. }
                            | Disposition::BlurAtlas { .. }
                    )
                );
                pd.saturating_add(u16::from(p_off))
            }
            None => 0,
        };
        if matches!(fx.planner.dispositions.get(i), Some(Disposition::BlurAtlas { .. }))
            && let Some((page_idx, _)) = fx.blur_atlas.lookup(i)
            && let Some(page) = fx.blur_atlas.active_pages().get(page_idx)
        {
            d = d.max(page.depth);
        }
        node_depth.push(d);
        max_depth = max_depth.max(d);
    }
    for page in fx.blur_atlas.active_pages() {
        max_depth = max_depth.max(page.depth);
    }
    (node_depth, max_depth)
}

#[derive(Clone, Copy, Default)]
enum EncodeAncestor {
    MainPass([f32; 4]),
    OffscreenEncoding,
    #[default]
    OffscreenSkipped,
}

/// Computes which layers in `plan` (preorder DFS: `parent < child`) must encode on a partial-damage
/// frame covering `damage_rects`, skipping disjoint uncached `Render` / `ScrollFadeBlur` layers
/// while preserving nested parent-child and cached-layer dependencies.
pub(super) fn layer_encode_mask(
    plan: &[Layer],
    dispositions: &[Disposition],
    target_will_encode: impl Fn(usize) -> bool,
    sfb_strips: impl Fn(usize) -> Option<([Option<[f32; 4]>; 4], bool)>,
    damage_rects: &[[u32; 4]],
) -> SmallVec<bool, 64> {
    let mut encode: SmallVec<bool, 64> = SmallVec::with_capacity(plan.len());
    let mut ancestor_out: SmallVec<EncodeAncestor, 64> = SmallVec::with_capacity(plan.len());
    let clip_pass = |state: EncodeAncestor, clip: [f32; 4]| match state {
        EncodeAncestor::MainPass(pc) => EncodeAncestor::MainPass(intersect_clip_f32(pc, clip)),
        other => other,
    };
    for (i, l) in plan.iter().enumerate() {
        let parent_state = l.parent.map_or(EncodeAncestor::MainPass(NO_CLIP), |p| ancestor_out[p]);
        let (enc, out) = match dispositions.get(i).copied().unwrap_or(Disposition::Skip) {
            Disposition::Skip | Disposition::Cached { .. } | Disposition::InlineCutout(_) => {
                (false, EncodeAncestor::OffscreenSkipped)
            }
            Disposition::Inline => (false, clip_pass(parent_state, l.clip)),
            Disposition::BlurAtlas { .. } => (true, EncodeAncestor::OffscreenEncoding),
            Disposition::Tiled { .. } => (
                true,
                if target_will_encode(i) {
                    EncodeAncestor::OffscreenEncoding
                } else {
                    EncodeAncestor::OffscreenSkipped
                },
            ),
            Disposition::Render { rect, cache } => {
                let needed = cache.is_some()
                    || match parent_state {
                        EncodeAncestor::OffscreenEncoding => true,
                        EncodeAncestor::OffscreenSkipped => false,
                        EncodeAncestor::MainPass(pc) => offscreen_composite_bounds(l, rect, pc)
                            .is_none_or(|b| bounds_intersect_damage(b, damage_rects)),
                    };
                let out = if needed && target_will_encode(i) {
                    EncodeAncestor::OffscreenEncoding
                } else {
                    EncodeAncestor::OffscreenSkipped
                };
                (needed, out)
            }
            Disposition::ScrollFadeBlur { .. } => match sfb_strips(i) {
                None => (false, clip_pass(parent_state, l.clip)),
                Some((strips, any_non_skipped)) => {
                    let needed = match parent_state {
                        EncodeAncestor::OffscreenEncoding => any_non_skipped,
                        EncodeAncestor::OffscreenSkipped => false,
                        EncodeAncestor::MainPass(pc) => {
                            any_non_skipped
                                && strips.iter().flatten().any(|&vr| {
                                    offscreen_composite_bounds(
                                        l,
                                        [vr[0], vr[1], vr[2] - vr[0], vr[3] - vr[1]],
                                        pc,
                                    )
                                    .is_none_or(|b| bounds_intersect_damage(b, damage_rects))
                                })
                        }
                    };
                    let out = if needed {
                        EncodeAncestor::OffscreenEncoding
                    } else {
                        clip_pass(parent_state, l.clip)
                    };
                    (needed, out)
                }
            },
        };
        encode.push(enc);
        ancestor_out.push(out);
    }
    encode
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layers::cutout::InlineCutout;

    fn make_layer(begin: u32, end: u32, parent: Option<usize>) -> Layer {
        Layer {
            begin,
            end,
            parent,
            edges: [0.0; 4],
            vis: [0.0; 4],
            clip: NO_CLIP,
            limit: NO_CLIP,
            fade: [0; 4],
            opacity: 1.0,
            blend: Blend::SourceOver,
            blend_mode: BlendMode::Normal,
            isolated: false,
            blur: 0.0,
            blur_atlas: false,
            shader: None,
            mask: None,
            motion_blur: None,
            motion_blur_reach: [0.0; 2],
            scroll_fade_blur: None,
            drop_shadow: None,
            drop_shadow_reach: [0.0; 4],
            fade_stops: None,
            support: 0.0,
            cache: None,
            cached_hit: false,
            planned: Planned::Inline,
            turn: None,
            free: false,
            hw_bilinear: false,
            frame: [0.0; 4],
            hole: [0.0; 4],
            inline_cutout: InlineCutout::None,
        }
    }

    #[test]
    fn layer_encode_mask_inline_and_spilled_plans_match_expected() {
        for (count, expect_spilled) in [(64usize, false), (80usize, true)] {
            let mut plan = Vec::with_capacity(count);
            let mut dispositions = Vec::with_capacity(count);
            // Index 0: overlapping parent; index 1: disjoint child forced on by parent 0.
            plan.push(make_layer(0, 3, None));
            dispositions.push(Disposition::Render { rect: [0.0, 0.0, 40.0, 40.0], cache: None });
            plan.push(make_layer(1, 2, Some(0)));
            dispositions
                .push(Disposition::Render { rect: [900.0, 900.0, 20.0, 20.0], cache: None });
            for i in 2..count {
                let b = (i * 4) as u32;
                plan.push(make_layer(b, b + 1, None));
                let disp = if i + 1 == count {
                    Disposition::Render { rect: [10.0, 10.0, 20.0, 20.0], cache: None }
                } else {
                    Disposition::Render { rect: [500.0, 500.0, 20.0, 20.0], cache: None }
                };
                dispositions.push(disp);
            }
            let mask = layer_encode_mask(&plan, &dispositions, |_| true, |_| None, &[[5, 5, 10, 10]]);
            assert_eq!(mask.len(), count);
            assert_eq!(mask.spilled(), expect_spilled);
            assert!(mask[0] && mask[1] && mask[count - 1]);
            assert!(mask[2..count - 1].iter().all(|&m| !m));
        }
    }

    #[test]
    fn has_dirty_offscreen_work_covers_inline_spilled_cached_and_blur_atlas() {
        let r = [0.0, 0.0, 10.0, 10.0];
        let cycle = [
            Disposition::Skip,
            Disposition::Inline,
            Disposition::InlineCutout(0),
            Disposition::Cached { rect: r, cache: Some((1, 2)) },
            Disposition::BlurAtlas { rect: r },
            Disposition::Render { rect: r, cache: None },
            Disposition::Tiled { rect: r },
            Disposition::ScrollFadeBlur { rect: r },
        ];
        assert!(!has_dirty_offscreen_work(&[], |_| true, |_| true, |_| true, false));
        assert!(has_dirty_offscreen_work(&[], |_| false, |_| false, |_| false, true));

        for count in [64usize, 80usize] {
            let disps: Vec<_> = cycle.iter().copied().cycle().take(count).collect();
            assert!(!has_dirty_offscreen_work(&disps, |_| false, |_| false, |_| false, false));
            // Dirty predicates on non-encoded variants (Skip/Inline/InlineCutout/Cached/BlurAtlas) stay false.
            let is_non_encoded = |i: usize| i % cycle.len() < 5;
            assert!(!has_dirty_offscreen_work(
                &disps,
                is_non_encoded,
                is_non_encoded,
                is_non_encoded,
                false,
            ));
            let base = count - cycle.len();
            assert!(has_dirty_offscreen_work(&disps, |i| i == base + 5, |_| false, |_| false, false));
            assert!(has_dirty_offscreen_work(&disps, |_| false, |i| i == base + 6, |_| false, false));
            assert!(has_dirty_offscreen_work(&disps, |_| false, |_| false, |i| i == base + 7, false));
        }

        // Empty page never encodes; cached page with skipped blur stays clean.
        assert!(!blur_atlas_page_needs_encode(false, false, PageCaptureMode::Full, false, 4, 2));
        assert!(!blur_atlas_page_needs_encode(true, false, PageCaptureMode::Skip, true, 4, 2));
        assert!(!blur_atlas_page_needs_encode(true, false, PageCaptureMode::Skip, false, 0, 0));
        // Dirty capture or Direct/Reduced blur triggers encoding.
        assert!(blur_atlas_page_needs_encode(true, false, PageCaptureMode::Incremental, true, 0, 0));
        assert!(blur_atlas_page_needs_encode(true, false, PageCaptureMode::Skip, false, 1, 0));
        assert!(blur_atlas_page_needs_encode(true, false, PageCaptureMode::Skip, false, 0, 1));
        // Delayed-only cohort clear (`tiles.is_empty() && !cohort_layout.is_empty()`) stays dirty.
        let delayed_clear =
            blur_atlas_page_needs_encode(false, true, PageCaptureMode::Full, true, 0, 0);
        assert!(delayed_clear);
        assert!(has_dirty_offscreen_work(&[], |_| false, |_| false, |_| false, delayed_clear));
        assert!(!blur_atlas_page_needs_encode(false, true, PageCaptureMode::Skip, true, 0, 0));
    }
}
