//! Fire and smoke simulation: one small stable-fluids grid per simulated fire layer (shaders/firesim.wgsl).
//!
//! `FxRenderer::prepare` plans each grid's steps for the frame (fixed 1/60 s steps, capped, so the
//! look doesn't depend on frame rate), `FxRenderer::simulate` records them as compute dispatches,
//! and the fire layer samples the resulting state texture.

use crate::*;

const DT: f32 = 1.0 / 60.0;
const JACOBI: usize = 14;
/// Steps per frame while playing; beyond it the sim skips time instead of stalling the frame.
const MAX_STEPS: usize = 4;
/// Fixed 1/60 s steps for a full 1.2 s warmup (72 × 1/60 s = 1.2 s).
const WARMUP_STEPS: usize = 72;
/// Per-frame warmup step budget in amortized mode: 6 × 19 = 114 dispatches/frame/grid (down from
/// 72 × 19 = 1,368 synchronously), finishing full 1.2 s warmup in 12 frames.
const WARMUP_STEPS_PER_FRAME: usize = 6;
/// Extra unrendered frames a recently occluded fire grid is retained before eviction so brief
/// off-screen clipping or visibility toggles do not discard state and re-warm from scratch.
const GRID_GRACE_FRAMES: u64 = 8;
/// Soft cell-count target driving the default `[MIN_CELL_PT, SOFT_MAX_CELL_PT]` cell size.
const TARGET_CELLS: f64 = 16_000.0;
/// Hard per-grid cell-count cap so oversized domains coarsen `cell` instead of growing unboundedly.
const MAX_CELLS: u32 = 65_536;
const MIN_CELL_PT: f64 = 1.0;
const SOFT_MAX_CELL_PT: f64 = 3.0;
const MIN_GRID_AXIS: u32 = 8;
const MAX_GRID_AXIS: u32 = 512;
/// Maximum cell-size coarsening ratio allowed when reusing an existing grid across domain resizes
/// (e.g. animated flame height). Beyond this, a fresh grid at the ideal resolution is allocated.
const MAX_REUSE_CELL_RATIO: f64 = 1.75;
/// Maximum allocated-to-desired cell count ratio allowed when reusing a grid after shrinking.
const MAX_REUSE_AREA_RATIO: u64 = 3;
const SLOTS: usize = 80;
const SLOT: usize = 256;

const _: () = {
    assert!(JACOBI >= 2 && JACOBI.is_multiple_of(2));
    assert!(WARMUP_STEPS <= SLOTS);
    assert!(WARMUP_STEPS_PER_FRAME >= 1 && WARMUP_STEPS_PER_FRAME <= WARMUP_STEPS);
    assert!(MAX_STEPS >= 1 && MAX_STEPS <= SLOTS);
    assert!(MIN_GRID_AXIS * MIN_GRID_AXIS <= MAX_CELLS);
};

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct SimUniform {
    pub(crate) dims: [f32; 4],
    pub(crate) origin: [f32; 4],
    pub(crate) shape: [f32; 4],
    pub(crate) shape2: [f32; 4],
    pub(crate) fire: [f32; 4],
    pub(crate) fire2: [f32; 4],
}

const _: () = {
    assert!(std::mem::size_of::<SimUniform>() == 96);
    assert!(std::mem::offset_of!(SimUniform, dims) == 0);
    assert!(std::mem::offset_of!(SimUniform, origin) == 16);
    assert!(std::mem::offset_of!(SimUniform, shape) == 32);
    assert!(std::mem::offset_of!(SimUniform, shape2) == 48);
    assert!(std::mem::offset_of!(SimUniform, fire) == 64);
    assert!(std::mem::offset_of!(SimUniform, fire2) == 80);
};

/// Which fire a grid serves: grids are matched by `(seed, style)` and serve one fire per frame.
/// Domain resizes within tolerance reuse the grid by scaling `cell` instead of resetting warmup.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Claim {
    key: (u32, u32),
    /// Allocated texture dimensions `[nx, ny]` of this grid.
    n: [u32; 2],
    /// Reference point (pt) where the fire last claimed the grid (bottom-center of `domain`, so
    /// animating flame height keeps distance at 0).
    origin: [f32; 2],
    /// The frame it last claimed the grid.
    used: u64,
}

impl Claim {
    /// Keep a recently occluded grid alive for `GRID_GRACE_FRAMES` missed frames so brief
    /// off-screen clipping or visibility toggles resume without re-running warmup.
    fn alive(&self, frame: u64) -> bool {
        frame.saturating_sub(self.used) <= 1 + GRID_GRACE_FRAMES
    }
}

#[inline]
fn safe_dim(v: f32) -> f64 {
    if v.is_finite() { f64::from(v).max(1.0) } else { 1.0 }
}

/// Cell size (pt) that covers `domain` using an existing grid of resolution `cand_n`, or `None`
/// when reusing `cand_n` would stretch cells past `MAX_REUSE_CELL_RATIO` or keep more than
/// `MAX_REUSE_AREA_RATIO`× as many cells as `desired_n`.
fn reuse_cell(domain: Rect, cand_n: [u32; 2], desired_n: [u32; 2], desired_cell: f32) -> Option<f32> {
    if cand_n == desired_n {
        return Some(desired_cell);
    }
    let w = safe_dim(domain.w);
    let h = safe_dim(domain.h);
    let needed = (w / f64::from(cand_n[0])).max(h / f64::from(cand_n[1]));
    let cell = needed.max(MIN_CELL_PT);
    let desired = f64::from(desired_cell);
    if !cell.is_finite() || !desired.is_finite() || cell > desired * MAX_REUSE_CELL_RATIO {
        return None;
    }
    let cand_cells = u64::from(cand_n[0]) * u64::from(cand_n[1]);
    let desired_cells = u64::from(desired_n[0]) * u64::from(desired_n[1]);
    if cand_cells > desired_cells.saturating_mul(MAX_REUSE_AREA_RATIO) {
        return None;
    }
    let cell_f32 = cell as f32;
    (cell_f32.is_finite() && cell_f32 > 0.0).then_some(cell_f32)
}

