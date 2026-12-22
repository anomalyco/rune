//! Motion-lint JSONL trace writer and headless element-tree JSON snapshots.

use std::io::Write;

use rune_core::fx::FxHashMap;

use crate::time::Instant;

use super::*;

#[path = "trace/frame.rs"]
#[doc(hidden)] pub mod frame;
#[path = "trace/tree.rs"]
#[doc(hidden)] pub mod tree;

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use tree::tree_json;
#[doc(hidden)] pub use tree::tree_json_core;

#[doc(hidden)] pub struct Trace {
    #[doc(hidden)] pub out: Out,
    #[doc(hidden)] pub header: Option<Value>,
    #[doc(hidden)] pub next_id: u32,
    #[doc(hidden)] pub ids: FxHashMap<String, u32>,
    #[doc(hidden)] pub described: FxHashMap<u32, (String, &'static str, &'static str)>,
    #[doc(hidden)] pub states: FxHashMap<u32, ([i64; 6], u32, [i64; 4])>,
    /// Each element's `ElementInfo::scrolled` last written, in hundredths of a point (none: 0).
    #[doc(hidden)] pub scrolled: FxHashMap<u32, [i64; 2]>,
    /// Cached `<name>.scale` / `<name>.blur` channel names and ownership sync state per element.
    #[doc(hidden)] pub effects: FxHashMap<u32, CachedEffects>,
    /// Incremented after a frame removes an effect channel (rename or unmount) so surviving
    /// elements that share a channel name re-assert ownership in loop order on the next frame.
    #[doc(hidden)] pub effects_epoch: u64,
    #[doc(hidden)] pub goals: FxHashMap<u32, [i64; 7]>,
    #[doc(hidden)] pub channels: rune_motion::TraceChannels,
    #[doc(hidden)] pub path: PathBuf,
    /// Trace every element, not only keyed and named ones (`--trace-all`).
    #[doc(hidden)] pub all: bool,
    /// Lines waiting for present times; `None` writes each frame at once.
    #[doc(hidden)] pub presents: Option<crate::frame::present_time::Presents>,
    /// The native surface's frame counts and `App::dev_stats`, printed when the trace closes.
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub surface: Option<(std::sync::Arc<std::sync::Mutex<crate::SurfaceStats>>, Option<fn() -> String>)>,
    /// Last refresh rate written to the header or a frame line, rounded to 0.01 Hz.
    #[doc(hidden)] pub hz: f64,
}

/// Cached `<name>.scale` and `<name>.blur` channel names for a traced element.
///
/// Tracks which finite channels have registered ownership (`1 << 0` scale, `1 << 1` blur) at
/// `epoch` (`Trace::effects_epoch`), avoiding per-frame `format!` allocations and redundant
/// `TraceChannels::owner` lookups while still syncing if a channel turns finite later or a
/// colliding element renames or unmounts.
#[derive(Debug)]
#[doc(hidden)] pub struct CachedEffects {
    #[doc(hidden)] pub names: [String; 2],
    #[doc(hidden)] pub owned_mask: u8,
    #[doc(hidden)] pub epoch: u64,
}

/// A native frame's timing beyond its submission time.
#[derive(Clone, Copy, Debug, Default)]
#[doc(hidden)] pub struct FrameTiming {
    /// The display link's target, ms on the trace's clock.
    pub target_ms: Option<f64>,
    /// The drawable the frame presented, when present times are recorded.
    pub drawable: Option<u64>,
    /// The previous frame asked for this one right away (it wasn't idle).
    pub continuous: bool,
    /// The display's current refresh rate, when known.
    pub hz: Option<f64>,
}

/// Where the trace's lines go. Off the web a thread owns the file; the web has no threads and
/// no disk to wait on.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub type Out = TraceOut;
#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub type Out = std::io::BufWriter<std::fs::File>;

