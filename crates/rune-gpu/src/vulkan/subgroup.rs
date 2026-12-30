//! Vulkan 1.1 `Features::SUBGROUP` probing, `AdapterInfo` subgroup-size reporting, WGSL
//! `enable subgroups;` gating, and SPIR-V `GroupNonUniform*` capability gating.

use super::VulkanError;
use super::instance::VulkanInstanceShared;
use super::vk_ffi as vk;
use crate::builtin_spv::SPIRV_MAGIC;
use crate::types::{AdapterInfo, Features, MAXIMUM_SUBGROUP_MAX_SIZE, MINIMUM_SUBGROUP_MIN_SIZE};

const SPIRV_HEADER_WORDS: usize = 5;
const OP_CAPABILITY: u16 = 17;

/// SPIR-V 1.3 `GroupNonUniform`..=`GroupNonUniformQuad` capability range (61..=68).
pub(crate) const CAP_GROUP_NON_UNIFORM_FIRST: u32 = 61;
pub(crate) const CAP_GROUP_NON_UNIFORM_LAST: u32 = 68;

/// Error message reported when a WGSL shader uses `enable subgroups;` without `Features::SUBGROUP`.
pub(crate) const SUBGROUP_UNSUPPORTED_ERR: &str =
    "shader uses `enable subgroups;`, which requires `Features::SUBGROUP` on the Vulkan device";

/// Shader stages required for the WebGPU `subgroups` contract.
pub(crate) const REQUIRED_STAGES: vk::ShaderStageFlags =
    vk::ShaderStageFlags::from_raw(vk::ShaderStageFlags::COMPUTE.as_raw() | vk::ShaderStageFlags::FRAGMENT.as_raw());

/// `VkSubgroupFeatureFlags` required for the full WebGPU `subgroups` contract (including
/// relative shuffles and quad operations).
pub(crate) const REQUIRED_OPERATIONS: vk::SubgroupFeatureFlags = vk::SubgroupFeatureFlags::from_raw(
    vk::SubgroupFeatureFlags::BASIC.as_raw()
        | vk::SubgroupFeatureFlags::VOTE.as_raw()
        | vk::SubgroupFeatureFlags::ARITHMETIC.as_raw()
        | vk::SubgroupFeatureFlags::BALLOT.as_raw()
        | vk::SubgroupFeatureFlags::SHUFFLE.as_raw()
        | vk::SubgroupFeatureFlags::SHUFFLE_RELATIVE.as_raw()
        | vk::SubgroupFeatureFlags::QUAD.as_raw(),
);

/// Queried Vulkan 1.1 `VkPhysicalDeviceSubgroupProperties` summary.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct VulkanSubgroupSupport {
    pub(crate) subgroup_size: u32,
    pub(crate) supported_stages: vk::ShaderStageFlags,
    pub(crate) supported_operations: vk::SubgroupFeatureFlags,
}

impl VulkanSubgroupSupport {
    /// Returns `true` when the physical device satisfies the full WebGPU `subgroups` contract in
    /// both compute and fragment stages.
    #[inline]
    pub(crate) const fn supports_subgroup(self) -> bool {
        self.subgroup_size >= MINIMUM_SUBGROUP_MIN_SIZE
            && self.subgroup_size <= MAXIMUM_SUBGROUP_MAX_SIZE
            && self.subgroup_size.is_power_of_two()
            && self.supported_stages.contains(REQUIRED_STAGES)
            && self.supported_operations.contains(REQUIRED_OPERATIONS)
    }

    /// Writes the queried `subgroupSize` into `info` when reported by Vulkan 1.1+.
    #[inline]
    pub(crate) fn apply_to_info(self, info: &mut AdapterInfo) {
        if self.subgroup_size > 0 {
            info.subgroup_min_size = self.subgroup_size;
            info.subgroup_max_size = self.subgroup_size;
        }
    }
}

/// Returns `true` when `device_api_version` is Vulkan 1.1+, where `VkPhysicalDeviceSubgroupProperties`
/// and SPIR-V 1.3 `GroupNonUniform*` instructions are core.
#[inline]
pub(crate) const fn can_query_subgroup(device_api_version: u32) -> bool {
    device_api_version >= vk::API_VERSION_1_1
}

