//! Lazy dispatch hooks for native Metal ray queries (`EXPERIMENTAL_RAY_QUERY`).
//!
//! Registered once inside [`super::device::create::new`] only when
//! `desc.required_features.contains(wgpu::Features::EXPERIMENTAL_RAY_QUERY)`. Until then, every
//! pass, encoder, bind group, queue, and retirement path stays free of `ray_query` types and
//! `MTLAccelerationStructure` / `MTLResidencySet` symbols so ThinLTO strips `metal::ray_query`
//! when unused.

use std::any::Any;
use std::sync::{Arc, OnceLock};

use objc2::runtime::ProtocolObject;
use objc2_metal::{MTLCommandBuffer, MTLComputeCommandEncoder, MTLRenderCommandEncoder};
use rune_core::sync::Mutex;
use wgpu::custom::{BlasCompactCallback, BlasInterface, DispatchBlas, DispatchTlas, TlasInterface};

use super::encode::{MetalEncoder, Rec};
use super::layout::{Counts, GroupRaw};
use super::submit::Keep;
use super::{Obj, Shared};

/// Type-erased `Arc<ray_query::BlasRaw>` / `Arc<ray_query::TlasRaw>` stored in `Rec` and
/// `GroupRaw` so hot encoder and bind-group drop glue never references `ray_query` types.
pub(super) type ErasedAccel = Arc<dyn Any + Send + Sync>;

/// Function-pointer dispatch table for native Metal ray-query operations.
#[allow(clippy::type_complexity)]
pub(super) struct RayQueryHooks {
    pub(super) create_blas: fn(
        &Arc<Shared>,
        &wgpu::CreateBlasDescriptor<'_>,
        wgpu::BlasGeometrySizeDescriptors,
    ) -> (Option<u64>, DispatchBlas),
    pub(super) create_tlas: fn(&Arc<Shared>, &wgpu::CreateTlasDescriptor<'_>) -> DispatchTlas,
    pub(super) compact_blas: fn(&Arc<Shared>, &DispatchBlas) -> (Option<u64>, DispatchBlas),
    pub(super) mark_built: for<'a> fn(
        &MetalEncoder,
        &mut dyn Iterator<Item = &'a wgpu::Blas>,
        &mut dyn Iterator<Item = &'a wgpu::Tlas>,
    ),
    pub(super) encode_build: for<'a> fn(
        &MetalEncoder,
        &mut dyn Iterator<Item = &'a wgpu::BlasBuildEntry<'a>>,
        &mut dyn Iterator<Item = &'a wgpu::Tlas>,
    ),
    pub(super) attach_residency_set:
        fn(&Shared, &ProtocolObject<dyn MTLCommandBuffer>, &mut Vec<ErasedAccel>, &mut Keep),
    pub(super) bind_tlas: fn(
        &Shared,
        usize,
        &str,
        &wgpu::BindGroupLayoutEntry,
        u8,
        &wgpu::Tlas,
        &mut Vec<(wgpu::ShaderStages, ErasedAccel)>,
        &mut Vec<(u8, ErasedAccel)>,
    ) -> bool,
    pub(super) apply_render: fn(
        &Mutex<Rec>,
        &Obj<dyn MTLRenderCommandEncoder>,
        &GroupRaw,
        &[Counts; 3],
        &mut Keep,
        &mut u8,
    ) -> bool,
    pub(super) apply_compute:
        fn(&Mutex<Rec>, &Obj<dyn MTLComputeCommandEncoder>, &GroupRaw, u8, &mut Keep) -> bool,
}

static RAY_QUERY_HOOKS: OnceLock<RayQueryHooks> = OnceLock::new();

#[inline]
pub(super) fn register_ray_query_hooks(hooks: RayQueryHooks) {
    RAY_QUERY_HOOKS.set(hooks).ok();
}

#[inline(always)]
pub(super) fn ray_query_hooks() -> Option<&'static RayQueryHooks> {
    RAY_QUERY_HOOKS.get()
}

struct InvalidBlas {
    shared: Arc<Shared>,
    label: Box<str>,
}

struct InvalidTlas;

super::shader::debug_stub!(InvalidBlas, InvalidTlas);

impl BlasInterface for InvalidBlas {
    fn prepare_compact_async(&self, callback: BlasCompactCallback) {
        self.shared.report(
            wgpu::ErrorFilter::Validation,
            format!("{}: cannot prepare invalid BLAS for compaction", self.label),
        );
        callback(Err(wgpu::BlasAsyncError));
    }

    fn ready_for_compaction(&self) -> bool {
        false
    }
}

impl TlasInterface for InvalidTlas {}

pub(super) fn create_blas(
    shared: &Arc<Shared>,
    desc: &wgpu::CreateBlasDescriptor<'_>,
    sizes: wgpu::BlasGeometrySizeDescriptors,
) -> (Option<u64>, DispatchBlas) {
    if let Some(hooks) = ray_query_hooks() {
        return (hooks.create_blas)(shared, desc, sizes);
    }
    let label = desc.label.unwrap_or("BLAS");
    shared.report(
        wgpu::ErrorFilter::Validation,
        format!("{label}: requires Features::EXPERIMENTAL_RAY_QUERY"),
    );
    (
        None,
        DispatchBlas::custom(InvalidBlas {
            shared: shared.clone(),
            label: Box::from(label),
        }),
    )
}

