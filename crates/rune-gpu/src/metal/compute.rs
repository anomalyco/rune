//! Compute pipelines and passes. As in render passes, bind groups apply at the next dispatch
//! against the pipeline bound then, and the sizes buffer and immediates travel as inline bytes.
//! A pass's timestamp writes sample at its start and end.

#![allow(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::Ordering;

#[cfg(debug_assertions)]
use rune_objc::NSString;
use rune_objc::Retained;
use rune_objc::metal::{MTLCommandBuffer, MTLComputeCommandEncoder, MTLComputePassDescriptor, MTLComputePipelineState, MTLResourceUsage, MTLSize};
use rune_core::sync::Mutex;


#[cfg(test)]
use super::binding::{clear_bind_group_slot, commit_bind_group_slot};
use super::binding::{
    BoundGroup, GROUPS, PassDeviceInfo, SmallU32, StageSlots, StoreCache, active_group_mask,
    bind_group_raw, recycle_pass_keep, run_clean_check, set_immediates,
};
use super::encode::Rec;
use super::layout::{COMPUTE, Counts, GroupRaw, LayoutRaw};
use super::resource::MetalBuffer;
use super::shader::{ResourceBinding};
use super::store::SWAPS;
use super::submit::Keep;
use super::{Obj, Shared, query, send_sync};

pub(crate) struct ComputePipeline {
    pub(super) shared: Arc<Shared>,
    pub(super) raw: Arc<ComputeRaw>,
}

pub(crate) struct ComputeRaw {
    /// Owning logical `MetalDevice` identity (`Shared::device_id`).
    pub(super) device_id: usize,
    /// `None` when pipeline creation failed inside an active wgpu error scope: passes skip it.
    pub(super) state: Option<Obj<MTLComputePipelineState>>,
    pub(super) layout: Arc<LayoutRaw>,
    /// The `(binding, array_index)` storage entries whose sizes the shader reads, in order.
    pub(super) sized: Vec<(ResourceBinding, u32)>,
    /// Byte lengths of each `var<workgroup>` parameter, rounded up to Metal's 16-byte alignment.
    pub(super) workgroup_memory: Box<[u32]>,
    pub(super) workgroup: MTLSize,
}
send_sync!(ComputeRaw);

pub(super) fn open_pass_encoder<T>(
    rec: &Mutex<Rec>, shared: &Shared, keep: Keep, label: Option<&str>, kind: &str, drawable: bool,
    make: impl FnOnce(&MTLCommandBuffer) -> Option<T>,
) -> Option<(T, Keep)> {
    let open = {
        let mut guard = rec.lock();
        match guard.begin_pass_buffer() {
            None => Err(Some(guard.take_dispatch_lost())),
            Some(cb) => match make(cb) {
                Some(raw) => { guard.passes_in_cb += 1; guard.drawable |= drawable; Ok(raw) }
                None => Err(None),
            },
        }
    };
    match open {
        Ok(raw) => Some((raw, keep)),
        Err(Some(dispatch)) => { shared.recycle(keep); if let Some(s) = dispatch { s.dispatch(); } None }
        Err(None) => {
            shared.recycle(keep);
            let fallback = format!("{kind} pass");
            let msg = format!("{}: Metal could not create a {kind} command encoder", label.unwrap_or(&fallback));
            if !shared.capture_any_error(msg.clone()) {
                let dispatch = { let mut g = rec.lock(); g.poison(&msg); g.take_dispatch_lost() };
                if let Some(s) = dispatch { s.dispatch(); }
            }
            None
        }
    }
}

/// Bind-group, `_mslBufferSizes`, immediate-data, and buffer-swap tracking shared by render and
/// compute passes.
#[derive(Debug)]
pub(super) struct PassBindings {
    groups: [BoundGroup; GROUPS],
    store_cache: StoreCache,
    /// Groups to apply at the next draw or dispatch, a bit each.
    dirty: u32,
    /// Bit `i` is set while `groups[i]` holds an invalid [`GroupRaw`].
    invalid_mask: u8,
    sizes_dirty: bool,
    sizes_scratch: SmallU32,
    immediates: Vec<u8>,
    immediates_dirty: bool,
    /// `SWAPS` when buffers were last bound: a swap since may have moved a bound buffer.
    swaps: u64,
}

