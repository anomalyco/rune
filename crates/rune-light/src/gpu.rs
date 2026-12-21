//! Small wgpu helpers shared by the light and glass renderers.

#![forbid(unsafe_code)]

#[cfg(not(all(any(all(target_vendor = "apple", feature = "metal-backend", not(feature = "metal-wgsl-compiler"), not(feature = "wgsl-compiler")), all(target_os = "windows", not(feature = "wgsl-compiler")), all(any(target_os = "linux", target_os = "android"), not(feature = "wgsl-compiler"))), not(test))))]
pub(crate) const COMMON: &str = crate::wgsl::COMMON;

/// Minimal no-op compute shader for GPU timestamp markers (matched in [`module`] to select the
/// assembled `wgsl::NOOP` sentinel on lean native builds).
pub(crate) const NOOP: &str = "@compute @workgroup_size(1) fn noop() {}";

pub(crate) fn module(device: &rune_gpu::Device, label: &str, src: &str) -> rune_gpu::ShaderModule {
    crate::metal::register_builtin_library();
    crate::dxbc::register_builtin_library();
    crate::spv::register_builtin_library();
    #[cfg(all(any(all(target_vendor = "apple", feature = "metal-backend", not(feature = "metal-wgsl-compiler"), not(feature = "wgsl-compiler")), all(target_os = "windows", not(feature = "wgsl-compiler")), all(any(target_os = "linux", target_os = "android"), not(feature = "wgsl-compiler"))), not(test)))]
    let source = std::borrow::Cow::Borrowed(
        if src == NOOP { crate::wgsl::NOOP } else { src },
    );
    #[cfg(not(all(any(all(target_vendor = "apple", feature = "metal-backend", not(feature = "metal-wgsl-compiler"), not(feature = "wgsl-compiler")), all(target_os = "windows", not(feature = "wgsl-compiler")), all(any(target_os = "linux", target_os = "android"), not(feature = "wgsl-compiler"))), not(test))))]
    // `concat` sizes the buffer once; `format!` of only arguments starts at zero capacity and
    // regrows through the whole shader text.
    let source = std::borrow::Cow::Owned([COMMON, "\n", src].concat());
    device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
        label: Some(label),
        source: rune_gpu::ShaderSource::Wgsl(source),
    })
}

/// `gi.wgsl`'s shared header and its `// ---- <name>` section.
#[cfg(all(not(target_arch = "wasm32"), not(all(any(all(target_vendor = "apple", feature = "metal-backend", not(feature = "metal-wgsl-compiler"), not(feature = "wgsl-compiler")), all(target_os = "windows", not(feature = "wgsl-compiler")), all(any(target_os = "linux", target_os = "android"), not(feature = "wgsl-compiler"))), not(test)))))]
fn gi_parts(name: &str) -> (&'static str, &'static str) {
    let mut parts = crate::wgsl::GI.split("// ---- ");
    let header = parts.next().unwrap_or_default();
    let body = parts.find(|p| p.starts_with(name)).unwrap_or_default();
    (header, body)
}

/// One `gi.wgsl` section with its header, as `abi_tests` validates it (the app uses [`gi_module`]).
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) fn gi_section(name: &str) -> String {
    let (header, body) = gi_parts(name);
    [header, "\n// ---- ", body].concat()
}

/// [`module`] of `COMMON` plus one `gi.wgsl` section, joined in one exact-size `concat`
/// instead of building the section first and copying it again behind `COMMON`.
pub(crate) fn gi_module(device: &rune_gpu::Device, label: &str, name: &str) -> rune_gpu::ShaderModule {
    crate::metal::register_builtin_library();
    crate::dxbc::register_builtin_library();
    crate::spv::register_builtin_library();
    #[cfg(all(not(target_arch = "wasm32"), not(all(any(all(target_vendor = "apple", feature = "metal-backend", not(feature = "metal-wgsl-compiler"), not(feature = "wgsl-compiler")), all(target_os = "windows", not(feature = "wgsl-compiler")), all(any(target_os = "linux", target_os = "android"), not(feature = "wgsl-compiler"))), not(test)))))]
    let source = {
        let (header, body) = gi_parts(name);
        std::borrow::Cow::Owned([COMMON, "\n", header, "\n// ---- ", body].concat())
    };
    #[cfg(target_arch = "wasm32")]
    let source = {
        let body = match name {
            "scene" => crate::wgsl::GI_SCENE,
            "cascades" => crate::wgsl::GI_CASCADES,
            "fluence" => crate::wgsl::GI_FLUENCE,
            _ => "",
        };
        std::borrow::Cow::Owned([COMMON, "\n", crate::wgsl::GI_HEADER, "\n", body].concat())
    };
    #[cfg(all(any(all(target_vendor = "apple", feature = "metal-backend", not(feature = "metal-wgsl-compiler"), not(feature = "wgsl-compiler")), all(target_os = "windows", not(feature = "wgsl-compiler")), all(any(target_os = "linux", target_os = "android"), not(feature = "wgsl-compiler"))), not(test)))]
    let source = std::borrow::Cow::Borrowed(match name {
        "scene" => crate::wgsl::GI_SCENE,
        "cascades" => crate::wgsl::GI_CASCADES,
        "fluence" => crate::wgsl::GI_FLUENCE,
        _ => "",
    });
    device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
        label: Some(label),
        source: rune_gpu::ShaderSource::Wgsl(source),
    })
}

