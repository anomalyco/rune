//! Pure-Rust unit tests for Vulkan per-buffer access tracking and pre-transfer barrier planning.

use std::sync::Arc;

use crate::types::ShaderStages;

use super::{
    ACCESS_COMPUTE_SHADER, ACCESS_DRAW_INDIRECT, ACCESS_FRAGMENT_SHADER, ACCESS_NONE,
    ACCESS_SHADER_WRITE, ACCESS_TRANSFER, ACCESS_TRANSFER_WRITE, ACCESS_VERTEX_INPUT,
    ACCESS_VERTEX_SHADER, AccessGuard, BufferAccessState, INLINE_BATCH_BUFFERS, LocalAccessRecord,
    PreTransferBarrier, PreTransferCheck, PreTransferTracker, binding_buffer_access,
    filter_shader_access, plan_batch_pre_transfer,
};

#[derive(Default)]
struct FakeCb {
    checks: Vec<(usize, Arc<BufferAccessState>, (u8, u8))>,
    guards: Vec<(usize, AccessGuard<BufferAccessState>)>,
}

impl FakeCb {
    fn record_read(&mut self, key: usize, buf: &Arc<BufferAccessState>, bits: u32) {
        if let Some((_, g)) = self.guards.iter_mut().find(|(k, _)| *k == key) {
            g.record(bits as u8, false, 1);
        } else {
            self.guards.push((key, AccessGuard::new(Arc::clone(buf), bits as u8, false, 1)));
        }
    }

    fn record_write(&mut self, key: usize, buf: &Arc<BufferAccessState>, cov: (u8, u8)) {
        if !self.checks.iter().any(|(k, _, _)| *k == key) {
            self.checks.push((key, Arc::clone(buf), cov));
        }
        self.record_read(key, buf, ACCESS_TRANSFER | ACCESS_TRANSFER_WRITE);
    }

    fn commit(&mut self, serial: u64) {
        for (_, g) in &mut self.guards {
            g.commit(serial);
        }
    }
}

fn plan_fake_batch(cbs: &[FakeCb], completed: u64) -> (Vec<Option<PreTransferBarrier>>, bool) {
    let (buf, any) = plan_batch_pre_transfer(
        None,
        cbs,
        |cb| !cb.checks.is_empty(),
        |cb| {
            cb.checks.iter().map(move |(key, buf, (cr, cw))| PreTransferCheck {
                key: *key,
                covered_reads: *cr,
                covered_writes: *cw,
                submitted_bits: buf.submitted_bits_after(completed) as u8,
            })
        },
        |cb| cb.guards.iter().map(|(key, g)| (*key, g.bits())),
    );
    (buf.into_vec(), any)
}

#[test]
fn fresh_buffer_needs_no_barrier() {
    let buf = BufferAccessState::default();
    let mut tracker = PreTransferTracker::new();
    assert_eq!(buf.active_bits(0, ACCESS_NONE), ACCESS_NONE);
    assert_eq!(tracker.plan_barrier(buf.active_bits(0, ACCESS_NONE)), None);
    assert_eq!(tracker.emitted, 0);
}

#[test]
fn in_flight_submitted_read_emits_execution_only_war_barrier() {
    let buf = BufferAccessState::default();
    let stages = ACCESS_VERTEX_INPUT | ACCESS_VERTEX_SHADER | ACCESS_FRAGMENT_SHADER;
    let mut rec = LocalAccessRecord::new(&buf, stages as u8, false, 1);
    rec.commit(&buf, 10);

    let mut tracker = PreTransferTracker::new();
    let needed = buf.active_bits(9, ACCESS_NONE);
    assert_eq!(needed, stages);
    assert_eq!(
        tracker.plan_barrier(needed),
        Some(PreTransferBarrier { src_stages: stages, src_writes: ACCESS_NONE })
    );
    assert_eq!(tracker.emitted, 1);
}

