//! `clip.wgsl` on the CPU: soft-edge fade ramps, custom fade stops, and rounded clip alpha.

use super::{clamp01, sd_rounded};
use rune_paint::{Instance, MAX_SPATIAL_NODES, SpatialNode, unpack_clip_radii};

/// `ramp`.
fn ramp(d: f32, fade: f32) -> f32 {
    if fade == 0.0 {
        return clamp01(d + 0.5);
    }
    let x = clamp01(d / fade.abs());
    if fade < 0.0 {
        x
    } else {
        x * x * (3.0 - 2.0 * x)
    }
}

/// `ramp_stops`: matches `clip.wgsl`'s `ramp_stops`.
fn ramp_stops(d: f32, fade: f32, ts: [f32; 4], ys: [f32; 4]) -> f32 {
    if fade == 0.0 {
        return clamp01(d + 0.5);
    }
    let w = fade.abs();
    if d >= w {
        return 1.0;
    }
    if d <= 0.0 {
        return 0.0;
    }
    let x = d / w;
    let (mut px, mut py) = (0.0f32, 0.0f32);
    for k in 0..4 {
        let (nx, ny) = (ts[k], ys[k]);
        if x <= nx {
            let span = nx - px;
            return if span > 1e-6 {
                py + (ny - py) * ((x - px) / span)
            } else {
                ny
            };
        }
        px = nx;
        py = ny;
    }
    1.0
}

/// Up to 4 nested window-space spatial node clip/fade masks plus cumulative node opacity,
/// matching `eval_spatial` in `shader.wgsl`.
#[derive(Clone, Copy)]
struct SpatialMask {
    clips: [[f32; 4]; 4],
    fades: [[u32; 4]; 4],
    len: u8,
    opacity: f32,
    stops: [f32; 2],
}

/// An instance's clip, decoded once: `clip_alpha_stops`'s inputs.
#[derive(Clone, Copy)]
pub(crate) struct Clip {
    pub rect: [f32; 4],
    plain: bool,
    fade: [f32; 4],
    offset: [f32; 4],
    is_stops: [bool; 4],
    ts: [f32; 4],
    ys: [f32; 4],
    pub radii: Option<[f32; 4]>,
    spatial: Option<SpatialMask>,
}

impl Clip {
    #[inline]
    pub(crate) fn of(i: &Instance) -> Clip {
        Self::of_stops(i, [0.0; 2])
    }

    #[inline]
    pub(crate) fn of_stops(i: &Instance, stops: [f32; 2]) -> Clip {
        Self::from_raw(i.clip, i.fade, stops)
    }

    #[inline]
    pub(crate) fn of_spatial(
        nodes: &[SpatialNode],
        sid: u16,
        i: &Instance,
        stops: [f32; 2],
    ) -> Clip {
        let mut clip = Self::from_raw(i.clip, i.fade, stops);
        if sid == 0 || usize::from(sid) >= MAX_SPATIAL_NODES {
            return clip;
        }
        let sn0 = crate::spatial_node_at(nodes, sid);
        let mut clips = [[0.0; 4]; 4];
        let mut fades = [[0; 4]; 4];
        let mut len = 0u8;
        let mut cur = sid;
        let mut fold_plain =
            clip.plain && sn0.opacity == 1.0 && clip.rect.iter().all(|v| !v.is_nan());
        while (len as usize) < 4 {
            let sn = crate::spatial_node_at(nodes, cur);
            clips[len as usize] = sn.clip;
            fades[len as usize] = sn.fade;
            if fold_plain
                && (sn.fade != [0; 4]
                    || !sn.clip.iter().all(|&v| v.is_finite() && v == v.floor()))
            {
                fold_plain = false;
            }
            len += 1;
            let parent = ((sn.meta >> 8) & 0xFF) as u16;
            if parent == 0 {
                break;
            }
            cur = parent;
        }
        if fold_plain {
            // Unfaded whole-pixel spatial clips evaluate to 0 or 1 at every pixel centre
            // (`x + 0.5, y + 0.5`), so intersecting them into a plain clip stays exact while
            // keeping span fast paths enabled.
            for c in &clips[..usize::from(len)] {
                clip.rect = [
                    clip.rect[0].max(c[0]),
                    clip.rect[1].max(c[1]),
                    clip.rect[2].min(c[2]),
                    clip.rect[3].min(c[3]),
                ];
            }
            return clip;
        }
        clip.spatial = Some(SpatialMask {
            clips,
            fades,
            len,
            opacity: sn0.opacity,
            stops,
        });
        clip
    }

