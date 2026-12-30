//! Bind group layouts, pipeline layouts and bind groups. A pipeline layout hands each stage's
//! buffers, textures and samplers slots counted up group by group, as wgpu-hal does: immediates
//! first, then every group's entries in binding order (each `ExternalTexture` reserving 3
//! consecutive texture slots for `plane0..=plane2` and 1 buffer slot for
//! `NagaExternalTextureParams`), then the sizes buffer when a stage sees a storage buffer. A bind
//! group records its resources per stage at slots relative to its group's first, so binding it is
//! adding the layout's base.

use std::sync::Arc;
use rune_alloc::{SmallBuf, SmallVec};
use super::submit::TextureUses;

use rune_objc::metal::{MTLSamplerState, MTLTexture};

use super::shader::{
    BindExternalTextureTarget, BindSamplerTarget, BindTarget, EntryPointResources, ResourceBinding,
};

use crate::bind_check::{
    AllocatedSlots, DynamicBufferCheck, allocate_entry_slots, plan_pipeline_layout_slots,
    validate_bind_group_layout_entries,
};
use crate::lazy_init::SubresourceRange;
use super::exports::resources::MetalMapState;
use super::resource::{Live, TextureRaw, ViewRaw};
use super::store::Store;
use super::{Obj, Shared, send_sync};

/// The stages a pipeline binds resources for: vertex and fragment for render pipelines, then compute.
pub(super) use crate::bind_check::{STAGES, StageCounts as Counts};

/// The compute stage's index in `STAGES`.
pub(super) const COMPUTE: usize = 2;

pub(crate) struct BindGroupLayout {
    /// Sorted by binding.
    pub(super) entries: Arc<[crate::types::BindGroupLayoutEntry]>,
    /// `false` when validation failed or returned from an out-of-bounds `get_bind_group_layout`.
    pub(super) valid: bool,
}

pub(crate) struct PipelineLayout {
    pub(super) raw: Arc<LayoutRaw>,
}

pub(crate) struct LayoutRaw {
    /// `true` when constructed from an invalid `BindGroupLayout` or when slot allocation failed.
    pub(super) invalid: bool,
    /// Each group's first slots, per stage.
    pub(super) bases: Vec<[Counts; 3]>,
    /// Total slots used per stage (including `immediates_buffer` and `sizes_buffer`).
    pub(super) stage_counts: [Counts; 3],
    /// Bit `i` is set when group slot `i` was declared as `Some(&BindGroupLayout)`.
    pub(super) required_groups: u8,
    pub(super) stages: [EntryPointResources; 3],
    pub(super) immediates: u32,
    /// Each group's entries, for `get_bind_group_layout`, binding-array validation, and pass-time compatibility.
    groups: Vec<Arc<[crate::types::BindGroupLayoutEntry]>>,
}

impl LayoutRaw {
    /// Returns the layout entry at `(group, binding)`, if present.
    #[cfg_attr(not(feature = "metal-wgsl-compiler"), allow(dead_code))]
    pub(super) fn entry(&self, group: u32, binding: u32) -> Option<&crate::types::BindGroupLayoutEntry> {
        let entries = self.groups.get(group as usize)?;
        entries
            .binary_search_by_key(&binding, |e| e.binding)
            .ok()
            .map(|i| &entries[i])
    }

    /// Returns the sorted layout entries declared for group slot `index`, if within range.
    #[inline]
    pub(super) fn group_entries(&self, index: usize) -> Option<&Arc<[crate::types::BindGroupLayoutEntry]>> {
        self.groups.get(index)
    }

    /// Returns `true` when group slot `index` was explicitly declared in this pipeline layout.
    #[inline]
    pub(super) fn group_required(&self, index: usize) -> bool {
        index < crate::bind_check::MAX_BIND_GROUPS && (self.required_groups & (1u8 << index)) != 0
    }

    /// Bitmask of group slots explicitly declared (`Some`) in this pipeline layout.
    #[inline]
    pub(super) fn required_groups_mask(&self) -> u8 {
        self.required_groups
    }

    /// Total hardware slots consumed per stage (including `immediates_buffer` and `sizes_buffer`).
    #[inline]
    pub(super) fn stage_counts(&self) -> &[Counts; 3] {
        &self.stage_counts
    }

    /// Returns `(group, binding, count)` for every binding-array entry visible to
    /// `STAGES[stage_index]` in ascending `(group, binding)` order, or an empty slice if none.
    pub(super) fn stage_binding_arrays(&self, stage_index: usize) -> Box<[(u32, u32, u32)]> {
        let Some(&stage) = STAGES.get(stage_index) else {
            return Box::default();
        };
        let mut out = Vec::new();
        for (group, entries) in self.groups.iter().enumerate() {
            for entry in entries.iter() {
                if entry.visibility.contains(stage)
                    && let Some(count) = entry.count
                {
                    out.push((group as u32, entry.binding, count.get()));
                }
            }
        }
        if out.is_empty() { Box::default() } else { out.into_boxed_slice() }
    }
}