/// The grid a fire with `key` at `origin` takes this frame: an unclaimed compatible grid with the
/// same `(seed, style)`, preferring nearest origin, then exact dimension match, then recency.
/// Returns `(index, cell)` or `None` to allocate a new grid at `desired_n`.
fn pick(
    claims: impl Iterator<Item = Claim>,
    key: (u32, u32),
    origin: [f32; 2],
    domain: Rect,
    desired_n: [u32; 2],
    desired_cell: f32,
    frame: u64,
) -> Option<(usize, f32)> {
    let dist = |c: &Claim| (c.origin[0] - origin[0]).powi(2) + (c.origin[1] - origin[1]).powi(2);
    claims
        .enumerate()
        .filter(|(_, c)| c.key == key && c.used != frame)
        .filter_map(|(i, c)| reuse_cell(domain, c.n, desired_n, desired_cell).map(|cell| (i, c, cell)))
        .min_by(|a, b| {
            dist(&a.1)
                .total_cmp(&dist(&b.1))
                .then_with(|| (a.1.n != desired_n).cmp(&(b.1.n != desired_n)))
                .then_with(|| frame.saturating_sub(a.1.used).cmp(&frame.saturating_sub(b.1.used)))
        })
        .map(|(i, _, cell)| (i, cell))
}

/// Choose cell size (pt) and grid resolution `[nx, ny]` covering `domain`.
/// Preserves the 16k-cell target with `cell` in `[1, 3]` pt for typical domains, raising `cell`
/// above 3 pt only when needed to enforce `MAX_GRID_AXIS` and `MAX_CELLS`.
fn grid_layout(domain: Rect) -> ([u32; 2], f32) {
    let w = safe_dim(domain.w);
    let h = safe_dim(domain.h);
    let area = w * h;
    let soft = (area / TARGET_CELLS).sqrt().clamp(MIN_CELL_PT, SOFT_MAX_CELL_PT);
    let area_floor = (area / f64::from(MAX_CELLS)).sqrt();
    let axis_floor = w.max(h) / f64::from(MAX_GRID_AXIS);
    let mut cell = soft.max(area_floor).max(axis_floor);
    let dims = |c: f64| -> [u32; 2] {
        [
            ((w / c).ceil() as u32).clamp(MIN_GRID_AXIS, MAX_GRID_AXIS),
            ((h / c).ceil() as u32).clamp(MIN_GRID_AXIS, MAX_GRID_AXIS),
        ]
    };
    let mut n = dims(cell);
    // `ceil` can nudge a boundary grid slightly over `MAX_CELLS` (e.g. 257×257 = 66,049).
    let max_cells = u64::from(MAX_CELLS);
    if u64::from(n[0]) * u64::from(n[1]) > max_cells {
        let cells = (u64::from(n[0]) * u64::from(n[1])) as f64;
        cell *= (cells / max_cells as f64).sqrt();
        n = dims(cell);
        while u64::from(n[0]) * u64::from(n[1]) > max_cells {
            cell *= 1.01;
            n = dims(cell);
        }
    }
    let cell_f32 = cell as f32;
    (n, if cell_f32.is_finite() && cell_f32 > 0.0 { cell_f32 } else { f32::MAX })
}

/// Per-grid simulation time state, committed only when `Sims::record` encodes the planned steps.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct SimClock {
    /// Sim time of `views[cur]`; `None` until the first step is recorded.
    t: Option<f32>,
    /// Last scheduled target time (or initial anchor while frozen during warmup), used to detect
    /// backwards time jumps even mid-warmup while `t < target`.
    target: Option<f32>,
    /// Remaining fixed `DT` warmup steps before entering steady-state `MAX_STEPS` cadence.
    warmup_remaining: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Scheduled {
    steps: usize,
    start: Start,
    /// Anchor time such that step `k` (`0..steps`) runs at `step_time(anchor, tail_steps, k)`.
    anchor: f32,
    /// Steps remaining until `anchor` before this batch (`>= steps`).
    tail_steps: usize,
    /// Clock state to commit once the planned steps are recorded.
    next: SimClock,
}

#[cfg(test)]
impl Scheduled {
    /// Sim time immediately before the first step in this batch.
    fn t0(self) -> f32 {
        self.anchor - self.tail_steps as f32 * DT
    }
}

/// Sim time passed to `firesim.wgsl` for step `k` (`0..steps`).
/// Computing backwards from `anchor` guarantees 0-ULP identical timestamps whether a 72-step warmup
/// runs in one synchronous pass or across multiple amortized frames at a fixed anchor time.
#[inline]
fn step_time(anchor: f32, tail_steps: usize, k: usize) -> f32 {
    anchor - (tail_steps - 1 - k) as f32 * DT
}

