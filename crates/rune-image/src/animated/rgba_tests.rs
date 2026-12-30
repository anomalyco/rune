use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};

use super::stream::{SlotEvent, StreamMotion};
use super::worker::{FrameCursor, FrameSource, MAX_DECODER_BYTES, MAX_DECODERS, WorkerCmd, WorkerEngine};
use super::{Kind, Motion};
use crate::{
    AnimatedRgba, ColorGamut, FrameRgba, Image, ImageCache, ImageError, ImageLimits, Mip, Pixels,
    State,
};

fn solid_frame(w: u32, h: u32, rgba: [u8; 4]) -> Arc<[u8]> {
    Arc::from(rgba.repeat((w as usize) * (h as usize)))
}

fn make_stream(total: usize) -> Arc<StreamMotion> {
    let ends = (1..=total).map(|i| i as f64 * 0.1).collect();
    StreamMotion::new(
        Kind::Gif,
        Arc::from(&b"GIF89a"[..]),
        None,
        ImageLimits::new(),
        None,
        ends,
        None,
    )
}

#[derive(Clone)]
struct CountingSource {
    total: usize,
    retained: usize,
    opens: Arc<AtomicUsize>,
    steps: Arc<AtomicUsize>,
}

impl CountingSource {
    fn new(total: usize, retained: usize) -> Self {
        Self {
            total,
            retained,
            opens: Arc::new(AtomicUsize::new(0)),
            steps: Arc::new(AtomicUsize::new(0)),
        }
    }
}

struct CountingCursor {
    total: usize,
    idx: usize,
    retained: usize,
    steps: Arc<AtomicUsize>,
}

impl FrameCursor for CountingCursor {
    type RawFrame = usize;

    fn next_raw(&mut self) -> Result<Option<usize>, ImageError> {
        if self.idx >= self.total {
            return Ok(None);
        }
        let cur = self.idx;
        self.idx += 1;
        self.steps.fetch_add(1, Ordering::SeqCst);
        Ok(Some(cur))
    }

    fn finish_raw(&self, _stream: &StreamMotion, raw: usize) -> Result<Arc<[Mip]>, ImageError> {
        Ok(Arc::from([Mip {
            width: 1,
            height: 1,
            pixels: vec![raw as u8, 0, 0, 255].into_boxed_slice(),
        }]))
    }

    fn finish_raw_rgba(&self, _stream: &StreamMotion, raw: usize) -> Option<(u32, u32, Vec<u8>)> {
        Some((1, 1, vec![raw as u8, 10, 20, 255]))
    }

    fn retained_bytes(&self) -> usize {
        self.retained
    }
}

impl FrameSource for CountingSource {
    type Cursor = CountingCursor;

    fn open(&self, _stream: &StreamMotion) -> Result<CountingCursor, ImageError> {
        self.opens.fetch_add(1, Ordering::SeqCst);
        Ok(CountingCursor {
            total: self.total,
            idx: 0,
            retained: self.retained,
            steps: Arc::clone(&self.steps),
        })
    }
}

fn run_readback(
    engine: &mut WorkerEngine<CountingSource>,
    stream: &Arc<StreamMotion>,
    generation: u64,
    index: usize,
) -> Option<(u32, u32, Vec<u8>)> {
    let (tx, rx) = mpsc::sync_channel(1);
    engine.handle(
        WorkerCmd::Readback { stream: Arc::clone(stream), generation, index, reply: tx },
        || false,
        |_| {},
    );
    rx.recv().unwrap()
}

