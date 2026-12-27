//! Deterministic unit tests for deferred per-encoder Metal command-buffer pass chunking, the
//! `MAX_PRIOR_CBS` cap, per-chunk external-wait propagation, FIFO submission, and `prior_cbs`
//! cleanup ahead of `Keep`.

use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use rune_objc::metal::{MTLCommandBuffer, MTLCommandBufferStatus};

use super::super::compute::open_pass_encoder;
use super::super::device::{self, Shared, fault};
use super::super::queue::MetalQueue;
use super::super::resource::MetalTexture;
use super::super::submit::{Callback, Keep, MAX_IN_FLIGHT_CHUNK_CBS};
use super::{MAX_PASSES_PER_CB, MAX_PRIOR_CBS, MetalEncoder, Obj};
use crate::lazy_init::Subresource;
use crate::types::{
    DeviceDescriptor, Extent3d, Features, PollType, TextureDimension, TextureFormat, TextureUsages,
};

fn test_device() -> Option<(Arc<Shared>, MetalQueue)> {
    let raw = super::super::devices().into_iter().next()?;
    let caps = device::capabilities(&raw);
    let desc = DeviceDescriptor::default();
    let (dev, queue) = device::new(raw, caps, Features::empty(), &desc).ok()?;
    Some((dev.shared, queue))
}

fn cb_addr(cb: &MTLCommandBuffer) -> usize {
    ptr::from_ref(cb).addr()
}

fn record_pass(encoder: &MetalEncoder, shared: &Shared) -> usize {
    let (addr, _keep) = open_pass_encoder(
        encoder.rec(),
        shared,
        Keep::default(),
        None,
        "compute",
        false,
        |cb| Some(cb_addr(cb)),
    )
    .expect("pass encoder should open");
    addr
}

#[test]
fn chunk_constants_match_contract() {
    assert_eq!(MAX_PASSES_PER_CB, 64);
    assert_eq!(MAX_PRIOR_CBS, 47);
    assert_eq!(MAX_IN_FLIGHT_CHUNK_CBS, 4);
}

#[test]
fn passes_rotate_at_max_passes_per_cb_without_double_counting_recording() {
    let Some((shared, _queue)) = test_device() else {
        return;
    };
    let encoder = MetalEncoder::new(Arc::clone(&shared), Some("chunk-rotate"));
    assert_eq!(shared.recording.load(Ordering::Acquire), 0);

    let first_cb = record_pass(&encoder, &shared);
    for _ in 1..MAX_PASSES_PER_CB {
        assert_eq!(record_pass(&encoder, &shared), first_cb);
    }
    encoder.with_rec(|rec| {
        assert!(rec.prior_cbs.is_empty());
        assert_eq!(rec.passes_in_cb, MAX_PASSES_PER_CB);
        // Leave a blit encoder open at the boundary to confirm `begin_pass_buffer` closes it first.
        assert!(rec.blit("chunk-rotate-boundary").is_some());
    });
    assert_eq!(shared.recording.load(Ordering::Acquire), 1);

    let second_cb = record_pass(&encoder, &shared);
    assert_ne!(second_cb, first_cb);
    encoder.with_rec(|rec| {
        assert_eq!(rec.prior_cbs.len(), 1);
        assert_eq!(cb_addr(&rec.prior_cbs[0].0), first_cb);
        assert!(!rec.prior_cbs[0].1);
        assert_eq!(rec.passes_in_cb, 1);
    });
    assert_eq!(shared.recording.load(Ordering::Acquire), 1);

    for _ in 1..MAX_PASSES_PER_CB {
        assert_eq!(record_pass(&encoder, &shared), second_cb);
    }
    let third_cb = record_pass(&encoder, &shared);
    assert_ne!(third_cb, second_cb);
    assert_ne!(third_cb, first_cb);
    encoder.with_rec(|rec| {
        assert_eq!(rec.prior_cbs.len(), 2);
        assert_eq!(cb_addr(&rec.prior_cbs[1].0), second_cb);
        assert_eq!(rec.passes_in_cb, 1);
    });
    assert_eq!(shared.recording.load(Ordering::Acquire), 1);

    drop(encoder);
    assert_eq!(shared.recording.load(Ordering::Acquire), 0);
}

