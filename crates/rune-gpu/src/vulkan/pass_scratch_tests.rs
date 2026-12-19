//! Pure, GPU-free tests for pooled render-pass color-key scratch and inline `PassBindState`
//! dynamic-offset storage (`<= 4` inline vs `> 4` heap spill).

use rune_alloc::SmallVec;

use crate::types::TextureFormat;
use crate::vulkan::VulkanError;
use crate::vulkan::pass_state::{
    BindGroupRef, DynamicBufferBinding, INLINE_DYNAMIC_OFFSETS, PassBindState, PipelineLayoutRef,
    validate_dynamic_buffer_offsets,
};
use crate::vulkan::pipeline::{ColorAttachmentKey, RenderPassKey};
use crate::vulkan::query::validate::INLINE_PASS_ATTACHMENTS;
use crate::vulkan::vk_ffi as vk;

use super::scratch::{
    EncoderScratchPool, SCRATCH_VEC_RETAIN_CAP, VulkanEncoderScratch, clear_and_cap_vec,
};

fn sample_color_key() -> ColorAttachmentKey {
    ColorAttachmentKey {
        format: TextureFormat::Rgba8Unorm,
        samples: 1,
        load_op: 1,
        store_op: 0,
        has_resolve: false,
        initial_layout: vk::ImageLayout::UNDEFINED,
        final_layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
    }
}

#[derive(Clone)]
struct TestLayout {
    sets: usize,
    tag: u32,
}

#[derive(Clone)]
struct TestGroup {
    id: u64,
    tag: u32,
    dyn_bindings: Vec<DynamicBufferBinding>,
}

impl TestGroup {
    fn with_dynamic_uniforms(id: u64, tag: u32, count: usize) -> Self {
        let dyn_bindings = (0..count)
            .map(|i| DynamicBufferBinding {
                binding: i as u32,
                is_storage: false,
                base_offset: 0,
                bound_size: 256,
                buffer_size: 4096,
            })
            .collect();
        Self { id, tag, dyn_bindings }
    }
}

impl BindGroupRef for TestGroup {
    type SetId = u64;
    type Layout = TestLayout;
    fn set_id(&self) -> u64 { self.id }
    fn validate_dynamic_offsets(&self, offsets: &[u32]) -> Result<(), VulkanError> {
        validate_dynamic_buffer_offsets(&self.dyn_bindings, offsets, 256, 32)
    }
    fn is_compatible_with_slot(&self, layout: &TestLayout, slot: usize) -> bool {
        slot < layout.sets && self.tag == layout.tag
    }
}

impl PipelineLayoutRef for TestLayout {
    type Group = TestGroup;
    fn set_count(&self) -> usize { self.sets }
    fn compatible_through(&self, other: &Self, set_index: usize) -> bool {
        self.tag == other.tag && set_index < self.sets && set_index < other.sets
    }
    fn compatible_for_push_constants(&self, other: &Self) -> bool { self.tag == other.tag }
}

#[test]
fn pass_color_keys_reuses_capacity_restores_on_err_and_shrinks_after_burst() {
    let mut scratch = VulkanEncoderScratch::default();
    assert!(scratch.is_empty());
    assert_eq!(scratch.pass_color_keys.capacity(), 0);

    // Take pooled vec, populate sparse slots, move into `RenderPassKey`, and restore even on `Err`.
    let mut color_keys = core::mem::take(&mut scratch.pass_color_keys);
    color_keys.extend([Some(sample_color_key()), None]);
    let key = RenderPassKey { color_attachments: color_keys, depth_stencil: None };
    let lookup_res: Result<(), ()> = Err(());
    scratch.pass_color_keys = key.color_attachments;
    clear_and_cap_vec(&mut scratch.pass_color_keys);
    assert!(lookup_res.is_err() && scratch.pass_color_keys.is_empty());

    let (warm_ptr, warm_cap) = (scratch.pass_color_keys.as_ptr(), scratch.pass_color_keys.capacity());
    assert!(warm_cap >= 2);

    // Subsequent pass reuses the exact backing buffer without reallocating when `len <= warm_cap`.
    let mut reused = core::mem::take(&mut scratch.pass_color_keys);
    reused.clear();
    reused.reserve(2);
    reused.push(Some(sample_color_key()));
    assert_eq!((reused.as_ptr(), reused.capacity()), (warm_ptr, warm_cap));
    scratch.pass_color_keys = reused;

    // Pool release clears contents while keeping warm bounded capacity across acquire.
    let pool = EncoderScratchPool::default();
    pool.release(Box::new(scratch));
    let mut acquired = pool.acquire();
    assert!(acquired.is_empty());
    assert_eq!((acquired.pass_color_keys.as_ptr(), acquired.pass_color_keys.capacity()), (warm_ptr, warm_cap));

    // Burst capacity above `SCRATCH_VEC_RETAIN_CAP` shrinks back on `clear()`.
    acquired.pass_color_keys.reserve(SCRATCH_VEC_RETAIN_CAP * 4);
    acquired.pass_color_keys.push(Some(sample_color_key()));
    assert!(acquired.pass_color_keys.capacity() > SCRATCH_VEC_RETAIN_CAP);
    acquired.clear();
    assert!(acquired.is_empty() && acquired.pass_color_keys.capacity() <= SCRATCH_VEC_RETAIN_CAP);
}

