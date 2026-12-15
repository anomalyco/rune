//! Opening a [`MetalDevice`] and its queue: limits clamped to the hardware, and the [`Shared`]
//! state behind both.

#[cfg(test)]
use std::sync::atomic::AtomicU32;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, AtomicUsize};
use std::sync::{Arc, OnceLock};

#[cfg(debug_assertions)]
use objc2_foundation::NSString;
#[cfg(debug_assertions)]
use objc2_metal::{MTLCommandQueue, MTLEvent};
use objc2_metal::{MTLDevice, MTLGPUFamily};
use rune_core::sync::Mutex;

use super::super::Obj;
use super::super::queue::MetalQueue;
use super::super::submit::State;
#[cfg(feature = "metal-ray-query")]
use super::probe_residency_set;
use super::{ErrorScopes, Lost, MetalDevice, Shared};

pub(in crate::metal) fn new(
    device: Obj<dyn MTLDevice>,
    caps: crate::features::MetalCapabilities,
    supported_features: wgpu::Features,
    desc: &wgpu::DeviceDescriptor<'_>,
) -> Result<(MetalDevice, MetalQueue), wgpu::RequestDeviceError> {
    if desc.required_features.intersects(wgpu::Features::all_experimental_mask())
        && !desc.experimental_features.is_enabled()
    {
        return Err(wgpu::RequestDeviceError::from_message(
            "Experimental features require `ExperimentalFeatures::enabled()`".into(),
        ));
    }
    let unsupported = desc.required_features - supported_features;
    if !unsupported.is_empty() {
        return Err(wgpu::RequestDeviceError::from_message(format!(
            "Metal device does not support required features: {unsupported:?}",
        )));
    }
    let queue = device.newCommandQueue().ok_or_else(|| {
        wgpu::RequestDeviceError::from_message("Metal device could not create a command queue".into())
    })?;
    let event = device.newSharedEvent().ok_or_else(|| {
        wgpu::RequestDeviceError::from_message("Metal device does not support MTLSharedEvent".into())
    })?;
    #[cfg(debug_assertions)]
    {
        queue.setLabel(Some(&NSString::from_str("rune metal queue")));
        event.setLabel(Some(&NSString::from_str("rune metal event")));
    }
    let device_name = device.name().to_string();
    let timestamp_period = crate::query_check::timestamp_period_for_device(&device_name);
    let shared_textures = AtomicBool::new(crate::shared_texture::device_supports_shared_textures(
        caps.apple1,
        &device_name,
    ));
    let counter_caps = super::super::query::CounterCaps {
        timestamp_stage: caps.timestamp_query,
        blit_boundary: caps.timestamp_at_blit_boundary,
        draw_boundary: caps.timestamp_at_draw_boundary,
        dispatch_boundary: caps.timestamp_at_dispatch_boundary,
        statistic_set: caps.statistic_counter_set,
    };
    let hw_max_color = crate::features::max_color_attachments(caps);
    let max_color_attachments = desc.required_limits.max_color_attachments.min(hw_max_color);
    let apple4 = device.supportsFamily(MTLGPUFamily::Apple4);
    let apple7 = device.supportsFamily(MTLGPUFamily::Apple7);
    let hw_max_bytes = crate::features::max_color_attachment_bytes_per_sample(apple4, caps);
    let max_color_attachment_bytes_per_sample = desc
        .required_limits
        .max_color_attachment_bytes_per_sample
        .min(hw_max_bytes);
    let hw_max_array_elements = crate::binding_array::max_elements_per_shader_stage(apple4, caps);
    let hw_max_array_samplers = crate::binding_array::max_sampler_elements_per_shader_stage(apple7, caps);
    let binding_array_limits = crate::binding_array::BindingArrayLimits {
        max_elements_per_shader_stage: desc
            .required_limits
            .max_binding_array_elements_per_shader_stage
            .min(hw_max_array_elements),
        max_sampler_elements_per_shader_stage: desc
            .required_limits
            .max_binding_array_sampler_elements_per_shader_stage
            .min(hw_max_array_samplers),
    };
    let sample_counts = crate::features::SampleCounts {
        x2: device.supportsTextureSampleCount(2),
        x4: device.supportsTextureSampleCount(4),
        x8: device.supportsTextureSampleCount(8),
    };
    let hw_rq = crate::ray_query::adapter_limits(caps);
    let ray_query_limits = crate::ray_query::RayQueryLimits::clamp_for_device(
        desc.required_features,
        &desc.required_limits,
        hw_rq,
    );
    #[cfg(feature = "metal-ray-query")]
    let supports_residency_set = probe_residency_set(&device);
    let supports_indirect = crate::features::supports_indirect_first_instance(caps);
    let supports_bgr10_xr = caps.apple3 && objc2::available!(macos = 11.0, ios = 10.0, tvos = 10.0, visionos = 1.0);
    let msl = AtomicU16::new(crate::msl_version::encode_msl_version(caps.msl_version));
    let shared = Arc::new(Shared {
        key: crate::types::DeviceKey::next(),
        error_gen: AtomicU64::new(0),
        error_hub: crate::error_hub::ErrorHub::new(),
        queue,
        event,
        msl,
        builtin_disabled: AtomicBool::new(false),
        shared_textures,
        max_color_attachments: max_color_attachments as usize,
        max_color_attachment_bytes_per_sample,
        sample_counts,
        supports_indirect,
        supports_bgr10_xr,
        device_features: desc.required_features,
        binding_array_limits,
        ray_query_limits,
        #[cfg(feature = "metal-ray-query")]
        supports_residency_set,
        #[cfg(all(test, feature = "metal-ray-query"))]
        force_legacy_residency: AtomicBool::new(false),
        counter_caps,
        timestamp_period,
        state: Mutex::new(State::default()),
        pool: super::super::pool::SubmitPool::default(),
        buffers: Arc::default(),
        bind_groups: Arc::default(),
        textures: Arc::default(),
        render_pipelines: Arc::default(),
        recording: AtomicUsize::new(0),
        blit_encoders: AtomicU64::new(0),
        shared_texture_zeros: AtomicU64::new(0),
        has_spares: AtomicBool::new(false),
        spare_stores: Mutex::new(Vec::new()),
        zeros: OnceLock::new(),
        timestamp_scratch: OnceLock::new(),
        default_external_texture_params: OnceLock::new(),
        #[cfg(feature = "metal-ray-query")]
        rt_zero_buffer: OnceLock::new(),
        default_depth_stencil: OnceLock::new(),
        builtin: Mutex::new(crate::builtin_lib::BuiltinLibSet::new()),
        lost: Mutex::new(Lost::default()),
        dispatch: Mutex::new(()),
        scopes: Mutex::new(ErrorScopes::default()),
        uncaptured: Mutex::new(None),
        #[cfg(test)]
        faults: AtomicU32::new(0),
        device,
    });
    let mut limits = desc.required_limits.clone();
    limits.max_color_attachments = max_color_attachments;
    limits.max_binding_array_elements_per_shader_stage = binding_array_limits.max_elements_per_shader_stage;
    limits.max_binding_array_sampler_elements_per_shader_stage = binding_array_limits.max_sampler_elements_per_shader_stage;
    limits.max_blas_primitive_count = ray_query_limits.max_blas_primitive_count;
    limits.max_blas_geometry_count = ray_query_limits.max_blas_geometry_count;
    limits.max_tlas_instance_count = ray_query_limits.max_tlas_instance_count;
    limits.max_acceleration_structures_per_shader_stage = ray_query_limits.max_acceleration_structures_per_shader_stage;
    limits.max_buffers_and_acceleration_structures_per_shader_stage = limits
        .max_buffers_and_acceleration_structures_per_shader_stage
        .min(crate::ray_query::MAX_BUFFERS_AND_ACCELERATION_STRUCTURES_PER_SHADER_STAGE);
    let device = MetalDevice { shared: shared.clone(), features: desc.required_features, limits };
    Ok((device, MetalQueue(shared)))
}
