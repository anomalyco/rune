//! Viewport-visible instance digest and dirty-image overlap checks for [`super::Presented`],
//! allowing purely off-screen clipped overscan hydration (such as `virtual_fill`) to settle
//! without acquiring a new swapchain drawable while failing closed on any visible change.

use crate::runtime::RuntimeCore;

use super::{DIGEST_K0, DIGEST_K1, DIGEST_K2, finish_digest, mix_digest_chunk};

/// Returns `(visible_count, digest)` hashing only viewport-visible (unclipped) instances in
/// `0..w × 0..h`, so clipped off-screen `virtual_fill` overscan rows do not perturb the digest
/// while any visible quad, scrollbar thumb, or viewport-overlapping layer change invalidates it.
pub(super) fn visible_instances_digest(
    instances: &[crate::render::Instance],
    w: u32,
    h: u32,
) -> (usize, [u64; 2]) {
    let (wi, hi, wf, hf) = (w as i32, h as i32, w as f32, h as f32);
    let (mut h0, mut h1, mut count) = (DIGEST_K1, DIGEST_K0, 0usize);
    let mut layer_vis = [false; 16];
    let mut depth = 0usize;
    let hash_inst = |h0: &mut u64, h1: &mut u64, inst: &crate::render::Instance| {
        let (chunks, _) = bytemuck::bytes_of(inst).as_chunks::<16>();
        for chunk in chunks {
            mix_digest_chunk(h0, h1, chunk);
        }
    };
    for inst in instances {
        let visible = match inst.kind() {
            Some(crate::render::Kind::Layer) => {
                let b = inst.layer_bounds();
                let parent = depth == 0 || layer_vis[(depth - 1).min(15)];
                let vis = parent
                    && b[2] > b[0]
                    && b[3] > b[1]
                    && b[2] > 0.0
                    && b[3] > 0.0
                    && b[0] < wf
                    && b[1] < hf;
                if depth < 16 {
                    layer_vis[depth] = vis;
                }
                depth += 1;
                vis
            }
            Some(crate::render::Kind::LayerEnd) => {
                depth = depth.saturating_sub(1);
                depth >= 16 || layer_vis[depth]
            }
            Some(crate::render::Kind::Effect | crate::render::Kind::BackdropBlur) => {
                if depth > 0 {
                    depth > 16 || layer_vis[depth - 1]
                } else {
                    let (x0, y0, x1, y1) = inst.layer_bounds_non_scope();
                    x1 > x0 && y1 > y0 && x1 > 0.0 && y1 > 0.0 && x0 < wf && y0 < hf
                }
            }
            _ => {
                if depth > 0 {
                    depth > 16 || layer_vis[depth - 1]
                } else {
                    inst.pixel_bounds(wi, hi) != [0; 4]
                }
            }
        };
        if visible {
            hash_inst(&mut h0, &mut h1, inst);
            count += 1;
        }
    }
    h0 ^= (count as u64).wrapping_mul(DIGEST_K0);
    h1 ^= (count as u64).wrapping_mul(DIGEST_K2);
    (count, finish_digest(h0, h1))
}

/// Returns `true` iff no viewport-visible `KIND_IMAGE` instance samples a dirty, resized, or
/// full-upload image page, failing closed on any overlap or unknown page state.
pub(super) fn no_visible_dirty_image(rt: &RuntimeCore, w: u32, h: u32) -> bool {
    let (wi, hi, wf, hf) = (w as i32, h as i32, w as f32, h as f32);
    let mut layer_vis = [false; 16];
    let mut depth = 0usize;
    for inst in &rt.instances {
        match inst.kind() {
            Some(crate::render::Kind::Layer) => {
                let b = inst.layer_bounds();
                let parent = depth == 0 || layer_vis[(depth - 1).min(15)];
                let vis = parent
                    && b[2] > b[0]
                    && b[3] > b[1]
                    && b[2] > 0.0
                    && b[3] > 0.0
                    && b[0] < wf
                    && b[1] < hf;
                if depth < 16 {
                    layer_vis[depth] = vis;
                }
                depth += 1;
            }
            Some(crate::render::Kind::LayerEnd) => {
                depth = depth.saturating_sub(1);
            }
            Some(crate::render::Kind::Image) => {
                let visible = if depth > 0 {
                    depth > 16 || layer_vis[depth - 1]
                } else {
                    inst.pixel_bounds(wi, hi) != [0; 4]
                };
                if !visible {
                    continue;
                }
                let page_f = inst.params[0];
                if !page_f.is_finite() || page_f < 0.0 || page_f.fract() != 0.0 {
                    return false;
                }
                if rt.images.rect_is_dirty(page_f as usize, inst.uv) {
                    return false;
                }
            }
            _ => {}
        }
    }
    true
}