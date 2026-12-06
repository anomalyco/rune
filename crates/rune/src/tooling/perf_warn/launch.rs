//! How long launch took to put the first frame up, split into the app's parts (`main` before
//! `run`, `init` and the first view build) and Rune's (window, GPU and drawing). Warns once
//! when the app's parts pass 100 ms: they are what `on_ready` can take off the first frame.
//! Rune's own time doesn't count toward it, so a debug build's slow GPU setup stays quiet.

#[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
use std::{sync::Mutex, time::{Duration, Instant}};

/// The app's share of the first frame, in ms, before it warns.
#[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
const APP_MS: f64 = 100.0;

#[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
#[derive(Default)]
struct Launch {
    /// When `run` started, and how long the process had run by then.
    run: Option<(Instant, Option<Duration>)>,
    init: Option<Duration>,
    view: Option<Duration>,
    done: bool,
}

#[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
static LAUNCH: Mutex<Launch> = Mutex::new(Launch { run: None, init: None, view: None, done: false });

/// `App::run` starts a window.
#[inline(always)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn run_starts() {
    #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
    {
        super::warm();
        let age = process_age();
        LAUNCH.lock().unwrap().run.get_or_insert((crate::time::now(), age));
    }
}

/// Runs the app's `init`.
#[inline(always)]
pub(crate) fn init<T>(f: impl FnOnce() -> T) -> T {
    #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
    let start = crate::time::now();
    let out = super::timed("init", f);
    #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
    {
        let mut launch = LAUNCH.lock().unwrap();
        if launch.run.is_some() && launch.init.is_none() { launch.init = Some(start.elapsed()); }
    }
    out
}

/// Times a commit while it lives; the first after `run` starts is the first view build.
pub(crate) struct FirstView {
    #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
    start: Option<Instant>,
}

impl FirstView {
    #[inline(always)]
    #[cfg_attr(not(all(debug_assertions, not(target_arch = "wasm32"))), allow(unused_variables))]
    pub(crate) fn start(first: bool) -> Self {
        FirstView {
            #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
            start: first.then(crate::time::now),
        }
    }
}

#[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
impl Drop for FirstView {
    fn drop(&mut self) {
        let Some(start) = self.start else { return };
        let mut launch = LAUNCH.lock().unwrap();
        if launch.run.is_some() && launch.view.is_none() { launch.view = Some(start.elapsed()); }
    }
}

/// The first window's first frame is ready.
#[inline(always)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn first_frame() {
    #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
    {
        let mut launch = LAUNCH.lock().unwrap();
        let Some((run, age)) = launch.run.filter(|_| !launch.done) else { return };
        launch.done = true;
        let ms = |d: Option<Duration>| d.map_or(0.0, |d| d.as_secs_f64() * 1000.0);
        let (setup, init, view) = (ms(age), ms(launch.init), ms(launch.view));
        let total = setup + ms(Some(run.elapsed()));
        drop(launch);
        if let Some(message) = report(setup, init, view, total) { super::warn_once("first frame".into(), || message); }
    }
}

/// The warning for a first frame `total` ms after the process started, `setup` ms of it in
/// `main` before `run`, `init` in `init` and `view` in the first view build; none while the
/// app's parts stay under `APP_MS`.
#[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
pub(crate) fn report(setup: f64, init: f64, view: f64, total: f64) -> Option<String> {
    if setup + init + view <= APP_MS { return None }
    let rune = (total - setup - init - view).max(0.0);
    let parts = [(setup, "setup in `main` before `run`"), (init, "`init`"), (view, "the first `view`")];
    let slowest = parts.iter().max_by(|a, b| a.0.total_cmp(&b.0)).map_or("", |p| p.1);
    Some(format!(
        "first frame took {total:.0} ms (setup {setup:.0} ms, init {init:.0} ms, first view {view:.0} ms, window and \
         GPU {rune:.0} ms); the slowest is {slowest}: start slow work from `on_ready`"
    ))
}

/// Maximum lower-bound gap (in seconds) between Linux `/proc/self/stat` `starttime` (set at
/// `fork()`, unchanged across `execve()`) and this executable image's `.init_array` timestamp
/// before `starttime` is treated as inherited from a launcher such as `cargo run`.
#[cfg(any(target_os = "linux", all(test, debug_assertions)))]
pub(super) const MAX_DIRECT_PRE_INIT_SECS: f64 = 0.05;

