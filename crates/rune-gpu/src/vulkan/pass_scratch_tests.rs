//! Pure, GPU-free tests for pooled render-pass color-key scratch and inline `PassBindState`
//! dynamic-offset storage (`<= 4` inline vs `> 4` heap spill).

use rune_alloc::SmallVec;

use crate::types::TextureFormat;
use crate::vulkan::VulkanError;
use crate::vulkan::device::framebuffer_cache::VulkanFramebufferInner;
use crate::vulkan::pass_state::{
    BindGroupRef, DynamicBufferBinding, INLINE_DYNAMIC_OFFSETS, MAX_BIND_GROUPS, PassBindState,
    PipelineLayoutRef, validate_dynamic_buffer_offsets,
};
use crate::vulkan::pipeline::{ColorAttachmentKey, RenderPassKey};
use crate::vulkan::query::validate::INLINE_PASS_ATTACHMENTS;
use crate::vulkan::vk_ffi as vk;

use super::pass::{PassDedup, PtrRing};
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
    let key = RenderPassKey { color_attachments: color_keys, depth_stencil: None, fragment_density_map: None };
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

#[test]
fn pass_dedup_ring_inserts_dedups_evicts_fifo_and_resets() {
    use core::cell::Cell;

    struct Tracked<'a>(&'a Cell<usize>);
    impl Clone for Tracked<'_> {
        fn clone(&self) -> Self {
            self.0.set(self.0.get() + 1);
            Self(self.0)
        }
    }

    let mut ring: PtrRing<4> = PtrRing::default();
    assert_eq!((ring.len, ring.cursor), (0, 0));
    // Zero is a valid key rather than an empty sentinel.
    assert!(!ring.contains(0));
    assert!(ring.insert(0));
    assert_eq!((ring.len, ring.cursor), (1, 1));
    assert!(ring.contains(0));
    assert!(!ring.insert(0));
    assert_eq!((ring.len, ring.cursor), (1, 1));

    // Fill remaining slots; duplicate inserts must not advance the eviction cursor.
    assert!(ring.insert(0x10));
    assert!(ring.insert(0x20));
    assert!(ring.insert(0x30));
    assert_eq!((ring.len, ring.cursor), (4, 0));
    for _ in 0..3 {
        assert!(!ring.insert(0));
        assert!(!ring.insert(0x10));
    }
    assert_eq!(ring.cursor, 0);

    // Distinct inserts past capacity evict oldest-first and wrap cleanly across laps.
    assert!(ring.insert(0x40));
    assert!(!ring.contains(0) && ring.contains(0x10));
    assert_eq!(ring.cursor, 1);
    assert!(ring.insert(0x50));
    assert!(ring.insert(0x60));
    assert!(ring.insert(0x70));
    assert!(ring.insert(0x80));
    assert!(!ring.contains(0x40) && ring.contains(0x80));

    let clones = Cell::new(0);
    let item = Tracked(&clones);
    let mut kept = Vec::new();
    let mut push_ring: PtrRing<4> = PtrRing::new();
    for key in [1, 2, 1, 3, 2, 4, 3] {
        push_ring.push_dedup(&mut kept, key, &item);
    }
    assert_eq!((kept.len(), clones.get()), (4, 4));
    // Evicting key 1 and re-inserting it retains again rather than dropping an entry.
    push_ring.push_dedup(&mut kept, 5, &item);
    push_ring.push_dedup(&mut kept, 1, &item);
    assert_eq!((kept.len(), clones.get()), (6, 6));

    ring.clear();
    assert_eq!((ring.len, ring.cursor), (0, 0));
    assert!(!ring.contains(0x80) && ring.insert(0x80));

    let mut state = PassBindState::<TestLayout, TestGroup>::new();
    state.dedup = PassDedup::new();
    assert!(state.dedup.pipelines.insert(0x100));
    assert!(state.dedup.buffers.insert(0x200));
    assert!(state.dedup.bind_groups.insert(0x300));
    state.reset();
    assert!(!state.dedup.pipelines.contains(0x100));
    assert!(!state.dedup.buffers.contains(0x200));
    assert!(!state.dedup.bind_groups.contains(0x300));
}