/// The trace file's writer: each finished line goes over a channel to a thread that owns the
/// file and writes it as it arrives, so the thread that draws never waits on the disk. Written
/// from the frame's own thread, a line waited 60 to 220 ms on the growing file's lock in traced
/// runs (about 5 KiB a frame through an 8 KiB buffer: a write call every frame or two), and the
/// trace then showed a frame gap that the app did not have. A process that dies loses only the
/// lines the thread had not written yet; `flush` waits until the file holds every line.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub struct TraceOut {
    /// The line being built: `writeln!` arrives in pieces.
    #[doc(hidden)] pub line: Vec<u8>,
    #[doc(hidden)] pub lines: Option<std::sync::mpsc::Sender<TraceMsg>>,
    #[doc(hidden)] pub thread: Option<std::thread::JoinHandle<()>>,
}

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub enum TraceMsg {
    Lines(Vec<u8>),
    /// Answered when every line sent before it is written.
    Flush(std::sync::mpsc::SyncSender<()>),
}

#[cfg(not(target_arch = "wasm32"))]
impl TraceOut {
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn new(sink: impl Write + Send + 'static) -> TraceOut {
        Self::try_new(sink).unwrap_or_else(|e| die(&e))
    }

    #[doc(hidden)] pub fn try_new(sink: impl Write + Send + 'static) -> Result<TraceOut, String> {
        Self::try_new_boxed(Box::new(sink))
    }

    #[doc(hidden)] pub fn try_new_boxed(mut sink: Box<dyn Write + Send>) -> Result<TraceOut, String> {
        let (lines, rx) = std::sync::mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("rune-trace".into())
            .spawn(move || {
                for msg in rx {
                    match msg {
                        TraceMsg::Lines(bytes) => {
                            sink.write_all(&bytes).ok();
                        }
                        TraceMsg::Flush(written) => {
                            sink.flush().ok();
                            written.send(()).ok();
                        }
                    }
                }
                sink.flush().ok();
            })
            .map_err(|e| format!("trace writer thread: {e}"))?;
        Ok(TraceOut { line: Vec::new(), lines: Some(lines), thread: Some(thread) })
    }

    #[doc(hidden)] pub fn send_line(&mut self) {
        if self.line.is_empty() { return; }
        let bytes = std::mem::take(&mut self.line);
        if let Some(lines) = &self.lines { lines.send(TraceMsg::Lines(bytes)).ok(); }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Write for TraceOut {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.line.extend_from_slice(buf);
        if self.line.last() == Some(&b'\n') { self.send_line(); }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.send_line();
        let (written, done) = std::sync::mpsc::sync_channel(1);
        if let Some(lines) = &self.lines && lines.send(TraceMsg::Flush(written)).is_ok() { done.recv().ok(); }
        Ok(())
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for TraceOut {
    fn drop(&mut self) {
        self.send_line();
        drop(self.lines.take());
        if let Some(thread) = self.thread.take() { thread.join().ok(); }
    }
}

#[doc(hidden)] pub fn r2(v: f32) -> f64 {
    r2_f64(f64::from(v))
}

#[doc(hidden)] pub fn r2_f64(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

impl Trace {
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn open(path: &PathBuf, size: (f32, f32), fps: f64, scale: f32) -> Trace {
        Self::open_clock(path, size, fps, scale, "virtual")
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn try_open(path: &PathBuf, size: (f32, f32), fps: f64, scale: f32) -> Result<Trace, String> {
        Self::try_open_clock(path, size, fps, scale, "virtual")
    }

    #[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))), allow(dead_code))]
    #[doc(hidden)] pub fn open_clock(path: &PathBuf, size: (f32, f32), fps: f64, scale: f32, clock: &str) -> Trace {
        Self::try_open_clock(path, size, fps, scale, clock).unwrap_or_else(|e| die(&e))
    }

