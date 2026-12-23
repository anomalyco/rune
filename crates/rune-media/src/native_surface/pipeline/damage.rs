//! Per-surface `(revision, painter_order, enclosing_layer, geometry)` tracking and screen-space
//! dirty-rectangle mapping for [`super::SurfaceRenderer`].

use super::super::{
    ByteFrameDelta, ColorInfo, Format, Frame, ImageFilter, Orient, SurfaceDraw, SurfaceFit,
    SurfacePlace,
};
use super::byte_ring::clamp_dirty_rect;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SurfaceGeomStamp {
    pub(super) place: SurfacePlace,
    pub(super) filter: ImageFilter,
    pub(super) fit: SurfaceFit,
    pub(super) rect: [u32; 4],
    pub(super) radii: [u32; 4],
    pub(super) clip: [u32; 4],
    pub(super) fade: [u32; 4],
    pub(super) opacity: u32,
    pub(super) upright_size: [u32; 2],
    pub(super) crop_bits: [u32; 4],
    pub(super) orient: Orient,
    pub(super) mirrored: bool,
    pub(super) format_tag: u8,
    pub(super) color: ColorInfo,
    pub(super) hdr_peak_bits: u32,
    pub(super) punch: bool,
    pub(super) skip: bool,
}

#[derive(Clone)]
pub(super) struct TrackedSurfaceDraw {
    pub(super) key: usize,
    pub(super) draw_index: usize,
    pub(super) before_instance: u32,
    pub(super) enclosing_scope: u64,
    pub(super) in_plain_scope: bool,
    pub(super) revision: u64,
    pub(super) frame_id: u64,
    pub(super) geom: SurfaceGeomStamp,
    pub(super) rect: [f32; 4],
    pub(super) clip: [f32; 4],
    pub(super) image_rect: [f32; 4],
    pub(super) coded_size: [u32; 2],
    pub(super) biplanar: bool,
    pub(super) is_full_crop: bool,
    pub(super) exact: bool,
    pub(super) screen_bounds: Option<[u32; 4]>,
    pub(super) byte_delta: Option<ByteFrameDelta>,
}

impl TrackedSurfaceDraw {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn from_prepared(
        key: usize,
        draw_index: usize,
        d: &SurfaceDraw,
        f: &Frame,
        revision: u64,
        mirrored: bool,
        punch: bool,
        skip: bool,
        image_rect: [f32; 4],
        exact: bool,
        viewport: (u32, u32),
        byte_delta: Option<ByteFrameDelta>,
    ) -> Self {
        let display = f.meta.display;
        let upright = display.display_size();
        let crop = display.crop();
        let crop_px = display.crop_pixel_rect();
        let is_full_crop =
            crop.x == 0 && crop.y == 0 && crop.width == f.size[0] && crop.height == f.size[1];
        let format_tag = match f.format {
            Format::Bgra => 0,
            Format::Rgba16Float => 1,
            Format::Nv12Video => 2,
            Format::Nv12Full => 3,
            Format::P010Video => 4,
            Format::P010Full => 5,
        };
        Self {
            key,
            draw_index,
            before_instance: d.before_instance,
            enclosing_scope: 0,
            in_plain_scope: true,
            revision,
            frame_id: f.id,
            geom: SurfaceGeomStamp {
                place: d.place,
                filter: d.filter,
                fit: d.fit,
                rect: d.rect.map(f32::to_bits),
                radii: d.radii.map(f32::to_bits),
                clip: d.clip.map(f32::to_bits),
                fade: d.fade,
                opacity: d.opacity.to_bits(),
                upright_size: upright,
                crop_bits: crop_px.map(f32::to_bits),
                orient: f.orient,
                mirrored,
                format_tag,
                color: f.color,
                hdr_peak_bits: f.hdr_peak_nits.map_or(u32::MAX, f32::to_bits),
                punch,
                skip,
            },
            rect: d.rect,
            clip: d.clip,
            image_rect,
            coded_size: f.size,
            biplanar: f.format.biplanar_bpc().is_some(),
            is_full_crop,
            exact,
            screen_bounds: surface_quad_bounds(
                d.rect[0],
                d.rect[1],
                d.rect[0] + d.rect[2],
                d.rect[1] + d.rect[3],
                d.clip,
                viewport,
            ),
            byte_delta,
        }
    }
}

