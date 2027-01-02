//! Concrete zero-vtable `Dx12Device` entry points, plus re-exported `Dx12Instance` and
//! `Dx12Adapter`.

#![allow(unsafe_code)]

mod adapter;
mod loader;

pub use adapter::{Dx12Adapter, Dx12Instance};
pub use loader::{CommandSignatures, D3d12Lib, DeviceKey, supports_d3d12_placed_suballocation};

use std::sync::{Arc, OnceLock};

use rune_win32::Win32::Foundation::LUID;

use crate::win_com::d3d12::{D3D12_RESOURCE_STATES, ID3D12Device, ID3D12Resource};

pub(crate) use loader::{Dx12Counters, Dx12Live};
use crate::dx12::command::{Dx12CommandEncoder, Dx12QuerySet};
use crate::dx12::descriptor_heap::{DescriptorHeapStats, DescriptorHeaps};
use crate::dx12::pipeline::{
    Dx12BindGroup, Dx12BindGroupDescriptor, Dx12BindGroupLayout, Dx12ComputePipeline,
    Dx12ComputePipelineDescriptor, Dx12ComputePipelineRef, Dx12PipelineCache, Dx12PipelineLayout,
    Dx12PipelineLayoutDescriptor, Dx12RenderPipeline, Dx12RenderPipelineDescriptor,
    Dx12RenderPipelineRef, PipelineCacheIdentity, RootSignatureCache,
};
use crate::dx12::shader::{Dx12ShaderModule, ShaderError};
use crate::dx12::sync::Dx12SyncState;
use crate::dx12::upload::{
    Dx12Buffer, Dx12MemoryAllocator, Dx12Sampler, Dx12Texture, MemoryStats, UploadRingStats,
};
use crate::dx12::Dx12Error;
use crate::error_hub::{DeviceLostCallback, ErrorHub, ErrorScopeGuard, UncapturedErrorHandler};
use crate::types;

/// Concrete zero-vtable DX12 GPU device.
#[derive(Clone)]
pub struct Dx12Device {
    key: DeviceKey,
    pub(crate) raw: ID3D12Device,
    pub(crate) adapter_luid: LUID,
    pub(crate) vendor_id: u32,
    pub(crate) sub_sys_id: u32,
    pub(crate) revision: u32,
    pub(crate) is_software: bool,
    pub(crate) allow_parallel_dxil_pso: bool,
    pub(crate) supports_pipeline_library: bool,
    pub(crate) is_uma: bool,
    pub(crate) info: types::AdapterInfo,
    pub(crate) features: types::Features,
    pub(crate) limits: types::Limits,
    pub(crate) lib: Arc<D3d12Lib>,
    pub(crate) shader_compiler: types::Dx12Compiler,
    pub(crate) heaps: Arc<DescriptorHeaps>,
    pub(crate) allocator: Arc<Dx12MemoryAllocator>,
    pub(crate) sync: Arc<Dx12SyncState>,
    pub(crate) cmd_sigs: Arc<OnceLock<CommandSignatures>>,
    pub(crate) root_signatures: Arc<RootSignatureCache>,
    pub(crate) error_hub: Arc<ErrorHub>,
    pub(crate) counters: Arc<Dx12Counters>,
}

impl Dx12Device {
    #[inline]
    pub fn key(&self) -> DeviceKey {
        self.key
    }

    /// Returns `true` once the D3D12 device has been lost/removed (`O(1)` via `RemovalFence`)
    /// or destroyed and polled.
    #[inline]
    pub fn is_lost(&self) -> bool {
        self.error_hub.is_lost() || self.sync.removal_fence.is_removed(&self.raw)
    }

    /// Monotonic counter incremented on every recorded device error.
    #[inline]
    pub fn error_gen(&self) -> u64 {
        self.error_hub.error_gen()
    }

    pub fn push_error_scope(&self, filter: types::ErrorFilter) {
        let _scope_id = self.error_hub.push_scope_raw(filter);
    }

    pub fn pop_error_scope(&self) -> Option<types::Error> {
        self.error_hub.pop_latest_for_current_thread()
    }

    #[must_use]
    pub fn push_error_scope_guard(&self, filter: types::ErrorFilter) -> ErrorScopeGuard {
        self.error_hub.push_error_scope(filter)
    }

    pub fn on_uncaptured_error(&self, cb: Arc<dyn UncapturedErrorHandler>) {
        self.error_hub.on_uncaptured_error(cb);
    }

    pub fn set_device_lost_callback(&self, cb: DeviceLostCallback) {
        self.error_hub.set_device_lost_callback(cb);
    }

