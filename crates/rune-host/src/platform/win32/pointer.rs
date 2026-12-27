//! The low-level mouse hook never runs on the rendering/event thread. Its message loop
//! records positions and wakes interested overlays; window styles are changed by the owner.

#![allow(unsafe_code)]

use std::sync::{Arc, Mutex, OnceLock, atomic::{AtomicBool, Ordering}};
use std::time::Duration;
use rune_win32::Win32::{Foundation::{ERROR_ACCESS_DENIED, GetLastError, LPARAM, LRESULT, POINT, RECT, WPARAM}, UI::WindowsAndMessaging::*};
use crate::input::pointer_observer::{FollowMode, Observer};
use crate::time::Instant;

/// How long a `WH_MOUSE_LL` sample can override a pre-move `GetCursorPos` value before
/// `GetCursorPos` regains authority (for example if another hook dropped the move).
#[doc(hidden)] pub const HOOK_FRESH: Duration = Duration::from_millis(250);

/// State of the latest low-level mouse hook sample relative to `GetCursorPos`.
///
/// `WH_MOUSE_LL` runs before Windows updates the system cursor position, so a `GetCursorPos`
/// query right after the hook wakes the main thread can still return the pre-move point.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum HookState {
    /// No unconfirmed hook move; `GetCursorPos` is authoritative.
    #[default]
    Idle,
    /// Hook reported `latest` at `at`; `GetCursorPos` may still return `stale` (captured in the
    /// hook) or `prev` (the previous hook point) until Windows applies the move.
    Pending {
        latest: (i32, i32),
        stale: Option<(i32, i32)>,
        prev: Option<(i32, i32)>,
        at: Instant,
    },
}

#[derive(Default)]
#[doc(hidden)] pub struct HookTracker {
    #[doc(hidden)] pub generation: u64,
    #[doc(hidden)] pub state: HookState,
}

impl HookTracker {
    #[doc(hidden)] pub fn record(&mut self, point: (i32, i32), cursor_before: Option<(i32, i32)>, at: Instant) {
        self.generation = self.generation.wrapping_add(1);
        if cursor_before == Some(point) {
            self.state = HookState::Idle;
            return;
        }
        let prev = match self.state {
            HookState::Pending { latest, .. } if latest != point => Some(latest),
            _ => None,
        };
        self.state = HookState::Pending { latest: point, stale: cursor_before, prev, at };
    }

    fn generation(&self) -> u64 { self.generation }

    fn reset(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.state = HookState::Idle;
    }

    /// Resolves `cursor` (read from `GetCursorPos` after `snap_gen` was captured) against the
    /// hook's latest sample.
    fn finish_resolve(&mut self, snap_gen: u64, cursor: Option<(i32, i32)>, now: Instant) -> Option<(i32, i32)> {
        if self.generation != snap_gen {
            return match self.state {
                HookState::Pending { latest, at, .. } if now.saturating_duration_since(at) < HOOK_FRESH => Some(latest),
                _ => cursor,
            };
        }
        match self.state {
            HookState::Idle => cursor,
            HookState::Pending { latest, stale, prev, at } => {
                if now.saturating_duration_since(at) >= HOOK_FRESH {
                    self.state = HookState::Idle;
                    cursor
                } else if cursor == Some(latest) {
                    self.state = HookState::Idle;
                    Some(latest)
                } else if cursor.is_none() || cursor == stale || cursor == prev {
                    Some(latest)
                } else {
                    self.state = HookState::Idle;
                    cursor
                }
            }
        }
    }
}

#[doc(hidden)] pub fn resolve_pointer(tracker: &Mutex<HookTracker>, read_cursor: impl FnOnce() -> Option<(i32, i32)>, now: Instant) -> Option<(i32, i32)> {
    let snap_gen = crate::sync::lock_unpoisoned(tracker).generation();
    let cursor = read_cursor();
    crate::sync::lock_unpoisoned(tracker).finish_resolve(snap_gen, cursor, now)
}

/// Raw physical-pixel desktop pointer sample emitted by the shared `WH_MOUSE_LL` hook.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct RawPointerSample {
    #[doc(hidden)] pub x: i32,
    #[doc(hidden)] pub y: i32,
    #[doc(hidden)] pub kind: crate::window::desktop_pointer_types::DesktopPointerKind,
}