/// Steps to run for a grid at `clock` to reach `target`, honoring `warmup_budget` per frame.
/// New grids and backwards time jumps reset and warm up for `WARMUP_STEPS` (72 fixed 1/60 s steps =
/// 1.2 s), emitting at most `warmup_budget` steps per frame (`6` by default, `72` when synchronous
/// warmup is enabled). Frozen (`reduced_motion`) grids report `is_animating() == false` so
/// event-driven hosts stop ticking after frame 1 and should not animate a rising warmup ramp: they
/// always settle in a single pass using the full `WARMUP_STEPS` budget and then stop. Non-finite
/// `target` values fall back to the last finite clock time (or `0.0`) to prevent poisoning. Once
/// settled (`warmup_remaining == 0`), hitches run at most `MAX_STEPS` and skip the rest.
fn schedule(clock: SimClock, target: f32, frozen: bool, warmup_budget: usize) -> Scheduled {
    let target = if target.is_finite() {
        target
    } else {
        clock.target.filter(|v| v.is_finite()).or_else(|| clock.t.filter(|v| v.is_finite())).unwrap_or(0.0)
    };
    let budget = if frozen { WARMUP_STEPS } else { warmup_budget.clamp(1, WARMUP_STEPS) };
    match (clock.t, clock.target) {
        (Some(t), _) if frozen && clock.warmup_remaining == 0 => Scheduled {
            steps: 0,
            start: Start::Continue,
            anchor: t,
            tail_steps: 0,
            next: clock,
        },
        (Some(t), tgt) if frozen => {
            let tail_steps = clock.warmup_remaining;
            let anchor = tgt.filter(|v| v.is_finite()).unwrap_or(t + tail_steps as f32 * DT);
            let steps = tail_steps.min(budget);
            let rem = tail_steps - steps;
            let t_end = anchor - rem as f32 * DT;
            Scheduled {
                steps,
                start: Start::Continue,
                anchor,
                tail_steps,
                next: SimClock { t: Some(t_end), target: Some(anchor), warmup_remaining: rem },
            }
        }
        (Some(_), Some(pt)) if clock.warmup_remaining > 0 && target >= pt - 1e-4 => {
            let tail_steps = clock.warmup_remaining;
            let anchor = target.max(pt);
            let steps = tail_steps.min(budget);
            let rem = tail_steps - steps;
            let t_end = anchor - rem as f32 * DT;
            Scheduled {
                steps,
                start: Start::Continue,
                anchor,
                tail_steps,
                next: SimClock { t: Some(t_end), target: Some(anchor), warmup_remaining: rem },
            }
        }
        (Some(t), _) if clock.warmup_remaining == 0 && target >= t - 1e-4 => {
            let due = ((target - t) / DT + 1e-3).floor().max(0.0) as usize;
            let steps = due.min(MAX_STEPS);
            let next = if steps == 0 {
                clock
            } else {
                SimClock { t: Some(target), target: Some(target), warmup_remaining: 0 }
            };
            Scheduled { steps, start: Start::Continue, anchor: target, tail_steps: steps, next }
        }
        _ => {
            let tail_steps = WARMUP_STEPS;
            let steps = tail_steps.min(budget);
            let rem = tail_steps - steps;
            let t_end = target - rem as f32 * DT;
            Scheduled {
                steps,
                start: Start::Reset,
                anchor: target,
                tail_steps,
                next: SimClock { t: Some(t_end), target: Some(target), warmup_remaining: rem },
            }
        }
    }
}

/// Whether a planned run continues from the grid's last state or clears it on the first step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Start {
    Continue,
    Reset,
}

impl Start {
    fn is_reset(self) -> bool {
        matches!(self, Start::Reset)
    }
}

struct Grid {
    claim: Claim,
    n: [u32; 2],
    views: [wgpu::TextureView; 2],
    binds: [[wgpu::BindGroup; 7]; 2],
    uniforms: wgpu::Buffer,
    /// Which state texture holds the latest step.
    cur: usize,
    clock: SimClock,
    phase: Phase,
}

/// What a grid is doing this frame. `begin_frame` puts every grid back to `Idle`.
#[derive(Clone, Copy)]
enum Phase {
    /// Nothing planned this frame: `views[cur]` is already what the layer samples.
    Idle,
    /// Steps are due but not yet recorded, so `views[cur]` is the state before them.
    Planned(Plan),
    /// Recorded this frame; `cur` already points at the newest state.
    Stepped,
}

#[derive(Clone, Copy)]
struct Plan {
    /// At least one step (`1..=SLOTS`).
    steps: usize,
    start: Start,
    anchor: f32,
    tail_steps: usize,
    next: SimClock,
    u: SimUniform,
}

pub(crate) const PIPELINE_COUNT: usize = 6;

pub(crate) struct Sims {
    pipes: [wgpu::ComputePipeline; PIPELINE_COUNT],
    bgl: wgpu::BindGroupLayout,
    grids: Vec<Grid>,
    frame: u64,
    /// When true, run all `WARMUP_STEPS` synchronously on frame 1 (for headless snapshots).
    sync_warmup: bool,
    /// One grid's step uniforms, reused across frames.
    bytes: Vec<u8>,
}

const CURL: usize = 0;
const FORCES: usize = 1;
const DIV: usize = 2;
const JAC: usize = 3;
const PROJECT: usize = 4;
const ADVECT: usize = 5;

