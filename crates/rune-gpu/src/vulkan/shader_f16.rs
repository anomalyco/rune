//! Vulkan `Features::SHADER_F16` and `Features::SHADER_F16_ARITHMETIC` physical-device probing,
//! logical-device enablement, and SPIR-V / WGSL 16-bit capability gating.

use core::ffi::CStr;

use super::vk_ffi as vk;
use crate::builtin_spv::SPIRV_MAGIC;
use crate::types::Features;

const SPIRV_HEADER_WORDS: usize = 5;
const OP_CAPABILITY: u16 = 17;
pub(crate) const CAP_FLOAT16: u32 = 9;
pub(crate) const CAP_STORAGE_BUFFER_16BIT_ACCESS: u32 = 4433;
pub(crate) const CAP_UNIFORM_AND_STORAGE_BUFFER_16BIT_ACCESS: u32 = 4434;
pub(crate) const CAP_STORAGE_PUSH_CONSTANT_16: u32 = 4435;
pub(crate) const CAP_STORAGE_INPUT_OUTPUT_16: u32 = 4436;

/// Queried 16-bit float and 16-bit storage support from `vkGetPhysicalDeviceFeatures2`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct VulkanShaderF16Support {
    pub(crate) shader_float16: bool,
    pub(crate) storage_buffer_16bit: bool,
    pub(crate) uniform_and_storage_buffer_16bit: bool,
    pub(crate) storage_push_constant_16: bool,
    pub(crate) storage_input_output_16: bool,
}

pub(crate) const F16_UNSUPPORTED_ERR: &str =
    "shader uses `enable f16;`, which requires `Features::SHADER_F16` or `Features::SHADER_F16_ARITHMETIC` on the Vulkan device";

/// Enabled 16-bit float tier on a logical Vulkan device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ShaderF16Mode {
    #[default]
    Disabled,
    /// `Features::SHADER_F16_ARITHMETIC` only: `shaderFloat16` (`Float16` SPIR-V capability).
    ArithmeticOnly,
    /// `Features::SHADER_F16`: `shaderFloat16` plus 16-bit storage, uniform, and stage I/O.
    Full,
}

impl ShaderF16Mode {
    /// Derives the active 16-bit float tier from a logical device's enabled [`Features`].
    #[inline]
    pub(crate) const fn from_features(features: Features) -> Self {
        if features.contains(Features::SHADER_F16) {
            Self::Full
        } else if features.contains(Features::SHADER_F16_ARITHMETIC) {
            Self::ArithmeticOnly
        } else {
            Self::Disabled
        }
    }

    /// Returns `true` when `shaderFloat16` (`Float16` arithmetic, private, and workgroup `f16`)
    /// is enabled.
    #[inline]
    pub(crate) const fn allows_arithmetic(self) -> bool {
        !matches!(self, Self::Disabled)
    }

    /// Returns `true` when 16-bit storage buffers, uniform buffers, and stage I/O are enabled.
    #[inline]
    pub(crate) const fn allows_storage(self) -> bool {
        matches!(self, Self::Full)
    }
}

impl VulkanShaderF16Support {
    /// Returns `true` when the physical device supports `shaderFloat16` for
    /// `Features::SHADER_F16_ARITHMETIC` (16-bit float arithmetic, private, and workgroup values).
    #[inline]
    pub(crate) const fn supports_shader_f16_arithmetic(self) -> bool {
        self.shader_float16
    }

    /// Returns `true` when the physical device supports every Vulkan feature required to expose
    /// `Features::SHADER_F16` (`shaderFloat16` plus 16-bit storage, uniform, and inter-stage I/O).
    #[inline]
    pub(crate) const fn supports_shader_f16(self) -> bool {
        self.shader_float16
            && self.storage_buffer_16bit
            && self.uniform_and_storage_buffer_16bit
            && self.storage_input_output_16
    }

    /// Returns the `Features` bits advertised by an adapter with this 16-bit float support.
    #[inline]
    pub(crate) const fn adapter_features(self) -> Features {
        if self.supports_shader_f16() {
            Features::SHADER_F16.union(Features::SHADER_F16_ARITHMETIC)
        } else if self.supports_shader_f16_arithmetic() {
            Features::SHADER_F16_ARITHMETIC
        } else {
            Features::empty()
        }
    }
}

/// Returns `true` when a Vulkan 1.1+ physical device (where `VK_KHR_16bit_storage` and SPIR-V 1.3
/// are core) also supports `VK_KHR_shader_float16_int8` (core in Vulkan 1.2) via core or extension.
#[inline]
pub(crate) const fn can_query_shader_f16(device_api_version: u32, has_float16_int8_ext: bool) -> bool {
    device_api_version >= vk::API_VERSION_1_1
        && (device_api_version >= vk::API_VERSION_1_2 || has_float16_int8_ext)
}