#[test]
fn external_wait_tracks_per_chunk_and_fifo_submit_commits_all_chunks() {
    let Some((shared, queue)) = test_device() else {
        return;
    };
    let Some(event) = shared.device.new_shared_event() else {
        return;
    };
    event.set_signaled_value(1);

    let mut encoder = MetalEncoder::new(Arc::clone(&shared), Some("chunk-fifo"));
    let probe = Arc::new(7u32);
    encoder.with_rec(|rec| rec.keep.retain(&probe));

    let _ = record_pass(&encoder, &shared);
    encoder.wait_for_event(&event, 1);
    encoder.with_rec(|rec| {
        assert!(rec.has_external_wait);
        assert!(rec.chunk_external_wait);
        rec.passes_in_cb = MAX_PASSES_PER_CB;
    });

    let _ = record_pass(&encoder, &shared);
    encoder.with_rec(|rec| {
        assert_eq!(rec.prior_cbs.len(), 1);
        assert!(rec.prior_cbs[0].1, "first chunk should carry external wait");
        assert!(!rec.chunk_external_wait, "new chunk should reset chunk_external_wait");
        assert!(rec.has_external_wait, "encoder-level has_external_wait stays set");
        rec.passes_in_cb = MAX_PASSES_PER_CB;
    });

    let _ = record_pass(&encoder, &shared);
    encoder.with_rec(|rec| {
        assert_eq!(rec.prior_cbs.len(), 2);
        assert!(rec.prior_cbs[0].1);
        assert!(!rec.prior_cbs[1].1, "second chunk encoded no external wait");
        assert!(rec.has_external_wait);
    });

    let cmd = encoder.finish_direct();
    drop(encoder);
    assert_eq!(shared.recording.load(Ordering::Acquire), 1);

    let before_last = shared.lock().last;
    let submitted = queue.submit_direct_no_drain(cmd);
    assert_eq!(submitted.index, before_last + 3);
    assert_eq!(shared.recording.load(Ordering::Acquire), 0);

    shared
        .poll(PollType::wait_indefinitely())
        .expect("chunked submission should retire");
    assert!(!shared.is_lost());
    assert_eq!(Arc::strong_count(&probe), 1);
}

#[test]
fn rotation_stops_at_max_prior_cbs_and_rec_pool_cleanup_resets_state() {
    let Some((shared, _queue)) = test_device() else {
        return;
    };
    let encoder = MetalEncoder::new(Arc::clone(&shared), Some("chunk-cap"));
    let probe = Arc::new(11u32);

    encoder.with_rec(|rec| {
        assert_eq!(rec.heap_bytes(), 0);
        rec.keep.retain(&probe);
        let mut current = cb_addr(rec.begin_pass_buffer().expect("initial command buffer"));
        for expected_prior in 1..=MAX_PRIOR_CBS {
            rec.passes_in_cb = MAX_PASSES_PER_CB;
            let next = cb_addr(rec.begin_pass_buffer().expect("rotated command buffer"));
            assert_ne!(next, current);
            assert_eq!(rec.prior_cbs.len(), expected_prior);
            assert_eq!(rec.passes_in_cb, 0);
            current = next;
        }
        assert_eq!(
            rec.heap_bytes(),
            rec.prior_cbs.capacity() * std::mem::size_of::<(Obj<MTLCommandBuffer>, bool)>(),
        );

        rec.passes_in_cb = MAX_PASSES_PER_CB;
        let capped = cb_addr(rec.begin_pass_buffer().expect("capped command buffer"));
        assert_eq!(capped, current, "must stay on active command buffer once MAX_PRIOR_CBS is reached");
        assert_eq!(rec.prior_cbs.len(), MAX_PRIOR_CBS);
        assert_eq!(rec.passes_in_cb, MAX_PASSES_PER_CB);
    });
    assert_eq!(shared.recording.load(Ordering::Acquire), 1);
    assert_eq!(Arc::strong_count(&probe), 2);

    drop(encoder);
    assert_eq!(shared.recording.load(Ordering::Acquire), 0);
    assert_eq!(Arc::strong_count(&probe), 1);

    let parked = shared.pool.take_rec().expect("dropped encoder Rec should be pooled");
    assert!(parked.lock().is_parked_empty());
}

