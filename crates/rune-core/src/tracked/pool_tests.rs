use std::panic::{AssertUnwindSafe, catch_unwind};

use super::{
    MAX_POOLED_FRAME_CAP, MAX_POOLED_FRAMES, Paused, READS, RECORDING, ReadScope, RecordedDep,
    Tracked, all_hold_generational, shrink_tracked_slab,
};

#[test]
fn read_frames_are_reused_across_repeated_and_nested_scopes_without_leaking() {
    std::thread::spawn(|| {
        let a = Tracked::new(1u32);
        let b = Tracked::new(2u32);
        let c = Tracked::new(3u32);
        let sel_a = crate::Selector::computed(|| 11u32);
        let sel_b = crate::Selector::computed(|| 22u32);
        // Warm both selectors once so subsequent reads hit their cached value without pushing a
        // third temporary `ReadScope`, then clear the pool so frame slot counts start at zero.
        assert_eq!(*sel_a.read(), 11);
        assert_eq!(*sel_b.read(), 22);
        shrink_tracked_slab();

        let mut outer_states = Vec::with_capacity(8);
        let mut outer_deps: Vec<RecordedDep> = Vec::with_capacity(4);
        let outer_states_ptr = outer_states.as_ptr();
        let outer_deps_ptr = outer_deps.as_ptr();
        let mut inner_states = Vec::with_capacity(8);
        let mut inner_deps: Vec<RecordedDep> = Vec::with_capacity(4);

        let outer = ReadScope::new();
        let _ = *a;
        assert_eq!(*sel_a.read(), 11);
        let inner = ReadScope::new();
        let _ = *b;
        assert_eq!(*sel_b.read(), 22);

        let (depth, pool_len, outer_keys_ptr, inner_keys_ptr) = READS.with(|r| {
            let stack = r.borrow();
            (
                stack.depth,
                stack.frames.len(),
                stack.frames[0].keys.as_ptr(),
                stack.frames[1].keys.as_ptr(),
            )
        });
        assert_eq!(depth, 2);
        assert_eq!(pool_len, 2);

        inner.finish_generational_into(&mut inner_states, &mut inner_deps);
        READS.with(|r| {
            let stack = r.borrow();
            assert_eq!(stack.depth, 1);
            assert_eq!(stack.frames.len(), 2);
            assert!(stack.frames[1].keys.is_empty());
            assert!(stack.frames[1].deps.is_empty());
        });
        assert_eq!(inner_states, vec![(Tracked::packed_key(&b), 0)]);
        assert_eq!(
            inner_deps.iter().map(RecordedDep::id).collect::<Vec<_>>(),
            vec![sel_b.id()]
        );

        outer.finish_generational_into(&mut outer_states, &mut outer_deps);
        READS.with(|r| {
            let stack = r.borrow();
            assert_eq!(stack.depth, 0);
            assert_eq!(stack.frames.len(), 2);
            assert!(stack.frames[0].keys.is_empty());
            assert!(stack.frames[0].deps.is_empty());
        });
        assert_eq!(outer_states, vec![(Tracked::packed_key(&a), 0)]);
        assert_eq!(
            outer_deps.iter().map(RecordedDep::id).collect::<Vec<_>>(),
            vec![sel_a.id()]
        );
        assert_eq!(outer_states.as_ptr(), outer_states_ptr);
        assert_eq!(outer_deps.as_ptr(), outer_deps_ptr);

        // Second nested build reuses the exact same pooled frame backing buffers and leaks no
        // stale keys or selector deps from the first build.
        inner_states.clear();
        inner_deps.clear();
        let outer2 = ReadScope::new();
        let _ = *c;
        let inner2 = ReadScope::new();
        let _ = *c;
        READS.with(|r| {
            let stack = r.borrow();
            assert_eq!(stack.depth, 2);
            assert_eq!(stack.frames.len(), 2);
            assert_eq!(stack.frames[0].keys.as_ptr(), outer_keys_ptr);
            assert_eq!(stack.frames[1].keys.as_ptr(), inner_keys_ptr);
        });
        inner2.finish_generational_into(&mut inner_states, &mut inner_deps);
        assert_eq!(inner_states, vec![(Tracked::packed_key(&c), 0)]);
        assert!(inner_deps.is_empty());

        // `finish_generational_into` appends without clearing pre-existing caller entries (used
        // when nested memos have already populated `reads.states` / `reads.deps`).
        outer2.finish_generational_into(&mut outer_states, &mut outer_deps);
        assert_eq!(
            outer_states,
            vec![(Tracked::packed_key(&a), 0), (Tracked::packed_key(&c), 0)]
        );
        assert_eq!(
            outer_deps.iter().map(RecordedDep::id).collect::<Vec<_>>(),
            vec![sel_a.id()]
        );
        assert_eq!(outer_states.as_ptr(), outer_states_ptr);
        assert_eq!(outer_deps.as_ptr(), outer_deps_ptr);

        // Empty scope does not allocate into fresh caller buffers.
        let mut empty_states = Vec::new();
        let mut empty_deps = Vec::new();
        ReadScope::new().finish_generational_into(&mut empty_states, &mut empty_deps);
        assert_eq!(empty_states.capacity(), 0);
        assert_eq!(empty_deps.capacity(), 0);

        // `Paused` suppresses reads into the outer slot while allowing a nested scope to record
        // into the next pooled slot, then resumes recording into the outer slot.
        let outer3 = ReadScope::new();
        let _ = *a;
        let paused = Paused::new();
        let _ = *b;
        let nested = ReadScope::new();
        let _ = *c;
        let mut nested_states = Vec::new();
        let mut nested_deps = Vec::new();
        nested.finish_generational_into(&mut nested_states, &mut nested_deps);
        assert_eq!(nested_states, vec![(Tracked::packed_key(&c), 0)]);
        assert!(nested_deps.is_empty());
        drop(paused);
        let _ = *c;
        let mut resumed_states = Vec::new();
        let mut resumed_deps = Vec::new();
        outer3.finish_generational_into(&mut resumed_states, &mut resumed_deps);
        let mut expected = vec![(Tracked::packed_key(&a), 0), (Tracked::packed_key(&c), 0)];
        expected.sort_unstable();
        assert_eq!(resumed_states, expected);
        assert!(resumed_deps.is_empty());
    })
    .join()
    .expect("read frame reuse test thread panicked");
}