/// Returns the device extension to enable for `shaderFloat16` on Vulkan 1.1 (pre-1.2), or `None`
/// when neither `SHADER_F16` nor `SHADER_F16_ARITHMETIC` is enabled or Vulkan 1.2+ promotes it to
/// core.
#[inline]
pub(crate) const fn required_device_extension(
    mode: ShaderF16Mode,
    device_api_version: u32,
) -> Option<&'static CStr> {
    if mode.allows_arithmetic()
        && device_api_version >= vk::API_VERSION_1_1
        && device_api_version < vk::API_VERSION_1_2
    {
        Some(vk::KHR_SHADER_FLOAT16_INT8_NAME)
    } else {
        None
    }
}

/// Queries 16-bit float and 16-bit storage support via `query_features2`.
pub(crate) fn query_support_with<F>(
    device_api_version: u32,
    has_float16_int8_ext: bool,
    can_features2: bool,
    query_features2: F,
) -> VulkanShaderF16Support
where
    F: FnOnce(&mut vk::PhysicalDeviceFeatures2),
{
    if !can_features2 || !can_query_shader_f16(device_api_version, has_float16_int8_ext) {
        return VulkanShaderF16Support::default();
    }
    let mut f2 = vk::PhysicalDeviceFeatures2::default();
    let mut q_f16 = vk::PhysicalDeviceShaderFloat16Int8Features::default();
    let mut q_16bit = vk::PhysicalDevice16BitStorageFeatures::default();
    // SAFETY: `f2`, `q_f16`, and `q_16bit` are `#[repr(C)]` Vulkan output structs starting with
    // `(s_type, p_next)` and remain live and pinned on this stack frame until `query_features2`
    // returns (after which `f2` and its `p_next` pointers are never read again).
    unsafe {
        vk::push_next(&mut f2, &mut q_f16);
        vk::push_next(&mut f2, &mut q_16bit);
    }
    query_features2(&mut f2);
    VulkanShaderF16Support {
        shader_float16: q_f16.shader_float16 == vk::TRUE,
        storage_buffer_16bit: q_16bit.storage_buffer16_bit_access == vk::TRUE,
        uniform_and_storage_buffer_16bit: q_16bit.uniform_and_storage_buffer16_bit_access == vk::TRUE,
        storage_push_constant_16: q_16bit.storage_push_constant16 == vk::TRUE,
        storage_input_output_16: q_16bit.storage_input_output16 == vk::TRUE,
    }
}

/// Validates whether `required_features` may request `Features::SHADER_F16` or
/// `Features::SHADER_F16_ARITHMETIC` on `adapter_features`, returning the resolved tier.
pub(crate) const fn resolve_requested(
    adapter_features: Features,
    required_features: Features,
) -> Result<ShaderF16Mode, &'static str> {
    let want_full = required_features.contains(Features::SHADER_F16);
    let want_arith = required_features.contains(Features::SHADER_F16_ARITHMETIC);
    if want_full && !adapter_features.contains(Features::SHADER_F16) {
        return Err("SHADER_F16 requested but not supported by this Vulkan adapter");
    }
    if want_arith && !adapter_features.contains(Features::SHADER_F16_ARITHMETIC) {
        return Err("SHADER_F16_ARITHMETIC requested but not supported by this Vulkan adapter");
    }
    if want_full {
        Ok(ShaderF16Mode::Full)
    } else if want_arith {
        Ok(ShaderF16Mode::ArithmeticOnly)
    } else {
        Ok(ShaderF16Mode::Disabled)
    }
}

/// Builds the `VkPhysicalDeviceShaderFloat16Int8Features` and `VkPhysicalDevice16BitStorageFeatures`
/// structs to chain into `VkDeviceCreateInfo::p_next` for `mode`.
///
/// In [`ShaderF16Mode::ArithmeticOnly`], only `shaderFloat16` is set and callers should chain only
/// the first struct. The caller must keep any chained struct live and pinned on its stack frame
/// across `vkCreateDevice`.
#[inline]
pub(crate) fn enable_feature_structs(
    mode: ShaderF16Mode,
    support: VulkanShaderF16Support,
) -> (vk::PhysicalDeviceShaderFloat16Int8Features, vk::PhysicalDevice16BitStorageFeatures) {
    let en_f16 = vk::PhysicalDeviceShaderFloat16Int8Features {
        shader_float16: vk::Bool32::from(mode.allows_arithmetic()),
        shader_int8: vk::FALSE,
        ..Default::default()
    };
    let full = mode.allows_storage();
    let en_16bit = vk::PhysicalDevice16BitStorageFeatures {
        storage_buffer16_bit_access: vk::Bool32::from(full),
        uniform_and_storage_buffer16_bit_access: vk::Bool32::from(full),
        storage_push_constant16: vk::Bool32::from(full && support.storage_push_constant_16),
        storage_input_output16: vk::Bool32::from(full),
        ..Default::default()
    };
    (en_f16, en_16bit)
}

