//! Deterministic unit and WARP GPU tests for DX12 pipeline layouts, bind groups,
//! render PSO validation, pass immediates, and sampler anisotropy clamping/dedup.

use std::num::NonZeroU32;

use crate::dx12::command::pass_state::{Dx12GraphicsPassState, MAX_VERTEX_BUFFERS, PassBindState};
use crate::dx12::{
    DescriptorHeaps, Dx12Buffer, Dx12ComputePassDescriptor, Dx12Device, Dx12Error, Dx12Instance,
    Dx12Queue, Dx12RenderPassColorAttachment, Dx12RenderPassDescriptor, map_filter,
};
use crate::types::{
    BindGroupLayoutEntry, BindingType, BufferBindingType, BufferDescriptor, BufferUsages, Color,
    ColorTargetState, ColorWrites, CommandEncoderDescriptor, CompareFunction, DepthBiasState,
    DepthStencilState, DeviceDescriptor, Error, ErrorFilter, Extent3d, FilterMode, InstanceFlags,
    LoadOp, MapMode, MipmapFilterMode, MultisampleState, Operations, PollType, PrimitiveState,
    SamplerBindingType, SamplerDescriptor, ShaderStages, StencilState, StoreOp, TextureDescriptor,
    TextureDimension, TextureFormat, TextureUsages, TextureViewDescriptor, VertexAttribute,
    VertexBufferLayout, VertexFormat, VertexStepMode,
};
use crate::win_com::d3d12::{
    D3D12_FILTER, D3D12_FILTER_ANISOTROPIC, D3D12_FILTER_COMPARISON_ANISOTROPIC,
};

use super::bind_group::storage_num_elements;
use super::{
    Dx12BindGroupDescriptor, Dx12BindGroupEntry, Dx12BindGroupLayout, Dx12BindingResource,
    Dx12BufferBinding, Dx12ComputePipelineDescriptor, Dx12FragmentState,
    Dx12PipelineLayoutDescriptor, Dx12RenderPipelineDescriptor, Dx12VertexState, MAX_BIND_GROUPS,
    checked_root_signature_dwords,
};

fn assert_invalid<T>(res: Result<T, Dx12Error>, ctx: &str) {
    match res {
        Err(Dx12Error::InvalidArgument(_)) => {}
        Err(other) => panic!("{ctx}: expected InvalidArgument, got {other:?}"),
        Ok(_) => panic!("{ctx}: expected InvalidArgument, got Ok"),
    }
}

fn open_warp() -> (Dx12Instance, Dx12Device, Dx12Queue) {
    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let adapter = instance.request_warp_adapter().expect("select WARP adapter");
    let (device, queue) = adapter
        .request_device(&DeviceDescriptor {
            label: Some("dx12_pipeline_tests_warp"),
            ..Default::default()
        })
        .expect("create WARP D3D12 device");
    (instance, device, queue)
}

fn readback_bytes(device: &Dx12Device, rb: &Dx12Buffer, len: u64) -> Vec<u8> {
    rb.map_async(MapMode::Read, 0..len, |r| {
        assert!(r.is_ok(), "readback map_async must succeed");
    });
    device.poll(PollType::Poll).expect("poll readback map");
    let data = rb.get_mapped_range(0..len).expect("get_mapped_range").to_vec();
    rb.unmap().expect("unmap readback");
    data
}

fn buf_entry(
    binding: u32,
    ty: BufferBindingType,
    has_dynamic_offset: bool,
    count: Option<u32>,
) -> BindGroupLayoutEntry {
    BindGroupLayoutEntry {
        binding,
        visibility: ShaderStages::COMPUTE,
        ty: BindingType::Buffer { ty, has_dynamic_offset, min_binding_size: None },
        count: count.map(|n| NonZeroU32::new(n).expect("non-zero binding count")),
    }
}

fn sampler_entry(binding: u32) -> BindGroupLayoutEntry {
    BindGroupLayoutEntry {
        binding,
        visibility: ShaderStages::FRAGMENT,
        ty: BindingType::Sampler(SamplerBindingType::Filtering),
        count: None,
    }
}

fn bind_buf(
    device: &Dx12Device,
    layout: &Dx12BindGroupLayout,
    buffer: &Dx12Buffer,
    offset: u64,
    size: Option<u64>,
) -> Result<super::Dx12BindGroup, Dx12Error> {
    device.create_bind_group(&Dx12BindGroupDescriptor {
        label: None,
        layout,
        entries: &[Dx12BindGroupEntry {
            binding: 0,
            resource: Dx12BindingResource::Buffer(Dx12BufferBinding { buffer, offset, size }),
        }],
    })
}

fn expected_standard_filter(
    min: FilterMode,
    mag: FilterMode,
    mip: MipmapFilterMode,
    compare: bool,
) -> D3D12_FILTER {
    let min_bit = if min == FilterMode::Linear { 1 << 4 } else { 0 };
    let mag_bit = if mag == FilterMode::Linear { 1 << 2 } else { 0 };
    let mip_bit = if mip == MipmapFilterMode::Linear { 1 } else { 0 };
    let cmp_bit = if compare { 1 << 7 } else { 0 };
    D3D12_FILTER(min_bit | mag_bit | mip_bit | cmp_bit)
}