impl PassBindings {
    pub(super) fn new() -> Self {
        Self {
            groups: Default::default(),
            store_cache: StoreCache::default(),
            dirty: 0,
            invalid_mask: 0,
            sizes_dirty: false,
            sizes_scratch: SmallU32::default(),
            immediates: Vec::new(),
            immediates_dirty: false,
            swaps: SWAPS.load(Ordering::Acquire),
        }
    }
    pub(super) fn swaps_unchanged(&self) -> bool { SWAPS.load(Ordering::Acquire) == self.swaps }
    fn bound(&self) -> u32 { self.groups.iter().enumerate().filter(|(_, g)| g.group.is_some()).fold(0, |m, (i, _)| m | 1 << i) }
    /// Advances `swaps` if any buffer storage swapped since the last check, invalidating cached
    /// resolved buffers and marking bound groups dirty.
    pub(super) fn sync_swaps(&mut self) -> bool {
        let swaps = SWAPS.load(Ordering::Acquire);
        if swaps == self.swaps { return false }
        self.swaps = swaps;
        self.store_cache.clear();
        for g in &mut self.groups { g.invalidate_buffers(); }
        self.dirty = self.bound();
        true
    }
    pub(super) fn on_pipeline_change(&mut self, relayout: bool, immediate_size: u32) {
        if relayout {
            self.dirty = self.bound();
            // Zeroed for a new layout, as wgpu-core does.
            self.immediates.clear();
            self.immediates.resize(immediate_size as usize, 0);
            self.immediates_dirty = true;
        }
        self.sizes_dirty = true;
    }
    pub(super) fn reset(&mut self) {
        for g in &mut self.groups { g.clear(); }
        self.store_cache.clear();
        self.dirty = 0;
        self.invalid_mask = 0;
        self.sizes_dirty = false;
        self.immediates.clear();
        self.immediates_dirty = false;
    }
    pub(super) fn set_bind_group_raw(&mut self, rec: &Mutex<Rec>, device: PassDeviceInfo, keep: &mut Keep, index: u32, group: Option<&Arc<GroupRaw>>, offsets: &[crate::types::DynamicOffset]) -> bool {
        bind_group_raw(rec, device, &mut self.groups, keep, &mut self.dirty, &mut self.invalid_mask, index, group, offsets)
    }
    pub(super) fn set_immediates(&mut self, offset: u32, data: &[u8]) -> bool {
        set_immediates(&mut self.immediates, &mut self.immediates_dirty, offset, data)
    }
    pub(super) fn flush<S>(
        &mut self, layout: &LayoutRaw, keep: &mut Keep, state: &mut S,
        mut on_error: impl FnMut(String),
        mut apply_group: impl FnMut(&mut BoundGroup, &mut StoreCache, &[Counts; 3], &mut Keep, &mut S) -> bool,
        upload_sizes: impl FnOnce(&[BoundGroup], &mut SmallU32, &mut Keep, &mut S) -> bool,
        upload_immediates: impl FnOnce(&[u8], &mut S),
    ) -> bool {
        if (self.invalid_mask & active_group_mask(layout.bases.len())) != 0 { return false }
        let mut required = layout.required_groups_mask();
        while required != 0 {
            let index = required.trailing_zeros() as usize;
            required &= required - 1;
            let Some(group) = self.groups[index].group.as_deref() else {
                on_error(format!("bind group at index {index} is missing for active pipeline layout"));
                return false;
            };
            let Some(expected) = layout.group_entries(index) else {
                on_error(format!("bind group at index {index} is out of range for active pipeline layout"));
                return false;
            };
            if !crate::bind_check::bind_group_layout_matches(&group.layout_entries, expected) {
                on_error(format!("bind group at index {index} does not match active pipeline layout"));
                return false;
            }
        }
        while self.dirty != 0 {
            let index = self.dirty.trailing_zeros() as usize;
            let bit = 1u32 << index;
            let Some(bases) = layout.bases.get(index) else { self.dirty &= !bit; continue };
            let Some(group) = self.groups[index].group.as_deref() else { self.dirty &= !bit; continue };
            if !layout.group_required(index) && !group.layout_entries.is_empty() {
                self.dirty &= !bit;
                continue;
            }
            if !apply_group(&mut self.groups[index], &mut self.store_cache, bases, keep, state) { return false }
            self.dirty &= !bit;
            self.sizes_dirty = true;
        }
        if self.sizes_dirty {
            if !upload_sizes(&self.groups, &mut self.sizes_scratch, keep, state) { return false }
            self.sizes_dirty = false;
        }
        if self.immediates_dirty {
            self.immediates_dirty = false;
            // No more than the layout declares, whatever `set_immediates` wrote past it.
            let immediates = &self.immediates[..self.immediates.len().min(layout.immediates as usize)];
            if !immediates.is_empty() { upload_immediates(immediates, state); }
        }
        true
    }
    #[cfg(test)]
    pub(super) fn invalid_mask(&self) -> u8 { self.invalid_mask }
    #[cfg(test)]
    pub(super) fn bump_swaps_for_test(&mut self) { self.swaps = self.swaps.wrapping_sub(1); }
    #[cfg(test)]
    pub(super) fn stage_group_for_test(
        &mut self,
        keep: &mut Keep,
        index: u32,
        group: Option<&Arc<GroupRaw>>,
        offsets: &[crate::types::DynamicOffset],
    ) -> bool {
        let index = index as usize;
        if index >= GROUPS { return false }
        let Some(group) = group else {
            return clear_bind_group_slot(&mut self.groups, &mut self.dirty, &mut self.invalid_mask, index);
        };
        debug_assert!(group.lazy_views.is_empty(), "GPU-free test groups must not carry lazy views");
        let same_group = self.groups[index].group.as_ref().is_some_and(|bound| Arc::ptr_eq(bound, group));
        if same_group && self.groups[index].offsets.as_slice() == offsets { return false }
        commit_bind_group_slot(&mut self.groups, keep, &mut self.dirty, &mut self.invalid_mask, index, same_group, group, offsets);
        true
    }
}

