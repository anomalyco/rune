//! GPU compute pipelines, per-grid texture/buffer resources, uniform uploads, and pass encoding.

use super::clock::{Scheduled, SimClock, step_time};
use super::layout::{Claim, ResizeSettle};
use super::{FIRESIM_WGSL, JACOBI, PIPELINE_COUNT, SLOT, SLOTS, SimUniform, WARMUP_STEPS};

const CURL: usize = 0;
const FORCES: usize = 1;
const DIV: usize = 2;
const JAC: usize = 3;
const PROJECT: usize = 4;
const ADVECT: usize = 5;

const PASS_ENTRIES: [&str; PIPELINE_COUNT] = [
    "curl",
    "forces",
    "divergence",
    "jacobi",
    "project",
    "advect",
];

/// What a grid is doing this frame. `begin_frame` puts every grid back to `Idle`.
#[derive(Clone, Copy)]
pub(super) enum Phase {
    /// Nothing planned this frame: `views[cur]` is already what the layer samples.
    Idle,
    /// Steps are due but not yet recorded, so `views[cur]` is the state before them.
    Planned(Plan),
    /// Recorded this frame; `cur` already points at the newest state.
    Stepped,
}

#[derive(Clone, Copy)]
pub(super) struct Plan {
    /// At least one step (`1..=SLOTS`).
    pub(super) sched: Scheduled,
    pub(super) u: SimUniform,
}

pub(super) fn planned_phase(sched: Scheduled, u: SimUniform) -> Phase {
    if sched.steps == 0 {
        Phase::Idle
    } else {
        Phase::Planned(Plan { sched, u })
    }
}

fn tex_entry(binding: u32, view: &rune_gpu::TextureView) -> rune_gpu::BindGroupEntry<'_> {
    rune_gpu::BindGroupEntry {
        binding,
        resource: rune_gpu::BindingResource::TextureView(view),
    }
}

pub(super) struct Grid {
    pub(super) claim: Claim,
    pub(super) n: [u32; 2],
    views: [rune_gpu::TextureView; 2],
    binds: [[rune_gpu::BindGroup; 7]; 2],
    uniforms: rune_gpu::Buffer,
    /// Which state texture holds the latest step.
    cur: usize,
    pub(super) clock: SimClock,
    pub(super) phase: Phase,
    /// Tracks consecutive stable `desired_n` frames while this grid is reused at a scaled `cell`.
    pub(super) settle: ResizeSettle,
    /// Optional replacement grid silently warming up at `desired_n` within the same step budget;
    /// swapped into `self` inside `Sims::record` as soon as its warmup completes.
    pub(super) refine: Option<Box<Grid>>,
}

