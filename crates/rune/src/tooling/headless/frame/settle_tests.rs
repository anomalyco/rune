use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune_json::Value;

#[cfg(feature = "cpu-boot")]
use crate::compose::CpuFrame;
use crate::compose::{Compositor, Frame};
use crate::{App, AppSpec, Cx, El, el};

use super::MAX_COMPOSITOR_SETTLE_PASSES;
use super::super::super::run_pool::headless_raster_frame_count;
#[cfg(feature = "cpu-boot")]
use super::super::super::run_pool::{headless_cpu_init_count, headless_gpu_init_count};

const RED: rune_gpu::Color = rune_gpu::Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const GREEN: rune_gpu::Color = rune_gpu::Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };
const BLUE: rune_gpu::Color = rune_gpu::Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };
const BLACK: rune_gpu::Color = rune_gpu::Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 };

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rune-comp-settle-{tag}-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path { &self.0 }
}

impl Drop for TempDir {
    fn drop(&mut self) { std::fs::remove_dir_all(&self.0).ok(); }
}

fn find_tree_node<'a>(tree: &'a Value, key: &str) -> Option<&'a Value> {
    tree["elements"].as_array()?.iter().find(|el| el.get("key").and_then(Value::as_str) == Some(key))
}

fn read_center(path: &Path, x: u32, y: u32) -> [u8; 4] {
    crate::tooling::test_png::open(path).unwrap().get_pixel(x, y).0
}

fn assert_primary(px: [u8; 4], ch: usize, label: &str) {
    assert!(px[ch] > 200, "{label}: channel {ch} expected >200, got {px:?}");
    for (i, &v) in px.iter().take(3).enumerate() {
        if i != ch {
            assert!(v < 30, "{label}: channel {i} expected <30, got {px:?}");
        }
    }
}

fn clear_target<S: 'static>(f: &mut Frame<'_, S>, color: rune_gpu::Color) {
    let _pass = f.encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
        label: Some("settle-compositor-test"),
        color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
            view: f.target,
            depth_slice: None,
            resolve_target: None,
            ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(color), store: rune_gpu::StoreOp::Store },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    });
}

fn snap_args(snap: &Path, tree: Option<&Path>) -> crate::tooling::Args {
    let mut argv = vec!["--snap".into(), snap.to_string_lossy().into_owned()];
    if let Some(tree) = tree {
        argv.extend(["--tree".into(), tree.to_string_lossy().into_owned()]);
    }
    argv.extend(["--scale".into(), "1".into(), "--settle".into()]);
    crate::tooling::Args::parse_from(argv)
}

#[test]
fn snap_settle_pumps_compositor_until_settle_ready_completes() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();

    struct State { pending: usize }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        el().key(if s.pending == 0 { "done" } else { "loading" }).w_full().h_full()
    }
    struct DrainCompositor { calls: Arc<AtomicUsize> }
    impl Compositor<State> for DrainCompositor {
        fn render(&mut self, f: &mut Frame<'_, State>) {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if f.rt.state.pending > 0 {
                f.rt.update(|s, _| s.pending = s.pending.saturating_sub(1));
            }
            clear_target(f, if f.rt.state.pending == 0 { GREEN } else { RED });
        }
    }

    let dir = TempDir::new("ready");
    let (snap, tree) = (dir.path().join("snap.png"), dir.path().join("tree.json"));
    let calls = Arc::new(AtomicUsize::new(0));
    let spec = AppSpec::new("comp-settle-ready", (16.0, 16.0), || State { pending: 3 }, view);
    let app = App::new(spec)
        .compositor(DrainCompositor { calls: Arc::clone(&calls) })
        .settle_ready(Duration::from_secs(2), |s| s.pending == 0);
    crate::tooling::headless(app, snap_args(&snap, Some(&tree)));

    let json: Value = rune_json::parse_owned(&std::fs::read_to_string(&tree).unwrap()).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 4, "3 drain passes plus 1 final settled pass");
    assert_eq!(json["t"].as_f64(), Some(0.0));
    assert_eq!(json["settle"]["ready"].as_bool(), Some(true));
    assert_eq!(json["settle"]["timedOut"].as_bool(), Some(false));
    assert!(find_tree_node(&json, "done").is_some(), "tree reflects post-settle state");
    assert_primary(read_center(&snap, 8, 8), 1, "settled snap green");
}

