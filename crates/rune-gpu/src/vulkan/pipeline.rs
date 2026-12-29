//! Direct Vulkan shaders, validated/synchronized `VkPipelineCache`, cached `VkRenderPass`, and
//! graphics / compute pipelines.
//!
//! `vkDestroyShaderModule` runs immediately after `vkCreate*Pipelines` when building from SPIR-V,
//! and pipelines retain 0 bytes of SPIR-V/IR and retire cycle-free via `RetainedObject::Pipeline`.

use core::fmt;
use core::sync::atomic::{AtomicU64, Ordering};
use std::ffi::CString;
use std::sync::{Arc, Mutex};

use super::vk_ffi as vk;

use super::{VulkanError, check_same_device, lock_unpoison};
use super::descriptors::VulkanPipelineLayout;
use super::device::VulkanDeviceShared;
use super::instance::VulkanPhysicalProperties;
use super::spv_entry::{EntryPointRenames, create_shader_module_for_device, resolve_entry_cstr};
use super::sync::RetainedObject;
use crate::builtin_spv::SPIRV_MAGIC;
use crate::types::{
    BlendState, ColorWrites, CompareFunction, DepthStencilState, LoadOp, MultisampleState,
    PrimitiveState, PrimitiveTopology, StoreOp, TextureFormat, VertexAttribute, VertexStepMode,
};
const SPIRV_MIN_WORDS: usize = 5;
const VK_PIPELINE_CACHE_HEADER_LEN: usize = 32;
const VK_PIPELINE_CACHE_HEADER_VERSION_ONE: u32 = 1;

#[derive(Debug)]
pub enum ShaderError {
    EmptySpirv,
    TruncatedHeader(usize),
    InvalidMagic(u32),
    InvalidHeader,
    UnalignedByteLength(usize),
    InvalidEntryPoint,
    WgslCompile(String),
    Vulkan(vk::Result),
}

impl fmt::Display for ShaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptySpirv => f.write_str("SPIR-V shader module is empty"),
            Self::TruncatedHeader(n) => write!(f, "SPIR-V module too short ({n} words, min 5)"),
            Self::InvalidMagic(m) => write!(f, "invalid SPIR-V magic word 0x{m:08x}"),
            Self::InvalidHeader => f.write_str("invalid SPIR-V header version, bound, or schema"),
            Self::UnalignedByteLength(n) => write!(f, "SPIR-V byte length {n} is not a multiple of 4"),
            Self::InvalidEntryPoint => f.write_str("shader entry point contains interior NUL byte"),
            Self::WgslCompile(msg) => write!(f, "WGSL compilation failed: {msg}"),
            Self::Vulkan(res) => write!(f, "vkCreateShaderModule failed: {res:?}"),
        }
    }
}

impl core::error::Error for ShaderError {}

/// Validates the 5-word SPIR-V header (P1-8) and creates a `vk::ShaderModule`.
pub(crate) fn create_raw_shader_module(raw: &vk::Device, spirv: &[u32]) -> Result<vk::ShaderModule, ShaderError> {
    if spirv.is_empty() { return Err(ShaderError::EmptySpirv); }
    if spirv.len() < SPIRV_MIN_WORDS { return Err(ShaderError::TruncatedHeader(spirv.len())); }
    if spirv[0] != SPIRV_MAGIC { return Err(ShaderError::InvalidMagic(spirv[0])); }
    // SPIR-V spec: version word has 0 high/low bytes, bound > 0, reserved schema == 0.
    if (spirv[1] & 0xFF00_00FF) != 0 || spirv[3] == 0 || spirv[4] != 0 {
        return Err(ShaderError::InvalidHeader);
    }
    let info = vk::ShaderModuleCreateInfo {
        code_size: core::mem::size_of_val(spirv),
        p_code: spirv.as_ptr(),
        ..Default::default()
    };
    // SAFETY: `spirv` has a validated 5-word SPIR-V header and non-empty aligned `u32` slice.
    unsafe { raw.create_shader_module(&info) }.map_err(ShaderError::Vulkan)
}

struct ScopedShaderModule<'a> { raw_device: &'a vk::Device, module: vk::ShaderModule, renames: EntryPointRenames }
impl<'a> ScopedShaderModule<'a> {
    fn new(shared: &'a VulkanDeviceShared, spirv: &[u32]) -> Result<Self, ShaderError> {
        let (module, renames) = create_shader_module_for_device(shared, spirv)?;
        Ok(Self { raw_device: &shared.raw, module, renames })
    }
}

impl Drop for ScopedShaderModule<'_> {
    fn drop(&mut self) {
        // SAFETY: destroyed immediately after `vkCreate*Pipelines` returns (Vulkan spec 9.1).
        unsafe { self.raw_device.destroy_shader_module(self.module) };
    }
}

/// Lightweight concrete `VkShaderModule` handle (retains 0 bytes of SPIR-V or Naga IR).
pub struct VulkanShaderModule {
    pub(crate) shared: Arc<VulkanDeviceShared>,
    raw: vk::ShaderModule,
    renames: EntryPointRenames,
}

