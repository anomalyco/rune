//! Unit and end-to-end headless tests for [`CapturedFrame`], [`FrameSink`], [`frame_sink_fn`],
//! [`App::frame_sink`], and [`App::on_captured_frame`].

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::ThreadId;

use crate::tooling::{Args, CapturedFrame, FrameSink, crop, frame_sink_fn, headless_run, record};
use crate::{App, AppSpec, Color, Cx, El, el};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("rune-frame-sink-{tag}-{}-{id}", std::process::id()));
        std::fs::remove_dir_all(&path).ok();
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

#[derive(Default)]
struct SinkLog {
    frames: Vec<CapturedFrame>,
    threads: Vec<(ThreadId, Option<String>)>,
    finish_calls: usize,
    dropped: bool,
}

struct RecordingSink {
    log: Arc<Mutex<SinkLog>>,
    fail_on_index: Option<(usize, String)>,
    fail_on_finish: Option<String>,
    on_error_tx: Option<mpsc::Sender<()>>,
}

impl RecordingSink {
    fn new(log: Arc<Mutex<SinkLog>>) -> Self {
        Self {
            log,
            fail_on_index: None,
            fail_on_finish: None,
            on_error_tx: None,
        }
    }
}

impl FrameSink for RecordingSink {
    fn frame(&mut self, frame: CapturedFrame) -> Result<(), String> {
        let index = frame.index;
        let current = std::thread::current();
        {
            let mut log = self.log.lock().unwrap();
            log.threads.push((current.id(), current.name().map(str::to_owned)));
            log.frames.push(frame);
        }
        if let Some((target, msg)) = &self.fail_on_index && index == *target {
            if let Some(tx) = self.on_error_tx.take() {
                tx.send(()).ok();
            }
            return Err(msg.clone());
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<(), String> {
        self.log.lock().unwrap().finish_calls += 1;
        match &self.fail_on_finish {
            Some(msg) => Err(msg.clone()),
            None => Ok(()),
        }
    }
}

impl Drop for RecordingSink {
    fn drop(&mut self) {
        self.log.lock().unwrap().dropped = true;
    }
}

fn synthetic_frame(index: usize, time_s: f64, width: u32, height: u32, fill: u8) -> CapturedFrame {
    CapturedFrame {
        width,
        height,
        scale: 2.0,
        index,
        time_s,
        rgba: vec![fill; (width * height * 4) as usize],
    }
}

fn parse_args(argv: &[&str]) -> Args {
    Args::parse_from(argv.iter().map(|s| (*s).to_owned()).collect())
}

#[test]
fn writer_delivers_sequential_frames_on_dedicated_thread_and_calls_finish_once() {
    let caller = std::thread::current().id();
    let log = Arc::new(Mutex::new(SinkLog::default()));
    let mut writer = record::Writer::new((4, 3));
    assert!(!writer.has_sink());
    writer.attach_sink(Box::new(RecordingSink::new(Arc::clone(&log)))).unwrap();
    assert!(writer.has_sink());

    for i in 0..5 {
        let f = synthetic_frame(i, i as f64 / 60.0, 4, 3, (i as u8) * 40 + 10);
        assert_eq!(f.size(), (4, 3));
        assert_eq!(f.rgba().len(), 4 * 3 * 4);
        writer.sink_frame(f).unwrap();
    }
    assert_eq!(writer.finish().unwrap(), None);

    let log = log.lock().unwrap();
    assert_eq!(log.finish_calls, 1);
    assert!(log.dropped);
    assert_eq!(log.frames.len(), 5);
    let worker_id = log.threads[0].0;
    assert_ne!(worker_id, caller, "sink must run off the render thread");
    for (i, frame) in log.frames.iter().enumerate() {
        assert_eq!(frame.index, i);
        assert_eq!(frame.size(), (4, 3));
        assert_eq!(frame.scale, 2.0);
        assert!((frame.time_s - i as f64 / 60.0).abs() < 1e-12);
        assert_eq!(frame.rgba().len(), 4 * 3 * 4);
        assert!(frame.rgba().iter().all(|&b| b == (i as u8) * 40 + 10));
        assert_eq!(log.threads[i].0, worker_id, "all frames must hit the same writer thread");
        assert_eq!(log.threads[i].1.as_deref(), Some("rune-frame-sink"));
    }
}

#[test]
fn writer_frame_error_skips_finish_and_short_circuits_subsequent_sends() {
    let log = Arc::new(Mutex::new(SinkLog::default()));
    let (err_tx, err_rx) = mpsc::channel();
    let mut sink = RecordingSink::new(Arc::clone(&log));
    sink.fail_on_index = Some((1, "encoder full at frame 1".into()));
    sink.on_error_tx = Some(err_tx);

    let mut writer = record::Writer::new((2, 2));
    writer.attach_sink(Box::new(sink)).unwrap();
    writer.sink_frame(synthetic_frame(0, 0.0, 2, 2, 1)).unwrap();
    writer.sink_frame(synthetic_frame(1, 0.1, 2, 2, 2)).unwrap();
    err_rx.recv().expect("worker reached frame 1");

    // Push until the closed channel reports the worker's error (bounded by channel depth).
    let mut observed = None;
    for i in 2..16 {
        if let Err(e) = writer.sink_frame(synthetic_frame(i, i as f64 * 0.1, 2, 2, i as u8)) {
            observed = Some(e);
            break;
        }
        std::thread::yield_now();
    }
    assert_eq!(observed.as_deref(), Some("encoder full at frame 1"));
    assert!(!writer.has_sink(), "failed sink must be joined and detached");
    drop(writer);

    let log = log.lock().unwrap();
    assert_eq!(log.finish_calls, 0, "finish() must not run after a frame() error");
    assert!(log.dropped);
    let indices: Vec<_> = log.frames.iter().map(|f| f.index).collect();
    assert_eq!(indices, vec![0, 1]);
}

#[test]
fn writer_finish_error_propagates_and_calls_finish_once() {
    let log = Arc::new(Mutex::new(SinkLog::default()));
    let mut sink = RecordingSink::new(Arc::clone(&log));
    sink.fail_on_finish = Some("moov flush failed".into());

    let mut writer = record::Writer::new((2, 2));
    writer.attach_sink(Box::new(sink)).unwrap();
    writer.sink_frame(synthetic_frame(0, 0.0, 2, 2, 99)).unwrap();
    let err = writer.finish().unwrap_err();
    assert_eq!(err, "moov flush failed");

    let log = log.lock().unwrap();
    assert_eq!(log.finish_calls, 1);
    assert!(log.dropped);
}

#[test]
fn writer_drop_without_finish_aborts_without_calling_sink_finish() {
    let log = Arc::new(Mutex::new(SinkLog::default()));
    {
        let mut writer = record::Writer::new((2, 2));
        writer.attach_sink(Box::new(RecordingSink::new(Arc::clone(&log)))).unwrap();
        writer.sink_frame(synthetic_frame(0, 0.0, 2, 2, 7)).unwrap();
    }
    let log = log.lock().unwrap();
    assert!(log.dropped, "writer drop must join the sink worker thread");
    assert_eq!(log.finish_calls, 0, "aborted run must not invoke finish()");
}

#[test]
fn fn_frame_sink_adapter_forwards_frames_and_errors() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_cb = Arc::clone(&seen);
    let mut sink = frame_sink_fn(move |f: CapturedFrame| {
        if f.index == 2 {
            return Err("stop at 2".into());
        }
        seen_cb.lock().unwrap().push((f.index, f.time_s, f.rgba.len()));
        Ok(())
    });
    sink.frame(synthetic_frame(0, 0.0, 3, 2, 1)).unwrap();
    sink.frame(synthetic_frame(1, 0.25, 3, 2, 2)).unwrap();
    assert_eq!(sink.finish(), Ok(()));
    assert_eq!(sink.frame(synthetic_frame(2, 0.5, 3, 2, 3)).unwrap_err(), "stop at 2");
    assert_eq!(*seen.lock().unwrap(), vec![(0, 0.0, 24), (1, 0.25, 24)]);
}

#[test]
fn args_allow_crop_flags_with_frame_range_and_still_reject_bare_crop() {
    for valid in [
        &["--frames", "4", "--crop", "target"][..],
        &["--duration", "0.5", "--crop", "target"][..],
        &["--until-idle", "0.2", "--crop", "target"][..],
        &["--max-duration", "1.0", "--crop", "target"][..],
        &["--frames", "4", "--whole-window"][..],
        &["--playground", "--stage-only", "--frames", "4"][..],
    ] {
        let a = parse_args(valid);
        assert!(a.validate().is_ok(), "expected valid args for {valid:?}");
    }
    assert!(Args { crop_key: Some("target".into()), ..Args::defaults() }.validate().is_err());
    assert!(Args { whole_window: true, ..Args::defaults() }.validate().is_err());
    assert!(Args { playground: Some(None), stage_only: true, ..Args::defaults() }.validate().is_err());
    assert!(
        Args {
            playground: Some(None),
            stage_only: true,
            whole_window: true,
            frames: Some(4),
            ..Args::defaults()
        }
        .validate()
        .is_err()
    );
}

#[test]
fn crop_clip_rect_for_activates_when_frame_sink_is_attached() {
    fn target_view(_: &(), _: &mut Cx<()>) -> El {
        el().w_full().h_full().child(
            el().key("target").absolute(5.0, 6.0).size(21.0, 13.0).fill(Color::WHITE),
        )
    }
    let mut rt = crate::Runtime::new((), target_view, (40.0, 30.0), crate::Env::new(true, 1.0));
    rt.frame(0.0);
    let args = parse_args(&["--frames", "4", "--crop", "target"]);
    assert_eq!(crop::clip_rect_for(rt.core(), &args, 1.0, (40, 30), false).unwrap(), None);
    assert_eq!(crop::clip_rect_for(rt.core(), &args, 1.0, (40, 30), true).unwrap(), Some([5, 6, 22, 14]));
}

struct TimedState {
    step: usize,
    polls: Arc<AtomicUsize>,
}

fn timed_poll(s: &mut TimedState, t: f64, _: &mut crate::Tx) -> bool {
    s.polls.fetch_add(1, Ordering::Relaxed);
    let next = (t * 10.0).round() as usize;
    if next != s.step {
        s.step = next;
        true
    } else {
        false
    }
}

fn timed_view(s: &TimedState, _: &mut Cx<TimedState>) -> El {
    let r = match s.step % 4 {
        0 => 1.0,
        1 => 0.0,
        2 => 0.0,
        _ => 1.0,
    };
    let g = match s.step % 4 {
        0 => 0.0,
        1 => 1.0,
        2 => 0.0,
        _ => 1.0,
    };
    let b = match s.step % 4 {
        0 => 0.0,
        1 => 0.0,
        2 => 1.0,
        _ => 0.0,
    };
    el().w_full().h_full().fill(Color { r, g, b, a: 1.0 })
}

fn timed_app(size: (f32, f32), polls: Arc<AtomicUsize>) -> App<TimedState> {
    let spec = AppSpec {
        poll: Some(timed_poll),
        ..AppSpec::new("sink-test", size, || unreachable!(), timed_view)
    };
    App::new(spec).init(move || TimedState { step: 0, polls })
}

#[test]
fn headless_frames_delivers_in_process_without_ffmpeg_or_out_dir() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = headless_run::test_turn();
    let dir = TempDir::new("basic");
    let clip = dir.join("clip.json");
    let log = Arc::new(Mutex::new(SinkLog::default()));
    let polls = Arc::new(AtomicUsize::new(0));
    let caller = std::thread::current().id();