impl GroupRaw {
    pub(super) fn new_for_device(device_id: usize, live: Live) -> Self {
        Self {
            device_id,
            live: Some(live),
            ..Default::default()
        }
    }
}

#[derive(Default)]
pub(crate) struct GroupRaw {
    /// `true` when created from an invalid layout or referencing any failed buffer, view, sampler, or external texture.
    pub(super) invalid: bool,
    /// Owning logical `MetalDevice` identity (`Shared::device_id`).
    pub(super) device_id: usize,
    /// Sorted layout entries this bind group was created from, for pass-time layout compatibility checks.
    pub(super) layout_entries: Arc<[crate::types::BindGroupLayoutEntry]>,
    /// Number of dynamic buffer offsets expected when binding this group.
    pub(super) dynamic_count: usize,
    /// Per-dynamic-buffer metadata (in ascending binding order) for alignment and bounds validation.
    pub(super) dynamic_bindings: SmallVec<DynamicBufferCheck, 2>,
    pub(super) stages: [StageBinds; 3],
    /// Storage buffers' bound lengths by `(binding, array_index, byte_size)`, which the sizes
    /// buffer reports (`array_index == 0` for non-array storage buffers).
    pub(super) sizes: SmallVec<(u32, u32, u32), 4>,
    /// Samplers referenced via `gpuResourceID()` inside Tier 2 argument buffers (not `MTLResource`,
    /// so not passed to `useResource:`, but retained until GPU execution completes).
    #[allow(dead_code, reason = "held to keep samplers referenced via gpuResourceID alive")]
    pub(super) retained_samplers: Vec<Obj<MTLSamplerState>>,
    /// In-flight usage counters of shared textures bound by this group.
    pub(super) texture_uses: SmallBuf<Arc<TextureUses>, 2>,
    /// Lazy-initialized texture views (Private render targets and uninitialized Shared textures)
    /// bound by this group.
    pub(super) lazy_views: SmallBuf<(Arc<TextureRaw>, SubresourceRange), 2>,
    /// Device-independent buffer map trackers referenced by this group, for mapped-buffer
    /// submission checks (never `Buffer`, which would close a `Keep -> GroupRaw -> MetalBuffer -> Shared` cycle).
    pub(crate) bound_buffers: SmallBuf<Arc<MetalMapState>, 4>,
    /// Owners of the textures it binds that this backend didn't make.
    #[allow(dead_code, reason = "held, never read")]
    owners: Vec<super::Owner>,
    #[allow(dead_code, reason = "held, never read")]
    live: Option<Live>,
}

#[derive(Debug, Default)]
pub(super) struct StageBinds {
    pub(super) buffers: SmallBuf<BufferBind, 4>,
    pub(super) textures: SmallBuf<(u8, Obj<MTLTexture>), 4>,
    pub(super) samplers: SmallBuf<(u8, Obj<MTLSamplerState>), 2>,
    /// Textures referenced via `gpuResourceID` inside Tier 2 argument buffers for this stage.
    pub(super) used_textures: Vec<Obj<MTLTexture>>,
}

#[derive(Debug)]
pub(super) struct BufferBind {
    pub(super) slot: u8,
    /// Resolved to its current storage when the group is applied.
    pub(super) store: Arc<Store>,
    pub(super) offset: u64,
    /// Bound byte length (at least `min_binding_size`) validated against `buffer.size` at pass apply.
    pub(super) bound_size: u64,
    /// Its index among the group's dynamic offsets.
    pub(super) dynamic: Option<usize>,
}

send_sync!(GroupRaw);
super::shader::debug_stub!(BindGroupLayout, PipelineLayout, LayoutRaw, GroupRaw);

fn bind_target_from_slots(allocated: AllocatedSlots) -> BindTarget {
    let mut target = BindTarget::default();
    match allocated {
        AllocatedSlots::Buffer { slot, mutable } => {
            target.buffer = Some(slot);
            target.mutable = mutable;
        }
        AllocatedSlots::Sampler(slot) => {
            target.sampler = Some(BindSamplerTarget::Resource(slot));
        }
        AllocatedSlots::Texture { slot, mutable } => {
            target.texture = Some(slot);
            target.mutable = mutable;
        }
        AllocatedSlots::ExternalTexture { planes, params } => {
            target.external_texture = Some(BindExternalTextureTarget { planes, params });
        }
    }
    target
}

