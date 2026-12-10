use super::*;
use crate::audio::scrub::CallbackPcmSource;
use std::f32::consts::TAU;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

#[test]
fn waveform_mipmap_pyramid_preserves_exact_min_max_and_weighted_rms_across_levels() {
    // Non-power-of-two length (1,000 mono frames) with base_samples_per_bin = 64.
    // Level 0: 16 bins (15 full 64-frame bins + 1 partial 40-frame bin).
    let mut pcm = Vec::with_capacity(1_000);
    for i in 0..1_000 {
        let s = if i == 333 {
            0.95
        } else if i == 990 {
            -0.85
        } else {
            ((i as f32) * 0.037).sin() * 0.4
        };
        pcm.push(s);
    }

    let true_min = pcm.iter().copied().fold(f32::INFINITY, f32::min);
    let true_max = pcm.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let true_rms = (pcm.iter().map(|&s| f64::from(s) * f64::from(s)).sum::<f64>()
        / (pcm.len() as f64))
        .sqrt() as f32;

    let mipmap = WaveformMipmap::from_pcm_f32(
        48_000,
        1,
        &pcm,
        WaveformConfig::new().base_samples_per_bin(64),
    )
    .expect("mipmap builds");

    assert_eq!(mipmap.total_frames(), 1_000);
    assert_eq!(mipmap.base_samples_per_bin(), 64);
    // 64 -> 128 -> 256 -> 512 -> 1024 (5 levels, top has 1 bin).
    assert_eq!(mipmap.level_count(), 5);
    assert_eq!(mipmap.level(0).unwrap().len(), 16);
    assert_eq!(mipmap.level(4).unwrap().len(), 1);

    // Top level single bin must match full-clip min, max, and exact weighted RMS!
    let top = mipmap.level(4).unwrap().get(0).unwrap();
    assert!((top.min - true_min).abs() < 1e-6);
    assert!((top.max - true_max).abs() < 1e-6);
    assert!(
        (top.rms - true_rms).abs() < 1e-5,
        "expected exact weighted RMS {true_rms}, got {}",
        top.rms
    );

    // Verify parent-child min/max invariants across every adjacent pair of levels.
    for lvl_idx in 0..(mipmap.level_count() - 1) {
        let child = mipmap.level(lvl_idx).unwrap();
        let parent = mipmap.level(lvl_idx + 1).unwrap();
        assert_eq!(parent.samples_per_bin(), child.samples_per_bin() * 2);
        for (p_idx, &p_bin) in parent.bins().iter().enumerate() {
            let left = child.bins()[p_idx * 2];
            if p_idx * 2 + 1 < child.len() {
                let right = child.bins()[p_idx * 2 + 1];
                assert_eq!(p_bin.min, left.min.min(right.min));
                assert_eq!(p_bin.max, left.max.max(right.max));
            } else {
                assert_eq!(p_bin, left);
            }
        }
    }

    // Zoom level selection and range queries.
    assert_eq!(mipmap.level_for_frames_per_pixel(10.0).unwrap().samples_per_bin(), 64);
    assert_eq!(mipmap.level_for_frames_per_pixel(200.0).unwrap().samples_per_bin(), 128);
    assert_eq!(mipmap.level_for_frames_per_pixel(1_500.0).unwrap().samples_per_bin(), 1024);

    let zoomed = mipmap.query_range(0, 1_000, 10);
    assert_eq!(zoomed.len(), 10);
    // Peak at frame 333 falls in column 3 (frames 300..400).
    assert!((zoomed[3].max - 0.95).abs() < 1e-6);
    // Negative peak at frame 990 falls in column 9 (frames 900..1000).
    assert!((zoomed[9].min + 0.85).abs() < 1e-6);
}

