//! GPU-free unit tests for [`DescriptorArena`] reverse chunk reuse and idle-rest trimming, plus
//! [`CommandPoolRecycler::take_excess`] wired alongside it in `sync/trim.rs`.

use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::vulkan::command::{CommandPoolRecycler, MAX_IDLE_COMMAND_POOLS, VulkanCommandPool};
use crate::vulkan::pipeline::PoolTrimState;
use crate::vulkan::{VulkanError, lock_unpoison, vk_ffi as vk};

use super::{
    DescriptorArena, MAX_SETS_PER_CHUNK, PoolChunk, plan_bind_group_layout_bindings,
};
use crate::types::{
    BindGroupLayoutEntry, BindingType, BufferBindingType, ShaderStages, TextureSampleType,
    TextureViewDimension,
};
use core::num::NonZeroU32;

fn seed_chunks(arena: &DescriptorArena, specs: &[(u64, u64, u32)], next_id: u64) {
    let mut state = lock_unpoison(&arena.state);
    state.next_id = next_id;
    state.chunks = specs
        .iter()
        .map(|&(id, raw, live_sets)| PoolChunk {
            id,
            raw: vk::DescriptorPool::from_raw(raw),
            live_sets,
            has_combined: false,
        })
        .collect();
}

fn chunk_live_counts(arena: &DescriptorArena) -> Vec<(u64, u32)> {
    lock_unpoison(&arena.state).chunks.iter().map(|c| (c.id, c.live_sets)).collect()
}

fn dummy_command_pool(raw_id: u64) -> VulkanCommandPool {
    VulkanCommandPool {
        raw: vk::CommandPool::from_raw(raw_id),
        family_index: 0,
        free: Vec::new(),
        discarded: Vec::new(),
        submitted: Vec::new(),
        pool_trim: PoolTrimState::Calm,
        current_submission_commands: 0,
    }
}

#[test]
fn allocate_scans_reverse_skips_full_and_reuses_earlier_chunk_id() {
    let arena = DescriptorArena::new();
    seed_chunks(
        &arena,
        &[
            (10, 100, 1),
            (20, 200, MAX_SETS_PER_CHUNK),
            (30, 300, MAX_SETS_PER_CHUNK + 1),
        ],
        31,
    );

    let mut visited = Vec::new();
    let got = arena
        .try_allocate_existing_with(false, |pool| {
            visited.push(pool.as_raw());
            Ok(vk::DescriptorSet::from_raw(777))
        })
        .expect("under-capacity earlier chunk should satisfy allocation");

    assert_eq!(got, Some((10, vk::DescriptorSet::from_raw(777))));
    assert_eq!(visited, vec![100]);
    assert_eq!(
        chunk_live_counts(&arena),
        vec![(10, 2), (20, MAX_SETS_PER_CHUNK), (30, MAX_SETS_PER_CHUNK + 1)],
    );
}