#[test]
fn storage_num_elements_handles_dynamic_range_tail_clamp_and_overflow() {
    assert_eq!(storage_num_elements(0, 64, 256, 256, false).unwrap(), 16);
    assert_eq!(storage_num_elements(16, 32, 256, 256, false).unwrap(), 8);
    assert_eq!(storage_num_elements(0, 16, 256, 256, true).unwrap(), 64);
    assert_eq!(storage_num_elements(16, 16, 256, 256, true).unwrap(), 60);

    // Dynamic storage with an unaligned trailing byte rounds up only when `aligned_size` covers it.
    assert_eq!(storage_num_elements(4, 16, 130, 130, true).unwrap(), 31);
    assert_eq!(storage_num_elements(4, 16, 130, 256, true).unwrap(), 32);

    assert_invalid(storage_num_elements(0, 3, 256, 256, false), "static < 4 bytes");
    assert_invalid(storage_num_elements(254, 4, 256, 256, true), "dynamic < 4 bytes");
    assert_invalid(storage_num_elements(4, 4, 6, 4, true), "dynamic capped to zero");

    let max_bytes = u64::from(u32::MAX) * 4;
    assert_eq!(storage_num_elements(0, 4, max_bytes, max_bytes, true).unwrap(), u32::MAX);
    assert_invalid(storage_num_elements(0, 4, max_bytes + 4, max_bytes + 4, true), "u32 overflow");
    assert_invalid(storage_num_elements(0, 4, max_bytes + 1, max_bytes + 256, true), "tail overflow");
}

#[test]
fn checked_root_signature_dwords_counts_and_rejects_limits() {
    let empty_pl = Dx12PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[],
        immediate_size: 0,
    };
    assert_eq!(checked_root_signature_dwords(&empty_pl).unwrap(), 3);

    // 4 empty/None slots stay within MAX_BIND_GROUPS; 5 is rejected.
    let four_none = [None; MAX_BIND_GROUPS];
    let five_none = [None; MAX_BIND_GROUPS + 1];
    assert_eq!(
        checked_root_signature_dwords(&Dx12PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &four_none,
            immediate_size: 0,
        })
        .unwrap(),
        3
    );
    assert_invalid(
        checked_root_signature_dwords(&Dx12PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &five_none,
            immediate_size: 0,
        }),
        "5 bind group layouts",
    );

    // Immediates alignment and 64-DWORD cap (including 3-DWORD SpecialConstants).
    for bad in [1, 2, 3, 6] {
        assert_invalid(
            checked_root_signature_dwords(&Dx12PipelineLayoutDescriptor {
                label: None,
                bind_group_layouts: &[],
                immediate_size: bad,
            }),
            "misaligned immediate_size",
        );
    }
    assert_eq!(
        checked_root_signature_dwords(&Dx12PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[],
            immediate_size: 61 * 4,
        })
        .unwrap(),
        64
    );
    assert_invalid(
        checked_root_signature_dwords(&Dx12PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[],
            immediate_size: 62 * 4,
        }),
        "immediate_size exceeds 64 DWORDs with SpecialConstants",
    );

    // Dynamic-UBO-only group adds no descriptor table; 30 * 2 + 3 = 63, 31 * 2 + 3 = 65.
    let ubo_30 = Dx12BindGroupLayout::new(
        None,
        &[buf_entry(0, BufferBindingType::Uniform, true, Some(30))],
    );
    let ubo_31 = Dx12BindGroupLayout::new(
        None,
        &[buf_entry(0, BufferBindingType::Uniform, true, Some(31))],
    );
    assert_eq!(
        checked_root_signature_dwords(&Dx12PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&ubo_30)],
            immediate_size: 0,
        })
        .unwrap(),
        63
    );
    assert_invalid(
        checked_root_signature_dwords(&Dx12PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&ubo_31)],
            immediate_size: 0,
        }),
        "31 dynamic UBOs",
    );

    // Overflowing array counts are rejected before parameter allocation.
    let ubo_max = Dx12BindGroupLayout::new(
        None,
        &[buf_entry(0, BufferBindingType::Uniform, true, Some(u32::MAX))],
    );
    let storage_max = Dx12BindGroupLayout::new(
        None,
        &[buf_entry(0, BufferBindingType::Storage { read_only: true }, true, Some(u32::MAX))],
    );
    assert_invalid(
        checked_root_signature_dwords(&Dx12PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&ubo_max)],
            immediate_size: 0,
        }),
        "dynamic UBO count overflow",
    );
    assert_invalid(
        checked_root_signature_dwords(&Dx12PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&storage_max)],
            immediate_size: 0,
        }),
        "dynamic storage count overflow",
    );

    // Oversized sampler and static register-cursor counts reject overflow before emission.
    let sampler_n = |binding, n| BindGroupLayoutEntry {
        count: Some(NonZeroU32::new(n).expect("non-zero")),
        ..sampler_entry(binding)
    };
    let ext_n = |binding, n| BindGroupLayoutEntry {
        binding,
        visibility: ShaderStages::FRAGMENT,
        ty: BindingType::ExternalTexture,
        count: Some(NonZeroU32::new(n).expect("non-zero")),
    };
    let check_cursor_overflow = |entries: &[BindGroupLayoutEntry], immediate_size, label| {
        let bgl = Dx12BindGroupLayout::new(None, entries);
        assert_invalid(
            checked_root_signature_dwords(&Dx12PipelineLayoutDescriptor {
                label: None,
                bind_group_layouts: &[Some(&bgl)],
                immediate_size,
            }),
            label,
        );
    };
    let (u, sr, sw) = (
        BufferBindingType::Uniform,
        BufferBindingType::Storage { read_only: true },
        BufferBindingType::Storage { read_only: false },
    );
    check_cursor_overflow(&[sampler_n(0, u32::MAX), sampler_entry(1)], 0, "sampler overflow");
    check_cursor_overflow(&[ext_n(0, u32::MAX / 2 + 1)], 0, "ext SRV overflow");
    check_cursor_overflow(&[buf_entry(0, u, false, Some(u32::MAX)), ext_n(1, 1)], 0, "ext CBV overflow");
    check_cursor_overflow(&[buf_entry(0, u, false, Some(u32::MAX))], 4, "static CBV overflow");
    check_cursor_overflow(&[buf_entry(0, sr, false, Some(u32::MAX)), buf_entry(1, sr, false, None)], 0, "static SRV overflow");
    check_cursor_overflow(&[buf_entry(0, sw, false, Some(u32::MAX)), buf_entry(1, sw, false, None)], 0, "static UAV overflow");
    check_cursor_overflow(&[buf_entry(0, sr, false, Some(u32::MAX)), sampler_entry(1)], 0, "sampler index SRV overflow");
    check_cursor_overflow(&[buf_entry(0, u, false, Some(u32::MAX)), buf_entry(1, u, true, None)], 0, "dyn UBO CBV overflow");
    check_cursor_overflow(&[buf_entry(0, u, false, Some(u32::MAX)), buf_entry(1, sr, true, None)], 0, "dyn storage CBV overflow");

    // Combined: 50 imm + 1 view table + 2*2 dyn UBO + 3 dyn storage + 1 sampler heap + 3 special = 62.
    let mixed = Dx12BindGroupLayout::new(
        None,
        &[
            buf_entry(0, BufferBindingType::Uniform, true, Some(2)),
            buf_entry(1, BufferBindingType::Storage { read_only: false }, true, Some(3)),
            sampler_entry(2),
            BindGroupLayoutEntry {
                binding: 3,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::ExternalTexture,
                count: None,
            },
        ],
    );
    assert_eq!(
        checked_root_signature_dwords(&Dx12PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&mixed)],
            immediate_size: 50 * 4,
        })
        .unwrap(),
        62
    );
    assert_eq!(
        checked_root_signature_dwords(&Dx12PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&mixed)],
            immediate_size: 52 * 4,
        })
        .unwrap(),
        64
    );
    assert_invalid(
        checked_root_signature_dwords(&Dx12PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&mixed)],
            immediate_size: 53 * 4,
        }),
        "mixed layout exceeds 64 DWORDs",
    );
}

