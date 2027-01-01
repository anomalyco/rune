use super::super::super::pcm::decode_f32_samples;
use super::super::super::playout::{Playout, ramp_frames};
use super::*;
use crate::audio::wasapi::WasapiSampleFormat;
use rune_win32::Win32::Foundation::{E_FAIL, WAIT_OBJECT_0};
use rune_win32::Win32::Media::Audio::{
    AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_E_ENDPOINT_CREATE_FAILED,
    AUDCLNT_E_RESOURCES_INVALIDATED, AUDCLNT_E_SERVICE_NOT_RUNNING,
};
use rune_win32::Win32::System::Threading::WaitForSingleObject;

const SOUND: Sound = Sound { channels: 1, rate: 1000 };

fn sample_ramp(len: usize, start: usize) -> Vec<f32> {
    (start..start + len).map(|i| i as f32).collect()
}

#[test]
fn muted_drain_drops_only_samples_behind_playback_and_keeps_future_audio_for_unmute() {
    let queue = Queue::new(SOUND);
    // Sound was buffered 1 s ahead (10.0..11.0) while unmuted, then muted at 10.0.
    queue.push_pcm(10.0, sample_ramp(500, 10_000), 0.0);
    queue.push_pcm(10.5, sample_ramp(500, 10_500), 0.0);
    assert!(queue.full());

    // Playback moves to 10.3 while muted (target 10.2): only chunks ending <= 10.2 drop.
    queue.discard_before(10.2);
    assert_eq!(queue.feed.lock().unwrap().chunks.len(), 2);

    // Playback moves past 10.5 (target 10.5): the first chunk drops, 10.5..11.0 stays ready.
    queue.discard_before(10.5);
    assert_eq!(queue.feed.lock().unwrap().chunks.len(), 1);
    assert_eq!(queue.feed.lock().unwrap().samples, 500);

    // Unmuting at 10.6 plays the already-decoded samples immediately (ramping smoothly in).
    let mut playout = Playout::new(1, 1000.0);
    let mut out = [0.0; 20];
    queue.feed.lock().unwrap().fill(&mut playout, &mut out, 1, 1000.0, 10.6, 10.6);
    let ramp = ramp_frames(1000.0);
    assert!(out[0] > 0.0 && out[0] < 10_600.0, "unmute should fade in from 0: {}", out[0]);
    assert!((out[ramp] - (10_600 + ramp) as f32).abs() < 1e-3);
    assert!((out[19] - 10_619.0).abs() < 1e-3);

    // Staying muted past 11.0 empties the queue completely.
    queue.discard_before(11.0);
    assert_eq!(queue.feed.lock().unwrap().samples, 0);
    assert!(queue.feed.lock().unwrap().chunks.is_empty());
}

#[test]
fn push_drops_samples_ending_at_or_before_unmute_skip_before() {
    let queue = Queue::new(SOUND);
    // Sample 9.90..9.95 is behind the unmute time 10.0 and dropped.
    queue.push_pcm(9.90, sample_ramp(50, 9900), 10.0);
    assert_eq!(queue.feed.lock().unwrap().samples, 0);
    // Sample 9.98..10.03 straddles 10.0 and is kept so 10.00..10.03 plays cleanly.
    let end = queue.push_pcm(9.98, sample_ramp(50, 9980), 10.0).unwrap();
    assert!((end - 10.03).abs() < 1e-9, "{end}");
    assert_eq!(queue.feed.lock().unwrap().samples, 50);
    let mut playout = Playout::new(1, 1000.0);
    let mut out = [0.0; 20];
    assert_eq!(queue.feed.lock().unwrap().fill(&mut playout, &mut out, 1, 1000.0, 10.0, 10.0), None);
    let ramp = ramp_frames(1000.0);
    assert!((out[ramp] - (10_000 + ramp) as f32).abs() < 1e-3);
}

#[test]
fn fill_continues_without_skipping_within_slop_and_jumps_past_slop() {
    let queue = Queue::new(SOUND);
    queue.push_pcm(0.0, sample_ramp(1000, 0), 0.0);
    let mut feed = queue.feed.lock().unwrap();
    let mut playout = Playout::new(1, 1000.0);
    let mut out = [0.0; 20];
    // First write starts at want and reports None.
    assert_eq!(feed.fill(&mut playout, &mut out, 1, 1000.0, 0.1, 0.1), None);
    let ramp = ramp_frames(1000.0);
    assert!((out[ramp] - (100 + ramp) as f32).abs() < 1e-3);
    assert!((out[19] - 119.0).abs() < 1e-3);
    // Small offset within SLOP (5 ms): continues at 0.120 without skipping, reports cursor - want.
    let off = feed.fill(&mut playout, &mut out, 1, 1000.0, 0.115, 0.115).unwrap();
    assert!((off - 0.005).abs() < 1e-9, "{off}");
    assert!((out[0] - 120.0).abs() < 1e-3);
    // Large offset past SLOP (seek/stall): jumps to want and reports None.
    assert_eq!(feed.fill(&mut playout, &mut out, 1, 1000.0, 0.5, 0.5), None);
    assert!((out[ramp] - (500 + ramp) as f32).abs() < 1e-3);
}

