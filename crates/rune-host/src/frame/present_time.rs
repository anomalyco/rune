//! When each traced frame reached the screen, next to when it was meant to.
//!
//! A native `--trace` stamps frames at CPU submission (`t`) and, on macOS, at the display
//! link's target (`target_ms`). Neither shows whether frames reach the screen evenly: two
//! frames can present a fraction of a millisecond apart and leave a gap after them, which
//! reads as a hitch even when every frame's motion is right. On macOS the traced window's
//! layer reports each drawable's Metal `presentedTime`, and the trace writes it as
//! `present_ms`, with `present_dt_ms` from the previous presented frame. Other platforms
//! have no reliable source and write neither.

#![cfg_attr(target_arch = "wasm32", allow(dead_code))]

#[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
use std::collections::VecDeque;
#[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
use std::fmt::Write as _;
#[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
use std::sync::Arc;
use std::time::Duration;
#[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
use crate::machine::Effects;
use crate::time::Instant;

/// A drawable's sequence number and when it reached the screen, or `None` when the system
/// skipped it.
#[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
#[doc(hidden)] pub type Presented = (u64, Option<Instant>);

/// Where present times come from. Implementations are filled from another thread.
#[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
#[doc(hidden)] pub trait Source: Send + Sync {
    fn take(&self, out: &mut Vec<Presented>);
}

/// A frame whose present time hasn't arrived after this many later frames is written
/// without one. Presentation runs two or three frames behind submission.
#[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
#[doc(hidden)] pub const WAIT_FRAMES: u32 = 32;

/// Trace lines held until their frame's present time is known, so each frame's line carries
/// it. Lines stay in submission order.
#[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
#[doc(hidden)] pub struct Presents {
    #[doc(hidden)] pub source: Arc<dyn Source>,
    #[doc(hidden)] pub start: Instant,
    #[doc(hidden)] pub pending: VecDeque<Pending>,
    #[doc(hidden)] pub cadence: Cadence,
    #[doc(hidden)] pub scratch: Vec<Presented>,
}

#[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
#[doc(hidden)] pub struct Pending {
    /// The line without its closing brace.
    #[doc(hidden)] pub line: String,
    #[doc(hidden)] pub present: Present,
    /// The previous traced frame asked for this one right away, so the gap between their
    /// presents is cadence, not idle time.
    #[doc(hidden)] pub continuous: bool,
    #[doc(hidden)] pub age: u32,
}

/// Where a queued frame stands with its present time.
#[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum Present {
    /// The frame presented no drawable the source tracks.
    NoDrawable,
    /// Drawable `seq` hasn't reported yet.
    Waiting { seq: u64 },
    /// Drawable `seq` reached the screen `at` ms after the trace's start.
    Landed { seq: u64, at: f64 },
    /// Metal skipped drawable `seq`.
    Skipped { seq: u64 },
}

#[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
impl Present {
    #[doc(hidden)] pub fn new(seq: Option<u64>) -> Present {
        seq.map_or(Present::NoDrawable, |seq| Present::Waiting { seq })
    }

    #[doc(hidden)] pub fn seq(self) -> Option<u64> {
        match self {
            Present::NoDrawable => None,
            Present::Waiting { seq } | Present::Landed { seq, .. } | Present::Skipped { seq } => Some(seq),
        }
    }
}

/// Whether the next written line's present starts an interval.
#[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum Cadence {
    /// The last written frame didn't reach the screen, or none was written.
    Broken,
    /// The last written frame reached the screen `at` ms in.
    After(f64),
}

/// A line leaves the queue: its frame's present, and whether it was drawn right after the frame
/// before.
#[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct Written {
    #[doc(hidden)] pub present: Present,
    #[doc(hidden)] pub continuous: bool,
}

/// What a written line carries.
#[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum Field {
    /// `present_ms`, and `present_dt_ms` when the frame before was presented back to back.
    At { at: f64, dt: Option<f64> },
    /// `present_ms: null`: Metal skipped the drawable.
    Null,
}

/// An interval spans only frames drawn back to back that both reached the screen.
#[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn step(cadence: &mut Cadence, event: Written) -> Effects<Field> {
    let last = match *cadence {
        Cadence::After(last) if event.continuous => Some(last),
        _ => None,
    };
    match event.present {
        Present::Landed { at, .. } => {
            *cadence = Cadence::After(at);
            Effects::one(Field::At { at, dt: last.map(|last| r3(at - last)) })
        }
        Present::Skipped { .. } => {
            *cadence = Cadence::Broken;
            Effects::one(Field::Null)
        }
        Present::NoDrawable | Present::Waiting { .. } => {
            *cadence = Cadence::Broken;
            Effects::none()
        }
    }
}

