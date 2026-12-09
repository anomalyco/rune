//! Bind group layouts, pipeline layouts and bind groups. A pipeline layout hands each stage's
//! buffers, textures and samplers slots counted up group by group, as wgpu-hal does: immediates
//! first, then every group's entries in binding order (each `ExternalTexture` reserving 3
//! consecutive texture slots for `plane0..=plane2` and 1 buffer slot for
//! `NagaExternalTextureParams`), then the sizes buffer when a stage sees a storage buffer. A bind
//! group records its resources per stage at slots relative to its group's first, so binding it is
//! adding the layout's base.

use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use objc2_metal::{MTLSamplerState, MTLTexture};
use wgpu::custom::*;
use wgpu::naga::{self, back::msl};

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

#[derive(Debug)]
pub(crate) struct BindGroupLayout {
    /// Sorted by binding.
    entries: Arc<[wgpu::BindGroupLayoutEntry]>,
    /// `false` when validation failed or returned from an out-of-bounds `get_bind_group_layout`.
    valid: bool,
}

#[derive(Debug)]
pub(crate) struct PipelineLayout {
    pub(super) raw: Arc<LayoutRaw>,
}

#[derive(Debug)]
pub(crate) struct LayoutRaw {
    /// `true` when constructed from an invalid `BindGroupLayout` or when slot allocation failed.
    pub(super) invalid: bool,
    /// Each group's first slots, per stage.
    pub(super) bases: Vec<[Counts; 3]>,
    pub(super) stages: [msl::EntryPointResources; 3],
    pub(super) immediates: u32,
    /// Each group's entries, for `get_bind_group_layout`.
    groups: Vec<Arc<[wgpu::BindGroupLayoutEntry]>>,
}

impl LayoutRaw {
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

#[derive(Debug)]
pub(crate) struct BindGroup {
    pub(super) raw: Arc<GroupRaw>,
}

#[derive(Debug, Default)]
pub(crate) struct GroupRaw {
    /// `true` when created from an invalid layout or referencing any failed buffer, view, sampler, or external texture.
    pub(super) invalid: bool,
    /// Owning logical `MetalDevice` identity (`Shared::device_id`).
    pub(super) device_id: usize,
    /// Number of dynamic buffer offsets expected when binding this group.
    pub(super) dynamic_count: usize,
    pub(super) stages: [StageBinds; 3],
    /// Storage buffers' bound lengths by binding, which the sizes buffer reports.
    pub(super) sizes: Vec<(u32, u32)>,
    /// In-flight usage counters of shared textures bound by this group.
    pub(super) texture_uses: Vec<Arc<AtomicUsize>>,
    /// Lazy-cleared Private render-target views bound by this group (empty for Classic/image groups).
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

/// The bind target an entry takes in a stage, advancing `counts` with overflow checks.
fn try_target(ty: &wgpu::BindingType, counts: &mut Counts) -> Result<msl::BindTarget, String> {
    let mut target = msl::BindTarget::default();
    match *ty {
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
            target.sampler = Some(msl::BindSamplerTarget::Resource(counts.samplers));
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
            target.external_texture = Some(msl::BindExternalTextureTarget { planes, params });
            counts.textures = next_textures;
            counts.buffers = next_buffers;
        }
        ref other => return Err(super::unsupported_message(format_args!("binding {other:?}"))),
    }
    Ok(target)
}

/// Records shared-texture usage tracking, lazy-clear tracking, and foreign owner retention for
/// `view` on `group`, deduplicating repeated references.
fn track_view(group: &mut GroupRaw, view: &ViewRaw) {
    if let Some(uses) = &view.uses
        && !group.texture_uses.iter().any(|u| Arc::ptr_eq(u, uses))
    {
        group.texture_uses.push(uses.clone());
    }
    if let Some(tex) = &view.texture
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
    fn invalid() -> Self {
        Self { entries: Arc::from([]), valid: false }
    }

    pub(crate) fn new(
        shared: &Shared,
        device_features: wgpu::Features,
        desc: &wgpu::BindGroupLayoutDescriptor<'_>,
    ) -> Self {
        let label = desc.label.unwrap_or("bind group layout");
        let mut entries = desc.entries.to_vec();
        entries.sort_by_key(|e| e.binding);
        for entry in &entries {
            if let Err(msg) = crate::external_texture::validate_bind_group_layout_entry(device_features, entry, label) {
                shared.report(wgpu::ErrorFilter::Validation, msg);
                return Self::invalid();
            }
            if entry.count.is_some() {
                super::unsupported!("binding arrays");
            }
        }
        BindGroupLayout { entries: entries.into(), valid: true }
    }

    /// Builds a valid layout from already-validated entries (used by `derive::layout` and the
    /// dev-only `render_msl` translator).
    pub(super) fn from_entries_unchecked(entries: &[wgpu::BindGroupLayoutEntry]) -> Self {
        let mut sorted = entries.to_vec();
        sorted.sort_by_key(|e| e.binding);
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
            immediates: 0,
            groups: Vec::new(),
        })
    }

    pub(super) fn try_from_groups(groups: &[Option<&BindGroupLayout>], immediate_size: u32) -> Result<Self, String> {
        if groups.iter().flatten().any(|l| !l.valid) {
            return Ok(Self::invalid());
        }
        let mut counts = [Counts::default(); 3];
        let mut stages: [msl::EntryPointResources; 3] = Default::default();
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
                let binding = naga::ResourceBinding { group: group as u32, binding: entry.binding };
                for (s, stage) in STAGES.iter().enumerate() {
                    if !entry.visibility.contains(*stage) { continue }
                    storage[s] |= matches!(entry.ty, wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { .. }, .. });
                    stages[s].resources.insert(binding, try_target(&entry.ty, &mut counts[s])?);
                }
            }
        }
        for s in 0..3 {
            if storage[s] { stages[s].sizes_buffer = Some(counts[s].buffers); }
        }
        Ok(PipelineLayout {
            raw: Arc::new(LayoutRaw { invalid: false, bases, stages, immediates: immediate_size, groups: entries }),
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
                    let slot = match try_target(&entry.ty, &mut counts[s]) {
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
                group.sizes.push((entry.binding, u32::try_from(size).unwrap_or(u32::MAX)));
            }
            if let wgpu::BindingResource::TextureView(v) = resource
                && let Some(mv) = v.as_custom::<MetalView>()
                && mv.raw.raw.is_some()
            {
                track_view(&mut group, &mv.raw);
            }
            for (s, stage) in STAGES.iter().enumerate() {
                if !entry.visibility.contains(*stage) { continue }
                let slot = match try_target(&entry.ty, &mut counts[s]) {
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
                        let Some(at) = slot.buffer else {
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
                        let Some(msl::BindSamplerTarget::Resource(at)) = slot.sampler else {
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
                        let Some(raw) = &ms.raw.0 else {
                            group.invalid = true;
                            continue;
                        };
                        binds.samplers.push((at, raw.clone()));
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