impl VulkanShaderModule {
    pub(crate) fn from_spv(shared: &Arc<VulkanDeviceShared>, spirv: &[u32]) -> Result<Self, ShaderError> {
        let (raw, renames) = create_shader_module_for_device(shared, spirv)?;
        Ok(Self { shared: Arc::clone(shared), raw, renames })
    }

    pub(crate) fn from_spv_bytes(shared: &Arc<VulkanDeviceShared>, bytes: &[u8]) -> Result<Self, ShaderError> {
        if bytes.is_empty() { return Err(ShaderError::EmptySpirv); }
        if !bytes.len().is_multiple_of(4) { return Err(ShaderError::UnalignedByteLength(bytes.len())); }
        if let Ok(aligned) = bytemuck::try_cast_slice::<u8, u32>(bytes) {
            return Self::from_spv(shared, aligned);
        }
        let words: Vec<u32> = bytes
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        Self::from_spv(shared, &words)
    }

    /// Returns the underlying `VkShaderModule`. On Android Qualcomm Adreno, modules with `>= 2`
    /// short (`<= 3`-byte) `OpEntryPoint` names may be rewritten; direct callers should use `>= 4` bytes.
    #[must_use] pub const fn raw(&self) -> vk::ShaderModule { self.raw }
    #[must_use] pub(crate) fn renames(&self) -> &[(String, CString)] { &self.renames }
}

impl Drop for VulkanShaderModule {
    fn drop(&mut self) {
        // SAFETY: `self.raw` belongs to `self.shared`.
        unsafe { self.shared.raw.destroy_shader_module(self.raw) };
    }
}

/// Validates a serialized `VkPipelineCacheHeaderVersionOne` blob against `props` (P1-8).
#[must_use]
pub fn is_valid_pipeline_cache_blob(bytes: &[u8], props: &VulkanPhysicalProperties) -> bool {
    if bytes.len() < VK_PIPELINE_CACHE_HEADER_LEN { return false; }
    let header_len = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let header_ver = u32::from_ne_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let vendor_id = u32::from_ne_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    let device_id = u32::from_ne_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
    let uuid = &bytes[16..32];
    header_len as usize >= VK_PIPELINE_CACHE_HEADER_LEN
        && (header_len as usize) <= bytes.len()
        && header_ver == VK_PIPELINE_CACHE_HEADER_VERSION_ONE
        && vendor_id == props.vendor_id
        && device_id == props.device_id
        && uuid == props.pipeline_cache_uuid
}

/// Persistent Vulkan pipeline cache (`VkPipelineCache`) with header validation and external-sync
/// locking for `get_data()` and `merge()` (P1-8).
pub struct VulkanPipelineCache {
    pub(crate) shared: Arc<VulkanDeviceShared>,
    raw: vk::PipelineCache,
    sync_lock: Mutex<()>,
}

impl VulkanPipelineCache {
    pub(crate) fn new(shared: &Arc<VulkanDeviceShared>, initial_data: Option<&[u8]>) -> Result<Self, VulkanError> {
        let mut info = vk::PipelineCacheCreateInfo::default();
        if let Some(bytes) = initial_data.filter(|b| is_valid_pipeline_cache_blob(b, &shared.physical_properties)) {
            info.initial_data_size = bytes.len();
            info.p_initial_data = bytes.as_ptr().cast();
        }
        // SAFETY: `info` references either empty data or a header-validated blob matching this device.
        let raw = unsafe { shared.raw.create_pipeline_cache(&info) }
            .map_err(|e| VulkanError::from_vk("vkCreatePipelineCache", e))?;
        Ok(Self { shared: Arc::clone(shared), raw, sync_lock: Mutex::new(()) })
    }

    #[must_use] pub const fn raw(&self) -> vk::PipelineCache { self.raw }

    pub fn get_data(&self) -> Result<Vec<u8>, VulkanError> {
        let _guard = lock_unpoison(&self.sync_lock);
        // SAFETY: serialized via `sync_lock`; `self.raw` is a live `VkPipelineCache`.
        unsafe { self.shared.raw.get_pipeline_cache_data(self.raw) }
            .map_err(|e| VulkanError::from_vk("vkGetPipelineCacheData", e))
    }

    pub fn merge(&self, sources: &[&VulkanPipelineCache]) -> Result<(), VulkanError> {
        if sources.is_empty() { return Ok(()); }
        let mut raw_sources = Vec::with_capacity(sources.len());
        for src in sources {
            check_same_device(&self.shared, &src.shared)?;
            if src.raw == self.raw {
                return Err(VulkanError::InvalidArgument("cannot merge pipeline cache into itself"));
            }
            raw_sources.push(src.raw);
        }
        let _guard = lock_unpoison(&self.sync_lock);
        // SAFETY: `self.raw` is externally synchronized via `sync_lock`, distinct from all
        // `raw_sources`, and verified on the same device (Vulkan spec VUID-vkMergePipelineCaches).
        unsafe { self.shared.raw.merge_pipeline_caches(self.raw, &raw_sources) }
            .map_err(|e| VulkanError::from_vk("vkMergePipelineCaches", e))
    }
}

