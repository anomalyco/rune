use super::shader_f16::{
    CAP_FLOAT16, CAP_STORAGE_BUFFER_16BIT_ACCESS, CAP_STORAGE_INPUT_OUTPUT_16,
    CAP_STORAGE_PUSH_CONSTANT_16, CAP_UNIFORM_AND_STORAGE_BUFFER_16BIT_ACCESS,
    VulkanShaderF16Support, can_query_shader_f16, check_spv_capabilities, enable_feature_structs,
    query_support_with, required_device_extension, resolve_requested, wgsl_enables_f16,
};
use super::vk_ffi as vk;
use crate::builtin_spv::SPIRV_MAGIC;
use crate::types::Features;

fn populate_f16_chain(
    f2: &mut vk::PhysicalDeviceFeatures2,
    f16: bool,
    sb16: bool,
    usb16: bool,
    pc16: bool,
    io16: bool,
) {
    assert_eq!(f2.s_type, vk::StructureType::PHYSICAL_DEVICE_FEATURES_2);
    let mut next = f2.p_next.cast::<vk::BaseOutStructure>();
    let (mut saw_f16, mut saw_16bit) = (false, false);
    while !next.is_null() {
        // SAFETY: `f2.p_next` chains valid `#[repr(C)]` Vulkan output structs whose first two
        // fields match `vk::BaseOutStructure` for the duration of this callback.
        let s_type = unsafe { (*next).s_type };
        if s_type == vk::StructureType::PHYSICAL_DEVICE_SHADER_FLOAT16_INT8_FEATURES {
            // SAFETY: `s_type` identifies this chained node as `PhysicalDeviceShaderFloat16Int8Features`.
            let node = unsafe { &mut *next.cast::<vk::PhysicalDeviceShaderFloat16Int8Features>() };
            node.shader_float16 = vk::Bool32::from(f16);
            node.shader_int8 = vk::TRUE;
            saw_f16 = true;
        } else if s_type == vk::StructureType::PHYSICAL_DEVICE_16BIT_STORAGE_FEATURES {
            // SAFETY: `s_type` identifies this chained node as `PhysicalDevice16BitStorageFeatures`.
            let node = unsafe { &mut *next.cast::<vk::PhysicalDevice16BitStorageFeatures>() };
            node.storage_buffer16_bit_access = vk::Bool32::from(sb16);
            node.uniform_and_storage_buffer16_bit_access = vk::Bool32::from(usb16);
            node.storage_push_constant16 = vk::Bool32::from(pc16);
            node.storage_input_output16 = vk::Bool32::from(io16);
            saw_16bit = true;
        }
        // SAFETY: `next` points to a valid non-null Vulkan output structure header.
        next = unsafe { (*next).p_next };
    }
    assert!(saw_f16 && saw_16bit, "both 16-bit feature query structs must be chained");
}

#[test]
fn query_requires_all_four_core_16bit_features_and_gates_by_version() {
    let full = query_support_with(vk::API_VERSION_1_2, false, true, |f2| {
        populate_f16_chain(f2, true, true, true, false, true);
    });
    assert!(full.supports_shader_f16());
    assert!(!full.storage_push_constant_16);

    for (f16, sb16, usb16, io16) in [
        (false, true, true, true),
        (true, false, true, true),
        (true, true, false, true),
        (true, true, true, false),
    ] {
        let partial = query_support_with(vk::API_VERSION_1_2, false, true, |f2| {
            populate_f16_chain(f2, f16, sb16, usb16, true, io16);
        });
        assert!(!partial.supports_shader_f16(), "partial support ({f16},{sb16},{usb16},{io16}) must fail");
    }

    assert!(!can_query_shader_f16(vk::API_VERSION_1_0, true));
    assert!(!can_query_shader_f16(vk::API_VERSION_1_1, false));
    assert!(can_query_shader_f16(vk::API_VERSION_1_1, true));
    assert!(can_query_shader_f16(vk::API_VERSION_1_2, false));

    let skipped = query_support_with(vk::API_VERSION_1_1, false, true, |_| {
        panic!("must not query without VK_KHR_shader_float16_int8 on Vulkan 1.1");
    });
    assert!(!skipped.supports_shader_f16());

    assert_eq!(required_device_extension(false, vk::API_VERSION_1_1), None);
    assert_eq!(
        required_device_extension(true, vk::API_VERSION_1_1),
        Some(vk::KHR_SHADER_FLOAT16_INT8_NAME)
    );
    assert_eq!(required_device_extension(true, vk::API_VERSION_1_2), None);
    assert_eq!(required_device_extension(true, vk::API_VERSION_1_3), None);
}