#[test]
fn pass_bind_state_verified_readonly_sets_caches_and_invalidates() {
    #[derive(Clone)]
    struct RoLayout {
        sets: usize,
        tag: u32,
        pc_tag: u32,
        ptr_tag: u32,
    }
    #[derive(Clone)]
    struct RoGroup {
        id: u64,
        alloc: usize,
        tag: u32,
        read_only: bool,
        dyn_bindings: Vec<DynamicBufferBinding>,
    }
    impl BindGroupRef for RoGroup {
        type SetId = u64;
        type Layout = RoLayout;
        fn set_id(&self) -> u64 { self.id }
        fn alloc_id(&self) -> usize { self.alloc }
        fn is_read_only(&self) -> bool { self.read_only }
        fn validate_dynamic_offsets(&self, offs: &[u32]) -> Result<(), VulkanError> {
            validate_dynamic_buffer_offsets(&self.dyn_bindings, offs, 256, 32)
        }
        fn is_compatible_with_slot(&self, layout: &RoLayout, slot: usize) -> bool {
            slot < layout.sets && self.tag == layout.tag
        }
    }
    impl PipelineLayoutRef for RoLayout {
        type Group = RoGroup;
        fn set_count(&self) -> usize { self.sets }
        fn compatible_through(&self, other: &Self, s: usize) -> bool {
            self.pc_tag == other.pc_tag && self.tag == other.tag && s < self.sets && s < other.sets
        }
        fn compatible_for_push_constants(&self, other: &Self) -> bool { self.pc_tag == other.pc_tag }
        fn same_layout(&self, other: &Self) -> bool { self.ptr_tag == other.ptr_tag }
    }

    let dyn_b = DynamicBufferBinding { binding: 0, is_storage: false, base_offset: 0, bound_size: 64, buffer_size: 1024 };
    let ro0 = RoGroup { id: 1, alloc: 0x100, tag: 7, read_only: true, dyn_bindings: vec![dyn_b] };
    let ro0_alias = RoGroup { id: 1, alloc: 0x101, tag: 7, read_only: true, dyn_bindings: vec![dyn_b] };
    let ro1 = RoGroup { id: 2, alloc: 0x200, tag: 7, read_only: true, dyn_bindings: Vec::new() };
    let writable = RoGroup { id: 3, alloc: 0x300, tag: 7, read_only: false, dyn_bindings: Vec::new() };
    let l_two = RoLayout { sets: 2, tag: 7, pc_tag: 1, ptr_tag: 1 };
    let l_two_other = RoLayout { sets: 2, tag: 7, pc_tag: 1, ptr_tag: 2 };
    let l_two_disturb = RoLayout { sets: 2, tag: 7, pc_tag: 2, ptr_tag: 3 };
    let l_one = RoLayout { sets: 1, tag: 7, pc_tag: 1, ptr_tag: 4 };

    let mut state = PassBindState::<RoLayout, RoGroup>::new();
    state.set_graphics_pipeline(l_two.clone(), 0);
    state.set_bind_group(0, Some(&ro0), &[0]).expect("ro0");
    state.set_bind_group(1, Some(&ro1), &[]).expect("ro1");

    // Failed check never populates the cache.
    assert!(state.flush_graphics_for_test(|_| Err(VulkanError::InvalidArgument("layout")), |_, _, _, _| {}).is_err());
    assert_eq!(state.verified_readonly_sets, [None; MAX_BIND_GROUPS]);

    // First valid flush checks both slots and records both identities.
    let (mut checks, mut binds) = (0usize, 0usize);
    state.flush_graphics_for_test(|_| { checks += 1; Ok(()) }, |_, _, _, _| binds += 1).expect("flush 1");
    assert_eq!((checks, binds), (2, 2));
    assert_eq!(state.verified_readonly_sets[0], Some((1, 0x100)));
    assert_eq!(state.verified_readonly_sets[1], Some((2, 0x200)));

    // Pipeline switch flipping `graphics_clean` skips view checks for unchanged read-only sets.
    state.set_graphics_pipeline(l_two_other, 0);
    assert!(!state.is_graphics_clean());
    state.flush_graphics_for_test(|_| { checks += 1; Ok(()) }, |_, _, _, _| binds += 1).expect("flush 2");
    assert_eq!((checks, binds), (2, 2));

    // Incompatible push-constant layout still re-emits hardware binds while skipping view checks.
    state.set_graphics_pipeline(l_two_disturb, 0);
    state.flush_graphics_for_test(|_| { checks += 1; Ok(()) }, |_, _, _, _| binds += 1).expect("flush 3");
    assert_eq!((checks, binds), (2, 4));

    // Same read-only group with a new dynamic offset stays cached and still re-emits the bind.
    let mut last_offs = Vec::new();
    state.set_bind_group(0, Some(&ro0), &[256]).expect("ro0 offset");
    assert_eq!(state.verified_readonly_sets[0], Some((1, 0x100)));
    state.flush_graphics_for_test(
        |_| { checks += 1; Ok(()) },
        |_, _, _, offs| { binds += 1; last_offs = offs.to_vec(); },
    ).expect("flush 4");
    assert_eq!((checks, binds, last_offs.as_slice()), (2, 5, &[256u32][..]));

    // Distinct `alloc_id` on slot 0 invalidates only slot 0; slot 1 stays verified.
    state.set_bind_group(0, Some(&ro0_alias), &[0]).expect("ro0 alias");
    assert_eq!(state.verified_readonly_sets[0], None);
    assert_eq!(state.verified_readonly_sets[1], Some((2, 0x200)));
    state.flush_graphics_for_test(|_| { checks += 1; Ok(()) }, |_, _, _, _| binds += 1).expect("flush 5");
    assert_eq!(checks, 3);

    // Unbind and poison clear only the targeted slot.
    state.set_bind_group(0, None, &[]).expect("unbind 0");
    assert_eq!((state.verified_readonly_sets[0], state.verified_readonly_sets[1]), (None, Some((2, 0x200))));
    state.set_bind_group(0, Some(&ro0), &[0]).expect("rebind 0");
    state.flush_graphics_for_test(|_| { checks += 1; Ok(()) }, |_, _, _, _| {}).expect("flush 6");
    state.poison_bind_group(1).expect("poison 1");
    assert_eq!((state.verified_readonly_sets[0], state.verified_readonly_sets[1]), (Some((1, 0x100)), None));

    // Binding a non-read-only (`GENERAL`) group clears all cached slots and does not re-cache.
    state.set_bind_group(1, Some(&writable), &[]).expect("writable 1");
    assert_eq!(state.verified_readonly_sets, [None; MAX_BIND_GROUPS]);
    state.flush_graphics_for_test(|_| { checks += 1; Ok(()) }, |_, _, _, _| {}).expect("flush 7");
    assert_eq!(state.verified_readonly_sets, [None; MAX_BIND_GROUPS]);

    // Exposing a previously staged non-read-only slot via a 1 -> 2 pipeline switch clears slot 0.
    state.set_graphics_pipeline(l_one, 0);
    state.flush_graphics_for_test(|_| Ok(()), |_, _, _, _| {}).expect("flush 1-set");
    assert_eq!(state.verified_readonly_sets[0], Some((1, 0x100)));
    let before_checks = checks;
    state.set_graphics_pipeline(l_two, 0);
    state.flush_graphics_for_test(|_| { checks += 1; Ok(()) }, |_, _, _, _| {}).expect("flush 2-set");
    assert_eq!(checks - before_checks, 2);
    assert_eq!(state.verified_readonly_sets, [None; MAX_BIND_GROUPS]);

    // Explicit clear and pass reset clear all cached slots.
    state.set_bind_group(1, Some(&ro1), &[]).expect("ro1 again");
    state.flush_graphics_for_test(|_| Ok(()), |_, _, _, _| {}).expect("flush ro");
    state.clear_verified_readonly_sets();
    assert_eq!(state.verified_readonly_sets, [None; MAX_BIND_GROUPS]);
    state.set_bind_group(1, Some(&ro1), &[]).expect("ro1 re-stage");
    state.flush_graphics_for_test(|_| Ok(()), |_, _, _, _| {}).expect("flush ro 2");
    assert_eq!(state.verified_readonly_sets[1], Some((2, 0x200)));
    state.reset();
    assert_eq!(state.verified_readonly_sets, [None; MAX_BIND_GROUPS]);
}