pub(super) fn create_tlas(
    shared: &Arc<Shared>,
    desc: &wgpu::CreateTlasDescriptor<'_>,
) -> DispatchTlas {
    if let Some(hooks) = ray_query_hooks() {
        return (hooks.create_tlas)(shared, desc);
    }
    let label = desc.label.unwrap_or("TLAS");
    shared.report(
        wgpu::ErrorFilter::Validation,
        format!("{label}: requires Features::EXPERIMENTAL_RAY_QUERY"),
    );
    DispatchTlas::custom(InvalidTlas)
}

pub(super) fn compact_blas(
    shared: &Arc<Shared>,
    blas: &DispatchBlas,
) -> (Option<u64>, DispatchBlas) {
    if let Some(hooks) = ray_query_hooks() {
        return (hooks.compact_blas)(shared, blas);
    }
    shared.report(
        wgpu::ErrorFilter::Validation,
        "Queue::compact_blas: requires Features::EXPERIMENTAL_RAY_QUERY".into(),
    );
    (
        None,
        DispatchBlas::custom(InvalidBlas {
            shared: shared.clone(),
            label: Box::from("compacted BLAS"),
        }),
    )
}

pub(super) fn mark_built<'a>(
    encoder: &MetalEncoder,
    blas: &mut dyn Iterator<Item = &'a wgpu::Blas>,
    tlas: &mut dyn Iterator<Item = &'a wgpu::Tlas>,
) {
    if let Some(hooks) = ray_query_hooks() {
        (hooks.mark_built)(encoder, blas, tlas);
        return;
    }
    let shared = encoder.rec().lock().shared_arc();
    shared.report(
        wgpu::ErrorFilter::Validation,
        "mark_acceleration_structures_built: requires Features::EXPERIMENTAL_RAY_QUERY".into(),
    );
}

pub(super) fn encode_build<'a>(
    encoder: &MetalEncoder,
    blas: &mut dyn Iterator<Item = &'a wgpu::BlasBuildEntry<'a>>,
    tlas: &mut dyn Iterator<Item = &'a wgpu::Tlas>,
) {
    if let Some(hooks) = ray_query_hooks() {
        (hooks.encode_build)(encoder, blas, tlas);
        return;
    }
    let shared = encoder.rec().lock().shared_arc();
    shared.report(
        wgpu::ErrorFilter::Validation,
        "build_acceleration_structures: requires Features::EXPERIMENTAL_RAY_QUERY".into(),
    );
}

pub(super) fn attach_residency_set(
    shared: &Shared,
    cb: &ProtocolObject<dyn MTLCommandBuffer>,
    deps: &mut Vec<ErasedAccel>,
    keep: &mut Keep,
) {
    if let Some(hooks) = ray_query_hooks() {
        (hooks.attach_residency_set)(shared, cb, deps, keep);
    } else {
        deps.clear();
    }
}

pub(super) fn bind_tlas(
    shared: &Shared,
    device_id: usize,
    label: &str,
    entry: &wgpu::BindGroupLayoutEntry,
    at: u8,
    tlas: &wgpu::Tlas,
    tlas_uses: &mut Vec<(wgpu::ShaderStages, ErasedAccel)>,
    stage_as: &mut Vec<(u8, ErasedAccel)>,
) -> bool {
    if let Some(hooks) = ray_query_hooks() {
        return (hooks.bind_tlas)(
            shared, device_id, label, entry, at, tlas, tlas_uses, stage_as,
        );
    }
    shared.report(
        wgpu::ErrorFilter::Validation,
        format!(
            "{label}: binding {} TLAS requires Features::EXPERIMENTAL_RAY_QUERY",
            entry.binding
        ),
    );
    false
}

#[inline]
pub(super) fn apply_render(
    rec: &Mutex<Rec>,
    enc: &Obj<dyn MTLRenderCommandEncoder>,
    group: &GroupRaw,
    bases: &[Counts; 3],
    keep: &mut Keep,
    vertex_clobbered: &mut u8,
) -> bool {
    if group.tlas_uses.is_empty()
        && group.stages[..2]
            .iter()
            .all(|s| s.acceleration_structures.is_empty())
    {
        return true;
    }
    if let Some(hooks) = ray_query_hooks() {
        return (hooks.apply_render)(rec, enc, group, bases, keep, vertex_clobbered);
    }
    false
}

#[inline]
pub(super) fn apply_compute(
    rec: &Mutex<Rec>,
    enc: &Obj<dyn MTLComputeCommandEncoder>,
    group: &GroupRaw,
    base_buffers: u8,
    keep: &mut Keep,
) -> bool {
    if group.tlas_uses.is_empty()
        && group.stages[super::layout::COMPUTE]
            .acceleration_structures
            .is_empty()
    {
        return true;
    }
    if let Some(hooks) = ray_query_hooks() {
        return (hooks.apply_compute)(rec, enc, group, base_buffers, keep);
    }
    false
}