#[test]
fn retired_submitted_read_needs_no_barrier() {
    let buf = BufferAccessState::default();
    let stages = ACCESS_VERTEX_INPUT | ACCESS_DRAW_INDIRECT;
    let mut rec = LocalAccessRecord::new(&buf, stages as u8, false, 1);
    rec.commit(&buf, 10);

    let mut tracker = PreTransferTracker::new();
    assert_eq!(tracker.plan_barrier(buf.active_bits(10, ACCESS_NONE)), None);
    assert_eq!(tracker.plan_barrier(buf.active_bits(11, ACCESS_NONE)), None);
    assert_eq!(tracker.emitted, 0);
}

#[test]
fn unsubmitted_read_emits_war_barrier_and_cancel_clears_it() {
    let buf = BufferAccessState::default();
    let mut rec = LocalAccessRecord::new(&buf, ACCESS_FRAGMENT_SHADER as u8, false, 1);

    let mut t1 = PreTransferTracker::new();
    assert_eq!(
        t1.plan_barrier(buf.active_bits(100, ACCESS_NONE)),
        Some(PreTransferBarrier {
            src_stages: ACCESS_FRAGMENT_SHADER,
            src_writes: ACCESS_NONE,
        })
    );

    rec.cancel(&buf);
    // Double-cancel and post-cancel commit are harmless no-ops.
    rec.cancel(&buf);
    rec.commit(&buf, 101);

    let mut t2 = PreTransferTracker::new();
    assert_eq!(t2.plan_barrier(buf.active_bits(0, ACCESS_NONE)), None);
}

#[test]
fn access_guard_raii_drop_cancels_unsubmitted_and_skips_after_commit() {
    let buf = Arc::new(BufferAccessState::default());

    let mut abandoned = AccessGuard::new(Arc::clone(&buf), ACCESS_VERTEX_INPUT as u8, false, 1);
    abandoned.record(ACCESS_FRAGMENT_SHADER as u8, false, 1);
    abandoned.record_first_write_coverage((ACCESS_VERTEX_INPUT as u8, 0));
    abandoned.record_first_write_coverage((ACCESS_FRAGMENT_SHADER as u8, 0));
    assert_eq!(abandoned.first_write_coverage(), Some((ACCESS_VERTEX_INPUT as u8, 0)));
    assert_eq!(buf.active_bits(0, ACCESS_NONE), ACCESS_VERTEX_INPUT | ACCESS_FRAGMENT_SHADER);
    assert_eq!(buf.submitted_bits_after(0), ACCESS_NONE);

    // Dropping without committing must release both unsubmitted counts automatically.
    drop(abandoned);
    assert_eq!(buf.active_bits(0, ACCESS_NONE), ACCESS_NONE);

    // Committing before drop keeps `Arc` alive during `commit` and avoids double-decrement.
    let mut committed = AccessGuard::new(Arc::clone(&buf), ACCESS_VERTEX_INPUT as u8, false, 1);
    committed.commit(7);
    assert_eq!(Arc::strong_count(&buf), 2);
    assert_eq!(buf.active_bits(6, ACCESS_NONE), ACCESS_VERTEX_INPUT);
    assert_eq!(buf.active_bits(7, ACCESS_NONE), ACCESS_NONE);
    drop(committed);
    assert_eq!(Arc::strong_count(&buf), 1);
    assert_eq!(buf.active_bits(6, ACCESS_NONE), ACCESS_VERTEX_INPUT);
    assert_eq!(buf.active_bits(7, ACCESS_NONE), ACCESS_NONE);
}

#[test]
fn in_flight_writable_storage_emits_waw_memory_barrier() {
    for stage in [ACCESS_COMPUTE_SHADER, ACCESS_FRAGMENT_SHADER] {
        let buf = BufferAccessState::default();
        let bits = stage | ACCESS_SHADER_WRITE;
        let mut rec = LocalAccessRecord::new(&buf, bits as u8, false, 1);
        rec.commit(&buf, 5);

        let mut tracker = PreTransferTracker::new();
        assert_eq!(
            tracker.plan_barrier(buf.active_bits(4, ACCESS_NONE)),
            Some(PreTransferBarrier { src_stages: stage, src_writes: ACCESS_SHADER_WRITE })
        );
    }
}