/// Milliseconds from `start`, rounded like the trace's `t`, negative before it.
#[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn ms_since(start: Instant, at: Instant) -> f64 {
    let ms = match at.checked_duration_since(start) {
        Some(d) => d.as_secs_f64() * 1000.0,
        None => -start.duration_since(at).as_secs_f64() * 1000.0,
    };
    r3(ms)
}

#[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
fn r3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

#[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
impl Presents {
    #[doc(hidden)] pub fn new(source: Arc<dyn Source>, start: Instant) -> Self {
        Self { source, start, pending: VecDeque::new(), cadence: Cadence::Broken, scratch: Vec::new() }
    }

    /// Queues a frame's line (without its closing brace) and writes every line now complete.
    /// `seq`: the drawable the frame presented, if the source tracks it.
    #[doc(hidden)] pub fn push(&mut self, line: String, seq: Option<u64>, continuous: bool, out: &mut impl std::io::Write) {
        for p in &mut self.pending { p.age += 1; }
        self.pending.push_back(Pending { line, present: Present::new(seq), continuous, age: 0 });
        self.poll();
        self.write_ready(out, false);
    }

    /// Whether any line still waits for its present time.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn waiting(&mut self) -> bool {
        self.poll();
        self.pending.iter().any(|p| matches!(p.present, Present::Waiting { .. }))
    }

    /// Writes every queued line, with or without its present time.
    #[doc(hidden)] pub fn flush(&mut self, out: &mut impl std::io::Write) {
        self.poll();
        self.write_ready(out, true);
    }

    #[doc(hidden)] pub fn poll(&mut self) {
        self.source.take(&mut self.scratch);
        for (seq, at) in self.scratch.drain(..) {
            if let Some(p) = self.pending.iter_mut().find(|p| p.present.seq() == Some(seq)) {
                p.present = match at {
                    Some(at) => Present::Landed { seq, at: ms_since(self.start, at) },
                    None => Present::Skipped { seq },
                };
            }
        }
    }

    #[doc(hidden)] pub fn write_ready(&mut self, out: &mut impl std::io::Write, all: bool) {
        while let Some(p) = self.pending.front() {
            if !(all || !matches!(p.present, Present::Waiting { .. }) || p.age >= WAIT_FRAMES) { break; }
            let p = self.pending.pop_front().unwrap();
            let line = self.finish(p);
            writeln!(out, "{line}").ok();
        }
    }

    #[doc(hidden)] pub fn finish(&mut self, p: Pending) -> String {
        let mut line = p.line;
        for field in step(&mut self.cadence, Written { present: p.present, continuous: p.continuous }) {
            match field {
                Field::At { at, dt } => {
                    write!(line, r#","present_ms":{at}"#).ok();
                    if let Some(dt) = dt { write!(line, r#","present_dt_ms":{dt}"#).ok(); }
                }
                Field::Null => line.push_str(r#","present_ms":null"#),
            }
        }
        line.push('}');
        line
    }
}

/// Percentiles of a sample, nearest rank.
#[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct Spread {
    pub p50: f64,
    pub p95: f64,
    pub max: f64,
}

#[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
impl Spread {
    #[doc(hidden)] pub fn of(mut values: Vec<f64>) -> Option<Spread> {
        let n = values.len();
        if n == 0 { return None; }
        let rank = |p: f64| ((p * n as f64).ceil() as usize).clamp(1, n) - 1;
        rune_core::sort::small_sort_unstable_by(&mut values, |a, b| a.total_cmp(b).is_lt());
        Some(Spread {
            p50: values[rank(0.5)],
            p95: values[rank(0.95)],
            max: values[n - 1],
        })
    }
}

/// Present cadence over a trace.
#[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct Summary {
    pub hz: f64,
    pub frames: usize,
    /// Frames with a present time.
    pub presented: usize,
    /// Frames the system skipped (`present_ms: null`).
    pub skipped: usize,
    /// Present-to-present intervals between frames drawn back to back.
    pub interval: Option<Spread>,
    /// Intervals under [`BUNCHED_MS`]: frames that reached the screen together.
    pub bunched: usize,
    /// Intervals over 1.5 refresh periods: a refresh showed nothing new.
    pub missed: usize,
    /// Present time minus the display link's target.
    pub lag: Option<Spread>,
}