#[test]
fn early_drop_and_panic_unwind_restore_depth_and_clear_frame() {
    std::thread::spawn(|| {
        let a = Tracked::new(10u32);
        let b = Tracked::new(20u32);
        let c = Tracked::new(30u32);
        let sel = crate::Selector::computed(|| 7u32);
        assert_eq!(*sel.read(), 7);

        let outer = ReadScope::new();
        let _ = *a;

        let early = ReadScope::new();
        let _ = *b;
        assert_eq!(*sel.read(), 7);
        drop(early);

        READS.with(|r| {
            let stack = r.borrow();
            assert_eq!(stack.depth, 1);
            assert!(stack.frames[1].keys.is_empty());
            assert!(stack.frames[1].deps.is_empty());
        });
        assert_eq!(RECORDING.get(), 1);

        let panicked = catch_unwind(AssertUnwindSafe(|| {
            let _guard = ReadScope::new();
            let _ = *b;
            assert_eq!(*sel.read(), 7);
            panic!("intentional unwind inside ReadScope");
        }));
        assert!(panicked.is_err());

        READS.with(|r| {
            let stack = r.borrow();
            assert_eq!(stack.depth, 1);
            assert!(stack.frames[1].keys.is_empty());
            assert!(stack.frames[1].deps.is_empty());
        });
        assert_eq!(RECORDING.get(), 1);

        let next = ReadScope::new();
        let _ = *c;
        let mut next_states = Vec::new();
        let mut next_deps = Vec::new();
        next.finish_generational_into(&mut next_states, &mut next_deps);
        assert_eq!(next_states, vec![(Tracked::packed_key(&c), 0)]);
        assert!(next_deps.is_empty());

        let (outer_states, outer_deps) = outer.finish_generational_with_deps();
        assert_eq!(outer_states, vec![(Tracked::packed_key(&a), 0)]);
        assert!(outer_deps.is_empty());
        READS.with(|r| assert_eq!(r.borrow().depth, 0));
        assert_eq!(RECORDING.get(), 0);
    })
    .join()
    .expect("early drop and unwind test thread panicked");
}