#[test]
fn try_set_immediates_validates_alignment_and_bounds() {
    let mut compute = PassBindState::<(), ()>::new();
    let mut graphics = Dx12GraphicsPassState::new();

    for (off, data) in [(0u32, &[1u8, 2, 3, 4][..]), (252, &[5, 6, 7, 8]), (0, &[]), (256, &[])] {
        compute.try_set_immediates(off, data).expect("valid compute immediates");
        graphics.try_set_immediates(off, data).expect("valid graphics immediates");
    }

    let invalid_cases: &[(u32, &[u8], &str)] = &[
        (1, &[0; 4], "offset 1"),
        (2, &[0; 4], "offset 2"),
        (2, &[], "misaligned empty"),
        (0, &[0; 1], "len 1"),
        (0, &[0; 2], "len 2"),
        (0, &[0; 6], "len 6"),
        (256, &[0; 4], "past end by 4"),
        (252, &[0; 8], "straddles end"),
        (260, &[], "empty past end"),
        (u32::MAX - 3, &[0; 8], "u32 wrap overflow"),
    ];
    for &(off, data, label) in invalid_cases {
        assert_invalid(compute.try_set_immediates(off, data), label);
        assert_invalid(graphics.try_set_immediates(off, data), label);
    }
}

#[test]
fn sampler_anisotropy_clamping_and_filter_mode() {
    let trilinear = SamplerDescriptor {
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        mipmap_filter: MipmapFilterMode::Linear,
        ..Default::default()
    };
    let expected_tri =
        expected_standard_filter(FilterMode::Linear, FilterMode::Linear, MipmapFilterMode::Linear, false);

    for (req, expected_filter, expected_max) in [
        (0u16, expected_tri, 1u32),
        (1, expected_tri, 1),
        (2, D3D12_FILTER_ANISOTROPIC, 2),
        (8, D3D12_FILTER_ANISOTROPIC, 8),
        (16, D3D12_FILTER_ANISOTROPIC, 16),
        (32, D3D12_FILTER_ANISOTROPIC, 16),
        (u16::MAX, D3D12_FILTER_ANISOTROPIC, 16),
    ] {
        let desc = SamplerDescriptor { anisotropy_clamp: req, ..trilinear.clone() };
        let built = DescriptorHeaps::build_sampler_desc(&desc);
        assert_eq!(built.Filter, expected_filter, "trilinear filter for aniso={req}");
        assert_eq!(built.MaxAnisotropy, expected_max, "trilinear MaxAnisotropy for aniso={req}");
        assert_eq!(
            map_filter(FilterMode::Linear, FilterMode::Linear, MipmapFilterMode::Linear, false, req),
            expected_filter
        );
    }

    let cmp_desc = SamplerDescriptor {
        compare: Some(CompareFunction::Less),
        anisotropy_clamp: 64,
        ..trilinear
    };
    let built_cmp = DescriptorHeaps::build_sampler_desc(&cmp_desc);
    assert_eq!(built_cmp.Filter, D3D12_FILTER_COMPARISON_ANISOTROPIC);
    assert_eq!(built_cmp.MaxAnisotropy, 16);

    for (min, mag, mip) in [
        (FilterMode::Nearest, FilterMode::Linear, MipmapFilterMode::Linear),
        (FilterMode::Linear, FilterMode::Nearest, MipmapFilterMode::Linear),
        (FilterMode::Linear, FilterMode::Linear, MipmapFilterMode::Nearest),
        (FilterMode::Nearest, FilterMode::Nearest, MipmapFilterMode::Nearest),
    ] {
        for compare in [false, true] {
            let expected = expected_standard_filter(min, mag, mip, compare);
            assert_eq!(map_filter(min, mag, mip, compare, 16), expected);
            let desc = SamplerDescriptor {
                min_filter: min,
                mag_filter: mag,
                mipmap_filter: mip,
                compare: compare.then_some(CompareFunction::Less),
                anisotropy_clamp: 16,
                ..Default::default()
            };
            let built = DescriptorHeaps::build_sampler_desc(&desc);
            assert_eq!(built.Filter, expected);
            assert_eq!(built.MaxAnisotropy, 1);
        }
    }
}

