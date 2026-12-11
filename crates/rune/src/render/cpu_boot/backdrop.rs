//! `KIND_BACKDROP_BLUR` on the CPU: `render/backdrop_blur.rs`'s dual-filter pyramid over what is
//! painted below the record, pass for pass. Down passes (backdrop_blur.wgsl's `fs_down`, 13 taps)
//! from the window's pixels at half resolution through the levels the blur's width needs, up passes
//! (`fs_up`, a 9-tap tent mixed with the finer level) back to half resolution, each level stored as
//! `Rgba16Float` holds it, then the composite (backdrop_composite.wgsl) inside the record's rounded
//! rect and clip. Only the record's region is blurred, as on the GPU.

use std::sync::Mutex;

use super::raster::{Exec, f16};
use super::shade::{Clip, sd_rounded};
use crate::render::Instance;
use crate::render::backdrop_blur::level_scissor;
pub(super) use crate::render::backdrop_blur::{Plan as Record, plan_region as plan};
use crate::render::instance::shader_consts;

/// The composite's pixels: the rect inside its clip, by whole pixels (the GPU's scissor).
pub(super) fn bounds(i: &Instance, viewport: (u32, u32)) -> [i32; 4] {
    let (r, c) = (i.rect, i.clip);
    let (rx0, ry0) = (r[0].max(c[0]).max(0.0), r[1].max(c[1]).max(0.0));
    let (rx1, ry1) = ((r[0] + r[2]).min(c[2]).min(viewport.0 as f32), (r[1] + r[3]).min(c[3]).min(viewport.1 as f32));
    if !(rx1 > rx0 && ry1 > ry0) { return [0; 4]; }
    let (x0, y0) = (rx0.floor().clamp(0.0, viewport.0 as f32), ry0.floor().clamp(0.0, viewport.1 as f32));
    let (x1, y1) = (rx1.ceil().clamp(0.0, viewport.0 as f32), ry1.ceil().clamp(0.0, viewport.1 as f32));
    if x1 <= x0 || y1 <= y0 { return [0; 4]; }
    [x0 as i32, y0 as i32, x1 as i32, y1 as i32]
}

/// Maximum retained backing capacity per individual blur buffer (`cache` or pyramid `Level`):
/// keeps normal modal/panel blurs zero-alloc while preventing oversized full-screen blurs from
/// pinning tens of MiB across active frames or hidden surfaces.
const MAX_RETAINED_BLUR_BUF_BYTES: usize = 4 * 1024 * 1024;
const MAX_RETAINED_BLUR_TEXELS: usize =
    MAX_RETAINED_BLUR_BUF_BYTES / std::mem::size_of::<[f32; 4]>();

/// A level: `w × h` texels of premultiplied RGBA, as `Rgba16Float` keeps them.
#[derive(Default)]
struct Level {
    w: u32,
    h: u32,
    px: Vec<[f32; 4]>,
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    peak_px: usize,
}

impl Level {
    /// Resizes this level in place to `w × h` zeroed texels, reusing existing capacity.
    fn prepare(&mut self, w: u32, h: u32) {
        self.w = w;
        self.h = h;
        let len = (w as usize).saturating_mul(h as usize);
        self.px.clear();
        self.px.resize(len, [0.0; 4]);
        self.peak_px = self.peak_px.max(len);
    }

    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    fn trim_unused(&mut self) {
        self.w = 0;
        self.h = 0;
        let peak = self.peak_px;
        self.peak_px = 0;
        super::shrink_hysteresis(&mut self.px, peak);
    }

    fn release(&mut self) {
        self.w = 0;
        self.h = 0;
        self.peak_px = 0;
        super::clear_and_release(&mut self.px);
    }

    fn release_if_oversized(&mut self) {
        if self.px.capacity() > MAX_RETAINED_BLUR_TEXELS {
            self.release();
        }
    }

    #[cfg(test)]
    fn retained_bytes(&self) -> usize {
        self.px.capacity() * std::mem::size_of::<[f32; 4]>()
    }

