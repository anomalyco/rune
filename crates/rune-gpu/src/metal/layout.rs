//! Bind group layouts, pipeline layouts and bind groups. A pipeline layout hands each stage's
//! buffers, textures and samplers slots counted up group by group, as wgpu-hal does: immediates
//! first, then every group's entries in binding order (each `ExternalTexture` reserving 3
//! consecutive texture slots for `plane0..=plane2` and 1 buffer slot for
//! `NagaExternalTextureParams`), then the sizes buffer when a stage sees a storage buffer. A bind
//! group records its resources per stage at slots relative to its group's first, so binding it is
//! adding the layout's base.

use std::collections::BTreeMap;
use std::sync::Arc;
use super::submit::TextureUses;

use objc2_metal::{MTLBuffer, MTLSamplerState, MTLTexture};
use wgpu::custom::*;

use super::shader::{
    BindExternalTextureTarget, BindSamplerTarget, BindTarget, EntryPointResources, ResourceBinding,
};

use crate::lazy_init::SubresourceRange;
use super::external_texture::{self, MetalExternalTexture};
use super::resource::{Live, MetalBuffer, MetalSampler, MetalView, TextureRaw, ViewRaw};
use super::store::Store;
use super::{Obj, Shared, send_sync};

/// The stages a pipeline binds resources for: vertex and fragment for render pipelines, then compute.
pub(super) const STAGES: [wgpu::ShaderStages; 3] = [wgpu::ShaderStages::VERTEX, wgpu::ShaderStages::FRAGMENT, wgpu::ShaderStages::COMPUTE];

/// The compute stage's index in `STAGES`.
pub(super) const COMPUTE: usize = 2;

/// Slots of each kind a stage has handed out.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Counts {
    pub(super) buffers: u8,
    pub(super) textures: u8,
    pub(super) samplers: u8,
}

pub(crate) struct BindGroupLayout {
    /// Sorted by binding.
    pub(super) entries: Arc<[wgpu::BindGroupLayoutEntry]>,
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
    pub(super) stages: [EntryPointResources; 3],
    /// Declared element counts for storage buffer `binding_array` entries, for Naga's
    /// `_mslBufferSizes` layout.
    #[cfg_attr(not(feature = "metal-wgsl-compiler"), allow(dead_code))]
    pub(super) binding_array_lengths: BTreeMap<ResourceBinding, u32>,
    pub(super) immediates: u32,
    /// Each group's entries, for `get_bind_group_layout` and binding-array validation.
    groups: Vec<Arc<[wgpu::BindGroupLayoutEntry]>>,
}

impl LayoutRaw {
    /// Returns the layout entry at `(group, binding)`, if present.
    #[cfg_attr(not(feature = "metal-wgsl-compiler"), allow(dead_code))]
    pub(super) fn entry(&self, group: u32, binding: u32) -> Option<&wgpu::BindGroupLayoutEntry> {
        let entries = self.groups.get(group as usize)?;
        entries
            .binary_search_by_key(&binding, |e| e.binding)
            .ok()
            .map(|i| &entries[i])
    }

    /// Whether any entry in this pipeline layout declares a binding array (`count: Some(_)`).
    pub(super) fn has_binding_arrays(&self) -> bool {
        self.groups.iter().any(|g| g.iter().any(|e| e.count.is_some()))
    }

    /// Group `index`'s layout, as a pipeline made with this layout hands it out. Reports a
    /// validation error and returns an invalid empty layout if `index` is out of bounds.
    pub(super) fn group(&self, shared: &Shared, index: u32) -> DispatchBindGroupLayout {
        let (entries, valid) = match self.groups.get(index as usize) {
            Some(entries) => (entries.clone(), true),
            None => {
                shared.report(wgpu::ErrorFilter::Validation, format!("no bind group {index} in the pipeline's layout"));
                (Arc::from([]), false)
            }
        };
        DispatchBindGroupLayout::custom(BindGroupLayout { entries, valid })
    }
}

