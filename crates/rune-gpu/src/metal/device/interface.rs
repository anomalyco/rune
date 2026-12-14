//! [`MetalDevice`] as a `wgpu` device: the resources it makes, error scopes, and loss.

#![allow(unsafe_code)]

use std::future::ready;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use wgpu::custom::*;

use super::super::cache::PipelineCache;
use super::super::encode::{MetalEncoder, zero_texture};
use super::super::info;
use super::super::layout::{BindGroup, BindGroupLayout, PipelineLayout};
use super::super::resource::{Live, MetalBuffer, MetalSampler, MetalTexture};
use super::super::shader::ShaderModule;
use super::{MetalDevice, Uncaptured};

impl DeviceInterface for MetalDevice {
    fn features(&self) -> wgpu::Features { self.features }
    fn limits(&self) -> wgpu::Limits { self.limits.clone() }
    fn adapter_info(&self) -> wgpu::AdapterInfo { info(&self.shared.device) }
    fn create_shader_module(&self, desc: wgpu::ShaderModuleDescriptor<'_>, checks: wgpu::ShaderRuntimeChecks) -> DispatchShaderModule {
        DispatchShaderModule::custom(ShaderModule::new(&self.shared, desc, checks))
    }
    unsafe fn create_shader_module_passthrough(&self, desc: &wgpu::ShaderModuleDescriptorPassthrough<'_>) -> DispatchShaderModule {
        DispatchShaderModule::custom(ShaderModule::passthrough(&self.shared, desc))
    }
    fn create_bind_group_layout(&self, desc: &wgpu::BindGroupLayoutDescriptor<'_>) -> DispatchBindGroupLayout {
        DispatchBindGroupLayout::custom(BindGroupLayout::new(&self.shared, self.features, desc))
    }
    fn create_bind_group(&self, desc: &wgpu::BindGroupDescriptor<'_>) -> DispatchBindGroup {
        DispatchBindGroup::custom(BindGroup::new(&self.shared, desc, Live::new(&self.shared.bind_groups)))
    }
    fn create_pipeline_layout(&self, desc: &wgpu::PipelineLayoutDescriptor<'_>) -> DispatchPipelineLayout {
        DispatchPipelineLayout::custom(PipelineLayout::new(&self.shared, desc))
    }
    fn create_render_pipeline(&self, desc: &wgpu::RenderPipelineDescriptor<'_>) -> DispatchRenderPipeline {
        DispatchRenderPipeline::custom(super::super::pipeline::create(&self.shared, desc))
    }
    fn create_mesh_pipeline(&self, _: &wgpu::MeshPipelineDescriptor<'_>) -> DispatchRenderPipeline {
        // `unsupported!` spelled out: its `super::unsupported_message` path only resolves one level below `metal`.
        panic!("{}", super::super::unsupported_message(format_args!("mesh shaders")))
    }
    fn create_compute_pipeline(&self, desc: &wgpu::ComputePipelineDescriptor<'_>) -> DispatchComputePipeline {
        DispatchComputePipeline::custom(super::super::compute::create(&self.shared, desc))
    }
    unsafe fn create_pipeline_cache(&self, desc: &wgpu::PipelineCacheDescriptor<'_>) -> DispatchPipelineCache {
        let (cache, refused) = PipelineCache::new(&self.shared.device, desc);
        if refused && !desc.fallback {
            let label = desc.label.unwrap_or("PipelineCache");
            self.shared.report(wgpu::ErrorFilter::Validation, format!("{label}: the data isn't a cache for this GPU and macOS build"));
        }
        DispatchPipelineCache::custom(cache)
    }
    fn create_buffer(&self, desc: &wgpu::BufferDescriptor<'_>) -> DispatchBuffer {
        DispatchBuffer::custom(MetalBuffer::new(&self.shared, desc.size, desc.usage, desc.label))
    }
    fn create_texture(&self, desc: &wgpu::TextureDescriptor<'_>) -> DispatchTexture {
        let texture = MetalTexture::new(&self.shared, self.features, desc);
        let raw = texture.raw.clone();
        if !raw.is_valid() {
            return DispatchTexture::custom(texture);
        }
        if raw.is_shared() {
            // Shared textures start uninitialized in `lazy_init` and zero per subresource on the
            // CPU on first read or partial write, avoiding an eager pass at creation and never
            // opening a blit command encoder (#3806, #6101).
        } else if raw.is_lazy() {
            // Single-aspect 2D Private RENDER_ATTACHMENT textures clear lazily via render passes.
        } else if raw.format.is_depth_stencil_format()
            && raw.dimension == wgpu::TextureDimension::D2
        {
            let subs = (0..raw.layers).flat_map(|layer| {
                (0..raw.mips).map(move |mip| crate::lazy_init::Subresource { mip, layer })
            });
            self.shared.clear_subresources(&raw, subs);
        } else if raw.sample_count == 1 {
            let Some(zeros) = self.shared.zeros() else {
                drop(raw);
                return DispatchTexture::custom(MetalTexture::invalid(&self.shared, desc));
            };
            self.shared.upload("zero_texture", |blit| zero_texture(blit, zeros, &raw), [raw.clone() as _], None);
        }
        DispatchTexture::custom(texture)
    }
    fn create_external_texture(&self, desc: &wgpu::ExternalTextureDescriptor<'_>, planes: &[&wgpu::TextureView]) -> DispatchExternalTexture {
        DispatchExternalTexture::custom(super::super::external_texture::MetalExternalTexture::new(&self.shared, self.features, desc, planes))
    }
    fn create_blas(&self, desc: &wgpu::CreateBlasDescriptor<'_>, sizes: wgpu::BlasGeometrySizeDescriptors) -> (Option<u64>, DispatchBlas) {
        #[cfg(feature = "metal-ray-query")]
        {
            super::super::ray_query::create_blas(&self.shared, desc, sizes)
        }
        #[cfg(not(feature = "metal-ray-query"))]
        {
            let _ = sizes;
            let label = desc.label.unwrap_or("BLAS");
            self.shared.report(
                wgpu::ErrorFilter::Validation,
                format!("{label}: requires Features::EXPERIMENTAL_RAY_QUERY (enable the `metal-ray-query` feature)"),
            );
            (None, super::invalid_blas(&self.shared, label))
        }
    }
    fn create_tlas(&self, desc: &wgpu::CreateTlasDescriptor<'_>) -> DispatchTlas {
        #[cfg(feature = "metal-ray-query")]
        {
            super::super::ray_query::create_tlas(&self.shared, desc)
        }
        #[cfg(not(feature = "metal-ray-query"))]
        {
            let label = desc.label.unwrap_or("TLAS");
            self.shared.report(
                wgpu::ErrorFilter::Validation,
                format!("{label}: requires Features::EXPERIMENTAL_RAY_QUERY (enable the `metal-ray-query` feature)"),
            );
            DispatchTlas::custom(super::InvalidTlas)
        }
    }
    fn create_sampler(&self, desc: &wgpu::SamplerDescriptor<'_>) -> DispatchSampler {
        DispatchSampler::custom(MetalSampler::new(&self.shared, desc))
    }
    fn create_query_set(&self, desc: &wgpu::QuerySetDescriptor<'_>) -> DispatchQuerySet {
        DispatchQuerySet::custom(super::super::query::QuerySet::new(&self.shared, desc))
    }
    fn create_command_encoder(&self, desc: &wgpu::CommandEncoderDescriptor<'_>) -> DispatchCommandEncoder {
        DispatchCommandEncoder::custom(MetalEncoder::new(self.shared.clone(), desc.label))
    }
    fn create_render_bundle_encoder(&self, desc: &wgpu::RenderBundleEncoderDescriptor<'_>) -> DispatchRenderBundleEncoder {
        DispatchRenderBundleEncoder::custom(super::super::bundle::MetalRenderBundleEncoder::create(&self.shared, desc))
    }
    fn set_device_lost_callback(&self, callback: BoxDeviceLostCallback) {
        let mut lost = self.shared.lost.lock();
        match lost.message.clone() {
            Some(message) => {
                let reason = lost.reason;
                drop(lost);
                callback(reason, message);
            }
            None => lost.callback = Some(callback),
        }
    }
    fn on_uncaptured_error(&self, handler: Arc<dyn wgpu::UncapturedErrorHandler>) { *self.shared.uncaptured.lock() = Some(Uncaptured(handler)); }
    fn push_error_scope(&self, filter: wgpu::ErrorFilter) -> u32 {
        let mut scopes = self.shared.scopes.lock();
        scopes.next = scopes.next.wrapping_add(1);
        let id = scopes.next;
        scopes.stack.push((id, std::thread::current().id(), filter, None));
        id
    }
    fn pop_error_scope(&self, index: u32) -> Pin<Box<dyn PopErrorScopeFuture>> {
        let error = {
            let mut scopes = self.shared.scopes.lock();
            scopes.stack.iter().rposition(|(id, _, _, _)| *id == index).and_then(|pos| scopes.stack.remove(pos).3)
        };
        Box::pin(ready(error))
    }
    unsafe fn start_graphics_debugger_capture(&self) {}
    unsafe fn stop_graphics_debugger_capture(&self) {}
    fn poll(&self, poll: wgpu::wgt::PollType<u64>) -> Result<wgpu::PollStatus, wgpu::PollError> { self.shared.poll(poll) }
    fn get_internal_counters(&self) -> wgpu::InternalCounters {
        let counters = wgpu::InternalCounters::default();
        counters.hal.buffers.set(self.shared.buffers.load(Ordering::Relaxed));
        counters.hal.bind_groups.set(self.shared.bind_groups.load(Ordering::Relaxed));
        counters.hal.textures.set(self.shared.textures.load(Ordering::Relaxed));
        counters.hal.render_pipelines.set(self.shared.render_pipelines.load(Ordering::Relaxed));
        counters
    }
    fn generate_allocator_report(&self) -> Option<wgpu::AllocatorReport> { None }
    fn destroy(&self) {
        self.shared.mark_lost(wgpu::DeviceLostReason::Destroyed, "Device was destroyed.".to_owned());
    }
}