#[test]
fn clock_nudge_updates_matching_anchor_and_preserves_ui_edits() {
    let clock = Clock::default();
    let anchor = Anchor { at: rune_core::time::now(), pos: 3.0, rate: 1.0 };
    clock.set(Some(anchor));
    clock.nudge(anchor, 0.005);
    assert!((clock.get().unwrap().pos - 3.005).abs() < 1e-9);

    // UI replaced the clock (seek/pause) before the nudge landed: unchanged.
    let replaced = Anchor { pos: 9.0, ..anchor };
    clock.set(Some(replaced));
    clock.nudge(anchor, 0.005);
    assert_eq!(clock.get(), Some(replaced));

    clock.set(None);
    clock.nudge(anchor, 0.005);
    assert_eq!(clock.get(), None);
}

#[test]
fn clock_set_and_queue_flush_signal_registered_wake_event_immediately() {
    let wake = create_wake_event().unwrap();
    let clock = Clock::default();
    clock.set_wake(wake.clone());
    clock.set(Some(Anchor { at: rune_core::time::now(), pos: 1.0, rate: 1.0 }));
    // SAFETY: `wake.0` is a live kernel event handle owned by `wake`.
    assert_eq!(unsafe { WaitForSingleObject(wake.0, 0) }, WAIT_OBJECT_0);

    let queue = Queue::new(SOUND);
    queue.set_wake(wake.clone());
    queue.flush();
    // SAFETY: `wake.0` is a live kernel event handle owned by `wake`.
    assert_eq!(unsafe { WaitForSingleObject(wake.0, 0) }, WAIT_OBJECT_0);
    assert_eq!(queue.feed.lock().unwrap().flush_gen, 1);

    clock.clear_wake(&wake);
    queue.clear_wake(&wake);
}

#[test]
fn rebind_hresult_recognizes_wasapi_endpoint_invalidation_codes() {
    use crate::audio::wasapi::{E_NOTFOUND, WasapiErrorKind, classify_wasapi_hresult};
    use crate::win_com::HResult;

    assert!(is_rebind_hresult(HResult(AUDCLNT_E_DEVICE_INVALIDATED)));
    assert!(is_rebind_hresult(HResult(AUDCLNT_E_ENDPOINT_CREATE_FAILED)));
    assert!(is_rebind_hresult(HResult(AUDCLNT_E_SERVICE_NOT_RUNNING)));
    assert!(is_rebind_hresult(HResult(AUDCLNT_E_RESOURCES_INVALIDATED)));
    assert!(is_rebind_hresult(HResult(E_NOTFOUND)));
    assert!(!is_rebind_hresult(HResult(E_FAIL)));

    assert_eq!(
        classify_wasapi_hresult(AUDCLNT_E_DEVICE_INVALIDATED),
        WasapiErrorKind::DeviceInvalidated
    );
    assert_eq!(
        classify_wasapi_hresult(AUDCLNT_E_SERVICE_NOT_RUNNING),
        WasapiErrorKind::ServiceNotRunning
    );
    assert_eq!(
        classify_wasapi_hresult(AUDCLNT_E_ENDPOINT_CREATE_FAILED),
        WasapiErrorKind::EndpointCreateFailed
    );
    assert_eq!(
        classify_wasapi_hresult(AUDCLNT_E_RESOURCES_INVALIDATED),
        WasapiErrorKind::DeviceInvalidated
    );
    assert_eq!(classify_wasapi_hresult(E_NOTFOUND), WasapiErrorKind::EndpointNotFound);
    assert_eq!(classify_wasapi_hresult(E_FAIL), WasapiErrorKind::Other);
}