#[test]
fn allocate_falls_through_on_pool_exhaustion_and_aborts_on_fatal_error() {
    let empty = DescriptorArena::new();
    let mut visited = Vec::new();
    assert_eq!(
        empty
            .try_allocate_existing_with(false, |pool| {
                visited.push(pool.as_raw());
                Ok(vk::DescriptorSet::from_raw(1))
            })
            .expect("empty arena returns None"),
        None,
    );
    assert!(visited.is_empty());

    let arena = DescriptorArena::new();
    seed_chunks(&arena, &[(1, 11, 5), (2, 22, 4), (3, 33, 3)], 4);

    let mut visited = Vec::new();
    let got = arena
        .try_allocate_existing_with(false, |pool| {
            let raw = pool.as_raw();
            visited.push(raw);
            match raw {
                33 => Err(vk::Result::ERROR_OUT_OF_POOL_MEMORY),
                22 => Err(vk::Result::ERROR_FRAGMENTED_POOL),
                11 => Ok(vk::DescriptorSet::from_raw(99)),
                other => panic!("unexpected pool {other}"),
            }
        })
        .expect("fallback chunk should succeed");
    assert_eq!(got, Some((1, vk::DescriptorSet::from_raw(99))));
    assert_eq!(visited, vec![33, 22, 11]);
    assert_eq!(chunk_live_counts(&arena), vec![(1, 6), (2, 4), (3, 3)]);

    // When every under-capacity chunk rejects for pool exhaustion/fragmentation, return `None`
    // so `allocate` creates a fresh `VkDescriptorPool` outside `self.state`.
    let mut visited = Vec::new();
    let exhausted = arena
        .try_allocate_existing_with(false, |pool| {
            visited.push(pool.as_raw());
            Err(vk::Result::ERROR_OUT_OF_POOL_MEMORY)
        })
        .expect("exhausted scan returns None");
    assert_eq!(exhausted, None);
    assert_eq!(visited, vec![33, 22, 11]);
    assert_eq!(chunk_live_counts(&arena), vec![(1, 6), (2, 4), (3, 3)]);

    // Fatal driver errors stop the scan immediately without probing older chunks.
    let mut visited = Vec::new();
    let fatal = arena.try_allocate_existing_with(false, |pool| {
        let raw = pool.as_raw();
        visited.push(raw);
        if raw == 33 {
            Err(vk::Result::ERROR_OUT_OF_POOL_MEMORY)
        } else {
            Err(vk::Result::ERROR_OUT_OF_HOST_MEMORY)
        }
    });
    assert!(matches!(fatal, Err(VulkanError::OutOfMemory)));
    assert_eq!(visited, vec![33, 22]);
    assert_eq!(chunk_live_counts(&arena), vec![(1, 6), (2, 4), (3, 3)]);
}

#[test]
fn allocate_isolates_combined_image_sampler_chunks() {
    let arena = DescriptorArena::new();
    {
        let mut state = lock_unpoison(&arena.state);
        state.next_id = 3;
        state.chunks = vec![
            PoolChunk { id: 1, raw: vk::DescriptorPool::from_raw(10), live_sets: 0, has_combined: false },
            PoolChunk { id: 2, raw: vk::DescriptorPool::from_raw(20), live_sets: 0, has_combined: true },
        ];
    }
    let mut visited = Vec::new();
    let got_std = arena
        .try_allocate_existing_with(false, |pool| {
            visited.push(pool.as_raw());
            Ok(vk::DescriptorSet::from_raw(101))
        })
        .expect("standard allocation");
    assert_eq!(got_std, Some((1, vk::DescriptorSet::from_raw(101))));
    assert_eq!(visited, vec![10]);

    visited.clear();
    let got_comb = arena
        .try_allocate_existing_with(true, |pool| {
            visited.push(pool.as_raw());
            Ok(vk::DescriptorSet::from_raw(202))
        })
        .expect("combined allocation");
    assert_eq!(got_comb, Some((2, vk::DescriptorSet::from_raw(202))));
    assert_eq!(visited, vec![20]);
}