#[test]
fn warp_sampler_dedup_collapses_clamped_and_non_trilinear_anisotropy() {
    let (_instance, device, _queue) = open_warp();
    let make = |min, mag, mip, aniso| {
        device
            .create_sampler(&SamplerDescriptor {
                min_filter: min,
                mag_filter: mag,
                mipmap_filter: mip,
                anisotropy_clamp: aniso,
                ..Default::default()
            })
            .expect("create sampler")
    };

    let s_aniso_16 = make(FilterMode::Linear, FilterMode::Linear, MipmapFilterMode::Linear, 16);
    let s_aniso_32 = make(FilterMode::Linear, FilterMode::Linear, MipmapFilterMode::Linear, 32);
    let s_aniso_max =
        make(FilterMode::Linear, FilterMode::Linear, MipmapFilterMode::Linear, u16::MAX);
    assert_eq!(s_aniso_16.heap_index, s_aniso_32.heap_index);
    assert_eq!(s_aniso_16.heap_index, s_aniso_max.heap_index);
    assert_eq!(device.descriptor_heap_stats().sampler_unique, 1);

    let s_tri_0 = make(FilterMode::Linear, FilterMode::Linear, MipmapFilterMode::Linear, 0);
    let s_tri_1 = make(FilterMode::Linear, FilterMode::Linear, MipmapFilterMode::Linear, 1);
    assert_eq!(s_tri_0.heap_index, s_tri_1.heap_index);
    assert_ne!(s_tri_0.heap_index, s_aniso_16.heap_index);
    assert_eq!(device.descriptor_heap_stats().sampler_unique, 2);

    let s_mip_near_1 = make(FilterMode::Linear, FilterMode::Linear, MipmapFilterMode::Nearest, 1);
    let s_mip_near_16 = make(FilterMode::Linear, FilterMode::Linear, MipmapFilterMode::Nearest, 16);
    assert_eq!(s_mip_near_1.heap_index, s_mip_near_16.heap_index);

    let s_min_near_1 = make(FilterMode::Nearest, FilterMode::Linear, MipmapFilterMode::Linear, 1);
    let s_min_near_16 = make(FilterMode::Nearest, FilterMode::Linear, MipmapFilterMode::Linear, 16);
    assert_eq!(s_min_near_1.heap_index, s_min_near_16.heap_index);

    let s_mag_near_1 = make(FilterMode::Linear, FilterMode::Nearest, MipmapFilterMode::Linear, 1);
    let s_mag_near_16 = make(FilterMode::Linear, FilterMode::Nearest, MipmapFilterMode::Linear, 16);
    assert_eq!(s_mag_near_1.heap_index, s_mag_near_16.heap_index);
    assert_eq!(device.descriptor_heap_stats().sampler_unique, 5);
}