    pub fn destroy(&self) {
        self.sync.trim_unused();
        self.root_signatures.trim_unused();
        self.error_hub.destroy();
    }

    /// Drops idle pooled command allocators, closed command lists, excess recycled upload slabs,
    /// and expired cached root-signature entries without touching in-flight GPU submissions.
    pub fn trim_unused(&self) {
        self.sync.trim_unused();
        self.root_signatures.trim_unused();
    }

    pub fn record_error(&self, err: types::Error) {
        self.error_hub.report(err);
    }

    #[must_use]
    pub fn get_internal_counters(&self) -> types::InternalCounters {
        self.counters.snapshot()
    }

    #[inline]
    pub fn raw_device(&self) -> &ID3D12Device {
        &self.raw
    }

    #[inline]
    pub fn raw_d3d12_device(&self) -> &ID3D12Device {
        &self.raw
    }

    #[inline]
    pub fn adapter_luid(&self) -> LUID {
        self.adapter_luid
    }

    #[inline]
    pub fn adapter_info(&self) -> &types::AdapterInfo {
        &self.info
    }

    #[inline]
    pub fn features(&self) -> types::Features {
        self.features
    }

    #[inline]
    pub fn limits(&self) -> &types::Limits {
        &self.limits
    }

    #[inline]
    pub fn is_software(&self) -> bool { self.is_software }

    #[inline]
    pub fn is_uma(&self) -> bool { self.is_uma }

    #[inline]
    pub fn has_drain_marker(&self) -> bool { self.sync.drain.has_marker() }

    #[inline]
    pub fn placed_suballocation_enabled(&self) -> bool {
        self.allocator.placed_suballoc_safe()
    }

    #[inline]
    pub fn command_signatures_initialized(&self) -> bool {
        self.cmd_sigs.get().is_some()
    }

    pub(crate) fn command_signatures(&self) -> Result<&CommandSignatures, Dx12Error> {
        if let Some(sigs) = self.cmd_sigs.get() {
            return Ok(sigs);
        }
        let built = CommandSignatures::create(&self.raw)?;
        drop(self.cmd_sigs.set(built));
        Ok(self.cmd_sigs.get().expect("initialized above"))
    }

    pub fn descriptor_heap_stats(&self) -> DescriptorHeapStats {
        self.heaps.stats()
    }

    pub fn memory_stats(&self) -> MemoryStats {
        self.allocator.stats()
    }

    pub fn upload_ring_stats(&self) -> UploadRingStats {
        self.sync.upload_ring.stats()
    }

    /// Wraps an externally created `ID3D12Resource` (such as a D3D11/MF shared texture or swapchain
    /// back buffer) as a typed [`Dx12Texture`].
    pub fn texture_from_raw(
        &self,
        resource: ID3D12Resource,
        desc: &types::TextureDescriptor<types::Label<'_>, &[types::TextureFormat]>,
        initial_state: D3D12_RESOURCE_STATES,
    ) -> Dx12Texture {
        self.texture_from_raw_plane(resource, desc, initial_state, 0)
    }

    pub fn texture_from_raw_plane(
        &self,
        resource: ID3D12Resource,
        desc: &types::TextureDescriptor<types::Label<'_>, &[types::TextureFormat]>,
        initial_state: D3D12_RESOURCE_STATES,
        plane_slice: u32,
    ) -> Dx12Texture {
        Dx12Texture::from_existing_plane(
            self.raw.clone(),
            Arc::clone(&self.heaps),
            &self.sync,
            resource,
            desc,
            initial_state,
            plane_slice,
        )
    }

    pub fn create_buffer(
        &self,
        desc: &types::BufferDescriptor<types::Label<'_>>,
    ) -> Result<Dx12Buffer, Dx12Error> {
        if desc.size > self.limits.max_buffer_size {
            return Err(Dx12Error::InvalidArgument(format!(
                "buffer size {} exceeds max_buffer_size ({})",
                desc.size, self.limits.max_buffer_size
            )));
        }
        Dx12Buffer::new(&self.raw, &self.allocator, &self.sync, desc)
    }

    pub fn create_texture(
        &self,
        desc: &types::TextureDescriptor<types::Label<'_>, &[types::TextureFormat]>,
    ) -> Result<Dx12Texture, Dx12Error> {
        Dx12Texture::new(&self.raw, &self.allocator, &self.heaps, &self.sync, desc)
    }

    pub fn create_sampler(
        &self,
        desc: &types::SamplerDescriptor<types::Label<'_>>,
    ) -> Result<Dx12Sampler, Dx12Error> {
        Dx12Sampler::new(&self.raw, &self.heaps, desc)
    }