/// Sentinel stored in `IMAGE_START_BOOTTIME_NS` before `.init_array` runs.
#[cfg(target_os = "linux")]
const IMAGE_START_UNSET: u64 = u64::MAX;

/// `CLOCK_BOOTTIME` nanosecond timestamp captured before `main` via `.init_array`. Freshly
/// initialized when `execve` replaces the process image, unlike `/proc/self/stat` field 22.
#[cfg(target_os = "linux")]
static IMAGE_START_BOOTTIME_NS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(IMAGE_START_UNSET);

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn read_boottime_ns() -> Option<u64> {
    let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `now` is a live, writable `libc::timespec`.
    if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &raw mut now) } != 0 {
        return None;
    }
    let sec = u64::try_from(now.tv_sec).ok()?;
    let nsec = u64::try_from(now.tv_nsec).ok().filter(|&n| n < 1_000_000_000)?;
    sec.checked_mul(1_000_000_000)?.checked_add(nsec)
}

#[cfg(target_os = "linux")]
pub(super) fn image_start_boottime_ns() -> Option<u64> {
    let raw = IMAGE_START_BOOTTIME_NS.load(std::sync::atomic::Ordering::Acquire);
    (raw != IMAGE_START_UNSET).then_some(raw)
}

#[cfg(target_os = "linux")]
extern "C" fn record_image_start() {
    if let Some(ns) = read_boottime_ns().filter(|&ns| ns != IMAGE_START_UNSET) {
        IMAGE_START_BOOTTIME_NS.store(ns, std::sync::atomic::Ordering::Release);
    }
}

/// Run by the ELF loader on the main thread before `main` to record image entry on
/// `CLOCK_BOOTTIME`.
// SAFETY: ELF `.init_array` holds C-ABI function pointers invoked before `main`.
// `record_image_start` calls only `clock_gettime(CLOCK_BOOTTIME)` and a single atomic store,
// requiring no allocator, locks, or Rust runtime initialization.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
#[used]
#[unsafe(link_section = ".init_array")]
static RECORD_IMAGE_START: extern "C" fn() = record_image_start;

/// Extracts field 22 (`starttime`, in clock ticks since boot) from `/proc/self/stat`.
/// Fields after the command's closing parenthesis start at field 3.
#[cfg(any(target_os = "linux", all(test, debug_assertions)))]
pub(super) fn parse_linux_stat_start_ticks(stat: &str) -> Option<f64> {
    stat[stat.rfind(')')? + 1..].split_whitespace().nth(19)?.parse().ok()
}

/// Combines Linux's `/proc/self/stat` + `schedstat` + `status` estimate with the `.init_array`
/// `CLOCK_BOOTTIME` timestamp (`image_start_ns`).
///
/// Direct launches reach `.init_array` well within `MAX_DIRECT_PRE_INIT_SECS` and keep the
/// sub-millisecond `/proc` estimate (including kernel/loader time before `.init_array`). When the
/// lower-bound gap from `starttime` to `image_start_ns` is at least `MAX_DIRECT_PRE_INIT_SECS`
/// (as when `cargo run` compiles and `execvp`s the binary in place), returns exact elapsed time
/// since `image_start_ns` instead.
#[cfg(any(target_os = "linux", all(test, debug_assertions)))]
pub(super) fn linux_process_age(
    stat: Option<(f64, f64)>,
    ran_secs: Option<f64>,
    never_blocked: bool,
    now_ns: u64,
    image_start_ns: Option<u64>,
) -> Option<std::time::Duration> {
    use std::time::Duration;
    let image_age = image_start_ns.map(|start| Duration::from_nanos(now_ns.saturating_sub(start)));
    let Some((start_ticks, ticks_per_sec)) = stat.filter(|&(start, ticks)| {
        start.is_finite() && start >= 0.0 && ticks.is_finite() && ticks > 0.0
    }) else {
        return image_age;
    };
    let tick_end_secs = (start_ticks + 1.0) / ticks_per_sec;
    if let Some(start_ns) = image_start_ns {
        let image_start_secs = start_ns as f64 * 1e-9;
        let pre_init_earliest = (image_start_secs - tick_end_secs).max(0.0);
        if pre_init_earliest >= MAX_DIRECT_PRE_INIT_SECS {
            return image_age;
        }
    }
    let now_secs = now_ns as f64 * 1e-9;
    let latest = (now_secs - start_ticks / ticks_per_sec).max(0.0);
    let earliest = (now_secs - tick_end_secs).clamp(0.0, latest);
    let ran = ran_secs.filter(|r| r.is_finite() && *r > 0.0);
    let age = match ran {
        Some(ran) if never_blocked => ran.clamp(earliest, latest),
        Some(ran) => (ran.clamp(earliest, latest) + latest) / 2.0,
        None => (earliest + latest) / 2.0,
    };
    age.is_finite().then(|| Duration::from_secs_f64(age))
}