#[test]
fn worker_readback_cursor_is_linear_isolated_and_bounded() {
    let src = CountingSource::new(6, 1024);
    let mut engine = WorkerEngine::new(src.clone());
    let stream = make_stream(6);

    // Sequential 1..=5 opens once and decodes exactly 6 raw frames (0..=5), not O(N^2) = 20.
    for i in 1..6 {
        let got = run_readback(&mut engine, &stream, 0, i).expect("frame");
        assert_eq!(got, (1, 1, vec![i as u8, 10, 20, 255]));
    }
    assert_eq!(src.opens.load(Ordering::SeqCst), 1);
    assert_eq!(src.steps.load(Ordering::SeqCst), 6);
    // Reading the final frame releases the readback cursor immediately.
    assert!(!engine.has_readback_decoder(stream.id()));
    assert_eq!(engine.decoder_load(), (0, 0));

    // Backward seek rewinds and keeps the playback decoder completely independent.
    stream.test_step(SlotEvent::Request { target: 2, wake: false });
    engine.handle(
        WorkerCmd::Decode { stream: Arc::clone(&stream), generation: 0 },
        || false,
        |_| {},
    );
    assert_eq!(engine.decoder_next_index(stream.id()), Some(3));

    assert_eq!(run_readback(&mut engine, &stream, 0, 4).unwrap().2[0], 4);
    assert_eq!(engine.readback_next_index(stream.id()), Some(5));
    assert_eq!(engine.decoder_next_index(stream.id()), Some(3));
    assert_eq!(engine.decoder_load(), (2, 2048));

    let opens_before = src.opens.load(Ordering::SeqCst);
    assert_eq!(run_readback(&mut engine, &stream, 0, 2).unwrap().2[0], 2);
    assert_eq!(src.opens.load(Ordering::SeqCst), opens_before + 1);
    assert_eq!(engine.decoder_next_index(stream.id()), Some(3));

    // Release (from trim/drop) clears both playback and readback cursors older than generation.
    engine.handle(
        WorkerCmd::Release { id: stream.id(), before_generation: 1 },
        || false,
        |_| {},
    );
    assert!(!engine.has_decoder(stream.id()));
    assert!(!engine.has_readback_decoder(stream.id()));
    assert_eq!(engine.decoder_load(), (0, 0));

    // Respects MAX_DECODERS and MAX_DECODER_BYTES across readback cursors.
    for _ in 0..(MAX_DECODERS + 4) {
        let s = make_stream(4);
        assert!(run_readback(&mut engine, &s, 0, 1).is_some());
        assert!(engine.decoder_load().0 <= MAX_DECODERS);
    }
    let big_src = CountingSource::new(4, MAX_DECODER_BYTES / 2 + 1);
    let mut big_engine = WorkerEngine::new(big_src);
    let a = make_stream(4);
    let b = make_stream(4);
    assert!(run_readback(&mut big_engine, &a, 0, 1).is_some());
    assert!(run_readback(&mut big_engine, &b, 0, 1).is_some());
    assert_eq!(big_engine.decoder_load().0, 1);
    assert!(!big_engine.has_readback_decoder(a.id()));
    assert!(big_engine.has_readback_decoder(b.id()));
}

#[test]
fn rgba_animated_keyed_uploads_validates_dedups_and_enforces_budget() {
    let cache = ImageCache::new(Arc::new(|| {}));
    let key = [0x51; 32];
    let f0 = solid_frame(2, 2, [255, 0, 0, 255]);
    let f1 = solid_frame(2, 2, [0, 255, 0, 255]);
    let f2 = solid_frame(2, 2, [0, 0, 255, 255]);

    let anim = AnimatedRgba::new(2, 2, vec![f0.clone(), f1.clone(), f2.clone()], vec![0, 10, 50])
        .with_gamut(ColorGamut::DisplayP3)
        .with_plays(Some(2));
    let img = cache.rgba_animated_keyed(key, anim, ImageLimits::new());
    assert_eq!(img.wait(), Ok([2, 2]));
    assert_eq!(img.frame_count(), 3);
    assert_eq!(img.gamut(), ColorGamut::DisplayP3);
    let ends = img.frame_ends().expect("animated ends");
    assert_eq!(ends.len(), 3);
    assert!((ends[0] - 0.1).abs() < 1e-9);
    assert!((ends[1] - 0.2).abs() < 1e-9);
    assert!((ends[2] - 0.25).abs() < 1e-9);

    // Plays count is preserved; Some(0) normalizes to infinite (None).
    let decoded = img.current_decoded_arc().expect("decoded");
    match decoded.motion.as_deref() {
        Some(Motion::Eager(m)) => assert_eq!(m.plays, Some(2)),
        _ => panic!("expected eager motion"),
    }
    let inf = AnimatedRgba::new(2, 2, vec![f0.clone(), f1.clone()], vec![40, 40]).with_plays(Some(0));
    assert_eq!(inf.plays, None);

    // Cache hit returns the same entry without validating the dummy descriptor.
    let hit = cache.rgba_animated_keyed(
        key,
        AnimatedRgba::new(0, 0, Vec::new(), Vec::new()),
        ImageLimits::new(),
    );
    assert_eq!(hit.id(), img.id());
    // Domain-separated from rgba_keyed and load_keyed.
    let still_keyed = cache.rgba_keyed(key, 2, 2, f0.clone());
    assert_ne!(still_keyed.id(), img.id());
    let load_keyed = cache.load_keyed(key, Vec::<u8>::new());
    assert_ne!(load_keyed.id(), img.id());

    // Sequential iterator yields all frames in native gamut and fuses cleanly.
    let mut iter = img.frames_rgba().expect("ready");
    assert_eq!(iter.size_hint(), (0, Some(3)));
    let got: Vec<FrameRgba> = iter.by_ref().collect();
    assert_eq!(iter.next(), None);
    assert_eq!(got.len(), 3);
    assert_eq!(got[0].rgba.as_slice(), &*f0);
    assert_eq!(got[1].rgba.as_slice(), &*f1);
    assert_eq!(got[2].rgba.as_slice(), &*f2);
    assert!(got.iter().all(|f| f.gamut == ColorGamut::DisplayP3));

    // Single frame and first_frame_only both produce a still image.
    let one = cache.rgba_animated_keyed(
        [0x52; 32],
        AnimatedRgba::new(2, 2, vec![f0.clone()], vec![80]),
        ImageLimits::new(),
    );
    assert_eq!(one.wait(), Ok([2, 2]));
    assert_eq!(one.frame_count(), 1);
    assert_eq!(one.duration(), None);
    assert_eq!(one.frames_rgba().unwrap().count(), 1);

    let first_only = cache.rgba_animated_keyed(
        key,
        AnimatedRgba::new(2, 2, vec![f0.clone(), f1.clone()], vec![80, 80]),
        ImageLimits::new().with_first_frame_only(true).with_mips(false),
    );
    assert_ne!(first_only.id(), img.id());
    assert_eq!(first_only.wait(), Ok([2, 2]));
    assert_eq!(first_only.frame_count(), 1);
    assert_eq!(first_only.mip_count(), 1);

    // Over-budget fails with ImageError instead of silently dropping to frame 0,
    // and does not poison a subsequent full-budget load with the same key.
    let budget_key = [0x53; 32];
    let tight = ImageLimits::new().with_mips(false).with_max_alloc(20); // fits 1 frame (16 B), not 2 (32 B)
    let over = cache.rgba_animated_keyed(
        budget_key,
        AnimatedRgba::new(2, 2, vec![f0.clone(), f1.clone()], vec![50, 50]),
        tight,
    );
    assert!(over.wait().is_err());
    let ok_same_key = cache.rgba_animated_keyed(
        budget_key,
        AnimatedRgba::new(2, 2, vec![f0.clone(), f1.clone()], vec![50, 50]),
        ImageLimits::new().with_mips(false),
    );
    assert_eq!(ok_same_key.wait(), Ok([2, 2]));
    assert_eq!(ok_same_key.frame_count(), 2);

    // Malformed descriptors fail cleanly.
    let bad_cases = [
        ([0x54; 32], AnimatedRgba::new(0, 2, vec![f0.clone()], vec![50])),
        ([0x55; 32], AnimatedRgba::new(2, 2, Vec::new(), Vec::new())),
        ([0x56; 32], AnimatedRgba::new(2, 2, vec![f0.clone(), f1.clone()], vec![50])),
        ([0x57; 32], AnimatedRgba::new(2, 2, vec![f0, Arc::from([0u8; 4])], vec![50, 50])),
    ];
    for (k, bad) in bad_cases {
        let res = cache.rgba_animated_keyed(k, bad, ImageLimits::new());
        assert!(res.wait().is_err());
        assert!(res.frames_rgba().is_none());
    }

    // Pending image returns None from frames_rgba.
    let pending = Image::new(Arc::new(State::new([0x58; 32], Pixels::new())));
    assert!(pending.frames_rgba().is_none());
}