#[test]
fn warp_bind_group_validation_rejects_invalid_entries_and_buffers() {
    let (_instance, device, _queue) = open_warp();
    let mk_buf = |size, usage| {
        device
            .create_buffer(&BufferDescriptor { label: None, size, usage, mapped_at_creation: false })
            .expect("create buffer")
    };
    let ubo_512 = mk_buf(512, BufferUsages::UNIFORM);
    let ubo_big = mk_buf(65_540, BufferUsages::UNIFORM);
    let upload_ubo = mk_buf(256, BufferUsages::UNIFORM | BufferUsages::MAP_WRITE);
    let readback_ubo = mk_buf(256, BufferUsages::UNIFORM | BufferUsages::MAP_READ);
    let storage = mk_buf(256, BufferUsages::STORAGE);
    let upload_storage = mk_buf(64, BufferUsages::STORAGE | BufferUsages::MAP_WRITE);
    let readback_storage = mk_buf(64, BufferUsages::STORAGE | BufferUsages::MAP_READ);
    let plain = mk_buf(256, BufferUsages::COPY_DST);

    // Entry count mismatch and duplicate bindings in layout / entries.
    let bgl_one = device.create_bind_group_layout(
        None,
        &[buf_entry(0, BufferBindingType::Uniform, false, None)],
    );
    let bgl_two = device.create_bind_group_layout(
        None,
        &[
            buf_entry(0, BufferBindingType::Uniform, false, None),
            buf_entry(1, BufferBindingType::Uniform, false, None),
        ],
    );
    let bgl_dup = device.create_bind_group_layout(
        None,
        &[
            buf_entry(0, BufferBindingType::Uniform, false, None),
            buf_entry(0, BufferBindingType::Uniform, false, None),
        ],
    );
    let ubo_res = || {
        Dx12BindingResource::Buffer(Dx12BufferBinding {
            buffer: &ubo_512,
            offset: 0,
            size: Some(16),
        })
    };
    assert_invalid(
        device.create_bind_group(&Dx12BindGroupDescriptor { label: None, layout: &bgl_one, entries: &[] }),
        "too few entries",
    );
    assert_invalid(
        device.create_bind_group(&Dx12BindGroupDescriptor {
            label: None,
            layout: &bgl_one,
            entries: &[
                Dx12BindGroupEntry { binding: 0, resource: ubo_res() },
                Dx12BindGroupEntry { binding: 1, resource: ubo_res() },
            ],
        }),
        "too many entries",
    );
    assert_invalid(
        device.create_bind_group(&Dx12BindGroupDescriptor {
            label: None,
            layout: &bgl_dup,
            entries: &[
                Dx12BindGroupEntry { binding: 0, resource: ubo_res() },
                Dx12BindGroupEntry { binding: 1, resource: ubo_res() },
            ],
        }),
        "duplicate layout binding",
    );
    assert_invalid(
        device.create_bind_group(&Dx12BindGroupDescriptor {
            label: None,
            layout: &bgl_two,
            entries: &[
                Dx12BindGroupEntry { binding: 0, resource: ubo_res() },
                Dx12BindGroupEntry { binding: 0, resource: ubo_res() },
            ],
        }),
        "duplicate entry binding",
    );

    // Uniform (static and dynamic).
    let mut short_ubo = ubo_512.clone();
    short_ubo.aligned_size = 128;
    for dyn_off in [false, true] {
        let bgl = device.create_bind_group_layout(
            None,
            &[buf_entry(0, BufferBindingType::Uniform, dyn_off, None)],
        );
        assert!(bind_buf(&device, &bgl, &ubo_512, 256, Some(16)).is_ok());
        assert!(bind_buf(&device, &bgl, &ubo_big, 0, Some(65_536)).is_ok());
        assert!(bind_buf(&device, &bgl, &upload_ubo, 0, Some(16)).is_ok());
        assert_invalid(bind_buf(&device, &bgl, &readback_ubo, 0, Some(16)), "ubo on readback heap");
        assert_invalid(bind_buf(&device, &bgl, &ubo_512, 0, Some(0)), "ubo zero size");
        assert_invalid(bind_buf(&device, &bgl, &ubo_512, 512, None), "ubo zero remaining size");
        assert_invalid(bind_buf(&device, &bgl, &plain, 0, Some(16)), "ubo missing usage");
        assert_invalid(bind_buf(&device, &bgl, &ubo_512, 128, Some(16)), "ubo misaligned offset");
        assert_invalid(bind_buf(&device, &bgl, &ubo_big, 0, Some(65_540)), "ubo > 65536");
        assert_invalid(bind_buf(&device, &bgl, &ubo_big, 0, None), "ubo full > 65536");
        assert_invalid(bind_buf(&device, &bgl, &short_ubo, 0, Some(16)), "ubo aligned overflow");
    }

    // Storage (read-only & read-write, static & dynamic).
    for read_only in [true, false] {
        for dyn_off in [false, true] {
            let bgl = device.create_bind_group_layout(
                None,
                &[buf_entry(0, BufferBindingType::Storage { read_only }, dyn_off, None)],
            );
            assert!(bind_buf(&device, &bgl, &storage, 4, Some(16)).is_ok());
            assert_invalid(bind_buf(&device, &bgl, &storage, 0, Some(0)), "storage zero size");
            assert_invalid(bind_buf(&device, &bgl, &plain, 0, Some(16)), "storage missing usage");
            assert_invalid(bind_buf(&device, &bgl, &storage, 2, Some(16)), "storage bad offset");
            assert_invalid(bind_buf(&device, &bgl, &storage, 0, Some(6)), "storage bad size");
            if read_only {
                assert!(bind_buf(&device, &bgl, &upload_storage, 0, Some(16)).is_ok());
                assert_invalid(bind_buf(&device, &bgl, &readback_storage, 0, Some(16)), "srv on readback heap");
            } else {
                assert_invalid(
                    bind_buf(&device, &bgl, &upload_storage, 0, Some(16)),
                    "uav on upload heap",
                );
                assert_invalid(
                    bind_buf(&device, &bgl, &readback_storage, 0, Some(16)),
                    "uav on readback heap",
                );
            }
        }
    }
}

