//! Backdrop-blur filter-table and clip-visibility preflight helpers for GPU pose arming and
//! pose-only draw encoding.

use std::ops::Range;

use crate::{Instance, Kind, Renderer};

/// Returns `true` if any `Kind::BackdropBlur` marker lacks matching finite filter metadata in
/// `backdrop_filters` (including when direct callers pass `&[]`), preventing silent filter loss.
#[doc(hidden)]
pub fn slices_missing_backdrop_filters(
    prefix: &[Instance],
    retained: &[Instance],
    suffix: &[Instance],
    backdrop_filters: &[crate::BackdropFilterDraw],
) -> bool {
    let retained_base = prefix.len();
    let suffix_base = retained_base.saturating_add(retained.len());
    let missing = |slot: usize, inst: &Instance| {
        if inst.kind() != Some(Kind::BackdropBlur) {
            return false;
        }
        let Ok(at) = u32::try_from(slot) else {
            return true;
        };
        backdrop_filters
            .iter()
            .find(|f| f.instance == at)
            .is_none_or(|f| !f.matrix.is_finite())
    };
    prefix.iter().enumerate().any(|(i, inst)| missing(i, inst))
        || retained
            .iter()
            .enumerate()
            .any(|(i, inst)| missing(retained_base.saturating_add(i), inst))
        || suffix
            .iter()
            .enumerate()
            .any(|(i, inst)| missing(suffix_base.saturating_add(i), inst))
}

/// Returns `true` when `inst` has a finite, non-empty intersection with its `clip` and `pass_size`.
#[inline]
#[doc(hidden)]
pub fn backdrop_blur_visible_in_pass(
    inst: &Instance,
    origin: [f32; 2],
    pass_size: [u32; 2],
) -> bool {
    if pass_size[0] == 0
        || pass_size[1] == 0
        || !origin.iter().all(|v| v.is_finite())
        || !inst.rect.iter().all(|v| v.is_finite())
        || !inst.clip.iter().all(|v| v.is_finite())
    {
        return false;
    }
    let (r, c) = (inst.rect, inst.clip);
    let (rx0, ry0) = (r[0].max(c[0]), r[1].max(c[1]));
    let (rx1, ry1) = ((r[0] + r[2]).min(c[2]), (r[1] + r[3]).min(c[3]));
    if !(rx1 > rx0 && ry1 > ry0) {
        return false;
    }
    let edge = |v: f32, o: f32, max: u32| ((v - o).clamp(0.0, max as f32) as u32).min(max);
    edge(rx1.ceil(), origin[0], pass_size[0]) > edge(rx0.floor(), origin[0], pass_size[0])
        && edge(ry1.ceil(), origin[1], pass_size[1]) > edge(ry0.floor(), origin[1], pass_size[1])
}

/// Returns `true` if any `Kind::BackdropBlur` in `prefix` or `suffix` is fully clipped against
/// `pass_size`, so pose arming fails closed before touching side tables or GPU uniform buffers.
#[doc(hidden)]
pub fn slices_have_clipped_backdrop_blur(
    prefix: &[Instance],
    suffix: &[Instance],
    pass_size: [u32; 2],
) -> bool {
    prefix.iter().chain(suffix).any(|inst| {
        inst.kind() == Some(Kind::BackdropBlur)
            && !backdrop_blur_visible_in_pass(inst, [0.0, 0.0], pass_size)
    })
}

impl Renderer {
    /// Preflights that all root-pass `Kind::BackdropBlur` records are visible, unoccluded, inside
    /// `prefix` / `suffix`, and backed by a bound backdrop texture so encoding advances the pyramid
    /// before writing `proj_buf` or opening the render pass.
    pub(super) fn pose_blur_records_encodable(
        &self,
        prefix: &Range<u32>,
        suffix: &Range<u32>,
        origin: [f32; 2],
        pass_size: [u32; 2],
    ) -> bool {
        if pass_size[0] == 0
            || pass_size[1] == 0
            || !self.backdrops.iter().any(|b| b.format == self.format)
            || !self
                .backdrop_blur
                .as_deref()
                .is_some_and(|b| b.has_backdrop_binding(self.format))
        {
            return false;
        }
        let mut any_visible = false;
        for &(at, ref inst) in &self.effects {
            if inst.kind() != Some(Kind::BackdropBlur) {
                continue;
            }
            if !self.has_backdrop_blur_at(at)
                || !(prefix.contains(&at) || suffix.contains(&at))
                || self.root_blur_occluded(at, true)
                || !backdrop_blur_visible_in_pass(inst, origin, pass_size)
            {
                return false;
            }
            any_visible = true;
        }
        any_visible
    }
}