/// Computes integer device-pixel bounds `[x0, y0, x1, y1]` for `[qx0, qy0, qx1, qy1]` clipped by
/// `clip` (`[cx0, cy0, cx1, cy1]`) inside `viewport`, padded by 1 px for shader edge AA (matching
/// `rune::window::surface::damage::bounds_from_quad`).
#[inline]
pub(super) fn surface_quad_bounds(
    qx0: f32,
    qy0: f32,
    qx1: f32,
    qy1: f32,
    clip: [f32; 4],
    viewport: (u32, u32),
) -> Option<[u32; 4]> {
    if !qx0.is_finite()
        || !qy0.is_finite()
        || !qx1.is_finite()
        || !qy1.is_finite()
        || !clip.iter().all(|v| v.is_finite())
        || qx1 <= qx0
        || qy1 <= qy0
        || viewport.0 == 0
        || viewport.1 == 0
    {
        return None;
    }
    let x0 = (qx0.max(clip[0]) - 1.0).floor().max(0.0);
    let y0 = (qy0.max(clip[1]) - 1.0).floor().max(0.0);
    let x1 = (qx1.min(clip[2]) + 1.0).ceil().min(viewport.0 as f32);
    let y1 = (qy1.min(clip[3]) + 1.0).ceil().min(viewport.1 as f32);
    (x1 > x0 && y1 > y0).then_some([x0 as u32, y0 as u32, x1 as u32, y1 as u32])
}

/// Maps a buffer-space `[dx, dy, dw, dh]` sub-rectangle to screen-space `[x0, y0, x1, y1]` for an
/// upright, unmirrored, uncropped draw (`Orient::UP`), expanding 4:2:0 biplanar (`NV12`/`P010`)
/// rects outward to `2x2` chroma macro-pixels and their bilinear chroma filter support first.
fn map_subrect_to_screen(
    draw: &TrackedSurfaceDraw,
    sub: [u32; 4],
    viewport: (u32, u32),
) -> Option<[u32; 4]> {
    let [fw, fh] = draw.coded_size;
    if fw == 0 || fh == 0 {
        return None;
    }
    let [dx0, dy0, dw, dh] = clamp_dirty_rect(sub, fw, fh, draw.biplanar)?;
    let [ix, iy, iw, ih] = draw.image_rect;
    if !(iw.is_finite() && ih.is_finite() && iw > 0.0 && ih > 0.0) {
        return None;
    }
    // In `video.wgsl`, `u.sampling.x > 0.5` (`draw.exact`) uses integer `textureLoad(plane0, texel)`
    // and `textureLoad(plane1, texel / 2)` with zero bilinear interpolation across neighbors.
    let (sx0, sy0, sx1, sy1) = if draw.exact {
        (
            ix + dx0 as f32,
            iy + dy0 as f32,
            ix + (dx0 + dw) as f32,
            iy + (dy0 + dh) as f32,
        )
    } else {
        // Cover bilinear filter support (±0.5 luma texel for single-plane; ±0.5 chroma texel ==
        // ±1.0 luma texel for 4:2:0 NV12/P010 under Linear) plus `video.wgsl` downscale
        // supersampling (±0.5 screen px).
        let texel_pad = if draw.biplanar && draw.geom.filter == ImageFilter::Linear {
            1.0
        } else {
            0.5
        };
        let scale_x = iw / (fw as f32);
        let scale_y = ih / (fh as f32);
        (
            ix + (dx0 as f32 - texel_pad) * scale_x - 0.5,
            iy + (dy0 as f32 - texel_pad) * scale_y - 0.5,
            ix + ((dx0 + dw) as f32 + texel_pad) * scale_x + 0.5,
            iy + ((dy0 + dh) as f32 + texel_pad) * scale_y + 0.5,
        )
    };
    let rx0 = draw.rect[0];
    let ry0 = draw.rect[1];
    let rx1 = rx0 + draw.rect[2];
    let ry1 = ry0 + draw.rect[3];
    surface_quad_bounds(
        sx0.max(rx0),
        sy0.max(ry0),
        sx1.min(rx1),
        sy1.min(ry1),
        draw.clip,
        viewport,
    )
}