    timed_app((40.0, 24.0), polls)
        .frame_sink(RecordingSink::new(Arc::clone(&log)))
        .args(
            [
                "--start", "0.2",
                "--frames", "4",
                "--fps", "10",
                "--scale", "1",
                "--size", "40x24",
                "--clip-out", clip.to_str().unwrap(),
            ]
            .map(String::from),
        )
        .try_run()
        .expect("headless --frames with FrameSink must succeed without ffmpeg");

    let log = log.lock().unwrap();
    assert_eq!(log.finish_calls, 1, "finish() called once on success");
    assert!(log.dropped);
    assert_eq!(log.frames.len(), 4);
    for (i, frame) in log.frames.iter().enumerate() {
        assert_eq!(frame.index, i);
        assert_eq!(frame.size(), (40, 24));
        assert_eq!(frame.scale, 1.0);
        let expected_t = (i + 2) as f64 * 0.1;
        assert!((frame.time_s - expected_t).abs() < 1e-9, "frame {i}: got {}, want {expected_t}", frame.time_s);
        assert_eq!(frame.rgba().len(), 40 * 24 * 4);
        assert_ne!(log.threads[i].0, caller);
    }
    // Steps 2 (blue), 3 (yellow), 4->0 (red), 5->1 (green) produce distinct center pixels.
    let center = (12 * 40 + 20) * 4;
    let px = |i: usize| [
        log.frames[i].rgba[center] > 200,
        log.frames[i].rgba[center + 1] > 200,
        log.frames[i].rgba[center + 2] > 200,
        log.frames[i].rgba[center + 3] == 255,
    ];
    assert_eq!(px(0), [false, false, true, true], "step 2 should be blue");
    assert_eq!(px(1), [true, true, false, true], "step 3 should be yellow");
    assert_eq!(px(2), [true, false, false, true], "step 4 should be red");
    assert_eq!(px(3), [false, true, false, true], "step 5 should be green");