#[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
#[doc(hidden)] pub const BUNCHED_MS: f64 = 2.0;

#[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
impl Summary {
    /// Summarizes a trace's text. `None` for traces without present times, including every
    /// trace written before they existed.
    #[doc(hidden)] pub fn of_trace(text: &str) -> Option<Summary> {
        let mut lines = text.lines().filter_map(|l| rune_json::parse_owned(l).ok());
        let header = lines.next()?;
        let mut hz = header["hz"].as_f64().filter(|hz| hz.is_finite() && *hz > 0.0).unwrap_or(60.0);
        let (mut frames, mut presented, mut skipped, mut timed) = (0, 0, 0, false);
        let (mut intervals, mut lags) = (Vec::new(), Vec::new());
        for frame in lines.filter(|l| l.get("t").is_some()) {
            frames += 1;
            if let Some(rate) = frame["hz"].as_f64().filter(|hz| hz.is_finite() && *hz > 0.0) {
                hz = rate;
            }
            let Some(present) = frame.get("present_ms") else { continue };
            timed = true;
            let Some(present) = present.as_f64() else { skipped += 1; continue };
            presented += 1;
            if let Some(dt) = frame["present_dt_ms"].as_f64() { intervals.push(dt); }
            if let Some(target) = frame["target_ms"].as_f64() { lags.push(present - target); }
        }
        if !timed { return None; }
        let missed_ms = 1.5 * 1000.0 / hz;
        Some(Summary {
            hz, frames, presented, skipped,
            bunched: intervals.iter().filter(|dt| **dt < BUNCHED_MS).count(),
            missed: intervals.iter().filter(|dt| **dt > missed_ms).count(),
            interval: Spread::of(intervals),
            lag: Spread::of(lags),
        })
    }
}

#[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
impl std::fmt::Display for Summary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        struct OptSpread(Option<Spread>);
        impl std::fmt::Display for OptSpread {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                match self.0 {
                    Some(s) => write!(f, "p50 {:.2} p95 {:.2} max {:.2} ms", s.p50, s.p95, s.max),
                    None => f.write_str("none"),
                }
            }
        }
        write!(
            f,
            "present: {} frames, {} presented, {} skipped at {:.0} Hz; interval {}; {} bunched (<{} ms), {} missed (>{:.2} ms); lag {}",
            self.frames, self.presented, self.skipped, self.hz, OptSpread(self.interval), self.bunched, BUNCHED_MS,
            self.missed, 1.5 * 1000.0 / self.hz, OptSpread(self.lag),
        )
    }
}

/// How long a finished trace waits for its last frames' present times.
#[cfg_attr(
    not(any(target_os = "windows", feature = "json", target_arch = "wasm32", test, feature = "test-hooks")),
    allow(dead_code)
)]
#[doc(hidden)] pub const SETTLE: Duration = Duration::from_millis(150);
/// Leaf generation counter and condvar signaled after each traced present sample is stored.
#[cfg(all(not(target_arch = "wasm32"), any(feature = "json", test, feature = "test-hooks", target_os = "macos")))]
static PRESENT_WAKE: (crate::sync::Mutex<u64>, crate::sync::Condvar) = (crate::sync::Mutex::new(0), crate::sync::Condvar::new());
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-hooks", target_os = "macos")))]
fn notify_present_waiters() {
    { let mut seq = PRESENT_WAKE.0.lock(); *seq = seq.wrapping_add(1); }
    PRESENT_WAKE.1.notify_all();
}
#[cfg(all(not(target_arch = "wasm32"), any(feature = "json", test, feature = "test-hooks")))]
#[doc(hidden)] pub fn present_wake() -> &'static (crate::sync::Mutex<u64>, crate::sync::Condvar) { &PRESENT_WAKE }

/// The instant of host time `media` (`CACurrentMediaTime` seconds), given both clocks now.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
#[doc(hidden)] pub fn instant_at(now: Instant, media_now: f64, media: f64) -> Instant {
    let delta = Duration::from_secs_f64((media - media_now).abs());
    if media >= media_now { now + delta } else { now.checked_sub(delta).unwrap_or(now) }
}

