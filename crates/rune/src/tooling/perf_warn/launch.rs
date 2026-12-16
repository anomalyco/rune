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
#[cfg(debug_assertions)]
#[inline(always)]
#[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
pub(crate) fn run_starts() {
    #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
    {
        super::warm();
        let age = process_age();
        LAUNCH.lock().unwrap().run.get_or_insert((crate::time::now(), age));
    }
}

/// Runs the app's `init`.
#[cfg(debug_assertions)]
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
#[cfg(debug_assertions)]
#[inline(always)]
#[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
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

/// Maximum lower-bound gap (in nanoseconds) between the OS process creation timestamp (set at
/// `fork()`, unchanged across `execve()`) and this executable image's pre-`main` initializer
/// timestamp before the OS start time is treated as inherited from a launcher such as `cargo run`
/// or a shell wrapper.
#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos", all(test, debug_assertions)))]
pub(super) const MAX_DIRECT_PRE_INIT_NS: u64 = 50_000_000;

/// [`MAX_DIRECT_PRE_INIT_NS`] in seconds, for Linux's floating-point `/proc/self/stat`
/// calculation.
#[cfg(any(target_os = "linux", target_os = "android", all(test, debug_assertions)))]
pub(super) const MAX_DIRECT_PRE_INIT_SECS: f64 = MAX_DIRECT_PRE_INIT_NS as f64 * 1e-9;

/// Sentinel stored in image-entry timestamp atomics before the pre-`main` initializer runs.
#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos"))]
const IMAGE_START_UNSET: u64 = u64::MAX;

#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos"))]
#[allow(unsafe_code)]
fn read_clock_ns(clock_id: libc::clockid_t) -> Option<u64> {
    let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `now` is a live, writable `libc::timespec`.
    if unsafe { libc::clock_gettime(clock_id, &raw mut now) } != 0 {
        return None;
    }
    let sec = u64::try_from(now.tv_sec).ok()?;
    let nsec = u64::try_from(now.tv_nsec).ok().filter(|&n| n < 1_000_000_000)?;
    sec.checked_mul(1_000_000_000)?.checked_add(nsec)
}

/// `CLOCK_BOOTTIME` nanosecond timestamp captured via `.init_array` when the ELF binary or
/// Android shared library loads. Freshly initialized when `execve` replaces the process image on
/// Linux or when `dlopen` loads `lib<app>.so` on Android, unlike `/proc/self/stat` field 22.
#[cfg(any(target_os = "linux", target_os = "android"))]
static IMAGE_START_BOOTTIME_NS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(IMAGE_START_UNSET);