#[test]
fn in_flight_transfer_write_emits_waw_barrier() {
    let buf = BufferAccessState::default();
    let bits = ACCESS_TRANSFER | ACCESS_TRANSFER_WRITE;
    let mut rec = LocalAccessRecord::new(&buf, bits as u8, false, 1);
    rec.commit(&buf, 7);

    let mut tracker = PreTransferTracker::new();
    assert_eq!(
        tracker.plan_barrier(buf.active_bits(6, ACCESS_NONE)),
        Some(PreTransferBarrier {
            src_stages: ACCESS_TRANSFER,
            src_writes: ACCESS_TRANSFER_WRITE,
        })
    );
    assert_eq!(tracker.plan_barrier(buf.active_bits(7, ACCESS_NONE)), None);
}

#[test]
fn coalesces_across_batch_and_fifty_disjoint_spans_on_same_buffer() {
    let instances = BufferAccessState::default();
    let mut prev = LocalAccessRecord::new(&instances, ACCESS_VERTEX_INPUT as u8, false, 1);
    prev.commit(&instances, 10);

    let other = BufferAccessState::default();
    let mut prev_other = LocalAccessRecord::new(&other, ACCESS_VERTEX_INPUT as u8, false, 1);
    prev_other.commit(&other, 10);

    let mut tracker = PreTransferTracker::new();
    let mut local: Option<LocalAccessRecord> = None;
    let tw = (ACCESS_TRANSFER | ACCESS_TRANSFER_WRITE) as u8;

    for span in 0..50u32 {
        // Simulate MAX_PENDING_SPANS = 32 trailing flush before span 32.
        if span == 32 {
            tracker.on_transfer_write_barrier();
        }
        let skip = local.map_or(ACCESS_NONE, |r| r.self_skip(tracker.batch_gen()));
        assert_eq!(tracker.plan_barrier(instances.active_bits(9, skip)).is_some(), span == 0);
        match local.as_mut() {
            Some(r) => r.record(&instances, tw, true, tracker.batch_gen()),
            None => local = Some(LocalAccessRecord::new(&instances, tw, true, tracker.batch_gen())),
        }
    }
    // Only the very first span emits a pre-transfer barrier; spans 2..50 are covered.
    assert_eq!(tracker.emitted, 1);

    // A second buffer with already-covered stages emits zero extra pre-transfer barriers.
    assert_eq!(tracker.plan_barrier(other.active_bits(9, ACCESS_NONE)), None);
    assert_eq!(tracker.emitted, 1);

    // Meanwhile a *separate* concurrent encoder MUST still see `instances`'s unsubmitted write.
    let mut peer = PreTransferTracker::new();
    assert_eq!(
        peer.plan_barrier(instances.active_bits(10, ACCESS_NONE)),
        Some(PreTransferBarrier {
            src_stages: ACCESS_TRANSFER,
            src_writes: ACCESS_TRANSFER_WRITE,
        })
    );

    local.as_mut().expect("recorded").cancel(&instances);
}

#[test]
fn fresh_buffer_fifty_disjoint_spans_emit_zero_pre_transfer_barriers() {
    let buf = BufferAccessState::default();
    let mut tracker = PreTransferTracker::new();
    let mut local: Option<LocalAccessRecord> = None;
    let tw = (ACCESS_TRANSFER | ACCESS_TRANSFER_WRITE) as u8;

    for span in 0..50u32 {
        if span == 32 {
            tracker.on_transfer_write_barrier();
        }
        let skip = local.map_or(ACCESS_NONE, |r| r.self_skip(tracker.batch_gen()));
        assert_eq!(tracker.plan_barrier(buf.active_bits(0, skip)), None);
        match local.as_mut() {
            Some(r) => r.record(&buf, tw, true, tracker.batch_gen()),
            None => local = Some(LocalAccessRecord::new(&buf, tw, true, tracker.batch_gen())),
        }
    }
    assert_eq!(tracker.emitted, 0);
    local.as_mut().expect("recorded").cancel(&buf);
}

