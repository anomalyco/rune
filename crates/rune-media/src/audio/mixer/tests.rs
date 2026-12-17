use super::*;
use crate::audio::{AudioClip, AudioOutputSpec, AudioOutputState, SampleFormat};
use std::sync::Arc;

fn const_clip(sample_rate: u32, channels: u16, frames: usize, value: f32) -> Arc<AudioClip> {
    Arc::new(
        AudioClip::from_pcm_f32(sample_rate, channels, vec![value; frames * usize::from(channels)])
            .expect("valid clip"),
    )
}

#[test]
fn multi_track_mixer_sums_dialogue_music_and_reference_sample_exact() {
    let cfg = MixerConfig::new(48_000, 2).expect("valid config");
    let mut mixer = MultiTrackMixer::new(cfg).expect("valid mixer");

    let dialogue = mixer
        .add_track(
            const_clip(48_000, 2, 128, 0.4),
            TrackConfig::new(TrackRole::Dialogue).gain(1.0),
        )
        .unwrap();
    let music = mixer
        .add_track(
            const_clip(48_000, 2, 128, 0.2),
            TrackConfig::new(TrackRole::Music).gain(0.5),
        )
        .unwrap();
    let reference = mixer
        .add_track(
            const_clip(48_000, 2, 128, 0.3),
            TrackConfig::new(TrackRole::Reference).gain(1.0),
        )
        .unwrap();

    assert_eq!(mixer.track_count(), 3);
    assert_eq!(dialogue.role(), TrackRole::Dialogue);
    assert_eq!(music.role(), TrackRole::Music);
    assert_eq!(reference.role(), TrackRole::Reference);

    // Expected sum: 0.4 * 1.0 + 0.2 * 0.5 + 0.3 * 1.0 = 0.8 on both L and R.
    let mut out = vec![0.0f32; 64 * 2];
    let mixed = mixer.mix_block(0, &mut out).unwrap();
    assert_eq!(mixed, 64);
    for &s in &out {
        assert!((s - 0.8).abs() < 1e-6, "expected 0.8, got {s}");
    }

    // Lock-free solo on dialogue immediately isolates dialogue (0.4).
    dialogue.set_solo(true);
    assert!(mixer.any_solo());
    mixer.mix_block(0, &mut out).unwrap();
    for &s in &out {
        assert!((s - 0.4).abs() < 1e-6, "expected 0.4 soloed, got {s}");
    }

    // Adding solo on reference sums dialogue + reference (0.4 + 0.3 = 0.7).
    reference.set_solo(true);
    mixer.mix_block(0, &mut out).unwrap();
    for &s in &out {
        assert!((s - 0.7).abs() < 1e-6, "expected 0.7 dual-soloed, got {s}");
    }

    // Solo-in-place: muting a soloed track silences it cleanly (leaves only reference 0.3).
    dialogue.set_muted(true);
    mixer.mix_block(0, &mut out).unwrap();
    for &s in &out {
        assert!((s - 0.3).abs() < 1e-6, "expected 0.3 when dialogue solo+muted, got {s}");
    }

    // Clearing all solos restores unmuted tracks: music (0.1) + reference (0.3) = 0.4.
    dialogue.set_solo(false);
    reference.set_solo(false);
    assert!(!mixer.any_solo());
    mixer.mix_block(0, &mut out).unwrap();
    for &s in &out {
        assert!((s - 0.4).abs() < 1e-6, "expected 0.4 unsoloed, got {s}");
    }
}