    /// A linear-filtered sample at `uv`, clamped to the edge, as the pyramid's sampler takes it.
    fn sample(&self, uv: [f32; 2]) -> [f32; 4] {
        bilinear(uv, self.w, self.h, |x, y| self.px[(y * self.w + x) as usize])
    }
}

/// One axis of a linear-filtered sample at `u` (0..=1) over `n` texels, clamped to the edge:
/// the two texels and the weight of the second, as `bilinear` takes them.
#[derive(Clone, Copy)]
struct Axis {
    i0: u32,
    i1: u32,
    f: f32,
}

fn axis(u: f32, n: u32) -> Axis {
    let x = u * n as f32 - 0.5;
    let x0 = x.floor();
    let i = |v: f32| (v as i32).clamp(0, n as i32 - 1) as u32;
    Axis { i0: i(x0), i1: i(x0 + 1.0), f: x - x0 }
}

/// `bilinear` from its two axes.
#[inline]
fn tap(x: &Axis, y: &Axis, texel: impl Fn(u32, u32) -> [f32; 4]) -> [f32; 4] {
    let mix = |a: [f32; 4], b: [f32; 4], t: f32| -> [f32; 4] { std::array::from_fn(|c| a[c] * (1.0 - t) + b[c] * t) };
    mix(mix(texel(x.i0, y.i0), texel(x.i1, y.i0), x.f), mix(texel(x.i0, y.i1), texel(x.i1, y.i1), x.f), y.f)
}

fn bilinear(uv: [f32; 2], w: u32, h: u32, texel: impl Fn(u32, u32) -> [f32; 4]) -> [f32; 4] {
    let (x, y) = (uv[0] * w as f32 - 0.5, uv[1] * h as f32 - 0.5);
    let (fx0, fy0) = (x.floor(), y.floor());
    let (fx, fy) = (x - fx0, y - fy0);
    let ix = |v: f32| (v as i32).clamp(0, w as i32 - 1) as u32;
    let iy = |v: f32| (v as i32).clamp(0, h as i32 - 1) as u32;
    let (x0, x1, y0, y1) = (ix(fx0), ix(fx0 + 1.0), iy(fy0), iy(fy0 + 1.0));
    let mix = |a: [f32; 4], b: [f32; 4], t: f32| -> [f32; 4] { std::array::from_fn(|c| a[c] * (1.0 - t) + b[c] * t) };
    mix(mix(texel(x0, y0), texel(x1, y0), fx), mix(texel(x0, y1), texel(x1, y1), fx), fy)
}

/// Runs `row(y, texels)` for rows `y0..y1` of `out`, in disjoint horizontal bands on `exec`'s
/// threads.
fn rows(exec: &dyn Exec, out: &mut Level, y0: u32, y1: u32, row: &(dyn Fn(u32, &mut [[f32; 4]]) + Sync)) {
    if y1 <= y0 || out.w == 0 { return; }
    let w = out.w as usize;
    let slice = &mut out.px[y0 as usize * w..y1 as usize * w];
    let total = (y1 - y0) as usize;
    let threads = exec.threads().max(1);
    if threads == 1 || total == 1 {
        for (i, texels) in slice.chunks_exact_mut(w).enumerate() {
            row(y0 + i as u32, texels);
        }
        return;
    }
    let band = (total / (threads * 4)).max(1);
    let work = Mutex::new((y0, slice.chunks_mut(band * w)));
    exec.run(&|| loop {
        let next = {
            let mut guard = work.lock().unwrap_or_else(|e| e.into_inner());
            guard.1.next().map(|chunk| {
                let y = guard.0;
                guard.0 += (chunk.len() / w) as u32;
                (y, chunk)
            })
        };
        let Some((y_start, chunk)) = next else { break };
        for (i, texels) in chunk.chunks_exact_mut(w).enumerate() {
            row(y_start + i as u32, texels);
        }
    });
}

/// A record's blurred result, level 0 of the up chain, and where it sits.
#[derive(Default)]
pub(super) struct Blurred {
    up: Level,
    place: [f32; 4],
}

