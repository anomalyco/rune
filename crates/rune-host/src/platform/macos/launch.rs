//! A launch by Launch Services (the Dock, Finder, `open`): what Rune starts beside AppKit's
//! own start, and the scheduling role the task holds while it launches.
//!
//! `NSApplication.shared` spends most of its time waiting for other processes (the window
//! server, Launch Services, `cfprefsd`), one after another on the main thread. What needs no
//! `NSApplication` is asked on threads meanwhile: whether there is a window server session at
//! all, the process's connection to the window server, and what AppKit loads once per process
//! (its symbol images, CoreText's font registry). (The first read of the app's
//! preferences is the first thing `NSApplication` does: a thread started here only waits for
//! the same answer.)
//!
//! macOS keeps an app Launch Services started in the role "default" (not known to be in
//! front) until AppKit has registered it as the front app, some 30,000 µs into
//! `NSApplication.shared`: until then its threads run on efficiency cores, and the performance
//! cores then start from their lowest clock. An app that takes activation at launch asks for the
//! foreground role itself as it starts, and gives it back if it isn't the active app once it
//! has launched (`open -g`, `open -j`, another app clicked meanwhile).

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::Duration;

use super::launch_policy::{
    LaunchActivity, LaunchRoleEffect, LaunchRoleEvent, LaunchRoleState, perf_probe_enabled,
    step_launch_role,
};

/// `task_role_t` of `<mach/task_policy.h>`.
#[doc(hidden)] pub const TASK_FOREGROUND_APPLICATION: i32 = 1;
#[doc(hidden)] pub const TASK_DEFAULT_APPLICATION: i32 = 7;
/// `QOS_CLASS_DEFAULT` of `<sys/qos.h>`.
#[doc(hidden)] pub const QOS_CLASS_DEFAULT: u32 = 0x15;
/// `QOS_CLASS_USER_INTERACTIVE` of `<sys/qos.h>`.
#[doc(hidden)] pub const QOS_CLASS_USER_INTERACTIVE: u32 = 0x21;
#[doc(hidden)] pub const TASK_CATEGORY_POLICY: u32 = 1;
/// `AU_SESSION_FLAG_HAS_GRAPHIC_ACCESS` of `<bsm/audit_session.h>`.
const HAS_GRAPHIC_ACCESS: u64 = 0x0010;
const NO_SESSION: &str = "event loop: no window server session (no one is logged in to this Mac)";

#[doc(hidden)] pub const UNRAISED: i32 = i32::MIN;
#[doc(hidden)] pub const UNRAISED_QOS: u32 = 0;
/// The role the task had before `begin` raised it; `UNRAISED` when it didn't, or gave it back.
#[doc(hidden)] pub static RAISED_FROM: AtomicI32 = AtomicI32::new(UNRAISED);
/// The main thread's QoS class before `promote_foreground` raised it to
/// `QOS_CLASS_USER_INTERACTIVE`; `UNRAISED_QOS` when it wasn't raised, or was given back.
#[doc(hidden)] pub static RAISED_QOS_FROM: AtomicU32 = AtomicU32::new(UNRAISED_QOS);
/// Relative priority paired with `RAISED_QOS_FROM`.
#[doc(hidden)] pub static RAISED_QOS_REL: AtomicI32 = AtomicI32::new(0);
/// Whether the event loop has read what the session thread found.
static TAKEN: AtomicBool = AtomicBool::new(false);
#[doc(hidden)] pub struct LaunchRoleCoordinator {
    #[doc(hidden)] pub state: LaunchRoleState,
    #[doc(hidden)] pub active_windows: Vec<u64>,
}

/// Explicit lifecycle state and per-window active set for deferred macOS launch QoS demotion.
#[doc(hidden)] pub static ROLE_COORD: Mutex<LaunchRoleCoordinator> = Mutex::new(LaunchRoleCoordinator {
    state: LaunchRoleState::Unraised,
    active_windows: Vec::new(),
});
/// Fast-path mirror of `ROLE_COORD.state.is_pending()` so settled apps pay one relaxed atomic load.
#[doc(hidden)] pub static ROLE_PENDING: AtomicBool = AtomicBool::new(false);
/// Cached `RUNE_PERF=1` launch flag.
static PERF_PROBE: OnceLock<bool> = OnceLock::new();
/// Ensures foreground task-role and main-thread QoS promotion runs at most once per process,
/// whether triggered early from `crate::promote_launch_qos()` or from `launch::begin()`.
static PROMOTE_ONCE: std::sync::Once = std::sync::Once::new();