#[test]
fn record_key_dedups_consecutive_duplicates_and_finish_dedups_non_consecutive() {
    std::thread::spawn(|| {
        let a = Tracked::new(1u32);
        let b = Tracked::new(2u32);

        let scope = ReadScope::new();
        for _ in 0..5 {
            let _ = *a;
        }
        READS.with(|r| assert_eq!(r.borrow().frames[0].keys.len(), 1));
        for _ in 0..3 {
            let _ = *b;
        }
        READS.with(|r| assert_eq!(r.borrow().frames[0].keys.len(), 2));
        for _ in 0..2 {
            let _ = *a;
        }
        READS.with(|r| assert_eq!(r.borrow().frames[0].keys.len(), 3));

        let mut states = Vec::new();
        let mut deps = Vec::new();
        scope.finish_generational_into(&mut states, &mut deps);
        let mut expected = vec![(Tracked::packed_key(&a), 0), (Tracked::packed_key(&b), 0)];
        expected.sort_unstable();
        assert_eq!(states, expected);
        assert_eq!(states.capacity(), 2);
        assert!(deps.is_empty());
        assert_eq!(deps.capacity(), 0);
        assert!(all_hold_generational(&states));
    })
    .join()
    .expect("record_key dedup test thread panicked");
}

#[test]
fn frame_pool_caps_burst_and_shrink_tracked_slab_trims_active_and_idle() {
    std::thread::spawn(|| {
        let cells: Vec<Tracked<u32>> = (0..(MAX_POOLED_FRAME_CAP + 16) as u32)
            .map(Tracked::new)
            .collect();

        // Deep nesting burst truncates back to `MAX_POOLED_FRAMES` once idle.
        let mut scopes = Vec::new();
        for _ in 0..(MAX_POOLED_FRAMES + 6) {
            scopes.push(ReadScope::new());
        }
        READS.with(|r| {
            let stack = r.borrow();
            assert_eq!(stack.depth, MAX_POOLED_FRAMES + 6);
            assert_eq!(stack.frames.len(), MAX_POOLED_FRAMES + 6);
        });
        while let Some(scope) = scopes.pop() {
            let _ = scope.finish_generational();
        }
        READS.with(|r| {
            let stack = r.borrow();
            assert_eq!(stack.depth, 0);
            assert_eq!(stack.frames.len(), MAX_POOLED_FRAMES);
            assert_eq!(stack.frames.capacity(), MAX_POOLED_FRAMES);
        });

        // Wide single-frame burst shrinks back to `MAX_POOLED_FRAME_CAP` on pop.
        let wide = ReadScope::new();
        for cell in &cells {
            let _ = **cell;
        }
        let _ = wide.finish_generational();
        READS.with(|r| {
            let stack = r.borrow();
            assert_eq!(stack.depth, 0);
            assert!(stack.frames[0].keys.is_empty());
            assert!(stack.frames[0].keys.capacity() <= MAX_POOLED_FRAME_CAP);
        });

        // Shrinking while active truncates only inactive frames and trims slack on active ones.
        let active = ReadScope::new();
        let _ = *cells[0];
        let inner_a = ReadScope::new();
        let inner_b = ReadScope::new();
        drop(inner_b);
        drop(inner_a);
        READS.with(|r| r.borrow_mut().frames[0].keys.reserve(32));
        shrink_tracked_slab();
        READS.with(|r| {
            let stack = r.borrow();
            assert_eq!(stack.depth, 1);
            assert_eq!(stack.frames.len(), 1);
            assert_eq!(stack.frames[0].keys.len(), 1);
            assert_eq!(stack.frames[0].keys.capacity(), 1);
        });
        assert_eq!(
            active.finish_generational(),
            vec![(Tracked::packed_key(&cells[0]), 0)]
        );

        // Concurrent borrow of `READS` skips trimming without panicking.
        READS.with(|r| {
            let _borrow = r.borrow();
            shrink_tracked_slab();
        });

        // Shrinking while idle releases all retained frames and the outer stack buffer.
        shrink_tracked_slab();
        READS.with(|r| {
            let stack = r.borrow();
            assert_eq!(stack.depth, 0);
            assert!(stack.frames.is_empty());
            assert_eq!(stack.frames.capacity(), 0);
        });

        // Recording still works cleanly after draining the pool to zero.
        let after = ReadScope::new();
        let _ = *cells[1];
        let (states, deps) = after.finish_generational_with_deps();
        assert_eq!(states, vec![(Tracked::packed_key(&cells[1]), 0)]);
        assert!(deps.is_empty());
    })
    .join()
    .expect("frame pool shrink test thread panicked");
}

