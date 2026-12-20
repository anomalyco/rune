//! Vertical blue-zone metric extraction and overshoot snapping for light autohinting.

use crate::be::{F2Dot14, round_f32, tags};
use crate::cmap::Cmap;
use crate::glyf::GlyphScratch;
use crate::outline::{BboxSink, OutlineSink, outline_glyph};
use crate::sfnt::FontRef;
use crate::var::has_non_zero_coords;

/// Maximum number of vertical blue zones tracked by [`AutoHintMetrics`].
pub const MAX_BLUE_ZONES: usize = 6;

/// Default PostScript/FreeType `BlueScale` normalized to 1000 units per em (`~39.625 ppem`).
const DEFAULT_BLUE_SCALE_1000: f32 = 0.039_625;
/// Maximum overshoot distance (in pixels) suppressed flat onto a blue zone's reference height.
const OVERSHOOT_CUTOFF_PX: f32 = 0.75;
/// Inward capture tolerance around a blue zone's reference height (in pixels).
const BLUE_FUZZ_PX: f32 = 0.25;
/// Maximum accepted overshoot expressed as a fraction of `units_per_em`.
const MAX_OVERSHOOT_EM_FRAC: f32 = 0.08;

/// Vertical alignment zone (baseline, x-height, cap-height, ascender, or descender).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BlueZone {
    /// Reference (flat) height in unscaled font units.
    pub ref_y: f32,
    /// Overshoot height in unscaled font units (equals `ref_y` when none is recorded).
    pub shoot_y: f32,
    /// Scaled and grid-fitted reference height in pixels.
    pub fitted_ref: f32,
    /// Scaled and grid-fitted overshoot height in pixels (equals `fitted_ref` when suppressed).
    pub fitted_shoot: f32,
    /// `true` for upward-facing zones (x-height, cap-height, ascender); `false` for bottom zones.
    pub top: bool,
    /// `true` when overshoot is actively suppressed flat onto `fitted_ref`.
    pub active: bool,
}

/// Cached per-size blue-zone metrics used by [`crate::HintMode::AutoLight`] and fallback hinting.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AutoHintMetrics {
    zones: [BlueZone; MAX_BLUE_ZONES],
    zone_count: usize,
    scale: f32,
    ppem: f32,
    blue_scale: f32,
    suppress_overshoot: bool,
}

impl AutoHintMetrics {
    /// Builds minimal fallback metrics containing only the baseline (`0`) when full font tables
    /// are unavailable (such as [`crate::HintInstance::from_program`]).
    pub fn from_units_per_em(units_per_em: u16, ppem: f32) -> Self {
        let upem = f32::from(units_per_em.max(1));
        Self::finalize([BlueZone::default(); MAX_BLUE_ZONES], 1, upem, ppem)
    }

    fn finalize(mut zones: [BlueZone; MAX_BLUE_ZONES], count: usize, upem: f32, ppem: f32) -> Self {
        let scale = ppem / upem;
        let default_scale = DEFAULT_BLUE_SCALE_1000 * (1000.0 / upem);
        let observed_os = zones[..count]
            .iter()
            .fold(0.0_f32, |m, z| m.max((z.shoot_y - z.ref_y).abs()));
        let blue_scale = if observed_os > 1e-4 {
            (OVERSHOOT_CUTOFF_PX / observed_os).min(default_scale)
        } else {
            default_scale
        };
        let suppress = scale < blue_scale;
        for z in &mut zones[..count] {
            let (s_ref, s_shoot) = (z.ref_y * scale, z.shoot_y * scale);
            z.fitted_ref = round_f32(s_ref);
            z.active = suppress && (s_shoot - s_ref).abs() < OVERSHOOT_CUTOFF_PX;
            let raw_shoot = round_f32(s_shoot);
            z.fitted_shoot = if z.active {
                z.fitted_ref
            } else if z.top {
                raw_shoot.max(z.fitted_ref)
            } else {
                raw_shoot.min(z.fitted_ref)
            };
        }
        rune_alloc::sort::small_sort_unstable_by(&mut zones[..count], |a, b| {
            a.ref_y.total_cmp(&b.ref_y).is_lt()
        });
        Self {
            zones,
            zone_count: count,
            scale,
            ppem,
            blue_scale,
            suppress_overshoot: suppress,
        }
    }