    let meta: serde_json::Value = serde_json::from_slice(&std::fs::read(&clip).unwrap()).unwrap();
    assert_eq!(meta["framesWritten"], 4);
    assert_eq!(meta["pixelSize"], serde_json::json!([40, 24]));
}

#[test]
fn headless_snap_only_and_zero_frames_leave_sink_untouched() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = headless_run::test_turn();
    let dir = TempDir::new("snap-only");
    let snap = dir.join("snap.png");

    let log_snap = Arc::new(Mutex::new(SinkLog::default()));
    timed_app((32.0, 20.0), Arc::new(AtomicUsize::new(0)))
        .frame_sink(RecordingSink::new(Arc::clone(&log_snap)))
        .args(["--snap", snap.to_str().unwrap(), "--scale", "1", "--size", "32x20"].map(String::from))
        .try_run()
        .expect("--snap with attached sink must succeed");
    assert_eq!(::image::open(&snap).unwrap().into_rgba8().dimensions(), (32, 20));
    {
        let log = log_snap.lock().unwrap();
        assert!(log.frames.is_empty(), "--snap alone must not deliver frames to sink");
        assert_eq!(log.finish_calls, 0, "--snap alone must not call sink finish()");
    }

    let log_zero = Arc::new(Mutex::new(SinkLog::default()));
    timed_app((32.0, 20.0), Arc::new(AtomicUsize::new(0)))
        .frame_sink(RecordingSink::new(Arc::clone(&log_zero)))
        .args(["--frames", "0", "--scale", "1", "--size", "32x20"].map(String::from))
        .try_run()
        .expect("--frames 0 with attached sink must succeed");
    let log = log_zero.lock().unwrap();
    assert!(log.frames.is_empty());
    assert_eq!(log.finish_calls, 0);
}

