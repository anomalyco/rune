//! Small wgpu helpers shared by the light and glass renderers.

pub(crate) const COMMON: &str = include_str!("shaders/common.wgsl");

pub(crate) fn module(device: &wgpu::Device, label: &str, src: &str) -> wgpu::ShaderModule {
    crate::metal::register_builtin_library();
    device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(label),
        // `concat` sizes the buffer once; `format!` of only arguments starts at zero capacity and
        // regrows through the whole shader text.
        source: wgpu::ShaderSource::Wgsl([COMMON, "\n", src].concat().into()),
    })
}

/// `gi.wgsl`'s shared header and its `// ---- <name>` section.
fn gi_parts(name: &str) -> (&'static str, &'static str) {
    let src: &'static str = include_str!("shaders/gi.wgsl");
    let mut parts = src.split("// ---- ");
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
pub(crate) fn gi_module(device: &wgpu::Device, label: &str, name: &str) -> wgpu::ShaderModule {
    crate::metal::register_builtin_library();
    let (header, body) = gi_parts(name);
    device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(label),
        source: wgpu::ShaderSource::Wgsl([COMMON, "\n", header, "\n// ---- ", body].concat().into()),
    })
}

pub(crate) mod bgl {
    pub fn uniform(binding: u32, vis: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
        wgpu::BindGroupLayoutEntry {
            binding,
            visibility: vis,
            ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
            count: None,
        }
    }
    pub fn storage(binding: u32, vis: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
        wgpu::BindGroupLayoutEntry {
            binding,
            visibility: vis,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }
    }
    pub fn tex(binding: u32, vis: wgpu::ShaderStages, kind: wgpu::TextureSampleType, dim: wgpu::TextureViewDimension) -> wgpu::BindGroupLayoutEntry {
        wgpu::BindGroupLayoutEntry {
            binding,
            visibility: vis,
            ty: wgpu::BindingType::Texture { sample_type: kind, view_dimension: dim, multisampled: false },
            count: None,
        }
    }
    pub fn f2(binding: u32, vis: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
        tex(binding, vis, wgpu::TextureSampleType::Float { filterable: true }, wgpu::TextureViewDimension::D2)
    }
    pub fn f2a(binding: u32, vis: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
        tex(binding, vis, wgpu::TextureSampleType::Float { filterable: true }, wgpu::TextureViewDimension::D2Array)
    }
    pub fn u2(binding: u32, vis: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
        tex(binding, vis, wgpu::TextureSampleType::Uint, wgpu::TextureViewDimension::D2)
    }
    pub fn store(binding: u32, dim: wgpu::TextureViewDimension) -> wgpu::BindGroupLayoutEntry {
        wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::StorageTexture {
                access: wgpu::StorageTextureAccess::WriteOnly,
                format: wgpu::TextureFormat::Rgba16Float,
                view_dimension: dim,
            },
            count: None,
        }
    }
    pub fn sampler(binding: u32, vis: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
        wgpu::BindGroupLayoutEntry {
            binding,
            visibility: vis,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        }
    }
}

pub(crate) fn layout(device: &wgpu::Device, label: &str, entries: &[wgpu::BindGroupLayoutEntry]) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some(label), entries })
}

pub(crate) fn compute(device: &wgpu::Device, label: &str, m: &wgpu::ShaderModule, entry: &str, bgls: &[&wgpu::BindGroupLayout]) -> wgpu::ComputePipeline {
    let bgls: Vec<Option<&wgpu::BindGroupLayout>> = bgls.iter().map(|b| Some(*b)).collect();
    let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some(label), bind_group_layouts: &bgls, immediate_size: 0 });
    device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some(label),
        layout: Some(&pl),
        module: m,
        entry_point: Some(entry),
        compilation_options: Default::default(),
        cache: None,
    })
}

pub(crate) fn texture(device: &wgpu::Device, label: &str, w: u32, h: u32, layers: u32, format: wgpu::TextureFormat, usage: wgpu::TextureUsages) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d { width: w.max(1), height: h.max(1), depth_or_array_layers: layers },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    })
}

pub(crate) fn bind<const N: usize>(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, entries: [wgpu::BindingResource<'_>; N]) -> wgpu::BindGroup {
    let mut binding = 0;
    let entries = entries.map(|resource| {
        binding += 1;
        wgpu::BindGroupEntry { binding: binding - 1, resource }
    });
    device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout, entries: &entries })
}

/// The last bind group made, reused while the resources it's keyed on stay the same.
pub(crate) struct BindCache<K>(Option<(K, wgpu::BindGroup)>);

impl<K: PartialEq> BindCache<K> {
    pub(crate) const fn new() -> Self {
        BindCache(None)
    }

    pub(crate) fn get(&mut self, key: K, make: impl FnOnce() -> wgpu::BindGroup) -> &wgpu::BindGroup {
        if self.0.as_ref().is_none_or(|(k, _)| *k != key) {
            self.0 = Some((key, make()));
        }
        &self.0.as_ref().expect("just set").1
    }

    pub(crate) fn clear(&mut self) {
        self.0 = None;
    }
}

pub(crate) fn tv(v: &wgpu::TextureView) -> wgpu::BindingResource<'_> {
    wgpu::BindingResource::TextureView(v)
}