/// One retained backdrop-blur output slot in [`BlurScratch`].
#[derive(Default)]
pub(super) struct BlurredSlot {
    valid: bool,
    blurred: Blurred,
}

impl BlurredSlot {
    #[inline]
    pub(super) fn get(&self) -> Option<&Blurred> {
        self.valid.then_some(&self.blurred)
    }
}

#[derive(Default)]
struct UpAxes {
    xs: Vec<([Axis; 3], Axis)>,
    ys: Vec<([Axis; 3], Axis)>,
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    peak_xs: usize,
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    peak_ys: usize,
}

impl UpAxes {
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    fn trim_unused(&mut self) {
        super::shrink_hysteresis(&mut self.xs, self.peak_xs);
        super::shrink_hysteresis(&mut self.ys, self.peak_ys);
        self.peak_xs = 0;
        self.peak_ys = 0;
    }

    fn release_all(&mut self) {
        super::clear_and_release(&mut self.xs);
        super::clear_and_release(&mut self.ys);
        self.peak_xs = 0;
        self.peak_ys = 0;
    }

    #[cfg(test)]
    fn retained_bytes(&self) -> usize {
        (self.xs.capacity() + self.ys.capacity()) * std::mem::size_of::<([Axis; 3], Axis)>()
    }
}

struct UpPassGeom {
    w: u32,
    h: u32,
    scissor: (u32, u32, u32, u32),
    inside: [f32; 4],
    weight: f32,
}

fn run_up_pass(
    exec: &dyn Exec,
    src: &Level,
    fine: &Level,
    out: &mut Level,
    axes: &mut UpAxes,
    geom: UpPassGeom,
) {
    let UpPassGeom { w, h, scissor: (sx0, sy0, sx1, sy1), inside, weight } = geom;
    out.prepare(w, h);
    let t = [1.0 / src.w as f32, 1.0 / src.h as f32];
    // Per column: the coarse level's three taps (−t, 0, +t) and the fine level's one.
    axes.xs.clear();
    axes.xs.extend((sx0..sx1).map(|tx| {
        let u = (tx as f32 + 0.5) / w as f32;
        (
            [-t[0], 0.0, t[0]].map(|o| axis((u + o).clamp(inside[0], inside[2]), src.w)),
            axis(u.clamp(inside[0], inside[2]), fine.w),
        )
    }));
    axes.ys.clear();
    axes.ys.extend((sy0..sy1).map(|ty| {
        let u = (ty as f32 + 0.5) / h as f32;
        (
            [-t[1], 0.0, t[1]].map(|o| axis((u + o).clamp(inside[1], inside[3]), src.h)),
            axis(u.clamp(inside[1], inside[3]), fine.h),
        )
    }));
    axes.peak_xs = axes.peak_xs.max(axes.xs.len());
    axes.peak_ys = axes.peak_ys.max(axes.ys.len());
    let xs = &axes.xs;
    let ys = &axes.ys;
    let coarse_texel = |x: u32, y: u32| src.px[(y * src.w + x) as usize];
    let fine_texel = |x: u32, y: u32| fine.px[(y * fine.w + x) as usize];
    rows(exec, out, sy0, sy1, &|ty, row| {
        let ay = &ys[(ty - sy0) as usize];
        for (tx, ax) in (sx0..sx1).zip(xs) {
            // `s(dx, dy)`: the coarse level at offset (dx, dy) texels, each −1, 0 or 1.
            let s = |dx: usize, dy: usize| tap(&ax.0[dx], &ay.0[dy], coarse_texel);
            let add =
                |a: [f32; 4], b: [f32; 4]| -> [f32; 4] { std::array::from_fn(|c| a[c] + b[c]) };
            let scale = |a: [f32; 4], k: f32| a.map(|v| v * k);
            // `fs_up`'s sums, in its order.
            let mut c = scale(s(1, 1), shader_consts::BACKDROP_UP_CENTER_WEIGHT);
            c = add(
                c,
                scale(
                    add(add(add(s(2, 1), s(0, 1)), s(1, 2)), s(1, 0)),
                    shader_consts::BACKDROP_UP_AXIAL_WEIGHT,
                ),
            );
            c = add(c, add(add(add(s(2, 2), s(0, 0)), s(2, 0)), s(0, 2)));
            let c = c.map(|v| v / shader_consts::BACKDROP_UP_DIVISOR);
            let f = tap(&ax.1, &ay.1, fine_texel);
            row[tx as usize] =
                std::array::from_fn(|ch| f16(f[ch] * (1.0 - weight) + c[ch] * weight));
        }
    });
}