#[test]
fn framebuffer_mark_used_is_monotonic_under_relaxed_guard() {
    let fb = VulkanFramebufferInner::new(vk::Framebuffer::from_raw(1));
    assert_eq!(fb.last_used_serial(), 0);
    fb.mark_used(0);
    assert_eq!(fb.last_used_serial(), 0);
    fb.mark_used(5);
    assert_eq!(fb.last_used_serial(), 5);
    fb.mark_used(5);
    fb.mark_used(3);
    fb.mark_used(0);
    assert_eq!(fb.last_used_serial(), 5);
    fb.mark_used(u64::MAX);
    fb.mark_used(42);
    assert_eq!(fb.last_used_serial(), u64::MAX);
}

#[test]
fn lavapipe_mrt_split_predicate_targets_only_mesa_cpu_and_multi_slot_passes() {
    use crate::types::DeviceType;
    use super::pass::{MESA_VENDOR_ID, needs_lavapipe_mrt_split, should_split_before_render_pass};

    assert!(needs_lavapipe_mrt_split(MESA_VENDOR_ID, DeviceType::Cpu));
    assert!(!needs_lavapipe_mrt_split(MESA_VENDOR_ID, DeviceType::DiscreteGpu));
    assert!(!needs_lavapipe_mrt_split(MESA_VENDOR_ID, DeviceType::IntegratedGpu));
    assert!(!needs_lavapipe_mrt_split(MESA_VENDOR_ID, DeviceType::VirtualGpu));
    assert!(!needs_lavapipe_mrt_split(MESA_VENDOR_ID, DeviceType::Other));
    for vendor in [0x1002, 0x10DE, 0x8086, 0x1AE0, 0x5143, 0x13B5] {
        assert!(!needs_lavapipe_mrt_split(vendor, DeviceType::Cpu));
        assert!(!needs_lavapipe_mrt_split(vendor, DeviceType::DiscreteGpu));
    }

    assert!(!should_split_before_render_pass(false, 0));
    assert!(!should_split_before_render_pass(false, 1));
    assert!(!should_split_before_render_pass(false, 2));
    assert!(!should_split_before_render_pass(true, 0));
    assert!(!should_split_before_render_pass(true, 1));
    assert!(should_split_before_render_pass(true, 2));
    assert!(should_split_before_render_pass(true, 4));
}