#[test]
fn pass_bind_state_dynamic_offsets_inline_and_spill_parity() {
    assert_eq!((INLINE_DYNAMIC_OFFSETS, INLINE_PASS_ATTACHMENTS), (4, 5));
    let mut state = PassBindState::<TestLayout, TestGroup>::new();
    state.set_pipeline_layout(TestLayout { sets: 1, tag: 7 });

    for count in [0usize, 1, INLINE_DYNAMIC_OFFSETS, INLINE_DYNAMIC_OFFSETS + 1, 6] {
        let group = TestGroup::with_dynamic_uniforms(100 + count as u64, 7, count);
        let offsets: Vec<u32> = (0..count).map(|i| (i as u32) * 256).collect();
        let spilled = count > INLINE_DYNAMIC_OFFSETS;

        state.set_bind_group(0, Some(&group), &offsets).expect("stage bind group");
        assert_eq!(state.staged_dynamic_offsets_spilled(0), Some(spilled));

        let mut emitted = Vec::new();
        state.flush_with(|_, slot, _, offs| emitted.push((slot, offs.to_vec()))).expect("flush");
        assert_eq!(emitted, vec![(0, offsets)]);
        assert_eq!(state.hw_bound_dynamic_offsets_spilled(0), Some(spilled));

        // Identical staged and hardware-bound offsets suppress redundant rebinds.
        emitted.clear();
        state.flush_with(|_, slot, _, offs| emitted.push((slot, offs.to_vec()))).expect("noop");
        assert!(emitted.is_empty());
    }

    // Updating one offset in a spilled group triggers a rebind while keeping spilled parity.
    let big = TestGroup::with_dynamic_uniforms(200, 7, INLINE_DYNAMIC_OFFSETS + 1);
    let mut big_offs: Vec<u32> = (0..=INLINE_DYNAMIC_OFFSETS).map(|i| (i as u32) * 256).collect();
    state.set_bind_group(0, Some(&big), &big_offs).expect("stage spilled");
    state.flush_with(|_, _, _, _| {}).expect("flush spilled");
    big_offs[INLINE_DYNAMIC_OFFSETS] = 2048;
    state.set_bind_group(0, Some(&big), &big_offs).expect("update spilled");
    let mut rebound = Vec::new();
    state.flush_with(|_, slot, _, offs| rebound.push((slot, offs.to_vec()))).expect("rebind");
    assert_eq!(rebound, vec![(0, big_offs)]);
    assert_eq!(state.hw_bound_dynamic_offsets_spilled(0), Some(true));

    // Returning to an inline count stays inline, and mismatched lengths are rejected in both modes.
    let small = TestGroup::with_dynamic_uniforms(300, 7, 2);
    assert!(state.set_bind_group(0, Some(&small), &[0]).is_err());
    assert!(state.set_bind_group(0, Some(&big), &[0, 256, 512, 768]).is_err());
    state.set_bind_group(0, Some(&small), &[0, 256]).expect("stage small");
    state.flush_with(|_, _, _, _| {}).expect("flush small");
    assert_eq!(
        (state.staged_dynamic_offsets_spilled(0), state.hw_bound_dynamic_offsets_spilled(0)),
        (Some(false), Some(false)),
    );

    state.reset();
    assert_eq!(
        (state.staged_dynamic_offsets_spilled(0), state.hw_bound_dynamic_offsets_spilled(0)),
        (None, None),
    );
}