    pub fn create_shader_dxbc(
        &self,
        label: types::Label<'_>,
        bytecode: &[u8],
    ) -> Result<Dx12ShaderModule, ShaderError> {
        Dx12ShaderModule::from_dxbc(label, bytecode)
    }

    pub fn create_shader_dxil(
        &self,
        label: types::Label<'_>,
        bytecode: &[u8],
    ) -> Result<Dx12ShaderModule, ShaderError> {
        Dx12ShaderModule::from_dxil(label, bytecode)
    }

    pub fn create_shader_hlsl(
        &self,
        label: types::Label<'_>,
        hlsl: &str,
        entry_point: &str,
        target_profile: &str,
    ) -> Result<Dx12ShaderModule, ShaderError> {
        Dx12ShaderModule::from_hlsl(label, hlsl, entry_point, target_profile)
    }

    pub fn create_shader_wgsl(&self, label: types::Label<'_>, wgsl: &str) -> Dx12ShaderModule {
        Dx12ShaderModule::from_wgsl(label, wgsl)
    }

    pub fn create_bind_group_layout(
        &self,
        label: types::Label<'_>,
        entries: &[types::BindGroupLayoutEntry],
    ) -> Dx12BindGroupLayout {
        Dx12BindGroupLayout::new(label, entries)
    }

    pub fn create_bind_group(
        &self,
        desc: &Dx12BindGroupDescriptor<'_>,
    ) -> Result<Dx12BindGroup, Dx12Error> {
        Dx12BindGroup::new(&self.raw, &self.heaps, desc)
    }

    pub fn create_pipeline_layout(
        &self,
        desc: &Dx12PipelineLayoutDescriptor<'_>,
    ) -> Result<Dx12PipelineLayout, Dx12Error> {
        Dx12PipelineLayout::new(&self.raw, &self.lib, &self.root_signatures, desc)
    }

    /// Stable adapter and driver identity encoded inside `RUNEDXC1` pipeline cache headers.
    #[must_use]
    pub fn pipeline_cache_identity(&self) -> PipelineCacheIdentity {
        PipelineCacheIdentity::new(
            self.vendor_id,
            self.info.device,
            self.sub_sys_id,
            self.revision,
            &self.info.driver_info,
            &self.info.name,
        )
    }

    /// Creates an `ID3D12PipelineLibrary`-backed cache, returning `(cache, rejected_initial_data)`.
    #[must_use]
    pub fn create_pipeline_cache(
        &self,
        label: types::Label<'_>,
        initial_data: Option<&[u8]>,
    ) -> (Dx12PipelineCache, bool) {
        Dx12PipelineCache::new(
            &self.raw,
            self.key,
            self.pipeline_cache_identity(),
            self.supports_pipeline_library,
            initial_data,
            label,
        )
    }

    fn check_pipeline_cache_device(&self, cache: Option<&Dx12PipelineCache>) -> Result<(), Dx12Error> {
        if let Some(cache) = cache
            && cache.device_key() != self.key
        {
            return Err(Dx12Error::InvalidArgument(
                "cross-device DX12 pipeline cache".into(),
            ));
        }
        Ok(())
    }

    pub fn create_render_pipeline(
        &self,
        desc: &Dx12RenderPipelineDescriptor<'_>,
    ) -> Result<Dx12RenderPipeline, Dx12Error> {
        self.create_render_pipeline_cached(desc, None)
    }

    pub fn create_render_pipeline_cached(
        &self,
        desc: &Dx12RenderPipelineDescriptor<'_>,
        cache: Option<&Dx12PipelineCache>,
    ) -> Result<Dx12RenderPipeline, Dx12Error> {
        self.check_pipeline_cache_device(cache)?;
        Dx12RenderPipeline::new_with_cache(
            &self.raw,
            desc,
            cache,
            &self.shader_compiler,
            self.is_software,
            self.allow_parallel_dxil_pso,
        )
    }

    pub(crate) fn create_render_pipeline_cached_ref(
        &self,
        desc: &Dx12RenderPipelineRef<'_>,
        cache: Option<&Dx12PipelineCache>,
    ) -> Result<Dx12RenderPipeline, Dx12Error> {
        self.check_pipeline_cache_device(cache)?;
        Dx12RenderPipeline::new_with_cache_ref(
            &self.raw,
            desc,
            cache,
            &self.shader_compiler,
            self.is_software,
            self.allow_parallel_dxil_pso,
        )
    }

    pub fn create_compute_pipeline(
        &self,
        desc: &Dx12ComputePipelineDescriptor<'_>,
    ) -> Result<Dx12ComputePipeline, Dx12Error> {
        self.create_compute_pipeline_cached(desc, None)
    }

