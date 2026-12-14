#![allow(unsafe_code)]

#[cfg(feature = "metal-wgsl-compiler")]
use std::sync::atomic::Ordering;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol};
use objc2::{ClassType, Message, define_class, msg_send};
use objc2_foundation::NSString;

#[cfg(feature = "metal-wgsl-compiler")]
use super::cache::PipelineCache;
use super::instance;

fn device() -> Option<(wgpu::Device, wgpu::Queue)> {
    let adapter = rune_core::task::block_on(instance().request_adapter(&Default::default())).unwrap();
    if !adapter.features().contains(wgpu::Features::PIPELINE_CACHE) {
        return None;
    }
    let desc = wgpu::DeviceDescriptor { required_features: wgpu::Features::PIPELINE_CACHE, ..Default::default() };
    Some(rune_core::task::block_on(adapter.request_device(&desc)).unwrap())
}

fn cache(device: &wgpu::Device, data: Option<&[u8]>) -> wgpu::PipelineCache {
    // SAFETY: the backend checks the data's header and Metal checks the archive.
    unsafe { device.create_pipeline_cache(&wgpu::PipelineCacheDescriptor { label: None, data, fallback: true }) }
}

#[cfg(feature = "metal-wgsl-compiler")]
fn misses(cache: &wgpu::PipelineCache) -> u64 {
    cache.as_custom::<PipelineCache>().unwrap().misses.load(Ordering::Relaxed)
}

#[cfg(feature = "metal-wgsl-compiler")]
const SHADERS: &str = r#"
@group(0) @binding(0) var<storage, read_write> v: array<u32>;
@compute @workgroup_size(4)
fn bump(@builtin(global_invocation_id) id: vec3<u32>) { v[id.x] = v[id.x] * 3u + 1u; }

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32(i & 1u), f32(i >> 1u)) * 4.0 - 1.0;
    return vec4<f32>(p, 0.0, 1.0);
}
@fragment
fn fs() -> @location(0) vec4<f32> { return vec4<f32>(0.25, 0.5, 0.75, 1.0); }
"#;

/// Makes a compute and a render pipeline with `cache` and runs both: what the dispatch wrote and
/// the pixel the draw filled.
#[cfg(feature = "metal-wgsl-compiler")]
fn run(device: &wgpu::Device, queue: &wgpu::Queue, cache: Option<&wgpu::PipelineCache>) -> (Vec<u32>, Vec<u8>) {
    use wgpu::BufferUsages as B;
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("cached"), source: wgpu::ShaderSource::Wgsl(SHADERS.into()) });
    let compute = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("bump"), layout: None, module: &module, entry_point: Some("bump"), compilation_options: Default::default(), cache,
    });
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let render = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("fill"), layout: None,
        vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
        fragment: Some(wgpu::FragmentState { module: &module, entry_point: Some("fs"), compilation_options: Default::default(),
            targets: &[Some(format.into())] }),
        primitive: Default::default(), depth_stencil: None, multisample: Default::default(), multiview_mask: None, cache,
    });
    let values = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: 16, usage: B::STORAGE | B::COPY_DST | B::COPY_SRC, mapped_at_creation: false });
    queue.write_buffer(&values, 0, bytemuck::cast_slice(&[1u32, 2, 3, 4]));
    let group = device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout: &compute.get_bind_group_layout(0),
        entries: &[wgpu::BindGroupEntry { binding: 0, resource: values.as_entire_binding() }] });
    let target = device.create_texture(&wgpu::TextureDescriptor { label: None, size: wgpu::Extent3d { width: 64, height: 1, depth_or_array_layers: 1 },
        mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC, view_formats: &[] });
    let view = target.create_view(&Default::default());
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_compute_pass(&Default::default());
        pass.set_pipeline(&compute);
        pass.set_bind_group(0, &group, &[]);
        pass.dispatch_workgroups(1, 1, 1);
    }
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &view, resolve_target: None, depth_slice: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store } })],
            ..Default::default()
        });
        pass.set_pipeline(&render);
        pass.draw(0..3, 0..1);
    }
    let (out, pixels) = (device.create_buffer(&wgpu::BufferDescriptor { label: None, size: 16, usage: B::COPY_DST | B::MAP_READ, mapped_at_creation: false }),
        device.create_buffer(&wgpu::BufferDescriptor { label: None, size: 256, usage: B::COPY_DST | B::MAP_READ, mapped_at_creation: false }));
    encoder.copy_buffer_to_buffer(&values, 0, &out, 0, 16);
    encoder.copy_texture_to_buffer(target.as_image_copy(), wgpu::TexelCopyBufferInfo { buffer: &pixels,
        layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: None } }, target.size());
    queue.submit([encoder.finish()]);
    let read = |b: &wgpu::Buffer| {
        b.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        b.slice(..).get_mapped_range().unwrap().to_vec()
    };
    (bytemuck::pod_collect_to_vec(&read(&out)), read(&pixels)[..4].to_vec())
}