#[test]
fn snap_settle_drives_frame_request_redraw_upload_budget() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();

    struct ChunkCompositor { remaining: usize, calls: Arc<AtomicUsize>, dts: Arc<Mutex<Vec<f64>>> }
    impl Compositor<()> for ChunkCompositor {
        fn render(&mut self, f: &mut Frame<'_, ()>) {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.dts.lock().unwrap().push(f.dt);
            self.remaining = self.remaining.saturating_sub(1);
            if self.remaining > 0 { f.request_redraw(); }
            clear_target(f, if self.remaining == 0 { GREEN } else { RED });
        }
    }

    let dir = TempDir::new("budget");
    let (snap, tree) = (dir.path().join("snap.png"), dir.path().join("tree.json"));
    let calls = Arc::new(AtomicUsize::new(0));
    let dts = Arc::new(Mutex::new(Vec::new()));
    let spec = AppSpec::new("comp-settle-budget", (16.0, 16.0), || (), |_, _| el().w_full().h_full());
    let app = App::new(spec).compositor(ChunkCompositor {
        remaining: 4,
        calls: Arc::clone(&calls),
        dts: Arc::clone(&dts),
    });
    let raster_before = headless_raster_frame_count();
    crate::tooling::headless(app, snap_args(&snap, Some(&tree)));

    let json: Value = rune_json::parse_owned(&std::fs::read_to_string(&tree).unwrap()).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    assert_eq!(headless_raster_frame_count() - raster_before, 4);
    assert_eq!(*dts.lock().unwrap(), vec![0.0, 0.0, 0.0, 0.0]);
    assert!(json.get("settle").is_none(), "tree omits settle status without settle_ready");
    assert_primary(read_center(&snap, 8, 8), 1, "final chunk green");
}

#[test]
fn snap_settle_does_not_spin_on_always_animating_compositor() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();

    struct AnimatingCompositor { calls: Arc<AtomicUsize> }
    impl Compositor<()> for AnimatingCompositor {
        fn animating(&self) -> bool { true }
        fn render(&mut self, f: &mut Frame<'_, ()>) {
            self.calls.fetch_add(1, Ordering::SeqCst);
            clear_target(f, GREEN);
        }
    }

    let dir = TempDir::new("animating");
    let (snap, tree) = (dir.path().join("snap.png"), dir.path().join("tree.json"));
    let calls = Arc::new(AtomicUsize::new(0));
    let spec = AppSpec::new("comp-settle-anim", (16.0, 16.0), || (), |_, _| el().w_full().h_full());
    let app = App::new(spec)
        .compositor(AnimatingCompositor { calls: Arc::clone(&calls) })
        .settle_ready(Duration::from_secs(2), |_| true);
    let raster_before = headless_raster_frame_count();
    crate::tooling::headless(app, snap_args(&snap, Some(&tree)));

    let json: Value = rune_json::parse_owned(&std::fs::read_to_string(&tree).unwrap()).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1, "animating() alone must exit in 1 pass");
    assert_eq!(headless_raster_frame_count() - raster_before, 1);
    assert_eq!(json["settle"]["ready"].as_bool(), Some(true));
    assert_eq!(json["settle"]["timedOut"].as_bool(), Some(false));
    assert_eq!(json["settle"]["waitMs"].as_f64(), Some(0.0));
    assert_primary(read_center(&snap, 8, 8), 1, "animating snap green");
}

#[test]
fn snap_settle_caps_unconditional_frame_request_redraw_loop() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();

    struct SpinCompositor { calls: Arc<AtomicUsize> }
    impl Compositor<()> for SpinCompositor {
        fn render(&mut self, f: &mut Frame<'_, ()>) {
            self.calls.fetch_add(1, Ordering::SeqCst);
            f.request_redraw();
            clear_target(f, GREEN);
        }
    }

    let dir = TempDir::new("cap");
    let snap = dir.path().join("snap.png");
    let calls = Arc::new(AtomicUsize::new(0));
    let spec = AppSpec::new("comp-settle-cap", (8.0, 8.0), || (), |_, _| el().w_full().h_full());
    let app = App::new(spec).compositor(SpinCompositor { calls: Arc::clone(&calls) });
    crate::tooling::headless(app, snap_args(&snap, None));

    assert_eq!(
        calls.load(Ordering::SeqCst),
        MAX_COMPOSITOR_SETTLE_PASSES + 1,
        "unconditional request_redraw must stop at MAX_COMPOSITOR_SETTLE_PASSES extra passes",
    );
    assert_primary(read_center(&snap, 4, 4), 1, "capped snap green");
}