#[test]
fn streaming_beat_detector_localizes_pulse_train_and_ignores_silence() {
    // 3 seconds at 48 kHz with crisp 120 BPM clicks at t = 0.5 s, 1.0 s, 1.5 s, 2.0 s, 2.5 s.
    let sr = 48_000u32;
    let total = (sr as usize) * 3;
    let mut pcm = vec![0.0f32; total];
    let beat_frames = [24_000usize, 48_000, 72_000, 96_000, 120_000];
    for &bf in &beat_frames {
        for j in 0..320 {
            let env = 1.0 - (j as f32 / 320.0);
            pcm[bf + j] = (TAU * 1_000.0 * (j as f32) / (sr as f32)).sin() * 0.9 * env;
        }
    }

    let mipmap = WaveformMipmap::from_pcm_f32(
        sr,
        1,
        &pcm,
        WaveformConfig::new()
            .base_samples_per_bin(256)
            .detect_beats(true)
            .beat_sensitivity(0.5)
            .min_beat_spacing_ms(200),
    )
    .expect("mipmap with beats");

    let markers = mipmap.beat_markers();
    assert_eq!(
        markers.len(),
        beat_frames.len(),
        "expected {} beats, got {:?}",
        beat_frames.len(),
        markers
    );
    for (marker, &expected) in markers.iter().zip(beat_frames.iter()) {
        let diff = marker.frame.abs_diff(expected as u64);
        assert!(
            diff <= 960,
            "beat at {} drifted by {diff} frames from expected {expected}",
            marker.frame
        );
        assert!(marker.strength > 0.0 && marker.strength <= 1.0);
    }

    // Pure silence emits zero beat markers.
    let silent = WaveformMipmap::from_pcm_f32(
        sr,
        2,
        &vec![0.0; sr as usize * 2],
        WaveformConfig::new().detect_beats(true),
    )
    .unwrap();
    assert!(silent.beat_markers().is_empty());
}

#[test]
fn off_thread_waveform_job_streams_chunks_wakes_and_supports_cancellation() {
    let total = 48_000u64 * 2;
    let chunk_calls = Arc::new(AtomicU64::new(0));
    let chunk_calls_cb = chunk_calls.clone();
    let source = Arc::new(
        CallbackPcmSource::new(48_000, 2, total, move |start, dst| {
            chunk_calls_cb.fetch_add(1, Ordering::Relaxed);
            let frames = dst.len() / 2;
            for i in 0..frames {
                let s = (((start + i as u64) as f32) * 0.01).sin() * 0.5;
                dst[i * 2] = s;
                dst[i * 2 + 1] = -s;
            }
            Ok(frames)
        })
        .unwrap(),
    );

    let wake_count = Arc::new(AtomicUsize::new(0));
    let wake_clone = wake_count.clone();
    let waker: rune_core::Waker = Arc::new(move || {
        wake_clone.fetch_add(1, Ordering::Relaxed);
    });

    let job = WaveformBuilder::new(source)
        .config(
            WaveformConfig::new()
                .base_samples_per_bin(256)
                .chunk_frames(4_096),
        )
        .waker(waker)
        .start()
        .expect("start job");

    let mipmap = job.wait().expect("job finishes");
    assert_eq!(job.state(), WaveformState::Ready);
    assert!(job.is_done());
    assert!(job.mipmap().is_some());
    assert_eq!(mipmap.total_frames(), total);
    assert!(chunk_calls.load(Ordering::Relaxed) >= 24);
    assert!(wake_count.load(Ordering::Relaxed) >= 1);
    assert_eq!(job.progress().processed_frames, total);
    assert!((job.progress().fraction() - 1.0).abs() < 1e-6);

    // Pre-cancelled / edge-case empty source never panics.
    let empty_src = Arc::new(CallbackPcmSource::new(48_000, 1, 0, |_s, _d| Ok(0)).unwrap());
    let empty_job = WaveformBuilder::new(empty_src).start().unwrap();
    let empty_map = empty_job.wait().unwrap();
    assert_eq!(empty_map.total_frames(), 0);
    assert_eq!(empty_map.level_count(), 0);
    assert!(empty_map.level_for_frames_per_pixel(100.0).is_none());
    let queried = empty_map.query_range(0, 100, 8);
    assert_eq!(queried.len(), 8);
    assert!(queried.iter().all(|&b| b == WaveformBin::SILENT));

    // NaN / Inf sanitization & 1-frame edge case.
    let weird = WaveformMipmap::from_pcm_f32(
        48_000,
        2,
        &[f32::NAN, f32::INFINITY],
        WaveformConfig::new().base_samples_per_bin(16),
    )
    .unwrap();
    assert_eq!(weird.total_frames(), 1);
    assert_eq!(weird.level(0).unwrap().get(0).unwrap(), WaveformBin::SILENT);

    // Deterministic streaming cancellation check.
    let cancel_flag = AtomicBool::new(true);
    let slow_src = CallbackPcmSource::new(48_000, 1, 48_000, |_s, d| {
        d.fill(0.25);
        Ok(d.len())
    })
    .unwrap();
    let cancelled = build_pyramid_streaming(&slow_src, WaveformConfig::new(), Some(&cancel_flag), |_, _| {});
    assert_eq!(cancelled.unwrap_err(), WaveformError::Cancelled);
}