#[test]
fn intra_encoder_pass_end_resets_coverage_but_preserves_entry_coverage() {
    let buf = BufferAccessState::default();
    let mut tracker = PreTransferTracker::new();
    let read_bits = (ACCESS_VERTEX_INPUT | ACCESS_VERTEX_SHADER | ACCESS_FRAGMENT_SHADER) as u8;

    assert_eq!(
        tracker.plan_barrier(ACCESS_VERTEX_INPUT),
        Some(PreTransferBarrier { src_stages: ACCESS_VERTEX_INPUT, src_writes: ACCESS_NONE })
    );

    // Render pass reads `buf` in this encoder, then ends.
    let mut rec = LocalAccessRecord::new(&buf, read_bits, false, tracker.batch_gen());
    tracker.reset();
    // Prior-to-encoder entry coverage stays monotonic across pass end.
    assert_eq!(tracker.entry_coverage(), (ACCESS_VERTEX_INPUT as u8, 0));

    // Subsequent transfer write in the same encoder must still emit an intra-encoder barrier.
    let skip = rec.self_skip(tracker.batch_gen());
    assert_eq!(skip, ACCESS_NONE);
    assert_eq!(
        tracker.plan_barrier(buf.active_bits(0, skip)),
        Some(PreTransferBarrier { src_stages: u32::from(read_bits), src_writes: ACCESS_NONE })
    );
    rec.cancel(&buf);
}

#[test]
fn out_of_order_submit_keeps_remaining_unsubmitted_encoder_active() {
    let buf = BufferAccessState::default();
    let mut enc_a = LocalAccessRecord::new(&buf, ACCESS_VERTEX_INPUT as u8, false, 1);
    let mut enc_b = LocalAccessRecord::new(&buf, ACCESS_VERTEX_INPUT as u8, false, 1);

    // Encoder B submits at serial 11 and completes; Encoder A stays unsubmitted.
    enc_b.commit(&buf, 11);
    let mut enc_c = PreTransferTracker::new();
    assert_eq!(
        enc_c.plan_barrier(buf.active_bits(11, ACCESS_NONE)),
        Some(PreTransferBarrier { src_stages: ACCESS_VERTEX_INPUT, src_writes: ACCESS_NONE })
    );

    // Dropping Encoder A clears the unsubmitted reference.
    enc_a.cancel(&buf);
    let mut enc_d = PreTransferTracker::new();
    assert_eq!(enc_d.plan_barrier(buf.active_bits(11, ACCESS_NONE)), None);
}

#[test]
fn retired_write_bit_does_not_turn_later_read_into_waw() {
    let buf = BufferAccessState::default();
    let mut f1 = LocalAccessRecord::new(
        &buf,
        (ACCESS_TRANSFER | ACCESS_TRANSFER_WRITE | ACCESS_FRAGMENT_SHADER) as u8,
        false,
        1,
    );
    f1.commit(&buf, 1);

    let mut f2 = LocalAccessRecord::new(&buf, ACCESS_FRAGMENT_SHADER as u8, false, 1);
    f2.commit(&buf, 2);

    // Frame 1 completed (1 <= 1), Frame 2 still in flight (2 > 1) -> WAR only, no write mask.
    let mut f3 = PreTransferTracker::new();
    assert_eq!(
        f3.plan_barrier(buf.active_bits(1, ACCESS_NONE)),
        Some(PreTransferBarrier {
            src_stages: ACCESS_FRAGMENT_SHADER,
            src_writes: ACCESS_NONE,
        })
    );
}