#[test]
fn warp_pipeline_layout_and_render_pipeline_validation() {
    let (_instance, device, _queue) = open_warp();

    let five_none = [None; MAX_BIND_GROUPS + 1];
    assert_invalid(
        device.create_pipeline_layout(&Dx12PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &five_none,
            immediate_size: 0,
        }),
        "create_pipeline_layout 5 groups",
    );
    assert_invalid(
        device.create_pipeline_layout(&Dx12PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[],
            immediate_size: 6,
        }),
        "create_pipeline_layout misaligned immediates",
    );
    assert_invalid(
        device.create_pipeline_layout(&Dx12PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[],
            immediate_size: 62 * 4,
        }),
        "create_pipeline_layout 65 DWORDs",
    );
    assert!(
        device
            .create_pipeline_layout(&Dx12PipelineLayoutDescriptor {
                label: None,
                bind_group_layouts: &[],
                immediate_size: 61 * 4,
            })
            .is_ok()
    );
    let ubo_3 = device.create_bind_group_layout(
        None,
        &[
            buf_entry(0, BufferBindingType::Uniform, true, None),
            buf_entry(1, BufferBindingType::Uniform, true, None),
            buf_entry(2, BufferBindingType::Uniform, true, None),
        ],
    );
    // 55 immediates + 3*2 dynamic UBOs + 3 SpecialConstants = 64 DWORDs (exact limit).
    assert!(
        device
            .create_pipeline_layout(&Dx12PipelineLayoutDescriptor {
                label: None,
                bind_group_layouts: &[Some(&ubo_3)],
                immediate_size: 55 * 4,
            })
            .is_ok()
    );
    // 56 immediates + 3*2 dynamic UBOs + 3 SpecialConstants = 65 DWORDs (rejected).
    assert_invalid(
        device.create_pipeline_layout(&Dx12PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&ubo_3)],
            immediate_size: 56 * 4,
        }),
        "create_pipeline_layout 65 DWORDs with dynamic UBOs",
    );
    let overflow_bgl = device.create_bind_group_layout(
        None,
        &[buf_entry(0, BufferBindingType::Storage { read_only: true }, false, Some(u32::MAX)), sampler_entry(1)],
    );
    assert_invalid(
        device.create_pipeline_layout(&Dx12PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&overflow_bgl)],
            immediate_size: 0,
        }),
        "create_pipeline_layout SRV cursor overflow",
    );

    let hlsl = "