#[test]
fn headless_on_captured_frame_and_crop_key_match_out_pngs() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = headless_run::test_turn();
    let dir = TempDir::new("crop-out");
    let out = dir.join("frames");
    let captured = Arc::new(Mutex::new(Vec::<CapturedFrame>::new()));
    let captured_cb = Arc::clone(&captured);

    let spec = AppSpec::new("crop-sink", (60.0, 40.0), || (), |_, _| {
        el().w_full().h_full().fill(Color::BLACK).child(
            el().key("target").absolute(8.0, 6.0).size(21.0, 13.0).fill(Color::WHITE),
        )
    });
    App::new(spec)
        .on_captured_frame(move |frame| {
            captured_cb.lock().unwrap().push(frame);
            Ok(())
        })
        .args(
            [
                "--frames", "3",
                "--fps", "10",
                "--scale", "1",
                "--crop", "target",
                "--out", out.to_str().unwrap(),
            ]
            .map(String::from),
        )
        .try_run()
        .expect("cropped on_captured_frame alongside --out must succeed");

    let frames = captured.lock().unwrap();
    assert_eq!(frames.len(), 3);
    for (i, frame) in frames.iter().enumerate() {
        assert_eq!(frame.index, i);
        assert_eq!(frame.size(), (22, 14), "keyed clip crop is padded to even dimensions");
        let disk = ::image::open(out.join(format!("frame_{i:04}.png"))).unwrap().into_rgba8();
        assert_eq!(disk.dimensions(), (22, 14));
        assert_eq!(frame.rgba(), disk.as_raw().as_slice());
    }
}

