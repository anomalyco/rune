use super::shader_f16::{
    CAP_FLOAT16, CAP_STORAGE_BUFFER_16BIT_ACCESS, CAP_STORAGE_INPUT_OUTPUT_16,
    CAP_STORAGE_PUSH_CONSTANT_16, CAP_UNIFORM_AND_STORAGE_BUFFER_16BIT_ACCESS, ShaderF16Mode,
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
    assert!(full.supports_shader_f16_arithmetic());
    assert_eq!(full.adapter_features(), Features::SHADER_F16 | Features::SHADER_F16_ARITHMETIC);
    assert!(!full.storage_push_constant_16);

    for mask in 0u8..16 {
        let f16 = (mask & 1) != 0;
        let sb16 = (mask & 2) != 0;
        let usb16 = (mask & 4) != 0;
        let io16 = (mask & 8) != 0;
        let sup = query_support_with(vk::API_VERSION_1_2, false, true, |f2| {
            populate_f16_chain(f2, f16, sb16, usb16, true, io16);
        });
        let want_full = f16 && sb16 && usb16 && io16;
        assert_eq!(sup.supports_shader_f16_arithmetic(), f16, "mask {mask:#b}");
        assert_eq!(sup.supports_shader_f16(), want_full, "mask {mask:#b}");
        let want_feats = if want_full {
            Features::SHADER_F16 | Features::SHADER_F16_ARITHMETIC
        } else if f16 {
            Features::SHADER_F16_ARITHMETIC
        } else {
            Features::empty()
        };
        assert_eq!(sup.adapter_features(), want_feats, "mask {mask:#b}");
    }

    assert!(!can_query_shader_f16(vk::API_VERSION_1_0, true));
    assert!(!can_query_shader_f16(vk::API_VERSION_1_1, false));
    assert!(can_query_shader_f16(vk::API_VERSION_1_1, true));
    assert!(can_query_shader_f16(vk::API_VERSION_1_2, false));

    let skipped = query_support_with(vk::API_VERSION_1_1, false, true, |_| {
        panic!("must not query without VK_KHR_shader_float16_int8 on Vulkan 1.1");
    });
    assert!(!skipped.supports_shader_f16());
    assert!(!skipped.supports_shader_f16_arithmetic());

    assert_eq!(required_device_extension(ShaderF16Mode::Disabled, vk::API_VERSION_1_1), None);
    assert_eq!(
        required_device_extension(ShaderF16Mode::ArithmeticOnly, vk::API_VERSION_1_1),
        Some(vk::KHR_SHADER_FLOAT16_INT8_NAME)
    );
    assert_eq!(
        required_device_extension(ShaderF16Mode::Full, vk::API_VERSION_1_1),
        Some(vk::KHR_SHADER_FLOAT16_INT8_NAME)
    );
    assert_eq!(required_device_extension(ShaderF16Mode::ArithmeticOnly, vk::API_VERSION_1_2), None);
    assert_eq!(required_device_extension(ShaderF16Mode::Full, vk::API_VERSION_1_2), None);
    assert_eq!(required_device_extension(ShaderF16Mode::Full, vk::API_VERSION_1_3), None);
}

