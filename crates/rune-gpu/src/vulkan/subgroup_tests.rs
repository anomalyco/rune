use super::subgroup::{
    CAP_GROUP_NON_UNIFORM_FIRST, CAP_GROUP_NON_UNIFORM_LAST, REQUIRED_OPERATIONS, REQUIRED_STAGES,
    SUBGROUP_UNSUPPORTED_ERR, VulkanSubgroupSupport, can_query_subgroup, check_spv_subgroup,
    check_wgsl_features, query_support_with,
};
use super::vk_ffi as vk;
use super::VulkanError;
use crate::builtin_spv::SPIRV_MAGIC;
use crate::types::{AdapterInfo, Backend, DeviceType, Features, MAXIMUM_SUBGROUP_MAX_SIZE, MINIMUM_SUBGROUP_MIN_SIZE};

fn populate_subgroup_props(
    p2: &mut vk::PhysicalDeviceProperties2,
    size: u32,
    stages: vk::ShaderStageFlags,
    ops: vk::SubgroupFeatureFlags,
) {
    assert_eq!(p2.s_type, vk::StructureType::PHYSICAL_DEVICE_PROPERTIES_2);
    let mut next = p2.p_next.cast::<vk::BaseOutStructure>();
    let mut saw = false;
    while !next.is_null() {
        // SAFETY: `p2.p_next` chains valid `#[repr(C)]` Vulkan output structs for this callback.
        let s_type = unsafe { (*next).s_type };
        if s_type == vk::StructureType::PHYSICAL_DEVICE_SUBGROUP_PROPERTIES {
            // SAFETY: `s_type` identifies `PhysicalDeviceSubgroupProperties`.
            let node = unsafe { &mut *next.cast::<vk::PhysicalDeviceSubgroupProperties>() };
            node.subgroup_size = size;
            node.supported_stages = stages;
            node.supported_operations = ops;
            saw = true;
        }
        // SAFETY: `next` points to a valid non-null Vulkan output structure header.
        next = unsafe { (*next).p_next };
    }
    assert!(saw, "PhysicalDeviceSubgroupProperties must be chained");
}

#[test]
fn query_and_support_require_vk11_stages_and_full_webgpu_ops() {
    assert!(!can_query_subgroup(vk::API_VERSION_1_0));
    assert!(can_query_subgroup(vk::API_VERSION_1_1));
    assert!(can_query_subgroup(vk::API_VERSION_1_2));

    let skipped_10 = query_support_with(vk::API_VERSION_1_0, true, |_| panic!("must not query on 1.0"));
    assert!(!skipped_10.supports_subgroup());
    let skipped_no_p2 = query_support_with(vk::API_VERSION_1_1, false, |_| panic!("must not query without props2"));
    assert!(!skipped_no_p2.supports_subgroup());

    let full = query_support_with(vk::API_VERSION_1_1, true, |p2| {
        populate_subgroup_props(p2, 32, REQUIRED_STAGES, REQUIRED_OPERATIONS);
    });
    assert!(full.supports_subgroup());
    let mut info = AdapterInfo::new(DeviceType::DiscreteGpu, Backend::Vulkan);
    full.apply_to_info(&mut info);
    assert_eq!((info.subgroup_min_size, info.subgroup_max_size), (32, 32));

    // Unqueried (size 0) leaves AdapterInfo defaults untouched.
    let mut default_info = AdapterInfo::new(DeviceType::DiscreteGpu, Backend::Vulkan);
    VulkanSubgroupSupport::default().apply_to_info(&mut default_info);
    assert_eq!(
        (default_info.subgroup_min_size, default_info.subgroup_max_size),
        (MINIMUM_SUBGROUP_MIN_SIZE, MAXIMUM_SUBGROUP_MAX_SIZE),
    );

    // Missing fragment stage, missing SHUFFLE_RELATIVE, missing QUAD, or invalid sizes fail closed.
    let compute_only = VulkanSubgroupSupport {
        supported_stages: vk::ShaderStageFlags::COMPUTE,
        ..full
    };
    assert!(!compute_only.supports_subgroup());

    for missing in [
        vk::SubgroupFeatureFlags::BASIC,
        vk::SubgroupFeatureFlags::VOTE,
        vk::SubgroupFeatureFlags::ARITHMETIC,
        vk::SubgroupFeatureFlags::BALLOT,
        vk::SubgroupFeatureFlags::SHUFFLE,
        vk::SubgroupFeatureFlags::SHUFFLE_RELATIVE,
        vk::SubgroupFeatureFlags::QUAD,
    ] {
        let sup = VulkanSubgroupSupport {
            supported_operations: vk::SubgroupFeatureFlags::from_raw(
                REQUIRED_OPERATIONS.as_raw() & !missing.as_raw(),
            ),
            ..full
        };
        assert!(!sup.supports_subgroup(), "must reject when missing {missing:?}");
    }

    for bad_size in [0, 1, 2, 3, 6, 24, 256] {
        let sup = VulkanSubgroupSupport { subgroup_size: bad_size, ..full };
        assert!(!sup.supports_subgroup(), "must reject subgroup_size={bad_size}");
    }
    for ok_size in [4, 8, 16, 32, 64, 128] {
        let sup = VulkanSubgroupSupport { subgroup_size: ok_size, ..full };
        assert!(sup.supports_subgroup(), "must accept subgroup_size={ok_size}");
    }
}

#[test]
fn wgsl_and_spirv_subgroup_gating() {
    let wgsl = "// comment\n/* nested /* block */ */ enable f16, subgroups;\n@compute @workgroup_size(1) fn cs() {}";
    assert!(matches!(
        check_wgsl_features(Features::SHADER_F16, wgsl),
        Err(VulkanError::Unsupported(SUBGROUP_UNSUPPORTED_ERR))
    ));
    assert_eq!(
        check_wgsl_features(Features::SHADER_F16 | Features::SUBGROUP, wgsl).unwrap(),
        true,
    );
    let plain = "@compute @workgroup_size(1) fn cs() {}";
    assert_eq!(check_wgsl_features(Features::empty(), plain).unwrap(), false);

    for cap in CAP_GROUP_NON_UNIFORM_FIRST..=CAP_GROUP_NON_UNIFORM_LAST {
        let words = [SPIRV_MAGIC, 0x0001_0300, 0, 2, 0, (2 << 16) | 17, 1, (2 << 16) | 17, cap];
        assert!(check_spv_subgroup(&words, false).is_err(), "cap {cap} must be rejected");
        assert!(check_spv_subgroup(&words, true).is_ok(), "cap {cap} must be allowed");
    }
    let shader_only = [SPIRV_MAGIC, 0x0001_0300, 0, 2, 0, (2 << 16) | 17, 1];
    assert!(check_spv_subgroup(&shader_only, false).is_ok());
    assert!(check_spv_subgroup(&[0, 1], false).is_ok());
}