impl Drop for VulkanPipelineCache {
    fn drop(&mut self) {
        // SAFETY: `self.raw` belongs to `self.shared`.
        unsafe { self.shared.raw.destroy_pipeline_cache(self.raw) };
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RenderPassKey {
    pub color_attachments: Vec<Option<ColorAttachmentKey>>,
    pub depth_stencil: Option<DepthStencilAttachmentKey>,
    pub fragment_density_map: Option<vk::Format>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ColorAttachmentKey {
    pub format: TextureFormat,
    pub samples: u32,
    pub load_op: u8,
    pub store_op: u8,
    pub has_resolve: bool,
    pub initial_layout: vk::ImageLayout,
    pub final_layout: vk::ImageLayout,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DepthStencilAttachmentKey {
    pub format: TextureFormat,
    pub samples: u32,
    pub depth_load: u8,
    pub depth_store: u8,
    pub stencil_load: u8,
    pub stencil_store: u8,
    pub initial_layout: vk::ImageLayout,
}

pub(crate) fn load_op_code<V>(op: &LoadOp<V>) -> u8 {
    match op { LoadOp::Load => 0, LoadOp::Clear(_) => 1, LoadOp::DontCare(_) => 2 }
}

pub(crate) const fn store_op_code(op: StoreOp) -> u8 {
    match op { StoreOp::Store => 0, StoreOp::Discard => 1 }
}

pub(crate) const fn vk_load_op(code: u8) -> vk::AttachmentLoadOp {
    match code { 0 => vk::AttachmentLoadOp::LOAD, 1 => vk::AttachmentLoadOp::CLEAR, _ => vk::AttachmentLoadOp::DONT_CARE }
}

pub(crate) const fn vk_store_op(code: u8) -> vk::AttachmentStoreOp {
    match code { 0 => vk::AttachmentStoreOp::STORE, _ => vk::AttachmentStoreOp::DONT_CARE }
}

pub(crate) fn get_or_create_render_pass(shared: &VulkanDeviceShared, cache_key: &(RenderPassKey, u32)) -> Result<vk::RenderPass, VulkanError> {
    if let Some(&rp) = lock_unpoison(&shared.render_pass_cache).get(cache_key) { return Ok(rp); }
    let (key, view_mask) = (&cache_key.0, cache_key.1);
    let (mut descriptions, mut color_refs, mut resolve_refs) = (Vec::new(), Vec::new(), Vec::new());
    let mut any_resolve = false;

    for att_opt in &key.color_attachments {
        let Some(att) = att_opt else {
            let unused = vk::AttachmentReference { attachment: vk::ATTACHMENT_UNUSED, layout: vk::ImageLayout::UNDEFINED };
            color_refs.push(unused);
            resolve_refs.push(unused);
            continue;
        };
        let samples = super::try_sample_count_to_vk(att.samples)
            .ok_or(VulkanError::InvalidArgument("invalid color attachment sample count"))?;
        let idx = descriptions.len() as u32;
        descriptions.push(vk::AttachmentDescription {
            format: super::texture_format_to_vk(att.format),
            samples,
            load_op: vk_load_op(att.load_op),
            store_op: vk_store_op(att.store_op),
            stencil_load_op: vk::AttachmentLoadOp::DONT_CARE,
            stencil_store_op: vk::AttachmentStoreOp::DONT_CARE,
            initial_layout: att.initial_layout,
            final_layout: att.final_layout,
            ..Default::default()
        });
        color_refs.push(vk::AttachmentReference { attachment: idx, layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL });
        if att.has_resolve {
            any_resolve = true;
            let ridx = descriptions.len() as u32;
            descriptions.push(vk::AttachmentDescription {
                format: super::texture_format_to_vk(att.format),
                samples: vk::SampleCountFlags::TYPE_1,
                load_op: vk::AttachmentLoadOp::DONT_CARE,
                store_op: vk::AttachmentStoreOp::STORE,
                stencil_load_op: vk::AttachmentLoadOp::DONT_CARE,
                stencil_store_op: vk::AttachmentStoreOp::DONT_CARE,
                initial_layout: vk::ImageLayout::UNDEFINED,
                final_layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                ..Default::default()
            });
            resolve_refs.push(vk::AttachmentReference { attachment: ridx, layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL });
        } else {
            resolve_refs.push(vk::AttachmentReference { attachment: vk::ATTACHMENT_UNUSED, layout: vk::ImageLayout::UNDEFINED });
        }
    }

    let depth_ref = key
        .depth_stencil
        .map(|ds| -> Result<vk::AttachmentReference, VulkanError> {
            let samples = super::try_sample_count_to_vk(ds.samples)
                .ok_or(VulkanError::InvalidArgument("invalid depth-stencil attachment sample count"))?;
            let idx = descriptions.len() as u32;
            descriptions.push(vk::AttachmentDescription {
                format: super::texture_format_to_vk(ds.format),
                samples,
                load_op: vk_load_op(ds.depth_load),
                store_op: vk_store_op(ds.depth_store),
                stencil_load_op: vk_load_op(ds.stencil_load),
                stencil_store_op: vk_store_op(ds.stencil_store),
                initial_layout: ds.initial_layout,
                final_layout: vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
                ..Default::default()
            });
            Ok(vk::AttachmentReference { attachment: idx, layout: vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL })
        })
        .transpose()?;

    let mut subpass = vk::SubpassDescription {
        pipeline_bind_point: vk::PipelineBindPoint::GRAPHICS,
        color_attachment_count: color_refs.len() as u32,
        p_color_attachments: if color_refs.is_empty() { core::ptr::null() } else { color_refs.as_ptr() },
        ..Default::default()
    };
    if any_resolve { subpass.p_resolve_attachments = resolve_refs.as_ptr(); }
    if let Some(ref dref) = depth_ref { subpass.p_depth_stencil_attachment = dref; }

    let subpasses = [subpass];
    let stages = vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
        | vk::PipelineStageFlags::EARLY_FRAGMENT_TESTS
        | vk::PipelineStageFlags::LATE_FRAGMENT_TESTS;
    let mut dep = vk::SubpassDependency {
        src_subpass: vk::SUBPASS_EXTERNAL,
        dst_subpass: 0,
        src_stage_mask: stages,
        dst_stage_mask: stages,
        dst_access_mask: vk::AccessFlags::COLOR_ATTACHMENT_WRITE | vk::AccessFlags::COLOR_ATTACHMENT_READ
            | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ,
        ..Default::default()
    };
    let mut fdm_info = super::exports::density_map::prepare_render_pass(shared, key.fragment_density_map, &mut descriptions, &mut dep)?;
    let deps = [dep];
    let mut info = vk::RenderPassCreateInfo {
        attachment_count: descriptions.len() as u32,
        p_attachments: descriptions.as_ptr(),
        subpass_count: subpasses.len() as u32,
        p_subpasses: subpasses.as_ptr(),
        dependency_count: deps.len() as u32,
        p_dependencies: deps.as_ptr(),
        ..Default::default()
    };
    // SAFETY: `info`, any chained `fdm_info`, and all slices stay live across `vkCreateRenderPass` (`subpass_count == 1`).
    let created = unsafe {
        if let Some(ref mut fdm) = fdm_info { vk::push_next(&mut info, fdm); }
        super::multiview::create_render_pass(&shared.raw, &mut info, view_mask)
    }?;

    let mut cache = lock_unpoison(&shared.render_pass_cache);
    if let Some(&existing) = cache.get(cache_key) {
        drop(cache);
        // SAFETY: duplicate race winner already inserted; destroy unused pass outside lock.
        unsafe { shared.raw.destroy_render_pass(created) };
        return Ok(existing);
    }
    cache.insert(cache_key.clone(), created);
    Ok(created)
}

#[derive(Clone, Debug)]
pub struct VertexBufferDesc<'a> {
    pub array_stride: u64,
    pub step_mode: VertexStepMode,
    pub attributes: &'a [VertexAttribute],
}

#[derive(Clone, Copy, Debug)]
pub struct ColorTargetDesc {
    pub format: TextureFormat,
    pub blend: Option<BlendState>,
    pub write_mask: ColorWrites,
}

pub struct RenderPipelineDesc<'a> {
    pub layout: &'a Arc<VulkanPipelineLayout>,
    pub vertex_entry: &'a str,
    pub vertex_buffers: &'a [Option<VertexBufferDesc<'a>>],
    pub fragment_entry: Option<&'a str>,
    pub targets: &'a [Option<ColorTargetDesc>],
    pub primitive: PrimitiveState,
    pub depth_stencil: Option<DepthStencilState>,
    pub multisample: MultisampleState,
    pub cache: Option<&'a VulkanPipelineCache>,
}

pub struct ComputePipelineDesc<'a> {
    pub layout: &'a Arc<VulkanPipelineLayout>,
    pub entry_point: &'a str,
    pub cache: Option<&'a VulkanPipelineCache>,
}