pub(crate) struct MetalComputePass {
    rec: Arc<Mutex<Rec>>,
    device: PassDeviceInfo,
    /// `None` when timestamp query set was invalid or Metal returned `nil` for the encoder.
    raw: Option<Obj<MTLComputeCommandEncoder>>,
    keep: Keep,
    pipeline: Option<Arc<ComputeRaw>>,
    bindings: PassBindings,
    slots: StageSlots,
    /// `true` once the active pipeline and bindings were validated and flushed with no subsequent
    /// pass-state mutation (callers still check `bindings.swaps_unchanged()` before skipping).
    compute_clean: bool,
}
send_sync!(MetalComputePass);
super::shader::debug_stub!(ComputePipeline, ComputeRaw, MetalComputePass);

impl MetalComputePass {
    fn new(rec: Arc<Mutex<Rec>>, device: PassDeviceInfo, raw: Option<Obj<MTLComputeCommandEncoder>>, keep: Keep) -> Self {
        MetalComputePass {
            rec, device, raw, keep, pipeline: None, bindings: PassBindings::new(),
            slots: StageSlots::default(), compute_clean: false,
        }
    }

    #[inline]
    pub(super) fn device_id(&self) -> usize { self.device.device_id }

    #[inline]
    fn ensure_dispatch_ready(&mut self) -> bool {
        let mut clean = self.compute_clean;
        let swaps_unchanged = self.bindings.swaps_unchanged();
        if !clean || !swaps_unchanged {
            self.compute_clean = false;
        }
        let ok = run_clean_check(&mut clean, swaps_unchanged, || self.flush());
        self.compute_clean = clean;
        ok
    }