/// Queries `VkPhysicalDeviceSubgroupProperties` using a caller-supplied `Properties2` callback.
pub(crate) fn query_support_with<FP>(
    device_api_version: u32,
    can_props2: bool,
    query_props2: FP,
) -> VulkanSubgroupSupport
where
    FP: FnOnce(&mut vk::PhysicalDeviceProperties2),
{
    if !can_props2 || !can_query_subgroup(device_api_version) {
        return VulkanSubgroupSupport::default();
    }
    let mut p2 = vk::PhysicalDeviceProperties2::default();
    let mut q_props = vk::PhysicalDeviceSubgroupProperties::default();
    // SAFETY: `p2` and `q_props` are `#[repr(C)]` Vulkan output structs starting with
    // `(s_type, p_next)` and remain live and pinned on this stack frame across `query_props2`.
    unsafe {
        vk::push_next(&mut p2, &mut q_props);
    }
    query_props2(&mut p2);
    VulkanSubgroupSupport {
        subgroup_size: q_props.subgroup_size,
        supported_stages: q_props.supported_stages,
        supported_operations: q_props.supported_operations,
    }
}

/// Probes Vulkan 1.1 subgroup properties and sets `Features::SUBGROUP` when supported.
pub(crate) fn probe_adapter(
    instance: &VulkanInstanceShared,
    physical_device: vk::PhysicalDevice,
    device_api_version: u32,
    features: &mut Features,
) -> VulkanSubgroupSupport {
    let support = query_support_with(device_api_version, instance.raw.has_props2(), |p2| {
        // SAFETY: `device_api_version >= 1.1` guarantees core 1.1 `vkGetPhysicalDeviceProperties2`.
        unsafe { instance.raw.get_physical_device_properties2(physical_device, p2) };
    });
    if support.supports_subgroup() {
        *features |= Features::SUBGROUP;
    }
    support
}

/// Validates WGSL `enable f16;` and `enable subgroups;` directives against `features`, returning
/// whether `f16` arithmetic is enabled on the device.
pub(crate) fn check_wgsl_features(features: Features, wgsl: &str) -> Result<bool, VulkanError> {
    let shader_f16 = super::shader_f16::ShaderF16Mode::from_features(features).allows_arithmetic();
    if !shader_f16 && super::shader_f16::wgsl_enables_f16(wgsl) {
        return Err(VulkanError::Unsupported(super::shader_f16::F16_UNSUPPORTED_ERR));
    }
    if !features.contains(Features::SUBGROUP)
        && crate::wgsl_hooks::wgsl_enables_extension(wgsl, b"subgroups")
    {
        return Err(VulkanError::Unsupported(SUBGROUP_UNSUPPORTED_ERR));
    }
    Ok(shader_f16)
}

/// Rejects SPIR-V modules declaring any `GroupNonUniform*` capability (61..=68) when
/// `Features::SUBGROUP` is not enabled on the logical device. Malformed or short modules return
/// `Ok(())` so header validation reports the original error.
pub(crate) fn check_spv_subgroup(words: &[u32], subgroup: bool) -> Result<(), &'static str> {
    if subgroup
        || words.len() < SPIRV_HEADER_WORDS
        || words[0] != SPIRV_MAGIC
        || (words[1] & 0xFF00_00FF) != 0
        || words[3] == 0
        || words[4] != 0
    {
        return Ok(());
    }
    let mut i = SPIRV_HEADER_WORDS;
    while i < words.len() {
        let w = words[i];
        let wc = (w >> 16) as usize;
        let op = (w & 0xFFFF) as u16;
        if wc == 0 || wc > words.len() - i || op != OP_CAPABILITY {
            break;
        }
        if wc >= 2 && (CAP_GROUP_NON_UNIFORM_FIRST..=CAP_GROUP_NON_UNIFORM_LAST).contains(&words[i + 1]) {
            return Err(
                "SPIR-V shader requires a `GroupNonUniform` capability; enable `Features::SUBGROUP` on the device",
            );
        }
        i += wc;
    }
    Ok(())
}