pub(crate) struct VulkanRenderPipelineInner {
    pub(crate) shared: Arc<VulkanDeviceShared>,
    pub(crate) raw: vk::Pipeline,
    pub(crate) layout: Arc<VulkanPipelineLayout>, pub(crate) required_vertex_slots: u32, pub(crate) has_color_targets: bool, pub(crate) view_mask: u32, pub(crate) fragment_density_map: Option<vk::Format>,
    pub(crate) last_used_serial: AtomicU64,
    _live: super::query::VkLive,
}

impl VulkanRenderPipelineInner {
    pub(crate) fn mark_used(&self, serial: u64) {
        self.last_used_serial.fetch_max(serial, Ordering::AcqRel);
    }
}

impl Drop for VulkanRenderPipelineInner {
    fn drop(&mut self) {
        let used = self.last_used_serial.load(Ordering::Acquire);
        self.shared.sync.retire_at(&self.shared, used, RetainedObject::Pipeline(self.raw));
    }
}

/// Concrete graphics pipeline (`VkPipeline`) — retains **0 bytes** of shader IR or SPIR-V.
#[derive(Clone)]
pub struct VulkanRenderPipeline {
    pub(crate) inner: Arc<VulkanRenderPipelineInner>,
}

impl VulkanRenderPipeline {
    pub(crate) fn from_modules(
        shared: &Arc<VulkanDeviceShared>,
        desc: &RenderPipelineDesc<'_>,
        multiview_mask: Option<core::num::NonZeroU32>,
        (vertex_module, vertex_renames): (vk::ShaderModule, &[(String, CString)]),
        fragment: Option<(vk::ShaderModule, &[(String, CString)])>,
        fragment_density_map: Option<vk::Format>,
    ) -> Result<Self, VulkanError> {
        check_same_device(shared, &desc.layout.shared)?;
        let (view_mask, _) = super::multiview::validate_mask(multiview_mask, shared.features, shared.limits.max_multiview_view_count)?;
        if let Some(fmt) = fragment_density_map { super::exports::density_map::validate_format(shared, fmt)?; }
        if let Some(cache) = desc.cache { check_same_device(shared, &cache.shared)?; }
        let caps = super::pipeline_check::RenderPipelineCaps::from_shared(shared);
        super::pipeline_check::validate_color_targets(desc.targets, &caps)?;
        super::pipeline_check::validate_primitive_features(&desc.primitive, &caps)?;
        let raster_samples = super::pipeline_check::validate_multisample_count(
            desc.multisample.count,
            desc.targets.iter().any(Option::is_some),
            desc.depth_stencil.as_ref().map(|d| d.format),
            caps.pipeline_limits,
        )?;
        let validated_vertex = super::pipeline_check::validate_vertex_input(desc.vertex_buffers, &caps)?;
        let (fragment_module, frag_renames) = fragment.map_or((None, &[][..]), |(m, r)| (Some(m), r));
        let vert_cstr = resolve_entry_cstr(vertex_renames, desc.vertex_entry)?;
        let frag_cstr = desc.fragment_entry.map(|e| resolve_entry_cstr(frag_renames, e)).transpose()?;

        let mut stages = vec![vk::PipelineShaderStageCreateInfo {
            stage: vk::ShaderStageFlags::VERTEX,
            module: vertex_module,
            p_name: vert_cstr.as_ptr(),
            ..Default::default()
        }];
        if let (Some(fmod), Some(fname)) = (fragment_module, frag_cstr.as_ref()) {
            stages.push(vk::PipelineShaderStageCreateInfo {
                stage: vk::ShaderStageFlags::FRAGMENT,
                module: fmod,
                p_name: fname.as_ptr(),
                ..Default::default()
            });
        }

        let required_vertex_slots = validated_vertex.required_vertex_slots;
        let vertex_input = vk::PipelineVertexInputStateCreateInfo {
            vertex_binding_description_count: validated_vertex.bindings.len() as u32,
            p_vertex_binding_descriptions: validated_vertex.bindings.as_ptr(),
            vertex_attribute_description_count: validated_vertex.attributes.len() as u32,
            p_vertex_attribute_descriptions: validated_vertex.attributes.as_ptr(),
            ..Default::default()
        };

        let prim_restart = matches!(
            desc.primitive.topology,
            PrimitiveTopology::LineStrip | PrimitiveTopology::TriangleStrip
        ) && desc.primitive.strip_index_format.is_some();
        let input_assembly = vk::PipelineInputAssemblyStateCreateInfo {
            topology: super::topology_to_vk(desc.primitive.topology),
            primitive_restart_enable: vk::Bool32::from(prim_restart),
            ..Default::default()
        };
        let viewport_state = vk::PipelineViewportStateCreateInfo { viewport_count: 1, scissor_count: 1, ..Default::default() };

        let bias = desc.depth_stencil.as_ref().map(|d| d.bias);
        let rasterizer = vk::PipelineRasterizationStateCreateInfo {
            depth_clamp_enable: vk::Bool32::from(desc.primitive.unclipped_depth),
            polygon_mode: super::polygon_mode_to_vk(desc.primitive.polygon_mode),
            cull_mode: super::cull_mode_to_vk(desc.primitive.cull_mode),
            front_face: super::front_face_to_vk(desc.primitive.front_face),
            depth_bias_enable: vk::Bool32::from(bias.is_some_and(|b| b.is_enabled())),
            depth_bias_constant_factor: bias.map_or(0.0, |b| b.constant as f32),
            depth_bias_clamp: bias.map_or(0.0, |b| b.clamp),
            depth_bias_slope_factor: bias.map_or(0.0, |b| b.slope_scale),
            line_width: 1.0,
            ..Default::default()
        };

        let sample_mask = [desc.multisample.mask as u32, (desc.multisample.mask >> 32) as u32];
        let multisample = vk::PipelineMultisampleStateCreateInfo {
            rasterization_samples: raster_samples,
            alpha_to_coverage_enable: vk::Bool32::from(desc.multisample.alpha_to_coverage_enabled),
            p_sample_mask: sample_mask.as_ptr(),
            ..Default::default()
        };

        let depth_stencil = desc.depth_stencil.as_ref().map(build_depth_stencil_state);
        let blend_attachments = build_color_blend_attachments(desc.targets, shared.has_independent_blend)?;
        let color_blend = vk::PipelineColorBlendStateCreateInfo {
            attachment_count: blend_attachments.len() as u32,
            p_attachments: if blend_attachments.is_empty() { core::ptr::null() } else { blend_attachments.as_ptr() },
            ..Default::default()
        };
        let dynamic_states = [
            vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR,
            vk::DynamicState::BLEND_CONSTANTS, vk::DynamicState::STENCIL_REFERENCE,
        ];
        let dynamic_state = vk::PipelineDynamicStateCreateInfo {
            dynamic_state_count: dynamic_states.len() as u32,
            p_dynamic_states: dynamic_states.as_ptr(),
            ..Default::default()
        };

        let rp_key = RenderPassKey {
            color_attachments: desc.targets.iter().map(|t_opt| t_opt.as_ref().map(|t| ColorAttachmentKey {
                format: t.format, samples: desc.multisample.count, load_op: 0, store_op: 0,
                has_resolve: false,
                initial_layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                final_layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            })).collect(),
            depth_stencil: desc.depth_stencil.as_ref().map(|ds| DepthStencilAttachmentKey {
                format: ds.format, samples: desc.multisample.count,
                depth_load: 0, depth_store: 0, stencil_load: 0, stencil_store: 0,
                initial_layout: vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
            }),
            fragment_density_map,
        };
        let render_pass = get_or_create_render_pass(shared, &(rp_key, view_mask))?;

        let mut gp_info = vk::GraphicsPipelineCreateInfo {
            stage_count: stages.len() as u32,
            p_stages: stages.as_ptr(),
            p_vertex_input_state: &vertex_input,
            p_input_assembly_state: &input_assembly,
            p_viewport_state: &viewport_state,
            p_rasterization_state: &rasterizer,
            p_multisample_state: &multisample,
            p_color_blend_state: &color_blend,
            p_dynamic_state: &dynamic_state,
            layout: desc.layout.raw,
            render_pass,
            ..Default::default()
        };
        if let Some(ref ds) = depth_stencil { gp_info.p_depth_stencil_state = ds; }

        let cache = desc.cache.map_or(vk::PipelineCache::null(), |c| c.raw);
        let _cache_guard = desc.cache.map(|c| lock_unpoison(&c.sync_lock));
        // SAFETY: all state structs, stages, and handles are verified on `shared.raw`.
        let raw = match unsafe { shared.raw.create_graphics_pipelines(cache, &[gp_info]) } {
            Ok(mut pipes) => pipes.pop().unwrap(),
            Err((partial, err)) => {
                destroy_partial_pipelines(&shared.raw, partial);
                return Err(VulkanError::from_vk("vkCreateGraphicsPipelines", err));
            }
        };

        Ok(Self {
            inner: Arc::new(VulkanRenderPipelineInner {
                shared: Arc::clone(shared),
                raw,
                layout: Arc::clone(desc.layout), required_vertex_slots, has_color_targets: desc.targets.iter().any(Option::is_some), view_mask, fragment_density_map,
                last_used_serial: AtomicU64::new(0),
                _live: super::query::VkLive::new(&shared.counters.render_pipelines),
            }),
        })
    }