#[test]
fn fill_writes_through_wasapi_helper_into_unaligned_uninit_buffer() {
    let stereo = Sound { channels: 2, rate: 1000 };
    let queue = Queue::new(stereo);
    queue.set_gain(0.5);
    // Push 20 frames so steady-state frames after the 8-frame de-click ramp reach exact 0.5x gain.
    let mut pcm = Vec::with_capacity(40);
    for i in 0..20 {
        let base = (i as f32) + 1.0;
        pcm.push(base * 2.0);
        pcm.push(-base * 2.0);
    }
    queue.push_pcm(0.0, pcm, 0.0);

    let format = WasapiSampleFormat::ieee_float(stereo.channels).unwrap();
    let frames = 20usize;
    let layout = format.f32_buffer_layout(frames).unwrap();
    let mut scratch = vec![0.0_f32; layout.samples];
    let mut playout = Playout::new(usize::from(stereo.channels), f64::from(stereo.rate));
    queue.feed.lock().unwrap().fill(
        &mut playout,
        &mut scratch,
        usize::from(stereo.channels),
        f64::from(stereo.rate),
        0.0,
        0.0,
    );

    let mut backing = [std::mem::MaybeUninit::<u8>::uninit(); 256];
    let offset = 1usize;
    // SAFETY: `offset + layout.byte_len <= backing.len()` and `backing` is exclusively owned.
    let dst = unsafe { backing.as_mut_ptr().cast::<u8>().add(offset) };
    // SAFETY: `dst` is valid for `layout.byte_len` writable bytes disjoint from `scratch`.
    let written = unsafe { write_wasapi_f32_buffer(dst, frames, format, &scratch) }.unwrap();
    assert_eq!(written, layout.byte_len);

    let bytes: Vec<u8> = backing[offset..offset + written]
        .iter()
        .map(|b| {
            // SAFETY: `write_wasapi_f32_buffer` initialized all `written` bytes at `offset`.
            unsafe { b.assume_init() }
        })
        .collect();
    let decoded = decode_f32_samples(&bytes);
    let ramp = ramp_frames(f64::from(stereo.rate));
    assert!(decoded[0].abs() < 0.2, "frame 0 should fade in smoothly: {}", decoded[0]);
    for f in ramp..frames {
        let expected = (f as f32) + 1.0;
        assert!((decoded[f * 2] - expected).abs() < 1e-5);
        assert!((decoded[f * 2 + 1] - (-expected)).abs() < 1e-5);
    }
}

#[test]
fn step_drain_writes_tail_in_available_chunks_then_waits_for_zero_padding() {
    use super::fade::{DrainStep, step_drain};

    // Full 100 ms buffer (4800 frames): wait until a period drains.
    assert_eq!(step_drain(0, 864, 4_800, 4_800), DrainStep::Wait);
    // 480 frames free: write the first 480 of 864 tail frames.
    assert_eq!(step_drain(0, 864, 4_800, 4_320), DrainStep::Write(480));
    // Next period frees 480 frames: write only the remaining 384 tail frames.
    assert_eq!(step_drain(480, 864, 4_800, 4_320), DrainStep::Write(384));
    // All tail frames written: keep waiting while padding remains, finish at 0.
    assert_eq!(step_drain(864, 864, 4_800, 1), DrainStep::Wait);
    assert_eq!(step_drain(864, 864, 4_800, 0), DrainStep::Done);
    // Already-silent stream with empty tail drains remaining padding immediately.
    assert_eq!(step_drain(0, 0, 4_800, 240), DrainStep::Wait);
    assert_eq!(step_drain(0, 0, 4_800, 0), DrainStep::Done);
    // Defensive: padding exceeding reported buffer capacity never underflows.
    assert_eq!(step_drain(0, 100, 4_800, 5_000), DrainStep::Wait);
}

#[test]
fn drain_timeout_scales_with_buffer_and_caps_invalid_or_huge_values() {
    use super::fade::{MAX_DRAIN_TIMEOUT, drain_timeout};

    // 4800 (100 ms) + 864 (18 ms) + 60 ms slack = 178 ms.
    let dt = drain_timeout(4_800, 864, 48_000.0);
    assert!(dt >= Duration::from_millis(177) && dt <= Duration::from_millis(179), "{dt:?}");
    // Huge buffer is capped at MAX_DRAIN_TIMEOUT.
    assert_eq!(drain_timeout(u32::MAX, 864, 48_000.0), MAX_DRAIN_TIMEOUT);
    // Invalid sample rates fall back to a bounded slack instead of panicking.
    assert!(drain_timeout(4_800, 864, 0.0) <= MAX_DRAIN_TIMEOUT);
    assert!(drain_timeout(4_800, 864, -48_000.0) <= MAX_DRAIN_TIMEOUT);
    assert!(drain_timeout(4_800, 864, f64::NAN) <= MAX_DRAIN_TIMEOUT);
}

#[test]
fn pause_should_abort_keeps_fading_on_stale_wake_and_mute_drop() {
    use super::fade::pause_should_abort;

    // Clean pause (including stale/duplicate wake) finishes the PCM fade-out.
    assert!(!pause_should_abort(false, true, false, false));
    // `set_muted(true)` / `Output::drop` right before or after `pause()` finishes fading.
    assert!(!pause_should_abort(false, false, false, false));
    assert!(!pause_should_abort(false, false, true, true));
    // Rapid `pause() -> play()`, `seek()` flush, or default-device switch aborts immediately.
    assert!(pause_should_abort(false, true, false, true));
    assert!(pause_should_abort(false, true, true, false));
    assert!(pause_should_abort(true, true, false, false));
    assert!(pause_should_abort(true, false, false, false));
}