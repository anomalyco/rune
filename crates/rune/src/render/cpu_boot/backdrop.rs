//! `KIND_BACKDROP_BLUR` on the CPU: `render/backdrop_blur.rs`'s dual-filter pyramid over what is
//! painted below the record, pass for pass. Down passes (backdrop_blur.wgsl's `fs_down`, 13 taps)
//! from the window's pixels at half resolution through the levels the blur's width needs, up passes
//! (`fs_up`, a 9-tap tent mixed with the finer level) back to half resolution, each level stored as
//! `Rgba16Float` holds it, then the composite (backdrop_composite.wgsl) inside the record's rounded
//! rect and clip. Only the record's region is blurred, as on the GPU.

use std::sync::Mutex;

mod composite;

#[cfg(test)]
pub(super) use composite::composite;
pub(super) use composite::{BlurredRow, ClipGuard, interior};

use super::raster::{Exec, f16_bits_to_f32x4, f32x4_to_f16_bits};
use crate::render::Instance;
use crate::render::backdrop_blur::level_scissor;
pub(super) use crate::render::backdrop_blur::{Plan as Record, plan_region as plan};
use crate::render::instance::shader_consts;

/// Exact 0-ULP lookup table mapping an 8-bit channel (`0..=255`) to `b as f32 / 255.0`.
pub(super) const BYTE_TO_UNORM: [f32; 256] = {
    let mut lut = [0.0f32; 256];
    let mut b = 0usize;
    while b < 256 {
        lut[b] = b as f32 / 255.0;
        b += 1;
    }
    lut
};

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

/// Rust-heap breakdown gauge tracking retained CPU backdrop-blur pyramid and axis scratch.
pub(crate) static CPU_BLUR_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.render.cpu_blur");

/// Maximum retained backing capacity per individual packed `Rgba16Float` pyramid `Level` (`1 MiB`,
/// `131,072` `[u16; 4]` texels): keeps normal modal/panel blurs zero-alloc while releasing
/// oversized full-panel intermediates immediately at `end_frame()`.
const MAX_RETAINED_BLUR_BUF_BYTES: usize = 1024 * 1024;
const MAX_RETAINED_BLUR_TEXELS: usize =
    MAX_RETAINED_BLUR_BUF_BYTES / std::mem::size_of::<[u16; 4]>();

/// A level: `w × h` texels of premultiplied RGBA packed as IEEE-754 binary16 (`8 B/texel`).
#[derive(Default)]
struct Level {
    w: u32,
    h: u32,
    px: Vec<[u16; 4]>,
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    peak_px: usize,
}

impl Level {
    /// Resizes this level in place to `w × h` texels without zeroing existing entries, reusing
    /// existing capacity. Callers writing a partial scissor must call [`Self::zero_outside`] when
    /// border texels outside the scissor may be observed.
    fn prepare(&mut self, w: u32, h: u32) {
        self.w = w;
        self.h = h;
        let len = (w as usize).saturating_mul(h as usize);
        if self.px.len() < len {
            self.px.resize(len, [0; 4]);
        } else {
            self.px.truncate(len);
        }
        self.peak_px = self.peak_px.max(len);
    }