/// How long this process has run, from the system's record of its start: with [marks](crate::marks),
/// what places a launch's steps from the process's start, the time before `main` included. On
/// Linux, if the process was replaced in place by `execve` after its launcher ran for at least
/// 50 ms (such as `cargo run` compiling first), counts from when this executable image loaded
/// before `main` instead of the inherited `fork()` time. In a browser, how long the page has
/// existed, from the start of its navigation: the time spent fetching and compiling the module
/// included.
pub fn process_age() -> Option<std::time::Duration> {
    #[cfg(target_arch = "wasm32")]
    return crate::time::page_age();
    #[cfg(not(target_arch = "wasm32"))]
    system_process_age()
}

#[cfg(not(target_arch = "wasm32"))]
#[allow(unsafe_code)]
fn system_process_age() -> Option<std::time::Duration> {
    #[cfg(any(target_os = "macos", windows))]
    use std::time::Duration;
    #[cfg(target_os = "macos")]
    {
        // SAFETY: `libc::proc_bsdinfo` is a plain C struct for which all zeroes is valid.
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        // SAFETY: `info` is a live, writable `proc_bsdinfo` of `size` bytes; `getpid` has no preconditions.
        let got = unsafe { libc::proc_pidinfo(libc::getpid(), libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
        if got != size { return None }
        let start = std::time::UNIX_EPOCH + Duration::new(info.pbi_start_tvsec, info.pbi_start_tvusec as u32 * 1000);
        crate::time::system_now().duration_since(start).ok()
    }
    #[cfg(target_os = "linux")]
    {
        // Field 22 of /proc/self/stat is the start in clock ticks since boot (10 ms on most
        // systems), set at `fork()` and unchanged across `execve()`. The main thread's time on a
        // CPU and waiting for one (/proc/self/schedstat, in ns; zeros where the kernel keeps no
        // such stats) is at most the age, and is the age while the thread has never blocked
        // (no voluntary context switch), as before `main`; otherwise the age is taken as the
        // middle of what is left of the tick. Both are read before the clock, so neither runs
        // past it.
        let start = std::fs::read_to_string("/proc/self/stat")
            .ok()
            .and_then(|stat| parse_linux_stat_start_ticks(&stat));
        let ran = std::fs::read_to_string("/proc/self/schedstat").ok().and_then(|s| {
            let mut ns = s.split_whitespace().map(|v| v.parse::<f64>().ok());
            Some((ns.next()?? + ns.next()??) * 1e-9).filter(|ran| *ran > 0.0)
        });
        let never_blocked = std::fs::read_to_string("/proc/self/status").ok().is_some_and(|s| {
            s.lines().any(|l| l.strip_prefix("voluntary_ctxt_switches:").is_some_and(|n| n.trim() == "0"))
        });
        // SAFETY: sysconf reads a configuration value and takes no pointers.
        let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
        let now_ns = read_boottime_ns()?;
        linux_process_age(start.map(|s| (s, ticks)), ran, never_blocked, now_ns, image_start_boottime_ns())
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::{Foundation::FILETIME, System::Threading::{GetCurrentProcess, GetProcessTimes}};
        let mut created = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut exited, mut kernel, mut user) = (created, created, created);
        // SAFETY: the current-process pseudo-handle is valid and all four outputs are live,
        // writable FILETIMEs. The pseudo-handle is borrowed, not closed.
        if unsafe { GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user) } == 0 { return None }
        // FILETIME counts 100 ns ticks from 1601.
        let ticks = ((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime)).checked_sub(116_444_736_000_000_000)?;
        let start = std::time::UNIX_EPOCH + Duration::from_nanos(ticks * 100);
        crate::time::system_now().duration_since(start).ok()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    { None }
}
