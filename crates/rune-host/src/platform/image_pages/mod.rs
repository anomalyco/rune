//! Cold-start image-page prefetcher: asks the OS for the executable's own code and constants
//! before launch faults on them one by one, then snapshots the pages actually used up to the
//! first presented frame into `<cache_dir>/launch-pages.bin` (`RLP2`).
//!
//! Shared codec, run-list algebra, probe sampler, first-frame gate, and explicit worker state
//! machine live here with zero `unsafe`; OS-specific image discovery, prefetch, optional touch,
//! thread priority, and working-set queries live in `win` (Windows), `linux` (Linux), and `macos`
//! (macOS).
//!
//! Environment controls (`RUNE_IMAGE_PAGES*`, falling back to `OPENCODE_RUNE_IMAGE_PAGES*`):
//! - `RUNE_IMAGE_PAGES=off`: disables prefetch and capture.
//! - `RUNE_IMAGE_PAGES=all`: asks for all readable code/constants sections unconditionally.
//! - `RUNE_IMAGE_PAGES=listed`: asks for the stored `RLP2` list unconditionally without probing.

#[cfg(target_os = "linux")]
#[doc(hidden)] pub mod linux;
#[cfg(target_os = "macos")]
#[doc(hidden)] pub mod macos;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub mod win;

#[cfg(target_os = "linux")]
use linux as os;
#[cfg(target_os = "macos")]
use macos as os;
#[cfg(target_os = "windows")]
use win as os;

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
use std::io::Read;
use std::path::Path;
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test, feature = "test-hooks"))]
use std::path::PathBuf;
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
use std::sync::{Condvar, Mutex};
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
use std::time::Duration;

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test, feature = "test-hooks"))]
/// List file magic (`RLP2`: exact contiguous runs, bounded first-frame snapshot).
#[doc(hidden)] pub const MAGIC: u32 = u32::from_le_bytes(*b"RLP2");
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test, feature = "test-hooks"))]
/// Hard cap on stored warm-launch prefetch pages (24 MiB = 6,144 4 KiB pages).
const MAX_LIST_BYTES: usize = 24 * 1024 * 1024;
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
/// How many of a list's pages are sampled to detect eviction, minimum slow-read latency, and how
/// many slow samples conclude the image is cold on disk.
const SAMPLES: u32 = 16;
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
const AWAY: Duration = Duration::from_micros(25);
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
const AWAY_SAMPLES: u32 = 2;
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
/// Longest the worker waits for [`first_frame`] before exiting without writing a snapshot.
const WAIT_MAX: Duration = Duration::from_secs(60);
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test, feature = "test-hooks"))]
/// Minimum symmetric difference (1 MiB) required before rewriting `launch-pages.bin`.
const WORTH_WRITING_BYTES: usize = 1024 * 1024;

/// Reads `primary`, falling back to `legacy` if `primary` is unset.
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test, feature = "test-hooks"))]
fn env_with_fallback(primary: &str, legacy: &str) -> Option<std::ffi::OsString> {
    rune_core::env::var_os(primary).or_else(|| rune_core::env::var_os(legacy))
}

/// Runs of pages, as `(first page from the image's base, page count)`, in address order.
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test, feature = "test-hooks"))]
#[doc(hidden)] pub type Runs = Vec<(u32, u32)>;

/// Explicit state of the first-frame notification gate.
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
#[derive(Clone, Copy, PartialEq, Eq)]
enum GateState {
    Waiting,
    Presented,
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
static FIRST_FRAME_PRESENTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
static FIRST_FRAME: (Mutex<GateState>, Condvar) = (Mutex::new(GateState::Waiting), Condvar::new());

/// Signals that the first visible window presented Frame 1, releasing the `image-pages` worker
/// to capture the resident working set. Idempotent and lock-free after Frame 1; no-op on
/// mobile/web targets.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn first_frame() {
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    {
        if FIRST_FRAME_PRESENTED.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let mut state = FIRST_FRAME
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *state == GateState::Presented {
            FIRST_FRAME_PRESENTED.store(true, std::sync::atomic::Ordering::Release);
            return;
        }
        *state = GateState::Presented;
        FIRST_FRAME_PRESENTED.store(true, std::sync::atomic::Ordering::Release);
        FIRST_FRAME.1.notify_all();
    }
}