/// Reusable backdrop-blur pyramid, pixel-cache, axis-tap, and output-slot buffers retained on
/// [`CpuPainter`](super::CpuPainter) across dirty blur frames and released on trim/rest.
#[derive(Default)]
pub(super) struct BlurScratch {
    results: Vec<BlurredSlot>,
    cache: Vec<[f32; 4]>,
    down: Vec<Level>,
    up_a: Level,
    up_b: Level,
    down_xs: Vec<[Axis; 5]>,
    down_ys: Vec<[Axis; 5]>,
    up_axes: UpAxes,
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    used_since_trim: bool,
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    peak_results: usize,
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    peak_cache: usize,
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    peak_down_levels: usize,
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    peak_down_xs: usize,
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    peak_down_ys: usize,
}

impl BlurScratch {
    /// Marks all retained blur result slots invalid for the start of a new raster call without
    /// releasing their capacity or marking the scratch active.
    pub(super) fn begin_frame(&mut self) {
        for slot in &mut self.results {
            slot.valid = false;
        }
    }

    #[inline]
    pub(super) fn results(&self) -> &[BlurredSlot] {
        &self.results
    }

    /// Blurs the window's pixels under `rec` into `self.results[slot_idx]`: `window(x, y)` reads
    /// premultiplied pixel `(x, y)` as the target holds it (including negative wide-gamut and
    /// `> 1.0` extended-range float channels).
    pub(super) fn compute(
        &mut self,
        slot_idx: usize,
        rec: &Record,
        viewport: (u32, u32),
        exec: &dyn Exec,
        window: impl Fn(u32, u32) -> [f32; 4] + Sync,
    ) {
        self.used_since_trim = true;
        let needed_slots = slot_idx + 1;
        self.peak_results = self.peak_results.max(needed_slots);
        if self.results.len() < needed_slots {
            self.results.resize_with(needed_slots, BlurredSlot::default);
        }

        let [pw, ph] = rec.size;
        let extent = [pw as f32 * 2.0, ph as f32 * 2.0];
        let v = [viewport.0 as f32, viewport.1 as f32];
        let inside = [
            (rec.region[0] - rec.origin[0]) / extent[0],
            (rec.region[1] - rec.origin[1]) / extent[1],
            (rec.region[2] - rec.origin[0]) / extent[0],
            (rec.region[3] - rec.origin[1]) / extent[1],
        ];
        let dims = |m: usize| ((pw >> m).max(1), (ph >> m).max(1));
        let scissor = |m: usize| level_scissor(rec.region, rec.origin, rec.size, m);
        let window_region = [
            rec.region[0] / v[0],
            rec.region[1] / v[1],
            rec.region[2] / v[0],
            rec.region[3] / v[1],
        ];
        let window_map = [
            extent[0] / v[0],
            extent[1] / v[1],
            rec.origin[0] / v[0],
            rec.origin[1] / v[1],
        ];
        // The region's pixels as floats, once: the first pass reads each a few dozen times. A
        // bilinear read at the region's edge reaches one pixel past it.
        let (cx0, cy0) = (
            (rec.region[0].floor() as u32).saturating_sub(1),
            (rec.region[1].floor() as u32).saturating_sub(1),
        );
        let (cx1, cy1) = (
            ((rec.region[2].ceil() as u32) + 1).min(viewport.0),
            ((rec.region[3].ceil() as u32) + 1).min(viewport.1),
        );
        let cw = cx1.saturating_sub(cx0);
        let ch = cy1.saturating_sub(cy0);
        self.cache.clear();
        self.cache.reserve((cw as usize).saturating_mul(ch as usize));
        for y in cy0..cy1 {
            for x in cx0..cx1 {
                self.cache.push(window(x, y));
            }
        }
        self.peak_cache = self.peak_cache.max(self.cache.len());

        if rec.levels > 0 {
            let down_count = rec.levels + 1;
            self.peak_down_levels = self.peak_down_levels.max(down_count);
            if self.down.len() < down_count {
                self.down.resize_with(down_count, Level::default);
            }
        }

        // Every tap's place along x depends on the texel's x alone, and along y on its y: each
        // pass takes them once a column and once a row (the same expressions as a tap would), then
        // filters with them.
        let offsets = [-2.0f32, -1.0, 0.0, 1.0, 2.0];
        for m in 0..=rec.levels {
            let (w, h) = dims(m);
            let (sx0, sy0, sx1, sy1) = scissor(m);
            if m == 0 {
                let out = if rec.levels == 0 {
                    &mut self.results[slot_idx].blurred.up
                } else {
                    &mut self.down[0]
                };
                out.prepare(w, h);
                let t = [1.0 / v[0], 1.0 / v[1]];
                self.down_xs.clear();
                self.down_xs.extend((sx0..sx1).map(|tx| {
                    let u = (tx as f32 + 0.5) / w as f32;
                    offsets.map(|o| {
                        axis(
                            (u * window_map[0] + window_map[2] + t[0] * o)
                                .clamp(window_region[0], window_region[2]),
                            viewport.0,
                        )
                    })
                }));
                self.down_ys.clear();
                self.down_ys.extend((sy0..sy1).map(|ty| {
                    let u = (ty as f32 + 0.5) / h as f32;
                    offsets.map(|o| {
                        axis(
                            (u * window_map[1] + window_map[3] + t[1] * o)
                                .clamp(window_region[1], window_region[3]),
                            viewport.1,
                        )
                    })
                }));
                self.peak_down_xs = self.peak_down_xs.max(self.down_xs.len());
                self.peak_down_ys = self.peak_down_ys.max(self.down_ys.len());
                let cache = &self.cache;
                let cached_window = |x: u32, y: u32| {
                    if x >= cx0 && x < cx1 && y >= cy0 && y < cy1 {
                        cache[((y - cy0) * cw + (x - cx0)) as usize]
                    } else {
                        window(x, y)
                    }
                };
                let xs = &self.down_xs;
                let ys = &self.down_ys;
                rows(exec, out, sy0, sy1, &|ty, row| {
                    let ay = &ys[(ty - sy0) as usize];
                    for (tx, ax) in (sx0..sx1).zip(xs) {
                        row[tx as usize] = down13(|o| {
                            tap(
                                &ax[(o[0] + 2.0) as usize],
                                &ay[(o[1] + 2.0) as usize],
                                cached_window,
                            )
                        })
                        .map(f16);
                    }
                });
            } else {
                let (prev_slice, rest) = self.down.split_at_mut(m);
                let src = &prev_slice[m - 1];
                let out = &mut rest[0];
                out.prepare(w, h);
                let t = [1.0 / src.w as f32, 1.0 / src.h as f32];
                self.down_xs.clear();
                self.down_xs.extend((sx0..sx1).map(|tx| {
                    let u = (tx as f32 + 0.5) / w as f32;
                    offsets.map(|o| axis((u + t[0] * o).clamp(inside[0], inside[2]), src.w))
                }));
                self.down_ys.clear();
                self.down_ys.extend((sy0..sy1).map(|ty| {
                    let u = (ty as f32 + 0.5) / h as f32;
                    offsets.map(|o| axis((u + t[1] * o).clamp(inside[1], inside[3]), src.h))
                }));
                self.peak_down_xs = self.peak_down_xs.max(self.down_xs.len());
                self.peak_down_ys = self.peak_down_ys.max(self.down_ys.len());
                let xs = &self.down_xs;
                let ys = &self.down_ys;
                let texel = |x: u32, y: u32| src.px[(y * src.w + x) as usize];
                rows(exec, out, sy0, sy1, &|ty, row| {
                    let ay = &ys[(ty - sy0) as usize];
                    for (tx, ax) in (sx0..sx1).zip(xs) {
                        row[tx as usize] = down13(|o| {
                            tap(&ax[(o[0] + 2.0) as usize], &ay[(o[1] + 2.0) as usize], texel)
                        })
                        .map(f16);
                    }
                });
            }
        }

        if rec.levels == 0 {
            let slot = &mut self.results[slot_idx];
            slot.blurred.place = [rec.origin[0], rec.origin[1], extent[0], extent[1]];
            slot.valid = true;
            self.release_oversized_intermediates();
            return;
        }

        let mut has_coarse = false;
        let mut coarse_in_a = false;
        for m in (0..rec.levels).rev() {
            let (w, h) = dims(m);
            let fine = &self.down[m];
            let geom = UpPassGeom {
                w,
                h,
                scissor: scissor(m),
                inside,
                weight: if m + 1 == rec.levels { rec.share } else { 1.0 },
            };
            if m == 0 {
                let src = if !has_coarse {
                    &self.down[rec.levels]
                } else if coarse_in_a {
                    &self.up_a
                } else {
                    &self.up_b
                };
                let out = &mut self.results[slot_idx].blurred.up;
                run_up_pass(exec, src, fine, out, &mut self.up_axes, geom);
            } else if !has_coarse {
                has_coarse = true;
                coarse_in_a = true;
                run_up_pass(
                    exec,
                    &self.down[rec.levels],
                    fine,
                    &mut self.up_a,
                    &mut self.up_axes,
                    geom,
                );
            } else if coarse_in_a {
                coarse_in_a = false;
                run_up_pass(exec, &self.up_a, fine, &mut self.up_b, &mut self.up_axes, geom);
            } else {
                coarse_in_a = true;
                run_up_pass(exec, &self.up_b, fine, &mut self.up_a, &mut self.up_axes, geom);
            }
        }
        let slot = &mut self.results[slot_idx];
        slot.blurred.place = [rec.origin[0], rec.origin[1], extent[0], extent[1]];
        slot.valid = true;
        self.release_oversized_intermediates();
    }