#[test]
fn out_frames_settle_conserves_compositor_dt_across_redraw_chunks() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();

    #[derive(Default)]
    struct State { frame_idx: Option<usize>, remaining_chunks: usize }
    fn poll(s: &mut State, t: f64, _: &mut crate::Tx) -> bool {
        let idx = (t * 10.0).round() as usize;
        if s.frame_idx != Some(idx) {
            s.frame_idx = Some(idx);
            s.remaining_chunks = 3;
            true
        } else {
            false
        }
    }
    struct ChunkedSequence { log: Arc<Mutex<Vec<(Option<usize>, f64)>>> }
    impl Compositor<State> for ChunkedSequence {
        fn render(&mut self, f: &mut Frame<'_, State>) {
            let idx = f.rt.state.frame_idx;
            self.log.lock().unwrap().push((idx, f.dt));
            f.rt.state.remaining_chunks = f.rt.state.remaining_chunks.saturating_sub(1);
            if f.rt.state.remaining_chunks > 0 {
                f.request_redraw();
                clear_target(f, BLACK);
            } else {
                clear_target(f, match idx { Some(0) => RED, Some(1) => GREEN, _ => BLUE });
            }
        }
    }

    let dir = TempDir::new("dt");
    let out = dir.path().join("frames");
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut spec = AppSpec::new("comp-settle-dt", (16.0, 16.0), State::default, |_, _| el().w_full().h_full());
    spec.poll = Some(poll);
    let app = App::new(spec).compositor(ChunkedSequence { log: Arc::clone(&log) });
    let args = crate::tooling::Args::parse_from(vec![
        "--out".into(), out.to_string_lossy().into_owned(),
        "--frames".into(), "3".into(),
        "--fps".into(), "10".into(),
        "--scale".into(), "1".into(),
        "--settle".into(),
    ]);
    crate::tooling::headless(app, args);

    let entries = log.lock().unwrap().clone();
    assert_eq!(entries.len(), 9, "expected 3 chunks x 3 frames, got {entries:?}");
    for frame in 0..3usize {
        let slice = &entries[frame * 3..(frame + 1) * 3];
        let expected_first = if frame == 0 { 0.0 } else { 0.1 };
        for (pass, &(seen_idx, _)) in slice.iter().enumerate() {
            assert_eq!(seen_idx, Some(frame), "frame {frame} pass {pass}: {slice:?}");
        }
        assert!((slice[0].1 - expected_first).abs() < 1e-9, "frame {frame} pass 0 dt: {slice:?}");
        assert_eq!(slice[1].1, 0.0, "frame {frame} pass 1 dt must be 0.0: {slice:?}");
        assert_eq!(slice[2].1, 0.0, "frame {frame} pass 2 dt must be 0.0: {slice:?}");
    }
    let total_dt: f64 = entries.iter().map(|&(_, dt)| dt).sum();
    assert!((total_dt - 0.2).abs() < 1e-9, "total compositor dt must stay 0.2, got {total_dt}");
    assert_primary(read_center(&out.join("frame_0000.png"), 8, 8), 0, "frame 0 red");
    assert_primary(read_center(&out.join("frame_0001.png"), 8, 8), 1, "frame 1 green");
    assert_primary(read_center(&out.join("frame_0002.png"), 8, 8), 2, "frame 2 blue");
}

#[cfg(feature = "cpu-boot")]
#[test]
fn cpu_compositor_snap_settle_drives_cpu_frame_request_redraw() {
    let _turn = crate::tooling::headless_run::test_turn();

    struct CpuChunkCompositor { remaining: usize, calls: Arc<AtomicUsize>, dts: Arc<Mutex<Vec<f64>>> }
    impl Compositor<()> for CpuChunkCompositor {
        fn render(&mut self, _f: &mut Frame<'_, ()>) {
            panic!("CpuFirst::Only must not invoke GPU Compositor::render");
        }
        fn supports_cpu(&self) -> bool { true }
        fn render_cpu(&mut self, f: &mut CpuFrame<'_, ()>) {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.dts.lock().unwrap().push(f.dt);
            self.remaining = self.remaining.saturating_sub(1);
            if self.remaining > 0 { f.request_redraw(); }
            let bgra = if self.remaining == 0 { [0, 255, 0, 255] } else { [0, 0, 255, 255] };
            let (w, h) = f.size;
            let mut target = f.target_mut();
            for y in 0..h {
                for x in 0..w { target.write_bgra(x, y, bgra); }
            }
        }
    }

    let dir = TempDir::new("cpu");
    let snap = dir.path().join("snap.png");
    let calls = Arc::new(AtomicUsize::new(0));
    let dts = Arc::new(Mutex::new(Vec::new()));
    let spec = AppSpec::new("comp-settle-cpu", (16.0, 16.0), || (), |_, _| el().w_full().h_full());
    let app = App::new(spec)
        .cpu_first(crate::CpuFirst::Only)
        .compositor(CpuChunkCompositor {
            remaining: 3,
            calls: Arc::clone(&calls),
            dts: Arc::clone(&dts),
        });
    let (gpu_before, cpu_before, raster_before) =
        (headless_gpu_init_count(), headless_cpu_init_count(), headless_raster_frame_count());
    crate::tooling::headless(app, snap_args(&snap, None));

    assert_eq!(headless_gpu_init_count(), gpu_before, "CpuFirst::Only must not initialize GPU");
    assert_eq!(headless_cpu_init_count(), cpu_before + 1, "CpuFirst::Only must initialize HeadlessCpu once");
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert_eq!(headless_raster_frame_count() - raster_before, 3);
    assert_eq!(*dts.lock().unwrap(), vec![0.0, 0.0, 0.0]);
    assert_primary(read_center(&snap, 8, 8), 1, "cpu settled snap green");
}