#[cfg(all(
    any(test, feature = "test-hooks"),
    any(target_os = "macos", target_os = "windows", target_os = "linux")
))]
#[doc(hidden)] pub fn is_first_frame_presented() -> bool {
    FIRST_FRAME_PRESENTED.load(std::sync::atomic::Ordering::Acquire)
}

/// Starts the background image-page prefetcher at the top of `main`.
///
/// When `cache_dir` is `Some`, reads and updates `<cache_dir>/launch-pages.bin` (`RLP2`) after
/// the first visible frame presents; when `None`, performs cold-start prefetch without saving.
#[doc(hidden)] pub fn ask(cache_dir: Option<&Path>) {
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    {
        let mode = match env_with_fallback("RUNE_IMAGE_PAGES", "OPENCODE_RUNE_IMAGE_PAGES")
            .as_deref()
            .and_then(std::ffi::OsStr::to_str)
        {
            Some("off") => return,
            Some("all") => Mode::All,
            Some("listed") => Mode::Listed,
            _ => {
                #[cfg(any(target_os = "macos", target_os = "linux"))]
                if rune_core::handoff::is_update_warmed() {
                    Mode::WarmedCaptureOnly
                } else {
                    Mode::Auto
                }
                #[cfg(target_os = "windows")]
                {
                    Mode::Auto
                }
            }
        };
        let config = os::Config::from_env();
        let path = cache_dir.map(|dir| dir.join("launch-pages.bin"));
        // macOS: discover the main Mach-O image and bundle-local dylibs synchronously while
        // single-threaded so dyld image tables are never walked concurrently with startup.
        #[cfg(target_os = "macos")]
        let Some(image) = os::image() else { return };
        std::thread::Builder::new()
            .name("image-pages".into())
            .spawn(move || {
                #[cfg(not(target_os = "macos"))]
                let Some(image) = os::image() else { return };
                run(mode, config, image, path);
            })
            .ok();
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    let _ = cache_dir;
}

/// Windows update-helper prewarm: prefetches the full `.text`/`.rdata` of the current image into
/// the OS standby list on a background thread (zero RSS cost). No-op on non-Windows targets.
#[doc(hidden)] pub fn warm() {
    #[cfg(target_os = "windows")]
    win::warm();
}

/// The loaded executable image descriptor used by the codec, sampler, and OS adapters.
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test, feature = "test-hooks"))]
#[doc(hidden)] pub struct Image {
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    #[doc(hidden)] pub base: os::ImageBase,
    #[doc(hidden)] pub page: usize,
    #[doc(hidden)] pub stamp: u32,
    #[doc(hidden)] pub size: u32,
    #[doc(hidden)] pub pages: u32,
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    #[doc(hidden)] pub exec: Runs,
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub text: Runs,
    #[doc(hidden)] pub sections: Runs,
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub extra_layers: Vec<macos::ExtraImage>,
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test, feature = "test-hooks"))]
impl Image {
    #[doc(hidden)] pub fn max_list_pages(&self) -> u32 {
        (MAX_LIST_BYTES / self.page).max(1) as u32
    }

    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    fn max_list_file_bytes(&self) -> usize {
        16 + self.max_list_pages() as usize * 8
    }

    fn worth_writing_pages(&self) -> u32 {
        (WORTH_WRITING_BYTES / self.page).max(1) as u32
    }
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test, feature = "test-hooks"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Mode {
    /// Stored list (`<= MAX_LIST_BYTES`) else cold sections, only when disk-residency probe says away.
    Auto,
    /// Full readable code/constants unconditionally (benchmark arm).
    All,
    /// Stored list unconditionally without probing (benchmark arm).
    Listed,
    /// Update handoff already warmed the binary in the page cache: skip probing and prefetch,
    /// going straight to `WaitingFirstFrame` so Frame 1 is still snapshotted for future launches.
    #[cfg(any(target_os = "macos", target_os = "linux", test, feature = "test-hooks"))]
    WarmedCaptureOnly,
}