pub(crate) mod bgl {
    pub fn uniform(binding: u32, vis: rune_gpu::ShaderStages) -> rune_gpu::BindGroupLayoutEntry {
        rune_gpu::BindGroupLayoutEntry {
            binding,
            visibility: vis,
            ty: rune_gpu::BindingType::Buffer { ty: rune_gpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
            count: None,
        }
    }
    pub fn storage(binding: u32, vis: rune_gpu::ShaderStages) -> rune_gpu::BindGroupLayoutEntry {
        rune_gpu::BindGroupLayoutEntry {
            binding,
            visibility: vis,
            ty: rune_gpu::BindingType::Buffer {
                ty: rune_gpu::BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }
    }
    pub fn tex(binding: u32, vis: rune_gpu::ShaderStages, kind: rune_gpu::TextureSampleType, dim: rune_gpu::TextureViewDimension) -> rune_gpu::BindGroupLayoutEntry {
        rune_gpu::BindGroupLayoutEntry {
            binding,
            visibility: vis,
            ty: rune_gpu::BindingType::Texture { sample_type: kind, view_dimension: dim, multisampled: false },
            count: None,
        }
    }
    pub fn f2(binding: u32, vis: rune_gpu::ShaderStages) -> rune_gpu::BindGroupLayoutEntry {
        tex(binding, vis, rune_gpu::TextureSampleType::Float { filterable: true }, rune_gpu::TextureViewDimension::D2)
    }
    pub fn f2a(binding: u32, vis: rune_gpu::ShaderStages) -> rune_gpu::BindGroupLayoutEntry {
        tex(binding, vis, rune_gpu::TextureSampleType::Float { filterable: true }, rune_gpu::TextureViewDimension::D2Array)
    }
    pub fn u2(binding: u32, vis: rune_gpu::ShaderStages) -> rune_gpu::BindGroupLayoutEntry {
        tex(binding, vis, rune_gpu::TextureSampleType::Uint, rune_gpu::TextureViewDimension::D2)
    }
    pub fn store(binding: u32, dim: rune_gpu::TextureViewDimension) -> rune_gpu::BindGroupLayoutEntry {
        rune_gpu::BindGroupLayoutEntry {
            binding,
            visibility: rune_gpu::ShaderStages::COMPUTE,
            ty: rune_gpu::BindingType::StorageTexture {
                access: rune_gpu::StorageTextureAccess::WriteOnly,
                format: rune_gpu::TextureFormat::Rgba16Float,
                view_dimension: dim,
            },
            count: None,
        }
    }
    pub fn sampler(binding: u32, vis: rune_gpu::ShaderStages) -> rune_gpu::BindGroupLayoutEntry {
        rune_gpu::BindGroupLayoutEntry {
            binding,
            visibility: vis,
            ty: rune_gpu::BindingType::Sampler(rune_gpu::SamplerBindingType::Filtering),
            count: None,
        }
    }
}

pub(crate) fn layout(device: &rune_gpu::Device, label: &str, entries: &[rune_gpu::BindGroupLayoutEntry]) -> rune_gpu::BindGroupLayout {
    device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor { label: Some(label), entries })
}

pub(crate) fn compute(device: &rune_gpu::Device, label: &str, m: &rune_gpu::ShaderModule, entry: &str, bgls: &[&rune_gpu::BindGroupLayout]) -> rune_gpu::ComputePipeline {
    let bgls: Vec<Option<&rune_gpu::BindGroupLayout>> = bgls.iter().map(|b| Some(*b)).collect();
    let pl = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor { label: Some(label), bind_group_layouts: &bgls, immediate_size: 0 });
    device.create_compute_pipeline(&rune_gpu::ComputePipelineDescriptor {
        label: Some(label),
        layout: Some(&pl),
        module: m,
        entry_point: Some(entry),
        compilation_options: Default::default(),
        cache: None,
    })
}

pub(crate) fn texture(device: &rune_gpu::Device, label: &str, w: u32, h: u32, layers: u32, format: rune_gpu::TextureFormat, usage: rune_gpu::TextureUsages) -> rune_gpu::Texture {
    device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some(label),
        size: rune_gpu::Extent3d { width: w.max(1), height: h.max(1), depth_or_array_layers: layers },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    })
}

pub(crate) fn bind<const N: usize>(device: &rune_gpu::Device, layout: &rune_gpu::BindGroupLayout, entries: [rune_gpu::BindingResource<'_>; N]) -> rune_gpu::BindGroup {
    let mut binding = 0;
    let entries = entries.map(|resource| {
        binding += 1;
        rune_gpu::BindGroupEntry { binding: binding - 1, resource }
    });
    device.create_bind_group(&rune_gpu::BindGroupDescriptor { label: None, layout, entries: &entries })
}

/// The last bind group made, reused while the resources it's keyed on stay the same.
pub(crate) struct BindCache<K>(Option<(K, rune_gpu::BindGroup)>);

impl<K: PartialEq> BindCache<K> {
    pub(crate) const fn new() -> Self {
        BindCache(None)
    }

    pub(crate) fn get(&mut self, key: K, make: impl FnOnce() -> rune_gpu::BindGroup) -> &rune_gpu::BindGroup {
        if self.0.as_ref().is_none_or(|(k, _)| *k != key) {
            self.0 = Some((key, make()));
        }
        &self.0.as_ref().expect("just set").1
    }

    pub(crate) fn clear(&mut self) {
        self.0 = None;
    }
}

pub(crate) fn tv(v: &rune_gpu::TextureView) -> rune_gpu::BindingResource<'_> {
    rune_gpu::BindingResource::TextureView(v)
}
