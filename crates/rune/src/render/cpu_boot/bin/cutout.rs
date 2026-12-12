//! Detection of inline single-leaf circular cutout scopes for `cpu_boot`.
//!
//! Mirrors `rune-render`'s `layers::cutout::detect_inline_cutouts`: when a cutout layer (and up to
//! [`MAX_INLINE_CUTOUT_HOLES`] nested cutout layers) wraps a single leaf `Kind::Rect` or
//! `Kind::Image` with no children or other layer modifiers, `cpu_boot` draws it inline without
//! allocating or clearing a scratch `Rgba16Float` tile (`Show::InlineCutout`).

use super::{Layer, Show};
use crate::render::{Instance, Kind, NO_CLIP};

/// Maximum nested circular cutouts folded into one inline leaf draw (matches GPU fast path).
const MAX_INLINE_CUTOUT_HOLES: usize = 4;

/// One resolved inline leaf cutout spec stored on [`super::Bins::inline_cutouts`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::render::cpu_boot) struct InlineCutoutSpec {
    /// Index of the single leaf `Kind::Rect` or `Kind::Image` instance to draw.
    pub leaf: u32,
    /// Number of active circular holes (`1..=MAX_INLINE_CUTOUT_HOLES`).
    pub hole_count: u8,
    /// Circular cutout holes `[cx, cy, r_in, r_out]` in window device pixels.
    pub holes: [[f32; 4]; MAX_INLINE_CUTOUT_HOLES],
}

#[inline]
fn layer_is_plain_cutout(l: &Layer, begin: &Instance) -> bool {
    l.show == Show::Render
        && l.hole[3] > 0.0
        && l.hole.iter().all(|v| v.is_finite())
        && l.cache.is_none()
        && l.cache_ref.is_none()
        && !l.additive
        && l.blend_mode.is_normal()
        && !begin.layer_isolated()
        && l.turn.is_none()
        && begin.fill[3].clamp(0.0, 1.0) == 1.0
        && begin.layer_fade_stops().is_none()
}

/// Promotes eligible single-leaf circular cutout scopes in `layers` from `Show::Render` to
/// `Show::InlineCutout(slot)`, marking any absorbed inner cutout layers `Show::Hidden`.
pub(super) fn detect_inline_cutouts(
    instances: &[Instance],
    layers: &mut [Layer],
    out: &mut Vec<InlineCutoutSpec>,
) {
    out.clear();
    let len = layers.len();
    // Track open ancestor scopes `(end, additive)` as we walk layers in ascending `begin` order.
    let mut open: Vec<(u32, bool)> = Vec::new();
    for index in 0..len {
        let begin_idx = layers[index].begin;
        while open.last().is_some_and(|&(end, _)| end < begin_idx) {
            open.pop();
        }
        let parent_additive = open.last().is_some_and(|&(_, add)| add);
        let l = layers[index];
        open.push((l.end, l.additive));
        if parent_additive {
            continue;
        }
        let Some(begin_inst) = instances.get(l.begin as usize) else {
            continue;
        };
        if !layer_is_plain_cutout(&l, begin_inst) || l.end <= l.begin + 1 {
            continue;
        }
        let mut holes = [[0.0f32; 4]; MAX_INLINE_CUTOUT_HOLES];
        let mut hole_count = 0usize;
        let mut cur = index;
        let mut matched_leaf: Option<u32> = None;
        loop {
            holes[hole_count] = layers[cur].hole;
            hole_count += 1;
            let cur_begin = layers[cur].begin;
            let cur_end = layers[cur].end;
            if cur_end == cur_begin + 2 {
                let leaf_idx = cur_begin + 1;
                if matches!(
                    instances.get(leaf_idx as usize).and_then(Instance::kind),
                    Some(Kind::Rect | Kind::Image)
                ) {
                    matched_leaf = Some(leaf_idx);
                }
                break;
            }
            if hole_count >= MAX_INLINE_CUTOUT_HOLES {
                break;
            }
            let next = cur + 1;
            if next >= len {
                break;
            }
            let nl = layers[next];
            let Some(next_inst) = instances.get(nl.begin as usize) else {
                break;
            };
            if nl.begin == cur_begin + 1
                && nl.end == cur_end - 1
                && next_inst.clip == NO_CLIP
                && next_inst.fade == [0; 4]
                && layer_is_plain_cutout(&nl, next_inst)
            {
                cur = next;
                continue;
            }
            break;
        }
        if let Some(leaf) = matched_leaf {
            let slot = out.len() as u32;
            out.push(InlineCutoutSpec {
                leaf,
                hole_count: hole_count as u8,
                holes,
            });
            layers[index].show = Show::InlineCutout(slot);
            for child in &mut layers[(index + 1)..=cur] {
                child.show = Show::Hidden;
            }
        }
    }
}

/// Counts `(isolated_render_layers, inline_cutout_layers)` in `layers`.
#[inline]
pub(in crate::render::cpu_boot) fn layer_counts(layers: &[Layer]) -> (usize, usize) {
    let mut isolated = 0usize;
    let mut inline_cutouts = 0usize;
    for l in layers {
        match l.show {
            Show::Render => isolated += 1,
            Show::InlineCutout(_) => inline_cutouts += 1,
            Show::Hidden | Show::Flat => {}
        }
    }
    (isolated, inline_cutouts)
}