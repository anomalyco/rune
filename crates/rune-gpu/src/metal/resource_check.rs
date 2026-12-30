//! Descriptor validation for Metal textures and unsupported shader sources before invoking Metal.

use crate::types::{ErrorFilter, Limits, TextureDimension, TextureUsages};

use super::Shared;
use super::shader::ShaderModule;

/// Reports a validation error for non-WGSL shader sources and returns an invalid [`ShaderModule`].
#[cold]
#[inline(never)]
pub(super) fn invalid_shader(shared: &Shared) -> ShaderModule {
    let message = super::unsupported_message(format_args!("shaders other than WGSL"));
    shared.report(ErrorFilter::Validation, message.clone());
    ShaderModule::Library { library: Err(message), entries: Vec::new() }
}

/// Rejects WGSL `enable subgroups;` when `Features::SUBGROUP` was not requested on the device.
pub(super) fn reject_disabled_wgsl_subgroup(shared: &Shared, source: &str) -> Option<ShaderModule> {
    if shared.device_features.contains(crate::types::Features::SUBGROUP)
        || !crate::wgsl_hooks::wgsl_enables_extension(source, b"subgroups")
    {
        return None;
    }
    let message = "shader uses `enable subgroups;`, which requires `Features::SUBGROUP` on the Metal device".to_owned();
    shared.report(ErrorFilter::Validation, message.clone());
    Some(ShaderModule::Library { library: Err(message), entries: Vec::new() })
}

/// Validates texture extents, mip level count, sample count, and MSAA usage against Metal and
/// device limits so invalid descriptors report a `Validation` error instead of panicking or
/// triggering an unconditional `MTLTextureDescriptor` assertion abort.
pub(super) fn validate_texture_descriptor(
    desc: &crate::TextureDescriptor<'_>,
    limits: &Limits,
    supports_sample_count: impl FnOnce(usize) -> bool,
) -> Result<u32, String> {
    let name = desc.label.unwrap_or("texture");
    let (w, h, d) = (desc.size.width, desc.size.height, desc.size.depth_or_array_layers);
    if w == 0 || h == 0 || d == 0 {
        return Err(format!("{name}: texture has zero extent {w}x{h}x{d}"));
    }
    match desc.dimension {
        TextureDimension::D1 => {
            if w > limits.max_texture_dimension_1d {
                return Err(format!(
                    "{name}: 1D texture width {w} exceeds limit {}",
                    limits.max_texture_dimension_1d,
                ));
            }
            if h != 1 || d != 1 {
                return Err(format!(
                    "{name}: 1D texture height and depth_or_array_layers must be 1, got {w}x{h}x{d}",
                ));
            }
        }
        TextureDimension::D2 => {
            if w > limits.max_texture_dimension_2d || h > limits.max_texture_dimension_2d {
                return Err(format!(
                    "{name}: 2D texture extent {w}x{h} exceeds limit {}",
                    limits.max_texture_dimension_2d,
                ));
            }
            if d > limits.max_texture_array_layers {
                return Err(format!(
                    "{name}: 2D texture array layer count {d} exceeds limit {}",
                    limits.max_texture_array_layers,
                ));
            }
        }
        TextureDimension::D3 => {
            let max_3d = limits.max_texture_dimension_3d;
            if w > max_3d || h > max_3d || d > max_3d {
                return Err(format!(
                    "{name}: 3D texture extent {w}x{h}x{d} exceeds limit {max_3d}",
                ));
            }
        }
    }
    let max_mips = desc.size.max_mips(desc.dimension);
    if desc.mip_level_count == 0 || desc.mip_level_count > max_mips {
        return Err(format!(
            "{name}: mip_level_count {} out of range 1..={max_mips} for {:?} {w}x{h}x{d} texture",
            desc.mip_level_count, desc.dimension,
        ));
    }
    if desc.sample_count == 0 {
        return Err(format!("{name}: sample_count must be at least 1, got 0"));
    }
    let sample_count = desc.sample_count;
    if sample_count > 1 {
        if desc.dimension != TextureDimension::D2 {
            return Err(super::unsupported_message(format_args!(
                "multisampled {:?} textures",
                desc.dimension,
            )));
        }
        if desc.mip_level_count > 1 {
            return Err(format!(
                "{name}: multisampled texture cannot have mip_level_count {} (must be 1)",
                desc.mip_level_count,
            ));
        }
        if desc.usage.contains(TextureUsages::STORAGE_BINDING) {
            return Err(format!(
                "{name}: multisampled texture cannot have STORAGE_BINDING usage",
            ));
        }
        if !supports_sample_count(sample_count as usize) {
            return Err(super::unsupported_message(format_args!(
                "sample count {sample_count}",
            )));
        }
    }
    Ok(sample_count)
}

#[cfg(test)]
mod tests {
    use std::marker::PhantomData;

    use crate::types::{
        DeviceDescriptor, ErrorFilter, Extent3d, InstanceDescriptor, Limits, RequestAdapterOptions,
        ShaderModuleDescriptor, ShaderSource, TextureDimension, TextureFormat, TextureUsages,
    };

    use super::super::exports;
    use super::validate_texture_descriptor;

    fn base_desc() -> crate::TextureDescriptor<'static> {
        crate::TextureDescriptor {
            label: Some("t"),
            size: Extent3d { width: 16, height: 16, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::TEXTURE_BINDING | TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        }
    }