#[test]
fn scheduled_solo_and_mute_events_switch_at_exact_sample_boundaries() {
    let cfg = MixerConfig::new(48_000, 1).unwrap();
    let mut mixer = MultiTrackMixer::new(cfg).unwrap();

    let t1 = mixer
        .add_track(const_clip(48_000, 1, 256, 0.5), TrackConfig::new(TrackRole::Dialogue))
        .unwrap();
    let t2 = mixer
        .add_track(const_clip(48_000, 1, 256, 0.25), TrackConfig::new(TrackRole::Music))
        .unwrap();

    // Schedule sample-exact switches inside a single 64-frame block [0..64):
    // - [0..17): t1 + t2 = 0.75
    // - [17..35): mute t1 -> only t2 = 0.25
    // - [35..50): unmute t1 + solo t1 -> only t1 = 0.50
    // - [50..64): unsolo t1 + gain t2 = 2.0 -> 0.50 + 0.50 = 1.00
    mixer
        .schedule_event(MixerEvent::new(17, t1.id(), MixerEventKind::SetMute(true)))
        .unwrap();
    mixer
        .schedule_event(MixerEvent::new(35, t1.id(), MixerEventKind::SetMute(false)))
        .unwrap();
    mixer
        .schedule_event(MixerEvent::new(35, t1.id(), MixerEventKind::SetSolo(true)))
        .unwrap();
    mixer
        .schedule_event(MixerEvent::new(50, t1.id(), MixerEventKind::SetSolo(false)))
        .unwrap();
    mixer
        .schedule_event(MixerEvent::new(50, t2.id(), MixerEventKind::SetGain(2.0)))
        .unwrap();

    let mut out = vec![0.0f32; 64];
    mixer.mix_block(0, &mut out).unwrap();
    assert_eq!(mixer.pending_event_count(), 0);

    for (i, &sample) in out.iter().enumerate() {
        let expected = if i < 17 {
            0.75
        } else if i < 35 {
            0.25
        } else if i < 50 {
            0.50
        } else {
            1.00
        };
        assert!(
            (sample - expected).abs() < 1e-6,
            "frame {i}: expected {expected}, got {sample}"
        );
    }
}

#[test]
fn stereo_pan_track_offset_chunking_and_output_limiters_behave_cleanly() {
    // Use tiny max_block_frames (16) and render 64 frames to prove zero-alloc internal chunking.
    let cfg = MixerConfig::new(48_000, 2)
        .unwrap()
        .max_block_frames(16)
        .limiter(OutputLimiter::HardClip);
    let mut mixer = MultiTrackMixer::new(cfg).unwrap();

    // Mono track starting at timeline frame 10, panned hard left (-1.0), gain 2.0 on 0.75 -> 1.5 -> hard clipped to 1.0 on L, 0.0 on R!
    let _t = mixer
        .add_track(
            const_clip(48_000, 1, 100, 0.75),
            TrackConfig::new(TrackRole::Effects)
                .gain(2.0)
                .pan(-1.0)
                .start_frame(10),
        )
        .unwrap();

    let mut out = vec![0.0f32; 64 * 2];
    mixer.mix_block(0, &mut out).unwrap();

    for i in 0..10 {
        assert_eq!(out[i * 2], 0.0);
        assert_eq!(out[i * 2 + 1], 0.0);
    }
    for i in 10..64 {
        assert!((out[i * 2] - 1.0).abs() < 1e-6, "frame {i} L should hard-clip to 1.0");
        assert!(out[i * 2 + 1].abs() < 1e-6, "frame {i} R should be 0.0 at hard left");
    }
}

#[test]
fn mixer_validates_errors_and_integrates_with_silent_audio_output() {
    let cfg = MixerConfig::new(48_000, 2).unwrap().max_events(1);
    let mut mixer = MultiTrackMixer::new(cfg).unwrap();

    // Sample-rate mismatch rejected cleanly.
    let wrong_sr = const_clip(44_100, 2, 64, 0.5);
    assert!(matches!(
        mixer.add_track(wrong_sr, TrackConfig::default()),
        Err(MixerError::SampleRateMismatch {
            expected: 48_000,
            actual: 44_100
        })
    ));

    let handle = mixer
        .add_track(const_clip(48_000, 2, 1_024, 0.25), TrackConfig::default())
        .unwrap();

    // Bounded event queue rejects overflow cleanly.
    mixer
        .schedule_event(MixerEvent::new(10, handle.id(), MixerEventKind::SetMute(true)))
        .unwrap();
    assert!(matches!(
        mixer.schedule_event(MixerEvent::new(20, handle.id(), MixerEventKind::SetMute(false))),
        Err(MixerError::EventQueueFull { capacity: 1 })
    ));

    // Direct integration with AudioOutput::open_silent via AudioMixerOutput.
    let spec = AudioOutputSpec::new(SampleFormat::F32, 48_000, 2);
    let out = AudioMixerOutput::open_silent(mixer, spec).expect("open silent mixer output");
    assert_eq!(out.output().state(), AudioOutputState::Paused);
    out.seek_frame(120);
    assert_eq!(out.position_frame(), 120);
    out.play();
    assert_eq!(out.output().state(), AudioOutputState::Playing);
    out.pause();
    assert_eq!(out.output().state(), AudioOutputState::Paused);
}