/// Failure starting the shared `WH_MOUSE_LL` hook for desktop pointer observation.
#[doc(hidden)] pub enum HookStartError {
    PermissionDenied,
    Backend(String),
}

#[doc(hidden)] pub type DesktopSink = Arc<dyn Fn(RawPointerSample) + Send + Sync>;
#[doc(hidden)] pub type DesktopSinks = Arc<Mutex<Vec<DesktopSink>>>;
#[doc(hidden)] pub type Observers = Arc<Mutex<Vec<Arc<Observer>>>>;
#[doc(hidden)] pub type Tracker = Arc<Mutex<HookTracker>>;

#[doc(hidden)] pub struct HookContext {
    observers: Observers,
    #[doc(hidden)] pub tracker: Tracker,
    desktop_sinks: DesktopSinks,
}

#[derive(Default)]
#[doc(hidden)] pub struct Service {
    observers: Observers,
    desktop_sinks: DesktopSinks,
    #[doc(hidden)] pub tracker: Tracker,
    running: Arc<AtomicBool>,
    last_error: u32,
    thread: Option<(u32, std::thread::JoinHandle<()>)>,
}

impl Service {
    fn is_idle(&self) -> bool {
        crate::sync::lock_unpoisoned(&self.observers).is_empty()
            && crate::sync::lock_unpoisoned(&self.desktop_sinks).is_empty()
    }

    fn ensure_thread(&mut self) {
        if !self.running.load(Ordering::Acquire)
            && let Some((_, finished)) = self.thread.take()
        {
            finished.join().ok();
        }
        if self.thread.is_some() {
            return;
        }
        // Each hook thread gets its own flag and tracker: one still exiting after the last
        // watch dropped would otherwise clear the next thread's `running` and samples.
        self.running = Arc::default();
        self.tracker = Tracker::default();
        self.last_error = 0;
        let observers = self.observers.clone();
        let desktop_sinks = self.desktop_sinks.clone();
        let tracker = self.tracker.clone();
        let running = self.running.clone();
        let (ready, started) = std::sync::mpsc::sync_channel::<(u32, u32)>(1);
        // SAFETY: initializes this thread's message queue, installs a `WH_MOUSE_LL` hook with
        // this module's handle, pumps messages into a valid local `MSG`, and unhooks before exit.
        let thread = std::thread::spawn(move || unsafe {
            HOOK_CONTEXT.with(|s| {
                *s.borrow_mut() = Some(HookContext {
                    observers,
                    tracker: tracker.clone(),
                    desktop_sinks,
                });
            });
            let mut message = std::mem::zeroed();
            PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
            let id = rune_win32::Win32::System::Threading::GetCurrentThreadId();
            let hook = SetWindowsHookExW(
                WH_MOUSE_LL,
                Some(hook),
                rune_win32::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()),
                0,
            );
            let err = if hook.is_null() { GetLastError() } else { 0 };
            running.store(!hook.is_null(), Ordering::Release);
            ready.send((id, err)).ok();
            if !hook.is_null() {
                while GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
                UnhookWindowsHookEx(hook);
            }
            running.store(false, Ordering::Release);
            crate::sync::lock_unpoisoned(&tracker).reset();
            HOOK_CONTEXT.with(|s| s.borrow_mut().take());
        });
        let (id, err) = started.recv().unwrap_or((0, 0));
        self.last_error = err;
        self.thread = Some((id, thread));
    }
}

fn stop_thread(thread: Option<(u32, std::thread::JoinHandle<()>)>) {
    if let Some((id, thread)) = thread {
        // SAFETY: `id` is the non-zero Win32 thread ID of the still-unjoined hook thread whose
        // message queue was created before `id` was sent.
        if id != 0 {
            unsafe { PostThreadMessageW(id, WM_QUIT, 0, 0); }
        }
        thread.join().ok();
    }
}

fn service() -> &'static Mutex<Service> {
    static SERVICE: OnceLock<Mutex<Service>> = OnceLock::new();
    SERVICE.get_or_init(Mutex::default)
}