/// `struct auditinfo_addr` of `<bsm/audit.h>`.
#[repr(C)]
struct AuditInfo { auid: u32, mask: [u32; 2], port: i32, kind: u32, addr: [u32; 4], asid: i32, flags: u64 }

unsafe extern "C" {
    static mach_task_self_: u32;
    fn task_policy_set(task: u32, flavor: u32, info: *const i32, count: u32) -> i32;
    fn task_policy_get(task: u32, flavor: u32, info: *mut i32, count: *mut u32, get_default: *mut i32) -> i32;
    fn getaudit_addr(info: *mut AuditInfo, length: i32) -> i32;
    fn pthread_main_np() -> i32;
    fn pthread_set_qos_class_self_np(class: u32, relative_priority: i32) -> i32;
    fn pthread_get_qos_class_np(pthread: libc::pthread_t, qos_class: *mut u32, relative_priority: *mut i32) -> i32;
}
#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGSessionCopyCurrentDictionary() -> *const c_void;
    fn CGMainDisplayID() -> u32;
}
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: *const c_void);
}
#[link(name = "CoreText", kind = "framework")]
unsafe extern "C" {
    fn CTFontCreateUIFontForLanguage(kind: u32, size: f64, language: *const c_void) -> *const c_void;
}
/// `kCTFontUIFontSystem`.
const UI_FONT_SYSTEM: u32 = 2;

/// What `begin` started; the event loop asks it for the session before it runs.
#[doc(hidden)] pub struct Beside { #[doc(hidden)] pub session: Option<mpsc::Receiver<bool>> }

impl Beside {
    /// Whether this process can reach the window server. Waits for the thread that asks.
    #[doc(hidden)] pub fn session(self) -> bool {
        let Some(found) = self.session else { return true };
        let found = found.recv().unwrap_or_else(|_| window_server_session());
        TAKEN.store(true, Ordering::Release);
        found
    }
}

/// Promotes a launching bundled `.app` process and its main thread onto Apple Silicon
/// performance cores (`TASK_FOREGROUND_APPLICATION` + `QOS_CLASS_USER_INTERACTIVE`) once per
/// process, without touching AppKit or SkyLight.
///
/// Apps can call `crate::promote_launch_qos()` at line 1 of `main()` so early startup work runs
/// on P-cores before `EventLoop::build()`. Shares its `Once` latch with [`begin`] so calling both
/// is a no-op after the first promotion; [`settle`] restores both task role and main-thread QoS
/// 1 s after launch if the app stayed inactive.
#[doc(hidden)] pub fn promote_launch_qos() {
    promote_launch_qos_with(
        crate::relaunch::bundled(),
        graphic_session(),
        std::env::var_os("RUNE_OPEN_INACTIVE").is_some(),
        &PROMOTE_ONCE,
    );
}

#[doc(hidden)] pub fn promote_launch_qos_with(
    is_bundled: bool,
    graphic: bool,
    inactive_env: bool,
    once: &std::sync::Once,
) {
    if graphic
        && !inactive_env
        && super::launch_policy::should_promote_foreground(is_bundled, true)
    {
        promote_foreground_once_with(once);
    }
}

#[doc(hidden)] pub fn promote_foreground_once() {
    promote_foreground_once_with(&PROMOTE_ONCE);
}

#[doc(hidden)] pub fn promote_foreground_once_with(once: &std::sync::Once) {
    if !is_main_thread() {
        return;
    }
    once.call_once(promote_foreground);
}

fn is_main_thread() -> bool {
    // SAFETY: Darwin libc query with no preconditions or side effects.
    unsafe { pthread_main_np() != 0 }
}