    pub(crate) fn from_spv(
        shared: &Arc<VulkanDeviceShared>,
        desc: &RenderPipelineDesc<'_>,
        vertex_spv: &[u32],
        fragment_spv: Option<&[u32]>,
    ) -> Result<Self, VulkanError> {
        let vert_guard = ScopedShaderModule::new(shared, vertex_spv)?;
        let frag_guard = fragment_spv.map(|spv| ScopedShaderModule::new(shared, spv)).transpose()?;
        let pipeline = Self::from_modules(shared, desc, None, (vert_guard.module, &vert_guard.renames), frag_guard.as_ref().map(|g| (g.module, g.renames.as_ref())), None)?;
        drop(frag_guard);
        drop(vert_guard);
        Ok(pipeline)
    }

    #[must_use] pub fn raw(&self) -> vk::Pipeline { self.inner.raw }
    #[must_use] pub fn layout(&self) -> &Arc<VulkanPipelineLayout> { &self.inner.layout }
    #[must_use] pub(crate) fn required_vertex_slots(&self) -> u32 { self.inner.required_vertex_slots }
}

pub(crate) struct VulkanComputePipelineInner {
    pub(crate) shared: Arc<VulkanDeviceShared>,
    pub(crate) raw: vk::Pipeline,
    pub(crate) layout: Arc<VulkanPipelineLayout>,
    pub(crate) last_used_serial: AtomicU64,
}

