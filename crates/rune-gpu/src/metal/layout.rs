//! Bind group layouts, pipeline layouts and bind groups. A pipeline layout hands each stage's
//! buffers, textures and samplers slots counted up group by group, as wgpu-hal does: immediates
//! first, then every group's entries in binding order, then the sizes buffer when a stage sees
//! a storage buffer. A bind group records its resources per stage at slots relative to its
//! group's first, so binding it is adding the layout's base.

use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use objc2_metal::{MTLSamplerState, MTLTexture};
use wgpu::custom::*;
use wgpu::naga::{self, back::msl};

use crate::lazy_init::SubresourceRange;
use super::resource::{Live, MetalBuffer, MetalSampler, MetalView, TextureRaw};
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
    /// `false` when returned from an out-of-bounds `get_bind_group_layout` inside an error scope.
    valid: bool,
}

#[derive(Debug)]
pub(crate) struct PipelineLayout {
    pub(super) raw: Arc<LayoutRaw>,
}

#[derive(Debug)]
pub(crate) struct LayoutRaw {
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
    /// `true` when created from an invalid layout or referencing any failed buffer, view, or sampler.
    pub(super) invalid: bool,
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

/// The bind target an entry takes in a stage, counting its slot.
fn target(ty: &wgpu::BindingType, counts: &mut Counts) -> msl::BindTarget {
    let mut target = msl::BindTarget::default();
    match *ty {
        wgpu::BindingType::Buffer { ty, .. } => {
            target.buffer = Some(counts.buffers);
            target.mutable = matches!(ty, wgpu::BufferBindingType::Storage { read_only: false });
            counts.buffers += 1;
        }
        wgpu::BindingType::Sampler(_) => {
            target.sampler = Some(msl::BindSamplerTarget::Resource(counts.samplers));
            counts.samplers += 1;
        }
        wgpu::BindingType::Texture { .. } => {
            target.texture = Some(counts.textures);
            counts.textures += 1;
        }
        wgpu::BindingType::StorageTexture { access, .. } => {
            target.texture = Some(counts.textures);
            target.mutable = access != wgpu::StorageTextureAccess::ReadOnly;
            counts.textures += 1;
        }
        ref other => super::unsupported!("binding {other:?}"),
    }
    target
}

impl BindGroupLayout {
    pub(crate) fn new(desc: &wgpu::BindGroupLayoutDescriptor<'_>) -> Self {
        let mut entries = desc.entries.to_vec();
        entries.sort_by_key(|e| e.binding);
        if entries.iter().any(|e| e.count.is_some()) { super::unsupported!("binding arrays") }
        BindGroupLayout { entries: entries.into(), valid: true }
    }
}

impl BindGroupLayoutInterface for BindGroupLayout {}

impl PipelineLayout {
    pub(crate) fn new(desc: &wgpu::PipelineLayoutDescriptor<'_>) -> Self {
        let groups: Vec<_> = desc.bind_group_layouts.iter()
            .map(|layout| layout.map(|l| l.as_custom::<BindGroupLayout>().expect("a Metal bind group layout")))
            .collect();
        Self::from_groups(&groups, desc.immediate_size)
    }

    /// The layout of a pipeline whose own couldn't be derived: no group and no immediate, so
    /// `get_bind_group_layout` has nothing to hand out.
    pub(super) fn empty() -> Arc<LayoutRaw> {
        Self::from_groups(&[], 0).raw
    }

    pub(super) fn from_groups(groups: &[Option<&BindGroupLayout>], immediate_size: u32) -> Self {
        let mut counts = [Counts::default(); 3];
        let mut stages: [msl::EntryPointResources; 3] = Default::default();
        let mut storage = [false; 3];
        if immediate_size > 0 {
            for (s, resources) in stages.iter_mut().enumerate() {
                resources.immediates_buffer = Some(counts[s].buffers);
                counts[s].buffers += 1;
            }
        }
        let mut bases = Vec::new();
        let mut entries = Vec::new();
        for (group, layout) in groups.iter().enumerate() {
            bases.push(counts);
            entries.push(layout.map_or_else(|| Arc::from([]), |l| l.entries.clone()));
            let Some(layout) = layout else { continue };
            for entry in layout.entries.iter() {
                let binding = naga::ResourceBinding { group: group as u32, binding: entry.binding };
                for (s, stage) in STAGES.iter().enumerate() {
                    if !entry.visibility.contains(*stage) { continue }
                    storage[s] |= matches!(entry.ty, wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { .. }, .. });
                    stages[s].resources.insert(binding, target(&entry.ty, &mut counts[s]));
                }
            }
        }
        for s in 0..3 {
            if storage[s] { stages[s].sizes_buffer = Some(counts[s].buffers); }
        }
        PipelineLayout { raw: Arc::new(LayoutRaw { bases, stages, immediates: immediate_size, groups: entries }) }
    }
}

