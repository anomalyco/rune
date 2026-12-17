use super::coreaudio::{
    CoreAudioOutputTiming, IOS_AUDIO_QUEUE_BUFFERS, MACOS_AUDIO_QUEUE_BUFFERS,
    MAX_AUDIO_QUEUE_BUFFERS, MIN_QUEUE_BUFFER_FRAMES, RESAMPLE_LOOKAHEAD_FRAMES,
    plan_coreaudio_pool, plan_coreaudio_pool_for, timing_from_ios_session,
};

fn timing_for(rate: u32, buffer_frame_size: u32) -> CoreAudioOutputTiming {
    CoreAudioOutputTiming {
        nominal_sample_rate: rate,
        buffer_frame_size,
        safety_offset_frames: 0,
        device_latency_frames: 0,
        stream_latency_frames: 0,
    }
}

#[test]
fn pool_constants_preserve_macos_triple_buffer_and_ios_eight_buffer_bounds() {
    assert_eq!(MACOS_AUDIO_QUEUE_BUFFERS, 3);
    assert_eq!(IOS_AUDIO_QUEUE_BUFFERS, 8);
    assert_eq!(MAX_AUDIO_QUEUE_BUFFERS, 8);
    const { assert!(MACOS_AUDIO_QUEUE_BUFFERS <= IOS_AUDIO_QUEUE_BUFFERS) };
    const { assert!(IOS_AUDIO_QUEUE_BUFFERS <= MAX_AUDIO_QUEUE_BUFFERS) };
}

#[test]
fn macos_pool_plan_keeps_three_buffers_and_two_buffer_start_for_default_and_explicit_latency() {
    let hw = timing_for(48_000, 512);

    for explicit in [false, true] {
        let pull = plan_coreaudio_pool_for(48_000, 10, hw, MACOS_AUDIO_QUEUE_BUFFERS, explicit);
        assert_eq!(pull.buffer_count, 3);
        assert_eq!(pull.frames_per_buf, 512);
        assert_eq!(pull.start_enqueued_buffers, 2);

        let push = plan_coreaudio_pool_for(48_000, 36, hw, MACOS_AUDIO_QUEUE_BUFFERS, explicit);
        assert_eq!(push.buffer_count, 3);
        assert_eq!(push.frames_per_buf, 576);
        assert_eq!(push.start_enqueued_buffers, 2);

        let large = plan_coreaudio_pool_for(48_000, 120, hw, MACOS_AUDIO_QUEUE_BUFFERS, explicit);
        assert_eq!(large.buffer_count, 3);
        assert_eq!(large.frames_per_buf, 1_920);
        assert_eq!(large.start_enqueued_buffers, 2);
    }

    assert_eq!(
        plan_coreaudio_pool(48_000, 36, hw),
        plan_coreaudio_pool_for(48_000, 36, hw, MACOS_AUDIO_QUEUE_BUFFERS, false)
    );
}

#[test]
fn ios_default_pool_uses_eight_buffers_with_fast_two_buffer_start() {
    // Typical iOS AVAudioSession: 48 kHz, 1024-frame (21.33 ms) I/O slice, 12 ms output latency.
    let ios_timing = timing_from_ios_session(48_000.0, 1024.0 / 48_000.0, 0.012);
    assert_eq!(ios_timing.nominal_sample_rate, 48_000);
    assert_eq!(ios_timing.buffer_frame_size, 1_024);

    // Default push mode (target_latency: None -> 36 ms push default) gets 8 full I/O slices (~171 ms
    // of locked-screen runway) while priming/starting after only 2 buffers (~42.7 ms startup).
    let push = plan_coreaudio_pool_for(48_000, 36, ios_timing, IOS_AUDIO_QUEUE_BUFFERS, false);
    assert_eq!(push.buffer_count, 8);
    assert_eq!(push.frames_per_buf, 1_024);
    assert_eq!(push.start_enqueued_buffers, 2);
    assert_eq!(push.buffer_count * push.frames_per_buf, 8_192);

    // Default pull mode (target_latency: None -> 10 ms pull default) likewise gets 8 buffers
    // floored to the 1024-frame iOS slice with fast 2-buffer start.
    let pull = plan_coreaudio_pool_for(48_000, 10, ios_timing, IOS_AUDIO_QUEUE_BUFFERS, false);
    assert_eq!(pull.buffer_count, 8);
    assert_eq!(pull.frames_per_buf, 1_024);
    assert_eq!(pull.start_enqueued_buffers, 2);

    // Resampled 44.1 kHz stream against a 48 kHz iOS session still adds resampler lookahead.
    let resampled = plan_coreaudio_pool_for(44_100, 36, ios_timing, IOS_AUDIO_QUEUE_BUFFERS, false);
    assert_eq!(resampled.buffer_count, 8);
    assert_eq!(resampled.start_enqueued_buffers, 2);
    assert_eq!(
        resampled.frames_per_buf,
        resampled.hal_slice_frames + RESAMPLE_LOOKAHEAD_FRAMES
    );
}

#[test]
fn ios_explicit_target_latency_clamps_buffer_count_between_three_and_eight() {
    let ios_timing = timing_from_ios_session(48_000.0, 1024.0 / 48_000.0, 0.012);

    // Low explicit latency (0 ms, 10 ms, 20 ms, 60 ms) shrinks the pool down to 3 buffers.
    for low_ms in [0, 10, 20, 60] {
        let plan =
            plan_coreaudio_pool_for(48_000, low_ms, ios_timing, IOS_AUDIO_QUEUE_BUFFERS, true);
        assert_eq!(plan.buffer_count, 3, "low explicit latency {low_ms}ms must clamp to 3 buffers");
        assert_eq!(plan.frames_per_buf, 1_024);
        assert_eq!(plan.start_enqueued_buffers, 2);
    }

    // Mid explicit latency (100 ms -> 4800 frames / 1024 = 5 buffers) scales proportionally.
    let mid = plan_coreaudio_pool_for(48_000, 100, ios_timing, IOS_AUDIO_QUEUE_BUFFERS, true);
    assert_eq!(mid.buffer_count, 5);
    assert_eq!(mid.frames_per_buf, 1_024);
    assert_eq!(mid.start_enqueued_buffers, 2);

    // High explicit latency (300 ms -> 14400 frames) caps at 8 buffers and grows frames_per_buf.
    let high = plan_coreaudio_pool_for(48_000, 300, ios_timing, IOS_AUDIO_QUEUE_BUFFERS, true);
    assert_eq!(high.buffer_count, 8);
    assert_eq!(high.frames_per_buf, 1_800);
    assert_eq!(high.start_enqueued_buffers, 2);
    assert_eq!(high.buffer_count * high.frames_per_buf, 14_400);

    // Tiny HAL slice with explicit 1 ms latency never divides by zero and respects MIN_QUEUE_BUFFER_FRAMES.
    let tiny = plan_coreaudio_pool_for(
        48_000,
        1,
        timing_for(48_000, 16),
        IOS_AUDIO_QUEUE_BUFFERS,
        true,
    );
    assert_eq!(tiny.buffer_count, 3);
    assert_eq!(tiny.frames_per_buf, MIN_QUEUE_BUFFER_FRAMES);
    assert_eq!(tiny.start_enqueued_buffers, 2);
}