#[cfg(feature = "metal-wgsl-compiler")]
const WANT: ([u32; 4], [u8; 4]) = ([4, 7, 10, 13], [64, 128, 191, 255]);

#[cfg(feature = "metal-wgsl-compiler")]
#[test]
fn a_saved_cache_makes_working_pipelines_without_compiling_them() {
    let Some((device, queue)) = device() else { return };
    let first = cache(&device, None);
    assert_eq!(run(&device, &queue, Some(&first)), (WANT.0.to_vec(), WANT.1.to_vec()));
    assert_eq!(misses(&first), 2, "an empty cache compiles both pipelines into its archive");
    let data = first.get_data().expect("the archive serializes");
    // As on a later launch: another device, from the saved bytes.
    let Some((device, queue)) = self::device() else { return };
    let again = cache(&device, Some(&data));
    assert_eq!(run(&device, &queue, Some(&again)), (WANT.0.to_vec(), WANT.1.to_vec()));
    assert_eq!(misses(&again), 0, "both pipelines came from the archive");
    assert_eq!(again.get_data().as_deref(), Some(&data[..]), "nothing new to save");
}

#[cfg(feature = "metal-wgsl-compiler")]
#[test]
fn stale_or_foreign_data_recompiles_instead_of_failing() {
    let Some((device, queue)) = device() else { return };
    let good = cache(&device, None);
    run(&device, &queue, Some(&good));
    let good = good.get_data().unwrap();
    let mut other_gpu = good.clone();
    other_gpu[8] ^= 0xff;
    let mut broken_archive = good.clone();
    let end = broken_archive.len();
    broken_archive.truncate(40 + (end - 40) / 2);
    for data in [b"not a cache".to_vec(), Vec::new(), other_gpu, broken_archive] {
        let stale = cache(&device, Some(&data));
        assert_eq!(run(&device, &queue, Some(&stale)), (WANT.0.to_vec(), WANT.1.to_vec()));
        assert_eq!(misses(&stale), 2);
        let fresh = stale.get_data().expect("a fresh archive to save");
        assert_eq!(fresh[..40], good[..40], "for this GPU and OS build");
    }
}

#[cfg(feature = "metal-wgsl-compiler")]
#[test]
fn threads_share_one_cache() {
    let Some((device, queue)) = device() else { return };
    let shared = cache(&device, None);
    std::thread::scope(|s| {
        for _ in 0..4 { s.spawn(|| assert_eq!(run(&device, &queue, Some(&shared)).0, WANT.0)); }
        for _ in 0..2 {
            s.spawn(|| {
                if let Some(snapshot) = shared.get_data() {
                    assert!(snapshot.starts_with(b"RUNEMPC1"));
                }
            });
        }
    });
    let data = shared.get_data().unwrap();
    let again = cache(&device, Some(&data));
    run(&device, &queue, Some(&again));
    assert_eq!(misses(&again), 0);
}

#[cfg(all(feature = "metal-wgsl-compiler", feature = "wgpu-metal-fallback"))]
#[test]
fn wgpus_metal_backend_has_no_pipeline_cache() {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::METAL;
    let adapter = rune_core::task::block_on(wgpu::Instance::new(descriptor).request_adapter(&Default::default())).unwrap();
    assert!(!adapter.features().contains(wgpu::Features::PIPELINE_CACHE), "apps check the feature, so this backend runs without one");
    let (device, queue) = rune_core::task::block_on(adapter.request_device(&Default::default())).unwrap();
    assert_eq!(run(&device, &queue, None).0, WANT.0);
}