    /// Drops intermediate blur buffers (`cache`, `down`, `up_a`, `up_b`) whose backing exceeds
    /// [`MAX_RETAINED_BLUR_BUF_BYTES`] immediately after a blur finishes.
    fn release_oversized_intermediates(&mut self) {
        if self.cache.capacity() > MAX_RETAINED_BLUR_TEXELS {
            super::clear_and_release(&mut self.cache);
            self.peak_cache = 0;
        }
        for lvl in &mut self.down {
            lvl.release_if_oversized();
        }
        self.up_a.release_if_oversized();
        self.up_b.release_if_oversized();
    }

    /// Finishes a raster call after all blur phases have composited, releasing any output slot
    /// whose backing exceeds [`MAX_RETAINED_BLUR_BUF_BYTES`].
    pub(super) fn end_frame(&mut self) {
        for slot in &mut self.results {
            if slot.blurred.up.px.capacity() > MAX_RETAINED_BLUR_TEXELS {
                slot.valid = false;
                slot.blurred.up.release();
            }
        }
    }

    /// Periodic soft trim during active drawing: drops all blur buffers when no blur ran since
    /// the previous trim, otherwise shrinks post-burst slack using 2× hysteresis.
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    pub(super) fn trim_unused(&mut self) {
        if !self.used_since_trim {
            self.release_all();
            return;
        }
        self.used_since_trim = false;
        let peak_results = self.peak_results;
        self.peak_results = 0;
        self.results.truncate(peak_results);
        if self.results.capacity() > peak_results.saturating_mul(2) {
            self.results.shrink_to(peak_results);
        }
        for slot in &mut self.results {
            slot.valid = false;
            slot.blurred.up.trim_unused();
        }
        super::shrink_hysteresis(&mut self.cache, self.peak_cache);
        self.peak_cache = 0;
        let peak_down = self.peak_down_levels;
        self.peak_down_levels = 0;
        self.down.truncate(peak_down);
        if self.down.capacity() > peak_down.saturating_mul(2) {
            self.down.shrink_to(peak_down);
        }
        for lvl in &mut self.down {
            lvl.trim_unused();
        }
        self.up_a.trim_unused();
        self.up_b.trim_unused();
        super::shrink_hysteresis(&mut self.down_xs, self.peak_down_xs);
        super::shrink_hysteresis(&mut self.down_ys, self.peak_down_ys);
        self.peak_down_xs = 0;
        self.peak_down_ys = 0;
        self.up_axes.trim_unused();
    }