impl PipelineLayoutInterface for PipelineLayout {}

impl BindGroup {
    pub(crate) fn new(desc: &wgpu::BindGroupDescriptor<'_>, live: Live) -> Self {
        let layout = desc.layout.as_custom::<BindGroupLayout>().expect("a Metal bind group layout");
        if !layout.valid {
            return BindGroup { raw: Arc::new(GroupRaw { invalid: true, live: Some(live), ..GroupRaw::default() }) };
        }
        let mut group = GroupRaw { live: Some(live), ..GroupRaw::default() };
        let mut counts = [Counts::default(); 3];
        let mut dynamic = 0;
        for entry in layout.entries.iter() {
            let resource = &desc.entries.iter().find(|e| e.binding == entry.binding).expect("a bind group entry for every layout entry").resource;
            let dynamic_index = match entry.ty {
                wgpu::BindingType::Buffer { has_dynamic_offset: true, .. } => { dynamic += 1; Some(dynamic - 1) }
                _ => None,
            };
            if let (wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { .. }, .. }, wgpu::BindingResource::Buffer(b)) = (&entry.ty, resource) {
                let size = b.size.map_or_else(|| b.buffer.size() - b.offset, |s| s.get());
                group.sizes.push((entry.binding, u32::try_from(size).unwrap_or(u32::MAX)));
            }
            for (s, stage) in STAGES.iter().enumerate() {
                if !entry.visibility.contains(*stage) { continue }
                let slot = target(&entry.ty, &mut counts[s]);
                let binds = &mut group.stages[s];
                match resource {
                    wgpu::BindingResource::Buffer(b) => {
                        let store = b.buffer.as_custom::<MetalBuffer>().expect("a Metal buffer").store.clone();
                        if !store.is_valid() {
                            group.invalid = true;
                            continue;
                        }
                        if slot.mutable { drop(store.gpu_write()); }
                        binds.buffers.push(BufferBind { slot: slot.buffer.unwrap(), store, offset: b.offset, dynamic: dynamic_index });
                    }
                    wgpu::BindingResource::TextureView(v) => {
                        let view = &v.as_custom::<MetalView>().expect("a Metal texture view").raw;
                        let Some(raw) = &view.raw else {
                            group.invalid = true;
                            continue;
                        };
                        binds.textures.push((slot.texture.unwrap(), raw.clone()));
                        if let Some(uses) = &view.uses && !group.texture_uses.iter().any(|u| Arc::ptr_eq(u, uses)) {
                            group.texture_uses.push(uses.clone());
                        }
                        if let Some(tex) = &view.texture
                            && !group.lazy_views.iter().any(|(t, r)| Arc::ptr_eq(t, tex) && *r == view.range)
                        {
                            group.lazy_views.push((tex.clone(), view.range));
                        }
                        group.owners.extend(view.owner.clone());
                    }
                    wgpu::BindingResource::Sampler(sampler) => {
                        let Some(msl::BindSamplerTarget::Resource(at)) = slot.sampler else { unreachable!() };
                        let Some(raw) = &sampler.as_custom::<MetalSampler>().expect("a Metal sampler").raw.0 else {
                            group.invalid = true;
                            continue;
                        };
                        binds.samplers.push((at, raw.clone()));
                    }
                    other => super::unsupported!("bind group resource {other:?}"),
                }
            }
        }
        BindGroup { raw: Arc::new(group) }
    }
}

impl BindGroupInterface for BindGroup {}
