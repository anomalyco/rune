//! Opening a [`MetalDevice`] and its queue: limits clamped to the hardware, and the [`Shared`]
//! state behind both.

#[cfg(test)]
use std::sync::atomic::AtomicU32;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, AtomicUsize};
use std::sync::{Arc, OnceLock};

#[cfg(debug_assertions)]
use rune_objc::NSString;
use rune_objc::metal::{MTLCommandQueue, MTLDevice, MTLGPUFamily};
use rune_core::sync::Mutex;

use super::super::Obj;
use super::super::queue::MetalQueue;
use super::super::submit::State;
use super::{ErrorScopes, Lost, MetalDevice, Shared};

pub(in crate::metal) fn new(
    device: Obj<MTLDevice>,
    caps: crate::features::MetalCapabilities,
    supported_features: crate::types::Features,
    desc: &crate::types::DeviceDescriptor<crate::types::Label<'_>>,
) -> Result<(MetalDevice, MetalQueue), crate::types::RequestDeviceError> {
    new_with_queue(device, None, caps, supported_features, desc)
}

pub(in crate::metal) fn new_with_queue(
    device: Obj<MTLDevice>,
    external_queue: Option<Obj<MTLCommandQueue>>,
    caps: crate::features::MetalCapabilities,
    supported_features: crate::types::Features,
    desc: &crate::types::DeviceDescriptor<crate::types::Label<'_>>,
) -> Result<(MetalDevice, MetalQueue), crate::types::RequestDeviceError> {
    if desc.required_features.intersects(crate::types::Features::all_experimental_mask())
        && !desc.experimental_features.is_enabled()
    {
        return Err(crate::types::RequestDeviceError::from_message(
            "Experimental features require `ExperimentalFeatures::enabled()`",
        ));
    }
    let unsupported = desc.required_features - supported_features;
    if !unsupported.is_empty() {
        return Err(crate::types::RequestDeviceError::from_message(format!(
            "Metal device does not support required features: {unsupported:?}",
        )));
    }
    let owns_queue = external_queue.is_none();
    let queue = match external_queue {
        Some(q) => q,
        None => device.new_command_queue().ok_or_else(|| {
            crate::types::RequestDeviceError::from_message("Metal device could not create a command queue")
        })?,
    };
    let event = device.new_shared_event().ok_or_else(|| {
        crate::types::RequestDeviceError::from_message("Metal device does not support MTLSharedEvent")
    })?;
    #[cfg(debug_assertions)]
    {
        if owns_queue {
            queue.set_label(Some(&NSString::from_str("rune metal queue")));
        }
        event.set_label(Some(&NSString::from_str("rune metal event")));
    }
    #[cfg(not(debug_assertions))]
    let _ = owns_queue;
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
    let apple4 = device.supports_family(MTLGPUFamily::Apple4);
    let hw_max_bytes = crate::features::max_color_attachment_bytes_per_sample(apple4, caps);
    let max_color_attachment_bytes_per_sample = desc
        .required_limits
        .max_color_attachment_bytes_per_sample
        .min(hw_max_bytes);
    let min_uniform_buffer_offset_alignment = desc
        .required_limits
        .min_uniform_buffer_offset_alignment
        .max(crate::bind_check::MIN_METAL_BUFFER_OFFSET_ALIGNMENT);
    let min_storage_buffer_offset_alignment = desc
        .required_limits
        .min_storage_buffer_offset_alignment
        .max(crate::bind_check::MIN_METAL_BUFFER_OFFSET_ALIGNMENT);
    let sample_counts = crate::features::SampleCounts {
        x2: device.supports_texture_sample_count(2),
        x4: device.supports_texture_sample_count(4),
        x8: device.supports_texture_sample_count(8),
    };
    let supports_indirect = crate::features::supports_indirect_first_instance(caps);
    let supports_bgr10_xr = caps.apple3 && super::super::os_at_least((11, 0, 0), (10, 0, 0), (10, 0, 0), (1, 0, 0));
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
        min_uniform_buffer_offset_alignment,
        min_storage_buffer_offset_alignment,
        sample_counts,
        supports_indirect,
        max_compute_workgroups_per_dimension: desc
            .required_limits
            .max_compute_workgroups_per_dimension
            .min(crate::types::Limits::default().max_compute_workgroups_per_dimension),
        supports_bgr10_xr,
        device_features: desc.required_features,
        counter_caps,
        timestamp_period,
        state: Mutex::new(State::default()),
        pool: super::super::pool::SubmitPool::default(),
        trim: super::super::trim::TrimState::new(),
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
        default_depth_stencil: OnceLock::new(),
        builtin: Mutex::new(crate::builtin_lib::BuiltinLibSet::new()),
        stage_cache: Mutex::new(super::super::shader::StageCache::default()),
        lost: Mutex::new(Lost::default()),
        callback_retires: crate::retire::CallbackRetireTracker::default(),
        scopes: Mutex::new(ErrorScopes::default()),
        uncaptured: Mutex::new(None),
        #[cfg(test)]
        faults: AtomicU32::new(0),
        device,
    });
    super::super::trim::register_device(&shared);
    let mut limits = desc.required_limits.clone();
    limits.max_color_attachments = max_color_attachments;
    let device = MetalDevice { shared: shared.clone(), features: desc.required_features, limits };
    Ok((device, MetalQueue(shared)))
}