impl Grid {
    pub(super) fn new(
        device: &rune_gpu::Device,
        bgl: &rune_gpu::BindGroupLayout,
        n: [u32; 2],
        claim: Claim,
    ) -> Grid {
        let tex_view = |label, format| {
            device
                .create_texture(&rune_gpu::TextureDescriptor {
                    label: Some(label),
                    size: rune_gpu::Extent3d {
                        width: n[0],
                        height: n[1],
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: rune_gpu::TextureDimension::D2,
                    format,
                    usage: rune_gpu::TextureUsages::STORAGE_BINDING
                        | rune_gpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        };
        let views = ["fx sim state a", "fx sim state b"]
            .map(|l| tex_view(l, rune_gpu::TextureFormat::Rgba16Float));
        // Scalars: curl, divergence, pressure ping-pong.
        let [curl, div, p0, p1] = ["fx sim curl", "fx sim div", "fx sim p0", "fx sim p1"]
            .map(|l| tex_view(l, rune_gpu::TextureFormat::R32Float));
        let uniforms = device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("fx sim params"),
            size: (SLOTS * SLOT) as u64,
            usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind = |s_in: &rune_gpu::TextureView,
                    s_out: &rune_gpu::TextureView,
                    a: &rune_gpu::TextureView,
                    b: &rune_gpu::TextureView,
                    out: &rune_gpu::TextureView| {
            device.create_bind_group(&rune_gpu::BindGroupDescriptor {
                label: Some("fx firesim"),
                layout: bgl,
                entries: &[
                    rune_gpu::BindGroupEntry {
                        binding: 0,
                        resource: rune_gpu::BindingResource::Buffer(rune_gpu::BufferBinding {
                            buffer: &uniforms,
                            offset: 0,
                            size: rune_gpu::BufferSize::new(std::mem::size_of::<SimUniform>() as u64),
                        }),
                    },
                    tex_entry(1, s_in),
                    tex_entry(3, s_out),
                    tex_entry(4, a),
                    tex_entry(5, b),
                    tex_entry(6, out),
                ],
            })
        };
        // Starting from state X (other one Y), a step ends in Y:
        // curl X->c, forces X->Y, div Y->d, jacobi p0<->p1 (even count: ends in p0), project Y->X, advect X->Y.
        let set = |x: &rune_gpu::TextureView, y: &rune_gpu::TextureView| {
            [
                bind(x, y, &p1, &div, &curl),
                bind(x, y, &curl, &div, &p1),
                bind(y, x, &curl, &p0, &div),
                bind(y, x, &p0, &div, &p1),
                bind(y, x, &p1, &div, &p0),
                bind(y, x, &p0, &div, &curl),
                bind(x, y, &curl, &div, &p1),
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
            clock: SimClock {
                t: None,
                target: None,
                warmup_remaining: WARMUP_STEPS,
            },
            phase: Phase::Idle,
            settle: ResizeSettle::default(),
            refine: None,
        }
    }

    fn own_final_view(&self) -> &rune_gpu::TextureView {
        let steps = match self.phase {
            Phase::Planned(p) => p.sched.steps,
            Phase::Idle | Phase::Stepped => 0,
        };
        &self.views[self.cur ^ (steps & 1)]
    }

    fn warmup_remaining_after_frame(&self) -> usize {
        match self.phase {
            Phase::Planned(p) => p.sched.next.warmup_remaining,
            Phase::Idle | Phase::Stepped => self.clock.warmup_remaining,
        }
    }

    pub(super) fn final_view(&self) -> &rune_gpu::TextureView {
        match self.refine.as_deref() {
            Some(r) if r.warmup_remaining_after_frame() == 0 => r.own_final_view(),
            _ => self.own_final_view(),
        }
    }

    pub(super) fn is_warming(&self) -> bool {
        match self.phase {
            Phase::Planned(plan) => {
                plan.sched.next.warmup_remaining > 0
                    || self.clock.warmup_remaining > 0
                    || plan.sched.start.is_reset()
            }
            Phase::Idle | Phase::Stepped => self.clock.warmup_remaining > 0,
        }
    }

    pub(super) fn is_planned(&self) -> bool {
        matches!(self.phase, Phase::Planned(_))
    }

    pub(super) fn any_grid(&self, mut f: impl FnMut(&Grid) -> bool) -> bool {
        f(self) || self.refine.as_deref().is_some_and(f)
    }

    pub(super) fn for_each_grid(&self, mut f: impl FnMut(&Grid)) {
        f(self);
        if let Some(r) = self.refine.as_deref() {
            f(r);
        }
    }

    pub(super) fn for_each_grid_mut(&mut self, mut f: impl FnMut(&mut Grid)) {
        f(self);
        if let Some(r) = self.refine.as_deref_mut() {
            f(r);
        }
    }
}

pub(super) fn create_pipelines(
    device: &rune_gpu::Device,
    cache: Option<&rune_gpu::PipelineCache>,
) -> (
    [rune_gpu::ComputePipeline; PIPELINE_COUNT],
    rune_gpu::BindGroupLayout,
) {
    crate::metal::register_builtin_library();
    crate::dxbc::register_builtin_library();
    crate::spv::register_builtin_library();
    let cs = rune_gpu::ShaderStages::COMPUTE;
    let e = |binding, ty| rune_gpu::BindGroupLayoutEntry {
        binding,
        visibility: cs,
        ty,
        count: None,
    };
    let tex = rune_gpu::BindingType::Texture {
        sample_type: rune_gpu::TextureSampleType::Float { filterable: false },
        view_dimension: rune_gpu::TextureViewDimension::D2,
        multisampled: false,
    };
    let store = |format| rune_gpu::BindingType::StorageTexture {
        access: rune_gpu::StorageTextureAccess::WriteOnly,
        format,
        view_dimension: rune_gpu::TextureViewDimension::D2,
    };
    let bgl = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
        label: Some("fx firesim"),
        entries: &[
            e(
                0,
                rune_gpu::BindingType::Buffer {
                    ty: rune_gpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: None,
                },
            ),
            e(1, tex),
            e(3, store(rune_gpu::TextureFormat::Rgba16Float)),
            e(4, tex),
            e(5, tex),
            e(6, store(rune_gpu::TextureFormat::R32Float)),
        ],
    });
    let layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
        label: Some("fx firesim"),
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let module = device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
        label: Some("fx firesim"),
        source: rune_gpu::ShaderSource::Wgsl(FIRESIM_WGSL.into()),
    });
    let pipe = |entry: &'static str| {
        device.create_compute_pipeline(&rune_gpu::ComputePipelineDescriptor {
            label: Some(entry),
            layout: Some(&layout),
            module: &module,
            entry_point: Some(entry),
            compilation_options: Default::default(),
            cache,
        })
    };
    (PASS_ENTRIES.map(pipe), bgl)
}

pub(super) fn upload_grid(
    bytes: &mut Vec<u8>,
    staging: Option<&rune_staging::Staging>,
    queue: &rune_gpu::Queue,
    g: &Grid,
) {
    let Phase::Planned(plan) = g.phase else {
        return;
    };
    let s = plan.sched;
    bytes.clear();
    bytes.resize(s.steps * SLOT, 0);
    for k in 0..s.steps {
        let mut u = plan.u;
        u.origin[2] = step_time(s.anchor, s.tail_steps, k);
        u.origin[3] = if s.start.is_reset() && k == 0 {
            1.0
        } else {
            0.0
        };
        bytes[k * SLOT..k * SLOT + std::mem::size_of::<SimUniform>()]
            .copy_from_slice(bytemuck::bytes_of(&u.to_rows()));
    }
    match staging {
        Some(s) => s.write_buffer(&g.uniforms, 0, bytes),
        None => queue.write_buffer(&g.uniforms, 0, bytes),
    }
}

pub(super) fn encode_grid(
    pipes: &[rune_gpu::ComputePipeline; PIPELINE_COUNT],
    pass: &mut rune_gpu::ComputePass<'_>,
    g: &mut Grid,
) {
    let Phase::Planned(plan) = g.phase else {
        return;
    };
    let s = plan.sched;
    let wg = [g.n[0].div_ceil(8), g.n[1].div_ceil(8)];
    for k in 0..s.steps {
        let off = (k * SLOT) as u32;
        let b = &g.binds[g.cur];
        let mut run = |pipe: usize, bind: &rune_gpu::BindGroup| {
            pass.set_pipeline(&pipes[pipe]);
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
    g.clock = s.next;
    g.phase = Phase::Stepped;
}