#[test]
fn waveform_job_clone_keeps_worker_alive_and_dropping_last_handle_cancels_worker() {
    // Dropping a clone while another handle remains alive must not cancel the job.
    let fast_src = Arc::new(
        CallbackPcmSource::new(48_000, 1, 8_192, |_s, d| {
            d.fill(0.5);
            Ok(d.len())
        })
        .unwrap(),
    );
    let job = WaveformBuilder::new(fast_src)
        .config(WaveformConfig::new().chunk_frames(1_024))
        .start()
        .expect("start job");
    let clone = job.clone();
    drop(clone);
    let mipmap = job.wait().expect("remaining handle completes");
    assert_eq!(mipmap.total_frames(), 8_192);

    // On native targets, dropping the last WaveformJob handle cancels the in-flight worker before
    // it processes subsequent chunks.
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::sync::{Condvar, Mutex};
        use std::time::Duration;

        let chunks_read = Arc::new(AtomicU64::new(0));
        let chunks_cb = chunks_read.clone();
        let entered = Arc::new((Mutex::new(false), Condvar::new()));
        let entered_cb = entered.clone();
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let release_cb = release.clone();
        let wakes = Arc::new((Mutex::new(0usize), Condvar::new()));
        let wakes_cb = wakes.clone();

        let gated_src = Arc::new(
            CallbackPcmSource::new(48_000, 1, 48_000 * 60, move |start, d| {
                chunks_cb.fetch_add(1, Ordering::AcqRel);
                if start == 0 {
                    {
                        let mut flag = entered_cb.0.lock().unwrap();
                        *flag = true;
                        entered_cb.1.notify_all();
                    }
                    let mut go = release_cb.0.lock().unwrap();
                    while !*go {
                        let (guard, timeout) = release_cb
                            .1
                            .wait_timeout(go, Duration::from_secs(2))
                            .unwrap();
                        go = guard;
                        if timeout.timed_out() {
                            break;
                        }
                    }
                }
                d.fill(0.25);
                Ok(d.len())
            })
            .unwrap(),
        );

        let waker: rune_core::Waker = Arc::new(move || {
            let mut count = wakes_cb.0.lock().unwrap();
            *count += 1;
            wakes_cb.1.notify_all();
        });

        let job = WaveformBuilder::new(gated_src)
            .config(WaveformConfig::new().chunk_frames(1_024))
            .waker(waker)
            .start()
            .expect("start gated job");

        // Wait until worker is inside chunk 0, then drop the only handle and release chunk 0.
        {
            let mut flag = entered.0.lock().unwrap();
            while !*flag {
                let (guard, timeout) = entered.1.wait_timeout(flag, Duration::from_secs(2)).unwrap();
                flag = guard;
                assert!(!timeout.timed_out(), "worker never entered first chunk");
            }
        }
        drop(job);
        {
            let mut go = release.0.lock().unwrap();
            *go = true;
            release.1.notify_all();
        }

        // Wait for progress + cancellation completion wakes and verify the worker stopped after chunk 0.
        {
            let mut count = wakes.0.lock().unwrap();
            while *count < 2 {
                let (guard, timeout) = wakes.1.wait_timeout(count, Duration::from_secs(2)).unwrap();
                count = guard;
                assert!(!timeout.timed_out(), "worker did not exit after drop cancellation");
            }
        }
        assert_eq!(chunks_read.load(Ordering::Acquire), 1);
    }
}