struct VsOut { float4 pos : SV_Position; };
VsOut vs_main(uint vid : SV_VertexID) {
    VsOut o;
    o.pos = float4(0.0, 0.0, 0.0, 1.0);
    return o;
}
float4 ps_main(VsOut i) : SV_Target0 {
    return float4(1.0, 0.0, 0.0, 1.0);
}
";
    let vs = device.create_shader_hlsl(Some("vs"), hlsl, "vs_main", "vs_5_1").expect("vs_5_1");
    let ps = device.create_shader_hlsl(Some("ps"), hlsl, "ps_main", "ps_5_1").expect("ps_5_1");
    let pl = device
        .create_pipeline_layout(&Dx12PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[],
            immediate_size: 0,
        })
        .expect("empty pipeline layout");
    let rgba8 = ColorTargetState {
        format: TextureFormat::Rgba8Unorm,
        blend: None,
        write_mask: ColorWrites::ALL,
    };
    let make_pso = |buffers: &[Option<VertexBufferLayout<'_>>],
                    targets: &[Option<ColorTargetState>],
                    depth_stencil: Option<DepthStencilState>| {
        device.create_render_pipeline(&Dx12RenderPipelineDescriptor {
            label: None,
            layout: &pl,
            vertex: Dx12VertexState {
                module: &vs,
                entry_point: "vs_main",
                buffers,
                constants: &[],
            },
            primitive: PrimitiveState::default(),
            depth_stencil,
            multisample: MultisampleState::default(),
            fragment: Some(Dx12FragmentState {
                module: &ps,
                entry_point: "ps_main",
                targets,
                constants: &[],
            }),
        })
    };

    let eight_targets = [Some(rgba8.clone()), None, None, None, None, None, None, None];
    assert!(make_pso(&[], &eight_targets, None).is_ok());

    let too_many_vbos = vec![None; MAX_VERTEX_BUFFERS + 1];
    assert_invalid(make_pso(&too_many_vbos, &[Some(rgba8.clone())], None), "33 vertex buffers");

    let bad_stride = [Some(VertexBufferLayout {
        array_stride: u64::from(u32::MAX) + 1,
        step_mode: VertexStepMode::Vertex,
        attributes: &[],
    })];
    assert_invalid(make_pso(&bad_stride, &[Some(rgba8.clone())], None), "array_stride overflow");

    let bad_offset_attrs = [VertexAttribute {
        format: VertexFormat::Float32,
        offset: u64::from(u32::MAX) + 1,
        shader_location: 0,
    }];
    let bad_offset = [Some(VertexBufferLayout {
        array_stride: 16,
        step_mode: VertexStepMode::Vertex,
        attributes: &bad_offset_attrs,
    })];
    assert_invalid(make_pso(&bad_offset, &[Some(rgba8.clone())], None), "attr.offset overflow");

    let bad_fmt_attrs =
        [VertexAttribute { format: VertexFormat::Float64, offset: 0, shader_location: 0 }];
    let bad_vfmt = [Some(VertexBufferLayout {
        array_stride: 8,
        step_mode: VertexStepMode::Vertex,
        attributes: &bad_fmt_attrs,
    })];
    assert_invalid(make_pso(&bad_vfmt, &[Some(rgba8.clone())], None), "unknown vertex format");

    let nine_targets = vec![None; 9];
    assert_invalid(make_pso(&[], &nine_targets, None), "9 color targets");

    let unknown_rtv = [Some(ColorTargetState {
        format: TextureFormat::Etc2Rgb8Unorm,
        blend: None,
        write_mask: ColorWrites::ALL,
    })];
    assert_invalid(make_pso(&[], &unknown_rtv, None), "unknown RTV format");

    let unknown_dsv = DepthStencilState {
        format: TextureFormat::Etc2Rgb8Unorm,
        depth_write_enabled: None,
        depth_compare: None,
        stencil: StencilState::default(),
        bias: DepthBiasState::default(),
    };
    assert_invalid(make_pso(&[], &[Some(rgba8)], Some(unknown_dsv)), "unknown DSV format");
}

#[test]
fn warp_pass_set_immediates_reports_validation_errors() {
    let (_instance, device, _queue) = open_warp();
    let rt = device
        .create_texture(&TextureDescriptor {
            label: Some("imm_rt"),
            size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
        .expect("create rt");
    let view = rt.create_view(&TextureViewDescriptor::default()).expect("create view");
    let mut enc = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("create encoder");

    {
        let mut cp = enc
            .begin_compute_pass(&Dx12ComputePassDescriptor::default())
            .expect("begin compute pass");
        device.push_error_scope(ErrorFilter::Validation);
        cp.set_immediates(0, &[0u8; 4]);
        assert!(device.pop_error_scope().is_none(), "valid compute set_immediates");

        for (off, data) in [(2u32, &[0u8; 4][..]), (0, &[0u8; 3]), (256, &[0u8; 4])] {
            device.push_error_scope(ErrorFilter::Validation);
            cp.set_immediates(off, data);
            assert!(
                matches!(device.pop_error_scope(), Some(Error::Validation { .. })),
                "invalid compute set_immediates ({off}, {})",
                data.len()
            );
        }
    }

    {
        let mut rp = enc
            .begin_render_pass(&Dx12RenderPassDescriptor {
                label: Some("imm_rp"),
                color_attachments: &[Some(Dx12RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: Operations {
                        load: LoadOp::Clear(Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }),
                        store: StoreOp::Discard,
                    },
                })],
                depth_stencil_attachment: None,
            })
            .expect("begin render pass");
        device.push_error_scope(ErrorFilter::Validation);
        rp.set_immediates(252, &[0u8; 4]);
        assert!(device.pop_error_scope().is_none(), "valid render set_immediates");

        for (off, data) in [(2u32, &[0u8; 4][..]), (0, &[0u8; 3]), (256, &[0u8; 4])] {
            device.push_error_scope(ErrorFilter::Validation);
            rp.set_immediates(off, data);
            assert!(
                matches!(device.pop_error_scope(), Some(Error::Validation { .. })),
                "invalid render set_immediates ({off}, {})",
                data.len()
            );
        }
    }
}

