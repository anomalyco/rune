use std::num::{NonZeroU32, NonZeroU64};
use std::sync::Arc;

use crate::types::{
    BindGroupLayoutEntry, BindingType, BufferBindingType, BufferUsages, Features,
    SamplerBindingType, ShaderStages, StorageTextureAccess, TextureFormat, TextureSampleType,
    TextureViewDimension,
};

use super::{
    AllocatedSlots, DynamicBufferCheck, MAX_BIND_GROUPS, MAX_STAGE_BUFFERS, MAX_STAGE_SAMPLERS,
    MAX_STAGE_TEXTURES, MIN_METAL_BUFFER_OFFSET_ALIGNMENT, StageCounts, allocate_entry_slots,
    bind_group_layout_matches, check_vertex_buffer_slot, checked_buffer_bind_offset,
    checked_buffer_slot, checked_sampler_slot, checked_texture_slot, plan_pipeline_layout_slots,
    validate_bind_group_layout_entries, validate_buffer_binding, validate_dynamic_offsets,
};

fn sampler_entry(binding: u32, visibility: ShaderStages) -> BindGroupLayoutEntry {
    BindGroupLayoutEntry {
        binding,
        visibility,
        ty: BindingType::Sampler(SamplerBindingType::Filtering),
        count: None,
    }
}

fn buffer_entry(
    binding: u32,
    visibility: ShaderStages,
    ty: BufferBindingType,
    has_dynamic_offset: bool,
    min_binding_size: Option<u64>,
) -> BindGroupLayoutEntry {
    BindGroupLayoutEntry {
        binding,
        visibility,
        ty: BindingType::Buffer {
            ty,
            has_dynamic_offset,
            min_binding_size: min_binding_size.and_then(NonZeroU64::new),
        },
        count: None,
    }
}