impl VulkanComputePipelineInner {
    pub(crate) fn mark_used(&self, serial: u64) {
        self.last_used_serial.fetch_max(serial, Ordering::AcqRel);
    }
}

impl Drop for VulkanComputePipelineInner {
    fn drop(&mut self) {
        let used = self.last_used_serial.load(Ordering::Acquire);
        self.shared.sync.retire_at(&self.shared, used, RetainedObject::Pipeline(self.raw));
    }
}

/// Concrete compute pipeline (`VkPipeline`) — retains **0 bytes** of shader IR or SPIR-V.
#[derive(Clone)]
pub struct VulkanComputePipeline {
    pub(crate) inner: Arc<VulkanComputePipelineInner>,
}

impl VulkanComputePipeline {
    pub(crate) fn from_module(
        shared: &Arc<VulkanDeviceShared>,
        desc: &ComputePipelineDesc<'_>,
        (module, renames): (vk::ShaderModule, &[(String, CString)]),
    ) -> Result<Self, VulkanError> {
        check_same_device(shared, &desc.layout.shared)?;
        if let Some(cache) = desc.cache { check_same_device(shared, &cache.shared)?; }
        let entry = resolve_entry_cstr(renames, desc.entry_point)?;
        let stage = vk::PipelineShaderStageCreateInfo {
            stage: vk::ShaderStageFlags::COMPUTE,
            module,
            p_name: entry.as_ptr(),
            ..Default::default()
        };
        let cp_info = vk::ComputePipelineCreateInfo { stage, layout: desc.layout.raw, ..Default::default() };
        let cache = desc.cache.map_or(vk::PipelineCache::null(), |c| c.raw);
        let _cache_guard = desc.cache.map(|c| lock_unpoison(&c.sync_lock));
        // SAFETY: `cp_info` and `module` are live and verified on `shared.raw`.
        let raw = match unsafe { shared.raw.create_compute_pipelines(cache, &[cp_info]) } {
            Ok(mut pipes) => pipes.pop().unwrap(),
            Err((partial, err)) => {
                destroy_partial_pipelines(&shared.raw, partial);
                return Err(VulkanError::from_vk("vkCreateComputePipelines", err));
            }
        };
        Ok(Self {
            inner: Arc::new(VulkanComputePipelineInner {
                shared: Arc::clone(shared),
                raw,
                layout: Arc::clone(desc.layout),
                last_used_serial: AtomicU64::new(0),
            }),
        })
    }