pub(crate) struct BindGroup {
    pub(super) raw: Arc<GroupRaw>,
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
    /// Number of dynamic buffer offsets expected when binding this group.
    pub(super) dynamic_count: usize,
    pub(super) stages: [StageBinds; 3],
    /// Storage buffers' bound lengths by `(binding, array_index, byte_size)`, which the sizes
    /// buffer reports (`array_index == 0` for non-array storage buffers).
    pub(super) sizes: Vec<(u32, u32, u32)>,
    /// Deduplicated indirect textures and pinned buffers referenced through Tier 2 argument
    /// buffers, retained here and declared via `useResource:` on render/compute encoders.
    pub(super) indirect_resources: Vec<super::arg_buffer::ResourceUse>,
    /// Deduplicated TLAS resources bound by this group with their unioned shader-stage visibility.
    #[cfg(feature = "metal-ray-query")]
    pub(super) tlas_uses: Vec<(wgpu::ShaderStages, Arc<super::ray_query::TlasRaw>)>,
    /// Samplers referenced via `gpuResourceID()` inside Tier 2 argument buffers (not `MTLResource`,
    /// so not passed to `useResource:`, but retained until GPU execution completes).
    #[allow(dead_code, reason = "held to keep samplers referenced via gpuResourceID alive")]
    pub(super) retained_samplers: Vec<Obj<dyn MTLSamplerState>>,
    /// In-flight usage counters of shared textures bound by this group.
    pub(super) texture_uses: Vec<Arc<TextureUses>>,
    /// Lazy-initialized texture views (Private render targets and uninitialized Shared textures)
    /// bound by this group.
    pub(super) lazy_views: Vec<(Arc<TextureRaw>, SubresourceRange)>,
    /// Owners of the textures it binds that this backend didn't make.
    #[allow(dead_code, reason = "held, never read")]
    owners: Vec<super::Owner>,
    #[allow(dead_code, reason = "held, never read")]
    live: Option<Live>,
}

#[derive(Debug, Default)]
pub(super) struct StageBinds {
    pub(super) buffers: Vec<BufferBind>,
    /// Immutable Tier 2 binding-array argument buffers at relative stage buffer slots.
    pub(super) arg_buffers: Vec<(u8, Obj<dyn MTLBuffer>)>,
    /// Bound top-level acceleration structures at relative stage buffer slots.
    #[cfg(feature = "metal-ray-query")]
    pub(super) acceleration_structures: Vec<(u8, Arc<super::ray_query::TlasRaw>)>,
    pub(super) textures: Vec<(u8, Obj<dyn MTLTexture>)>,
    pub(super) samplers: Vec<(u8, Obj<dyn MTLSamplerState>)>,
}

#[derive(Debug)]
pub(super) struct BufferBind {
    pub(super) slot: u8,
    /// Resolved to its current storage when the group is applied.
    pub(super) store: Arc<Store>,
    pub(super) offset: u64,
    /// Its index among the group's dynamic offsets.
    pub(super) dynamic: Option<usize>,
}

send_sync!(GroupRaw);
super::shader::debug_stub!(BindGroupLayout, PipelineLayout, LayoutRaw, BindGroup, GroupRaw);