#[test]
fn inline_pass_and_copy_scratch_spill_boundaries() {
    let mut views: SmallVec<vk::ImageView, INLINE_PASS_ATTACHMENTS> = SmallVec::new();
    let mut regions: SmallVec<vk::BufferImageCopy, 4> = SmallVec::new();
    for i in 0..INLINE_PASS_ATTACHMENTS {
        views.push(vk::ImageView::from_raw(i as u64 + 1));
    }
    for i in 0..4u64 {
        regions.push(vk::BufferImageCopy { buffer_offset: i * 16, ..Default::default() });
    }
    assert!(!views.spilled() && !regions.spilled());
    views.push(vk::ImageView::from_raw(99));
    regions.push(vk::BufferImageCopy { buffer_offset: 64, ..Default::default() });
    assert!(views.spilled() && regions.spilled());
    assert_eq!((views[5], regions[4].buffer_offset), (vk::ImageView::from_raw(99), 64));
}

#[test]
fn reset_clears_index_buffer_and_invalidates_push_constants() {
    #[derive(Clone)]
    struct PcGroup;
    #[derive(Clone)]
    struct PcLayout { tag: u32, pc_size: u32 }
    impl BindGroupRef for PcGroup {
        type SetId = u64;
        type Layout = PcLayout;
        fn set_id(&self) -> u64 { 0 }
        fn validate_dynamic_offsets(&self, _: &[u32]) -> Result<(), VulkanError> { Ok(()) }
        fn is_compatible_with_slot(&self, _: &PcLayout, _: usize) -> bool { false }
    }
    impl PipelineLayoutRef for PcLayout {
        type Group = PcGroup;
        fn set_count(&self) -> usize { 0 }
        fn compatible_through(&self, other: &Self, _: usize) -> bool { self.tag == other.tag }
        fn compatible_for_push_constants(&self, other: &Self) -> bool { self.tag == other.tag }
        fn push_constant_size(&self) -> u32 { self.pc_size }
    }

    let l_pc = PcLayout { tag: 1, pc_size: 16 };
    let l_other = PcLayout { tag: 2, pc_size: 16 };
    let l_none = PcLayout { tag: 0, pc_size: 0 };
    let mut state = PassBindState::<PcLayout, PcGroup>::new();

    assert!(state.validate_index_buffer().is_err());
    state.set_index_buffer();
    assert!(state.validate_index_buffer().is_ok());

    state.set_pipeline_layout(l_pc.clone());
    assert!(state.needs_push_constants_zero(&l_pc));
    assert!(state.validate_active_with(|_| Ok(())).is_err());
    state.note_push_constants(&l_pc);
    assert!(state.validate_active_with(|_| Ok(())).is_ok());

    state.reset();
    assert!(state.validate_index_buffer().is_err());
    assert!(state.needs_push_constants_zero(&l_pc));

    state.set_pipeline_layout(l_pc.clone());
    assert!(state.validate_active_with(|_| Ok(())).is_err());

    state.set_pipeline_layout(l_none.clone());
    assert!(state.validate_active_with(|_| Ok(())).is_ok());

    state.set_pipeline_layout(l_pc.clone());
    assert!(state.validate_active_with(|_| Ok(())).is_err());

    state.note_push_constants(&l_pc);
    assert!(!state.needs_push_constants_zero(&l_pc));
    assert!(state.validate_active_with(|_| Ok(())).is_ok());

    state.set_pipeline_layout(l_other.clone());
    assert!(state.validate_active_with(|_| Ok(())).is_err());
    state.note_push_constants(&l_other);
    assert!(state.validate_active_with(|_| Ok(())).is_ok());

    let required = (1u32 << 0) | (1u32 << 2);
    state.set_graphics_pipeline(l_none, required);
    assert!(state.validate_active_with(|_| Ok(())).is_err());
    state.set_vertex_buffer(0);
    assert!(state.validate_active_with(|_| Ok(())).is_err());
    state.set_vertex_buffer(2);
    assert!(state.validate_active_with(|_| Ok(())).is_ok());

    state.reset();
    state.set_graphics_pipeline(PcLayout { tag: 0, pc_size: 0 }, required);
    assert!(state.validate_active_with(|_| Ok(())).is_err());
    state.set_vertex_buffer(0);
    state.set_vertex_buffer(2);
    assert!(state.validate_active_with(|_| Ok(())).is_ok());

    state.clear_pipeline_layout();
    state.set_graphics_pipeline(PcLayout { tag: 0, pc_size: 0 }, required);
    assert!(state.validate_active_with(|_| Ok(())).is_err());
}