    pub(crate) fn from_spv(
        shared: &Arc<VulkanDeviceShared>,
        desc: &ComputePipelineDesc<'_>,
        compute_spv: &[u32],
    ) -> Result<Self, VulkanError> {
        let guard = ScopedShaderModule::new(shared, compute_spv)?;
        let pipeline = Self::from_module(shared, desc, (guard.module, &guard.renames))?;
        drop(guard);
        Ok(pipeline)
    }

    #[must_use] pub fn raw(&self) -> vk::Pipeline { self.inner.raw }
    #[must_use] pub fn layout(&self) -> &Arc<VulkanPipelineLayout> { &self.inner.layout }
}

fn destroy_partial_pipelines(raw: &vk::Device, partial: Vec<vk::Pipeline>) {
    for p in partial {
        if p != vk::Pipeline::null() {
            // SAFETY: destroy partially created pipeline on error.
            unsafe { raw.destroy_pipeline(p) };
        }
    }
}

fn build_depth_stencil_state(ds: &DepthStencilState) -> vk::PipelineDepthStencilStateCreateInfo {
    let make_face = |f: crate::types::StencilFaceState| vk::StencilOpState {
        fail_op: super::stencil_op_to_vk(f.fail_op),
        pass_op: super::stencil_op_to_vk(f.pass_op),
        depth_fail_op: super::stencil_op_to_vk(f.depth_fail_op),
        compare_op: super::compare_fn_to_vk(f.compare),
        compare_mask: ds.stencil.read_mask,
        write_mask: ds.stencil.write_mask,
        ..Default::default()
    };
    vk::PipelineDepthStencilStateCreateInfo {
        depth_test_enable: vk::Bool32::from(ds.is_depth_enabled()),
        depth_write_enable: vk::Bool32::from(ds.depth_write_enabled.unwrap_or(false)),
        depth_compare_op: super::compare_fn_to_vk(ds.depth_compare.unwrap_or(CompareFunction::Always)),
        stencil_test_enable: vk::Bool32::from(ds.stencil.is_enabled()),
        front: make_face(ds.stencil.front),
        back: make_face(ds.stencil.back),
        ..Default::default()
    }
}