fn skip_ws_and_comments(b: &[u8], mut i: usize) -> usize {
    while i < b.len() {
        if b[i].is_ascii_whitespace() {
            i += 1;
        } else if i + 1 < b.len() && b[i] == b'/' && b[i + 1] == b'/' {
            i += 2;
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if i + 1 < b.len() && b[i] == b'/' && b[i + 1] == b'*' {
            i += 2;
            let mut depth = 1usize;
            while i < b.len() && depth > 0 {
                if i + 1 < b.len() && b[i] == b'/' && b[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if i + 1 < b.len() && b[i] == b'*' && b[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
        } else {
            break;
        }
    }
    i
}

fn read_ascii_ident(b: &[u8], start: usize) -> (&[u8], usize) {
    if start >= b.len() || !(b[start].is_ascii_alphabetic() || b[start] == b'_') {
        return (&[], start);
    }
    let mut i = start + 1;
    while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
        i += 1;
    }
    (&b[start..i], i)
}

/// Returns `true` when WGSL `source` begins with a global `enable` directive listing `f16`
/// (ignoring `//` line comments, nested `/* ... */` block comments, and sibling `requires` /
/// `diagnostic` directives, and stopping at the first non-directive declaration token).
pub(crate) fn wgsl_enables_f16(source: &str) -> bool {
    let b = source.as_bytes();
    let mut i = 0usize;
    loop {
        i = skip_ws_and_comments(b, i);
        if i >= b.len() {
            return false;
        }
        if b[i] == b';' {
            i += 1;
            continue;
        }
        let (kw, next) = read_ascii_ident(b, i);
        if kw.is_empty() {
            return false;
        }
        i = next;
        match kw {
            b"enable" => loop {
                i = skip_ws_and_comments(b, i);
                let (ext, after) = read_ascii_ident(b, i);
                if ext.is_empty() {
                    return false;
                }
                if ext == b"f16" {
                    return true;
                }
                i = skip_ws_and_comments(b, after);
                if i < b.len() && b[i] == b',' {
                    i += 1;
                } else if i < b.len() && b[i] == b';' {
                    i += 1;
                    break;
                } else {
                    return false;
                }
            },
            b"requires" | b"diagnostic" => loop {
                i = skip_ws_and_comments(b, i);
                if i >= b.len() {
                    return false;
                }
                let ch = b[i];
                i += 1;
                if ch == b';' {
                    break;
                }
            },
            _ => return false,
        }
    }
}

/// Rejects SPIR-V modules that declare 16-bit floating-point or 16-bit storage capabilities not
/// enabled on the logical device. Malformed or short modules return `Ok(())` so header validation
/// reports the original error.
pub(crate) fn check_spv_capabilities(
    words: &[u32],
    mode: ShaderF16Mode,
    has_storage_push_constant_16: bool,
) -> Result<(), &'static str> {
    if words.len() < SPIRV_HEADER_WORDS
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
        if wc >= 2 {
            let cap = words[i + 1];
            match cap {
                CAP_FLOAT16 if !mode.allows_arithmetic() => {
                    return Err(
                        "SPIR-V shader requires 16-bit float capability; enable `Features::SHADER_F16` or `Features::SHADER_F16_ARITHMETIC` on the device",
                    );
                }
                CAP_STORAGE_BUFFER_16BIT_ACCESS if !mode.allows_storage() => {
                    return Err(
                        "SPIR-V shader uses f16 in a storage buffer; enable `Features::SHADER_F16` on the device",
                    );
                }
                CAP_UNIFORM_AND_STORAGE_BUFFER_16BIT_ACCESS if !mode.allows_storage() => {
                    return Err(
                        "SPIR-V shader uses f16 in a uniform buffer; enable `Features::SHADER_F16` on the device",
                    );
                }
                CAP_STORAGE_INPUT_OUTPUT_16 if !mode.allows_storage() => {
                    return Err(
                        "SPIR-V shader uses f16 in stage input/output; enable `Features::SHADER_F16` on the device",
                    );
                }
                CAP_STORAGE_PUSH_CONSTANT_16 if !mode.allows_storage() => {
                    return Err(
                        "SPIR-V shader requires 16-bit push-constant capability; enable `Features::SHADER_F16` on the device",
                    );
                }
                CAP_STORAGE_PUSH_CONSTANT_16 if !has_storage_push_constant_16 => {
                    return Err(
                        "SPIR-V shader requires `StoragePushConstant16`, which is not supported by this Vulkan device",
                    );
                }
                _ => {}
            }
        }
        i += wc;
    }
    Ok(())
}