#[cfg(any(target_os = "linux", target_os = "android"))]
pub(super) fn image_start_boottime_ns() -> Option<u64> {
    let raw = IMAGE_START_BOOTTIME_NS.load(std::sync::atomic::Ordering::Acquire);
    (raw != IMAGE_START_UNSET).then_some(raw)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
extern "C" fn record_image_start() {
    if let Some(ns) = read_clock_ns(libc::CLOCK_BOOTTIME).filter(|&ns| ns != IMAGE_START_UNSET) {
        IMAGE_START_BOOTTIME_NS.store(ns, std::sync::atomic::Ordering::Release);
    }
}

/// Run by the ELF loader when the image loads to record image entry on `CLOCK_BOOTTIME`.
// SAFETY: ELF `.init_array` holds C-ABI function pointers invoked when the ELF binary or shared
// library loads (before `main` on Linux; during `dlopen` on Android). `record_image_start` calls
// only `clock_gettime(CLOCK_BOOTTIME)` and a single atomic store, requiring no allocator, locks,
// or Rust runtime initialization.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[allow(unsafe_code)]
#[used]
#[unsafe(link_section = ".init_array")]
static RECORD_IMAGE_START: extern "C" fn() = record_image_start;

/// `CLOCK_REALTIME` nanosecond timestamp captured before `main` via `__DATA,__mod_init_func`.
/// Freshly initialized when `execve` replaces the process image, unlike `proc_bsdinfo.pbi_start_*`.
#[cfg(target_os = "macos")]
static IMAGE_START_REALTIME_NS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(IMAGE_START_UNSET);

/// `CLOCK_MONOTONIC` nanosecond timestamp captured before `main` via `__DATA,__mod_init_func`.
/// Measures elapsed time since image entry monotonically (including system sleep, immune to
/// wall-clock steps).
#[cfg(target_os = "macos")]
static IMAGE_START_MONOTONIC_NS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(IMAGE_START_UNSET);

#[cfg(target_os = "macos")]
pub(super) fn macos_image_start_ns() -> (Option<u64>, Option<u64>) {
    let rt = IMAGE_START_REALTIME_NS.load(std::sync::atomic::Ordering::Acquire);
    let mono = IMAGE_START_MONOTONIC_NS.load(std::sync::atomic::Ordering::Acquire);
    ((rt != IMAGE_START_UNSET).then_some(rt), (mono != IMAGE_START_UNSET).then_some(mono))
}

#[cfg(target_os = "macos")]
extern "C" fn record_macos_image_start() {
    if let Some(rt_ns) = read_clock_ns(libc::CLOCK_REALTIME).filter(|&ns| ns != IMAGE_START_UNSET) {
        IMAGE_START_REALTIME_NS.store(rt_ns, std::sync::atomic::Ordering::Release);
    }
    if let Some(mono_ns) = read_clock_ns(libc::CLOCK_MONOTONIC).filter(|&ns| ns != IMAGE_START_UNSET) {
        IMAGE_START_MONOTONIC_NS.store(mono_ns, std::sync::atomic::Ordering::Release);
    }
}

/// Run by dyld on the main thread before `main` to record image entry on `CLOCK_REALTIME` and
/// `CLOCK_MONOTONIC`.
// SAFETY: Mach-O `__DATA,__mod_init_func` holds C-ABI function pointers invoked by dyld on the
// main thread before `main`. `record_macos_image_start` calls only `clock_gettime` and two atomic
// stores, requiring no allocator, locks, or Rust runtime initialization.
// Never take `&RECORD_MACOS_IMAGE_START`: macOS 13+ `ld-prime` lowers `__DATA,__mod_init_func`
// into `__TEXT,__init_offsets` and zeroes the original symbol address, breaking `arm64_adrp_lo12`.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
#[used]
#[unsafe(link_section = "__DATA,__mod_init_func")]
static RECORD_MACOS_IMAGE_START: extern "C" fn() = record_macos_image_start;

/// Converts `proc_bsdinfo`'s `(pbi_start_tvsec, pbi_start_tvusec)` fields into nanoseconds since
/// `UNIX_EPOCH`, rejecting out-of-range microsecond values (`>= 1_000_000`) or overflow.
#[cfg(any(target_os = "macos", all(test, debug_assertions)))]
pub(super) fn macos_proc_start_ns(tvsec: u64, tvusec: u64) -> Option<u64> {
    if tvusec >= 1_000_000 {
        return None;
    }
    tvsec.checked_mul(1_000_000_000)?.checked_add(tvusec * 1_000)
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub(super) fn macos_current_proc_start_ns() -> Option<u64> {
    // SAFETY: `libc::proc_bsdinfo` is a plain C struct for which all zeroes is valid.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: `info` is a live, writable `proc_bsdinfo` of `size` bytes; `getpid` has no preconditions.
    let got = unsafe { libc::proc_pidinfo(libc::getpid(), libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
    (got == size)
        .then(|| macos_proc_start_ns(info.pbi_start_tvsec, info.pbi_start_tvusec))
        .flatten()
}

/// Combines macOS's `proc_bsdinfo` start timestamp (`proc_start_realtime_ns`, set at `fork()` and
/// unchanged across `execve()`) with the `__DATA,__mod_init_func` image-entry timestamps
/// (`image_start_realtime_ns`, `image_start_monotonic_ns`).
///
/// Direct launches reach `__mod_init_func` within `MAX_DIRECT_PRE_INIT_NS` (50 ms) and add the
/// measured pre-initializer loader time (`image_start_realtime_ns - proc_start_realtime_ns`) to
/// the monotonic elapsed time since `__mod_init_func`, preserving full launch timing while staying
/// immune to wall-clock steps after image entry. When the gap from `proc_start_realtime_ns` to
/// `image_start_realtime_ns` is at least `MAX_DIRECT_PRE_INIT_NS` (such as `sh -c 'sleep 2; exec
/// ./app'` or `cargo run` compiling before `execvp`), returns elapsed time since image entry
/// instead.
#[cfg(any(target_os = "macos", all(test, debug_assertions)))]
pub(super) fn macos_process_age(
    proc_start_realtime_ns: Option<u64>,
    now_realtime_ns: Option<u64>,
    now_monotonic_ns: Option<u64>,
    image_start_realtime_ns: Option<u64>,
    image_start_monotonic_ns: Option<u64>,
) -> Option<std::time::Duration> {
    use std::time::Duration;
    let image_age_mono = now_monotonic_ns
        .zip(image_start_monotonic_ns)
        .map(|(now, start)| Duration::from_nanos(now.saturating_sub(start)));
    let image_age_rt = now_realtime_ns
        .zip(image_start_realtime_ns)
        .map(|(now, start)| Duration::from_nanos(now.saturating_sub(start)));
    let image_age = image_age_mono.or(image_age_rt);

    let Some(proc_start) = proc_start_realtime_ns else {
        return image_age;
    };

    match (image_start_realtime_ns, image_age_mono) {
        (Some(img_rt), Some(mono_age)) => {
            let pre_init_ns = img_rt.saturating_sub(proc_start);
            if pre_init_ns >= MAX_DIRECT_PRE_INIT_NS {
                return Some(mono_age);
            }
            return Some(Duration::from_nanos(pre_init_ns).saturating_add(mono_age));
        }
        // Realtime capture failed in the initializer, so we cannot verify that `proc_start`
        // came from a direct launch; prefer monotonic image age over inherited `p_starttime`
        // so pre-`exec` launcher time is never re-introduced.
        (None, Some(mono_age)) => return Some(mono_age),
        (Some(img_rt), None) => {
            let pre_init_ns = img_rt.saturating_sub(proc_start);
            if pre_init_ns >= MAX_DIRECT_PRE_INIT_NS {
                return image_age_rt;
            }
        }
        (None, None) => {}
    }

    now_realtime_ns
        .and_then(|now| now.checked_sub(proc_start))
        .map(Duration::from_nanos)
        .or(image_age)
}

/// Extracts field 22 (`starttime`, in clock ticks since boot) from `/proc/self/stat`.
/// Fields after the command's closing parenthesis start at field 3.
#[cfg(any(target_os = "linux", target_os = "android", all(test, debug_assertions)))]
pub(super) fn parse_linux_stat_start_ticks(stat: &str) -> Option<f64> {
    stat[stat.rfind(')')? + 1..].split_whitespace().nth(19)?.parse().ok()
}

/// Combines Linux and Android `/proc/self/stat` + `schedstat` + `status` estimates with the
/// `.init_array` `CLOCK_BOOTTIME` timestamp (`image_start_ns`).
///
/// When `check_pre_init_cutoff` is `true` (desktop Linux), direct launches reach `.init_array`
/// well within `MAX_DIRECT_PRE_INIT_SECS` and keep the sub-millisecond `/proc` estimate
/// (including kernel/loader time before `.init_array`); if the lower-bound gap from `starttime`
/// to `image_start_ns` is at least `MAX_DIRECT_PRE_INIT_SECS` (as when `cargo run` compiles and
/// `execvp`s the binary in place), returns exact elapsed time since `image_start_ns` instead.
///
/// When `check_pre_init_cutoff` is `false` (Android), `/proc/self/stat` is preserved across the
/// normal 80–350 ms Zygote/ART startup window before `System.loadLibrary` (`dlopen`) runs
/// `.init_array`, falling back to elapsed time since `image_start_ns` only when `/proc/self/stat`
/// is unavailable or invalid.
#[cfg(any(target_os = "linux", target_os = "android", all(test, debug_assertions)))]
pub(super) fn linux_process_age_with_cutoff(
    stat: Option<(f64, f64)>,
    ran_secs: Option<f64>,
    never_blocked: bool,
    now_ns: u64,
    image_start_ns: Option<u64>,
    check_pre_init_cutoff: bool,
) -> Option<std::time::Duration> {
    use std::time::Duration;
    let image_age = image_start_ns.map(|start| Duration::from_nanos(now_ns.saturating_sub(start)));
    let Some((start_ticks, ticks_per_sec)) = stat.filter(|&(start, ticks)| {
        start.is_finite() && start >= 0.0 && ticks.is_finite() && ticks > 0.0
    }) else {
        return image_age;
    };
    let tick_end_secs = (start_ticks + 1.0) / ticks_per_sec;
    if let Some(start_ns) = image_start_ns.filter(|_| check_pre_init_cutoff) {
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

/// Desktop Linux wrapper enforcing the `MAX_DIRECT_PRE_INIT_SECS` `execve` cutoff.
#[cfg(all(test, debug_assertions))]
pub(super) fn linux_process_age(
    stat: Option<(f64, f64)>,
    ran_secs: Option<f64>,
    never_blocked: bool,
    now_ns: u64,
    image_start_ns: Option<u64>,
) -> Option<std::time::Duration> {
    linux_process_age_with_cutoff(stat, ran_secs, never_blocked, now_ns, image_start_ns, true)
}

/// How long this process has run, from the system's record of its start: with [marks](crate::marks),
/// what places a launch's steps from the process's start, the time before `main` included. On
/// Linux and macOS, if the process was replaced in place by `execve` after its launcher ran for at
/// least 50 ms (such as `cargo run` compiling first or a shell wrapper before `exec`), counts from
/// when this executable image loaded before `main` instead of the inherited `fork()` time. On
/// Android, counts from `/proc/self/stat` across Zygote/ART startup, falling back to when the
/// native shared library loaded if `/proc/self/stat` is unavailable. In a browser, how long the
/// page has existed, from the start of its navigation: the time spent fetching and compiling the
/// module included.
pub fn process_age() -> Option<std::time::Duration> {
    #[cfg(target_arch = "wasm32")]
    return crate::time::page_age();
    #[cfg(not(target_arch = "wasm32"))]
    system_process_age()
}

#[cfg(not(target_arch = "wasm32"))]
#[allow(unsafe_code)]
fn system_process_age() -> Option<std::time::Duration> {
    #[cfg(windows)]
    use std::time::Duration;
    #[cfg(target_os = "macos")]
    {
        let proc_start_rt = macos_current_proc_start_ns();
        let (img_rt, img_mono) = macos_image_start_ns();
        let now_mono = read_clock_ns(libc::CLOCK_MONOTONIC);
        let now_rt = if img_mono.is_some() && now_mono.is_some() {
            None
        } else {
            read_clock_ns(libc::CLOCK_REALTIME)
        };
        macos_process_age(proc_start_rt, now_rt, now_mono, img_rt, img_mono)
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        // Field 22 of /proc/self/stat is the start in clock ticks since boot (10 ms on most
        // systems), set at `fork()` and unchanged across `execve()`. The main thread's time on a
        // CPU and waiting for one (/proc/self/schedstat, in ns; zeros where the kernel keeps no
        // such stats) is at most the age, and is the age while the thread has never blocked
        // (no voluntary context switch), as before `main`; otherwise the age is taken as the
        // middle of what is left of the tick. Both are read before the clock, so neither runs
        // past it.
        //
        // On Android, `lib<app>.so` is loaded via `System.loadLibrary` (`dlopen`) 80–350 ms after
        // Zygote forks the process, so only desktop Linux applies the 50 ms `execve` cutoff;
        // Android keeps `/proc/self/stat` and falls back to `.init_array` `CLOCK_BOOTTIME` only
        // when `/proc/self/stat` is unavailable.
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
        let now_ns = read_clock_ns(libc::CLOCK_BOOTTIME)?;
        linux_process_age_with_cutoff(
            start.map(|s| (s, ticks)),
            ran,
            never_blocked,
            now_ns,
            image_start_boottime_ns(),
            cfg!(target_os = "linux"),
        )
    }
    #[cfg(windows)]
    {
        use rune_win32::Win32::{Foundation::FILETIME, System::Threading::{GetCurrentProcess, GetProcessTimes}};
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
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "android", windows)))]
    { None }
}