#[test]
fn shader_write_coverage_tracks_per_stage_and_read_then_write() {
    let mut tracker = PreTransferTracker::new();

    // Fragment WAR first, then fragment WAW: second must still emit `SHADER_WRITE`.
    assert_eq!(
        tracker.plan_barrier(ACCESS_FRAGMENT_SHADER),
        Some(PreTransferBarrier {
            src_stages: ACCESS_FRAGMENT_SHADER,
            src_writes: ACCESS_NONE,
        })
    );
    assert_eq!(
        tracker.plan_barrier(ACCESS_FRAGMENT_SHADER | ACCESS_SHADER_WRITE),
        Some(PreTransferBarrier {
            src_stages: ACCESS_FRAGMENT_SHADER,
            src_writes: ACCESS_SHADER_WRITE,
        })
    );

    // Compute WAW is NOT covered by the earlier fragment WAW barrier.
    assert_eq!(
        tracker.plan_barrier(ACCESS_COMPUTE_SHADER | ACCESS_SHADER_WRITE),
        Some(PreTransferBarrier {
            src_stages: ACCESS_COMPUTE_SHADER,
            src_writes: ACCESS_SHADER_WRITE,
        })
    );

    // Combined fragment + compute WAW is now fully covered.
    assert_eq!(
        tracker.plan_barrier(ACCESS_FRAGMENT_SHADER | ACCESS_COMPUTE_SHADER | ACCESS_SHADER_WRITE),
        None
    );
}

#[test]
fn transfer_read_invalidates_transfer_coverage_and_barrier_restores_it() {
    let buf = BufferAccessState::default();
    let mut tracker = PreTransferTracker::new();
    tracker.on_transfer_write_barrier();
    assert_eq!(
        tracker.plan_barrier(ACCESS_VERTEX_INPUT),
        Some(PreTransferBarrier { src_stages: ACCESS_VERTEX_INPUT, src_writes: ACCESS_NONE })
    );

    // Non-batched `copy_buffer_to_texture` reads `buf` in TRANSFER.
    let mut rec = LocalAccessRecord::new(&buf, ACCESS_TRANSFER as u8, false, tracker.batch_gen());
    tracker.on_transfer_read();

    // Subsequent write must emit TRANSFER -> TRANSFER WAR, while VERTEX_INPUT stays covered.
    assert_eq!(
        tracker.plan_barrier(buf.active_bits(0, rec.self_skip(tracker.batch_gen()))),
        Some(PreTransferBarrier { src_stages: ACCESS_TRANSFER, src_writes: ACCESS_NONE })
    );
    assert_eq!(tracker.plan_barrier(ACCESS_VERTEX_INPUT), None);
    rec.cancel(&buf);
}

#[test]
fn binding_and_filter_shader_access_masks_by_pass_kind() {
    let rw_comp = binding_buffer_access(ShaderStages::COMPUTE, true);
    assert_eq!(filter_shader_access(rw_comp, false), ACCESS_NONE);
    assert_eq!(filter_shader_access(rw_comp, true), ACCESS_COMPUTE_SHADER | ACCESS_SHADER_WRITE);

    let ro_all = binding_buffer_access(
        ShaderStages::VERTEX | ShaderStages::FRAGMENT | ShaderStages::COMPUTE,
        false,
    );
    assert_eq!(
        filter_shader_access(ro_all, false),
        ACCESS_VERTEX_SHADER | ACCESS_FRAGMENT_SHADER
    );
    assert_eq!(filter_shader_access(ro_all, true), ACCESS_COMPUTE_SHADER);

    let rw_frag_comp = binding_buffer_access(ShaderStages::FRAGMENT | ShaderStages::COMPUTE, true);
    assert_eq!(
        filter_shader_access(rw_frag_comp, false),
        ACCESS_FRAGMENT_SHADER | ACCESS_SHADER_WRITE
    );
    assert_eq!(
        filter_shader_access(rw_frag_comp, true),
        ACCESS_COMPUTE_SHADER | ACCESS_SHADER_WRITE
    );
}