#[test]
fn resolve_requested_and_enable_structs_gate_shader_f16() {
    let full_adapter =
        Features::SHADER_F16 | Features::SHADER_F16_ARITHMETIC | Features::PIPELINE_CACHE;
    let arith_adapter = Features::SHADER_F16_ARITHMETIC | Features::PIPELINE_CACHE;
    assert_eq!(resolve_requested(full_adapter, Features::empty()), Ok(ShaderF16Mode::Disabled));
    assert_eq!(resolve_requested(full_adapter, Features::SHADER_F16), Ok(ShaderF16Mode::Full));
    assert_eq!(
        resolve_requested(full_adapter, Features::SHADER_F16_ARITHMETIC),
        Ok(ShaderF16Mode::ArithmeticOnly)
    );
    assert_eq!(
        resolve_requested(full_adapter, Features::SHADER_F16 | Features::SHADER_F16_ARITHMETIC),
        Ok(ShaderF16Mode::Full)
    );
    assert_eq!(
        resolve_requested(arith_adapter, Features::SHADER_F16_ARITHMETIC),
        Ok(ShaderF16Mode::ArithmeticOnly)
    );
    assert!(resolve_requested(arith_adapter, Features::SHADER_F16).is_err());
    assert_eq!(resolve_requested(Features::empty(), Features::empty()), Ok(ShaderF16Mode::Disabled));
    assert!(resolve_requested(Features::empty(), Features::SHADER_F16).is_err());
    assert!(resolve_requested(Features::empty(), Features::SHADER_F16_ARITHMETIC).is_err());

    assert_eq!(ShaderF16Mode::from_features(Features::empty()), ShaderF16Mode::Disabled);
    assert_eq!(
        ShaderF16Mode::from_features(Features::SHADER_F16_ARITHMETIC),
        ShaderF16Mode::ArithmeticOnly
    );
    assert_eq!(ShaderF16Mode::from_features(Features::SHADER_F16), ShaderF16Mode::Full);
    assert_eq!(
        ShaderF16Mode::from_features(Features::SHADER_F16 | Features::SHADER_F16_ARITHMETIC),
        ShaderF16Mode::Full
    );

    let sup = VulkanShaderF16Support {
        shader_float16: true,
        storage_buffer_16bit: true,
        uniform_and_storage_buffer_16bit: true,
        storage_push_constant_16: false,
        storage_input_output_16: true,
    };
    let (en_f16, en_16bit) = enable_feature_structs(ShaderF16Mode::Full, sup);
    assert_eq!(en_f16.s_type, vk::StructureType::PHYSICAL_DEVICE_SHADER_FLOAT16_INT8_FEATURES);
    assert_eq!(en_f16.shader_float16, vk::TRUE);
    assert_eq!(en_f16.shader_int8, vk::FALSE);
    assert_eq!(en_16bit.s_type, vk::StructureType::PHYSICAL_DEVICE_16BIT_STORAGE_FEATURES);
    assert_eq!(en_16bit.storage_buffer16_bit_access, vk::TRUE);
    assert_eq!(en_16bit.uniform_and_storage_buffer16_bit_access, vk::TRUE);
    assert_eq!(en_16bit.storage_push_constant16, vk::FALSE);
    assert_eq!(en_16bit.storage_input_output16, vk::TRUE);

    let sup_pc = VulkanShaderF16Support { storage_push_constant_16: true, ..sup };
    assert_eq!(
        enable_feature_structs(ShaderF16Mode::Full, sup_pc).1.storage_push_constant16,
        vk::TRUE
    );

    let (arith_f16, arith_16bit) = enable_feature_structs(ShaderF16Mode::ArithmeticOnly, sup_pc);
    assert_eq!(arith_f16.shader_float16, vk::TRUE);
    assert_eq!(arith_f16.shader_int8, vk::FALSE);
    assert_eq!(arith_16bit.storage_buffer16_bit_access, vk::FALSE);
    assert_eq!(arith_16bit.uniform_and_storage_buffer16_bit_access, vk::FALSE);
    assert_eq!(arith_16bit.storage_push_constant16, vk::FALSE);
    assert_eq!(arith_16bit.storage_input_output16, vk::FALSE);

    let (off_f16, off_16bit) = enable_feature_structs(ShaderF16Mode::Disabled, sup_pc);
    assert_eq!(off_f16.shader_float16, vk::FALSE);
    assert_eq!(off_16bit.storage_buffer16_bit_access, vk::FALSE);
    assert_eq!(off_16bit.uniform_and_storage_buffer16_bit_access, vk::FALSE);
    assert_eq!(off_16bit.storage_push_constant16, vk::FALSE);
    assert_eq!(off_16bit.storage_input_output16, vk::FALSE);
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
    assert!(check_spv_capabilities(&[], ShaderF16Mode::Disabled, false).is_ok());
    assert!(check_spv_capabilities(&make(1), ShaderF16Mode::Disabled, false).is_ok());

    let f16 = make(CAP_FLOAT16);
    assert!(check_spv_capabilities(&f16, ShaderF16Mode::Disabled, false).is_err());
    assert!(check_spv_capabilities(&f16, ShaderF16Mode::ArithmeticOnly, false).is_ok());
    assert!(check_spv_capabilities(&f16, ShaderF16Mode::Full, false).is_ok());

    for (cap, needle) in [
        (CAP_STORAGE_BUFFER_16BIT_ACCESS, "storage buffer"),
        (CAP_UNIFORM_AND_STORAGE_BUFFER_16BIT_ACCESS, "uniform buffer"),
        (CAP_STORAGE_INPUT_OUTPUT_16, "stage input/output"),
    ] {
        let words = make(cap);
        assert!(check_spv_capabilities(&words, ShaderF16Mode::Disabled, false).is_err(), "cap {cap}");
        let err = check_spv_capabilities(&words, ShaderF16Mode::ArithmeticOnly, false)
            .expect_err("storage/IO cap must be refused in ArithmeticOnly mode");
        assert!(err.contains(needle) && err.contains("SHADER_F16"), "cap {cap}: {err}");
        assert!(check_spv_capabilities(&words, ShaderF16Mode::Full, false).is_ok(), "cap {cap}");
    }
    let pc = make(CAP_STORAGE_PUSH_CONSTANT_16);
    assert!(check_spv_capabilities(&pc, ShaderF16Mode::Disabled, false).is_err());
    assert!(check_spv_capabilities(&pc, ShaderF16Mode::ArithmeticOnly, true).is_err());
    assert!(check_spv_capabilities(&pc, ShaderF16Mode::Full, false).is_err());
    assert!(check_spv_capabilities(&pc, ShaderF16Mode::Full, true).is_ok());
}

