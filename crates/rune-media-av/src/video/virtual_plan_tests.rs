use super::*;
use crate::video::{Control, Meta};
use crate::video::phases::{Event, step};
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Clone, Debug, PartialEq, Eq)]
struct MockFrame {
    index: usize,
    size: (u32, u32),
}

#[derive(Default)]
struct Metrics {
    opens: Vec<(f64, (u32, u32))>,
    samples_decoded: usize,
    gop_decodes: usize,
}

struct MockStream {
    frames: Vec<(f64, Option<f64>)>,
    cursor: usize,
    size: (u32, u32),
    metrics: Rc<RefCell<Metrics>>,
}

impl SampleStream<MockFrame> for MockStream {
    fn next_sample(&mut self) -> Result<Option<TimedSample<MockFrame>>, String> {
        if self.cursor >= self.frames.len() {
            return Ok(None);
        }
        let idx = self.cursor;
        self.cursor += 1;
        self.metrics.borrow_mut().samples_decoded += 1;
        let (pts, end) = self.frames[idx];
        Ok(Some(TimedSample {
            pts,
            end,
            frame: MockFrame { index: idx, size: self.size },
        }))
    }
}

/// Builds a 30 fps 5-second clip (150 frames, keyframe every 60 frames) matching issue #6087.
fn clip_150(with_durations: bool) -> Vec<(f64, Option<f64>)> {
    let dt = 1.0 / 30.0;
    (0..150)
        .map(|i| {
            let pts = i as f64 * dt;
            (pts, with_durations.then_some(pts + dt))
        })
        .collect()
}

/// Simulates `AVAssetReader::setTimeRange`: skips samples whose `pts + 1e-6 < start`, charging
/// keyframe-distance decode cost for the GOP preceding `cursor`.
fn open_mock(
    frames: &[(f64, Option<f64>)],
    keyframe_stride: usize,
    metrics: &Rc<RefCell<Metrics>>,
    start: f64,
    size: (u32, u32),
) -> Result<MockStream, String> {
    let cursor = frames
        .iter()
        .position(|(pts, _)| *pts + 1e-6 >= start)
        .unwrap_or(frames.len());
    let gop_cost = if cursor < frames.len() {
        (cursor % keyframe_stride) + 1
    } else {
        0
    };
    {
        let mut m = metrics.borrow_mut();
        m.opens.push((start, size));
        m.gop_decodes += gop_cost;
    }
    Ok(MockStream {
        frames: frames.to_vec(),
        cursor,
        size,
        metrics: Rc::clone(metrics),
    })
}

#[test]
fn sequential_forward_stepping_decodes_one_frame_at_a_time_with_single_open() {
    let frames = clip_150(true);
    let dt = 1.0 / 30.0;
    let metrics = Rc::new(RefCell::new(Metrics::default()));
    let mut dec = SequentialDecoder::new();

    for i in 0..150usize {
        let before_samples = metrics.borrow().samples_decoded;
        let before_opens = metrics.borrow().opens.len();
        let target = (i as f64 + 0.5) * dt;
        let (frame, pts) = dec
            .decode((1920, 1080), target, dt, Some((1440, 800)), |s, sz| {
                open_mock(&frames, 60, &metrics, s, sz)
            })
            .unwrap();
        assert_eq!(frame.index, i, "frame {i} index");
        assert_eq!(frame.size, (1440, 810), "frame {i} scaled to drawn size");
        assert!((pts - i as f64 * dt).abs() < 1e-9);
        assert_eq!(
            metrics.borrow().samples_decoded - before_samples,
            1,
            "frame {i} must decode exactly 1 sample forward (no keyframe distance growth)"
        );
        if i > 0 {
            assert_eq!(
                metrics.borrow().opens.len(),
                before_opens,
                "frame {i} must reuse the open sequential reader"
            );
        }
    }
    assert_eq!(metrics.borrow().opens.len(), 1, "entire 5s playback uses one reader");
    assert_eq!(metrics.borrow().gop_decodes, 1, "only keyframe 0 decoded on initial open");
}