    pub fn create_compute_pipeline_cached(
        &self,
        desc: &Dx12ComputePipelineDescriptor<'_>,
        cache: Option<&Dx12PipelineCache>,
    ) -> Result<Dx12ComputePipeline, Dx12Error> {
        self.check_pipeline_cache_device(cache)?;
        Dx12ComputePipeline::new_with_cache(
            &self.raw,
            desc,
            cache,
            &self.shader_compiler,
            self.is_software,
            self.allow_parallel_dxil_pso,
        )
    }

    pub(crate) fn create_compute_pipeline_cached_ref(
        &self,
        desc: &Dx12ComputePipelineRef<'_>,
        cache: Option<&Dx12PipelineCache>,
    ) -> Result<Dx12ComputePipeline, Dx12Error> {
        self.check_pipeline_cache_device(cache)?;
        Dx12ComputePipeline::new_with_cache_ref(
            &self.raw,
            desc,
            cache,
            &self.shader_compiler,
            self.is_software,
            self.allow_parallel_dxil_pso,
        )
    }

    pub fn create_command_encoder(
        &self,
        desc: &types::CommandEncoderDescriptor<types::Label<'_>>,
    ) -> Result<Dx12CommandEncoder, Dx12Error> {
        Dx12CommandEncoder::new(self, desc.label)
    }

    pub fn create_query_set(
        &self,
        desc: &types::QuerySetDescriptor<types::Label<'_>>,
    ) -> Result<Dx12QuerySet, Dx12Error> {
        Dx12QuerySet::new(&self.raw, desc)
    }

    /// Drives fence polling/waiting, reaps completed command buffers and upload slabs, and fires
    /// completed buffer-map and work-done callbacks strictly OUTSIDE all internal locks.
    pub fn poll(&self, poll_type: types::PollType) -> Result<types::PollStatus, types::PollError> {
        self.error_hub.fire_pending_destroy_on_poll();
        let published_before = self.sync.published_serial();
        let last_submitted = self.sync.fence.last_submitted();
        let wait_target = match &poll_type {
            types::PollType::Poll => None,
            types::PollType::Wait {
                submission_index,
                timeout,
            } => {
                let target = submission_index
                    .as_ref()
                    .map_or(published_before, |s| s.index);
                if target > last_submitted {
                    return Err(types::PollError::WrongSubmissionIndex(target, last_submitted));
                }
                Some((target, *timeout))
            }
        };

        let deadline = wait_target
            .and_then(|(_, timeout)| timeout.and_then(|d| rune_core::time::now().checked_add(d)));
        if let Some((target, timeout)) = wait_target {
            if target > 0 {
                match self.sync.fence.wait(&self.raw, target, timeout) {
                    Ok(true) => {}
                    Ok(false) => return Err(types::PollError::Timeout),
                    Err(e) if e.is_device_lost() => {
                        self.sync.fail_and_run_pending_maps_on_loss();
                        return Ok(types::PollStatus::Poll);
                    }
                    Err(_) => return Err(types::PollError::Timeout),
                }
            }
        }

        let Some(completed) = self.sync.fence.reached(&self.raw) else {
            // Device removed: fail pending map callbacks cleanly and NEVER fire work-done callbacks.
            self.sync.fail_and_run_pending_maps_on_loss();
            return Ok(types::PollStatus::Poll);
        };

        let Some((completed, published)) =
            self.sync.drain_for_poll(completed, wait_target.map(|(t, _)| t), deadline)?
        else {
            return Ok(types::PollStatus::Poll);
        };
        if completed >= last_submitted
            && published >= last_submitted
            && !self.sync.has_pending_or_active_callbacks_le(last_submitted)
        {
            self.sync.finish_pending_trim();
            Ok(types::PollStatus::QueueEmpty)
        } else if wait_target.is_some() {
            Ok(types::PollStatus::WaitSucceeded)
        } else {
            Ok(types::PollStatus::Poll)
        }
    }

    /// Fences the direct queue until all prior GPU work (including `Present1`) finishes, then
    /// polls to reap completed submissions and invoke ready callbacks strictly outside locks.
    pub(crate) fn wait_for_queue_idle(&self) -> Result<(), Dx12Error> {
        if let Err(err) = self.sync.wait_for_queue_idle() {
            if err.is_device_lost() {
                self.sync.fail_and_run_pending_maps_on_loss();
            } else {
                let done = self.sync.fence.reached(&self.raw).unwrap_or_else(|| self.sync.fence.completed());
                self.sync.reap_and_run_callbacks(done);
            }
            return Err(err);
        }
        self.poll(types::PollType::Poll).ok();
        Ok(())
    }
}

#[cfg(test)]
mod adapter_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod yuv_tests;