    /// Zeroes only the unwritten border strips outside `(sx0..sx1, sy0..sy1)` so partial-scissor
    /// writes never leak stale `f16` bits from a previous dirty frame.
    fn zero_outside(&mut self, (sx0, sy0, sx1, sy1): (u32, u32, u32, u32)) {
        if sx0 == 0 && sy0 == 0 && sx1 == self.w && sy1 == self.h {
            return;
        }
        let (w, h) = (self.w as usize, self.h as usize);
        let (x0, y0) = ((sx0 as usize).min(w), (sy0 as usize).min(h));
        let (x1, y1) = ((sx1 as usize).min(w), (sy1 as usize).min(h));
        if x0 >= x1 || y0 >= y1 {
            self.px.fill([0; 4]);
            return;
        }
        if y0 > 0 {
            self.px[..y0 * w].fill([0; 4]);
        }
        if x0 > 0 || x1 < w {
            for row in self.px[y0 * w..y1 * w].chunks_exact_mut(w) {
                row[..x0].fill([0; 4]);
                row[x1..].fill([0; 4]);
            }
        }
        if y1 < h {
            self.px[y1 * w..].fill([0; 4]);
        }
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

    fn retained_bytes(&self) -> usize {
        self.px.capacity() * std::mem::size_of::<[u16; 4]>()
    }

    #[inline]
    fn texel(&self, x: u32, y: u32) -> [f32; 4] {
        f16_bits_to_f32x4(self.px[(y * self.w + x) as usize])
    }

    /// A linear-filtered sample at `uv`, clamped to the edge, as the pyramid's sampler takes it.
    #[cfg(test)]
    fn sample(&self, uv: [f32; 2]) -> [f32; 4] {
        bilinear(uv, self.w, self.h, |x, y| self.texel(x, y))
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

impl Axis {
    #[inline(always)]
    fn same_bits(self, other: Self) -> bool {
        self.i0 == other.i0 && self.i1 == other.i1 && self.f.to_bits() == other.f.to_bits()
    }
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

#[cfg(test)]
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
fn rows(exec: &dyn Exec, out: &mut Level, y0: u32, y1: u32, row: &(dyn Fn(u32, &mut [[u16; 4]]) + Sync)) {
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

/// Single O(1) retained backdrop-blur output slot in [`BlurScratch`], tagged with the instance
/// index whose phase it serves.
#[derive(Default)]
pub(super) struct BlurredSlot {
    valid: bool,
    instance: u32,
    blurred: Blurred,
}

impl BlurredSlot {
    #[inline]
    pub(super) fn valid_for(&self, instance: u32) -> Option<&Blurred> {
        (self.valid && self.instance == instance).then_some(&self.blurred)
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
    let coarse_texel = |x: u32, y: u32| src.texel(x, y);
    let fine_texel = |x: u32, y: u32| fine.texel(x, y);
    rows(exec, out, sy0, sy1, &|ty, row| {
        let ay = &ys[(ty - sy0) as usize];
        let add = |a: [f32; 4], b: [f32; 4]| -> [f32; 4] { std::array::from_fn(|c| a[c] + b[c]) };
        let scale = |a: [f32; 4], k: f32| a.map(|v| v * k);
        let eval_col = |x: &Axis| {
            [
                tap(x, &ay.0[0], coarse_texel),
                tap(x, &ay.0[1], coarse_texel),
                tap(x, &ay.0[2], coarse_texel),
            ]
        };
        let mut prev_coarse: [Option<([Axis; 3], [[[f32; 4]; 3]; 3])>; 2] = [None, None];
        for (tx, ax) in (sx0..sx1).zip(xs) {
            let slot = ((tx - sx0) & 1) as usize;
            let cols = match prev_coarse[slot] {
                Some((pax, pcols)) if ax.0[0].same_bits(pax[1]) && ax.0[1].same_bits(pax[2]) => {
                    [pcols[1], pcols[2], eval_col(&ax.0[2])]
                }
                _ => [eval_col(&ax.0[0]), eval_col(&ax.0[1]), eval_col(&ax.0[2])],
            };
            prev_coarse[slot] = Some((ax.0, cols));
            // `fs_up`'s sums, in its exact order: `cols[dx][dy]` at offset `(dx, dy)` in `−1..=1`.
            let mut c = scale(cols[1][1], shader_consts::BACKDROP_UP_CENTER_WEIGHT);
            c = add(
                c,
                scale(
                    add(add(add(cols[2][1], cols[0][1]), cols[1][2]), cols[1][0]),
                    shader_consts::BACKDROP_UP_AXIAL_WEIGHT,
                ),
            );
            c = add(c, add(add(add(cols[2][2], cols[0][0]), cols[2][0]), cols[0][2]));
            let c = c.map(|v| v / shader_consts::BACKDROP_UP_DIVISOR);
            let f = tap(&ax.1, &ay.1, fine_texel);
            row[tx as usize] =
                f32x4_to_f16_bits(std::array::from_fn(|ch| f[ch] * (1.0 - weight) + c[ch] * weight));
        }
    });
}

/// Reusable O(1) backdrop-blur pyramid, axis-tap, and single output-slot buffers retained on
/// [`CpuPainter`](super::CpuPainter) across dirty blur frames and released on trim/rest.
pub(super) struct BlurScratch {
    current: BlurredSlot,
    down: Vec<Level>,
    up_a: Level,
    up_b: Level,
    down_xs: Vec<[Axis; 5]>,
    down_ys: Vec<[Axis; 5]>,
    up_axes: UpAxes,
    gauge: procwatch::Lease,
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    used_since_trim: bool,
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

impl Default for BlurScratch {
    fn default() -> Self {
        Self {
            current: BlurredSlot::default(),
            down: Vec::new(),
            up_a: Level::default(),
            up_b: Level::default(),
            down_xs: Vec::new(),
            down_ys: Vec::new(),
            up_axes: UpAxes::default(),
            gauge: procwatch::Lease::empty(&CPU_BLUR_GAUGE),
            used_since_trim: false,
            peak_down_levels: 0,
            peak_down_xs: 0,
            peak_down_ys: 0,
        }
    }
}

impl BlurScratch {
    /// Marks the retained blur output slot invalid for the start of a new raster call without
    /// releasing its capacity or marking the scratch active.
    pub(super) fn begin_frame(&mut self) {
        self.current.valid = false;
    }

    /// Invalidates the current output slot when a blur phase has no dirty tiles to composite.
    #[inline]
    pub(super) fn clear_current(&mut self) {
        self.current.valid = false;
    }

    #[inline]
    pub(super) fn current(&self) -> &BlurredSlot {
        &self.current
    }

    /// Blurs the window's pixels under `rec` into the single O(1) slot tagged with `instance`:
    /// `window(x, y)` reads premultiplied pixel `(x, y)` directly inside the multi-threaded
    /// downsample pass (zero full-region pixel cache copy).
    pub(super) fn compute(
        &mut self,
        instance: u32,
        rec: &Record,
        viewport: (u32, u32),
        exec: &dyn Exec,
        window: impl Fn(u32, u32) -> [f32; 4] + Sync,
    ) {
        self.used_since_trim = true;
        self.current.valid = false;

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
                    &mut self.current.blurred.up
                } else {
                    &mut self.down[0]
                };
                out.prepare(w, h);
                if rec.levels == 0 {
                    out.zero_outside((sx0, sy0, sx1, sy1));
                }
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
                let xs = &self.down_xs;
                let ys = &self.down_ys;
                rows(exec, out, sy0, sy1, &|ty, row| {
                    down13_row(row, sx0, xs, &ys[(ty - sy0) as usize], &window);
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
                let texel = |x: u32, y: u32| src.texel(x, y);
                rows(exec, out, sy0, sy1, &|ty, row| {
                    down13_row(row, sx0, xs, &ys[(ty - sy0) as usize], texel);
                });
            }
        }

        if rec.levels == 0 {
            self.current.blurred.place = [rec.origin[0], rec.origin[1], extent[0], extent[1]];
            self.current.instance = instance;
            self.current.valid = true;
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
                let out_scissor = geom.scissor;
                let out = &mut self.current.blurred.up;
                run_up_pass(exec, src, fine, out, &mut self.up_axes, geom);
                out.zero_outside(out_scissor);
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
        self.current.blurred.place = [rec.origin[0], rec.origin[1], extent[0], extent[1]];
        self.current.instance = instance;
        self.current.valid = true;
        self.release_oversized_intermediates();
    }

    /// Drops intermediate blur buffers (`down`, `up_a`, `up_b`) whose backing exceeds
    /// [`MAX_RETAINED_BLUR_BUF_BYTES`] immediately after a blur finishes.
    fn release_oversized_intermediates(&mut self) {
        for lvl in &mut self.down {
            lvl.release_if_oversized();
        }
        self.up_a.release_if_oversized();
        self.up_b.release_if_oversized();
    }

    /// Finishes a raster call after all blur phases have composited, releasing the output slot
    /// when its backing exceeds [`MAX_RETAINED_BLUR_BUF_BYTES`] and syncing `CPU_BLUR_GAUGE`.
    pub(super) fn end_frame(&mut self) {
        if self.current.blurred.up.px.capacity() > MAX_RETAINED_BLUR_TEXELS {
            self.current.valid = false;
            self.current.blurred.up.release();
        }
        self.sync_gauge();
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
        self.current.valid = false;
        self.current.blurred.up.trim_unused();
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
        self.sync_gauge();
    }

    /// Releases every retained blur buffer to zero capacity on window rest or buffer forget.
    pub(super) fn release_all(&mut self) {
        self.current.valid = false;
        self.current.blurred.up.release();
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
        self.peak_down_levels = 0;
        self.peak_down_xs = 0;
        self.peak_down_ys = 0;
        self.sync_gauge();
    }

    pub(super) fn retained_bytes(&self) -> usize {
        let down_px: usize = self.down.iter().map(Level::retained_bytes).sum();
        self.current.blurred.up.retained_bytes()
            + self.down.capacity() * std::mem::size_of::<Level>()
            + down_px
            + self.up_a.retained_bytes()
            + self.up_b.retained_bytes()
            + (self.down_xs.capacity() + self.down_ys.capacity()) * std::mem::size_of::<[Axis; 5]>()
            + self.up_axes.retained_bytes()
    }

    fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            let bytes = self.retained_bytes();
            self.gauge.set(bytes);
        }
    }
}

/// Evaluates `fs_down`'s 13 taps along one scanline, reusing the 8 overlapping taps from `tx - 1`
/// whenever the shifted x-axes are bit-identical and preserving `jimenez_down13`'s exact order.
#[inline]
fn down13_row(
    row: &mut [[u16; 4]],
    sx0: u32,
    xs: &[[Axis; 5]],
    ay: &[Axis; 5],
    texel: impl Fn(u32, u32) -> [f32; 4],
) {
    let mut prev: Option<([Axis; 5], [[f32; 4]; 13])> = None;
    for (i, ax) in xs.iter().enumerate() {
        let taps = match prev {
            Some((pax, pt))
                if ax[0].same_bits(pax[2])
                    && ax[2].same_bits(pax[4])
                    && ax[1].same_bits(pax[3]) =>
            {
                [
                    pt[1], pt[2], tap(&ax[4], &ay[0], &texel),
                    pt[4], tap(&ax[3], &ay[1], &texel),
                    pt[6], pt[7], tap(&ax[4], &ay[2], &texel),
                    pt[9], tap(&ax[3], &ay[3], &texel),
                    pt[11], pt[12], tap(&ax[4], &ay[4], &texel),
                ]
            }
            _ => [
                tap(&ax[0], &ay[0], &texel), tap(&ax[2], &ay[0], &texel), tap(&ax[4], &ay[0], &texel),
                tap(&ax[1], &ay[1], &texel), tap(&ax[3], &ay[1], &texel),
                tap(&ax[0], &ay[2], &texel), tap(&ax[2], &ay[2], &texel), tap(&ax[4], &ay[2], &texel),
                tap(&ax[1], &ay[3], &texel), tap(&ax[3], &ay[3], &texel),
                tap(&ax[0], &ay[4], &texel), tap(&ax[2], &ay[4], &texel), tap(&ax[4], &ay[4], &texel),
            ],
        };
        prev = Some((*ax, taps));
        row[sx0 as usize + i] = f32x4_to_f16_bits(crate::render::backdrop_blur::jimenez_down13(taps));
    }
}

#[cfg(test)]
#[path = "backdrop_tests.rs"]
mod tests;