fn build_color_blend_attachment(t: &ColorTargetDesc) -> vk::PipelineColorBlendAttachmentState {
    let mut mask = vk::ColorComponentFlags::empty();
    if t.write_mask.contains(ColorWrites::RED) { mask |= vk::ColorComponentFlags::R; }
    if t.write_mask.contains(ColorWrites::GREEN) { mask |= vk::ColorComponentFlags::G; }
    if t.write_mask.contains(ColorWrites::BLUE) { mask |= vk::ColorComponentFlags::B; }
    if t.write_mask.contains(ColorWrites::ALPHA) { mask |= vk::ColorComponentFlags::A; }
    if let Some(blend) = t.blend {
        vk::PipelineColorBlendAttachmentState {
            blend_enable: vk::TRUE,
            src_color_blend_factor: super::blend_factor_to_vk(blend.color.src_factor),
            dst_color_blend_factor: super::blend_factor_to_vk(blend.color.dst_factor),
            color_blend_op: super::blend_op_to_vk(blend.color.operation),
            src_alpha_blend_factor: super::blend_factor_to_vk(blend.alpha.src_factor),
            dst_alpha_blend_factor: super::blend_factor_to_vk(blend.alpha.dst_factor),
            alpha_blend_op: super::blend_op_to_vk(blend.alpha.operation),
            color_write_mask: mask,
        }
    } else {
        vk::PipelineColorBlendAttachmentState { blend_enable: vk::FALSE, color_write_mask: mask, ..Default::default() }
    }
}
pub(crate) fn blend_attachment_eq(a: &vk::PipelineColorBlendAttachmentState, b: &vk::PipelineColorBlendAttachmentState) -> bool {
    (a.blend_enable, a.src_color_blend_factor, a.dst_color_blend_factor, a.color_blend_op, a.src_alpha_blend_factor, a.dst_alpha_blend_factor, a.alpha_blend_op, a.color_write_mask)
        == (b.blend_enable, b.src_color_blend_factor, b.dst_color_blend_factor, b.color_blend_op, b.src_alpha_blend_factor, b.dst_alpha_blend_factor, b.alpha_blend_op, b.color_write_mask)
}
pub(crate) fn build_color_blend_attachments(targets: &[Option<ColorTargetDesc>], independent_blend: bool) -> Result<Vec<vk::PipelineColorBlendAttachmentState>, VulkanError> {
    if independent_blend { return Ok(targets.iter().map(|t| t.as_ref().map_or_else(vk::PipelineColorBlendAttachmentState::default, build_color_blend_attachment)).collect()); }
    let mut fill = None;
    for t in targets.iter().flatten() {
        let state = build_color_blend_attachment(t);
        if fill.is_some_and(|first| !blend_attachment_eq(&first, &state)) { return Err(VulkanError::InvalidArgument("distinct color target blend states require independentBlend")); }
        fill.get_or_insert(state);
    }
    Ok(vec![fill.unwrap_or_default(); targets.len()])
}
pub const COMMAND_SPIKE_MIN: u32 = 512;
pub const COMMAND_SHRINK_FACTOR: u32 = 4;
pub const COOLDOWN_RESETS: u32 = 32;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PoolTrimState {
    #[default]
    Calm,
    Armed { peak: u32 },
    Cooling { peak: u32, cool_resets: u32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PoolTrimEvent {
    Reset { commands: u32 },
    Recreated,
    RecreateFailed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PoolTrimEffect {
    ResetInPlace,
    RecreatePool,
    None,
}

impl PoolTrimState {
    pub fn step(&mut self, event: PoolTrimEvent) -> PoolTrimEffect {
        match (*self, event) {
            (Self::Calm, PoolTrimEvent::Reset { commands }) => {
                if commands >= COMMAND_SPIKE_MIN { *self = Self::Armed { peak: commands }; }
                PoolTrimEffect::ResetInPlace
            }
            (Self::Armed { peak }, PoolTrimEvent::Reset { commands }) => {
                let peak = peak.max(commands);
                *self = if commands <= peak / COMMAND_SHRINK_FACTOR {
                    Self::Cooling { peak, cool_resets: 1 }
                } else {
                    Self::Armed { peak }
                };
                PoolTrimEffect::ResetInPlace
            }
            (Self::Cooling { peak, cool_resets }, PoolTrimEvent::Reset { commands }) => {
                let peak = peak.max(commands);
                if commands <= peak / COMMAND_SHRINK_FACTOR {
                    let next = cool_resets.saturating_add(1);
                    if next >= COOLDOWN_RESETS {
                        *self = Self::Armed { peak };
                        return PoolTrimEffect::RecreatePool;
                    }
                    *self = Self::Cooling { peak, cool_resets: next };
                } else {
                    *self = Self::Armed { peak };
                }
                PoolTrimEffect::ResetInPlace
            }
            (_, PoolTrimEvent::Recreated) => { *self = Self::Calm; PoolTrimEffect::None }
            (Self::Cooling { peak, .. }, PoolTrimEvent::RecreateFailed) => { *self = Self::Armed { peak }; PoolTrimEffect::None }
            (Self::Calm | Self::Armed { .. }, PoolTrimEvent::RecreateFailed) => PoolTrimEffect::None,
        }
    }
}