#[test]
fn wgsl_arithmetic_only_allows_local_f16_and_rejects_buffer_and_stage_io() {
    use rune_wgsl::{SpvOptions, WgslCapabilities, parse_and_validate_with_caps, spv};

    let compile = |src: &str| {
        let module = parse_and_validate_with_caps(src, WgslCapabilities::all()).expect("valid WGSL");
        let opts = SpvOptions { shader_f16: true, ..Default::default() };
        spv::emit_spv(&module, &opts).expect("emit SPIR-V")
    };

    let arith = compile(
        "enable f16;\n\
         var<private> p: f16 = 0.5h;\n\
         var<workgroup> wg: array<f16, 4>;\n\
         @compute @workgroup_size(1) fn cs_main() {\n\
             let x: f16 = 1.0h + p;\n\
             wg[0] = x * 2.0h;\n\
         }",
    );
    assert!(check_spv_capabilities(&arith, ShaderF16Mode::Disabled, false).is_err());
    assert!(check_spv_capabilities(&arith, ShaderF16Mode::ArithmeticOnly, false).is_ok());
    assert!(check_spv_capabilities(&arith, ShaderF16Mode::Full, false).is_ok());

    for (src, needle) in [
        (
            "enable f16;\n\
             @group(0) @binding(0) var<storage, read_write> b: array<f16>;\n\
             @compute @workgroup_size(1) fn cs_main() { b[0] = 1.0h; }",
            "storage buffer",
        ),
        (
            "enable f16;\n\
             struct U { x: f16 }\n\
             @group(0) @binding(0) var<uniform> u: U;\n\
             @compute @workgroup_size(1) fn cs_main() { let _v = u.x; }",
            "uniform buffer",
        ),
        (
            "enable f16;\n\
             @fragment fn fs_main(@location(0) uv: vec2<f16>) -> @location(0) vec4<f32> {\n\
                 return vec4<f32>(f32(uv.x), f32(uv.y), 0.0, 1.0);\n\
             }",
            "stage input/output",
        ),
    ] {
        let words = compile(src);
        let err = check_spv_capabilities(&words, ShaderF16Mode::ArithmeticOnly, false)
            .expect_err("non-arithmetic f16 must be refused in ArithmeticOnly mode");
        assert!(err.contains(needle) && err.contains("SHADER_F16"), "expected {needle}, got: {err}");
        assert!(check_spv_capabilities(&words, ShaderF16Mode::Full, false).is_ok());
    }
}