    fn metal_limits() -> Limits {
        Limits {
            max_texture_dimension_1d: 16384,
            max_texture_dimension_2d: 16384,
            max_texture_array_layers: 2048,
            ..Limits::default()
        }
    }

    #[test]
    fn validates_extents_mips_and_msaa() {
        let limits = metal_limits();
        let ok_samples = |n: usize| matches!(n, 1 | 4);
        assert_eq!(validate_texture_descriptor(&base_desc(), &limits, ok_samples), Ok(1));
        assert_eq!(
            validate_texture_descriptor(
                &crate::TextureDescriptor { mip_level_count: 5, ..base_desc() },
                &limits,
                ok_samples,
            ),
            Ok(1),
        );
        assert_eq!(
            validate_texture_descriptor(
                &crate::TextureDescriptor { sample_count: 4, ..base_desc() },
                &limits,
                ok_samples,
            ),
            Ok(4),
        );
        assert_eq!(
            validate_texture_descriptor(
                &crate::TextureDescriptor {
                    dimension: TextureDimension::D1,
                    size: Extent3d { width: 64, height: 1, depth_or_array_layers: 1 },
                    ..base_desc()
                },
                &limits,
                ok_samples,
            ),
            Ok(1),
        );

        let invalid = [
            ("zero w", crate::TextureDescriptor { size: Extent3d { width: 0, height: 16, depth_or_array_layers: 1 }, ..base_desc() }),
            ("zero h", crate::TextureDescriptor { size: Extent3d { width: 16, height: 0, depth_or_array_layers: 1 }, ..base_desc() }),
            ("zero d", crate::TextureDescriptor { size: Extent3d { width: 16, height: 16, depth_or_array_layers: 0 }, ..base_desc() }),
            ("zero mips", crate::TextureDescriptor { mip_level_count: 0, ..base_desc() }),
            ("too many mips", crate::TextureDescriptor { mip_level_count: 32, ..base_desc() }),
            ("zero samples", crate::TextureDescriptor { sample_count: 0, ..base_desc() }),
            ("bad sample count", crate::TextureDescriptor { sample_count: 3, ..base_desc() }),
            ("d1 height", crate::TextureDescriptor { dimension: TextureDimension::D1, size: Extent3d { width: 16, height: 2, depth_or_array_layers: 1 }, ..base_desc() }),
            ("d1 depth", crate::TextureDescriptor { dimension: TextureDimension::D1, size: Extent3d { width: 16, height: 1, depth_or_array_layers: 2 }, ..base_desc() }),
            ("d1 mips", crate::TextureDescriptor { dimension: TextureDimension::D1, size: Extent3d { width: 16, height: 1, depth_or_array_layers: 1 }, mip_level_count: 2, ..base_desc() }),
            ("d1 over max", crate::TextureDescriptor { dimension: TextureDimension::D1, size: Extent3d { width: 16385, height: 1, depth_or_array_layers: 1 }, ..base_desc() }),
            ("d2 over max", crate::TextureDescriptor { size: Extent3d { width: 16385, height: 16, depth_or_array_layers: 1 }, ..base_desc() }),
            ("d2 layers", crate::TextureDescriptor { size: Extent3d { width: 16, height: 16, depth_or_array_layers: 2049 }, ..base_desc() }),
            ("d3 over max", crate::TextureDescriptor { dimension: TextureDimension::D3, size: Extent3d { width: 16, height: 16, depth_or_array_layers: limits.max_texture_dimension_3d + 1 }, ..base_desc() }),
            ("msaa d1", crate::TextureDescriptor { dimension: TextureDimension::D1, size: Extent3d { width: 16, height: 1, depth_or_array_layers: 1 }, sample_count: 4, ..base_desc() }),
            ("msaa d3", crate::TextureDescriptor { dimension: TextureDimension::D3, sample_count: 4, ..base_desc() }),
            ("msaa mips", crate::TextureDescriptor { sample_count: 4, mip_level_count: 2, ..base_desc() }),
            ("msaa storage", crate::TextureDescriptor { sample_count: 4, usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::STORAGE_BINDING, ..base_desc() }),
        ];
        for (label, desc) in &invalid {
            assert!(
                validate_texture_descriptor(desc, &limits, ok_samples).is_err(),
                "{label} should be rejected",
            );
        }
    }

    #[test]
    fn invalid_texture_and_shader_report_validation_error_instead_of_panicking() {
        let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
        let Ok(adapter) =
            rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
        else {
            return;
        };
        let Ok((device, _queue)) =
            rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
        else {
            return;
        };

        for desc in [
            crate::TextureDescriptor { sample_count: 3, ..base_desc() },
            crate::TextureDescriptor { mip_level_count: 32, ..base_desc() },
            crate::TextureDescriptor { dimension: TextureDimension::D3, sample_count: 4, ..base_desc() },
        ] {
            let scope = device.push_error_scope(ErrorFilter::Validation);
            let _tex = device.create_texture(&desc);
            assert!(rune_core::task::block_on(scope.pop()).is_some());
        }

        let scope = device.push_error_scope(ErrorFilter::Validation);
        let _shader = device.create_shader_module(ShaderModuleDescriptor {
            label: Some("dummy"),
            source: ShaderSource::Dummy(PhantomData),
        });
        assert!(rune_core::task::block_on(scope.pop()).is_some());
    }
}
