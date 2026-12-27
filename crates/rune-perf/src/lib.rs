//! Bounded local diagnostics. Apps explicitly choose a directory and install their hooks.
//! No network, global allocator installation, redraws, or per-frame formatting.

// Unit benchmark `recorder::tests::instrumentation_overhead` calls `GlobalAlloc::alloc`/`dealloc` directly.
#![cfg_attr(not(test), forbid(unsafe_code))]
#![cfg_attr(target_arch = "wasm32", allow(dead_code))]

// Ignore closed-pipe stderr errors (EPIPE / ERROR_NO_DATA) so runtime diagnostics never panic.
#[allow(unused_macros)]
macro_rules! eprintln {
    () => {{
        ::std::io::Write::write_all(&mut ::std::io::stderr(), b"\n").ok();
    }};
    ($($arg:tt)*) => {{
        let mut __stderr = ::std::io::stderr().lock();
        ::std::io::Write::write_fmt(&mut __stderr, ::core::format_args!($($arg)*))
            .and_then(|()| ::std::io::Write::write_all(&mut __stderr, b"\n"))
            .ok();
    }};
}

#[cfg(not(target_arch = "wasm32"))]
mod incident;
pub mod live;
mod recorder;
#[cfg(not(target_arch = "wasm32"))]
mod stats;
#[cfg(not(target_arch = "wasm32"))]
mod store;

pub use recorder::Recorder;

use rune_json::Value;
use std::{cell::Cell, path::PathBuf, sync::mpsc::SyncSender};

pub(crate) const QUEUE: usize = 256;
pub(crate) const RECENT: usize = 600;
pub(crate) const WINDOW_MS: u64 = 60_000;
pub(crate) const SLOW_MS: f64 = 1000.0 / 60.0;
pub(crate) const LARGE_BYTES: u64 = 8 << 20;

// rune-perf is native-only and has no rune-core dependency.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
#[allow(clippy::disallowed_methods)]
pub(crate) fn now() -> std::time::Instant { std::time::Instant::now() }

#[cfg(not(target_arch = "wasm32"))]
#[inline]
#[allow(clippy::disallowed_methods)]
pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

/// How long the recorder waits with nothing to write before [`Config::on_idle`] runs.
pub const IDLE: std::time::Duration = std::time::Duration::from_secs(10);

/// Minimum gap between two [`Config::on_idle`] runs on the recorder thread.
pub const IDLE_MIN_GAP: std::time::Duration = std::time::Duration::from_secs(180);

/// One process/launch per directory. Use separate directories for dev and captures.
#[derive(Clone, Debug)]
pub struct Config {
    directory: PathBuf,
    app: String,
    build: String,
    incidents: Option<SyncSender<PathBuf>>,
    idle: Option<fn()>,
}

impl Config {
    pub fn new(directory: impl Into<PathBuf>, app: impl Into<String>) -> Self {
        Self { directory: directory.into(), app: app.into(), build: String::new(), incidents: None, idle: None }
    }

    /// Build identity written into snapshots and incidents, such as a version or commit.
    pub fn build(mut self, build: impl Into<String>) -> Self {
        self.build = build.into();
        self
    }

    /// Runs once per idle spell (at least [`IDLE_MIN_GAP`] after the previous tidy) on the
    /// recorder's thread after [`IDLE`] with no new samples or pending writes, then the thread
    /// waits with no timer.
    pub fn on_idle(mut self, idle: fn()) -> Self {
        self.idle = Some(idle);
        self
    }

    /// Bounded notification queue for incident paths. A full/disconnected receiver loses a
    /// notification, never the incident file. Consumers may route the path into their own
    /// task system.
    pub fn incidents(mut self, tx: SyncSender<PathBuf>) -> Self {
        self.incidents = Some(tx);
        self
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Outcome {
    Drawn,
    Unchanged,
    #[default]
    Skipped,
}

impl Outcome {
    fn name(self) -> &'static str {
        match self { Self::Drawn => "drawn", Self::Unchanged => "unchanged", Self::Skipped => "skipped" }
    }
}

/// Fixed-size report; an unset measurement is unavailable, never an invented zero.
/// Times describe work, not gaps between frames. The caller owns window/source IDs.
/// Each setter takes a value or an `Option`, so a missing measurement passes straight through.
#[derive(Clone, Copy, Debug, Default)]
pub struct Frame {
    window: u64,
    seq: u64,
    outcome: Outcome,
    update_ms: Option<f64>,
    render_ms: Option<f64>,
    input_to_frame_ms: Option<f64>,
    gpu_ms: Option<f64>,
    allocated_bytes: Option<u64>,
    source: Option<u64>,
}

impl Frame {
    pub fn new(window: u64, seq: u64, outcome: Outcome) -> Self {
        Self { window, seq, outcome, ..Self::default() }
    }

    pub fn update_ms(mut self, ms: impl Into<Option<f64>>) -> Self {
        self.update_ms = ms.into();
        self
    }