#[test]
fn rotation_command_buffer_failure_poisons_and_clears_prior_cbs_and_keep() {
    let Some((shared, _queue)) = test_device() else {
        return;
    };
    let encoder = MetalEncoder::new(Arc::clone(&shared), Some("chunk-poison"));
    let probe = Arc::new(13u32);

    encoder.with_rec(|rec| {
        rec.keep.retain(&probe);
        assert!(rec.begin_pass_buffer().is_some());
        rec.passes_in_cb = MAX_PASSES_PER_CB;
        rec.chunk_external_wait = true;
        rec.has_external_wait = true;
        assert!(rec.begin_pass_buffer().is_some());
        assert_eq!(rec.prior_cbs.len(), 1);
        rec.passes_in_cb = MAX_PASSES_PER_CB;
    });

    shared.set_faults(fault::COMMAND_BUFFER);
    encoder.with_rec(|rec| {
        assert!(rec.begin_pass_buffer().is_none());
        assert!(rec.is_poisoned());
        assert!(rec.prior_cbs.is_empty());
        assert_eq!(rec.passes_in_cb, 0);
        assert!(!rec.chunk_external_wait);
        assert!(!rec.has_external_wait);
    });
    assert_eq!(shared.recording.load(Ordering::Acquire), 0);
    assert_eq!(Arc::strong_count(&probe), 1);
    assert!(shared.is_lost());

    drop(encoder);
    let parked = shared.pool.take_rec().expect("poisoned encoder Rec should reset and pool");
    assert!(parked.lock().is_parked_empty());
}

#[test]
fn unsubmitted_command_buffer_and_detached_rec_drop_release_prior_cbs_and_keep() {
    let Some((shared, _queue)) = test_device() else {
        return;
    };
    let mut encoder = MetalEncoder::new(Arc::clone(&shared), Some("chunk-drop-cmd"));
    let cmd_probe = Arc::new(17u32);
    encoder.with_rec(|rec| {
        rec.keep.retain(&cmd_probe);
        assert!(rec.begin_pass_buffer().is_some());
        rec.passes_in_cb = MAX_PASSES_PER_CB;
        assert!(rec.begin_pass_buffer().is_some());
        rec.passes_in_cb = MAX_PASSES_PER_CB;
        assert!(rec.begin_pass_buffer().is_some());
    });
    let cmd = encoder.finish_direct();
    drop(encoder);
    assert_eq!(shared.recording.load(Ordering::Acquire), 1);
    assert_eq!(Arc::strong_count(&cmd_probe), 2);
    drop(cmd);
    assert_eq!(shared.recording.load(Ordering::Acquire), 0);
    assert_eq!(Arc::strong_count(&cmd_probe), 1);

    let encoder = MetalEncoder::new(Arc::clone(&shared), Some("chunk-drop-rec"));
    let rec_probe = Arc::new(19u32);
    encoder.with_rec(|rec| {
        rec.keep.retain(&rec_probe);
        assert!(rec.begin_pass_buffer().is_some());
        rec.passes_in_cb = MAX_PASSES_PER_CB;
        assert!(rec.begin_pass_buffer().is_some());
    });
    let extra_ref = Arc::clone(encoder.rec());
    drop(encoder);
    assert_eq!(shared.recording.load(Ordering::Acquire), 1);
    assert_eq!(Arc::strong_count(&rec_probe), 2);
    drop(extra_ref);
    assert_eq!(shared.recording.load(Ordering::Acquire), 0);
    assert_eq!(Arc::strong_count(&rec_probe), 1);
}

#[test]
fn failed_pass_encoder_creation_does_not_increment_passes_in_cb() {
    let Some((shared, _queue)) = test_device() else {
        return;
    };
    let encoder = MetalEncoder::new(Arc::clone(&shared), Some("chunk-make-none"));
    let _ = record_pass(&encoder, &shared);

    let failed = open_pass_encoder(
        encoder.rec(),
        &shared,
        Keep::default(),
        Some("fail"),
        "compute",
        false,
        |_| None::<usize>,
    );
    assert!(failed.is_none());
    encoder.with_rec(|rec| {
        assert!(rec.is_poisoned());
        assert_eq!(rec.passes_in_cb, 0);
        assert!(rec.prior_cbs.is_empty());
    });
    assert_eq!(shared.recording.load(Ordering::Acquire), 0);
}