#[test]
fn headless_frame_sink_error_short_circuits_capture_and_skips_finish() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = headless_run::test_turn();
    let log = Arc::new(Mutex::new(SinkLog::default()));
    let mut sink = RecordingSink::new(Arc::clone(&log));
    sink.fail_on_index = Some((1, "stop at frame 1".into()));
    let polls = Arc::new(AtomicUsize::new(0));

    let err = timed_app((24.0, 16.0), Arc::clone(&polls))
        .frame_sink(sink)
        .args(["--frames", "40", "--fps", "60", "--scale", "1", "--size", "24x16"].map(String::from))
        .try_run()
        .expect_err("sink frame error must fail try_run");
    assert_eq!(err, "stop at frame 1");

    let log = log.lock().unwrap();
    assert_eq!(log.finish_calls, 0);
    assert!(log.dropped);
    let indices: Vec<_> = log.frames.iter().map(|f| f.index).collect();
    assert_eq!(indices, vec![0, 1]);
    assert!(
        polls.load(Ordering::Relaxed) < 40,
        "capture should stop early instead of rendering all 40 frames (polled {})",
        polls.load(Ordering::Relaxed),
    );
}

#[test]
fn headless_frame_sink_finish_error_fails_try_run() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = headless_run::test_turn();
    let log = Arc::new(Mutex::new(SinkLog::default()));
    let mut sink = RecordingSink::new(Arc::clone(&log));
    sink.fail_on_finish = Some("muxer flush failed".into());

    let err = timed_app((16.0, 16.0), Arc::new(AtomicUsize::new(0)))
        .frame_sink(sink)
        .args(["--frames", "2", "--fps", "10", "--scale", "1", "--size", "16x16"].map(String::from))
        .try_run()
        .expect_err("sink finish error must fail try_run");
    assert_eq!(err, "muxer flush failed");
    assert_eq!(log.lock().unwrap().finish_calls, 1);
}

#[test]
fn headless_desktop_delivers_composited_frames_to_sink() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = headless_run::test_turn();
    let dir = TempDir::new("desktop");
    let backdrop = dir.join("backdrop.png");
    let bg = vec![30u8; 32 * 24 * 4];
    crate::render::write_png(&backdrop, 32, 24, &bg).unwrap();

    let finished = Arc::new(AtomicBool::new(false));
    let log = Arc::new(Mutex::new(SinkLog::default()));
    struct Wrap {
        inner: RecordingSink,
        finished: Arc<AtomicBool>,
    }
    impl FrameSink for Wrap {
        fn frame(&mut self, frame: CapturedFrame) -> Result<(), String> {
            self.inner.frame(frame)
        }
        fn finish(&mut self) -> Result<(), String> {
            self.finished.store(true, Ordering::SeqCst);
            self.inner.finish()
        }
    }

    let spec = AppSpec::new("desk-sink", (16.0, 12.0), || (), |_, _| {
        el().w_full().h_full().fill(Color::WHITE)
    });
    App::new(spec)
        .frame_sink(Wrap {
            inner: RecordingSink::new(Arc::clone(&log)),
            finished: Arc::clone(&finished),
        })
        .args(
            [
                "--desktop", backdrop.to_str().unwrap(),
                "--frames", "2",
                "--fps", "10",
                "--scale", "1",
            ]
            .map(String::from),
        )
        .try_run()
        .expect("--desktop with FrameSink must succeed without ffmpeg");

    assert!(finished.load(Ordering::SeqCst));
    let log = log.lock().unwrap();
    assert_eq!(log.finish_calls, 1);
    assert_eq!(log.frames.len(), 2);
    assert_eq!(log.frames[0].size(), (32, 24));
    assert_eq!(log.frames[0].index, 0);
    assert!((log.frames[0].time_s - 0.0).abs() < 1e-9);
    assert_eq!(log.frames[1].size(), (32, 24));
    assert_eq!(log.frames[1].index, 1);
    assert!((log.frames[1].time_s - 0.1).abs() < 1e-9);
}