    /// Releases every retained blur buffer to zero capacity on window rest or buffer forget.
    pub(super) fn release_all(&mut self) {
        for slot in &mut self.results {
            slot.blurred.up.release();
        }
        super::clear_and_release(&mut self.results);
        super::clear_and_release(&mut self.cache);
        for lvl in &mut self.down {
            lvl.release();
        }
        super::clear_and_release(&mut self.down);
        self.up_a.release();
        self.up_b.release();
        super::clear_and_release(&mut self.down_xs);
        super::clear_and_release(&mut self.down_ys);
        self.up_axes.release_all();
        self.used_since_trim = false;
        self.peak_results = 0;
        self.peak_cache = 0;
        self.peak_down_levels = 0;
        self.peak_down_xs = 0;
        self.peak_down_ys = 0;
    }

    #[cfg(test)]
    pub(super) fn retained_bytes(&self) -> usize {
        let results_px: usize = self.results.iter().map(|s| s.blurred.up.retained_bytes()).sum();
        let down_px: usize = self.down.iter().map(Level::retained_bytes).sum();
        self.results.capacity() * std::mem::size_of::<BlurredSlot>()
            + results_px
            + self.cache.capacity() * std::mem::size_of::<[f32; 4]>()
            + self.down.capacity() * std::mem::size_of::<Level>()
            + down_px
            + self.up_a.retained_bytes()
            + self.up_b.retained_bytes()
            + (self.down_xs.capacity() + self.down_ys.capacity()) * std::mem::size_of::<[Axis; 5]>()
            + self.up_axes.retained_bytes()
    }
}