#[test]
fn drawn_size_cap_only_reconfigures_when_size_grows() {
    let frames = clip_150(true);
    let dt = 1.0 / 30.0;
    let metrics = Rc::new(RefCell::new(Metrics::default()));
    let mut dec = SequentialDecoder::new();

    // Start at 480x270: decodes at 480x270 (never 1080p).
    let (f0, _) = dec
        .decode((1920, 1080), 0.5 * dt, dt, Some((480, 270)), |s, sz| {
            open_mock(&frames, 60, &metrics, s, sz)
        })
        .unwrap();
    assert_eq!(f0.size, (480, 270));
    assert_eq!(metrics.borrow().opens.len(), 1);

    // Steady size or shrink keeps the active reader without reconfiguring.
    let (f1, _) = dec
        .decode((1920, 1080), 1.5 * dt, dt, Some((320, 180)), |s, sz| {
            open_mock(&frames, 60, &metrics, s, sz)
        })
        .unwrap();
    assert_eq!(f1.index, 1);
    assert_eq!(f1.size, (480, 270));
    assert_eq!(metrics.borrow().opens.len(), 1, "shrinking must not recreate reader");

    // Growing to 1440x800 reconfigures to 1440x810 from the next frame.
    let (f2, _) = dec
        .decode((1920, 1080), 2.5 * dt, dt, Some((1440, 800)), |s, sz| {
            open_mock(&frames, 60, &metrics, s, sz)
        })
        .unwrap();
    assert_eq!(f2.index, 2);
    assert_eq!(f2.size, (1440, 810));
    assert_eq!(metrics.borrow().opens.len(), 2, "growing must reconfigure reader");

    // Next frame at 1440x800 stays on the new reader.
    let (f3, _) = dec
        .decode((1920, 1080), 3.5 * dt, dt, Some((1440, 800)), |s, sz| {
            open_mock(&frames, 60, &metrics, s, sz)
        })
        .unwrap();
    assert_eq!(f3.index, 3);
    assert_eq!(f3.size, (1440, 810));
    assert_eq!(metrics.borrow().opens.len(), 2);

    // Growing past natural 1080p caps at natural 1920x1080 and never upscales or reopens again.
    let (f4, _) = dec
        .decode((1920, 1080), 4.5 * dt, dt, Some((2880, 1600)), |s, sz| {
            open_mock(&frames, 60, &metrics, s, sz)
        })
        .unwrap();
    assert_eq!(f4.size, (1920, 1080));
    assert_eq!(metrics.borrow().opens.len(), 3);

    let (f5, _) = dec
        .decode((1920, 1080), 5.5 * dt, dt, Some((3840, 2160)), |s, sz| {
            open_mock(&frames, 60, &metrics, s, sz)
        })
        .unwrap();
    assert_eq!(f5.size, (1920, 1080));
    assert_eq!(metrics.borrow().opens.len(), 3, "already at natural max; no further reopen");
}

#[test]
fn seek_loop_and_rate_land_on_exact_frames_matching_direct_seeks() {
    let frames = clip_150(true);
    let dt = 1.0 / 30.0;
    let meta = Meta { duration: 5.0, size: Some((1920, 1080)), frame: Some(dt), sound: false };

    let checkpoints = [0.0, 0.5, 1.95, 2.0, 2.05, 3.3, 4.0, 4.9];

    // Route 1: sequential playback from 0.
    let seq_metrics = Rc::new(RefCell::new(Metrics::default()));
    let mut seq = SequentialDecoder::new();
    let mut by_play = Vec::new();
    for i in 0..150usize {
        let (f, pts) = seq
            .decode((1920, 1080), meta.frame_time(i as i64), dt, Some((1440, 800)), |s, sz| {
                open_mock(&frames, 60, &seq_metrics, s, sz)
            })
            .unwrap();
        by_play.push((f.index, pts));
    }

    // Route 2: direct seeks in arbitrary order (forward jumps, backward seeks, keyframe hits).
    for &t in &checkpoints {
        let idx = meta.frame_index(t);
        let direct_metrics = Rc::new(RefCell::new(Metrics::default()));
        let mut direct = SequentialDecoder::new();
        let (f, pts) = direct
            .decode((1920, 1080), meta.frame_time(idx), dt, Some((1440, 800)), |s, sz| {
                open_mock(&frames, 60, &direct_metrics, s, sz)
            })
            .unwrap();
        assert_eq!(
            (f.index, (pts * 1e6).round()),
            (by_play[idx as usize].0, (by_play[idx as usize].1 * 1e6).round()),
            "direct seek at {t}s must match sequential play"
        );
        // Keyframe seeks (0.0, 2.0, 4.0) land directly on the keyframe with GOP cost 1.
        if (idx % 60) == 0 {
            assert_eq!(
                direct_metrics.borrow().gop_decodes,
                1,
                "keyframe seek at {t}s must not decode the preceding GOP"
            );
        }
    }

    // Exercise Control loops + rate=2.0 + backward seeks through the same decoder.
    let mut c = Control::default();
    c.open(Ok(meta));
    step(&mut c, Event::Play);
    c.looping = true;
    c.rate = 2.0;

    let metrics = Rc::new(RefCell::new(Metrics::default()));
    let mut dec = SequentialDecoder::new();
    for k in 0..90 {
        c.advance_virtual(k as f64 / 30.0);
        let want = meta.frame_index(c.time);
        let (f, _) = dec
            .decode((1920, 1080), meta.frame_time(want), dt, Some((480, 270)), |s, sz| {
                open_mock(&frames, 60, &metrics, s, sz)
            })
            .unwrap();
        assert_eq!(f.index, want as usize, "2x looped playback tick {k}");
    }
    // 90 ticks at 2x = 6.0s -> 1 wrap across 5.0s -> only 2 opens total (initial + 1 loop wrap)!
    assert_eq!(metrics.borrow().opens.len(), 2, "2x playback + 1 loop wrap uses 2 opens");

    // Large forward jump re-seeks directly instead of stepping dozens of frames.
    let before_samples = metrics.borrow().samples_decoded;
    let before_opens = metrics.borrow().opens.len();
    let jump_idx = meta.frame_index(4.0);
    let (f, _) = dec
        .decode((1920, 1080), meta.frame_time(jump_idx), dt, Some((480, 270)), |s, sz| {
            open_mock(&frames, 60, &metrics, s, sz)
        })
        .unwrap();
    assert_eq!(f.index, jump_idx as usize);
    assert_eq!(metrics.borrow().opens.len(), before_opens + 1);
    assert_eq!(metrics.borrow().samples_decoded - before_samples, 1);
}