/// Explicit lifecycle state of the `image-pages` worker thread.
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test, feature = "test-hooks"))]
#[derive(Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum State {
    Init {
        mode: Mode,
        listed: Option<Runs>,
    },
    Probing {
        mode: Mode,
        listed: Option<Runs>,
        wanted: Runs,
    },
    Prefetching {
        mode: Mode,
        listed: Option<Runs>,
        sampled: Vec<u32>,
    },
    Touching {
        listed: Option<Runs>,
        sampled: Vec<u32>,
    },
    WaitingFirstFrame {
        listed: Option<Runs>,
        sampled: Vec<u32>,
    },
    Capturing {
        listed: Option<Runs>,
        sampled: Vec<u32>,
    },
    Done,
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test, feature = "test-hooks"))]
#[derive(Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Event {
    Started,
    Probed { away: bool, sampled: Vec<u32> },
    Prefetched,
    Touched,
    FirstFrame { presented: bool },
    Captured { used: Option<Runs> },
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test, feature = "test-hooks"))]
#[derive(Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Effect {
    Probe { runs: Runs, samples: u32, slow: u32 },
    Prefetch { runs: Runs },
    Touch { runs: Runs },
    LowerPriority,
    WaitFirstFrame,
    Capture,
    Write { runs: Runs },
    Mark(&'static str),
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test, feature = "test-hooks"))]
fn finish_prefetch(
    mode: Mode,
    listed: Option<Runs>,
    sampled: Vec<u32>,
    can_touch: bool,
    can_save: bool,
) -> (State, Vec<Effect>) {
    if can_touch
        && mode != Mode::All
        && let Some(runs) = listed.as_ref().filter(|r| !r.is_empty())
    {
        let touch_runs = runs.clone();
        return (
            State::Touching { listed, sampled },
            vec![
                Effect::Touch { runs: touch_runs },
                Effect::Mark("image.pages.touched"),
            ],
        );
    }
    wait_or_done(listed, sampled, can_save)
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test, feature = "test-hooks"))]
fn wait_or_done(listed: Option<Runs>, sampled: Vec<u32>, can_save: bool) -> (State, Vec<Effect>) {
    if !can_save {
        return (State::Done, Vec::new());
    }
    (
        State::WaitingFirstFrame { listed, sampled },
        vec![Effect::LowerPriority, Effect::WaitFirstFrame],
    )
}