#[test]
fn reversed_same_batch_submit_emits_preamble_for_war_and_waw() {
    for (b_bits, expected) in [
        (
            ACCESS_VERTEX_INPUT | ACCESS_FRAGMENT_SHADER,
            PreTransferBarrier {
                src_stages: ACCESS_VERTEX_INPUT | ACCESS_FRAGMENT_SHADER,
                src_writes: ACCESS_NONE,
            },
        ),
        (
            ACCESS_FRAGMENT_SHADER | ACCESS_SHADER_WRITE,
            PreTransferBarrier {
                src_stages: ACCESS_FRAGMENT_SHADER,
                src_writes: ACCESS_SHADER_WRITE,
            },
        ),
        (
            ACCESS_TRANSFER | ACCESS_TRANSFER_WRITE,
            PreTransferBarrier {
                src_stages: ACCESS_TRANSFER,
                src_writes: ACCESS_TRANSFER_WRITE,
            },
        ),
    ] {
        let buf = Arc::new(BufferAccessState::default());
        // Record writer A while `buf` is idle (emits no pre-transfer barrier).
        let mut a = FakeCb::default();
        let mut ta = PreTransferTracker::new();
        assert_eq!(ta.plan_barrier(buf.active_bits(0, ACCESS_NONE)), None);
        a.record_write(1, &buf, ta.entry_coverage());

        // Record reader/writer B after A.
        let mut b = FakeCb::default();
        b.record_read(1, &buf, b_bits);

        // Submit in reversed order [B, A]: preamble needed right before A.
        let batch = [b, a];
        let (plans, any) = plan_fake_batch(&batch, 0);
        assert!(any);
        assert_eq!(plans, vec![None, Some(expected)]);
    }
}

#[test]
fn reversed_cross_submit_emits_preamble_for_war_and_waw() {
    for (b_bits, expected) in [
        (
            ACCESS_VERTEX_SHADER,
            PreTransferBarrier { src_stages: ACCESS_VERTEX_SHADER, src_writes: ACCESS_NONE },
        ),
        (
            ACCESS_COMPUTE_SHADER | ACCESS_SHADER_WRITE,
            PreTransferBarrier {
                src_stages: ACCESS_COMPUTE_SHADER,
                src_writes: ACCESS_SHADER_WRITE,
            },
        ),
    ] {
        let buf = Arc::new(BufferAccessState::default());
        // Record writer A while `buf` is idle.
        let mut a = FakeCb::default();
        let mut ta = PreTransferTracker::new();
        assert_eq!(ta.plan_barrier(buf.active_bits(0, ACCESS_NONE)), None);
        a.record_write(1, &buf, ta.entry_coverage());

        // Record B and submit it first at serial 1.
        let mut b = FakeCb::default();
        b.record_read(1, &buf, b_bits);
        b.commit(1);

        // Submit A at serial 2 while B is still in flight (completed = 0).
        let (plans, any) = plan_fake_batch(&[a], 0);
        assert!(any);
        assert_eq!(plans, vec![Some(expected)]);
    }
}

#[test]
fn submit_reconciliation_is_noop_when_in_order_covered_retired_or_unrelated() {
    let buf = Arc::new(BufferAccessState::default());
    let mut a = FakeCb::default();
    a.record_write(1, &buf, (0, 0));
    let mut b = FakeCb::default();
    b.record_read(1, &buf, ACCESS_VERTEX_INPUT);

    // 1. In-order [A, B]: zero preamble.
    let (in_order, any) = plan_fake_batch(&[a, b], 0);
    assert!(!any);
    assert_eq!(in_order, vec![None, None]);

    // 2. A already emitted a covering barrier before writing `buf`: zero preamble.
    let mut b_cov = FakeCb::default();
    b_cov.record_read(1, &buf, ACCESS_VERTEX_INPUT);
    let mut a_cov = FakeCb::default();
    a_cov.record_write(1, &buf, (ACCESS_VERTEX_INPUT as u8, 0));
    let (covered, any_cov) = plan_fake_batch(&[b_cov, a_cov], 0);
    assert!(!any_cov);
    assert_eq!(covered, vec![None, None]);

    // 3. B already retired (serial 5 <= completed 5): zero preamble.
    let mut b_ret = FakeCb::default();
    b_ret.record_read(1, &buf, ACCESS_FRAGMENT_SHADER | ACCESS_SHADER_WRITE);
    b_ret.commit(5);
    let mut a_ret = FakeCb::default();
    a_ret.record_write(1, &buf, (0, 0));
    let (retired, any_ret) = plan_fake_batch(&[a_ret], 5);
    assert!(!any_ret);
    assert_eq!(retired, vec![None]);

    // 4. Unrelated unsubmitted CB C (not in A's batch) does not trigger a preamble.
    let buf2 = Arc::new(BufferAccessState::default());
    let mut a_solo = FakeCb::default();
    a_solo.record_write(2, &buf2, (0, 0));
    let mut c_future = FakeCb::default();
    c_future.record_read(2, &buf2, ACCESS_VERTEX_INPUT);
    let (solo, any_solo) = plan_fake_batch(&[a_solo], 0);
    assert!(!any_solo);
    assert_eq!(solo, vec![None]);
    drop(c_future);
}