    /// Compositor (render and encode) wall time.
    pub fn render_ms(mut self, ms: impl Into<Option<f64>>) -> Self {
        self.render_ms = ms.into();
        self
    }

    /// Input receipt to the encoding boundary, NOT input-to-screen latency.
    pub fn input_to_frame_ms(mut self, ms: impl Into<Option<f64>>) -> Self {
        self.input_to_frame_ms = ms.into();
        self
    }

    /// Resolved GPU timestamp duration, only when the backend supplies one.
    pub fn gpu_ms(mut self, ms: impl Into<Option<f64>>) -> Self {
        self.gpu_ms = ms.into();
        self
    }

    /// Successful Rust allocation requests on the reporting thread since its last report,
    /// usually [`take_allocated_bytes`].
    pub fn allocated_bytes(mut self, bytes: impl Into<Option<u64>>) -> Self {
        self.allocated_bytes = bytes.into();
        self
    }

    /// Stable numeric source identifier; never user text or content.
    pub fn source(mut self, id: impl Into<Option<u64>>) -> Self {
        self.source = id.into();
        self
    }

    /// Update plus compositor time, when both were measured.
    pub fn work_ms(self) -> Option<f64> { self.update_ms.zip(self.render_ms).map(|(u, r)| u + r).filter(|v| v.is_finite()) }

    fn sanitize(mut self) -> Self {
        for t in [&mut self.update_ms, &mut self.render_ms, &mut self.input_to_frame_ms, &mut self.gpu_ms] {
            *t = t.filter(|v| v.is_finite() && *v >= 0.0);
        }
        self
    }
}

thread_local! { static ALLOCATED_AT: Cell<Option<u64>> = const { Cell::new(None) }; }

/// Bytes this thread asked the allocator for since its previous call, for
/// [`Frame::allocated_bytes`]. Needs `procwatch::alloc::Counting` as the global allocator.
/// `None` when it isn't installed, and on a thread's first call, which only sets the baseline.
/// Never allocates.
pub fn take_allocated_bytes() -> Option<u64> {
    let now = procwatch::alloc::thread_allocated_bytes()?;
    let last = ALLOCATED_AT.try_with(|at| at.replace(Some(now))).ok()??;
    Some(now.wrapping_sub(last))
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Sample { at_ms: u64, frame: Frame }

impl Sample {
    fn anomaly(self) -> bool {
        self.frame.work_ms().is_some_and(|ms| ms >= SLOW_MS)
            || self.frame.allocated_bytes.is_some_and(|n| n >= LARGE_BYTES)
    }
    fn json(self) -> Value {
        let f = self.frame;
        obj([
            kv("at_ms", self.at_ms),
            kv("window", f.window),
            kv("source", f.source),
            kv("seq", f.seq),
            kv("outcome", f.outcome.name()),
            kv("update_ms", f.update_ms),
            kv("render_ms", f.render_ms),
            kv("work_ms", f.work_ms()),
            kv("input_to_frame_ms", f.input_to_frame_ms),
            kv("gpu_ms", f.gpu_ms),
            kv("ui_allocated_bytes", f.allocated_bytes),
        ])
    }
}

pub(crate) trait IntoJson {
    fn into_json(self) -> Value;
}

impl IntoJson for Value {
    fn into_json(self) -> Value { self }
}
impl IntoJson for bool {
    fn into_json(self) -> Value { Value::Bool(self) }
}
impl IntoJson for u32 {
    fn into_json(self) -> Value { Value::from(self) }
}
impl IntoJson for u64 {
    fn into_json(self) -> Value { Value::from(self) }
}
impl IntoJson for usize {
    fn into_json(self) -> Value { Value::from(self as u64) }
}
impl IntoJson for f64 {
    fn into_json(self) -> Value {
        if self.is_finite() { Value::Float(self) } else { Value::Null }
    }
}
impl IntoJson for &str {
    fn into_json(self) -> Value { Value::from(self) }
}
impl IntoJson for Vec<Value> {
    fn into_json(self) -> Value { Value::Array(self) }
}
impl<T: IntoJson> IntoJson for Option<T> {
    fn into_json(self) -> Value { self.map_or(Value::Null, IntoJson::into_json) }
}
impl<T: IntoJson, const N: usize> IntoJson for [T; N] {
    fn into_json(self) -> Value { Value::Array(self.into_iter().map(IntoJson::into_json).collect()) }
}

pub(crate) fn kv(key: &'static str, value: impl IntoJson) -> (&'static str, Value) {
    (key, value.into_json())
}

pub(crate) fn obj<const N: usize>(mut entries: [(&'static str, Value); N]) -> Value {
    entries.sort_unstable_by(|a, b| a.0.cmp(b.0));
    Value::Object(entries.into_iter().map(|(k, v)| (String::from(k), v)).collect())
}

#[cfg(test)]
mod tests;