thread_local! {
    static HOOK_CONTEXT: std::cell::RefCell<Option<HookContext>> = const { std::cell::RefCell::new(None) };
}

#[doc(hidden)] pub unsafe extern "system" fn hook(code: i32, kind: WPARAM, data: LPARAM) -> LRESULT {
    let message = kind as u32;
    if code >= 0 && data != 0 && crate::window::desktop_pointer_types::is_win32_pointer_message(message) {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let ms = std::ptr::with_exposed_provenance::<MSLLHOOKSTRUCT>(data as usize);
            // SAFETY: for `WH_MOUSE_LL` with `code >= 0`, Windows passes a valid
            // `MSLLHOOKSTRUCT` pointer in `data`; raw place reads avoid holding a Rust reference
            // across `CallNextHookEx`.
            let point = unsafe { (&raw const (*ms).pt).read() };
            let mouse_data = unsafe { (&raw const (*ms).mouseData).read() };
            let Some(dp_kind) = crate::window::desktop_pointer_types::win32_message_kind(message, mouse_data)
            else {
                return;
            };
            let (observers, tracker, desktop_sinks) = HOOK_CONTEXT
                .with(|s| {
                    let borrow = s.borrow();
                    let ctx = borrow.as_ref()?;
                    let observers = if message == WM_MOUSEMOVE {
                        crate::sync::lock_unpoisoned(&ctx.observers).clone()
                    } else {
                        Vec::new()
                    };
                    let desktop_sinks = crate::sync::lock_unpoisoned(&ctx.desktop_sinks).clone();
                    Some((observers, Some(ctx.tracker.clone()), desktop_sinks))
                })
                .unwrap_or_default();
            if message == WM_MOUSEMOVE && !observers.is_empty() {
                let cursor_before = super::pointer_position();
                if let Some(tracker) = tracker {
                    crate::sync::lock_unpoisoned(&tracker).record(
                        (point.x, point.y),
                        cursor_before,
                        crate::time::now(),
                    );
                }
                for observer in observers {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        observer.observe((point.x, point.y));
                    }))
                    .ok();
                }
            }
            if !desktop_sinks.is_empty() {
                let sample = RawPointerSample { x: point.x, y: point.y, kind: dp_kind };
                for sink in desktop_sinks {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        sink(sample);
                    }))
                    .ok();
                }
            }
        }))
        .ok();
    }
    // SAFETY: forwards the hook parameters unchanged to the next hook in the `WH_MOUSE_LL` chain.
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, kind, data) }
}

#[doc(hidden)] pub struct MouseWatch { #[doc(hidden)] pub observer: Arc<Observer>, #[doc(hidden)] pub tracker: Tracker, running: Arc<AtomicBool> }
impl MouseWatch {
    pub fn new(wake: Option<crate::Waker>) -> Self {
        let observer = Arc::new(Observer::new(wake));
        let mut s = crate::sync::lock_unpoisoned(service());
        crate::sync::lock_unpoisoned(&s.observers).push(observer.clone());
        s.ensure_thread();
        Self { observer, tracker: s.tracker.clone(), running: s.running.clone() }
    }

    pub fn supported(&self) -> bool { self.running.load(Ordering::Acquire) }
    pub fn take(&self) -> Option<(i32, i32)> { self.observer.take() }
    pub fn observe(&self, point: (i32, i32)) { self.observer.observe(point); }
    pub fn current_point(&self) -> Option<(i32, i32)> {
        resolve_pointer(&self.tracker, super::pointer_position, crate::time::now())
    }

    /// Configures continuous pointer observation without querying window or monitor rects
    /// (used by click-through `OverlayInput::None` + `FollowMode::Continuous` overlays).
    pub fn geometry_continuous(&self) {
        let canvas = [0, 0, 0, 0];
        if !self.observer.needs_geometry(canvas, FollowMode::Continuous) {
            return;
        }
        self.observer.configure(canvas, Vec::new(), FollowMode::Continuous);
    }