/// Converts a raw Metal `MTLDrawable.presentedTime` (host seconds; `0.0` when Metal skipped the
/// drawable) into an optional scanout [`Instant`], returning `None` for skipped (`<= 0.0` or
/// non-finite) drawables.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
#[doc(hidden)] pub fn metal_presented_instant(
    now: Instant,
    media_now: f64,
    presented_time: f64,
) -> Option<Instant> {
    (presented_time.is_finite() && presented_time > 0.0)
        .then(|| instant_at(now, media_now, presented_time))
}

/// Converts a macOS Metal drawable completion (`Some(at)` when `presentedTime > 0.0`, `None`
/// when Metal skipped the drawable with `presentedTime == 0.0`) into [`crate::PresentedOutcome`].
///
/// Unlike clockless platforms where `Presented(None)` means presentation was confirmed without a
/// scanout clock, a Metal `presentedTime` of `0.0` means the drawable was never displayed, so it
/// maps to [`crate::PresentedOutcome::Discarded`].
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
#[doc(hidden)] pub fn metal_drawable_outcome(presented_at: Option<Instant>) -> crate::PresentedOutcome {
    match presented_at {
        Some(at) => crate::PresentedOutcome::Presented(Some(at)),
        None => crate::PresentedOutcome::Discarded,
    }
}

/// Converts a raw Metal `MTLDrawable.presentedTime` directly into [`crate::PresentedOutcome`]:
/// positive timestamps become `Presented(Some(at))`, whereas `0.0` (skipped) becomes `Discarded`.
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn metal_presented_outcome(
    now: Instant,
    media_now: f64,
    presented_time: f64,
) -> crate::PresentedOutcome {
    metal_drawable_outcome(metal_presented_instant(now, media_now, presented_time))
}

/// Pure-Rust Metal drawable completion log shared by macOS (`metal::Log`) and host-runnable unit
/// tests (clock-injected instead of calling `CACurrentMediaTime` directly).
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-hooks", target_os = "macos")))]
#[doc(hidden)] pub mod metal_log;