#[test]
fn clear_subresources_accumulates_passes_across_calls_and_flushes_held_on_rotate() {
    let Some((shared, queue)) = test_device() else {
        return;
    };
    let make_private_target = |label: &str| {
        MetalTexture::new(
            &shared,
            Features::empty(),
            &crate::types::Limits::default(),
            &crate::TextureDescriptor {
                label: Some(label),
                size: Extent3d {
                    width: 1,
                    height: 1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format: TextureFormat::Rgba8Unorm,
                usage: TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            },
        )
    };
    let tex_a = make_private_target("chunk-clear-a");
    let tex_b = make_private_target("chunk-clear-b");
    if !tex_a.raw.is_valid() || !tex_b.raw.is_valid() {
        return;
    }
    assert!(!tex_a.raw.is_shared() && !tex_b.raw.is_shared());
    let repeat_sub = |count: u32| (0..count).map(|_| Subresource { mip: 0, layer: 0 });

    // Submit a drawable-flagged encoder so a held buffer owns `held_val` before clears accumulate.
    let mut held_enc = MetalEncoder::new(Arc::clone(&shared), Some("chunk-clear-held"));
    let _ = open_pass_encoder(
        held_enc.rec(),
        &shared,
        Keep::default(),
        None,
        "render",
        true,
        |cb| Some(cb_addr(cb)),
    )
    .expect("held pass encoder should open");
    let held_cmd = held_enc.finish_direct();
    drop(held_enc);
    let held_val = queue.submit_direct_no_drain(held_cmd).index;
    assert!(shared.lock().held.as_ref().is_some_and(|h| h.value == held_val));

    // Two smaller calls filling `MAX_PASSES_PER_CB` exactly share one clears buffer without flushing.
    let first_batch = 40u32;
    let second_batch = MAX_PASSES_PER_CB - first_batch;
    shared.clear_subresources(&tex_a.raw, repeat_sub(first_batch));
    let cb1 = {
        let st = shared.lock();
        assert_eq!(st.last, held_val);
        assert!(st.held.is_some());
        let (cb, passes) = st.clears_state().expect("first clears buffer");
        assert_eq!(passes, first_batch);
        cb
    };
    shared.clear_subresources(&tex_a.raw, repeat_sub(second_batch));
    {
        let st = shared.lock();
        assert_eq!(st.last, held_val);
        assert!(st.held.is_some());
        assert_eq!(st.clears_state(), Some((cb1, MAX_PASSES_PER_CB)));
    }

    // Crossing `MAX_PASSES_PER_CB` on the next call must flush `st.held` before committing `cb1`.
    shared.clear_subresources(&tex_b.raw, repeat_sub(5));
    let cb2 = {
        let st = shared.lock();
        assert!(st.held.is_none(), "rotation must flush held buffer first");
        assert_eq!(st.last, held_val + 1);
        assert_eq!(st.retire_values(), vec![held_val, held_val + 1]);
        let (cb, passes) = st.clears_state().expect("rotated clears buffer");
        assert_ne!(cb, cb1);
        assert_eq!(passes, 5);
        cb
    };
    assert_eq!(
        Arc::strong_count(&tex_b.raw),
        2,
        "tex_b must only be retained by the new clears buffer (not the already-full cb1)",
    );

    // Mid-call rotation starting from a non-zero `Clears::passes` also splits at `MAX_PASSES_PER_CB`.
    shared.clear_subresources(&tex_b.raw, repeat_sub(MAX_PASSES_PER_CB - 2));
    {
        let st = shared.lock();
        assert_eq!(st.last, held_val + 2);
        assert_eq!(st.retire_values(), vec![held_val, held_val + 1, held_val + 2]);
        let (cb3, passes3) = st.clears_state().expect("third clears buffer");
        assert_ne!(cb3, cb2);
        assert_eq!(passes3, 3);
    }

    {
        let mut st = shared.lock();
        shared.flush_held(&mut st);
        shared.commit_clears(&mut st);
        assert!(st.clears_state().is_none());
        assert_eq!(st.last, held_val + 3);
    }
    shared
        .poll(PollType::wait_indefinitely())
        .expect("chunked clear buffers should retire");
    assert!(!shared.is_lost());
    assert_eq!(Arc::strong_count(&tex_a.raw), 1);
    assert_eq!(Arc::strong_count(&tex_b.raw), 1);
}

fn append_chunks(encoder: &MetalEncoder, shared: &Shared, extra_chunks: usize) {
    for _ in 0..extra_chunks {
        encoder.with_rec(|rec| rec.passes_in_cb = MAX_PASSES_PER_CB);
        let _ = record_pass(encoder, shared);
    }
}

fn is_completed_status(status: MTLCommandBufferStatus) -> bool {
    matches!(
        status,
        MTLCommandBufferStatus::Completed | MTLCommandBufferStatus::Error
    )
}

#[test]
fn chunk_pacing_retires_all_serials_in_fifo_order_without_running_callbacks_mid_submit() {
    let Some((shared, queue)) = test_device() else {
        return;
    };
    let mut seed_enc = MetalEncoder::new(Arc::clone(&shared), Some("chunk-pace-seed"));
    let _ = record_pass(&seed_enc, &shared);
    let seed_cmd = seed_enc.finish_direct();
    drop(seed_enc);
    let seed_serial = queue.submit_direct_no_drain(seed_cmd).index;

    let cb1_ran = Arc::new(AtomicBool::new(false));
    let seq = Arc::new(AtomicUsize::new(0));
    let cb1_seq = Arc::new(AtomicUsize::new(0));
    let cb2_seq = Arc::new(AtomicUsize::new(0));
    {
        let cb1_ran_flag = Arc::clone(&cb1_ran);
        let seq1 = Arc::clone(&seq);
        let cb1_seq_slot = Arc::clone(&cb1_seq);
        shared.after(Callback::Done(Box::new(move || {
            cb1_ran_flag.store(true, Ordering::Release);
            cb1_seq_slot.store(seq1.fetch_add(1, Ordering::AcqRel) + 1, Ordering::Release);
        })));
    }

    let total_chunks = MAX_IN_FLIGHT_CHUNK_CBS + 3;
    let mut encoder = MetalEncoder::new(Arc::clone(&shared), Some("chunk-pace-fifo"));
    let probe = Arc::new(23u32);
    encoder.with_rec(|rec| rec.keep.retain(&probe));
    let _ = record_pass(&encoder, &shared);
    append_chunks(&encoder, &shared, total_chunks - 1);
    let cmd = encoder.finish_direct();
    drop(encoder);

    let submitted = queue.submit_direct_no_drain(cmd);
    assert_eq!(submitted.index, seed_serial + total_chunks as u64);
    assert_eq!(shared.recording.load(Ordering::Acquire), 0);
    assert!(
        !cb1_ran.load(Ordering::Acquire),
        "chunk pacing must not dispatch callbacks mid-submit",
    );
    let expected_serials: Vec<u64> = (seed_serial..=submitted.index).collect();
    assert_eq!(
        shared.lock().retire_values(),
        expected_serials,
        "chunk pacing must not pop st.retire entries mid-submit",
    );
    let in_flight = shared
        .pending_cbs()
        .iter()
        .filter(|(_, cb)| !is_completed_status(cb.status()))
        .count();
    assert!(
        in_flight <= MAX_IN_FLIGHT_CHUNK_CBS,
        "in-flight count {in_flight} exceeded MAX_IN_FLIGHT_CHUNK_CBS ({MAX_IN_FLIGHT_CHUNK_CBS})",
    );
    assert_eq!(Arc::strong_count(&probe), 2);

    {
        let seq2 = Arc::clone(&seq);
        let cb2_seq_slot = Arc::clone(&cb2_seq);
        shared.after(Callback::Done(Box::new(move || {
            cb2_seq_slot.store(seq2.fetch_add(1, Ordering::AcqRel) + 1, Ordering::Release);
        })));
    }

    for (_, cb) in shared.pending_cbs() {
        #[allow(unsafe_code)]
        // SAFETY: `pending_cbs` returns committed command buffers from `st.retire`.
        unsafe {
            cb.wait_until_completed();
        }
    }
    for expected in seed_serial..=submitted.index {
        assert_eq!(
            shared.lock().retire_values().first().copied(),
            Some(expected),
            "chunk serials must retire strictly in FIFO order",
        );
        assert!(shared.retire_one());
    }
    assert!(
        !cb1_ran.load(Ordering::Acquire),
        "retire_one must leave queued callbacks for poll/drain",
    );

    shared
        .poll(PollType::wait_indefinitely())
        .expect("paced multi-chunk submission should drain cleanly");
    assert!(!shared.is_lost());
    assert!(shared.lock().retire_values().is_empty());
    assert_eq!(cb1_seq.load(Ordering::Acquire), 1);
    assert_eq!(cb2_seq.load(Ordering::Acquire), 2);
    assert_eq!(Arc::strong_count(&probe), 1);
}

#[test]
fn chunk_pacing_skips_blocking_when_external_wait_is_unsignaled() {
    let Some((shared, queue)) = test_device() else {
        return;
    };
    let Some(event) = shared.device.new_shared_event() else {
        return;
    };
    let total_chunks = MAX_IN_FLIGHT_CHUNK_CBS + 3;
    let probe1 = Arc::new(29u32);
    let mut enc1 = MetalEncoder::new(Arc::clone(&shared), Some("chunk-pace-ext-wait"));
    enc1.with_rec(|rec| rec.keep.retain(&probe1));
    let _ = record_pass(&enc1, &shared);
    enc1.wait_for_event(&event, 1);
    append_chunks(&enc1, &shared, total_chunks - 1);
    enc1.with_rec(|rec| {
        assert_eq!(rec.prior_cbs.len(), total_chunks - 1);
        assert!(rec.prior_cbs[0].1);
        assert!(rec.has_external_wait);
    });
    let cmd1 = enc1.finish_direct();
    drop(enc1);

    let probe2 = Arc::new(31u32);
    let mut enc2 = MetalEncoder::new(Arc::clone(&shared), Some("chunk-pace-behind-ext-wait"));
    enc2.with_rec(|rec| rec.keep.retain(&probe2));
    let _ = record_pass(&enc2, &shared);
    append_chunks(&enc2, &shared, total_chunks - 1);
    let cmd2 = enc2.finish_direct();
    drop(enc2);

    let before_last = shared.lock().last;
    let sub1 = queue.submit_direct_no_drain(cmd1);
    let sub2 = queue.submit_direct_no_drain(cmd2);
    {
        let st = shared.lock();
        shared.pace_chunk_commits(&st);
    }

    let pending = shared.pending_cbs();
    let first_status = pending
        .iter()
        .find(|(v, _)| *v == before_last + 1)
        .map(|(_, cb)| cb.status());
    let in_flight_before_signal = pending
        .iter()
        .filter(|(_, cb)| !is_completed_status(cb.status()))
        .count();
    drop(pending);
    let retire_vals = shared.lock().retire_values();

    // Signal before asserting so any failure cannot stall `Shared::drop` on the unsignaled event.
    event.set_signaled_value(1);

    assert_eq!(sub1.index, before_last + total_chunks as u64);
    assert_eq!(sub2.index, sub1.index + total_chunks as u64);
    assert!(
        matches!(first_status, Some(s) if !is_completed_status(s)),
        "external-wait chunk should still be pending before the event is signaled (status={first_status:?})",
    );
    assert!(
        in_flight_before_signal > MAX_IN_FLIGHT_CHUNK_CBS,
        "pacing should have skipped blocking (in_flight={in_flight_before_signal}, cap={MAX_IN_FLIGHT_CHUNK_CBS})",
    );
    assert_eq!(
        retire_vals,
        (before_last + 1..=sub2.index).collect::<Vec<_>>(),
    );

    shared
        .poll(PollType::wait_indefinitely())
        .expect("external-wait chunks should retire once signaled");
    assert!(!shared.is_lost());
    assert!(shared.lock().retire_values().is_empty());
    assert_eq!(Arc::strong_count(&probe1), 1);
    assert_eq!(Arc::strong_count(&probe2), 1);
}