    #[doc(hidden)] pub fn try_open_clock(path: &PathBuf, size: (f32, f32), fps: f64, scale: f32, clock: &str) -> Result<Trace, String> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d).ok();
        }
        let file = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
        #[cfg(not(target_arch = "wasm32"))]
        let out = TraceOut::try_new(file)?;
        #[cfg(target_arch = "wasm32")]
        let out = std::io::BufWriter::new(file);
        let mut header = json!({
            "type": "header", "launch": "rune", "width": size.0, "height": size.1,
            "hz": fps, "scale": scale, "platform": "rune", "units": "pt", "clock": clock,
        });
        if clock == "wall" { header["timestamp"] = "cpu-submit".into(); }
        Ok(Trace { out, header: Some(header), next_id: 1, ids: FxHashMap::default(), described: FxHashMap::default(), states: FxHashMap::default(), scrolled: FxHashMap::default(),
            effects: FxHashMap::default(), effects_epoch: 0, goals: FxHashMap::default(), channels: Default::default(), path: path.clone(), all: false, presents: None, surface: None, hz: r2_f64(fps) })
    }

    #[doc(hidden)] pub fn crop(&mut self, rect: Option<[u32; 4]>, scale: f32) {
        if let (Some(header), Some(rect)) = (&mut self.header, rect) {
            let s = if scale.is_finite() && scale > 0.0 { f64::from(scale) } else { 1.0 };
            header["cropPx"] = json!(rect);
            header["cropOriginPt"] = json!([f64::from(rect[0]) / s, f64::from(rect[1]) / s]);
        }
    }

    #[doc(hidden)] pub fn write_header(&mut self) {
        if let Some(header) = self.header.take() { writeln!(self.out, "{header}").ok(); }
    }

    /// Holds each frame's line until its present time arrives from `source`, then writes
    /// it with `present_ms` and `present_dt_ms`. `start` is the trace clock's zero.
    #[cfg_attr(any(not(target_os = "macos"), not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))), allow(dead_code))]
    #[doc(hidden)] pub fn record_presents(&mut self, source: std::sync::Arc<dyn crate::frame::present_time::Source>, start: Instant) {
        self.presents = Some(crate::frame::present_time::Presents::new(source, start));
    }

    /// Prints the surface's frame counts, and the app's own, when the trace closes.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn record_surface(&mut self, stats: std::sync::Arc<std::sync::Mutex<crate::SurfaceStats>>, app: Option<fn() -> String>) {
        self.surface = Some((stats, app));
    }

    /// Waits up to `wait` for the last frames' present times, writes every held line, then
    /// waits until the file holds every line written so far: a run that ends by a fast exit
    /// drops nothing, so this is where its last frames reach the file.
    #[doc(hidden)] pub fn settle_presents(&mut self, wait: std::time::Duration) {
        #[cfg(target_arch = "wasm32")]
        let _ = wait;
        if let Some(presents) = self.presents.as_mut() {
            #[cfg(not(target_arch = "wasm32"))]
            if !wait.is_zero() {
                let (lock, cv) = crate::frame::present_time::present_wake();
                let until = crate::time::now() + wait;
                loop {
                    // Snapshot the generation before checking `waiting()` so a sample stored
                    // before `wait_timeout()` cannot be missed, and never nest `PRESENT_WAKE`
                    // with `Log::presented`.
                    let seen = *lock.lock();
                    if !presents.waiting() {
                        break;
                    }
                    let Some(remaining) = until
                        .checked_duration_since(crate::time::now())
                        .filter(|d| !d.is_zero())
                    else {
                        break;
                    };
                    let guard = lock.lock();
                    if *guard == seen {
                        let (next, _) = cv.wait_timeout(guard, remaining);
                        drop(next);
                    }
                }
            }
            presents.flush(&mut self.out);
        }
        self.out.flush().ok();
    }
}

impl Drop for Trace {
    fn drop(&mut self) {
        self.write_header();
        if let Some((stats, app)) = &self.surface {
            eprintln!("rune: frames {}", crate::frame::surface_stats::read(stats).summary());
            if let Some(app) = app { eprintln!("rune: app {}", app()); }
        }
        if self.presents.is_none() { return; }
        self.settle_presents(crate::frame::present_time::SETTLE);
        self.out.flush().ok();
        if let Some(summary) = std::fs::read_to_string(&self.path).ok().as_deref().and_then(crate::frame::present_time::Summary::of_trace) {
            eprintln!("{summary}");
        }
    }
}