#[cfg(feature = "gif")]
#[test]
fn frames_rgba_and_frame_rgba_stream_gif_without_touching_slot_state() {
    let colors = [
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [255, 255, 0, 255],
    ];
    let spec: Vec<([u8; 4], u16)> = colors.iter().map(|&c| (c, 5)).collect();
    let gif = crate::test_fixtures::encode_gif_solid_frames(4, 4, &spec, true);

    let cache = ImageCache::new(Arc::new(|| {}));
    // Force streaming by setting threshold to 0 bytes.
    let limits = ImageLimits::new().with_stream_animations_over(0);
    let img = cache.load_with_limits(gif, limits);
    assert_eq!(img.wait(), Ok([4, 4]));
    let decoded = img.current_decoded_arc().expect("decoded");
    let stream = match decoded.motion.as_deref() {
        Some(Motion::Stream(s)) => Arc::clone(s),
        _ => panic!("expected streamed GIF"),
    };
    let before = stream.test_slot();

    let iter_frames: Vec<FrameRgba> = img.frames_rgba().expect("ready").collect();
    assert_eq!(iter_frames.len(), colors.len());
    for (frame, &expected) in iter_frames.iter().zip(&colors) {
        assert_eq!((frame.width, frame.height), (4, 4));
        assert_eq!(&frame.rgba[..4], &expected);
    }
    assert_eq!(stream.test_slot(), before, "frames_rgba must not mutate SlotState");

    // Early drop after frame 1 does not affect subsequent reads.
    let mut partial = img.frames_rgba().expect("ready");
    assert_eq!(&partial.next().unwrap().rgba[..4], &colors[0]);
    assert_eq!(&partial.next().unwrap().rgba[..4], &colors[1]);
    drop(partial);

    // Sequential frame_rgba loop goes through the bounded worker readback cursor and matches.
    for (i, &expected) in colors.iter().enumerate() {
        let frame = img.frame_rgba(i).expect("frame");
        assert_eq!(&frame.rgba[..4], &expected);
    }
    assert_eq!(img.frame_rgba(colors.len()), None);
    assert_eq!(stream.test_slot(), before, "frame_rgba must not mutate SlotState");
}