    /// Builds a spatial-aware clip for a `Kind::Layer` marker, translating closed edges of
    /// `begin.clip` by `SpatialNode::offset` before attaching the window-space spatial mask chain.
    #[inline]
    pub(crate) fn of_spatial_layer(
        nodes: &[SpatialNode],
        begin: &Instance,
        stops: [f32; 2],
    ) -> Clip {
        let sid = begin.spatial_id();
        let mut shifted;
        let eff = if sid != 0 {
            let off = crate::spatial_node_at(nodes, sid).offset;
            if off[0] != 0.0 || off[1] != 0.0 {
                shifted = *begin;
                shifted.translate(off[0], off[1]);
                &shifted
            } else {
                begin
            }
        } else {
            begin
        };
        Self::of_spatial(nodes, sid, eff, stops)
    }

    #[inline]
    pub(crate) const fn has_spatial(&self) -> bool {
        self.spatial.is_some()
    }

    /// Number of spatial mask factors and the cumulative node opacity, or `None` when no
    /// spatial mask is attached.
    #[inline]
    pub(crate) fn spatial_len_opacity(&self) -> Option<(usize, f32)> {
        let sp = self.spatial.as_ref()?;
        Some((usize::from(sp.len), sp.opacity))
    }

    /// Spatial mask factor `k` decoded as a local clip; the caller checks `k < len` via
    /// `spatial_len_opacity`.
    #[inline]
    pub(crate) fn spatial_factor(&self, k: usize) -> Clip {
        let sp = self.spatial.as_ref().expect("spatial factor index checked by caller");
        Self::from_raw(sp.clips[k], sp.fades[k], sp.stops)
    }

    /// Whether the local clip or any spatial mask factor has rounded clip radii.
    #[inline]
    pub(crate) fn has_any_radii(&self) -> bool {
        self.radii.is_some()
            || self
                .spatial
                .as_ref()
                .is_some_and(|sp| (0..usize::from(sp.len)).any(|k| sp.fades[k][3] != 0))
    }

    #[inline]
    fn from_raw(rect: [f32; 4], f: [u32; 4], stops: [f32; 2]) -> Clip {
        if f == [0; 4] {
            return Clip {
                rect,
                plain: true,
                fade: [0.0; 4],
                offset: [0.0; 4],
                is_stops: [false; 4],
                ts: [0.0, 0.0, 0.0, 1.0],
                ys: [0.0, 0.0, 0.0, 1.0],
                radii: None,
                spatial: None,
            };
        }
        let half = |w: u32, hi: bool| {
            rune_paint::f16_bits_to_f32((if hi { w >> 16 } else { w }) as u16)
        };
        let (ts, ys) = if (f[2] & 0x8080_8080) != 0 {
            let lo = (stops[0] + 0.5) as u32;
            let hi = (stops[1] + 0.5) as u32;
            (
                [
                    (lo & 0xFF) as f32 * (1.0 / 200.0),
                    ((lo >> 16) & 0xFF) as f32 * (1.0 / 200.0),
                    ((hi >> 8) & 0xFF) as f32 * (1.0 / 200.0),
                    1.0,
                ],
                [
                    ((lo >> 8) & 0xFF) as f32 * (1.0 / 200.0),
                    (hi & 0xFF) as f32 * (1.0 / 200.0),
                    ((hi >> 16) & 0xFF) as f32 * (1.0 / 200.0),
                    1.0,
                ],
            )
        } else {
            ([0.0, 0.0, 0.0, 1.0], [0.0, 0.0, 0.0, 1.0])
        };
        Clip {
            rect,
            plain: false,
            fade: [
                half(f[0], false),
                half(f[0], true),
                half(f[1], false),
                half(f[1], true),
            ],
            offset: std::array::from_fn(|e| ((f[2] >> (e * 8)) & 0x7f) as f32 / 127.0),
            is_stops: std::array::from_fn(|e| ((f[2] >> (e * 8)) & 0x80) != 0),
            ts,
            ys,
            radii: (f[3] != 0).then(|| unpack_clip_radii(f[3])),
            spatial: None,
        }
    }

    #[inline]
    fn edge_alpha(&self, edge: usize, d: f32) -> f32 {
        let (f, o, is_stops) = (self.fade[edge], self.offset[edge], self.is_stops[edge]);
        if o >= 1.0 {
            ramp(d, 0.0)
        } else if o > 0.0 {
            let shifted = d + o * f.abs();
            let r = if is_stops {
                ramp_stops(shifted, f, self.ts, self.ys)
            } else {
                ramp(shifted, f)
            };
            ramp(d, 0.0).min(r)
        } else if is_stops {
            ramp_stops(d, f, self.ts, self.ys)
        } else {
            ramp(d, f)
        }
    }