#[test]
fn take_empty_pools_preserves_active_chunks_and_reclaims_empty_at_rest() {
    let arena = DescriptorArena::new();
    let active_empty = arena.take_empty_pools(false);
    let rest_empty = arena.take_empty_pools(true);
    assert!(active_empty.is_empty() && active_empty.capacity() == 0);
    assert!(rest_empty.is_empty() && rest_empty.capacity() == 0);

    seed_chunks(&arena, &[(1, 11, 0), (2, 22, 2), (3, 33, 0)], 4);

    // `!rest` returns immediately without locking `self.state` or removing the warm tail chunk.
    let guard = lock_unpoison(&arena.state);
    let skipped = arena.take_empty_pools(false);
    assert!(skipped.is_empty() && skipped.capacity() == 0);
    drop(guard);
    assert_eq!(arena.live_chunk_count(), 3);

    // `rest` removes every `live_sets == 0` chunk, preserves surviving chunk IDs, and unlocks
    // `self.state` before returning the handles to destroy.
    let dead = arena.take_empty_pools(true);
    assert_eq!(arena.live_chunk_count(), 1);
    assert_eq!(chunk_live_counts(&arena), vec![(2, 2)]);
    assert_eq!(dead, vec![vk::DescriptorPool::from_raw(11), vk::DescriptorPool::from_raw(33)]);
    drop(dead);

    // Calling again when all remaining chunks are live does not allocate a return buffer.
    let none = arena.take_empty_pools(true);
    assert!(none.is_empty() && none.capacity() == 0);

    // Draining the final empty chunk shrinks `chunks` backing storage and keeps `next_id` monotonic.
    lock_unpoison(&arena.state).chunks[0].live_sets = 0;
    let final_dead = arena.take_empty_pools(true);
    assert_eq!(final_dead, vec![vk::DescriptorPool::from_raw(22)]);
    assert_eq!(arena.live_chunk_count(), 0);
    let state = lock_unpoison(&arena.state);
    assert_eq!(state.chunks.capacity(), 0);
    assert_eq!(state.next_id, 4);
    drop(state);

    // Poisoned mutex still recovers cleanly via `lock_unpoison`.
    seed_chunks(&arena, &[(4, 44, 0)], 5);
    assert!(catch_unwind(AssertUnwindSafe(|| {
        let _guard = lock_unpoison(&arena.state);
        panic!("poison");
    }))
    .is_err());
    assert_eq!(arena.take_empty_pools(true), vec![vk::DescriptorPool::from_raw(44)]);
}

#[test]
fn command_pool_recycler_take_excess_trims_to_keep_and_releases_lock() {
    let recycler = CommandPoolRecycler::default();
    let e0 = recycler.take_excess(0);
    let e1 = recycler.take_excess(1);
    assert!(e0.is_empty() && e0.capacity() == 0);
    assert!(e1.is_empty() && e1.capacity() == 0);

    for id in 1..=4u64 {
        recycler.push_for_test(dummy_command_pool(id));
    }
    let noop_eq = recycler.take_excess(4);
    let noop_gt = recycler.take_excess(8);
    assert!(noop_eq.is_empty() && noop_eq.capacity() == 0);
    assert!(noop_gt.is_empty() && noop_gt.capacity() == 0);
    assert_eq!(recycler.len(), 4);

    // Soft trim retains `keep = 1` and unlocks `self.pools` before the caller destroys excess pools.
    let soft = recycler.take_excess(1);
    assert_eq!(recycler.len(), 1);
    let soft_ids: Vec<u64> = soft.iter().map(|p| p.raw.as_raw()).collect();
    assert_eq!(soft_ids, vec![2, 3, 4]);
    drop(soft);

    let already_trimmed = recycler.take_excess(1);
    assert!(already_trimmed.is_empty() && already_trimmed.capacity() == 0);

    // Rest trim (`keep = 0`, also used by `destroy_all`) drains the final pool.
    let rest = recycler.take_excess(0);
    assert_eq!(recycler.len(), 0);
    let rest_ids: Vec<u64> = rest.iter().map(|p| p.raw.as_raw()).collect();
    assert_eq!(rest_ids, vec![1]);
    drop(rest);
}