/// As the event loop starts, before `NSApplication.shared`. `Err` when there is no window
/// server session to launch in. `takes_activation`: the app comes to the front as it launches
/// (not an accessory app, not a tool's inactive launch). Plain main-thread launch is the default
/// so AppKit registers with Launch Services and the Dock before CoreGraphics/AppKit warm-up runs;
/// `RUNE_LAUNCH_PARALLEL` opts bundled `.app` launches back into the parallel path unless
/// `RUNE_LAUNCH_PLAIN` is set.
#[doc(hidden)] pub fn begin(takes_activation: bool, warm_launch: bool) -> Result<Beside, String> {
    let plain_env = std::env::var_os("RUNE_LAUNCH_PLAIN").is_some();
    let parallel_env = std::env::var_os("RUNE_LAUNCH_PARALLEL").is_some();
    begin_with(
        crate::relaunch::bundled(),
        takes_activation,
        warm_launch,
        plain_env,
        parallel_env,
        graphic_session(),
        window_server_session,
        promote_foreground_once,
    )
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn begin_with(
    is_bundled: bool,
    takes_activation: bool,
    warm_launch: bool,
    plain_env: bool,
    parallel_env: bool,
    graphic: bool,
    check_session: impl FnOnce() -> bool,
    promote: impl FnOnce(),
) -> Result<Beside, String> {
    let should_promote =
        graphic && super::launch_policy::should_promote_foreground(is_bundled, takes_activation);
    // Stay on the main thread by default (and always for bare executables, windowless/accessory
    // launches, `RUNE_LAUNCH_PLAIN`, or non-graphic sessions like ssh/daemons): racing
    // `NSApplication.shared` with background CoreGraphics/AppKit calls can permanently break
    // Dock communication on macOS 27 (generic icons on bare executables and "Application Not
    // Responding" with missing `applicationDockMenu:` items on bundled `.app` apps), and eager
    // SF Symbols / CoreText warm-up threads waste memory on windowless launches.
    if !super::launch_policy::should_parallel_launch_for(
        is_bundled,
        plain_env,
        parallel_env,
        warm_launch,
    ) || !graphic
    {
        // When `getaudit_addr` already confirmed `AU_SESSION_FLAG_HAS_GRAPHIC_ACCESS` (~2 us),
        // skip the synchronous `CGSessionCopyCurrentDictionary()` SkyLight RPC (~5 ms).
        // Non-graphic sessions (headless SSH / LaunchDaemon) still probe WindowServer before
        // `NSApplication.shared` can hang.
        if !graphic && !check_session() {
            return Err(NO_SESSION.into());
        }
        // Session validated: promote bundled activating launches onto Apple Silicon P-cores
        // synchronously on the main thread before `NSApplication.shared` (zero AppKit/SkyLight
        // calls; `settle()` restores both task role and main-thread QoS 1 s later if inactive).
        if should_promote {
            promote();
        }
        return Ok(Beside { session: None });
    }
    let (found, session) = mpsc::channel();
    let asked = std::thread::Builder::new().name("rune-launch-session".into()).spawn(move || {
        interactive();
        let session = window_server_session();
        found.send(session).ok();
        if session { return; }
        // Without a session AppKit may never come back to the loop that reads the answer.
        std::thread::sleep(Duration::from_secs(2));
        if !TAKEN.load(Ordering::Acquire) {
            eprintln!("{NO_SESSION}");
            std::process::exit(1);
        }
    });
    if asked.is_err() {
        if !graphic && !check_session() {
            return Err(NO_SESSION.into());
        }
        if should_promote {
            promote();
        }
        return Ok(Beside { session: None });
    }
    if should_promote {
        promote();
    }
    // The connection AppKit asks for once it has registered with Launch Services, 15,000 us in.
    std::thread::Builder::new().name("rune-launch-display".into()).spawn(|| {
        interactive();
        // SAFETY: no arguments; CoreGraphics makes the connection once, under its own lock.
        unsafe { CGMainDisplayID() };
    }).ok();
    // What AppKit loads once per process on whichever thread asks first: its symbol images
    // (the first menu item has one) and CoreText's font registry (the first title bar).
    std::thread::Builder::new().name("rune-launch-symbols".into()).spawn(|| {
        interactive();
        symbol_image();
    }).ok();
    std::thread::Builder::new().name("rune-launch-fonts".into()).spawn(|| {
        interactive();
        // SAFETY: a Create-rule CF function; a non-null result is released once.
        unsafe {
            let font = CTFontCreateUIFontForLanguage(UI_FONT_SYSTEM, 13.0, std::ptr::null());
            if !font.is_null() { CFRelease(font); }
        }
    }).ok();
    Ok(Beside { session: Some(session) })
}