/// The bind target an entry takes in a stage, advancing `counts` within Metal's hardware
/// argument-table limits (`31` buffers, `16` samplers, `128` textures).
pub(super) fn try_target(entry: &crate::types::BindGroupLayoutEntry, counts: &mut Counts) -> Result<BindTarget, String> {
    allocate_entry_slots(entry, counts).map(bind_target_from_slots)
}

/// Records shared-texture usage tracking, lazy-clear tracking, and foreign owner retention for
/// `view` on `group`, deduplicating repeated references.
pub(super) fn track_view(group: &mut GroupRaw, view: &ViewRaw) {
    if let Some(uses) = &view.uses
        && !group.texture_uses.iter().any(|u| Arc::ptr_eq(u, uses))
    {
        group.texture_uses.push(uses.clone());
    }
    if let Some(tex) = &view.texture
        && tex.needs_lazy_view()
        && !group.lazy_views.iter().any(|(t, r)| Arc::ptr_eq(t, tex) && *r == view.range)
    {
        group.lazy_views.push((tex.clone(), view.range));
    }
    if let Some(owner) = &view.owner
        && !group.owners.iter().any(|o| std::ptr::addr_eq(Arc::as_ptr(o), Arc::as_ptr(owner)))
    {
        group.owners.push(owner.clone());
    }
}

impl BindGroupLayout {
    pub(crate) fn invalid() -> Self {
        Self { entries: Arc::from([]), valid: false }
    }

    pub(crate) fn new(
        shared: &Shared,
        device_features: crate::types::Features,
        desc: &super::exports::BindGroupLayoutDescriptor<'_>,
    ) -> Self {
        let label = desc.label.unwrap_or("bind group layout");
        let mut entries = desc.entries.to_vec();
        rune_core::sort::small_sort_unstable_by(&mut entries, |a, b| a.binding < b.binding);
        if let Err(msg) = validate_bind_group_layout_entries(device_features, &entries, label) {
            shared.report(crate::types::ErrorFilter::Validation, msg);
            return Self::invalid();
        }
        BindGroupLayout { entries: entries.into(), valid: true }
    }

    /// Builds a valid layout from already-validated entries (used by `derive::layout` and the
    /// dev-only `render_msl` translator).
    #[cfg_attr(not(feature = "metal-wgsl-compiler"), allow(dead_code))]
    pub(super) fn from_entries_unchecked(entries: &[crate::types::BindGroupLayoutEntry]) -> Self {
        let mut sorted = entries.to_vec();
        rune_core::sort::small_sort_unstable_by(&mut sorted, |a, b| a.binding < b.binding);
        BindGroupLayout { entries: sorted.into(), valid: true }
    }
}


impl PipelineLayout {
    fn invalid() -> Self {
        PipelineLayout {
            raw: Arc::new(LayoutRaw {
                invalid: true,
                bases: Vec::new(),
                stage_counts: [Counts::default(); 3],
                required_groups: 0,
                stages: Default::default(),
                immediates: 0,
                groups: Vec::new(),
            }),
        }
    }
    /// The layout of a pipeline whose own couldn't be derived: no group and no immediate, so
    /// `get_bind_group_layout` has nothing to hand out.
    pub(super) fn empty() -> Arc<LayoutRaw> {
        Arc::new(LayoutRaw {
            invalid: false,
            bases: Vec::new(),
            stage_counts: [Counts::default(); 3],
            required_groups: 0,
            stages: Default::default(),
            immediates: 0,
            groups: Vec::new(),
        })
    }

    pub(super) fn try_from_groups(groups: &[Option<&BindGroupLayout>], immediate_size: u32) -> Result<Self, String> {
        if groups.iter().flatten().any(|l| !l.valid) {
            return Ok(Self::invalid());
        }
        let mut stages: [EntryPointResources; 3] = Default::default();
        let slices: SmallVec<Option<&[crate::types::BindGroupLayoutEntry]>, 8> =
            groups.iter().map(|slot| slot.map(|l| l.entries.as_ref())).collect();
        let planned = plan_pipeline_layout_slots(
            &slices,
            immediate_size,
            super::MAX_IMMEDIATE_SIZE,
            |s, group, binding, allocated| {
                stages[s].insert(ResourceBinding { group, binding }, bind_target_from_slots(allocated));
            },
        )?;
        for s in 0..3 {
            stages[s].immediates_buffer = planned.immediates_buffer[s];
            stages[s].sizes_buffer = planned.sizes_buffer[s];
        }
        let entries = groups
            .iter()
            .map(|layout| layout.map_or_else(|| Arc::from([]), |l| l.entries.clone()))
            .collect();
        Ok(PipelineLayout {
            raw: Arc::new(LayoutRaw {
                invalid: false,
                bases: planned.bases,
                stage_counts: planned.stage_counts,
                required_groups: planned.required_groups,
                stages,
                immediates: immediate_size,
                groups: entries,
            }),
        })
    }
}