#[test]
fn resolve_requested_and_enable_structs_gate_shader_f16() {
    let supported = Features::SHADER_F16 | Features::PIPELINE_CACHE;
    assert_eq!(resolve_requested(supported, Features::empty()), Ok(false));
    assert_eq!(resolve_requested(supported, Features::SHADER_F16), Ok(true));
    assert_eq!(resolve_requested(Features::empty(), Features::empty()), Ok(false));
    assert!(resolve_requested(Features::empty(), Features::SHADER_F16).is_err());

    let sup = VulkanShaderF16Support {
        shader_float16: true,
        storage_buffer_16bit: true,
        uniform_and_storage_buffer_16bit: true,
        storage_push_constant_16: false,
        storage_input_output_16: true,
    };
    let (en_f16, en_16bit) = enable_feature_structs(sup);
    assert_eq!(en_f16.s_type, vk::StructureType::PHYSICAL_DEVICE_SHADER_FLOAT16_INT8_FEATURES);
    assert_eq!(en_f16.shader_float16, vk::TRUE);
    assert_eq!(en_f16.shader_int8, vk::FALSE);
    assert_eq!(en_16bit.s_type, vk::StructureType::PHYSICAL_DEVICE_16BIT_STORAGE_FEATURES);
    assert_eq!(en_16bit.storage_buffer16_bit_access, vk::TRUE);
    assert_eq!(en_16bit.uniform_and_storage_buffer16_bit_access, vk::TRUE);
    assert_eq!(en_16bit.storage_push_constant16, vk::FALSE);
    assert_eq!(en_16bit.storage_input_output16, vk::TRUE);

    let sup_pc = VulkanShaderF16Support { storage_push_constant_16: true, ..sup };
    assert_eq!(enable_feature_structs(sup_pc).1.storage_push_constant16, vk::TRUE);
}

#[test]
fn wgsl_enables_f16_respects_comments_and_directives() {
    assert!(wgsl_enables_f16("enable f16;\n@compute @workgroup_size(1) fn main() {}"));
    assert!(wgsl_enables_f16("enable dual_source_blending, f16;"));
    assert!(wgsl_enables_f16("enable/*c*/f16/*c*/;"));
    assert!(wgsl_enables_f16("; diagnostic(off, derivative_uniformity); enable f16;"));
    assert!(!wgsl_enables_f16("// enable f16;\n@compute @workgroup_size(1) fn main() {}"));
    assert!(!wgsl_enables_f16("/* outer /* enable f16; */ */ @compute fn main() {}"));
    assert!(!wgsl_enables_f16("enable f16_ext;"));
    assert!(!wgsl_enables_f16("struct enable { f16: u32 }"));
    assert!(!wgsl_enables_f16("const enable_f16 = 1u;"));
}

#[test]
fn check_spv_capabilities_gates_16bit_caps() {
    let make = |cap: u32| vec![SPIRV_MAGIC, 0x0001_0300, 0, 2, 0, (2 << 16) | 17, cap];
    assert!(check_spv_capabilities(&[], false, false).is_ok());
    assert!(check_spv_capabilities(&make(1), false, false).is_ok());
    for cap in [
        CAP_FLOAT16,
        CAP_STORAGE_BUFFER_16BIT_ACCESS,
        CAP_UNIFORM_AND_STORAGE_BUFFER_16BIT_ACCESS,
        CAP_STORAGE_INPUT_OUTPUT_16,
    ] {
        assert!(check_spv_capabilities(&make(cap), false, false).is_err(), "cap {cap}");
        assert!(check_spv_capabilities(&make(cap), true, false).is_ok(), "cap {cap}");
    }
    let pc = make(CAP_STORAGE_PUSH_CONSTANT_16);
    assert!(check_spv_capabilities(&pc, false, false).is_err());
    assert!(check_spv_capabilities(&pc, true, false).is_err());
    assert!(check_spv_capabilities(&pc, true, true).is_ok());
}