/// As the event loop starts, before `NSApplication.shared`. AppKit keeps each window's state
/// for the next launch (Resume) and, when it finds any, holds every window of that launch off
/// the screen until its restorer has run, after `applicationDidFinishLaunching:`: a first
/// frame handed to the window server in `applicationWillFinishLaunching:` then reaches the
/// screen 50,000 to 65,000 µs later. AppKit can't restore a Rune window (it has no restoration
/// class), so the launch ignores that state, as `-ApplePersistenceIgnoreState YES` does. A
/// registered default: the user's own setting and that argument still win.
/// `RUNE_APPKIT_RESTORES` keeps AppKit's order.
#[doc(hidden)] pub fn ignore_saved_windows() {
    if !ignores_saved_windows() { return; }
    register_bool_default(IGNORE_SAVED_WINDOWS, true);
}

/// As the event loop starts, before `NSApplication.shared`. In apps built with the macOS 26 SDK or
/// later, AppKit's update cycle holds input events until once per refresh of the main display and
/// caps main-thread `CADisplayLink` callbacks to that same rate, so a window on a 120 Hz screen
/// animates at 60 Hz when a 60 Hz external display is the main display. Registering
/// `NSApplicationUpdateCycleEnabled` as `false` delivers events at once and lets each screen's
/// display link tick at its own rate. Because it is a registered default, a user's or app's own
/// setting (or `-NSApplicationUpdateCycleEnabled YES`) still wins.
#[doc(hidden)] pub fn take_events_at_once() {
    register_bool_default(UPDATE_CYCLE_ENABLED, false);
}

fn register_bool_default(name: &str, value: bool) {
    use rune_objc::foundation::{NSDictionary, NSNumber, NSUserDefaults};
    use rune_objc::{NSString, autoreleasepool};
    autoreleasepool(|| {
        let key = NSString::from_str(name);
        let val = NSNumber::new_bool(value);
        // SAFETY: `key` is a non-null `NSString *` and `val` is a non-null `NSNumber *`.
        let values = unsafe { NSDictionary::from_pairs(&[key.as_objc_ptr()], &[val.as_objc_ptr().cast_const()]) };
        // SAFETY: `registerDefaults:` wants a property-list dictionary: its one key is an
        // `NSString` and its one value an `NSNumber` (a Boolean), both property-list types. A
        // registered default is not written to the user's preferences.
        unsafe { NSUserDefaults::standard_user_defaults().register_defaults(&values) };
    });
}

/// Whether Rune keeps AppKit's window restoration out of the app (not under `RUNE_APPKIT_RESTORES`).
#[doc(hidden)] pub fn ignores_saved_windows() -> bool {
    static IGNORES: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *IGNORES.get_or_init(|| std::env::var_os("RUNE_APPKIT_RESTORES").is_none())
}

/// The default AppKit reads before it looks for saved window state.
#[doc(hidden)] pub const IGNORE_SAVED_WINDOWS: &str = "ApplePersistenceIgnoreState";

/// The default AppKit reads to decide whether to batch events and main-thread display links onto
/// the main display's update cycle.
#[doc(hidden)] pub const UPDATE_CYCLE_ENABLED: &str = "NSApplicationUpdateCycleEnabled";

fn perf_probe_cached() -> bool {
    *PERF_PROBE.get_or_init(|| perf_probe_enabled(rune_core::env::var("RUNE_PERF").as_deref()))
}

#[doc(hidden)] pub fn step_role_state(event: LaunchRoleEvent) -> crate::machine::Effects<LaunchRoleEffect> {
    let mut coord = ROLE_COORD.lock().unwrap_or_else(|e| e.into_inner());
    let effects = step_launch_role(&mut coord.state, event);
    let pending = coord.state.is_pending();
    if !pending {
        coord.active_windows.clear();
    }
    ROLE_PENDING.store(pending, Ordering::Release);
    effects
}

/// Records whether window `window_id` currently has active continuous presentation (`!idle`,
/// scrolling, or pending `after_presented`) on either GPU or CPU rendering paths while launch
/// foreground QoS is pending.
#[doc(hidden)] pub fn set_window_active(window_id: u64, active: bool) {
    if !ROLE_PENDING.load(Ordering::Relaxed) {
        return;
    }
    let mut coord = ROLE_COORD.lock().unwrap_or_else(|e| e.into_inner());
    if !coord.state.is_pending() {
        return;
    }
    if active {
        if !coord.active_windows.contains(&window_id) {
            coord.active_windows.push(window_id);
        }
    } else {
        coord.active_windows.retain(|&id| id != window_id);
    }
}