    /// `clip_alpha_stops` combined with any attached spatial node clip/fade chain and opacity.
    #[inline]
    pub(crate) fn alpha(&self, p: [f32; 2]) -> f32 {
        let a = self.alpha_local(p);
        let Some(sp) = self.spatial else {
            return a;
        };
        if a <= 0.0 {
            return 0.0;
        }
        let mut sa = sp.opacity;
        if sa <= 0.0 || sa.is_nan() {
            return 0.0;
        }
        for k in 0..usize::from(sp.len) {
            let c = sp.clips[k];
            let f = sp.fades[k];
            if f != [0; 4] {
                sa *= Self::from_raw(c, f, sp.stops).alpha_local(p);
            } else if c[2] > c[0] && c[3] > c[1] {
                sa *= clamp01(p[0] - c[0] + 0.5)
                    * clamp01(p[1] - c[1] + 0.5)
                    * clamp01(c[2] - p[0] + 0.5)
                    * clamp01(c[3] - p[1] + 0.5);
            } else {
                return 0.0;
            }
            if sa <= 0.0 || sa.is_nan() {
                return 0.0;
            }
        }
        a * sa
    }

    #[inline]
    fn alpha_local(&self, p: [f32; 2]) -> f32 {
        let c = self.rect;
        if !(c[2] > c[0] && c[3] > c[1]) {
            return 0.0;
        }
        if self.plain {
            return clamp01(p[0] - c[0] + 0.5)
                * clamp01(p[1] - c[1] + 0.5)
                * clamp01(c[2] - p[0] + 0.5)
                * clamp01(c[3] - p[1] + 0.5);
        }
        let hard = [p[0] - c[0], p[1] - c[1], c[2] - p[0], c[3] - p[1]];
        let mut alpha = 1.0;
        #[allow(
            clippy::needless_range_loop,
            reason = "one index reads four parallel edge channels together"
        )]
        for edge in 0..4 {
            alpha *= self.edge_alpha(edge, hard[edge]);
        }
        if let Some(radii) = self.radii {
            let half = [(c[2] - c[0]) * 0.5, (c[3] - c[1]) * 0.5];
            alpha *= clamp01(
                0.5 - sd_rounded([p[0] - c[0] - half[0], p[1] - c[1] - half[1]], half, radii),
            );
        }
        alpha
    }

    /// Constant vertical clip alpha on scanline `y` (`top * bottom`), bit-identical to
    /// `self.alpha([px, y])` for every `px` where the left/right edges and any rounded corners
    /// evaluate to `1.0`, including any attached spatial node mask chain and opacity.
    #[inline]
    pub(crate) fn vertical_alpha(&self, y: f32) -> f32 {
        let c = self.rect;
        if !(c[2] > c[0] && c[3] > c[1]) {
            return 0.0;
        }
        let a = if self.plain {
            clamp01(y - c[1] + 0.5) * clamp01(c[3] - y + 0.5)
        } else {
            self.edge_alpha(1, y - c[1]) * self.edge_alpha(3, c[3] - y)
        };
        let Some(sp) = self.spatial else { return a; };
        if a <= 0.0 {
            return 0.0;
        }
        let mut sa = sp.opacity;
        if sa <= 0.0 || sa.is_nan() {
            return 0.0;
        }
        for k in 0..usize::from(sp.len) {
            let f = sp.fades[k];
            let factor = if f != [0; 4] {
                Self::from_raw(sp.clips[k], f, sp.stops).vertical_alpha(y)
            } else {
                let c = sp.clips[k];
                if c[2] > c[0] && c[3] > c[1] {
                    clamp01(y - c[1] + 0.5) * clamp01(c[3] - y + 0.5)
                } else {
                    return 0.0;
                }
            };
            sa *= factor;
            if sa <= 0.0 || sa.is_nan() {
                return 0.0;
            }
        }
        a * sa
    }

    /// How far in from each edge (`[left, top, right, bottom]`) the clip is whole: a hard edge
    /// half a pixel, a soft one its whole fade.
    #[inline]
    pub(crate) fn inset(&self) -> [f32; 4] {
        if self.plain {
            return [0.5; 4];
        }
        std::array::from_fn(|e| {
            if self.offset[e] >= 1.0 || self.fade[e] == 0.0 {
                0.5
            } else {
                self.fade[e].abs().max(0.5)
            }
        })
    }
}