/// Data the cache can't use is a validation error when the caller asks for no fallback, as
/// wgpu has it; with a fallback it starts an empty cache quietly.
#[test]
fn unusable_data_without_a_fallback_is_a_validation_error() {
    let Some((device, _queue)) = device() else { return };
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    // SAFETY: the backend checks the data's header and Metal checks the archive.
    let _cache = unsafe { device.create_pipeline_cache(&wgpu::PipelineCacheDescriptor { label: Some("stale"), data: Some(b"not a cache"), fallback: false }) };
    assert!(matches!(rune_core::task::block_on(scope.pop()), Some(wgpu::Error::Validation { .. })), "refused without a fallback");
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let _cache = cache(&device, Some(b"not a cache"));
    assert!(rune_core::task::block_on(scope.pop()).is_none(), "quietly empty with one");
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "RuneGpuTestNoBinaryArchiveDevice"]
    struct NoBinaryArchiveDevice;

    unsafe impl NSObjectProtocol for NoBinaryArchiveDevice {}
);

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "RuneGpuTestLegacyBinaryArchiveDevice"]
    struct LegacyBinaryArchiveDevice;

    unsafe impl NSObjectProtocol for LegacyBinaryArchiveDevice {}

    impl LegacyBinaryArchiveDevice {
        #[unsafe(method(newBinaryArchiveWithDescriptor:error:))]
        fn new_binary_archive(
            &self,
            _desc: *const AnyObject,
            _err: *mut *mut AnyObject,
        ) -> *mut AnyObject {
            std::ptr::null_mut()
        }
    }
);

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "RuneGpuTestNilArchitectureDevice"]
    struct NilArchitectureDevice;

    unsafe impl NSObjectProtocol for NilArchitectureDevice {}

    impl NilArchitectureDevice {
        #[unsafe(method(newBinaryArchiveWithDescriptor:error:))]
        fn new_binary_archive(
            &self,
            _desc: *const AnyObject,
            _err: *mut *mut AnyObject,
        ) -> *mut AnyObject {
            std::ptr::null_mut()
        }

        #[unsafe(method_id(architecture))]
        fn architecture(&self) -> Option<Retained<NSObject>> {
            None
        }
    }
);

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "RuneGpuTestNoNameArchitectureDevice"]
    struct NoNameArchitectureDevice;

    unsafe impl NSObjectProtocol for NoNameArchitectureDevice {}

    impl NoNameArchitectureDevice {
        #[unsafe(method(newBinaryArchiveWithDescriptor:error:))]
        fn new_binary_archive(
            &self,
            _desc: *const AnyObject,
            _err: *mut *mut AnyObject,
        ) -> *mut AnyObject {
            std::ptr::null_mut()
        }

        #[unsafe(method_id(architecture))]
        fn architecture(&self) -> Option<Retained<NSObject>> {
            Some(Retained::into_super(self.retain()))
        }
    }
);

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "RuneGpuTestNilNameArchitecture"]
    struct NilNameArchitecture;

    unsafe impl NSObjectProtocol for NilNameArchitecture {}

    impl NilNameArchitecture {
        #[unsafe(method_id(name))]
        fn name(&self) -> Option<Retained<NSString>> {
            None
        }
    }
);

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "RuneGpuTestEmptyNameArchitecture"]
    struct EmptyNameArchitecture;

    unsafe impl NSObjectProtocol for EmptyNameArchitecture {}

    impl EmptyNameArchitecture {
        #[unsafe(method_id(name))]
        fn name(&self) -> Option<Retained<NSString>> {
            Some(NSString::from_str(""))
        }
    }
);

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "RuneGpuTestValidNameArchitecture"]
    struct ValidNameArchitecture;

    unsafe impl NSObjectProtocol for ValidNameArchitecture {}

    impl ValidNameArchitecture {
        #[unsafe(method_id(name))]
        fn name(&self) -> Option<Retained<NSString>> {
            Some(NSString::from_str("applegpu_g15s"))
        }
    }
);

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "RuneGpuTestNilNameArchitectureDevice"]
    struct NilNameArchitectureDevice;

    unsafe impl NSObjectProtocol for NilNameArchitectureDevice {}

    impl NilNameArchitectureDevice {
        #[unsafe(method(newBinaryArchiveWithDescriptor:error:))]
        fn new_binary_archive(
            &self,
            _desc: *const AnyObject,
            _err: *mut *mut AnyObject,
        ) -> *mut AnyObject {
            std::ptr::null_mut()
        }

        #[unsafe(method_id(architecture))]
        fn architecture(&self) -> Option<Retained<NSObject>> {
            // SAFETY: `NilNameArchitecture` inherits `NSObject`'s `+new`.
            let arch: Retained<NSObject> = unsafe { msg_send![NilNameArchitecture::class(), new] };
            Some(arch)
        }
    }
);

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "RuneGpuTestEmptyNameArchitectureDevice"]
    struct EmptyNameArchitectureDevice;

    unsafe impl NSObjectProtocol for EmptyNameArchitectureDevice {}

    impl EmptyNameArchitectureDevice {
        #[unsafe(method(newBinaryArchiveWithDescriptor:error:))]
        fn new_binary_archive(
            &self,
            _desc: *const AnyObject,
            _err: *mut *mut AnyObject,
        ) -> *mut AnyObject {
            std::ptr::null_mut()
        }

        #[unsafe(method_id(architecture))]
        fn architecture(&self) -> Option<Retained<NSObject>> {
            // SAFETY: `EmptyNameArchitecture` inherits `NSObject`'s `+new`.
            let arch: Retained<NSObject> =
                unsafe { msg_send![EmptyNameArchitecture::class(), new] };
            Some(arch)
        }
    }
);

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "RuneGpuTestValidArchitectureDevice"]
    struct ValidArchitectureDevice;

    unsafe impl NSObjectProtocol for ValidArchitectureDevice {}

    impl ValidArchitectureDevice {
        #[unsafe(method(newBinaryArchiveWithDescriptor:error:))]
        fn new_binary_archive(
            &self,
            _desc: *const AnyObject,
            _err: *mut *mut AnyObject,
        ) -> *mut AnyObject {
            std::ptr::null_mut()
        }

        #[unsafe(method_id(architecture))]
        fn architecture(&self) -> Option<Retained<NSObject>> {
            // SAFETY: `ValidNameArchitecture` inherits `NSObject`'s `+new`.
            let arch: Retained<NSObject> =
                unsafe { msg_send![ValidNameArchitecture::class(), new] };
            Some(arch)
        }
    }
);