/// The bind target an entry takes in a stage, advancing `counts` with overflow checks.
pub(super) fn try_target(entry: &wgpu::BindGroupLayoutEntry, counts: &mut Counts) -> Result<BindTarget, String> {
    let mut target = BindTarget::default();
    if entry.count.is_some() {
        let Some(next) = counts.buffers.checked_add(1) else {
            return Err("stage buffer binding slots exceed maximum (255)".into());
        };
        target.buffer = Some(counts.buffers);
        counts.buffers = next;
        return Ok(target);
    }
    match entry.ty {
        wgpu::BindingType::Buffer { ty, .. } => {
            let Some(next) = counts.buffers.checked_add(1) else {
                return Err("stage buffer binding slots exceed maximum (255)".into());
            };
            target.buffer = Some(counts.buffers);
            target.mutable = matches!(ty, wgpu::BufferBindingType::Storage { read_only: false });
            counts.buffers = next;
        }
        wgpu::BindingType::Sampler(_) => {
            let Some(next) = counts.samplers.checked_add(1) else {
                return Err("stage sampler binding slots exceed maximum (255)".into());
            };
            target.sampler = Some(BindSamplerTarget::Resource(counts.samplers));
            counts.samplers = next;
        }
        wgpu::BindingType::Texture { .. } => {
            let Some(next) = counts.textures.checked_add(1) else {
                return Err("stage texture binding slots exceed maximum (255)".into());
            };
            target.texture = Some(counts.textures);
            counts.textures = next;
        }
        wgpu::BindingType::StorageTexture { access, .. } => {
            let Some(next) = counts.textures.checked_add(1) else {
                return Err("stage texture binding slots exceed maximum (255)".into());
            };
            target.texture = Some(counts.textures);
            target.mutable = access != wgpu::StorageTextureAccess::ReadOnly;
            counts.textures = next;
        }
        wgpu::BindingType::ExternalTexture => {
            let Some((planes, params, next_textures, next_buffers)) =
                crate::external_texture::allocate_external_texture_slots(counts.textures, counts.buffers)
            else {
                return Err("stage external texture binding slots exceed maximum (255)".into());
            };
            target.external_texture = Some(BindExternalTextureTarget { planes, params });
            counts.textures = next_textures;
            counts.buffers = next_buffers;
        }
        wgpu::BindingType::AccelerationStructure { .. } => {
            let Some(next) = counts.buffers.checked_add(1) else {
                return Err("stage buffer binding slots exceed maximum (255)".into());
            };
            target.buffer = Some(counts.buffers);
            counts.buffers = next;
        }
    }
    Ok(target)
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
        device_features: wgpu::Features,
        desc: &wgpu::BindGroupLayoutDescriptor<'_>,
    ) -> Self {
        let label = desc.label.unwrap_or("bind group layout");
        let mut entries = desc.entries.to_vec();
        entries.sort_unstable_by_key(|e| e.binding);
        for entry in &entries {
            if let Err(msg) = crate::external_texture::validate_bind_group_layout_entry(device_features, entry, label)
                .and_then(|()| crate::ray_query::validate_bind_group_layout_entry(device_features, entry, label))
            {
                shared.report(wgpu::ErrorFilter::Validation, msg);
                return Self::invalid();
            }
        }
        if let Err(msg) = crate::binding_array::validate_layout_entries(
            &entries,
            device_features,
            shared.binding_array_limits,
            label,
        ) {
            shared.report(wgpu::ErrorFilter::Validation, msg);
            return Self::invalid();
        }
        BindGroupLayout { entries: entries.into(), valid: true }
    }

    /// Builds a valid layout from already-validated entries (used by `derive::layout` and the
    /// dev-only `render_msl` translator).
    #[cfg_attr(not(feature = "metal-wgsl-compiler"), allow(dead_code))]
    pub(super) fn from_entries_unchecked(entries: &[wgpu::BindGroupLayoutEntry]) -> Self {
        let mut sorted = entries.to_vec();
        sorted.sort_unstable_by_key(|e| e.binding);
        BindGroupLayout { entries: sorted.into(), valid: true }
    }
}

impl BindGroupLayoutInterface for BindGroupLayout {}

impl PipelineLayout {
    fn invalid() -> Self {
        PipelineLayout {
            raw: Arc::new(LayoutRaw {
                invalid: true,
                bases: Vec::new(),
                stages: Default::default(),
                binding_array_lengths: Default::default(),
                immediates: 0,
                groups: Vec::new(),
            }),
        }
    }

