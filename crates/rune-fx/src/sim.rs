//! Fire and smoke simulation: one small stable-fluids grid per simulated fire layer (shaders/firesim.wgsl).
//!
//! `FxRenderer::prepare` plans each grid's steps for the frame (fixed 1/60 s steps, capped, so the
//! look doesn't depend on frame rate), `FxRenderer::simulate` records them as compute dispatches,
//! and the fire layer samples the resulting state texture.

mod clock;
mod gpu;
mod layout;
#[cfg(test)]
mod tests;

use clock::schedule;
use gpu::{Grid, Phase, create_pipelines, encode_grid, planned_phase, upload_grid};
use layout::{
    Claim, PickQuery, grid_extent, grid_layout, grid_placement, needs_refine, pick,
    refine_step_budget,
};

use crate::{FireParams, FxLayer, Rect};

pub(crate) use layout::GridPlacement;

const DT: f32 = 1.0 / 60.0;
const JACOBI: usize = 14;
/// Steps per frame while playing; beyond it the sim skips time instead of stalling the frame.
const MAX_STEPS: usize = 4;
/// Fixed 1/60 s steps for a full 1.2 s warmup (72 × 1/60 s = 1.2 s).
const WARMUP_STEPS: usize = 72;
/// Per-frame warmup step budget in amortized mode: 6 × 19 = 114 dispatches/frame/grid (down from
/// 72 × 19 = 1,368 synchronously), finishing full 1.2 s warmup in 12 frames.
const WARMUP_STEPS_PER_FRAME: usize = 6;
const SLOTS: usize = 80;
const SLOT: usize = 256;
const FIRESIM_WGSL: &str = include_str!("shaders/firesim.wgsl");

pub(crate) const PIPELINE_COUNT: usize = 6;

const _: () = {
    assert!(JACOBI >= 2 && JACOBI.is_multiple_of(2));
    assert!(WARMUP_STEPS <= SLOTS);
    assert!(WARMUP_STEPS_PER_FRAME >= 1 && WARMUP_STEPS_PER_FRAME <= WARMUP_STEPS);
    assert!(MAX_STEPS >= 1 && MAX_STEPS <= SLOTS);
};

#[repr(C)]
#[derive(Clone, Copy)]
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

impl SimUniform {
    #[inline]
    pub(crate) const fn to_rows(&self) -> [[f32; 4]; 6] {
        [self.dims, self.origin, self.shape, self.shape2, self.fire, self.fire2]
    }
}

pub(crate) fn make_uniform(
    layer: &FxLayer,
    p: &FireParams,
    n: [u32; 2],
    cell: f32,
    grid_origin: [f32; 2],
) -> SimUniform {
    let fin = crate::fin;
    let s = layer.shape;
    let r = s.rect;
    let (rx, ry) = (fin(r.x, 0.0), fin(r.y, 0.0));
    let (rw, rh) = (fin(r.w, 0.0).max(0.0), fin(r.h, 0.0).max(0.0));
    let (hw, hh) = (rw * 0.5, rh * 0.5);
    let (cx, cy) = (fin(rx + hw, 0.0), fin(ry + hh, 0.0));
    let radius = fin(s.radius, 0.0).clamp(0.0, hw.min(hh));
    let cell = fin(cell, 1.0).max(1e-3);
    let (ox, oy) = (fin(grid_origin[0], 0.0), fin(grid_origin[1], 0.0));
    let height = fin(p.height, 4.0).max(4.0);
    let speed = (fin(p.speed, 0.0).clamp(0.0, 1e4) / 1.5).max(0.05);
    // Rise speed and buoyancy set how fast it climbs; cooling sets where the visible tips end
    // (the flame is visible until T falls to ~0.15, after about 1.9 / cooling seconds).
    let base_rise = fin(height * 2.2, 140.0).clamp(20.0, 140.0);
    let rise = fin(base_rise * speed.sqrt(), 20.0).clamp(0.0, 1e6);
    // Visible until T falls to ~0.35: ln(1 / 0.35) / (height / rise).
    let cooling = fin(1.15 * rise / height, 0.0).max(0.0);
    let scale = fin(p.scale, 2.0).max(2.0);
    let smoke = fin(fin(p.smoke, 0.0).max(0.0) * 0.6, 0.0);
    let warp = fin(0.25 + 0.6 * fin(p.warp, 0.0).clamp(0.0, 1e4), 0.25);
    let swirl = fin(rise * (0.3 + 1.5 * fin(p.swirl, 0.0).clamp(0.0, 1e4)), 0.0);
    SimUniform {
        dims: [n[0] as f32, n[1] as f32, cell, DT],
        origin: [ox, oy, 0.0, 0.0],
        shape: [cx, cy, hw, hh],
        shape2: [radius, (layer.seed % 65_536) as f32, rise, scale],
        fire: [fin(rise * 3.0, 0.0), cooling, smoke, warp],
        fire2: [swirl, speed, 1.4, 2.0],
    }
}

pub(crate) struct Sims {
    pipes: [rune_gpu::ComputePipeline; PIPELINE_COUNT],
    bgl: rune_gpu::BindGroupLayout,
    grids: Vec<Grid>,
    frame: u64,
    /// When true, run all `WARMUP_STEPS` synchronously on frame 1 (for headless snapshots).
    sync_warmup: bool,
    /// One grid's step uniforms, reused across frames.
    bytes: Vec<u8>,
}