    pub(super) fn begin_direct(
        rec: Arc<Mutex<Rec>>,
        label: Option<&str>,
        timestamp_writes: Option<(&query::QuerySet, Option<u32>, Option<u32>)>,
    ) -> Self {
        let shared = rec.lock().shared_arc();
        let device = PassDeviceInfo::from_shared(&shared);
        let d = MTLComputePassDescriptor::new();
        let mut keep = shared.keep_list();
        if !query::attach_compute_timestamps_direct(&shared, &d, &mut keep, timestamp_writes) {
            shared.recycle(keep);
            return Self::new(rec, device, None, Keep::default());
        }
        if !super::clear::flush_pass_pending_discards(&rec, |_, _| false) {
            shared.recycle(keep);
            return Self::new(rec, device, None, Keep::default());
        }
        let Some((raw, keep)) = open_pass_encoder(&rec, &shared, keep, label, "compute", false, |cb| {
            // SAFETY: `open_pass_encoder` yields an uncommitted `cb` with no active encoder, and
            // `d` was validated by `attach_compute_timestamps_direct`.
            unsafe { shared.compute_encoder(cb, &d) }
        }) else {
            return Self::new(rec, device, None, Keep::default());
        };
        #[cfg(debug_assertions)]
        raw.set_label(Some(&NSString::from_str(label.unwrap_or("rune metal compute pass"))));
        Self::new(rec, device, Some(raw), keep)
    }

    /// Applies what changed since the last dispatch against the bound pipeline. Returns `false`
    /// when the pass or any bound group required by the pipeline is invalid.
    #[inline(never)]
    fn flush(&mut self) -> bool {
        self.bindings.sync_swaps();
        let (Some(enc), Some(pipeline)) = (&self.raw, &self.pipeline) else { return false };
        let layout = &pipeline.layout;
        let rec = &self.rec;
        let device = self.device;
        self.bindings.flush(
            layout,
            &mut self.keep,
            &mut self.slots,
            |msg| {
                rec.lock().shared_arc().report(
                    crate::types::ErrorFilter::Validation,
                    format!("compute pass: {msg}"),
                );
            },
            |bound, store_cache, bases, keep, slots| {
                if !bound.ensure_buffers(COMPUTE..COMPUTE + 1, store_cache) { return false }
                let Some(group) = bound.group.as_deref() else { return false };
                let offsets = bound.offsets.as_slice();
                if offsets.len() != group.dynamic_count || !group.dynamic_bindings.is_empty() {
                    if let Err(msg) = crate::bind_check::validate_dynamic_offsets(
                        "compute pass",
                        group.dynamic_count,
                        group.dynamic_bindings.as_slice(),
                        offsets,
                        device.min_uniform_align,
                        device.min_storage_align,
                    ) {
                        rec.lock().shared_arc().report(crate::types::ErrorFilter::Validation, msg);
                        return false;
                    }
                }
                let mut buffers = bound.resolved_buffers().iter();
                let base = bases[COMPUTE];
                let binds = &group.stages[COMPUTE];
                // SAFETY: every `at` is checked against Metal's per-stage hardware table limits,
                // every buffer `offset` is verified `< buffer.size`, and resources stay alive in `keep`.
                unsafe {
                    for b in &binds.buffers {
                        let Some(buffer) = buffers.next() else { return false };
                        let dyn_off = match b.dynamic {
                            Some(i) => match offsets.get(i) { Some(&v) => u64::from(v), None => return false },
                            None => 0,
                        };
                        let Some(offset) = crate::bind_check::checked_buffer_bind_offset(
                            b.offset,
                            dyn_off,
                            b.bound_size,
                            buffer.size,
                        ) else {
                            rec.lock().shared_arc().report(
                                crate::types::ErrorFilter::Validation,
                                format!(
                                    "compute pass: buffer binding offset {} + dynamic offset {dyn_off} + size {} exceeds buffer length {}",
                                    b.offset, b.bound_size, buffer.size,
                                ),
                            );
                            return false;
                        };
                        let Some(at) = crate::bind_check::checked_buffer_slot(base.buffers, b.slot) else {
                            rec.lock().shared_arc().report(
                                crate::types::ErrorFilter::Validation,
                                format!(
                                    "compute pass: buffer slot {} + {} exceeds Metal limit ({})",
                                    base.buffers, b.slot, crate::bind_check::MAX_STAGE_BUFFERS,
                                ),
                            );
                            return false;
                        };
                        let addr = Retained::as_ptr(&buffer.raw).cast::<()>().addr();
                        if slots.bind_buffer(at, addr, offset) {
                            enc.set_buffer(Some(&buffer.raw), offset, at);
                            keep.retain(buffer);
                        }
                    }
                    for (slot, texture) in &binds.textures {
                        let Some(at) = crate::bind_check::checked_texture_slot(base.textures, *slot) else {
                            rec.lock().shared_arc().report(
                                crate::types::ErrorFilter::Validation,
                                format!(
                                    "compute pass: texture slot {} + {slot} exceeds Metal limit ({})",
                                    base.textures, crate::bind_check::MAX_STAGE_TEXTURES,
                                ),
                            );
                            return false;
                        };
                        let addr = Retained::as_ptr(texture).cast::<()>().addr();
                        if slots.bind_texture(at, addr) {
                            enc.set_texture(Some(texture), at);
                        }
                    }
                    for texture in &binds.used_textures {
                        enc.use_texture_resource(texture, MTLResourceUsage::Read);
                    }
                    for (slot, sampler) in &binds.samplers {
                        let Some(at) = crate::bind_check::checked_sampler_slot(base.samplers, *slot) else {
                            rec.lock().shared_arc().report(
                                crate::types::ErrorFilter::Validation,
                                format!(
                                    "compute pass: sampler slot {} + {slot} exceeds Metal limit ({})",
                                    base.samplers, crate::bind_check::MAX_STAGE_SAMPLERS,
                                ),
                            );
                            return false;
                        };
                        let addr = Retained::as_ptr(sampler).cast::<()>().addr();
                        if slots.bind_sampler(at, addr) {
                            enc.set_sampler_state(Some(sampler), at);
                        }
                    }
                }
                true
            },
            |groups, scratch, keep, slots| {
                let Some(slot) = layout.stages[COMPUTE].sizes_buffer else { return true };
                if pipeline.sized.is_empty() { return true }
                slots.invalidate_buffer(usize::from(slot));
                super::pass::context::upload_compute_sizes(rec, enc, slot, groups, &pipeline.sized, scratch, keep)
            },
            |immediates, slots| {
                if let Some(slot) = layout.stages[COMPUTE].immediates_buffer {
                    slots.invalidate_buffer(usize::from(slot));
                    super::pass::context::set_compute_bytes(enc, immediates, usize::from(slot));
                }
            },
        )
    }
}