#[test]
fn solo_overrides_mute_soft_clip_gain_ramp_and_track_removal() {
    let cfg = MixerConfig::new(48_000, 1)
        .unwrap()
        .solo_mode(SoloMode::SoloOverridesMute)
        .limiter(OutputLimiter::SoftClip)
        .ramp_frames(16);
    let mut mixer = MultiTrackMixer::new(cfg).unwrap();

    let t1 = mixer
        .add_track(
            const_clip(48_000, 1, 128, 0.8),
            TrackConfig::new(TrackRole::Dialogue).muted(true).solo(true),
        )
        .unwrap();
    let t2 = mixer
        .add_track(
            const_clip(48_000, 1, 128, 0.5),
            TrackConfig::new(TrackRole::Music),
        )
        .unwrap();

    // SoloOverridesMute plays soloed t1 even though muted=true, soft-clipped via tanh(0.8).
    let mut out = vec![0.0f32; 32];
    mixer.mix_block(0, &mut out).unwrap();
    let expected = 0.8f32.tanh();
    assert!((out[0] - expected).abs() < 1e-6);

    // Turning solo off while muted ramps t1 down smoothly over 16 frames while t2 ramps up.
    t1.set_solo(false);
    let mut ramped = vec![0.0f32; 32];
    mixer.mix_block(32, &mut ramped).unwrap();
    let target_t2 = 0.5f32.tanh();
    assert!((ramped[31] - target_t2).abs() < 1e-5);
    assert!(ramped[0] > target_t2);

    // Removing tracks cleans up cleanly and rejects unknown IDs.
    mixer.remove_track(t1.id()).unwrap();
    assert_eq!(mixer.track_count(), 1);
    assert!(matches!(
        mixer.remove_track(t1.id()),
        Err(MixerError::TrackNotFound(_))
    ));
    assert!(mixer.track_handle(t2.id()).is_some());
}

#[test]
fn unity_gain_no_limiter_sanitizes_overflowed_track_sums_and_caps_initial_event_alloc() {
    let cfg = MixerConfig::new(48_000, 1)
        .unwrap()
        .limiter(OutputLimiter::None)
        .master_gain(1.0)
        .max_events(usize::MAX);
    let mut mixer = MultiTrackMixer::new(cfg).unwrap();
    assert_eq!(mixer.events.capacity(), DEFAULT_MAX_EVENTS);

    // Runtime `max_events` enforcement remains unchanged for smaller and larger limits.
    let small_cfg = MixerConfig::new(48_000, 1).unwrap().max_events(2);
    let mut small = MultiTrackMixer::new(small_cfg).unwrap();
    let small_t = small
        .add_track(
            const_clip(48_000, 1, 4, 0.25),
            TrackConfig::new(TrackRole::Dialogue),
        )
        .unwrap();
    small
        .schedule_event(MixerEvent::new(0, small_t.id(), MixerEventKind::SetMute(false)))
        .unwrap();
    small
        .schedule_event(MixerEvent::new(1, small_t.id(), MixerEventKind::SetMute(true)))
        .unwrap();
    assert!(matches!(
        small.schedule_event(MixerEvent::new(2, small_t.id(), MixerEventKind::SetMute(false))),
        Err(MixerError::EventQueueFull { capacity: 2 })
    ));

    let t_pos = mixer
        .add_track(
            const_clip(48_000, 1, 4, f32::MAX),
            TrackConfig::new(TrackRole::Dialogue),
        )
        .unwrap();
    for frame in 0..=DEFAULT_MAX_EVENTS as u64 {
        mixer
            .schedule_event(MixerEvent::new(
                frame + 100,
                t_pos.id(),
                MixerEventKind::SetGain(1.0),
            ))
            .unwrap();
    }
    assert_eq!(mixer.pending_event_count(), DEFAULT_MAX_EVENTS + 1);
    mixer.clear_scheduled_events();

    // Two +f32::MAX tracks sum to +inf; unity gain with OutputLimiter::None sanitizes to 0.0.
    let t_pos2 = mixer
        .add_track(
            const_clip(48_000, 1, 4, f32::MAX),
            TrackConfig::new(TrackRole::Music),
        )
        .unwrap();
    let mut out = vec![1.0f32; 4];
    mixer.mix_block(0, &mut out).unwrap();
    assert_eq!(out, vec![0.0; 4]);

    // +inf + -inf = NaN at unity gain sanitizes to 0.0, while finite sums stay exact.
    t_pos.set_gain(2.0);
    t_pos2.set_muted(true);
    let t_neg = mixer
        .add_track(
            const_clip(48_000, 1, 4, -f32::MAX),
            TrackConfig::new(TrackRole::Reference).gain(2.0),
        )
        .unwrap();
    mixer.mix_block(0, &mut out).unwrap();
    assert_eq!(out, vec![0.0; 4]);

    t_pos.set_muted(true);
    t_neg.set_muted(true);
    mixer
        .add_track(
            const_clip(48_000, 1, 4, 0.75),
            TrackConfig::new(TrackRole::Dialogue),
        )
        .unwrap();
    mixer.mix_block(0, &mut out).unwrap();
    assert_eq!(out, vec![0.75; 4]);
}