/// Pure transition function for the `image-pages` worker state machine.
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn step(
    state: &mut State,
    event: Event,
    image: &Image,
    cold_runs: impl FnOnce(&Image) -> Runs,
    probe_params: impl FnOnce(bool) -> (u32, u32),
    can_touch: bool,
    can_save: bool,
) -> Vec<Effect> {
    match (std::mem::replace(state, State::Done), event) {
        (State::Init { mode, listed }, Event::Started) => {
            let wanted = match (&listed, mode) {
                #[cfg(any(target_os = "macos", target_os = "linux", test, feature = "test-hooks"))]
                (_, Mode::WarmedCaptureOnly) => {
                    let (next, mut effects) = wait_or_done(listed, Vec::new(), can_save);
                    *state = next;
                    effects.insert(0, Effect::Mark("image.pages.update_warmed"));
                    return effects;
                }
                (Some(runs), Mode::Auto | Mode::Listed) => Some(runs.clone()),
                (None, Mode::Listed) => None,
                (_, Mode::All) => Some(image.sections.clone()),
                (None, Mode::Auto) => Some(cold_runs(image)),
            };
            match wanted.filter(|r| !r.is_empty()) {
                Some(runs) if mode == Mode::Auto => {
                    let (samples, slow) = probe_params(listed.is_some());
                    *state = State::Probing {
                        mode,
                        listed,
                        wanted: runs.clone(),
                    };
                    vec![Effect::Probe {
                        runs,
                        samples,
                        slow,
                    }]
                }
                Some(runs) => {
                    *state = State::Prefetching {
                        mode,
                        listed,
                        sampled: Vec::new(),
                    };
                    vec![Effect::Prefetch { runs }, Effect::Mark("image.pages.asked")]
                }
                None => {
                    let (next, effects) = wait_or_done(listed, Vec::new(), can_save);
                    *state = next;
                    effects
                }
            }
        }
        (
            State::Probing {
                mode,
                listed,
                wanted,
            },
            Event::Probed { away, sampled },
        ) => {
            if away {
                *state = State::Prefetching {
                    mode,
                    listed,
                    sampled,
                };
                vec![
                    Effect::Prefetch { runs: wanted },
                    Effect::Mark("image.pages.asked"),
                ]
            } else {
                let (next, mut effects) =
                    finish_prefetch(mode, listed, sampled, can_touch, can_save);
                *state = next;
                effects.insert(0, Effect::Mark("image.pages.present"));
                effects
            }
        }
        (
            State::Prefetching {
                mode,
                listed,
                sampled,
            },
            Event::Prefetched,
        ) => {
            let (next, effects) = finish_prefetch(mode, listed, sampled, can_touch, can_save);
            *state = next;
            effects
        }
        (State::Touching { listed, sampled }, Event::Touched) => {
            let (next, effects) = wait_or_done(listed, sampled, can_save);
            *state = next;
            effects
        }
        (State::WaitingFirstFrame { listed, sampled }, Event::FirstFrame { presented: true }) => {
            *state = State::Capturing { listed, sampled };
            vec![Effect::Capture]
        }
        (State::WaitingFirstFrame { .. }, Event::FirstFrame { presented: false }) => Vec::new(),
        (
            State::Capturing {
                listed,
                mut sampled,
            },
            Event::Captured { used: Some(raw) },
        ) => {
            let mut used = join(raw, 0);
            if listed.is_none() && !sampled.is_empty() {
                strip_isolated_samples(&mut used, &mut sampled);
            }
            let fresh = cap_runs(used, image.max_list_pages());
            if fresh.is_empty() {
                return Vec::new();
            }
            let write = match &listed {
                None => true,
                Some(known) => diff_pages(known, &fresh) >= image.worth_writing_pages(),
            };
            if write {
                vec![
                    Effect::Write { runs: fresh },
                    Effect::Mark("image.pages.listed"),
                ]
            } else {
                Vec::new()
            }
        }
        _ => Vec::new(),
    }
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
#[doc(hidden)] pub fn run(mode: Mode, config: os::Config, image: Image, path: Option<PathBuf>) {
    let listed = path.as_deref().and_then(|p| read_list(p, &image));
    let can_touch = config.can_touch();
    let can_save = path.is_some();
    let mut state = State::Init { mode, listed };
    let mut pending = Some(Event::Started);
    while let Some(event) = pending.take() {
        for effect in step(
            &mut state,
            event,
            &image,
            os::cold_runs,
            os::probe_params,
            can_touch,
            can_save,
        ) {
            match effect {
                Effect::Probe {
                    runs,
                    samples,
                    slow,
                } => {
                    let (is_away, sampled) = away(&image, &runs, samples, slow);
                    pending = Some(Event::Probed {
                        away: is_away,
                        sampled,
                    });
                }
                Effect::Prefetch { runs } => {
                    os::prefetch(&image, &runs, &config);
                    pending = Some(Event::Prefetched);
                }
                Effect::Touch { runs } => {
                    os::touch(&image, &runs, &config);
                    pending = Some(Event::Touched);
                }
                Effect::LowerPriority => os::lower_priority(),
                Effect::WaitFirstFrame => {
                    pending = Some(Event::FirstFrame {
                        presented: wait_first_frame(),
                    });
                }
                Effect::Capture => {
                    pending = Some(Event::Captured {
                        used: os::held(&image),
                    });
                }
                Effect::Write { runs } => {
                    if let Some(p) = &path {
                        write_list(p, &runs, &image);
                    }
                }
                Effect::Mark(name) => crate::marks::mark(name),
            }
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
fn wait_first_frame() -> bool {
    let deadline = crate::time::now() + WAIT_MAX;
    let mut state = FIRST_FRAME
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    while *state == GateState::Waiting {
        let Some(left) = deadline.checked_duration_since(crate::time::now()) else {
            return false;
        };
        let (next, res) = FIRST_FRAME
            .1
            .wait_timeout(state, left)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state = next;
        if res.timed_out() {
            return *state == GateState::Presented;
        }
    }
    true
}

/// Reads and decodes `launch-pages.bin`, rejecting oversized files before allocating.
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
fn read_list(path: &Path, image: &Image) -> Option<Runs> {
    let max_bytes = image.max_list_file_bytes();
    let file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len < 16 || len > max_bytes as u64 {
        return None;
    }
    let mut bytes = Vec::with_capacity(len as usize);
    file.take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > max_bytes {
        return None;
    }
    decode(&bytes, image)
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
fn write_list(path: &Path, runs: &[(u32, u32)], image: &Image) {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).ok();
    }
    let partial = path.with_file_name(format!("launch-pages.bin.{}.new", std::process::id()));
    if std::fs::write(&partial, encode(runs, image)).is_err()
        || std::fs::rename(&partial, path).is_err()
    {
        discard_partial(&partial);
    }
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
#[cold]
#[inline(never)]
fn discard_partial(partial: &Path) {
    std::fs::remove_file(partial).ok();
}

/// Whether `page` lies in a readable, non-writable, non-discardable section of `image`.
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test, feature = "test-hooks"))]
fn readable(image: &Image, page: u32) -> bool {
    image
        .sections
        .iter()
        .any(|&(first, pages)| page >= first && page - first < pages)
}