/// Each turn of the event loop. Once AppKit has launched the app, schedules a single one-shot
/// check 1 s later that revalidates on the main thread: static/windowless inactive launches demote
/// right away, while actively rendering unfocused windows (including low-rate `unfocused_fps`) and
/// `RUNE_PERF=1` stay on Apple Silicon P-cores until [`on_window_rest`].
#[doc(hidden)] pub fn settle() {
    if !ROLE_PENDING.load(Ordering::Relaxed) || super::launching() {
        return;
    }
    let has_role = RAISED_FROM.load(Ordering::Relaxed) != UNRAISED;
    let has_qos = RAISED_QOS_FROM.load(Ordering::Relaxed) != UNRAISED_QOS;
    if !has_role && !has_qos {
        let mut coord = ROLE_COORD.lock().unwrap_or_else(|e| e.into_inner());
        coord.state = LaunchRoleState::Unraised;
        coord.active_windows.clear();
        ROLE_PENDING.store(false, Ordering::Release);
        return;
    }
    for effect in step_role_state(LaunchRoleEvent::LaunchFinished) {
        if effect == LaunchRoleEffect::ArmPostLaunchCheck {
            let schedule_on_main = || {
                super::run_later("launch qos settle", finish_post_launch_check_on_main);
            };
            if rune_core::task::spawn_after(
                "rune-launch-role",
                Duration::from_secs(1),
                schedule_on_main,
            )
            .is_err()
                && std::thread::Builder::new()
                    .name("rune-launch-role".into())
                    .spawn(|| {
                        std::thread::sleep(Duration::from_secs(1));
                        super::run_later("launch qos settle", finish_post_launch_check_on_main);
                    })
                    .is_err()
            {
                let mut coord = ROLE_COORD.lock().unwrap_or_else(|e| e.into_inner());
                if coord.state == LaunchRoleState::Checking {
                    coord.state = LaunchRoleState::Raised;
                    ROLE_PENDING.store(true, Ordering::Release);
                }
            }
        }
    }
}

/// Removes `window_id` from the active set when it enters idle rest (`GiveBackUnused`), unseen
/// rest (`GiveBackAll`), or closes/hides (`RestEvent::Unseen`). Once no active windows remain and
/// `RUNE_PERF=1` is not pinning P-cores, revalidates `!isActive()` on the main thread and demotes
/// `TASK_FOREGROUND_APPLICATION` and `QOS_CLASS_USER_INTERACTIVE` back to default scheduling.
#[doc(hidden)] pub fn on_window_rest(window_id: u64) {
    if !ROLE_PENDING.load(Ordering::Relaxed) {
        return;
    }
    let should_recheck = {
        let mut coord = ROLE_COORD.lock().unwrap_or_else(|e| e.into_inner());
        coord.active_windows.retain(|&id| id != window_id);
        coord.state == LaunchRoleState::DeferredUntilRest
            && coord.active_windows.is_empty()
            && !perf_probe_cached()
    };
    if should_recheck {
        finish_idle_rest_with(active(), perf_probe_cached());
    }
}

fn finish_post_launch_check_on_main() {
    if !ROLE_PENDING.load(Ordering::Relaxed) {
        return;
    }
    finish_post_launch_check_with(active(), perf_probe_cached());
}

#[doc(hidden)] pub fn finish_post_launch_check_with(is_active: bool, perf_probe: bool) {
    let effects = {
        let mut coord = ROLE_COORD.lock().unwrap_or_else(|e| e.into_inner());
        let activity = LaunchActivity {
            has_active_windows: !coord.active_windows.is_empty(),
            perf_probe,
        };
        let effects = step_launch_role(
            &mut coord.state,
            LaunchRoleEvent::PostLaunchCheck { is_active, activity },
        );
        let pending = coord.state.is_pending();
        if !pending {
            coord.active_windows.clear();
        }
        ROLE_PENDING.store(pending, Ordering::Release);
        effects
    };
    for effect in effects {
        if effect == LaunchRoleEffect::Demote {
            execute_demote_on_main(is_active);
        }
    }
}