#[test]
fn mix_block_crosses_u64_max_without_dropping_frames_events_or_gain_ramps() {
    for max_block in [1usize, 2, 16] {
        let cfg = MixerConfig::new(48_000, 1).unwrap().max_block_frames(max_block);
        let mut mixer = MultiTrackMixer::new(cfg).unwrap();
        let track = mixer
            .add_track(
                const_clip(48_000, 1, 4, 0.5),
                TrackConfig::new(TrackRole::Dialogue).start_frame(u64::MAX - 1),
            )
            .unwrap();
        mixer
            .schedule_event(MixerEvent::new(u64::MAX, track.id(), MixerEventKind::SetGain(2.0)))
            .unwrap();

        let mut out = vec![99.0f32; 6];
        assert_eq!(mixer.mix_block(u64::MAX - 2, &mut out).unwrap(), 6);
        assert_eq!(mixer.pending_event_count(), 0, "max_block={max_block}");
        assert_eq!(track.gain(), 2.0, "max_block={max_block}");
        assert_eq!(out, vec![0.0, 0.5, 1.0, 0.0, 0.0, 0.0], "max_block={max_block}");
    }

    let run_tail_ramp = |max_block: usize, ramp_frames: usize, tail_len: usize| -> f32 {
        let cfg = MixerConfig::new(48_000, 1)
            .unwrap()
            .max_block_frames(max_block)
            .ramp_frames(ramp_frames);
        let mut mixer = MultiTrackMixer::new(cfg).unwrap();
        let track = mixer
            .add_track(const_clip(48_000, 1, 4, 0.5), TrackConfig::new(TrackRole::Dialogue))
            .unwrap();
        let mut prime = [0.0f32; 1];
        mixer.mix_block(0, &mut prime).unwrap();
        assert_eq!(mixer.tracks[0].smoothed_gain, 1.0);
        mixer
            .schedule_event(MixerEvent::new(u64::MAX, track.id(), MixerEventKind::SetGain(0.0)))
            .unwrap();
        let mut tail = vec![9.0f32; tail_len];
        assert_eq!(mixer.mix_block(u64::MAX, &mut tail).unwrap(), tail_len);
        assert_eq!(mixer.pending_event_count(), 0);
        assert_eq!(track.gain(), 0.0);
        assert_eq!(tail, vec![0.0; tail_len]);
        mixer.tracks[0].smoothed_gain
    };

    for (ramp_frames, tail_len, expected) in [(4usize, 4usize, Some(0.0f32)), (4, 2, Some(0.5)), (5, 3, None)] {
        let reference = run_tail_ramp(16, ramp_frames, tail_len);
        if let Some(exp) = expected {
            assert_eq!(reference, exp, "ramp_frames={ramp_frames} tail_len={tail_len}");
        }
        for max_block in [1usize, 2, 4] {
            let got = run_tail_ramp(max_block, ramp_frames, tail_len);
            assert_eq!(
                got.to_bits(),
                reference.to_bits(),
                "ramp parity mismatch: ramp_frames={ramp_frames} tail_len={tail_len} max_block={max_block} got={got} ref={reference}"
            );
        }
    }

    let mut sep = MultiTrackMixer::new(MixerConfig::new(48_000, 1).unwrap().ramp_frames(5)).unwrap();
    let sep_track = sep
        .add_track(const_clip(48_000, 1, 4, 0.5), TrackConfig::new(TrackRole::Dialogue))
        .unwrap();
    let mut one = [0.0f32; 1];
    sep.mix_block(0, &mut one).unwrap();
    sep_track.set_gain(0.0);
    for frame in 100..103 {
        sep.mix_block(frame, &mut one).unwrap();
    }
    assert_eq!(sep.tracks[0].smoothed_gain.to_bits(), run_tail_ramp(16, 5, 3).to_bits());
}