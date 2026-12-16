//! Deterministic unit tests for deferred per-encoder Metal command-buffer pass chunking, the
//! `MAX_PRIOR_CBS` cap, per-chunk external-wait propagation, FIFO submission, and `prior_cbs`
//! cleanup ahead of `Keep`.

use std::ptr;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use rune_objc::metal::MTLCommandBuffer;

use super::super::compute::open_pass_encoder;
use super::super::device::{self, Shared, fault};
use super::super::queue::MetalQueue;
use super::super::submit::Keep;
use super::{MAX_PASSES_PER_CB, MAX_PRIOR_CBS, MetalEncoder, Obj};
use crate::types::{DeviceDescriptor, Features, PollType};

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
    assert_eq!(MAX_PASSES_PER_CB, 256);
    assert_eq!(MAX_PRIOR_CBS, 31);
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