#[test]
fn command_pool_recycler_retains_up_to_cap_and_destroys_overflow_without_reset() {
    let recycler = CommandPoolRecycler::default();
    let mut reset_ids = Vec::new();
    let mut destroyed_ids = Vec::new();

    // Multi-surface / batched in-flight submissions (>4, up to 16) recycle without destroying pools.
    assert_eq!(MAX_IDLE_COMMAND_POOLS, 16);
    for id in 1..=(MAX_IDLE_COMMAND_POOLS as u64) {
        recycler.recycle_with(
            dummy_command_pool(id),
            |p| reset_ids.push(p.raw.as_raw()),
            |p| destroyed_ids.push(p.raw.as_raw()),
        );
    }
    assert_eq!(recycler.len(), MAX_IDLE_COMMAND_POOLS);
    assert_eq!(reset_ids, (1..=(MAX_IDLE_COMMAND_POOLS as u64)).collect::<Vec<_>>());
    assert!(destroyed_ids.is_empty());

    // Overflow beyond `MAX_IDLE_COMMAND_POOLS` is destroyed directly without resetting it first.
    let overflow_id = (MAX_IDLE_COMMAND_POOLS as u64) + 1;
    recycler.recycle_with(
        dummy_command_pool(overflow_id),
        |p| reset_ids.push(p.raw.as_raw()),
        |p| destroyed_ids.push(p.raw.as_raw()),
    );
    assert_eq!(recycler.len(), MAX_IDLE_COMMAND_POOLS);
    assert_eq!(reset_ids.len(), MAX_IDLE_COMMAND_POOLS);
    assert_eq!(destroyed_ids, vec![overflow_id]);

    // Popping a pool LIFO drops below the cap so the next recycled pool is retained again.
    let popped = recycler.pop_idle().expect("recycler should pop LIFO");
    assert_eq!(popped.raw.as_raw(), MAX_IDLE_COMMAND_POOLS as u64);
    assert_eq!(recycler.len(), MAX_IDLE_COMMAND_POOLS - 1);

    let refill_id = overflow_id + 1;
    recycler.recycle_with(
        dummy_command_pool(refill_id),
        |p| reset_ids.push(p.raw.as_raw()),
        |p| destroyed_ids.push(p.raw.as_raw()),
    );
    assert_eq!(recycler.len(), MAX_IDLE_COMMAND_POOLS);
    assert_eq!(reset_ids.last().copied(), Some(refill_id));
    assert_eq!(destroyed_ids, vec![overflow_id]);

    // Soft trim (`keep = 1`) and full rest (`keep = 0`) still drop excess pools and clear the cap latch.
    let soft = recycler.take_excess(1);
    assert_eq!(soft.len(), MAX_IDLE_COMMAND_POOLS - 1);
    assert_eq!(recycler.len(), 1);
    let after_trim_id = refill_id + 1;
    recycler.recycle_with(
        dummy_command_pool(after_trim_id),
        |p| reset_ids.push(p.raw.as_raw()),
        |p| destroyed_ids.push(p.raw.as_raw()),
    );
    assert_eq!(recycler.len(), 2);
    assert_eq!(destroyed_ids, vec![overflow_id]);

    let rest = recycler.take_excess(0);
    assert_eq!(rest.len(), 2);
    assert_eq!(recycler.len(), 0);
}

fn uniform_entry(binding: u32, has_dynamic_offset: bool) -> BindGroupLayoutEntry {
    BindGroupLayoutEntry {
        binding,
        visibility: ShaderStages::FRAGMENT,
        ty: BindingType::Buffer {
            ty: BufferBindingType::Uniform,
            has_dynamic_offset,
            min_binding_size: None,
        },
        count: None,
    }
}

fn external_entry(binding: u32) -> BindGroupLayoutEntry {
    BindGroupLayoutEntry {
        binding,
        visibility: ShaderStages::FRAGMENT,
        ty: BindingType::ExternalTexture,
        count: None,
    }
}