#[test]
fn lookahead_without_sample_durations_and_vfr_hold_retry_work_exactly() {
    // Missing sample durations (`end = None`): must peek 1 sample ahead and preserve it for the next pull.
    let frames = clip_150(false);
    let dt = 1.0 / 30.0;
    let metrics = Rc::new(RefCell::new(Metrics::default()));
    let mut dec = SequentialDecoder::new();

    for i in 0..10usize {
        let (f, _) = dec
            .decode((1920, 1080), (i as f64 + 0.5) * dt, dt, None, |s, sz| {
                open_mock(&frames, 60, &metrics, s, sz)
            })
            .unwrap();
        assert_eq!(f.index, i);
    }
    assert_eq!(metrics.borrow().opens.len(), 1);
    // 10 frames + 1 lookahead sample = 11 total samples decoded (never re-decodes buffered lookahead).
    assert_eq!(metrics.borrow().samples_decoded, 11);

    // Long VFR hold frame: frame 0 at 0.0 (holds for 1.0s), frame 1 at 1.0.
    // Seeking to 0.5 skips frame 0 on first open, retries earlier, then falls back to 0.0.
    let vfr = vec![(0.0, Some(1.0)), (1.0, Some(2.0))];
    let vfr_metrics = Rc::new(RefCell::new(Metrics::default()));
    let mut vfr_dec = SequentialDecoder::new();
    let (f, pts) = vfr_dec
        .decode((640, 360), 0.5, dt, None, |s, sz| open_mock(&vfr, 60, &vfr_metrics, s, sz))
        .unwrap();
    assert_eq!(f.index, 0);
    assert_eq!(pts, 0.0);

    // Tail seek past last sample PTS recovers the last frame cleanly.
    let tail_metrics = Rc::new(RefCell::new(Metrics::default()));
    let mut tail_dec = SequentialDecoder::new();
    let (f, pts) = tail_dec
        .decode((640, 360), 1.9, dt, None, |s, sz| open_mock(&vfr, 60, &tail_metrics, s, sz))
        .unwrap();
    assert_eq!(f.index, 1);
    assert_eq!(pts, 1.0);
}

#[test]
fn drawn_cap_requested_max_side_clamps_and_handles_uncapped() {
    assert_eq!(DrawnCap::requested_max_side((1920, 1080), Some((480, 270))), 480);
    assert_eq!(DrawnCap::requested_max_side((1920, 1080), Some((3840, 2160))), 1920);
    assert_eq!(DrawnCap::requested_max_side((1920, 1080), None), 1920);
    assert_eq!(DrawnCap::requested_max_side((1920, 1080), Some((0, 0))), 1920);
    assert_eq!(DrawnCap::requested_max_side((1080, 1920), Some((270, 480))), 480);
}

#[test]
#[allow(unsafe_code)]
fn copy_strided_bgra_packed_copies_all_pixels() {
    let (w, h) = (3usize, 2usize);
    let row_bytes = w * 4;
    let src: Vec<u8> = (0..(row_bytes * h) as u8).collect();
    // SAFETY: `src` holds `h` contiguous rows of `row_bytes` initialized BGRA bytes.
    let (layout, out) = unsafe { copy_strided_bgra(src.as_ptr(), w, h, row_bytes) }.unwrap();
    assert_eq!(layout.width, 3);
    assert_eq!(layout.height, 2);
    assert_eq!(layout.row_bytes, 12);
    assert_eq!(layout.stride, 12);
    assert_eq!(layout.total, 24);
    assert_eq!(layout.active_span, 24);
    assert_eq!(out, src);
}