    /// Computes vertical blue zones for `font` at `ppem` and normalized variation `coords` from
    /// reference Latin glyphs with `OS/2`, `hhea`, and optional `MVAR` fallbacks.
    pub fn from_font(font: &FontRef<'_>, ppem: f32, coords: &[F2Dot14]) -> Self {
        let upem = f32::from(font.head().map_or(1000, |h| h.units_per_em).max(1));
        let max_os = upem * MAX_OVERSHOOT_EM_FRAC;
        let mvar = if has_non_zero_coords(coords) {
            font.mvar().ok().flatten()
        } else {
            None
        };
        let delta = |tag| mvar.and_then(|m| m.delta(tag, coords)).unwrap_or(0.0);
        let (os2, hhea, cmap) = (font.os2().ok(), font.hhea().ok(), font.cmap().ok());
        let desc_fb = os2
            .map(|o| o.s_typo_descender)
            .filter(|&v| v < 0)
            .or_else(|| hhea.map(|h| h.descender).filter(|&v| v < 0))
            .map(|v| f32::from(v) + delta(tags::HDSC));
        let x_fb = os2
            .and_then(|o| o.sx_height)
            .filter(|&v| v > 0)
            .map(|v| f32::from(v) + delta(tags::XHGT));
        let cap_fb = os2
            .and_then(|o| o.s_cap_height)
            .filter(|&v| v > 0)
            .map(|v| f32::from(v) + delta(tags::CPHT));
        let asc_fb = os2
            .map(|o| o.s_typo_ascender)
            .filter(|&v| v > 0)
            .or_else(|| hhea.map(|h| h.ascender).filter(|&v| v > 0))
            .map(|v| f32::from(v) + delta(tags::HASC));
        let specs: [(&[char], &[char], Option<f32>, bool); 5] = [
            (&['p', 'q'], &['g', 'j'], desc_fb, false),
            (&[], &['O', 'C', 'o', 'e', 'c'], Some(0.0), false),
            (&['x', 'z', 'v', 'w'], &['o', 'e', 'c', 's'], x_fb, true),
            (
                &['H', 'E', 'F', 'T', 'I'],
                &['O', 'C', 'G', 'Q'],
                cap_fb,
                true,
            ),
            (&['b', 'd', 'f', 'h', 'k', 'l'], &[], asc_fb, true),
        ];

        let mut scratch = GlyphScratch::new();
        let mut raw = [BlueZone::default(); MAX_BLUE_ZONES];
        let mut count = 0usize;
        let min_sep = upem * 0.01;
        // Local scratch is dropped here and `font` stays immutably borrowed for the whole scope.
        scratch.with_font_id(1, 0, |scratch| {
            for (flat, round, fallback, top) in specs {
                let sampled = cmap
                    .as_ref()
                    .filter(|_| !flat.is_empty())
                    .and_then(|c| sample_median_y(font, c, coords, flat, top, scratch))
                    .filter(|&v| if top { v > 0.0 } else { v < 0.0 });
                let Some(ref_y) = sampled.or(fallback) else {
                    continue;
                };
                let os = cmap
                    .as_ref()
                    .filter(|_| !round.is_empty())
                    .and_then(|c| sample_median_y(font, c, coords, round, top, scratch));
                let shoot_y = clamp_overshoot(ref_y, os, top, max_os);
                let dup = raw[..count]
                    .iter()
                    .any(|z| z.top == top && (z.ref_y - ref_y).abs() <= min_sep);
                if ref_y.is_finite() && shoot_y.is_finite() && count < MAX_BLUE_ZONES && !dup {
                    raw[count] = BlueZone {
                        ref_y,
                        shoot_y,
                        top,
                        ..BlueZone::default()
                    };
                    count += 1;
                }
            }
        });
        Self::finalize(raw, count, upem, ppem)
    }

    /// Returns the active vertical blue zones sorted by `ref_y` ascending.
    #[inline]
    pub fn blue_zones(&self) -> &[BlueZone] {
        &self.zones[..self.zone_count]
    }