#[derive(Default)]
pub(super) struct SurfaceDamageTracker {
    committed: Vec<TrackedSurfaceDraw>,
    latest: Vec<TrackedSurfaceDraw>,
    committed_mode: Option<(bool, u32, (u32, u32))>,
    latest_mode: Option<(bool, u32, (u32, u32))>,
    committed_flag: AtomicBool,
    active_rects: Vec<[u32; 4]>,
    removed_rects: Vec<[u32; 4]>,
    active_bounds: Vec<[i32; 4]>,
    changed_befores: Vec<u32>,
    force_whole: bool,
}

impl SurfaceDamageTracker {
    #[inline]
    pub(super) fn mark_committed(&self) {
        self.committed_flag.store(true, Ordering::Relaxed);
    }

    #[inline]
    pub(super) fn active_rects(&self) -> &[[u32; 4]] {
        &self.active_rects
    }

    #[inline]
    pub(super) fn removed_rects(&self) -> &[[u32; 4]] {
        &self.removed_rects
    }

    #[inline]
    pub(super) fn changed_befores(&self) -> &[u32] {
        &self.changed_befores
    }

    #[inline]
    pub(super) fn force_whole(&self) -> bool {
        self.force_whole
    }

    #[inline]
    pub(super) fn any_draw_overlaps_i32(&self, rects: &[[i32; 4]]) -> bool {
        if self.active_bounds.is_empty() || rects.is_empty() {
            return false;
        }
        self.active_bounds.iter().any(|b| {
            rects
                .iter()
                .any(|r| b[0] < r[2] && r[0] < b[2] && b[1] < r[3] && r[1] < b[3])
        })
    }

    /// Updates per-frame surface damage against the last submitted baseline, returning `true`
    /// when zero surface draws changed or were added/removed on this `prepare`.
    pub(super) fn update(
        &mut self,
        next_draws: Vec<TrackedSurfaceDraw>,
        srgb_blend: bool,
        edr_headroom: f32,
        viewport: (u32, u32),
    ) -> bool {
        if std::mem::replace(self.committed_flag.get_mut(), false) {
            self.committed.clear();
            self.committed.extend(self.latest.iter().cloned());
            self.committed_mode = self.latest_mode;
        }
        let mode = (srgb_blend, edr_headroom.to_bits(), viewport);
        self.latest = next_draws;
        self.latest_mode = Some(mode);
        self.recompute()
    }

    /// Attaches enclosing `Kind::Layer` stack signatures `(scope_sig, in_plain_scope)` computed by
    /// `rune-render` for each prepared surface draw, recomputing damage if any scope changed.
    pub(super) fn sync_enclosing_scopes(&mut self, scopes: &[(u64, bool)]) -> bool {
        let mut changed = false;
        for (draw, &(sig, plain)) in self.latest.iter_mut().zip(scopes) {
            if draw.enclosing_scope != sig || draw.in_plain_scope != plain {
                draw.enclosing_scope = sig;
                draw.in_plain_scope = plain;
                changed = true;
            }
        }
        if changed {
            self.recompute()
        } else {
            self.changed_befores.is_empty() && !self.force_whole
        }
    }