/// Pure-Rust `VK_GOOGLE_display_timing` correlation tracker for opt-in
/// `FrameObservation::PresentedTime` delivery (shared by Android and cross-platform tests).
#[doc(hidden)] pub mod display_timing;
#[doc(hidden)] pub use display_timing::DisplayTimingTracker;

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
#[doc(hidden)] pub mod metal {
    //! Present times from a CAMetalLayer. wgpu acquires and presents the drawable itself and
    //! exposes neither, so the window's layer becomes an instance of a subclass of its own class
    //! whose `nextDrawable` adds a Metal presented handler to each drawable it returns. Only that
    //! layer changes, while tracing, while `App::on_frame_presented` or `Tx::after_presented` is
    //! active, while a transparent window with a shadow needs to know when its frames land
    //! (`macos_window_shape`), or briefly at launch until the first drawable reaches the display
    //! (`frame.first.on_display` and launch recovery), and it gets its class back when the hook
    //! drops.

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub use super::instant_at;
    #[doc(hidden)] pub use super::metal_log::Log;
    #[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
    use super::{Presented, Source};
    use rune_objc::metal::MTLDrawable;
    use rune_objc::runtime::{class_getName, class_getSuperclass, object_getClass};
    use rune_objc::{
        AnyObject, BOOL, Class, ClassBuilder, Imp, RcBlock, Retained, Sel, from_objc_bool,
        lookup_class, msg_send, msg_send_super, sel,
    };
    use std::ffi::{CStr, CString, c_void};
    use std::mem;
    use std::ptr::{self, NonNull};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::Instant;

    #[link(name = "objc", kind = "dylib")]
    unsafe extern "C" {
        fn object_setClass(obj: *mut AnyObject, cls: *const Class) -> *const Class;
    }

    #[link(name = "QuartzCore", kind = "framework")]
    unsafe extern "C" { fn CACurrentMediaTime() -> f64; }

    fn object_class(obj: &AnyObject) -> Option<&'static Class> {
        // SAFETY: `obj` is a live Objective-C object; `object_getClass` reads its real `isa`.
        let cls = unsafe { object_getClass(ptr::from_ref(obj)) };
        // SAFETY: Registered Objective-C classes live for the rest of the process.
        unsafe { cls.as_ref() }
    }

    fn class_name(class: &Class) -> &'static CStr {
        // SAFETY: `class` is a registered Objective-C class; `class_getName` returns a static
        // NUL-terminated string.
        unsafe { CStr::from_ptr(class_getName(ptr::from_ref(class))) }
    }

    fn class_superclass(class: &Class) -> Option<&'static Class> {
        // SAFETY: `class` is a registered Objective-C class.
        let sup = unsafe { class_getSuperclass(ptr::from_ref(class)) };
        // SAFETY: Registered Objective-C classes live for the rest of the process.
        unsafe { sup.as_ref() }
    }

    #[repr(C)]
    struct CfRunLoopSourceContext {
        version: isize,
        info: *mut c_void,
        retain: Option<unsafe extern "C" fn(*const c_void) -> *const c_void>,
        release: Option<unsafe extern "C" fn(*const c_void)>,
        copy_description: Option<unsafe extern "C" fn(*const c_void) -> *const c_void>,
        equal: Option<unsafe extern "C" fn(*const c_void, *const c_void) -> u8>,
        hash: Option<unsafe extern "C" fn(*const c_void) -> usize>,
        schedule: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_void)>,
        cancel: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_void)>,
        perform: Option<unsafe extern "C" fn(*mut c_void)>,
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFRunLoopCommonModes: *const c_void;
        fn CFRunLoopGetMain() -> *mut c_void;
        fn CFRunLoopSourceCreate(
            allocator: *const c_void,
            order: isize,
            context: *mut CfRunLoopSourceContext,
        ) -> *mut c_void;
        fn CFRunLoopAddSource(rl: *mut c_void, source: *mut c_void, mode: *const c_void);
        fn CFRunLoopSourceSignal(source: *mut c_void);
        fn CFRunLoopWakeUp(run_loop: *mut c_void);
    }

    unsafe extern "C" fn wake_source_perform(_info: *mut c_void) {}

    /// Process-wide `CFRunLoopSource0` registered on the main run loop in
    /// `kCFRunLoopCommonModes`, so signaling it ahead of `CFRunLoopWakeUp` wakes
    /// `-[NSApplication run]` deterministically without waiting for an unrelated OS event.
    struct MainWakeSource(NonNull<c_void>);

    // SAFETY: `CFRunLoopSourceSignal` is documented thread-safe by Apple and the source lives
    // for the process lifetime.
    unsafe impl Send for MainWakeSource {}
    // SAFETY: Shared references only pass the process-lifetime `CFRunLoopSourceRef` to
    // thread-safe `CFRunLoopSourceSignal`.
    unsafe impl Sync for MainWakeSource {}

    impl MainWakeSource {
        fn global() -> Option<*mut c_void> {
            static SOURCE: OnceLock<Option<MainWakeSource>> = OnceLock::new();
            SOURCE
                .get_or_init(|| {
                    let mut ctx = CfRunLoopSourceContext {
                        version: 0,
                        info: std::ptr::null_mut(),
                        retain: None,
                        release: None,
                        copy_description: None,
                        equal: None,
                        hash: None,
                        schedule: None,
                        cancel: None,
                        perform: Some(wake_source_perform),
                    };
                    // SAFETY: `ctx` is a valid version-0 `CFRunLoopSourceContext` with a
                    // no-op perform callback; `CFRunLoopSourceCreate` copies it and
                    // `CFRunLoopAddSource` is thread-safe for the process-lifetime main run loop.
                    let source = unsafe {
                        let source = CFRunLoopSourceCreate(std::ptr::null(), 0, &raw mut ctx);
                        if !source.is_null() {
                            CFRunLoopAddSource(CFRunLoopGetMain(), source, kCFRunLoopCommonModes);
                        }
                        source
                    };
                    NonNull::new(source).map(MainWakeSource)
                })
                .as_ref()
                .map(|s| s.0.as_ptr())
        }
    }

    fn media_clock() -> (Instant, f64) {
        // SAFETY: CACurrentMediaTime has no preconditions.
        (crate::time::now(), unsafe { CACurrentMediaTime() })
    }

    /// Signals the main run loop's shared `CFRunLoopSource0` and wakes it immediately for
    /// another turn. Callable from any thread (including Metal's `addPresentedHandler` queue).
    #[doc(hidden)] pub fn wake_main() {
        // SAFETY: `CFRunLoopSourceSignal` and `CFRunLoopWakeUp` are thread-safe; both the
        // leaked process-wide source and the main run loop live for the process lifetime.
        unsafe {
            if let Some(source) = MainWakeSource::global() {
                CFRunLoopSourceSignal(source);
            }
            CFRunLoopWakeUp(CFRunLoopGetMain());
        }
    }

    impl Log {
        /// Records one completed drawable `(seq, presentedTime)` and returns whether the main
        /// run loop should be woken (`wake_main`).
        #[doc(hidden)] pub fn record_presented(&self, seq: u64, at: f64) -> bool {
            self.record_presented_with(seq, at, media_clock)
        }

        /// Drains callback completions with `drawable_seq <= max_drawable_seq` into `out` and
        /// updates `watch`, keeping newer completions buffered until their frame is registered.
        #[doc(hidden)] pub fn poll_callbacks_up_to(
            &self,
            out: &mut Vec<(u64, Option<Instant>)>,
            watch: bool,
            max_drawable_seq: u64,
        ) {
            self.poll_and_watch_up_to_with(out, watch, max_drawable_seq, media_clock);
        }

        /// Drains recent `(drawable_seq, presented_at)` completions for display-link queue draining.
        #[doc(hidden)] pub fn poll_pacing(&self, on_entry: impl FnMut(u64, Option<Instant>)) {
            self.poll_pacing_with(on_entry, media_clock);
        }
    }

    #[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
    impl Source for Log {
        fn take(&self, out: &mut Vec<Presented>) {
            self.take_with(out, media_clock);
        }
    }

    impl crate::frame::presented::PresentSource for Log {
        fn poll_and_watch(&self, out: &mut Vec<(u64, Option<Instant>)>, watch: bool) {
            self.poll_and_watch_with(out, watch, media_clock);
        }

        fn poll_and_watch_up_to(
            &self,
            out: &mut Vec<(u64, Option<Instant>)>,
            watch: bool,
            max_drawable_seq: u64,
        ) {
            self.poll_and_watch_up_to_with(out, watch, max_drawable_seq, media_clock);
        }

        fn set_watch(&self, watch: bool) {
            self.set_callback_watch(watch);
        }
    }

    /// A hooked layer: its address, original class and log.
    struct Hooked { addr: usize, base: &'static Class, log: Arc<Log> }

    static LAYERS: Mutex<Vec<Hooked>> = Mutex::new(Vec::new());

    /// Cached `(hooked_class, base_class)` for the first hooked `CAMetalLayer` class so the
    /// unobserved `nextDrawable` fast path resolves `super` without locking `LAYERS` or walking
    /// the superclass chain, while still routing KVO or distinct subclasses via `original_class`.
    static FAST_BASE: OnceLock<(&'static Class, &'static Class)> = OnceLock::new();

    #[inline]
    fn fast_or_original_base(this: *mut AnyObject) -> Option<&'static Class> {
        // SAFETY: `this` is a valid hooked Objective-C object pointer (or null).
        let this_ref = unsafe { this.as_ref() };
        let cls = this_ref.and_then(object_class)?;
        if let Some(&(hooked, base)) = FAST_BASE.get()
            && ptr::eq(cls, hooked)
        {
            return Some(base);
        }
        Some(original_class(cls))
    }

    unsafe extern "C-unwind" fn next_drawable(this: *mut AnyObject, _: Sel) -> *mut AnyObject {
        if super::metal_log::active_handlers() == 0 {
            let Some(base) = fast_or_original_base(this) else { return ptr::null_mut(); };
            // SAFETY: `base` is the layer's original CAMetalLayer class; the result is +0.
            let drawable: *mut AnyObject = unsafe { msg_send_super![this, ptr::from_ref(base), nextDrawable] };
            return drawable;
        }
        let addr = this.addr();
        let hooked = {
            let layers = LAYERS.lock().unwrap();
            layers.iter().find(|h| h.addr == addr).map(|h| {
                (h.base, h.log.needs_handler().then(|| Arc::clone(&h.log)))
            })
        };
        let (base, log) = match hooked {
            Some(entry) => entry,
            // The hook dropped while another subclass (key-value observing) sat on top of ours,
            // so the class stayed. Skip every hooked class, or `super` lands back here.
            None => {
                let Some(base) = fast_or_original_base(this) else { return ptr::null_mut(); };
                (base, None)
            }
        };
        // SAFETY: `base` is the layer's original CAMetalLayer class; the result is +0.
        let drawable: *mut AnyObject = unsafe { msg_send_super![this, ptr::from_ref(base), nextDrawable] };
        if let (Some(log), Some(raw)) = (log, NonNull::new(drawable)) {
            let seq = log.claim_drawable();
            // SAFETY: `nextDrawable` returns a live `CAMetalDrawable` (conforming to
            // `MTLDrawable`) prior to presentation.
            unsafe { install_presented_handler(log, seq, raw); }
        }
        drawable
    }

    /// Registers `addPresentedHandler:` for `seq` on `raw`.
    ///
    /// # Safety
    /// `raw` must point to a live `CAMetalDrawable` (conforming to `MTLDrawable`) prior to
    /// `presentDrawable:` or `present`.
    unsafe fn install_presented_handler(log: Arc<Log>, seq: u64, raw: NonNull<AnyObject>) {
        // Captures only `Arc<Log>` (align 8) and `u64` (align 8), so closure align <= 16.
        let handler: RcBlock<dyn Fn(NonNull<MTLDrawable>)> =
            RcBlock::new(move |d: NonNull<MTLDrawable>| {
                // SAFETY: Metal passes the presented drawable for the handler's duration.
                let at = unsafe { d.as_ref() }.presented_time();
                if log.record_presented(seq, at) { wake_main(); }
            });
        // SAFETY: caller guarantees `raw` is a live `CAMetalDrawable` (conforming to
        // `MTLDrawable`); Metal copies the `'static` block capturing only `Arc<Log>` and `u64`.
        unsafe {
            let drawable = raw.cast::<MTLDrawable>().as_ref();
            drawable.add_presented_handler(handler.as_ptr());
        }
    }

    /// Attaches `addPresentedHandler:` directly to an already-acquired, not-yet-presented
    /// `SurfaceTexture` when a consumer (such as a late `Tx::after_presented` queued during
    /// `step_runtime`) appears after an unobserved `nextDrawable` call.
    #[doc(hidden)] pub fn attach_presented_handler(
        texture: &rune_gpu::SurfaceTexture,
        log: Arc<Log>,
    ) -> Option<u64> {
        crate::gpu::with_drawable(texture, |drawable| {
            let seq = log.claim_drawable_seq();
            // SAFETY: `with_drawable` borrows a live `CAMetalDrawable` (conforming to
            // `MTLDrawable`) held by `texture` prior to presentation.
            unsafe { install_presented_handler(log, seq, NonNull::from(drawable)); }
            seq
        })
    }

    const HOOKED_PREFIX: &str = "RunePresentTimed_";

    /// The superclass of the hooked class nearest the root in `class`'s chain.
    fn original_class(class: &'static Class) -> &'static Class {
        let mut hooked = None;
        let mut next = Some(class);
        while let Some(class) = next {
            if class_name(class).to_bytes().starts_with(HOOKED_PREFIX.as_bytes()) { hooked = Some(class); }
            next = class_superclass(class);
        }
        hooked.and_then(class_superclass).expect("next_drawable only runs on a hooked class")
    }

    /// The hooked subclass of `base`, made once per class.
    fn hooked_class(base: &Class) -> Option<&'static Class> {
        static CLASSES: Mutex<Vec<(usize, &'static Class)>> = Mutex::new(Vec::new());
        let mut classes = CLASSES.lock().unwrap();
        let key = ptr::from_ref(base).addr();
        if let Some((_, class)) = classes.iter().find(|(k, _)| *k == key) { return Some(class); }
        let name = CString::new(format!("{HOOKED_PREFIX}{}", class_name(base).to_str().ok()?)).ok()?;
        let class = match ClassBuilder::new(base, &name) {
            Some(mut builder) => {
                // SAFETY: the signature matches `-[CAMetalLayer nextDrawable]` (`@@:`).
                unsafe {
                    let imp = mem::transmute::<
                        unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject,
                        Imp,
                    >(next_drawable);
                    let _ = builder.add_method(sel!(nextDrawable), imp, c"@@:");
                }
                builder.register()
            }
            None => lookup_class(&name)?,
        };
        classes.push((key, class));
        Some(class)
    }

    /// A surface's layer, reporting present times to a [`Log`] until dropped.
    #[doc(hidden)] pub struct LayerHook {
        layer: Retained<AnyObject>,
        base: &'static Class,
        class: &'static Class,
        log: Arc<Log>,
    }

    impl LayerHook {
        /// `None` when the surface isn't a plain CAMetalLayer on Metal.
        #[doc(hidden)] pub fn attach(surface: &rune_gpu::Surface<'_>, log: Arc<Log>) -> Option<Self> {
            // Install the shared main-thread CFRunLoopSource0 ahead of the first drawable so
            // Metal's background presented handler only signals and wakes.
            let _ = MainWakeSource::global();
            // Under wgpu's lock until the class is swapped, so wgpu doesn't use the layer in between.
            crate::gpu::with_layer(surface, |layer| {
                // SAFETY: the layer is live for the closure duration; retaining it yields a `+1`
                // handle and `hook` only swaps its class for a stateless subclass.
                let retained = unsafe { Retained::retain_raw(ptr::from_ref(layer).cast_mut()) }?;
                Self::hook(retained, log)
            })?
        }

        fn hook(layer: Retained<AnyObject>, log: Arc<Log>) -> Option<Self> {
            let metal = lookup_class(c"CAMetalLayer")?;
            // SAFETY: `isKindOfClass:` takes any registered class pointer and returns `BOOL`.
            let is_metal: BOOL = unsafe { msg_send![&*layer, isKindOfClass: ptr::from_ref(metal)] };
            if !from_objc_bool(is_metal) { return None; }
            Self::hook_instance_inner(layer, log, true)
        }

        #[doc(hidden)] pub fn hook_instance(layer: Retained<AnyObject>, log: Arc<Log>) -> Option<Self> {
            Self::hook_instance_inner(layer, log, false)
        }

        fn hook_instance_inner(layer: Retained<AnyObject>, log: Arc<Log>, cache_base: bool) -> Option<Self> {
            // SAFETY: `layer` is a live ObjC object; never place a subclass above KVO's.
            let observed = unsafe { crate::platform::macos::kvo_observed(&layer) };
            if observed { return None; }
            let current = object_class(&layer)?;
            let (base, class) = if crate::platform::macos::has_subclass(&layer, HOOKED_PREFIX.as_bytes()) {
                (original_class(current), current)
            } else {
                (current, hooked_class(current)?)
            };
            if cache_base {
                FAST_BASE.get_or_init(|| (class, base));
            }
            log.attach_hook();
            LAYERS.lock().unwrap().push(Hooked { addr: layer.as_ptr().addr(), base, log: Arc::clone(&log) });
            if !ptr::eq(current, class) {
                // SAFETY: the subclass adds no ivars, so the instance layout is unchanged.
                unsafe { let _ = object_setClass(layer.as_ptr(), ptr::from_ref(class)); }
            }
            Some(LayerHook { layer, base, class, log })
        }
    }

    impl Drop for LayerHook {
        fn drop(&mut self) {
            // Leave a class someone else swapped in since (key-value observing) alone.
            if object_class(&self.layer).is_some_and(|cur| ptr::eq(cur, self.class)) {
                // SAFETY: restores the original class; layouts are identical.
                unsafe { let _ = object_setClass(self.layer.as_ptr(), ptr::from_ref(self.base)); }
            }
            let addr = self.layer.as_ptr().addr();
            LAYERS.lock().unwrap().retain(|h| h.addr != addr);
            self.log.detach_hook();
        }
    }

    #[cfg(test)]
    #[test]
    fn host_time_maps_onto_instants() {
        let now = crate::time::now();
        assert_eq!(instant_at(now, 100.0, 100.008), now + std::time::Duration::from_millis(8));
        assert_eq!(instant_at(now, 100.0, 99.992), now - std::time::Duration::from_millis(8));
    }
}
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn traced_record_presented_wakes_present_waiter() {
    let (lock, cv) = present_wake();
    let before = *lock.lock();
    let handle = std::thread::spawn(|| {
        let now = crate::time::now();
        assert!(!metal_log::Log::new(true, false).record_presented_with(1, 100.016, || (now, 100.0)));
    });
    let until = crate::time::now() + Duration::from_secs(2);
    let mut guard = lock.lock();
    while *guard == before {
        let Some(rem) = until.checked_duration_since(crate::time::now()).filter(|d| !d.is_zero()) else { break; };
        let (next, _) = cv.wait_timeout(guard, rem);
        guard = next;
    }
    let after = *guard;
    drop(guard);
    handle.join().unwrap();
    assert_ne!(after, before);
}