#[test]
fn binary_archive_probe_guards_missing_selector_and_nil_architecture() {
    // SAFETY: Each test class inherits `NSObject`'s `+new` and returns a newly allocated instance.
    let (no_archive, legacy, nil_arch, no_name_arch, nil_name_arch, empty_name_arch, valid_arch): (
        Retained<AnyObject>,
        Retained<AnyObject>,
        Retained<AnyObject>,
        Retained<AnyObject>,
        Retained<AnyObject>,
        Retained<AnyObject>,
        Retained<AnyObject>,
    ) = unsafe {
        (
            msg_send![NoBinaryArchiveDevice::class(), new],
            msg_send![LegacyBinaryArchiveDevice::class(), new],
            msg_send![NilArchitectureDevice::class(), new],
            msg_send![NoNameArchitectureDevice::class(), new],
            msg_send![NilNameArchitectureDevice::class(), new],
            msg_send![EmptyNameArchitectureDevice::class(), new],
            msg_send![ValidArchitectureDevice::class(), new],
        )
    };
    assert_eq!(super::device::probe_binary_archive_obj(&no_archive), Some(false));
    if objc2::available!(macos = 11.0, ios = 14.0, tvos = 14.0, visionos = 1.0) {
        if objc2::available!(macos = 13.0, ios = 16.0, tvos = 16.0, visionos = 1.0) {
            // Fail closed on macOS 13+ / iOS 16+ when `architecture` or its non-empty `name` is absent.
            assert_eq!(super::device::probe_binary_archive_obj(&legacy), Some(false));
            assert_eq!(super::device::probe_binary_archive_obj(&nil_arch), Some(false));
            assert_eq!(super::device::probe_binary_archive_obj(&no_name_arch), Some(false));
            assert_eq!(super::device::probe_binary_archive_obj(&nil_name_arch), Some(false));
            assert_eq!(super::device::probe_binary_archive_obj(&empty_name_arch), Some(false));
            assert_eq!(super::device::probe_binary_archive_obj(&valid_arch), Some(true));
        } else {
            assert_eq!(super::device::probe_binary_archive_obj(&legacy), Some(true));
            assert_eq!(super::device::probe_binary_archive_obj(&nil_arch), Some(true));
            assert_eq!(super::device::probe_binary_archive_obj(&no_name_arch), Some(true));
            assert_eq!(super::device::probe_binary_archive_obj(&nil_name_arch), Some(true));
            assert_eq!(super::device::probe_binary_archive_obj(&empty_name_arch), Some(true));
            assert_eq!(super::device::probe_binary_archive_obj(&valid_arch), Some(true));
        }
    } else {
        assert_eq!(super::device::probe_binary_archive_obj(&legacy), Some(false));
        assert_eq!(super::device::probe_binary_archive_obj(&nil_arch), Some(false));
        assert_eq!(super::device::probe_binary_archive_obj(&no_name_arch), Some(false));
        assert_eq!(super::device::probe_binary_archive_obj(&nil_name_arch), Some(false));
        assert_eq!(super::device::probe_binary_archive_obj(&empty_name_arch), Some(false));
        assert_eq!(super::device::probe_binary_archive_obj(&valid_arch), Some(false));
    }
}