/// `fs_down`'s 13 taps, `s` sampling at a texel offset, summed in canonical shader order.
fn down13(s: impl Fn([f32; 2]) -> [f32; 4]) -> [f32; 4] {
    crate::render::backdrop_blur::jimenez_down13([
        s([-2.0, -2.0]), s([0.0, -2.0]), s([2.0, -2.0]),
        s([-1.0, -1.0]), s([1.0, -1.0]),
        s([-2.0, 0.0]), s([0.0, 0.0]), s([2.0, 0.0]),
        s([-1.0, 1.0]), s([1.0, 1.0]),
        s([-2.0, 2.0]), s([0.0, 2.0]), s([2.0, 2.0]),
    ])
}

/// The composite at pixel centre `p`: the blurred (and optionally colour-matrix filtered)
/// premultiplied sample and the rounded-rect, clip, and opacity coverage in `0..=1`.
pub(super) fn composite(
    b: &Blurred,
    i: &Instance,
    clip: &Clip,
    p: [f32; 2],
    filter: Option<crate::color_matrix::ColorMatrix>,
    srgb_blend: bool,
) -> ([f32; 4], f32) {
    let half = [i.rect[2] * 0.5, i.rect[3] * 0.5];
    let d = sd_rounded([p[0] - i.rect[0] - half[0], p[1] - i.rect[1] - half[1]], half, i.radii);
    let cov = (0.5 - d).clamp(0.0, 1.0) * clip.alpha(p) * i.fill[3];
    if cov <= 0.0 { return ([0.0; 4], 0.0); }
    let mut col = b.up.sample([(p[0] - b.place[0]) / b.place[2], (p[1] - b.place[1]) / b.place[3]]);
    if let Some(matrix) = filter {
        col = matrix.apply_premul(col, srgb_blend);
    }
    (col, cov)
}

#[cfg(test)]
#[path = "backdrop_tests.rs"]
mod tests;