impl MetalComputePass {
    pub(super) fn clear_pipeline_direct(&mut self) {
        self.pipeline = None;
        self.compute_clean = false;
    }

    pub(super) fn clear_pipeline_for_device(&mut self, pipeline_device_id: usize) {
        let had_raw = self.raw.is_some();
        self.clear_pipeline_direct();
        if had_raw
            && let Err(err) = crate::pass_check::validate_compute_pipeline_device(
                self.device.device_id,
                pipeline_device_id,
            )
        {
            self.rec.lock().shared_arc().report(crate::types::ErrorFilter::Validation, err);
        }
    }

    pub(super) fn set_pipeline_direct(&mut self, pipeline: &ComputePipeline) {
        if self.raw.is_none() { return }
        let next = &pipeline.raw;
        if let Err(err) = crate::pass_check::validate_compute_pipeline_device(
            self.device.device_id,
            next.device_id,
        ) {
            self.clear_pipeline_direct();
            self.rec.lock().shared_arc().report(crate::types::ErrorFilter::Validation, err);
            return;
        }
        if self.pipeline.as_ref().is_some_and(|p| Arc::ptr_eq(p, next)) { return }
        let Some(state) = &next.state else {
            self.clear_pipeline_direct();
            return;
        };
        let Some(enc) = &self.raw else { return };
        let relayout = self.pipeline.as_ref().is_none_or(|p| !Arc::ptr_eq(&p.layout, &next.layout));
        enc.set_compute_pipeline_state(state);
        for (index, &size) in next.workgroup_memory.iter().enumerate() {
            // SAFETY: `index` and 16-byte-aligned `size` match the `threadgroup` arguments.
            unsafe { enc.set_threadgroup_memory_length(size as usize, index) };
        }
        self.bindings.on_pipeline_change(relayout, next.layout.immediates);
        self.keep.retain(next);
        self.pipeline = Some(Arc::clone(next));
        self.compute_clean = false;
    }

