//! GPU-free unit tests for [`DescriptorArena`] reverse chunk reuse and idle-rest trimming, plus
//! [`CommandPoolRecycler::take_excess`] wired alongside it in `sync/trim.rs`.

use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::vulkan::command::{CommandPoolRecycler, VulkanCommandPool};
use crate::vulkan::pipeline::PoolTrimState;
use crate::vulkan::{VulkanError, lock_unpoison, vk_ffi as vk};

use super::{DescriptorArena, MAX_SETS_PER_CHUNK, PoolChunk};

fn seed_chunks(arena: &DescriptorArena, specs: &[(u64, u64, u32)], next_id: u64) {
    let mut state = lock_unpoison(&arena.state);
    state.next_id = next_id;
    state.chunks = specs
        .iter()
        .map(|&(id, raw, live_sets)| PoolChunk {
            id,
            raw: vk::DescriptorPool::from_raw(raw),
            live_sets,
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
        .try_allocate_existing_with(|pool| {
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
            .try_allocate_existing_with(|pool| {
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
        .try_allocate_existing_with(|pool| {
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
        .try_allocate_existing_with(|pool| {
            visited.push(pool.as_raw());
            Err(vk::Result::ERROR_OUT_OF_POOL_MEMORY)
        })
        .expect("exhausted scan returns None");
    assert_eq!(exhausted, None);
    assert_eq!(visited, vec![33, 22, 11]);
    assert_eq!(chunk_live_counts(&arena), vec![(1, 6), (2, 4), (3, 3)]);

    // Fatal driver errors stop the scan immediately without probing older chunks.
    let mut visited = Vec::new();
    let fatal = arena.try_allocate_existing_with(|pool| {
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