#[doc(hidden)] pub fn finish_idle_rest_with(is_active: bool, perf_probe: bool) {
    let effects = {
        let mut coord = ROLE_COORD.lock().unwrap_or_else(|e| e.into_inner());
        let activity = LaunchActivity {
            has_active_windows: !coord.active_windows.is_empty(),
            perf_probe,
        };
        let effects = step_launch_role(
            &mut coord.state,
            LaunchRoleEvent::IdleRest { is_active, activity },
        );
        let pending = coord.state.is_pending();
        if !pending {
            coord.active_windows.clear();
        }
        ROLE_PENDING.store(pending, Ordering::Release);
        effects
    };
    for effect in effects {
        if effect == LaunchRoleEffect::Demote {
            execute_demote_on_main(is_active);
        }
    }
}

fn execute_demote_on_main(is_active: bool) {
    let from_role = RAISED_FROM.swap(UNRAISED, Ordering::AcqRel);
    let from_qos = RAISED_QOS_FROM.swap(UNRAISED_QOS, Ordering::AcqRel);
    let from_rel = RAISED_QOS_REL.load(Ordering::Relaxed);
    if from_role == UNRAISED && from_qos == UNRAISED_QOS {
        return;
    }
    demote_after_launch(from_role, from_qos, from_rel, is_active, |qos, rel| {
        if is_main_thread() {
            restore_thread_qos_if_raised(qos, rel);
        } else {
            super::run_later("launch qos demote", move || {
                restore_thread_qos_if_raised(qos, rel);
            });
        }
    });
}

/// Restores the Mach task role and dispatches main-thread QoS restoration when the app stayed
/// inactive after launch.
#[doc(hidden)] pub fn demote_after_launch(
    from_role: i32,
    from_qos: u32,
    from_rel: i32,
    is_active: bool,
    on_main_qos: impl FnOnce(u32, i32),
) {
    if from_role != UNRAISED {
        if let Some(target_role) = gives_back(from_role, is_active, role()) {
            set_role(target_role);
        }
    }
    if from_qos != UNRAISED_QOS && !is_active {
        on_main_qos(from_qos, from_rel);
    }
}

/// Restores the calling (main) thread's QoS class if it is still at `QOS_CLASS_USER_INTERACTIVE`.
#[doc(hidden)] pub fn restore_thread_qos_if_raised(prior_qos: u32, prior_rel: i32) -> bool {
    if current_thread_qos().is_some_and(|(now, _)| now == QOS_CLASS_USER_INTERACTIVE) {
        set_thread_qos(prior_qos, prior_rel)
    } else {
        false
    }
}

/// Whether a launching task in `role` asks for the foreground role: only an app Launch
/// Services started that the system hasn't placed yet, and that comes to the front.
#[doc(hidden)] pub fn raises(role: Option<i32>, takes_activation: bool) -> bool {
    takes_activation && role == Some(TASK_DEFAULT_APPLICATION)
}

/// The role to go back to after the launch, if any: the one the task had, when the app isn't
/// the active one and the system hasn't given the task another role since.
#[doc(hidden)] pub fn gives_back(from: i32, active: bool, now: Option<i32>) -> Option<i32> {
    (!active && now == Some(TASK_FOREGROUND_APPLICATION)).then_some(from)
}

#[doc(hidden)] pub fn role() -> Option<i32> {
    let (mut role, mut count, mut default) = (0i32, 1u32, 0i32);
    // SAFETY: this task's own port; one integer out, as `TASK_CATEGORY_POLICY_COUNT` says.
    let result = unsafe { task_policy_get(mach_task_self_, TASK_CATEGORY_POLICY, &mut role, &mut count, &mut default) };
    (result == 0).then_some(role)
}

#[doc(hidden)] pub fn set_role(role: i32) -> bool {
    // SAFETY: this task's own port; one integer in. macOS lets a task set its own role.
    unsafe { task_policy_set(mach_task_self_, TASK_CATEGORY_POLICY, &role, 1) == 0 }
}

/// Whether the process is in a login session with a screen (the audit session's flag).
fn graphic_session() -> bool {
    let mut info = AuditInfo { auid: 0, mask: [0; 2], port: 0, kind: 0, addr: [0; 4], asid: 0, flags: 0 };
    // SAFETY: the kernel fills the struct, whose size is passed.
    unsafe { getaudit_addr(&mut info, std::mem::size_of::<AuditInfo>() as i32) == 0 && info.flags & HAS_GRAPHIC_ACCESS != 0 }
}

/// Whether this process can reach the window server. Over ssh to a Mac no one is logged in to,
/// AppKit starts but never finishes launching, so the app would wait forever.
fn window_server_session() -> bool {
    // SAFETY: a Copy-rule CF function; a non-null result is released exactly once.
    unsafe {
        let session = CGSessionCopyCurrentDictionary();
        if session.is_null() { return false; }
        CFRelease(session);
    }
    true
}