    fn recompute(&mut self) -> bool {
        let Some(mode) = self.latest_mode else {
            return true;
        };
        let viewport = mode.2;
        self.active_rects.clear();
        self.removed_rects.clear();
        self.active_bounds.clear();
        self.changed_befores.clear();

        for curr in &self.latest {
            if let Some([x0, y0, x1, y1]) = curr.screen_bounds {
                self.active_bounds
                    .push([x0 as i32, y0 as i32, x1 as i32, y1 as i32]);
            }
        }

        let mode_changed = self.committed_mode.is_some_and(|m| m != mode)
            && (!self.committed.is_empty() || !self.latest.is_empty());
        let any_punched_windows = cfg!(target_os = "windows")
            && (self.latest.iter().any(|d| d.geom.punch)
                || self.committed.iter().any(|d| d.geom.punch));
        let mut scope_forces_whole = false;
        if mode_changed {
            for p in &self.committed {
                self.changed_befores.push(p.before_instance);
            }
            for c in &self.latest {
                self.changed_befores.push(c.before_instance);
            }
        }

        let mut matched_prev = vec![false; self.committed.len()];
        for (idx, curr) in self.latest.iter().enumerate() {
            let match_idx = if self
                .committed
                .get(idx)
                .is_some_and(|p| !matched_prev[idx] && p.key == curr.key)
            {
                Some(idx)
            } else {
                self.committed
                    .iter()
                    .enumerate()
                    .position(|(i, p)| !matched_prev[i] && p.key == curr.key)
            };

            let Some(pi) = match_idx else {
                scope_forces_whole |= !curr.in_plain_scope;
                self.changed_befores.push(curr.before_instance);
                if let Some(b) = curr.screen_bounds {
                    self.active_rects.push(b);
                }
                continue;
            };
            matched_prev[pi] = true;
            let prev = &self.committed[pi];

            // Painter-order index, UI `before_instance` anchor, and enclosing `Kind::Layer` scope
            // are all part of a surface draw's composited identity.
            let placement_changed = prev.draw_index != curr.draw_index
                || prev.before_instance != curr.before_instance
                || prev.enclosing_scope != curr.enclosing_scope
                || prev.in_plain_scope != curr.in_plain_scope
                || prev.geom != curr.geom;

            if !placement_changed
                && (prev.revision == curr.revision
                    || (prev.geom.punch && curr.geom.punch)
                    || (prev.geom.skip && curr.geom.skip))
            {
                continue;
            }

            scope_forces_whole |= !prev.in_plain_scope || !curr.in_plain_scope;
            self.changed_befores.push(prev.before_instance);
            self.changed_befores.push(curr.before_instance);

            if placement_changed {
                if let Some(ob) = prev.screen_bounds {
                    self.removed_rects.push(ob);
                }
                if let Some(nb) = curr.screen_bounds {
                    self.active_rects.push(nb);
                }
                continue;
            }

            // Same painter order, enclosing layer, and geometry, new revision: map dirty sub-rects
            // when sequential on an upright uncropped frame.
            let can_subrect = curr.geom.orient == Orient::UP
                && !curr.geom.mirrored
                && curr.is_full_crop
                && curr.byte_delta.as_ref().is_some_and(|d| {
                    d.predecessor_frame_id == Some(prev.frame_id) && d.dirty_rects.is_some()
                });
            if can_subrect {
                let sub_rects = curr
                    .byte_delta
                    .as_ref()
                    .and_then(|d| d.dirty_rects.as_deref())
                    .unwrap_or(&[]);
                for &sub in sub_rects {
                    if let Some(mapped) = map_subrect_to_screen(curr, sub, viewport) {
                        self.active_rects.push(mapped);
                    }
                }
            } else if let Some(nb) = curr.screen_bounds {
                self.active_rects.push(nb);
            }
        }

        for (pi, prev) in self.committed.iter().enumerate() {
            if !matched_prev[pi] {
                scope_forces_whole |= !prev.in_plain_scope;
                self.changed_befores.push(prev.before_instance);
                if let Some(ob) = prev.screen_bounds {
                    self.removed_rects.push(ob);
                }
            }
        }

        self.force_whole = any_punched_windows || mode_changed || scope_forces_whole;
        self.changed_befores.sort_unstable();
        self.changed_befores.dedup();

        !mode_changed && !scope_forces_whole && self.changed_befores.is_empty()
    }
}