    pub(crate) fn new(shared: &Shared, desc: &wgpu::PipelineLayoutDescriptor<'_>) -> Self {
        let label = desc.label.unwrap_or("pipeline layout");
        let mut groups = Vec::with_capacity(desc.bind_group_layouts.len());
        for (i, layout) in desc.bind_group_layouts.iter().enumerate() {
            match layout {
                None => groups.push(None),
                Some(l) => match l.as_custom::<BindGroupLayout>() {
                    Some(bgl) => groups.push(Some(bgl)),
                    None => {
                        shared.report(
                            wgpu::ErrorFilter::Validation,
                            format!("{label}: bind group layout {i} does not belong to Rune's Metal backend"),
                        );
                        return Self::invalid();
                    }
                },
            }
        }
        if !groups.iter().flatten().any(|l| !l.valid)
            && let Err(msg) = crate::binding_array::validate_pipeline_layout_entries(
                groups.iter().flatten().map(|l| l.entries.as_ref()),
                shared.binding_array_limits,
                label,
            )
            .and_then(|()| {
                crate::ray_query::validate_pipeline_layout_as_counts(
                    groups.iter().flatten().map(|l| l.entries.as_ref()),
                    shared.ray_query_limits,
                    label,
                )
            })
        {
            shared.report(wgpu::ErrorFilter::Validation, msg);
            return Self::invalid();
        }
        match Self::try_from_groups(&groups, desc.immediate_size) {
            Ok(layout) => layout,
            Err(msg) => {
                shared.report(wgpu::ErrorFilter::Validation, format!("{label}: {msg}"));
                Self::invalid()
            }
        }
    }

    /// The layout of a pipeline whose own couldn't be derived: no group and no immediate, so
    /// `get_bind_group_layout` has nothing to hand out.
    pub(super) fn empty() -> Arc<LayoutRaw> {
        Arc::new(LayoutRaw {
            invalid: false,
            bases: Vec::new(),
            stages: Default::default(),
            binding_array_lengths: Default::default(),
            immediates: 0,
            groups: Vec::new(),
        })
    }

    pub(super) fn try_from_groups(groups: &[Option<&BindGroupLayout>], immediate_size: u32) -> Result<Self, String> {
        if groups.iter().flatten().any(|l| !l.valid) {
            return Ok(Self::invalid());
        }
        let mut counts = [Counts::default(); 3];
        let mut stages: [EntryPointResources; 3] = Default::default();
        let mut binding_array_lengths = BTreeMap::new();
        let mut storage = [false; 3];
        if immediate_size > 0 {
            for (s, resources) in stages.iter_mut().enumerate() {
                resources.immediates_buffer = Some(counts[s].buffers);
                counts[s].buffers += 1;
            }
        }
        let mut bases = Vec::with_capacity(groups.len());
        let mut entries = Vec::with_capacity(groups.len());
        for (group, layout) in groups.iter().enumerate() {
            bases.push(counts);
            entries.push(layout.map_or_else(|| Arc::from([]), |l| l.entries.clone()));
            let Some(layout) = layout else { continue };
            for entry in layout.entries.iter() {
                let binding = ResourceBinding { group: group as u32, binding: entry.binding };
                let is_storage = matches!(entry.ty, wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { .. }, .. });
                if let Some(count) = entry.count && is_storage {
                    binding_array_lengths.insert(binding, count.get());
                }
                for (s, stage) in STAGES.iter().enumerate() {
                    if !entry.visibility.contains(*stage) { continue }
                    storage[s] |= is_storage;
                    stages[s].resources.insert(binding, try_target(entry, &mut counts[s])?);
                }
            }
        }
        for s in 0..3 {
            if storage[s] { stages[s].sizes_buffer = Some(counts[s].buffers); }
        }
        Ok(PipelineLayout {
            raw: Arc::new(LayoutRaw { invalid: false, bases, stages, binding_array_lengths, immediates: immediate_size, groups: entries }),
        })
    }
}