    /// Returns the scale factor (`ppem / units_per_em`) in pixels per font unit.
    #[inline]
    pub const fn scale(&self) -> f32 {
        self.scale
    }

    /// Returns the requested pixel size (`ppem`).
    #[inline]
    pub const fn ppem(&self) -> f32 {
        self.ppem
    }

    /// Returns the blue-scale cutoff (pixels per font unit) below which overshoot is suppressed.
    #[inline]
    pub const fn blue_scale(&self) -> f32 {
        self.blue_scale
    }

    /// Returns `true` when overshoot suppression is active at this size.
    #[inline]
    pub const fn suppresses_overshoot(&self) -> bool {
        self.suppress_overshoot
    }

    /// Snaps a scaled pixel `y_px` to the closest matching blue zone for `top` (upward-facing) or
    /// `!top` (downward-facing) edges, returning `None` if no zone captures it.
    pub fn snap_blue(&self, y_px: f32, top: bool) -> Option<f32> {
        if !y_px.is_finite() {
            return None;
        }
        let (mut best_dist, mut best_target) = (f32::INFINITY, None);
        for z in &self.zones[..self.zone_count] {
            if z.top != top {
                continue;
            }
            let (s_ref, s_shoot) = (z.ref_y * self.scale, z.shoot_y * self.scale);
            let has_shoot = (z.shoot_y - z.ref_y).abs() > 1e-4;
            let outward = if has_shoot {
                let reach = (s_shoot - s_ref).abs() + BLUE_FUZZ_PX;
                if z.active {
                    reach.min(OVERSHOOT_CUTOFF_PX)
                } else {
                    reach
                }
            } else if z.active {
                OVERSHOOT_CUTOFF_PX
            } else {
                BLUE_FUZZ_PX
            };
            let delta = if top { y_px - s_ref } else { s_ref - y_px };
            if delta < -BLUE_FUZZ_PX || delta > outward {
                continue;
            }
            let dist = delta.abs();
            if dist < best_dist {
                best_dist = dist;
                let use_shoot =
                    !z.active && has_shoot && (y_px - s_shoot).abs() < (y_px - s_ref).abs();
                best_target = Some(if use_shoot {
                    z.fitted_shoot
                } else {
                    z.fitted_ref
                });
            }
        }
        best_target
    }
}

struct NoopSink;

impl OutlineSink for NoopSink {
    fn move_to(&mut self, _: f32, _: f32) {}
    fn line_to(&mut self, _: f32, _: f32) {}
    fn quad_to(&mut self, _: f32, _: f32, _: f32, _: f32) {}
    fn curve_to(&mut self, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32) {}
    fn close(&mut self) {}
}

fn sample_median_y(
    font: &FontRef<'_>,
    cmap: &Cmap<'_>,
    coords: &[F2Dot14],
    chars: &[char],
    use_max: bool,
    scratch: &mut GlyphScratch,
) -> Option<f32> {
    let (mut vals, mut count, mut noop) = ([0.0_f32; 8], 0usize, NoopSink);
    for &ch in chars {
        if count >= vals.len() {
            break;
        }
        let Some(gid) = cmap.map(ch) else {
            continue;
        };
        let mut sink = BboxSink::new(&mut noop);
        if outline_glyph(font, gid, coords, scratch, &mut sink).is_ok()
            && let Some(rect) = sink.bbox
        {
            let v = if use_max { rect.y_max } else { rect.y_min };
            if v.is_finite() {
                vals[count] = v;
                count += 1;
            }
        }
    }
    if count == 0 {
        return None;
    }
    rune_alloc::sort::small_sort_unstable_by(&mut vals[..count], |a, b| a.total_cmp(b).is_lt());
    Some(vals[count / 2])
}

fn clamp_overshoot(ref_y: f32, candidate: Option<f32>, top: bool, max_os: f32) -> f32 {
    let Some(c) = candidate else {
        return ref_y;
    };
    let delta = if top { c - ref_y } else { ref_y - c };
    if delta > 0.0 && delta <= max_os {
        c
    } else {
        ref_y
    }
}