fn texture_entry(binding: u32, visibility: ShaderStages) -> BindGroupLayoutEntry {
    BindGroupLayoutEntry {
        binding,
        visibility,
        ty: BindingType::Texture {
            sample_type: TextureSampleType::Float { filterable: true },
            view_dimension: TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

fn external_entry(binding: u32, visibility: ShaderStages) -> BindGroupLayoutEntry {
    BindGroupLayoutEntry {
        binding,
        visibility,
        ty: BindingType::ExternalTexture,
        count: None,
    }
}

#[test]
fn sampler_limit_caps_at_16_per_stage_single_and_multi_group() {
    let entries_16: Vec<_> = (0..16)
        .map(|i| sampler_entry(i, ShaderStages::COMPUTE))
        .collect();
    assert!(validate_bind_group_layout_entries(Features::empty(), &entries_16, "s16").is_ok());

    // Exact repro #1: 17 samplers in compute exceeds Metal's 16-sampler argument table.
    let entries_17: Vec<_> = (0..17)
        .map(|i| sampler_entry(i, ShaderStages::COMPUTE))
        .collect();
    let err = validate_bind_group_layout_entries(Features::empty(), &entries_17, "s17").unwrap_err();
    assert!(err.contains("16"), "unexpected error: {err}");

    // Split across two valid groups (9 + 8 = 17 > 16): rejected in pipeline layout planning.
    let g0: Vec<_> = (0..9).map(|i| sampler_entry(i, ShaderStages::COMPUTE)).collect();
    let g1: Vec<_> = (0..8).map(|i| sampler_entry(i, ShaderStages::COMPUTE)).collect();
    assert!(validate_bind_group_layout_entries(Features::empty(), &g0, "g0").is_ok());
    assert!(validate_bind_group_layout_entries(Features::empty(), &g1, "g1").is_ok());
    let pl_err = plan_pipeline_layout_slots(
        &[Some(g0.as_slice()), Some(g1.as_slice())],
        0,
        4096,
        |_, _, _, _| {},
    )
    .unwrap_err();
    assert!(pl_err.contains("16"), "unexpected error: {pl_err}");

    // 16 samplers in each of vertex, fragment, and compute are independent argument tables.
    let all_stages: Vec<_> = (0..16)
        .map(|i| sampler_entry(i, ShaderStages::VERTEX | ShaderStages::FRAGMENT | ShaderStages::COMPUTE))
        .collect();
    let planned = plan_pipeline_layout_slots(&[Some(all_stages.as_slice())], 0, 4096, |_, _, _, _| {})
        .expect("16 samplers per independent stage should fit");
    for s in 0..3 {
        assert_eq!(planned.stage_counts[s].samplers, MAX_STAGE_SAMPLERS);
    }
}

#[test]
fn buffer_limit_accounts_for_immediates_sizes_buffer_and_vertex_slots() {
    // 31 uniform buffers without immediates or storage sizes buffer fit exactly (0..31).
    let u31: Vec<_> = (0..31)
        .map(|i| buffer_entry(i, ShaderStages::COMPUTE, BufferBindingType::Uniform, false, None))
        .collect();
    assert!(validate_bind_group_layout_entries(Features::empty(), &u31, "u31").is_ok());
    let planned = plan_pipeline_layout_slots(&[Some(u31.as_slice())], 0, 4096, |_, _, _, _| {})
        .expect("31 uniform buffers without immediates fit");
    assert_eq!(planned.stage_counts[2].buffers, MAX_STAGE_BUFFERS);
    assert_eq!(planned.sizes_buffer[2], None);

    // 32nd uniform buffer fails.
    let u32_entries: Vec<_> = (0..32)
        .map(|i| buffer_entry(i, ShaderStages::COMPUTE, BufferBindingType::Uniform, false, None))
        .collect();
    assert!(validate_bind_group_layout_entries(Features::empty(), &u32_entries, "u32").is_err());

    // 31 uniform buffers + immediates_buffer (slot 0) = 32 > 31 fails.
    assert!(
        plan_pipeline_layout_slots(&[Some(u31.as_slice())], 16, 4096, |_, _, _, _| {}).is_err()
    );

    // 30 uniform buffers + immediates_buffer = 31 fits.
    let planned_imm = plan_pipeline_layout_slots(&[Some(&u31[..30])], 16, 4096, |_, _, _, _| {})
        .expect("30 uniform buffers + immediates fit");
    assert_eq!(planned_imm.immediates_buffer[2], Some(0));
    assert_eq!(planned_imm.stage_counts[2].buffers, 31);

    // 30 storage buffers + sizes_buffer (slot 30) = 31 fits; 31 storage buffers + sizes_buffer fails.
    let s30: Vec<_> = (0..30)
        .map(|i| {
            buffer_entry(
                i,
                ShaderStages::COMPUTE,
                BufferBindingType::Storage { read_only: true },
                false,
                None,
            )
        })
        .collect();
    assert!(validate_bind_group_layout_entries(Features::empty(), &s30, "s30").is_ok());
    let planned_s30 = plan_pipeline_layout_slots(&[Some(s30.as_slice())], 0, 4096, |_, _, _, _| {})
        .expect("30 storage buffers + sizes_buffer fit");
    assert_eq!(planned_s30.sizes_buffer[2], Some(30));
    assert_eq!(planned_s30.stage_counts[2].buffers, 31);

    // 30 storage buffers + immediates + sizes_buffer = 32 > 31 fails.
    assert!(
        plan_pipeline_layout_slots(&[Some(s30.as_slice())], 4, 4096, |_, _, _, _| {}).is_err()
    );

    let s31: Vec<_> = (0..31)
        .map(|i| {
            buffer_entry(
                i,
                ShaderStages::COMPUTE,
                BufferBindingType::Storage { read_only: true },
                false,
                None,
            )
        })
        .collect();
    let s31_err = validate_bind_group_layout_entries(Features::empty(), &s31, "s31").unwrap_err();
    assert!(s31_err.contains("sizes buffer") && s31_err.contains("31"), "{s31_err}");
    assert!(
        plan_pipeline_layout_slots(&[Some(s31.as_slice())], 0, 4096, |_, _, _, _| {}).is_err()
    );

    // Vertex buffer collision checks (`vertex_slot(i) = 30 - i`).
    assert_eq!(check_vertex_buffer_slot(30, 0), Ok(30));
    assert!(check_vertex_buffer_slot(31, 0).is_err());
    assert_eq!(check_vertex_buffer_slot(23, 7), Ok(23));
    assert!(check_vertex_buffer_slot(24, 7).is_err());
    assert!(check_vertex_buffer_slot(0, 31).is_err());
    assert!(check_vertex_buffer_slot(0, usize::MAX).is_err());
}

#[test]
fn texture_external_texture_and_binding_array_limits_enforced() {
    // 128 textures fit; 129th fails.
    let t128: Vec<_> = (0..128)
        .map(|i| texture_entry(i, ShaderStages::FRAGMENT))
        .collect();
    assert!(validate_bind_group_layout_entries(Features::empty(), &t128, "t128").is_ok());

    let mut t129 = t128.clone();
    t129.push(BindGroupLayoutEntry {
        binding: 128,
        visibility: ShaderStages::FRAGMENT,
        ty: BindingType::StorageTexture {
            access: StorageTextureAccess::WriteOnly,
            format: TextureFormat::Rgba8Unorm,
            view_dimension: TextureViewDimension::D2,
        },
        count: None,
    });
    let err = validate_bind_group_layout_entries(Features::empty(), &t129, "t129").unwrap_err();
    assert!(err.contains("128"), "{err}");

    // External texture needs 3 texture slots (<= 128) and 1 buffer slot (<= 31).
    let mut counts = StageCounts { buffers: 30, textures: 125, samplers: 0 };
    assert_eq!(
        allocate_entry_slots(&external_entry(0, ShaderStages::FRAGMENT), &mut counts),
        Ok(AllocatedSlots::ExternalTexture { planes: [125, 126, 127], params: 30 }),
    );
    assert_eq!(counts, StageCounts { buffers: 31, textures: 128, samplers: 0 });

    let mut tex_over = StageCounts { buffers: 0, textures: 126, samplers: 0 };
    assert!(allocate_entry_slots(&external_entry(0, ShaderStages::FRAGMENT), &mut tex_over).is_err());

    let mut buf_over = StageCounts { buffers: 31, textures: 0, samplers: 0 };
    assert!(allocate_entry_slots(&external_entry(0, ShaderStages::FRAGMENT), &mut buf_over).is_err());

    // Binding array consumes 1 argument-buffer slot (<= 31).
    let mut arr_entry = texture_entry(0, ShaderStages::FRAGMENT);
    arr_entry.count = NonZeroU32::new(4);
    let mut c30 = StageCounts { buffers: 30, textures: 128, samplers: 16 };
    assert_eq!(
        allocate_entry_slots(&arr_entry, &mut c30),
        Ok(AllocatedSlots::Buffer { slot: 30, mutable: false }),
    );
    assert!(allocate_entry_slots(&arr_entry, &mut c30).is_err());
    assert!(validate_bind_group_layout_entries(Features::empty(), &[arr_entry], "no_feat").is_err());
    assert!(validate_bind_group_layout_entries(Features::TEXTURE_BINDING_ARRAY, &[arr_entry], "with_feat").is_ok());

    // Duplicate bindings and excessive group/immediate counts are rejected.
    let dup = [sampler_entry(2, ShaderStages::FRAGMENT), sampler_entry(2, ShaderStages::VERTEX)];
    assert!(validate_bind_group_layout_entries(Features::empty(), &dup, "dup").is_err());
    let nine_groups = vec![None; MAX_BIND_GROUPS + 1];
    assert!(plan_pipeline_layout_slots(&nine_groups, 0, 4096, |_, _, _, _| {}).is_err());
    assert!(plan_pipeline_layout_slots(&[], 4097, 4096, |_, _, _, _| {}).is_err());
}

#[test]
fn dynamic_offsets_enforce_count_alignment_and_buffer_bounds() {
    let align = MIN_METAL_BUFFER_OFFSET_ALIGNMENT;

    // Exact repro #2: 256-byte dynamic uniform buffer with dynamic offset 1024 must be rejected.
    let dyn_256 = [DynamicBufferCheck {
        base_offset: 0,
        bound_size: 256,
        min_binding_size: 0,
        buffer_size: 256,
        is_storage: false,
    }];
    assert!(validate_dynamic_offsets("compute pass", 1, &dyn_256, &[0], align, align).is_ok());
    let oob = validate_dynamic_offsets("compute pass", 1, &dyn_256, &[1024], align, align).unwrap_err();
    assert!(oob.contains("1024") && oob.contains("256"), "{oob}");

    // Render pass dynamic offset count mismatches (too few, too many, extra when 0 expected).
    assert!(validate_dynamic_offsets("render pass", 0, &[], &[256], align, align).is_err());
    assert!(validate_dynamic_offsets("render pass", 1, &dyn_256, &[], align, align).is_err());
    assert!(validate_dynamic_offsets("render pass", 1, &dyn_256, &[0, 0], align, align).is_err());

    // 512-byte buffer with 256-byte window: offset 0 and 256 fit, 128 fails alignment, 512 fails bounds.
    let dyn_512 = [DynamicBufferCheck {
        base_offset: 0,
        bound_size: 64,
        min_binding_size: 128,
        buffer_size: 512,
        is_storage: false,
    }];
    assert!(validate_dynamic_offsets("render pass", 1, &dyn_512, &[0], align, align).is_ok());
    assert!(validate_dynamic_offsets("render pass", 1, &dyn_512, &[256], align, align).is_ok());
    let unaligned = validate_dynamic_offsets("render pass", 1, &dyn_512, &[128], align, align).unwrap_err();
    assert!(unaligned.contains("aligned"), "{unaligned}");
    assert!(validate_dynamic_offsets("render pass", 1, &dyn_512, &[512], align, align).is_err());

    // `min_binding_size` larger than remaining tail at dynamic offset is rejected.
    let dyn_min = [DynamicBufferCheck {
        base_offset: 0,
        bound_size: 16,
        min_binding_size: 300,
        buffer_size: 512,
        is_storage: true,
    }];
    assert!(validate_dynamic_offsets("compute pass", 1, &dyn_min, &[0], align, align).is_ok());
    assert!(validate_dynamic_offsets("compute pass", 1, &dyn_min, &[256], align, align).is_err());

    // Overflow in base_offset + dynamic_offset is rejected.
    let dyn_overflow = [DynamicBufferCheck {
        base_offset: u64::MAX - 255,
        bound_size: 16,
        min_binding_size: 0,
        buffer_size: u64::MAX,
        is_storage: false,
    }];
    assert!(validate_dynamic_offsets("compute pass", 1, &dyn_overflow, &[256], align, align).is_err());

    // `checked_buffer_bind_offset` rejects `offset >= buffer_size` even when `bound_size == 0`.
    assert_eq!(checked_buffer_bind_offset(0, 0, 256, 256), Some(0));
    assert_eq!(checked_buffer_bind_offset(0, 256, 256, 512), Some(256));
    assert_eq!(checked_buffer_bind_offset(0, 1024, 256, 256), None);
    assert_eq!(checked_buffer_bind_offset(0, 256, 0, 256), None);
    assert_eq!(checked_buffer_bind_offset(u64::MAX, 256, 16, u64::MAX), None);
}

#[test]
fn buffer_binding_validation_enforces_usage_alignment_bounds_and_min_size() {
    let align = MIN_METAL_BUFFER_OFFSET_ALIGNMENT;
    assert_eq!(
        validate_buffer_binding(
            "bg", 0, BufferBindingType::Uniform, NonZeroU64::new(16),
            BufferUsages::UNIFORM, 0, NonZeroU64::new(64), 256, align, align,
        ),
        Ok(64),
    );
    // Missing UNIFORM usage.
    assert!(validate_buffer_binding(
        "bg", 0, BufferBindingType::Uniform, None,
        BufferUsages::STORAGE, 0, None, 256, align, align,
    ).is_err());
    // Missing STORAGE usage.
    assert!(validate_buffer_binding(
        "bg", 0, BufferBindingType::Storage { read_only: true }, None,
        BufferUsages::UNIFORM, 0, None, 256, align, align,
    ).is_err());
    // Unaligned base offset.
    assert!(validate_buffer_binding(
        "bg", 0, BufferBindingType::Uniform, None,
        BufferUsages::UNIFORM, 64, NonZeroU64::new(64), 256, align, align,
    ).is_err());
    // Offset at/past end of buffer.
    assert!(validate_buffer_binding(
        "bg", 0, BufferBindingType::Uniform, None,
        BufferUsages::UNIFORM, 256, None, 256, align, align,
    ).is_err());
    // Bound range past buffer end.
    assert!(validate_buffer_binding(
        "bg", 0, BufferBindingType::Uniform, None,
        BufferUsages::UNIFORM, 256, NonZeroU64::new(128), 320, align, align,
    ).is_err());
    // Smaller than `min_binding_size`.
    assert!(validate_buffer_binding(
        "bg", 0, BufferBindingType::Uniform, NonZeroU64::new(128),
        BufferUsages::UNIFORM, 0, NonZeroU64::new(64), 256, align, align,
    ).is_err());
}

#[test]
fn layout_compatibility_and_checked_slots_prevent_aliasing_and_u8_wraparound() {
    let a: Arc<[BindGroupLayoutEntry]> = Arc::from([
        buffer_entry(0, ShaderStages::COMPUTE, BufferBindingType::Uniform, true, Some(16)),
        sampler_entry(1, ShaderStages::COMPUTE),
    ]);
    let a_clone = Arc::clone(&a);
    let a_structural: Arc<[BindGroupLayoutEntry]> = Arc::from([
        buffer_entry(0, ShaderStages::COMPUTE, BufferBindingType::Uniform, true, Some(16)),
        sampler_entry(1, ShaderStages::COMPUTE),
    ]);
    let b_different_dynamic: Arc<[BindGroupLayoutEntry]> = Arc::from([
        buffer_entry(0, ShaderStages::COMPUTE, BufferBindingType::Uniform, false, Some(16)),
        sampler_entry(1, ShaderStages::COMPUTE),
    ]);
    let c_different_stage: Arc<[BindGroupLayoutEntry]> = Arc::from([
        buffer_entry(0, ShaderStages::FRAGMENT, BufferBindingType::Uniform, true, Some(16)),
        sampler_entry(1, ShaderStages::COMPUTE),
    ]);

    assert!(bind_group_layout_matches(&a, &a_clone));
    assert!(bind_group_layout_matches(&a, &a_structural));
    assert!(!bind_group_layout_matches(&a, &b_different_dynamic));
    assert!(!bind_group_layout_matches(&a, &c_different_stage));

    // Checked `u8` slot arithmetic rejects hardware overflows AND `--release` wraparound aliasing.
    assert_eq!(checked_buffer_slot(20, 10), Some(30));
    assert_eq!(checked_buffer_slot(20, 11), None);
    assert_eq!(checked_buffer_slot(250, 10), None); // `250u8.wrapping_add(10) == 4`

    assert_eq!(checked_texture_slot(100, 27), Some(127));
    assert_eq!(checked_texture_slot(100, 28), None);
    assert_eq!(checked_texture_slot(250, 10), None); // `250u8.wrapping_add(10) == 4`

    assert_eq!(checked_sampler_slot(10, 5), Some(15));
    assert_eq!(checked_sampler_slot(10, 6), None);
    assert_eq!(checked_sampler_slot(250, 10), None); // `250u8.wrapping_add(10) == 4`

    // Hardware ceiling defaults must remain anchored to Metal's argument-table limits.
    assert_eq!(MAX_STAGE_BUFFERS, 31);
    assert_eq!(MAX_STAGE_SAMPLERS, 16);
    assert_eq!(MAX_STAGE_TEXTURES, 128);

    // Verify `SmallVec` and `Arc<[BindGroupLayoutEntry]>::default()` shapes used by `metal/layout.rs`.
    let empty_entries: Arc<[BindGroupLayoutEntry]> = Arc::default();
    assert!(empty_entries.is_empty());
    assert!(bind_group_layout_matches(&empty_entries, &Arc::from([])));
    let dyn_vec: rune_alloc::SmallVec<DynamicBufferCheck, 2> = rune_alloc::SmallVec::default();
    assert!(validate_dynamic_offsets("test", 0, dyn_vec.as_slice(), &[], 256, 256).is_ok());
    let slices: rune_alloc::SmallVec<Option<&[BindGroupLayoutEntry]>, 8> =
        [Some(a.as_ref()), None].into_iter().collect();
    let planned = plan_pipeline_layout_slots(&slices, 0, 4096, |_, _, _, _| {}).expect("planned");
    assert_eq!(planned.required_groups, 0b01);
}