/// Probes up to `samples` evenly spaced pages in `runs` to detect whether the binary is cold on
/// disk, stopping as soon as `enough` reads exceed [`AWAY`].
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
fn away(image: &Image, runs: &[(u32, u32)], samples: u32, enough: u32) -> (bool, Vec<u32>) {
    let total: u64 = runs.iter().map(|&(_, pages)| u64::from(pages)).sum();
    let count = u64::from(samples).min(total);
    if count == 0 {
        return (false, Vec::new());
    }
    let mut sampled = Vec::with_capacity(count as usize);
    let mut slow = 0u32;
    for i in 0..count {
        let mut nth = total * (2 * i + 1) / (2 * count);
        let Some(page) = runs.iter().find_map(|&(first, pages)| {
            if nth < u64::from(pages) {
                return Some(u64::from(first) + nth);
            }
            nth -= u64::from(pages);
            None
        }) else {
            continue;
        };
        let Ok(page) = u32::try_from(page) else {
            continue;
        };
        if page >= image.pages || !readable(image, page) {
            continue;
        }
        sampled.push(page);
        let started = crate::time::now();
        std::hint::black_box(os::read_page_byte(image, page));
        if started.elapsed() >= AWAY {
            slow += 1;
            if slow >= enough {
                return (true, sampled);
            }
        }
    }
    (false, sampled)
}

/// Drops isolated 1-page runs that match a page probed by [`away`], keeping any sampled page
/// whose immediate neighbor was also faulted by real launch activity. Expects `runs` to be
/// coalesced (`join(runs, 0)`).
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn strip_isolated_samples(runs: &mut Runs, sampled: &mut Vec<u32>) {
    rune_core::sort::sort_u32(sampled);
    sampled.dedup();
    runs.retain(|&(first, len)| len > 1 || sampled.binary_search(&first).is_err());
}

/// Caps `runs` (sorted, disjoint) to at most `max_pages`, keeping the longest contiguous runs
/// first (tie-breaking by lower address) so dense hot clusters stay and isolated cold hits drop
/// first, then re-sorting in address order.
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn cap_runs(mut runs: Runs, max_pages: u32) -> Runs {
    let total: u64 = runs.iter().map(|&(_, len)| u64::from(len)).sum();
    if total <= u64::from(max_pages) {
        return runs;
    }
    // Pack `(!len, first)` in place to sort descending by `len`, ascending by `first`.
    for run in &mut runs {
        *run = (!run.1, run.0);
    }
    rune_core::sort::sort_u32_pairs(&mut runs);
    let mut kept = Runs::new();
    let mut rem = max_pages;
    for (inv_len, first) in runs {
        if rem == 0 {
            break;
        }
        let take = (!inv_len).min(rem);
        kept.push((first, take));
        rem -= take;
    }
    rune_core::sort::sort_u32_pairs(&mut kept);
    kept
}

/// Symmetric difference in pages between two sorted, disjoint run lists.
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn diff_pages(a: &[(u32, u32)], b: &[(u32, u32)]) -> u32 {
    let only_in = |left: &[(u32, u32)], right: &[(u32, u32)]| -> u32 {
        left.iter()
            .map(|&(first, pages)| {
                (first..first + pages)
                    .filter(|&p| !covers(right, p))
                    .count() as u32
            })
            .sum()
    };
    only_in(a, b).saturating_add(only_in(b, a))
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test, feature = "test-hooks"))]
fn covers(runs: &[(u32, u32)], page: u32) -> bool {
    let i = runs.partition_point(|&(first, _)| first <= page);
    i > 0 && page < runs[i - 1].0 + runs[i - 1].1
}