#[test]
#[allow(unsafe_code)]
fn copy_strided_bgra_skips_uninit_inter_row_and_absent_trailing_padding() {
    use std::mem::MaybeUninit;

    // 3x3 BGRA (12 bytes/row) with 32-byte stride: inter-row padding is left uninitialized and
    // the backing allocation ends immediately after row 2's active pixels (no trailing padding).
    let (w, h, stride) = (3usize, 3usize, 32usize);
    let row_bytes = w * 4;
    let active_span = (h - 1) * stride + row_bytes;
    let mut backing = vec![MaybeUninit::<u8>::uninit(); active_span];
    let mut expected = Vec::with_capacity(row_bytes * h);
    for y in 0..h {
        for x in 0..row_bytes {
            let v = (y * 32 + x) as u8;
            backing[y * stride + x].write(v);
            expected.push(v);
        }
    }
    // SAFETY: active pixel ranges `[y * stride .. y * stride + row_bytes]` are initialized for
    // `y in 0..h`; inter-row padding is uninit and bytes past `active_span` are unallocated.
    let (layout, out) =
        unsafe { copy_strided_bgra(backing.as_ptr().cast::<u8>(), w, h, stride) }.unwrap();
    assert_eq!(layout.active_span, active_span);
    assert_eq!(layout.total, row_bytes * h);
    assert_eq!(out, expected);

    // Single-row strided buffer with no trailing padding allocated past `row_bytes`.
    let mut single_row = vec![MaybeUninit::<u8>::uninit(); row_bytes];
    let want_single: Vec<u8> = (100u8..100 + row_bytes as u8).collect();
    for (slot, &b) in single_row.iter_mut().zip(&want_single) {
        slot.write(b);
    }
    // SAFETY: row 0 `[0..row_bytes]` is initialized; no bytes past `row_bytes` are allocated.
    let (single_layout, single_out) =
        unsafe { copy_strided_bgra(single_row.as_ptr().cast::<u8>(), w, 1, 64) }.unwrap();
    assert_eq!(single_layout.active_span, row_bytes);
    assert_eq!(single_out, want_single);
}

#[test]
#[allow(unsafe_code)]
fn copy_strided_bgra_rejects_invalid_and_overflowing_layouts() {
    let pixel = [1u8, 2, 3, 4];
    let ptr = pixel.as_ptr();

    // Null pointer, zero dimensions, and stride narrower than row_bytes.
    // SAFETY: rejected before dereferencing.
    assert!(unsafe { copy_strided_bgra(std::ptr::null(), 1, 1, 4) }.is_err());
    // SAFETY: rejected before dereferencing.
    assert!(unsafe { copy_strided_bgra(ptr, 0, 1, 4) }.is_err());
    // SAFETY: rejected before dereferencing.
    assert!(unsafe { copy_strided_bgra(ptr, 1, 0, 4) }.is_err());
    // SAFETY: rejected before dereferencing.
    assert!(unsafe { copy_strided_bgra(ptr, 1, 1, 3) }.is_err());

    // `w * 4` overflow and `row_bytes * h` overflow.
    // SAFETY: rejected before dereferencing.
    assert!(unsafe { copy_strided_bgra(ptr, usize::MAX / 4 + 1, 1, usize::MAX) }.is_err());
    // SAFETY: rejected before dereferencing.
    assert!(unsafe { copy_strided_bgra(ptr, 1, usize::MAX / 4 + 1, 4) }.is_err());

    // `stride * h` wraps in release (panics in debug) even when `row_bytes * h` fits.
    // SAFETY: rejected before dereferencing.
    assert!(unsafe { copy_strided_bgra(ptr, 1, 2, usize::MAX / 2 + 16) }.is_err());
    // `(h - 1) * stride + row_bytes` overflow and `> isize::MAX` spans.
    // SAFETY: rejected before dereferencing.
    assert!(unsafe { copy_strided_bgra(ptr, 2, 2, usize::MAX - 4) }.is_err());
    // SAFETY: rejected before dereferencing.
    assert!(unsafe { copy_strided_bgra(ptr, 1, 2, isize::MAX as usize) }.is_err());
    // Single-row stride exceeding `isize::MAX`.
    // SAFETY: rejected before dereferencing.
    assert!(unsafe { copy_strided_bgra(ptr, 1, 1, (isize::MAX as usize) + 1) }.is_err());

    // Address-space wraparound on `base_addr + active_span`.
    assert!(validate_bgra_plane(usize::MAX - 7, 2, 1, 8).is_err());
    assert!(validate_bgra_plane(usize::MAX - 8, 2, 1, 8).is_ok());

    #[cfg(target_pointer_width = "64")]
    {
        assert!(validate_bgra_plane(0x1000, u32::MAX as usize + 1, 1, (u32::MAX as usize + 1) * 4).is_err());
        assert!(validate_bgra_plane(0x1000, 1, u32::MAX as usize + 1, 4).is_err());
    }
}