    /// Main-thread snapshot. The hook reads no HWND, application state, or renderer locks.
    pub fn geometry(&self, hwnd: rune_win32::Win32::Foundation::HWND, follow: FollowMode) {
        use rune_win32::Win32::Graphics::Gdi::{ClientToScreen, EnumDisplayMonitors};
        // SAFETY: `RECT` is a plain Win32 C struct for which all-zeros is a valid initial value.
        let mut rect: RECT = unsafe { std::mem::zeroed() };
        let mut origin = POINT { x: 0, y: 0 };
        // SAFETY: `hwnd` is a live window on the main thread; `rect` and `origin` are valid local out-parameters.
        if unsafe { GetClientRect(hwnd, &mut rect) } == 0 || unsafe { ClientToScreen(hwnd, &mut origin) } == 0 { return; }
        let canvas = [origin.x, origin.y, origin.x + rect.right, origin.y + rect.bottom];
        if !self.observer.needs_geometry(canvas, follow) { return; }
        let mut displays: Vec<[i32; 4]> = Vec::new();
        unsafe extern "system" fn monitor(_: rune_win32::Win32::Graphics::Gdi::HMONITOR, _: rune_win32::Win32::Graphics::Gdi::HDC, rect: *mut RECT, data: LPARAM) -> i32 {
            // SAFETY: `EnumDisplayMonitors` passes a valid `RECT` pointer and the `&mut Vec<[i32; 4]>`
            // passed as `data`, which stays alive for the synchronous enumeration.
            let (r, displays) = unsafe { (&*rect, &mut *(data as *mut Vec<[i32; 4]>)) };
            displays.push([r.left, r.top, r.right, r.bottom]);
            1
        }
        // SAFETY: `EnumDisplayMonitors` synchronously invokes `monitor` on this thread while `displays` is exclusively borrowed and alive.
        if follow.needs_displays() { unsafe { EnumDisplayMonitors(std::ptr::null_mut(), std::ptr::null(), Some(monitor), (&mut displays as *mut Vec<[i32; 4]>) as LPARAM); } }
        self.observer.configure(canvas, displays, follow);
    }
}
impl Drop for MouseWatch {
    fn drop(&mut self) {
        let thread = {
            let mut s = crate::sync::lock_unpoisoned(service());
            crate::sync::lock_unpoisoned(&s.observers).retain(|o| !Arc::ptr_eq(o, &self.observer));
            if s.is_idle() { s.thread.take() } else { None }
        };
        stop_thread(thread);
    }
}

/// Non-consuming desktop pointer stream sharing Rune's single `WH_MOUSE_LL` hook thread.
#[doc(hidden)] pub struct DesktopMouseWatch {
    sink: DesktopSink,
}

impl DesktopMouseWatch {
    #[doc(hidden)] pub fn new(
        on_sample: impl Fn(RawPointerSample) + Send + Sync + 'static,
    ) -> Result<Self, HookStartError> {
        let sink: DesktopSink = Arc::new(on_sample);
        let (ok, err_code, cleanup_thread) = {
            let mut s = crate::sync::lock_unpoisoned(service());
            crate::sync::lock_unpoisoned(&s.desktop_sinks).push(sink.clone());
            s.ensure_thread();
            if s.running.load(Ordering::Acquire) {
                (true, 0, None)
            } else {
                let err = s.last_error;
                crate::sync::lock_unpoisoned(&s.desktop_sinks)
                    .retain(|entry| !Arc::ptr_eq(entry, &sink));
                let cleanup = if s.is_idle() { s.thread.take() } else { None };
                (false, err, cleanup)
            }
        };
        stop_thread(cleanup_thread);
        if ok {
            Ok(Self { sink })
        } else if err_code == ERROR_ACCESS_DENIED {
            Err(HookStartError::PermissionDenied)
        } else {
            Err(HookStartError::Backend(format!(
                "SetWindowsHookExW(WH_MOUSE_LL) failed (Win32 error {err_code})"
            )))
        }
    }
}

impl Drop for DesktopMouseWatch {
    fn drop(&mut self) {
        let thread = {
            let mut s = crate::sync::lock_unpoisoned(service());
            crate::sync::lock_unpoisoned(&s.desktop_sinks)
                .retain(|entry| !Arc::ptr_eq(entry, &self.sink));
            if s.is_idle() { s.thread.take() } else { None }
        };
        stop_thread(thread);
    }
}