/// Appends a single resident `page` (in ascending order) to `runs`, extending the trailing run
/// when contiguous.
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn push_page(runs: &mut Runs, page: u32) {
    match runs.last_mut() {
        Some((start, len)) if *start + *len == page => *len += 1,
        _ => runs.push((page, 1)),
    }
}

/// `runs` sorted, with neighbours and near neighbours (at most `gap` pages apart) merged.
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn join(mut runs: Runs, gap: u32) -> Runs {
    rune_core::sort::sort_u32_pairs(&mut runs);
    let mut out = Runs::with_capacity(runs.len());
    for (first, pages) in runs {
        match out.last_mut() {
            Some((start, len)) if first <= start.saturating_add(*len).saturating_add(gap) => {
                *len = (*len).max(first.saturating_add(pages) - *start);
            }
            _ => out.push((first, pages)),
        }
    }
    out
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn encode(runs: &[(u32, u32)], image: &Image) -> Vec<u8> {
    let mut out = Vec::with_capacity(16 + runs.len() * 8);
    for word in [MAGIC, image.stamp, image.size, runs.len() as u32] {
        out.extend_from_slice(&word.to_le_bytes());
    }
    for &(first, pages) in runs {
        out.extend_from_slice(&first.to_le_bytes());
        out.extend_from_slice(&pages.to_le_bytes());
    }
    out
}

/// Decodes an `RLP2` list when it matches `image` (`stamp` + `size`), is non-empty, bounded, and
/// well-formed, normalizing and capping it to `image.max_list_pages()`.
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn decode(bytes: &[u8], image: &Image) -> Option<Runs> {
    let word = |i: usize| {
        bytes
            .get(i * 4..i * 4 + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    if word(0)? != MAGIC || word(1)? != image.stamp || word(2)? != image.size {
        return None;
    }
    let max_pages = image.max_list_pages();
    let count = word(3)? as usize;
    if count == 0 || count > max_pages as usize {
        return None;
    }
    let expected = count.checked_mul(8)?.checked_add(16)?;
    if bytes.len() != expected {
        return None;
    }
    let runs: Runs = (0..count)
        .map(|i| Some((word(4 + i * 2)?, word(5 + i * 2)?)))
        .map(|run| {
            run.filter(|&(first, len)| {
                len > 0 && first.checked_add(len).is_some_and(|end| end <= image.pages)
            })
        })
        .collect::<Option<_>>()?;
    Some(cap_runs(join(runs, 0), max_pages))
}

/// Byte-based ASCII case-insensitive suffix check requiring a non-empty stem before `suffix`.
/// Operates on raw UTF-8 bytes so multi-byte non-ASCII paths can never slice mid-codepoint.
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
fn has_ascii_extension(text: &str, suffix: &str) -> bool {
    let (bytes, suf) = (text.as_bytes(), suffix.as_bytes());
    bytes.len() > suf.len() && bytes[bytes.len() - suf.len()..].eq_ignore_ascii_case(suf)
}

/// Finds the enclosing `<App>.app/Contents` directory for an executable inside a macOS bundle.
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn enclosing_app_contents(exe: &Path) -> Option<PathBuf> {
    for dir in exe.ancestors().skip(1) {
        if dir
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            .is_some_and(|n| n.eq_ignore_ascii_case("Contents"))
            && dir
                .parent()
                .and_then(Path::file_name)
                .and_then(std::ffi::OsStr::to_str)
                .is_some_and(|n| has_ascii_extension(n, ".app"))
        {
            return Some(dir.to_path_buf());
        }
    }
    None
}

/// Whether `image_path` names a `.dylib` located inside any bundle-local root (the executable's
/// directory or its enclosing `.app/Contents/`).
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn is_bundle_local_dylib(image_path: &str, roots: &[PathBuf]) -> bool {
    if !has_ascii_extension(image_path, ".dylib") {
        return false;
    }
    let path = Path::new(image_path);
    roots
        .iter()
        .any(|root| rune_core::handoff::is_inside_install_dir(path, root))
}