impl Sims {
    pub fn new(
        device: &rune_gpu::Device,
        cache: Option<&rune_gpu::PipelineCache>,
        sync_warmup: bool,
    ) -> Sims {
        let (pipes, bgl) = create_pipelines(device, cache);
        Sims {
            pipes,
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
        if self.sync_warmup {
            WARMUP_STEPS
        } else {
            WARMUP_STEPS_PER_FRAME
        }
    }

    pub fn warming_up(&self) -> bool {
        self.grids
            .iter()
            .any(|g| g.claim.used == self.frame && g.any_grid(Grid::is_warming))
    }

    pub fn begin_frame(&mut self) {
        self.frame += 1;
        let f = self.frame;
        self.grids.retain_mut(|g| {
            let alive = g.claim.alive(f);
            if alive {
                g.for_each_grid_mut(|grid| grid.phase = Phase::Idle);
            }
            alive
        });
    }

    /// Find or make the grid for a fire layer covering `domain` (pt) and plan this frame's steps.
    /// Call once per fire per frame, after `begin_frame`.
    /// Returns the grid index (see `final_view`) and world-space placement covering `domain`.
    pub fn plan(
        &mut self,
        device: &rune_gpu::Device,
        layer: &FxLayer,
        p: &FireParams,
        domain: Rect,
        frozen: bool,
    ) -> GridPlacement {
        let (desired_n, desired_cell) = grid_layout(domain);
        let key = (layer.seed, p.style as u32);
        let origin = [domain.x + domain.w * 0.5, domain.y + domain.h];
        let frame = self.frame;
        let warmup_budget = self.warmup_budget();
        let bgl = &self.bgl;
        let make_claim = |n| Claim {
            key,
            n,
            origin,
            used: frame,
        };
        let alloc_desired = || Grid::new(device, bgl, desired_n, make_claim(desired_n));
        let query = PickQuery {
            key,
            origin,
            domain,
            desired_n,
            desired_cell,
            frame,
            exact_size: frozen,
        };
        let (idx, mut n, mut cell) = match pick(self.grids.iter().map(|g| g.claim), query) {
            Some((i, cell)) => (i, self.grids[i].n, cell),
            None => {
                self.grids.push(alloc_desired());
                (self.grids.len() - 1, desired_n, desired_cell)
            }
        };
        let sched = schedule(self.grids[idx].clock, layer.time, frozen, warmup_budget);
        // If a reused mismatched grid is resetting anyway (e.g. rewind), replace it at `desired_n`.
        if n != desired_n && sched.start.is_reset() {
            self.grids[idx] = alloc_desired();
            n = desired_n;
            cell = desired_cell;
        }
        let want_refine = !frozen
            && sched.next.warmup_remaining == 0
            && needs_refine(n, cell, desired_n, desired_cell);
        let g = &mut self.grids[idx];
        if want_refine {
            let ready = g.settle.observe(desired_n);
            if g.refine.as_ref().is_some_and(|r| r.n != desired_n) {
                g.refine = None;
            }
            if ready && g.refine.is_none() {
                g.refine = Some(Box::new(alloc_desired()));
            }
        } else {
            g.settle.reset();
            g.refine = None;
        }
        g.claim = make_claim(n);
        let (g_origin, g_ext, g_fade_w) = grid_placement(domain, n, desired_n, cell);
        if let Some(r) = g.refine.as_deref_mut() {
            r.claim = make_claim(desired_n);
            let r_full = schedule(r.clock, layer.time, false, warmup_budget);
            let r_origin = [domain.x, domain.y];
            let r_u = make_uniform(layer, p, desired_n, desired_cell, r_origin);
            if r_full.next.warmup_remaining == 0 {
                // Replacement finishes warmup this frame: skip stepping the coarse grid and
                // replace it inside `record()`.
                g.phase = Phase::Idle;
                r.phase = planned_phase(r_full, r_u);
                return GridPlacement {
                    index: idx,
                    origin: r_origin,
                    extent: grid_extent(desired_n, desired_cell),
                    fade_w: domain.w,
                };
            }
            let r_budget = refine_step_budget(warmup_budget, sched.steps);
            r.phase = if r_budget > 0 {
                planned_phase(schedule(r.clock, layer.time, false, r_budget), r_u)
            } else {
                Phase::Idle
            };
        }
        g.phase = planned_phase(sched, make_uniform(layer, p, n, cell, g_origin));
        GridPlacement {
            index: idx,
            origin: g_origin,
            extent: g_ext,
            fade_w: g_fade_w,
        }
    }

    /// The state view a grid's layer should sample this frame (after its planned steps).
    pub fn final_view(&self, i: usize) -> &rune_gpu::TextureView {
        self.grids[i].final_view()
    }

    pub fn pending(&self) -> bool {
        self.grids.iter().any(|g| g.any_grid(Grid::is_planned))
    }

    pub fn record(
        &mut self,
        staging: Option<&rune_staging::Staging>,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        timestamps: Option<rune_gpu::ComputePassTimestampWrites<'_>>,
    ) -> bool {
        if !self.pending() {
            return false;
        }
        for g in &self.grids {
            g.for_each_grid(|grid| upload_grid(&mut self.bytes, staging, queue, grid));
        }
        if let Some(s) = staging {
            s.flush(encoder);
        }
        {
            let mut pass = encoder.begin_compute_pass(&rune_gpu::ComputePassDescriptor {
                label: Some("fx firesim"),
                timestamp_writes: timestamps,
            });
            for g in &mut self.grids {
                g.for_each_grid_mut(|grid| encode_grid(&self.pipes, &mut pass, grid));
            }
        }
        for g in &mut self.grids {
            if g.refine
                .as_ref()
                .is_some_and(|r| r.clock.warmup_remaining == 0)
                && let Some(r) = g.refine.take()
            {
                *g = *r;
            }
        }
        true
    }
}