#[test]
fn pop_with_clears_and_truncates_frame_when_closure_panics() {
    std::thread::spawn(|| {
        let a = Tracked::new(1u32);
        let b = Tracked::new(2u32);
        let outer = ReadScope::new();
        let _ = *a;
        let mut burst = Vec::new();
        for _ in 0..=MAX_POOLED_FRAMES {
            burst.push(ReadScope::new());
        }
        drop(burst);
        READS.with(|r| {
            let stack = r.borrow();
            assert_eq!(stack.depth, 1);
            assert_eq!(stack.frames.len(), MAX_POOLED_FRAMES + 2);
            assert_eq!(stack.frames[0].keys.len(), 1);
        });

        std::mem::forget(outer);
        let panicked = catch_unwind(AssertUnwindSafe(|| {
            let _res: Option<()> = super::pop_frame_with(|_| panic!("boom"));
        }));
        assert!(panicked.is_err());
        assert_eq!(RECORDING.get(), 0);
        READS.with(|r| {
            let stack = r.borrow();
            assert_eq!(stack.depth, 0);
            assert_eq!(stack.frames.len(), MAX_POOLED_FRAMES);
            assert_eq!(stack.frames.capacity(), MAX_POOLED_FRAMES);
            assert!(stack.frames[0].keys.is_empty());
            assert!(stack.frames[0].deps.is_empty());
        });

        let next = ReadScope::new();
        let _ = *b;
        assert_eq!(
            next.finish_generational(),
            vec![(Tracked::packed_key(&b), 0)]
        );
    })
    .join()
    .expect("pop_with unwind test thread panicked");
}

#[test]
fn read_scope_drop_while_reads_borrowed_or_empty_keeps_recording_synced() {
    std::thread::spawn(|| {
        let scope = ReadScope::new();
        READS.with(|r| {
            let _borrow = r.borrow();
            drop(scope);
        });
        assert_eq!(RECORDING.get(), 1);
        READS.with(|r| {
            let mut stack = r.borrow_mut();
            assert_eq!(stack.depth, 1);
            assert!(stack.discard());
            assert!(!stack.discard());
        });
        RECORDING.set(0);

        let orphan = ReadScope::new();
        let _ = super::end_generational();
        RECORDING.set(1);
        drop(orphan);
        assert_eq!(RECORDING.get(), 1);
        RECORDING.set(0);
    })
    .join()
    .expect("read scope drop sync test thread panicked");
}