#[test]
fn rotate_command_buffer_handles_success_and_error_paths_and_clears_uses() {
    use super::pass::rotate_command_buffer_with;
    use super::scratch::EncoderUses;

    let cb1 = vk::CommandBuffer::from_raw(1);
    let cb2 = vk::CommandBuffer::from_raw(2);
    let cb3 = vk::CommandBuffer::from_raw(3);

    // Happy path: prev moves to prefix_cbs, active becomes next, split flag clears.
    let (mut active, mut recording) = (cb1, true);
    let mut uses = EncoderUses::default();
    uses.needs_mrt_cb_split = true;
    assert!(!uses.is_empty());
    let mut discarded = Vec::new();
    let mut ended = Vec::new();
    rotate_command_buffer_with(
        &mut active, &mut recording, &mut uses, &mut discarded, cb2,
        |_| Ok(()),
        |cb| { ended.push(cb); Ok(()) },
    ).expect("rotate ok");
    assert_eq!(active, cb2);
    assert!(recording);
    assert_eq!(uses.prefix_cbs, vec![cb1]);
    assert!(!uses.needs_mrt_cb_split);
    assert!(!uses.is_empty());
    assert!(discarded.is_empty());
    assert_eq!(ended, vec![cb1]);

    // Begin failure: next is discarded, active stays recording, split flag remains armed.
    uses.needs_mrt_cb_split = true;
    let err = rotate_command_buffer_with(
        &mut active, &mut recording, &mut uses, &mut discarded, cb3,
        |_| Err(vk::Result::ERROR_OUT_OF_HOST_MEMORY),
        |_| panic!("end must not run when begin fails"),
    );
    assert!(err.is_err());
    assert_eq!(active, cb2);
    assert!(recording);
    assert!(uses.needs_mrt_cb_split);
    assert_eq!(uses.prefix_cbs, vec![cb1]);
    assert_eq!(discarded, vec![cb3]);

    // End(prev) failure: next is ended and discarded, recording becomes false, prev not prefixed.
    discarded.clear();
    ended.clear();
    let err = rotate_command_buffer_with(
        &mut active, &mut recording, &mut uses, &mut discarded, cb3,
        |_| Ok(()),
        |cb| {
            ended.push(cb);
            if cb == cb2 { Err(vk::Result::ERROR_OUT_OF_HOST_MEMORY) } else { Ok(()) }
        },
    );
    assert!(err.is_err());
    assert_eq!(active, cb2);
    assert!(!recording);
    assert_eq!(ended, vec![cb2, cb3]);
    assert_eq!(discarded, vec![cb3]);
    assert_eq!(uses.prefix_cbs, vec![cb1]);

    // Non-recording guard: discards next without calling begin or end.
    discarded.clear();
    let err = rotate_command_buffer_with(
        &mut active, &mut recording, &mut uses, &mut discarded, cb3,
        |_| panic!("begin must not run when not recording"),
        |_| panic!("end must not run when not recording"),
    );
    assert!(err.is_err());
    assert_eq!(discarded, vec![cb3]);

    // EncoderUses::clear() resets both prefix_cbs and needs_mrt_cb_split for pooled reuse.
    uses.needs_mrt_cb_split = true;
    uses.clear();
    assert!(uses.is_empty());
    assert!(uses.prefix_cbs.is_empty());
    assert!(!uses.needs_mrt_cb_split);
}