impl PipelineLayoutInterface for PipelineLayout {}

impl BindGroup {
    fn invalid(device_id: usize, live: Live) -> Self {
        BindGroup { raw: Arc::new(GroupRaw { invalid: true, device_id, live: Some(live), ..GroupRaw::default() }) }
    }

    pub(crate) fn new(shared: &Shared, desc: &wgpu::BindGroupDescriptor<'_>, live: Live) -> Self {
        let label = desc.label.unwrap_or("bind group");
        let device_id = shared.device_id();
        let Some(layout) = desc.layout.as_custom::<BindGroupLayout>() else {
            shared.report(
                wgpu::ErrorFilter::Validation,
                format!("{label}: bind group layout does not belong to Rune's Metal backend"),
            );
            return Self::invalid(device_id, live);
        };
        if !layout.valid {
            return Self::invalid(device_id, live);
        }
        let mut group = GroupRaw { device_id, live: Some(live), ..GroupRaw::default() };
        let mut counts = [Counts::default(); 3];
        let mut dynamic = 0;
        for entry in layout.entries.iter() {
            let Some(found) = desc.entries.iter().find(|e| e.binding == entry.binding) else {
                shared.report(
                    wgpu::ErrorFilter::Validation,
                    format!("{label}: missing bind group entry for binding {}", entry.binding),
                );
                group.invalid = true;
                return BindGroup { raw: Arc::new(group) };
            };
            let resource = &found.resource;
            if entry.count.is_some() {
                if !super::arg_buffer::bind_array_entry(shared, &mut group, &mut counts, entry, resource, label) {
                    return BindGroup { raw: Arc::new(group) };
                }
                continue;
            }
            let dynamic_index = match entry.ty {
                wgpu::BindingType::Buffer { has_dynamic_offset: true, .. } => { dynamic += 1; Some(dynamic - 1) }
                _ => None,
            };

            if matches!(entry.ty, wgpu::BindingType::ExternalTexture) {
                let bound = match resource {
                    wgpu::BindingResource::ExternalTexture(ext) => {
                        let Some(metal_ext) = ext.as_custom::<MetalExternalTexture>() else {
                            shared.report(
                                wgpu::ErrorFilter::Validation,
                                format!("{label}: binding {} external texture does not belong to Rune's Metal backend", entry.binding),
                            );
                            group.invalid = true;
                            return BindGroup { raw: Arc::new(group) };
                        };
                        metal_ext.snapshot_for_bind(shared, entry.binding, label)
                    }
                    wgpu::BindingResource::TextureView(v) => {
                        external_texture::bind_texture_view(shared, v, entry.binding, label)
                    }
                    other => {
                        shared.report(
                            wgpu::ErrorFilter::Validation,
                            format!("{label}: binding {} expects ExternalTexture or TextureView, got {other:?}", entry.binding),
                        );
                        None
                    }
                };
                let Some(bound) = bound else {
                    group.invalid = true;
                    return BindGroup { raw: Arc::new(group) };
                };
                for view in &bound.views {
                    track_view(&mut group, view);
                }
                for (s, stage) in STAGES.iter().enumerate() {
                    if !entry.visibility.contains(*stage) { continue }
                    let slot = match try_target(entry, &mut counts[s]) {
                        Ok(slot) => slot,
                        Err(msg) => {
                            shared.report(wgpu::ErrorFilter::Validation, format!("{label}: {msg}"));
                            group.invalid = true;
                            return BindGroup { raw: Arc::new(group) };
                        }
                    };
                    let Some(ext_slot) = slot.external_texture else {
                        group.invalid = true;
                        return BindGroup { raw: Arc::new(group) };
                    };
                    let binds = &mut group.stages[s];
                    for i in 0..3 {
                        binds.textures.push((ext_slot.planes[i], bound.planes[i].clone()));
                    }
                    binds.buffers.push(BufferBind {
                        slot: ext_slot.params,
                        store: bound.params.clone(),
                        offset: 0,
                        dynamic: None,
                    });
                }
                continue;
            }

            if let (wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { .. }, .. }, wgpu::BindingResource::Buffer(b)) = (&entry.ty, resource) {
                let size = b.size.map_or_else(|| b.buffer.size().saturating_sub(b.offset), |s| s.get());
                group.sizes.push((entry.binding, 0, u32::try_from(size).unwrap_or(u32::MAX)));
            }
            if let Some(actual) = match resource {
                wgpu::BindingResource::TextureViewArray(a) => Some(a.len()),
                wgpu::BindingResource::SamplerArray(a) => Some(a.len()),
                wgpu::BindingResource::BufferArray(a) => Some(a.len()),
                wgpu::BindingResource::AccelerationStructureArray(a) => Some(a.len()),
                _ => None,
            } {
                if let Err(msg) = crate::binding_array::validate_array_binding_len(
                    shared.device_features,
                    entry.count,
                    actual,
                    entry.binding,
                    label,
                ) {
                    shared.report(wgpu::ErrorFilter::Validation, msg);
                }
                group.invalid = true;
                return BindGroup { raw: Arc::new(group) };
            }
            if let wgpu::BindingResource::TextureView(v) = resource
                && let Some(mv) = v.as_custom::<MetalView>()
                && mv.raw.raw.is_some()
            {
                track_view(&mut group, &mv.raw);
            }
            for (s, stage) in STAGES.iter().enumerate() {
                if !entry.visibility.contains(*stage) { continue }
                let slot = match try_target(entry, &mut counts[s]) {
                    Ok(slot) => slot,
                    Err(msg) => {
                        shared.report(wgpu::ErrorFilter::Validation, format!("{label}: {msg}"));
                        group.invalid = true;
                        return BindGroup { raw: Arc::new(group) };
                    }
                };
                let binds = &mut group.stages[s];
                match resource {
                    wgpu::BindingResource::Buffer(b) => {
                        let (wgpu::BindingType::Buffer { .. }, Some(at)) = (&entry.ty, slot.buffer) else {
                            shared.report(
                                wgpu::ErrorFilter::Validation,
                                format!("{label}: binding {} layout type {:?} does not accept Buffer", entry.binding, entry.ty),
                            );
                            group.invalid = true;
                            return BindGroup { raw: Arc::new(group) };
                        };
                        let Some(mb) = b.buffer.as_custom::<MetalBuffer>() else {
                            shared.report(
                                wgpu::ErrorFilter::Validation,
                                format!("{label}: binding {} buffer does not belong to Rune's Metal backend", entry.binding),
                            );
                            group.invalid = true;
                            return BindGroup { raw: Arc::new(group) };
                        };
                        let store = mb.store.clone();
                        if !store.is_valid() {
                            group.invalid = true;
                            continue;
                        }
                        if slot.mutable { drop(store.gpu_write()); }
                        binds.buffers.push(BufferBind { slot: at, store, offset: b.offset, dynamic: dynamic_index });
                    }
                    wgpu::BindingResource::TextureView(v) => {
                        let Some(at) = slot.texture else {
                            shared.report(
                                wgpu::ErrorFilter::Validation,
                                format!("{label}: binding {} layout type {:?} does not accept TextureView", entry.binding, entry.ty),
                            );
                            group.invalid = true;
                            return BindGroup { raw: Arc::new(group) };
                        };
                        let Some(mv) = v.as_custom::<MetalView>() else {
                            shared.report(
                                wgpu::ErrorFilter::Validation,
                                format!("{label}: binding {} TextureView does not belong to Rune's Metal backend", entry.binding),
                            );
                            group.invalid = true;
                            return BindGroup { raw: Arc::new(group) };
                        };
                        let Some(raw) = &mv.raw.raw else {
                            group.invalid = true;
                            continue;
                        };
                        binds.textures.push((at, raw.clone()));
                    }
                    wgpu::BindingResource::Sampler(sampler) => {
                        let Some(BindSamplerTarget::Resource(at)) = slot.sampler else {
                            shared.report(
                                wgpu::ErrorFilter::Validation,
                                format!("{label}: binding {} layout type {:?} does not accept Sampler", entry.binding, entry.ty),
                            );
                            group.invalid = true;
                            return BindGroup { raw: Arc::new(group) };
                        };
                        let Some(ms) = sampler.as_custom::<MetalSampler>() else {
                            shared.report(
                                wgpu::ErrorFilter::Validation,
                                format!("{label}: binding {} sampler does not belong to Rune's Metal backend", entry.binding),
                            );
                            group.invalid = true;
                            return BindGroup { raw: Arc::new(group) };
                        };
                        let Some(raw) = &ms.raw.raw else {
                            group.invalid = true;
                            continue;
                        };
                        binds.samplers.push((at, raw.clone()));
                    }
                    wgpu::BindingResource::AccelerationStructure(tlas) => {
                        let (wgpu::BindingType::AccelerationStructure { .. }, Some(at)) = (&entry.ty, slot.buffer) else {
                            shared.report(
                                wgpu::ErrorFilter::Validation,
                                format!("{label}: binding {} layout type {:?} does not accept AccelerationStructure", entry.binding, entry.ty),
                            );
                            group.invalid = true;
                            return BindGroup { raw: Arc::new(group) };
                        };
                        #[cfg(feature = "metal-ray-query")]
                        {
                            let Some(mt) = tlas.as_custom::<super::ray_query::MetalTlas>() else {
                                shared.report(
                                    wgpu::ErrorFilter::Validation,
                                    format!("{label}: binding {} TLAS does not belong to Rune's Metal backend", entry.binding),
                                );
                                group.invalid = true;
                                return BindGroup { raw: Arc::new(group) };
                            };
                            if mt.raw.device_id != device_id || !mt.raw.is_valid() {
                                shared.report(
                                    wgpu::ErrorFilter::Validation,
                                    format!("{label}: binding {} TLAS is invalid or belongs to another device", entry.binding),
                                );
                                group.invalid = true;
                                return BindGroup { raw: Arc::new(group) };
                            }
                            binds.acceleration_structures.push((at, mt.raw.clone()));
                            if let Some((vis, _)) = group.tlas_uses.iter_mut().find(|(_, existing)| Arc::ptr_eq(existing, &mt.raw)) {
                                *vis |= entry.visibility;
                            } else {
                                group.tlas_uses.push((entry.visibility, mt.raw.clone()));
                            }
                        }
                        #[cfg(not(feature = "metal-ray-query"))]
                        {
                            let _ = (at, tlas);
                            shared.report(
                                wgpu::ErrorFilter::Validation,
                                format!("{label}: binding {} TLAS requires Features::EXPERIMENTAL_RAY_QUERY (enable the `metal-ray-query` feature)", entry.binding),
                            );
                            group.invalid = true;
                            return BindGroup { raw: Arc::new(group) };
                        }
                    }
                    wgpu::BindingResource::ExternalTexture(_) => {
                        shared.report(
                            wgpu::ErrorFilter::Validation,
                            format!("{label}: binding {} layout type {:?} does not accept ExternalTexture", entry.binding, entry.ty),
                        );
                        group.invalid = true;
                        return BindGroup { raw: Arc::new(group) };
                    }
                    other => {
                        shared.report(
                            wgpu::ErrorFilter::Validation,
                            super::unsupported_message(format_args!("bind group resource {other:?}")),
                        );
                        group.invalid = true;
                        return BindGroup { raw: Arc::new(group) };
                    }
                }
            }
        }
        group.dynamic_count = dynamic;
        BindGroup { raw: Arc::new(group) }
    }
}

impl BindGroupInterface for BindGroup {}