#[test]
fn snap_settle_caps_overflowing_timeout_when_never_ready() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();

    struct SpinCompositor { calls: Arc<AtomicUsize> }
    impl Compositor<()> for SpinCompositor {
        fn render(&mut self, f: &mut Frame<'_, ()>) {
            self.calls.fetch_add(1, Ordering::SeqCst);
            f.request_redraw();
            clear_target(f, GREEN);
        }
    }

    let dir = TempDir::new("cap-overflow");
    let (snap, tree) = (dir.path().join("snap.png"), dir.path().join("tree.json"));
    let calls = Arc::new(AtomicUsize::new(0));
    let spec = AppSpec::new("comp-settle-overflow", (8.0, 8.0), || (), |_, _| el().w_full().h_full());
    let app = App::new(spec)
        .compositor(SpinCompositor { calls: Arc::clone(&calls) })
        .settle_ready(Duration::MAX, |_| false);
    crate::tooling::headless(app, snap_args(&snap, Some(&tree)));

    let json: Value = rune_json::parse_owned(&std::fs::read_to_string(&tree).unwrap()).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), MAX_COMPOSITOR_SETTLE_PASSES + 1);
    assert_eq!(json["settle"]["ready"].as_bool(), Some(false));
    assert_eq!(json["settle"]["timedOut"].as_bool(), Some(true));
}

#[cfg(feature = "cpu-boot")]
#[test]
fn cpu_compositor_shutter_settle_drains_redraws_on_every_subframe() {
    let _turn = crate::tooling::headless_run::test_turn();

    struct CpuShutterCompositor { remaining: usize, dts: Arc<Mutex<Vec<f64>>> }
    impl Compositor<()> for CpuShutterCompositor {
        fn render(&mut self, _f: &mut Frame<'_, ()>) {
            panic!("CpuFirst::Only must not invoke GPU Compositor::render");
        }
        fn supports_cpu(&self) -> bool { true }
        fn render_cpu(&mut self, f: &mut CpuFrame<'_, ()>) {
            self.dts.lock().unwrap().push(f.dt);
            if f.dt > 0.0 { self.remaining = 2; }
            self.remaining = self.remaining.saturating_sub(1);
            if self.remaining > 0 { f.request_redraw(); }
            let bgra = if self.remaining == 0 { [0, 255, 0, 255] } else { [0, 0, 0, 255] };
            let (w, h) = f.size;
            let mut target = f.target_mut();
            for y in 0..h {
                for x in 0..w { target.write_bgra(x, y, bgra); }
            }
        }
    }

    let dir = TempDir::new("cpu-shutter");
    let snap = dir.path().join("snap.png");
    let dts = Arc::new(Mutex::new(Vec::new()));
    let spec = AppSpec::new("comp-settle-shutter", (8.0, 8.0), || (), |_, _| el().w_full().h_full());
    let app = App::new(spec)
        .cpu_first(crate::CpuFirst::Only)
        .compositor(CpuShutterCompositor { remaining: 0, dts: Arc::clone(&dts) });
    let args = crate::tooling::Args::parse_from(vec![
        "--snap".into(), snap.to_string_lossy().into_owned(),
        "--fps".into(), "10".into(),
        "--shutter".into(), "3:360".into(),
        "--scale".into(), "1".into(),
        "--settle".into(),
    ]);
    crate::tooling::headless(app, args);

    let dts = dts.lock().unwrap().clone();
    assert_eq!(dts.len(), 6, "expected 2 passes per subframe across 3 subframes, got {dts:?}");
    assert!(
        dts[0] > 0.0 && dts[1] == 0.0 && dts[2] > 0.0 && dts[3] == 0.0 && dts[4] > 0.0 && dts[5] == 0.0,
        "{dts:?}",
    );
    assert_primary(read_center(&snap, 4, 4), 1, "settled shutter snap green");
}

#[test]
fn settle_ready_outcome_merge_accumulates_wait_and_preserves_timeout() {
    let ok = super::SettleReadyOutcome { ready: true, timed_out: false, wait_ms: 4.5 };
    let late = super::SettleReadyOutcome { ready: false, timed_out: true, wait_ms: 10.0 };
    let merged = ok.merge(late);
    assert!(!merged.ready && merged.timed_out && (merged.wait_ms - 14.5).abs() < 1e-9);
}