impl Sims {
    pub fn new(device: &wgpu::Device, cache: Option<&wgpu::PipelineCache>, sync_warmup: bool) -> Sims {
        let cs = wgpu::ShaderStages::COMPUTE;
        let e = |binding, ty| wgpu::BindGroupLayoutEntry { binding, visibility: cs, ty, count: None };
        let tex = wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: false },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        };
        let store = |format| wgpu::BindingType::StorageTexture {
            access: wgpu::StorageTextureAccess::WriteOnly,
            format,
            view_dimension: wgpu::TextureViewDimension::D2,
        };
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("fx firesim"),
            entries: &[
                e(0, wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: true, min_binding_size: None }),
                e(1, tex),
                e(3, store(wgpu::TextureFormat::Rgba16Float)),
                e(4, tex),
                e(5, tex),
                e(6, store(wgpu::TextureFormat::R32Float)),
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("fx firesim"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("fx firesim"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/firesim.wgsl").into()),
        });
        let pipe = |entry: &str| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: Some(&layout),
                module: &module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache,
            })
        };
        Sims {
            pipes: [pipe("curl"), pipe("forces"), pipe("divergence"), pipe("jacobi"), pipe("project"), pipe("advect")],
            bgl,
            grids: Vec::new(),
            frame: 0,
            sync_warmup,
            bytes: Vec::new(),
        }
    }

    pub fn set_sync_warmup(&mut self, sync: bool) {
        self.sync_warmup = sync;
    }

    fn warmup_budget(&self) -> usize {
        if self.sync_warmup { WARMUP_STEPS } else { WARMUP_STEPS_PER_FRAME }
    }

    pub fn warming_up(&self) -> bool {
        self.grids.iter().any(|g| {
            g.claim.used == self.frame
                && match g.phase {
                    Phase::Planned(plan) => plan.next.warmup_remaining > 0 || g.clock.warmup_remaining > 0 || plan.start.is_reset(),
                    Phase::Idle | Phase::Stepped => g.clock.warmup_remaining > 0,
                }
        })
    }

    pub fn begin_frame(&mut self) {
        self.frame += 1;
        let f = self.frame;
        self.grids.retain(|g| g.claim.alive(f));
        for g in &mut self.grids {
            g.phase = Phase::Idle;
        }
    }

    /// Find or make the grid for a fire layer covering `domain` (pt) and plan this frame's steps.
    /// Call once per fire per frame, after `begin_frame`.
    /// Returns the grid index (see `final_view`) and the grid's extent in pt (whole cells, so a
    /// little larger than `domain`).
    pub fn plan(&mut self, device: &wgpu::Device, layer: &FxLayer, p: &FireParams, domain: Rect, frozen: bool) -> (usize, [f32; 2]) {
        let (desired_n, desired_cell) = grid_layout(domain);
        let key = (layer.seed, p.style as u32);
        let origin = [domain.x + domain.w * 0.5, domain.y + domain.h];
        let (idx, n, cell) = match pick(self.grids.iter().map(|g| g.claim), key, origin, domain, desired_n, desired_cell, self.frame) {
            Some((i, cell)) => (i, self.grids[i].n, cell),
            None => {
                let claim = Claim { key, n: desired_n, origin, used: self.frame };
                self.grids.push(self.grid(device, desired_n, claim));
                (self.grids.len() - 1, desired_n, desired_cell)
            }
        };
        let warmup_budget = self.warmup_budget();
        let g = &mut self.grids[idx];
        g.claim = Claim { key, n, origin, used: self.frame };
        let sched = schedule(g.clock, layer.time, frozen, warmup_budget);
        let s = layer.shape;
        let r = s.rect;
        let speed = (p.speed / 1.5).max(0.05);
        // Rise speed and buoyancy set how fast it climbs; cooling sets where the visible tips end
        // (the flame is visible until T falls to ~0.15, after about 1.9 / cooling seconds).
        let rise = (p.height * 2.2).clamp(20.0, 140.0) * speed.sqrt();
        // Visible until T falls to ~0.35: ln(1 / 0.35) / (height / rise).
        let cooling = 1.15 * rise / p.height.max(4.0);
        let u = SimUniform {
            dims: [n[0] as f32, n[1] as f32, cell, DT],
            origin: [domain.x, domain.y, 0.0, 0.0],
            shape: [r.x + r.w * 0.5, r.y + r.h * 0.5, r.w * 0.5, r.h * 0.5],
            shape2: [s.radius, (layer.seed % 65_536) as f32, rise, p.scale.max(2.0)],
            fire: [rise * 3.0, cooling, p.smoke.max(0.0) * 0.6, 0.25 + 0.6 * p.warp],
            fire2: [rise * (0.3 + 1.5 * p.swirl), speed, 1.4, 2.0],
        };
        g.phase = if sched.steps == 0 {
            Phase::Idle
        } else {
            Phase::Planned(Plan {
                steps: sched.steps,
                start: sched.start,
                anchor: sched.anchor,
                tail_steps: sched.tail_steps,
                next: sched.next,
                u,
            })
        };
        (idx, [n[0] as f32 * cell, n[1] as f32 * cell])
    }

    /// The state view a grid's layer should sample this frame (after its planned steps).
    pub fn final_view(&self, i: usize) -> &wgpu::TextureView {
        let g = &self.grids[i];
        let steps = match g.phase {
            Phase::Planned(p) => p.steps,
            Phase::Idle | Phase::Stepped => 0,
        };
        &g.views[g.cur ^ (steps & 1)]
    }

    pub fn pending(&self) -> bool {
        self.grids.iter().any(|g| matches!(g.phase, Phase::Planned(_)))
    }

    pub fn record(&mut self, staging: Option<&rune_staging::Staging>, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, timestamps: Option<wgpu::ComputePassTimestampWrites<'_>>) -> bool {
        if !self.pending() {
            return false;
        }
        for g in &self.grids {
            let Phase::Planned(plan) = g.phase else { continue };
            let bytes = &mut self.bytes;
            bytes.clear();
            bytes.resize(plan.steps * SLOT, 0);
            for k in 0..plan.steps {
                let mut u = plan.u;
                u.origin[2] = step_time(plan.anchor, plan.tail_steps, k);
                u.origin[3] = if plan.start.is_reset() && k == 0 { 1.0 } else { 0.0 };
                bytes[k * SLOT..k * SLOT + std::mem::size_of::<SimUniform>()].copy_from_slice(bytemuck::bytes_of(&u));
            }
            match staging {
                Some(s) => s.write_buffer(&g.uniforms, 0, bytes),
                None => queue.write_buffer(&g.uniforms, 0, bytes),
            }
        }
        if let Some(s) = staging { s.flush(encoder); }
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("fx firesim"), timestamp_writes: timestamps });
        for g in &mut self.grids {
            let Phase::Planned(plan) = g.phase else { continue };
            let wg = [g.n[0].div_ceil(8), g.n[1].div_ceil(8)];
            for k in 0..plan.steps {
                let off = (k * SLOT) as u32;
                let b = &g.binds[g.cur];
                let mut run = |pipe: usize, bind: &wgpu::BindGroup| {
                    pass.set_pipeline(&self.pipes[pipe]);
                    pass.set_bind_group(0, bind, &[off]);
                    pass.dispatch_workgroups(wg[0], wg[1], 1);
                };
                run(CURL, &b[0]);
                run(FORCES, &b[1]);
                run(DIV, &b[2]);
                for j in 0..JACOBI {
                    run(JAC, &b[3 + (j & 1)]);
                }
                run(PROJECT, &b[5]);
                run(ADVECT, &b[6]);
                g.cur ^= 1;
            }
            g.clock = plan.next;
            g.phase = Phase::Stepped;
        }
        true
    }

    fn grid(&self, device: &wgpu::Device, n: [u32; 2], claim: Claim) -> Grid {
        let tex = |label, format| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: n[0], height: n[1], depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
        };
        let views = [
            tex("fx sim state a", wgpu::TextureFormat::Rgba16Float).create_view(&Default::default()),
            tex("fx sim state b", wgpu::TextureFormat::Rgba16Float).create_view(&Default::default()),
        ];
        // Scalars: curl, divergence, pressure ping-pong.
        let r: Vec<wgpu::TextureView> = ["fx sim curl", "fx sim div", "fx sim p0", "fx sim p1"]
            .iter()
            .map(|l| tex(l, wgpu::TextureFormat::R32Float).create_view(&Default::default()))
            .collect();
        let (curl, div, p0, p1) = (&r[0], &r[1], &r[2], &r[3]);
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("fx sim params"),
            size: (SLOTS * SLOT) as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind = |s_in: &wgpu::TextureView, s_out: &wgpu::TextureView, a: &wgpu::TextureView, b: &wgpu::TextureView, out: &wgpu::TextureView| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("fx firesim"),
                layout: &self.bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &uniforms, offset: 0, size: wgpu::BufferSize::new(std::mem::size_of::<SimUniform>() as u64) }),
                    },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(s_in) },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(s_out) },
                    wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(a) },
                    wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(b) },
                    wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::TextureView(out) },
                ],
            })
        };
        // Starting from state X (other one Y), a step ends in Y:
        // curl X->c, forces X->Y, div Y->d, jacobi p0<->p1 (even count: ends in p0), project Y->X, advect X->Y.
        let set = |x: &wgpu::TextureView, y: &wgpu::TextureView| {
            [
                bind(x, y, p1, div, curl),
                bind(x, y, curl, div, p1),
                bind(y, x, curl, p0, div),
                bind(y, x, p0, div, p1),
                bind(y, x, p1, div, p0),
                bind(y, x, p0, div, curl),
                bind(x, y, curl, div, p1),
            ]
        };
        let binds = [set(&views[0], &views[1]), set(&views[1], &views[0])];
        Grid {
            claim,
            n,
            views,
            binds,
            uniforms,
            cur: 0,
            clock: SimClock { t: None, target: None, warmup_remaining: WARMUP_STEPS },
            phase: Phase::Idle,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `Sims::plan`'s bookkeeping without the GPU.
    fn claim_domain(grids: &mut Vec<Claim>, key: (u32, u32), origin: [f32; 2], domain: Rect, frame: u64) -> (usize, f32) {
        let (desired_n, desired_cell) = grid_layout(domain);
        let (i, n, cell) = match pick(grids.iter().copied(), key, origin, domain, desired_n, desired_cell, frame) {
            Some((i, cell)) => (i, grids[i].n, cell),
            None => {
                grids.push(Claim { key, n: desired_n, origin, used: frame });
                (grids.len() - 1, desired_n, desired_cell)
            }
        };
        grids[i] = Claim { key, n, origin, used: frame };
        (i, cell)
    }

    const DISPATCHES_PER_STEP: usize = 5 + JACOBI;

    fn settled(t: f32) -> SimClock {
        SimClock { t: Some(t), target: Some(t), warmup_remaining: 0 }
    }

    #[test]
    fn identical_fires_get_their_own_grids_and_free_them_after_grace() {
        let key = (1, 0);
        let dom = Rect::new(0.0, 0.0, 40.0, 30.0);
        let mut grids = Vec::new();
        let (a, _) = claim_domain(&mut grids, key, [0.0, 0.0], dom, 1);
        let (b, _) = claim_domain(&mut grids, key, [300.0, 0.0], dom, 1);
        assert_ne!(a, b, "same seed and size, two grids");
        // Next frame, listed the other way round and moved a little: each keeps its grid.
        assert_eq!(claim_domain(&mut grids, key, [302.0, 1.0], dom, 2).0, b);
        assert_eq!(claim_domain(&mut grids, key, [1.0, 0.0], dom, 2).0, a);
        assert_eq!(grids.len(), 2);
        // The second fire vanishes after frame 2: retained across the grace window, then dropped.
        for f in 3..=(2 + GRID_GRACE_FRAMES) {
            assert_eq!(claim_domain(&mut grids, key, [1.0, 0.0], dom, f).0, a);
            grids.retain(|c| c.alive(f + 1));
            assert_eq!(grids.len(), 2, "grid b retained during grace frame {f}");
        }
        let expiry_frame = 2 + 1 + GRID_GRACE_FRAMES + 1;
        claim_domain(&mut grids, key, [1.0, 0.0], dom, expiry_frame - 1);
        grids.retain(|c| c.alive(expiry_frame));
        assert_eq!(grids.len(), 1);
        assert_eq!(grids[0].origin, [1.0, 0.0]);
    }

    #[test]
    fn animated_domain_height_reuses_grid_and_completes_warmup() {
        let key = (7, 0);
        let mut grids: Vec<Claim> = Vec::new();
        let mut clocks: Vec<SimClock> = Vec::new();
        let w = 509.5_f32;
        let base_y = 254.0_f32;
        // Mirrors an animated blaze sweeping height 64 -> 134 pt over 30 frames at 60 Hz.
        for f in 0..30u64 {
            let blaze = f as f32 / 29.0;
            let height = 64.0 + 70.0 * blaze;
            let h = (height * 2.6 + 16.0).max(182.4);
            let dom = Rect::new(0.0, base_y - h, w, h);
            let origin = [dom.x + dom.w * 0.5, dom.y + dom.h];
            let (idx, cell) = claim_domain(&mut grids, key, origin, dom, f + 1);
            if idx == clocks.len() {
                clocks.push(SimClock::default());
            }
            let n = grids[idx].n;
            assert!(f64::from(n[0]) * f64::from(cell) >= f64::from(w) * 0.999_99);
            assert!(f64::from(n[1]) * f64::from(cell) >= f64::from(h) * 0.999_99);
            let s = schedule(clocks[idx], (f + 1) as f32 * DT, false, WARMUP_STEPS_PER_FRAME);
            assert_eq!(s.start.is_reset(), f == 0, "frame {f} must not reset warmup");
            clocks[idx] = s.next;
        }
        assert_eq!(grids.len(), 1, "animated flame height must reuse one grid");
        assert_eq!(clocks[0].warmup_remaining, 0, "warmup must finish during animated resize");
        // Drastic shrink or growth outside tolerance allocates a new grid instead of stretching/wasting.
        let big = Rect::new(0.0, 0.0, 1440.0, 360.0);
        let small = Rect::new(0.0, 0.0, 64.0, 64.0);
        let (bn, bc) = grid_layout(big);
        let (sn, sc) = grid_layout(small);
        assert!(reuse_cell(small, bn, sn, sc).is_none(), "drastic shrink must reallocate");
        assert!(reuse_cell(big, sn, bn, bc).is_none(), "drastic growth must reallocate");
    }

    #[test]
    fn amortized_warmup_bounds_per_frame_budget_and_matches_sync_timestamps() {
        assert_eq!((1.2_f32 / DT).round() as usize, WARMUP_STEPS);
        assert_eq!(DISPATCHES_PER_STEP, 19);
        assert_eq!(WARMUP_STEPS_PER_FRAME * DISPATCHES_PER_STEP, 114);

        let target = 3.0;
        let sync = schedule(SimClock::default(), target, false, WARMUP_STEPS);
        assert!(sync.start.is_reset());
        assert_eq!(sync.steps, WARMUP_STEPS);
        assert_eq!(sync.next.warmup_remaining, 0);
        assert_eq!(sync.next.t, Some(target));
        let sync_times: Vec<u32> = (0..sync.steps).map(|k| step_time(sync.anchor, sync.tail_steps, k).to_bits()).collect();

        let mut clock = SimClock::default();
        let mut frames = 0usize;
        let mut amort_times = Vec::new();
        while frames == 0 || clock.warmup_remaining > 0 {
            let s = schedule(clock, target, false, WARMUP_STEPS_PER_FRAME);
            assert!((1..=WARMUP_STEPS_PER_FRAME).contains(&s.steps), "frame {frames} exceeded warmup budget: {}", s.steps);
            assert!(s.steps * DISPATCHES_PER_STEP <= 114);
            assert_eq!(s.start.is_reset(), frames == 0, "only frame 0 may reset");
            for k in 0..s.steps {
                amort_times.push(step_time(s.anchor, s.tail_steps, k).to_bits());
            }
            clock = s.next;
            frames += 1;
        }
        assert_eq!(frames, WARMUP_STEPS.div_ceil(WARMUP_STEPS_PER_FRAME));
        assert_eq!(amort_times.len(), WARMUP_STEPS);
        assert_eq!(amort_times, sync_times, "amortized timestamps must match sync warmup bit-for-bit");
        assert_eq!(clock, settled(target));
        // Once settled at the same timestamp, zero steps are scheduled.
        let idle = schedule(clock, target, false, WARMUP_STEPS_PER_FRAME);
        assert_eq!(idle.steps, 0);
        assert!(!idle.start.is_reset());
    }

    #[test]
    fn amortized_warmup_completes_across_framerates_and_hitches() {
        let expected_frames = WARMUP_STEPS.div_ceil(WARMUP_STEPS_PER_FRAME);
        for frame_dt in [DT * 0.5, DT, DT * 2.0, DT * 3.0, 10.0] {
            let mut clock = SimClock::default();
            let mut total_steps = 0usize;
            let mut prev_step_t = f32::NEG_INFINITY;
            let mut t = 1.0_f32;
            for f in 0..expected_frames {
                let s = schedule(clock, t, false, WARMUP_STEPS_PER_FRAME);
                assert!((1..=WARMUP_STEPS_PER_FRAME).contains(&s.steps));
                assert_eq!(s.start.is_reset(), f == 0);
                for k in 0..s.steps {
                    let st = step_time(s.anchor, s.tail_steps, k);
                    assert!(st > prev_step_t, "non-monotonic step time for dt={frame_dt}: {st} <= {prev_step_t}");
                    prev_step_t = st;
                }
                total_steps += s.steps;
                clock = s.next;
                if f + 1 < expected_frames {
                    assert!(clock.warmup_remaining > 0);
                    t += frame_dt;
                }
            }
            assert_eq!(total_steps, WARMUP_STEPS, "dt={frame_dt}");
            assert_eq!(clock.warmup_remaining, 0, "dt={frame_dt}");
            assert_eq!(clock.t, Some(t), "dt={frame_dt}");
            // Next frame is steady-state and capped by MAX_STEPS.
            let steady = schedule(clock, t + frame_dt, false, WARMUP_STEPS_PER_FRAME);
            assert!(!steady.start.is_reset());
            assert!(steady.steps <= MAX_STEPS);
        }
    }

    #[test]
    fn frozen_grid_settles_synchronously_in_one_frame_then_freezes() {
        let t0_anchor = 2.5_f32;
        // Even with the default amortized budget (6), reduced_motion settles all 72 steps on frame 1.
        let f1 = schedule(SimClock::default(), t0_anchor, true, WARMUP_STEPS_PER_FRAME);
        assert!(f1.start.is_reset());
        assert_eq!(f1.steps, WARMUP_STEPS);
        assert_eq!(f1.next, settled(t0_anchor));
        let after = schedule(f1.next, 99.0, true, WARMUP_STEPS_PER_FRAME);
        assert_eq!(after.steps, 0);
        assert_eq!(after.next, settled(t0_anchor));

        // Toggling reduced_motion on mid-warmup finishes remaining steps in one pass without reset.
        let live = schedule(SimClock::default(), t0_anchor, false, WARMUP_STEPS_PER_FRAME);
        assert_eq!(live.steps, WARMUP_STEPS_PER_FRAME);
        let finish = schedule(live.next, t0_anchor + 1.0, true, WARMUP_STEPS_PER_FRAME);
        assert!(!finish.start.is_reset());
        assert_eq!(finish.steps, WARMUP_STEPS - WARMUP_STEPS_PER_FRAME);
        assert_eq!(finish.next, settled(t0_anchor));
    }

    #[test]
    fn non_finite_layer_time_is_sanitized_for_active_and_frozen_grids() {
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            // New active grid falls back to 0.0 and stays finite & bounded.
            let a_new = schedule(SimClock::default(), bad, false, WARMUP_STEPS_PER_FRAME);
            assert!(a_new.start.is_reset());
            assert_eq!(a_new.steps, WARMUP_STEPS_PER_FRAME);
            assert_eq!(a_new.next.target, Some(0.0));
            assert!(a_new.next.t.is_some_and(f32::is_finite));
            for k in 0..a_new.steps {
                assert!(step_time(a_new.anchor, a_new.tail_steps, k).is_finite());
            }

            // New frozen grid falls back to 0.0 instead of permanently poisoning SimClock.
            let f_new = schedule(SimClock::default(), bad, true, WARMUP_STEPS_PER_FRAME);
            assert!(f_new.start.is_reset());
            assert_eq!(f_new.steps, WARMUP_STEPS);
            assert_eq!(f_new.next, settled(0.0));

            // Mid-warmup active grid preserves its prior target without spurious reset.
            let mid = schedule(SimClock::default(), 3.0, false, WARMUP_STEPS_PER_FRAME).next;
            let a_mid = schedule(mid, bad, false, WARMUP_STEPS_PER_FRAME);
            assert!(!a_mid.start.is_reset());
            assert_eq!(a_mid.steps, WARMUP_STEPS_PER_FRAME);
            assert_eq!(a_mid.next.target, Some(3.0));
            assert_eq!(a_mid.next.warmup_remaining, WARMUP_STEPS - 2 * WARMUP_STEPS_PER_FRAME);

            // Settled active & frozen grids emit 0 steps and retain their finite timestamp.
            let s_act = schedule(settled(2.0), bad, false, WARMUP_STEPS_PER_FRAME);
            assert_eq!(s_act.steps, 0);
            assert_eq!(s_act.next, settled(2.0));
            let s_frz = schedule(settled(2.0), bad, true, WARMUP_STEPS_PER_FRAME);
            assert_eq!(s_frz.steps, 0);
            assert_eq!(s_frz.next, settled(2.0));
        }
    }

    #[test]
    fn mid_warmup_rewind_resets_and_sub_tolerance_jitter_stays_monotonic() {
        let f1 = schedule(SimClock::default(), 3.0, false, WARMUP_STEPS_PER_FRAME);
        let c1 = f1.next;
        let last_t1 = step_time(f1.anchor, f1.tail_steps, f1.steps - 1);
        // Tiny negative jitter inside 1e-4 continues without resetting or going backwards.
        let jitter = schedule(c1, 3.0 - 5e-5, false, WARMUP_STEPS_PER_FRAME);
        assert!(!jitter.start.is_reset());
        assert_eq!(jitter.next.warmup_remaining, WARMUP_STEPS - 2 * WARMUP_STEPS_PER_FRAME);
        assert!(step_time(jitter.anchor, jitter.tail_steps, 0) > last_t1);
        // Real rewind (2.5 > c1.t ≈ 1.9, yet < prev target 3.0) must reset warmup, still bounded.
        assert!(2.5 > c1.t.unwrap_or(f32::MAX));
        let rewind = schedule(c1, 2.5, false, WARMUP_STEPS_PER_FRAME);
        assert!(rewind.start.is_reset());
        assert_eq!(rewind.steps, WARMUP_STEPS_PER_FRAME);
        assert_eq!(rewind.next.warmup_remaining, WARMUP_STEPS - WARMUP_STEPS_PER_FRAME);
        assert_eq!(rewind.next.target, Some(2.5));
    }

    #[test]
    fn enabling_sync_warmup_mid_flight_finishes_remaining_without_reset() {
        let f1 = schedule(SimClock::default(), 1.0, false, WARMUP_STEPS_PER_FRAME);
        assert_eq!(f1.steps, WARMUP_STEPS_PER_FRAME);
        let f2 = schedule(f1.next, 1.0, false, WARMUP_STEPS);
        assert!(!f2.start.is_reset());
        assert_eq!(f2.steps, WARMUP_STEPS - WARMUP_STEPS_PER_FRAME);
        assert_eq!(f2.next, settled(1.0));
    }

    #[test]
    fn hitches_skip_time_and_only_new_or_rewound_grids_warm_up() {
        let s = schedule(SimClock::default(), 3.0, false, WARMUP_STEPS);
        assert!(s.start.is_reset() && s.steps == WARMUP_STEPS);
        // Sub-step advance (e.g. 120 Hz) emits 0 steps and leaves clock.t untouched so time accumulates.
        let half = schedule(settled(1.0), 1.0 + 0.5 * DT, false, WARMUP_STEPS_PER_FRAME);
        assert_eq!(half.steps, 0);
        assert_eq!(half.next, settled(1.0));
        let s = schedule(settled(1.0), 1.0 + 2.5 * DT, false, WARMUP_STEPS_PER_FRAME);
        assert!(!s.start.is_reset() && s.steps == 2 && (s.t0() - (1.0 + 0.5 * DT)).abs() < 1e-5);
        let s = schedule(settled(1.0), 3.0, false, WARMUP_STEPS_PER_FRAME);
        assert!(!s.start.is_reset() && s.steps == MAX_STEPS && (s.t0() + MAX_STEPS as f32 * DT - 3.0).abs() < 1e-5, "a 2 s hitch: {} steps", s.steps);
        let rewind = schedule(settled(2.0), 1.0, false, WARMUP_STEPS_PER_FRAME);
        assert!(rewind.start.is_reset() && rewind.steps == WARMUP_STEPS_PER_FRAME, "back in time starts over within budget");
        assert_eq!(schedule(settled(1.0), 3.0, true, WARMUP_STEPS_PER_FRAME).steps, 0, "frozen");
    }

    #[test]
    fn grid_layout_preserves_normal_domains_and_caps_oversized_domains() {
        let (n, cell) = grid_layout(Rect::new(0.0, 0.0, 100.0, 160.0));
        assert_eq!(n, [100, 160]);
        assert!((cell - 1.0).abs() < 1e-6);

        let (n, cell) = grid_layout(Rect::new(0.0, 0.0, 1440.0, 200.0));
        assert_eq!(n, [480, 67]);
        assert!((cell - 3.0).abs() < 1e-6);

        for (w, h) in [
            (3840.0_f32, 450.0_f32),
            (2000.0, 2000.0),
            (1999.0, 2001.0),
            (10_000.0, 10_000.0),
            (100_000.0, 200.0),
            (f32::MAX, f32::MAX),
            (0.0, -10.0),
            (f32::NAN, f32::INFINITY),
        ] {
            let (n, cell) = grid_layout(Rect::new(0.0, 0.0, w, h));
            assert!((MIN_GRID_AXIS..=MAX_GRID_AXIS).contains(&n[0]), "({w}, {h}) -> nx={}", n[0]);
            assert!((MIN_GRID_AXIS..=MAX_GRID_AXIS).contains(&n[1]), "({w}, {h}) -> ny={}", n[1]);
            assert!(u64::from(n[0]) * u64::from(n[1]) <= u64::from(MAX_CELLS), "({w}, {h}) -> {n:?}");
            assert!(cell.is_finite() && cell >= 1.0, "({w}, {h}) -> cell={cell}");
            if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 {
                assert!(f64::from(n[0]) * f64::from(cell) >= f64::from(w) * 0.999_99, "({w}, {h}) width undercovered");
                assert!(f64::from(n[1]) * f64::from(cell) >= f64::from(h) * 0.999_99, "({w}, {h}) height undercovered");
            }
        }
    }
}