#[test]
fn plan_bind_group_layout_rejects_duplicates_and_synthetic_overflow() {
    // Adjacent and non-adjacent duplicate bindings are rejected.
    let dup_adj = plan_bind_group_layout_bindings(&[uniform_entry(0, false), uniform_entry(0, false)], false);
    assert!(matches!(dup_adj, Err(VulkanError::InvalidArgument(_))));

    let dup_non_adj = plan_bind_group_layout_bindings(
        &[uniform_entry(2, false), uniform_entry(5, false), uniform_entry(2, true)],
        false,
    );
    assert!(matches!(dup_non_adj, Err(VulkanError::InvalidArgument(_))));

    // `u32::MAX` without ExternalTexture needs no synthetic binding and succeeds.
    let max_no_ext = plan_bind_group_layout_bindings(&[uniform_entry(0, true), uniform_entry(u32::MAX, false)], false)
        .expect("u32::MAX without ExternalTexture should succeed");
    assert_eq!(max_no_ext.dynamic_offset_count, 1);
    assert_eq!(max_no_ext.vk_bindings.len(), 2);
    assert!(max_no_ext.external_params_bindings.is_empty());

    // `u32::MAX` with ExternalTexture (either as the ExternalTexture or as a sibling) overflows.
    let ext_at_max = plan_bind_group_layout_bindings(&[external_entry(u32::MAX)], false);
    assert!(matches!(ext_at_max, Err(VulkanError::InvalidArgument(_))));

    let sibling_at_max =
        plan_bind_group_layout_bindings(&[external_entry(0), uniform_entry(u32::MAX, false)], false);
    assert!(matches!(sibling_at_max, Err(VulkanError::InvalidArgument(_))));

    // Single ExternalTexture with max == u32::MAX - 1 fits its companion buffer at u32::MAX.
    let one_at_max_minus_1 = plan_bind_group_layout_bindings(&[external_entry(u32::MAX - 1)], false)
        .expect("single ExternalTexture at u32::MAX - 1 should fit companion at u32::MAX");
    assert_eq!(one_at_max_minus_1.external_params_bindings.as_slice(), &[(u32::MAX - 1, u32::MAX)]);
    assert_eq!(one_at_max_minus_1.vk_bindings.len(), 2);
    assert_eq!(one_at_max_minus_1.vk_bindings[0].binding, u32::MAX - 1);
    assert_eq!(one_at_max_minus_1.vk_bindings[0].descriptor_count, 3);
    assert_eq!(one_at_max_minus_1.vk_bindings[1].binding, u32::MAX);
    assert_eq!(one_at_max_minus_1.vk_bindings[1].descriptor_type, vk::DescriptorType::UNIFORM_BUFFER);

    // Two ExternalTexture entries with max == u32::MAX - 1 overflow on the second companion slot.
    let two_at_max_minus_1 =
        plan_bind_group_layout_bindings(&[external_entry(0), external_entry(u32::MAX - 1)], false);
    assert!(matches!(two_at_max_minus_1, Err(VulkanError::InvalidArgument(_))));

    // Two ExternalTexture entries with max == u32::MAX - 2 allocate distinct companion slots.
    let two_at_max_minus_2 =
        plan_bind_group_layout_bindings(&[external_entry(0), external_entry(u32::MAX - 2)], false)
            .expect("two ExternalTextures at u32::MAX - 2 should allocate u32::MAX - 1 and u32::MAX");
    assert_eq!(
        two_at_max_minus_2.external_params_bindings.as_slice(),
        &[(0, u32::MAX - 1), (u32::MAX - 2, u32::MAX)],
    );

    // Binding arrays of ExternalTexture are rejected, while normal texture arrays still gate PARTIALLY_BOUND.
    let ext_array = plan_bind_group_layout_bindings(
        &[BindGroupLayoutEntry { count: NonZeroU32::new(2), ..external_entry(0) }],
        true,
    );
    assert!(matches!(ext_array, Err(VulkanError::InvalidArgument(_))));

    let tex_array = plan_bind_group_layout_bindings(
        &[BindGroupLayoutEntry {
            binding: 0,
            visibility: ShaderStages::FRAGMENT,
            ty: BindingType::Texture {
                sample_type: TextureSampleType::Float { filterable: true },
                view_dimension: TextureViewDimension::D2,
                multisampled: false,
            },
            count: NonZeroU32::new(4),
        }],
        true,
    )
    .expect("texture array should still succeed");
    assert!(tex_array.needs_indexing_flags);
    assert_eq!(tex_array.binding_flags[0], vk::DescriptorBindingFlags::PARTIALLY_BOUND);
}
