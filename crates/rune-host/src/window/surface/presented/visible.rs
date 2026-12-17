//! Viewport-visible instance digest and dirty-image overlap checks for [`super::Presented`],
//! allowing purely off-screen clipped `virtual_fill` overscan hydration to settle without
//! acquiring a new swapchain drawable while failing closed on any `Kind::Layer` marker or
//! visible change.

use crate::runtime::RuntimeCore;

use super::{DIGEST_K0, DIGEST_K1, DIGEST_K2, finish_digest, mix_digest_chunk};

/// Returns `Some((visible_count, digest))` hashing only viewport-visible (unclipped) instances in
/// `0..w × 0..h`, or `None` (fail closed to full equality) whenever any `Kind::Layer` /
/// `Kind::LayerEnd` marker is present (`Instance::layer_bounds` returns `[0; 4]` for scope markers).
#[doc(hidden)] pub fn visible_instances_digest(
    instances: &[crate::render::Instance],
    w: u32,
    h: u32,
) -> Option<(usize, [u64; 2])> {
    let (wi, hi, wf, hf) = (w as i32, h as i32, w as f32, h as f32);
    let (mut h0, mut h1, mut count) = (DIGEST_K1, DIGEST_K0, 0usize);
    for inst in instances {
        let visible = match inst.kind() {
            Some(crate::render::Kind::Layer | crate::render::Kind::LayerEnd) => return None,
            Some(crate::render::Kind::Effect | crate::render::Kind::BackdropBlur) => {
                let (x0, y0, x1, y1) = inst.layer_bounds_non_scope();
                x1 > x0 && y1 > y0 && x1 > 0.0 && y1 > 0.0 && x0 < wf && y0 < hf
            }
            _ => inst.pixel_bounds(wi, hi) != [0; 4],
        };
        if visible {
            let (chunks, _) = bytemuck::bytes_of(inst).as_chunks::<16>();
            for chunk in chunks {
                mix_digest_chunk(&mut h0, &mut h1, chunk);
            }
            count += 1;
        }
    }
    h0 ^= (count as u64).wrapping_mul(DIGEST_K0);
    h1 ^= (count as u64).wrapping_mul(DIGEST_K2);
    Some((count, finish_digest(h0, h1)))
}

/// Returns `true` iff no `Kind::Layer` marker is present and no viewport-visible `KIND_IMAGE`
/// instance samples a dirty, resized, pending-adopt, or full-upload image page.
#[doc(hidden)] pub fn no_visible_dirty_image(rt: &RuntimeCore, w: u32, h: u32) -> bool {
    let (wi, hi) = (w as i32, h as i32);
    for inst in &rt.instances {
        match inst.kind() {
            Some(crate::render::Kind::Layer | crate::render::Kind::LayerEnd) => return false,
            Some(crate::render::Kind::Image) => {
                if inst.pixel_bounds(wi, hi) == [0; 4] {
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