#[test]
fn reversed_batch_spills_earlier_access_map_past_inline_capacity() {
    let count = INLINE_BATCH_BUFFERS + 4;
    let bufs: Vec<Arc<BufferAccessState>> =
        (0..count).map(|_| Arc::new(BufferAccessState::default())).collect();
    let mut a = FakeCb::default();
    for (i, b) in bufs.iter().enumerate() {
        a.record_write(i + 1, b, (0, 0));
    }
    let mut b = FakeCb::default();
    for (i, buf) in bufs.iter().enumerate() {
        let bits = if i + 1 == count { ACCESS_FRAGMENT_SHADER } else { ACCESS_VERTEX_INPUT };
        b.record_read(i + 1, buf, bits);
    }
    let (plans, any) = plan_fake_batch(&[b, a], 0);
    assert!(any);
    assert_eq!(
        plans,
        vec![
            None,
            Some(PreTransferBarrier {
                src_stages: ACCESS_VERTEX_INPUT | ACCESS_FRAGMENT_SHADER,
                src_writes: ACCESS_NONE,
            }),
        ]
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn concurrent_submit_and_query_never_misses_active_access() {
    use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    let buf = Arc::new(BufferAccessState::default());
    let completed = Arc::new(AtomicU64::new(0));
    let done = Arc::new(AtomicBool::new(false));

    // Seed `s = 1` as unsubmitted BEFORE spawning the reader, then repeatedly advance `completed`
    // to `s - 1` only AFTER `s` is already recorded unsubmitted, and commit `s` concurrently with
    // the reader. Because `submitted_serial` is stamped before `unsubmitted` decrements, the
    // reader must NEVER observe `active == 0` when `comp < current_s`.
    let mut active_rec = LocalAccessRecord::new(&buf, ACCESS_VERTEX_INPUT as u8, false, 1);
    let b_reader = Arc::clone(&buf);
    let c_reader = Arc::clone(&completed);
    let d_reader = Arc::clone(&done);
    let reader = std::thread::spawn(move || {
        let mut misses = 0u64;
        while !d_reader.load(Ordering::Acquire) {
            let comp = c_reader.load(Ordering::Acquire);
            if b_reader.active_bits(comp, ACCESS_NONE) == ACCESS_NONE {
                misses += 1;
            }
        }
        misses
    });

    for s in 1..=2000u64 {
        active_rec.commit(&buf, s);
        active_rec = LocalAccessRecord::new(&buf, ACCESS_VERTEX_INPUT as u8, false, 1);
        completed.store(s, Ordering::Release);
    }
    active_rec.commit(&buf, 2001);
    done.store(true, Ordering::Release);
    assert_eq!(reader.join().expect("reader thread"), 0);
    // Final check: once serial 2001 is committed and completed == 2000, bit stays active.
    assert_eq!(buf.active_bits(2000, ACCESS_NONE), ACCESS_VERTEX_INPUT);
    assert_eq!(buf.active_bits(2001, ACCESS_NONE), ACCESS_NONE);
}