/// Whether the app is the active one. `NSRunningApplication` answers on any thread; the object
/// is read and released on this thread, in this thread's own pool.
#[doc(hidden)] pub fn active() -> bool {
    use rune_objc::app_kit::NSRunningApplication;
    use rune_objc::autoreleasepool;
    autoreleasepool(|| NSRunningApplication::current_application().is_active())
}

/// Makes one system symbol image, which loads AppKit's symbol catalogs. `NSImage` may be made
/// on any thread; this one is made and dropped here, in this thread's own pool. SF Symbols are
/// macOS 11 and later (`NSImage.h`), and Rune's generic Intel target deploys to older macOS, so
/// earlier systems skip the warm-up.
fn symbol_image() {
    use rune_objc::{AnyObject, BOOL, NSString, autoreleasepool, class, from_objc_bool, msg_send, sel};
    let cls = class!(NSImage);
    // SAFETY: `NSImage` is a loaded AppKit class; `respondsToSelector:` returns `BOOL`.
    let supported: BOOL = unsafe {
        msg_send![cls, respondsToSelector: sel!(imageWithSystemSymbolName:accessibilityDescription:)]
    };
    if !from_objc_bool(supported) { return; }
    autoreleasepool(|| {
        let name = NSString::from_str("info.circle");
        // SAFETY: Verified above that `NSImage` implements the macOS 11+ symbol selector; returns
        // an autoreleased `NSImage *` (or nil) drained by the enclosing pool.
        let _image: *mut AnyObject = unsafe {
            msg_send![
                cls,
                imageWithSystemSymbolName: name.as_objc_ptr(),
                accessibilityDescription: std::ptr::null::<AnyObject>()
            ]
        };
    });
}

/// Promotes the launching task and current (main) thread onto Apple Silicon performance cores
/// (`TASK_FOREGROUND_APPLICATION` + `QOS_CLASS_USER_INTERACTIVE`) synchronously on the main
/// thread, without touching AppKit or SkyLight. Records the prior task role and main-thread QoS
/// class so [`settle`] restores both 1 s later if the app stayed inactive.
#[doc(hidden)] pub fn promote_foreground() {
    let (prior_qos, prior_rel) = current_thread_qos().unwrap_or((QOS_CLASS_DEFAULT, 0));
    let saved_qos = if prior_qos == 0 { QOS_CLASS_DEFAULT } else { prior_qos };
    let saved_rel = if prior_qos == 0 { 0 } else { prior_rel.clamp(-15, 0) };
    if saved_qos != QOS_CLASS_USER_INTERACTIVE && set_thread_qos(QOS_CLASS_USER_INTERACTIVE, 0) {
        RAISED_QOS_REL.store(saved_rel, Ordering::Relaxed);
        RAISED_QOS_FROM.store(saved_qos, Ordering::Release);
    }
    if raises(role(), true) && set_role(TASK_FOREGROUND_APPLICATION) {
        RAISED_FROM.store(TASK_DEFAULT_APPLICATION, Ordering::Release);
    }
    if RAISED_FROM.load(Ordering::Relaxed) != UNRAISED
        || RAISED_QOS_FROM.load(Ordering::Relaxed) != UNRAISED_QOS
    {
        let _ = step_role_state(LaunchRoleEvent::Promoted);
    }
}

#[doc(hidden)] pub fn current_thread_qos() -> Option<(u32, i32)> {
    let (mut class, mut rel) = (0u32, 0i32);
    // SAFETY: queries the calling thread's own QoS class with valid out pointers.
    let rc = unsafe { pthread_get_qos_class_np(libc::pthread_self(), &mut class, &mut rel) };
    (rc == 0).then_some((class, rel))
}

#[doc(hidden)] pub fn set_thread_qos(class: u32, relative_priority: i32) -> bool {
    // SAFETY: sets the calling thread's own QoS class.
    unsafe { pthread_set_qos_class_self_np(class, relative_priority) == 0 }
}

/// Runs the calling thread at user-interactive QoS (`QOS_CLASS_USER_INTERACTIVE`).
#[doc(hidden)] pub fn interactive() {
    set_thread_qos(QOS_CLASS_USER_INTERACTIVE, 0);
}