    pub(super) fn set_bind_group_direct(&mut self, index: u32, group: Option<&Arc<GroupRaw>>, offsets: &[crate::types::DynamicOffset]) {
        if self.raw.is_some()
            && self.bindings.set_bind_group_raw(&self.rec, self.device, &mut self.keep, index, group, offsets)
        {
            self.compute_clean = false;
        }
    }

    pub(super) fn set_immediates_direct(&mut self, offset: u32, data: &[u8]) {
        if self.raw.is_some() && self.bindings.set_immediates(offset, data) {
            self.compute_clean = false;
        }
    }

    pub(super) fn dispatch_workgroups_direct(&mut self, x: u32, y: u32, z: u32) {
        if self.raw.is_none() || x == 0 || y == 0 || z == 0 { return }
        let shared = self.rec.lock().shared_arc();
        let max_groups = shared.max_compute_workgroups_per_dimension;
        if x > max_groups || y > max_groups || z > max_groups {
            shared.report(
                crate::types::ErrorFilter::Validation,
                format!(
                    "ComputePass::dispatch_workgroups: workgroup count ({x}, {y}, {z}) exceeds device limit {max_groups}"
                ),
            );
            return;
        }
        drop(shared);
        if !self.ensure_dispatch_ready() { return }
        let (Some(enc), Some(pipeline)) = (&self.raw, &self.pipeline) else { return };
        let groups = MTLSize { width: x as usize, height: y as usize, depth: z as usize };
        // SAFETY: `x`/`y`/`z` are non-zero and within `max_compute_workgroups_per_dimension`,
        // `ensure_dispatch_ready` verified an active compute pipeline and flushed all bound
        // resources, and `pipeline.workgroup` is the compiled shader's validated threadgroup size.
        unsafe { enc.dispatch_threadgroups(groups, pipeline.workgroup) };
    }

    pub(super) fn dispatch_workgroups_indirect_direct(&mut self, buffer: &MetalBuffer, indirect_offset: crate::types::BufferAddress) {
        if self.raw.is_none() { return }
        let shared = self.rec.lock().shared_arc();
        let validated = (|| -> Result<Option<(_, usize)>, String> {
            if !shared.supports_indirect { return Err("dispatch_workgroups_indirect: Metal device does not support indirect dispatch execution".into()) }
            if buffer.shared.device_id() != shared.device_id() { return Err("dispatch_workgroups_indirect: indirect buffer belongs to a different device".into()) }
            let Some(raw) = buffer.raw() else { return Ok(None) };
            crate::indirect::validate_dispatch(buffer.usage, indirect_offset, raw.size).map(|offset| Some((raw, offset)))
        })();
        let (raw, offset) = match validated {
            Ok(Some(v)) => v,
            Ok(None) => return,
            Err(error) => return shared.report(crate::types::ErrorFilter::Validation, error),
        };
        if !self.ensure_dispatch_ready() { return }
        let (Some(enc), Some(workgroup)) = (&self.raw, self.pipeline.as_ref().map(|p| p.workgroup)) else { return };
        // SAFETY: `offset` is 4-byte aligned and `offset..offset + 12` fits within `raw.size`.
        unsafe { enc.dispatch_threadgroups_indirect(&raw.raw, offset, workgroup) };
        self.keep.push(raw);
    }
}

impl Drop for MetalComputePass {
    fn drop(&mut self) {
        if let Some(raw) = self.raw.take() {
            // SAFETY: `self.raw` is owned exclusively by this pass and ended once in `Drop`.
            unsafe { raw.end_encoding() };
        }
        recycle_pass_keep(&self.rec, &mut self.keep);
    }
}