#[test]
fn warp_dynamic_storage_srv_and_uav_at_offset_128() {
    let (_instance, device, queue) = open_warp();
    let src_buf = device
        .create_buffer(&BufferDescriptor {
            label: Some("dyn_src"),
            size: 256,
            usage: BufferUsages::STORAGE | BufferUsages::COPY_DST,
            mapped_at_creation: true,
        })
        .expect("create src");
    let words_128 = [0x1020_3040u32, 0x5060_7080, 0x90A0_B0C0, 0xD0E0_F000];
    let words_144 = [1u32, 2, 3, 4];
    {
        let mut mapped = src_buf.get_mapped_range_mut(0..256).expect("map src");
        mapped.fill(0xAA);
        mapped[128..144].copy_from_slice(bytemuck::cast_slice(&words_128));
        mapped[144..160].copy_from_slice(bytemuck::cast_slice(&words_144));
    }
    src_buf.unmap().expect("unmap src");

    let dst_buf = device
        .create_buffer(&BufferDescriptor {
            label: Some("dyn_dst"),
            size: 256,
            usage: BufferUsages::STORAGE | BufferUsages::COPY_SRC | BufferUsages::COPY_DST,
            mapped_at_creation: true,
        })
        .expect("create dst");
    dst_buf.get_mapped_range_mut(0..256).expect("map dst").fill(0);
    dst_buf.unmap().expect("unmap dst");

    let readback = device
        .create_buffer(&BufferDescriptor {
            label: Some("dyn_rb"),
            size: 256,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        })
        .expect("create readback");

    let hlsl = "
cbuffer DynOffsets : register(b0, space0) {
    uint src_off;
    uint dst_off;
};
ByteAddressBuffer src_buf : register(t0, space0);
RWByteAddressBuffer dst_buf : register(u0, space0);
[numthreads(1, 1, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    uint4 vals = src_buf.Load4(src_off);
    dst_buf.Store4(dst_off, vals ^ uint4(0x11111111u, 0x22222222u, 0x33333333u, 0x44444444u));
}
";
    let shader =
        device.create_shader_hlsl(Some("dyn_storage_cs"), hlsl, "cs_main", "cs_5_1").expect("cs");
    let bgl = device.create_bind_group_layout(
        Some("dyn_storage_bgl"),
        &[
            buf_entry(0, BufferBindingType::Storage { read_only: true }, true, None),
            buf_entry(1, BufferBindingType::Storage { read_only: false }, true, None),
        ],
    );
    let make_bg = |base_offset| {
        device
            .create_bind_group(&Dx12BindGroupDescriptor {
                label: Some("dyn_storage_bg"),
                layout: &bgl,
                entries: &[
                    Dx12BindGroupEntry {
                        binding: 0,
                        resource: Dx12BindingResource::Buffer(Dx12BufferBinding {
                            buffer: &src_buf,
                            offset: base_offset,
                            size: Some(16),
                        }),
                    },
                    Dx12BindGroupEntry {
                        binding: 1,
                        resource: Dx12BindingResource::Buffer(Dx12BufferBinding {
                            buffer: &dst_buf,
                            offset: base_offset,
                            size: Some(16),
                        }),
                    },
                ],
            })
            .expect("create dyn storage bind group")
    };
    let bg0 = make_bg(0);
    let bg1 = make_bg(16);
    let pl = device
        .create_pipeline_layout(&Dx12PipelineLayoutDescriptor {
            label: Some("dyn_storage_pl"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        })
        .expect("create pipeline layout");
    assert_eq!(pl.bind_groups[0].expect("group 0 root info").dynamic_storage_offsets_root, Some((1, 2)));
    let cp = device
        .create_compute_pipeline(&Dx12ComputePipelineDescriptor {
            label: Some("dyn_storage_cp"),
            layout: &pl,
            module: &shader,
            entry_point: "cs_main",
            constants: &[],
        })
        .expect("create compute pipeline");

    let mut enc = device
        .create_command_encoder(&CommandEncoderDescriptor { label: Some("dyn_storage_enc") })
        .expect("create encoder");
    {
        let mut pass = enc
            .begin_compute_pass(&Dx12ComputePassDescriptor::default())
            .expect("begin compute pass");
        pass.set_pipeline(&cp);
        assert_invalid(pass.set_bind_group(0, &bg0, &[130, 128]), "unaligned dyn storage offset");
        assert_invalid(pass.set_bind_group(0, &bg0, &[128, 244]), "out-of-bounds dyn storage");
        pass.set_bind_group(0, &bg0, &[128, 128]).expect("bind bg0 at 128");
        pass.dispatch_workgroups(1, 1, 1);
        pass.set_bind_group(0, &bg1, &[128, 128]).expect("bind bg1 at base 16 + 128");
        pass.dispatch_workgroups(1, 1, 1);
    }
    enc.copy_buffer_to_buffer(&dst_buf, 0, &readback, 0, 256).expect("copy dst");
    queue.submit([enc.finish().expect("finish")]).expect("submit");
    device.poll(PollType::wait_indefinitely()).expect("poll");

    let out = readback_bytes(&device, &readback, 256);
    assert!(out[..128].iter().all(|&b| b == 0), "bytes before 128 must stay zero");
    assert!(out[160..].iter().all(|&b| b == 0), "bytes after 160 must stay zero");
    let mask = [0x1111_1111u32, 0x2222_2222, 0x3333_3333, 0x4444_4444];
    let got_128: &[u32] = bytemuck::cast_slice(&out[128..144]);
    let got_144: &[u32] = bytemuck::cast_slice(&out[144..160]);
    for i in 0..4 {
        assert_eq!(got_128[i], words_128[i] ^ mask[i], "word {i} at offset 128");
        assert_eq!(got_144[i], words_144[i] ^ mask[i], "word {i} at offset 144");
    }
}
