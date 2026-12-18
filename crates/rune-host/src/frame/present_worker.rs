//! Host wrapper around `rune_present::timing::worker::PresentWorker` adding macOS QoS, Android
//! display-priority/TID registration, and Windows above-normal thread priority while keeping
//! `rune-present` `#![forbid(unsafe_code)]`.

#[cfg_attr(
    not(any(target_os = "macos", target_os = "android", target_os = "windows")),
    allow(dead_code)
)]
#[doc(hidden)] pub struct PresentWorker {
    inner: rune_present::timing::worker::PresentWorker,
    #[cfg(target_os = "android")]
    tid: std::sync::Arc<std::sync::atomic::AtomicI32>,
}

#[cfg_attr(
    not(any(target_os = "macos", target_os = "android", target_os = "windows")),
    allow(dead_code)
)]
impl PresentWorker {
    /// `None` when the thread can't be made; the caller presents on its own thread.
    #[doc(hidden)] pub fn spawn() -> Option<PresentWorker> {
        #[cfg(target_os = "android")]
        let tid = std::sync::Arc::new(std::sync::atomic::AtomicI32::new(0));
        #[cfg(target_os = "android")]
        let worker_tid = std::sync::Arc::clone(&tid);
        let inner = rune_present::timing::worker::PresentWorker::spawn_with_init(move || {
            #[cfg(any(target_os = "macos", target_os = "android", target_os = "windows"))]
            interactive();
            #[cfg(target_os = "android")]
            worker_tid.store(current_android_tid(), std::sync::atomic::Ordering::Release);
        })?;
        Some(PresentWorker {
            inner,
            #[cfg(target_os = "android")]
            tid,
        })
    }

    /// Returns the Android Linux thread ID (`gettid`) of the worker once started, for ADPF
    /// `APerformanceHintSession` registration.
    #[cfg(target_os = "android")]
    #[inline]
    #[doc(hidden)] pub fn android_tid(&self) -> Option<i32> {
        let id = self.tid.load(std::sync::atomic::Ordering::Acquire);
        (id > 0).then_some(id)
    }

    /// Runs `job` on the thread once the job before it has finished.
    #[inline]
    #[doc(hidden)] pub fn run(&mut self, job: impl FnOnce() + Send + 'static) {
        self.inner.run(job);
    }

    /// Returns `true` while an off-thread job is in flight and has not yet been awaited.
    #[inline]
    #[doc(hidden)]
    pub fn is_busy(&self) -> bool {
        self.inner.is_busy()
    }

    /// Returns `true` when the worker has fallen back to running jobs inline on the caller's thread.
    #[inline]
    #[doc(hidden)]
    pub fn is_inline(&self) -> bool {
        self.inner.is_inline()
    }

    /// Blocks until the job in flight, if any, has finished.
    #[inline]
    #[doc(hidden)] pub fn wait(&mut self) {
        self.inner.wait();
    }
}

/// Presents keep pace with the display only at the main thread's priority.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn interactive() {
    const QOS_CLASS_USER_INTERACTIVE: u32 = 0x21;
    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(class: u32, relative_priority: i32) -> i32;
    }
    // SAFETY: sets the calling thread's own QoS class.
    unsafe { pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0) };
}

/// Android `Process.THREAD_PRIORITY_URGENT_DISPLAY` (`-8`) and `THREAD_PRIORITY_DISPLAY` (`-4`).
#[cfg(any(target_os = "android", test, feature = "test-hooks"))]
const ANDROID_PRIORITY_URGENT_DISPLAY: i32 = -8;
#[cfg(any(target_os = "android", test, feature = "test-hooks"))]
const ANDROID_PRIORITY_DISPLAY: i32 = -4;

/// Raises an Android present worker thread's Linux nice value toward display priority without
/// downgrading a thread that already inherited a higher priority (lower nice value, such as
/// `THREAD_PRIORITY_TOP_APP_BOOST` at `-10`).
#[cfg(any(target_os = "android", test, feature = "test-hooks"))]
fn raise_android_priority(
    current: Option<i32>,
    mut set_nice: impl FnMut(i32) -> bool,
) -> Option<i32> {
    for target in [ANDROID_PRIORITY_URGENT_DISPLAY, ANDROID_PRIORITY_DISPLAY] {
        if current.is_some_and(|nice| nice <= target) {
            return None;
        }
        if set_nice(target) {
            return Some(target);
        }
    }
    None
}

/// Presents keep pace with the display only at display-thread priority on 120 Hz big.LITTLE SoCs.
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
fn interactive() {
    let current = {
        // SAFETY: clears and reads the calling thread's own errno and Linux nice value
        // (`PRIO_PROCESS` with `who = 0` targets the calling thread on Android/Linux).
        unsafe {
            *libc::__errno() = 0;
            let nice = libc::getpriority(libc::PRIO_PROCESS, 0);
            if nice == -1 && *libc::__errno() != 0 {
                None
            } else {
                Some(nice)
            }
        }
    };
    let _ = raise_android_priority(current, |target| {
        // SAFETY: updates only the calling thread's own nice value (`PRIO_PROCESS`, `who = 0`);
        // permission errors (`EACCES` / `EPERM`) return non-zero and are ignored.
        unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, target) == 0 }
    });
}

#[cfg(target_os = "android")]
#[allow(unsafe_code)]
fn current_android_tid() -> i32 {
    // SAFETY: `SYS_gettid` takes no arguments and returns the calling thread's Linux TID.
    unsafe { libc::syscall(libc::SYS_gettid) as i32 }
}

/// Win32 `THREAD_PRIORITY_ABOVE_NORMAL` (`1`) for the off-thread GDI present worker so DWM
/// `BitBlt` handoffs are not starved behind multi-threaded CPU tile rasterization.
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
const WIN32_PRIORITY_ABOVE_NORMAL: i32 = 1;

/// Whether a Win32 present worker at `current` priority should be raised to
/// `THREAD_PRIORITY_ABOVE_NORMAL` without downgrading an already-elevated thread or acting on
/// `THREAD_PRIORITY_ERROR_RETURN` (`i32::MAX`).
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
const fn should_raise_win32_priority(current: i32) -> bool {
    current < WIN32_PRIORITY_ABOVE_NORMAL
}

/// Presents keep pace with the display when CPU raster threads are busy on Windows.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn interactive() {
    use rune_win32::Win32::System::Threading::{
        GetCurrentThread, GetThreadPriority, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
    };
    const _: () = assert!(THREAD_PRIORITY_ABOVE_NORMAL == WIN32_PRIORITY_ABOVE_NORMAL);
    // SAFETY: queries and optionally raises only the calling worker thread's own priority;
    // `THREAD_PRIORITY_ERROR_RETURN` (`i32::MAX`) fails `should_raise_win32_priority`, so
    // errors and already-elevated priorities are left untouched.
    unsafe {
        let thread = GetCurrentThread();
        if should_raise_win32_priority(GetThreadPriority(thread)) {
            SetThreadPriority(thread, THREAD_PRIORITY_ABOVE_NORMAL);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn android_priority_raises_toward_urgent_display_with_display_fallback_without_downgrade() {
        let mut attempts = Vec::new();
        let got = raise_android_priority(Some(0), |target| {
            attempts.push(target);
            true
        });
        assert_eq!(got, Some(ANDROID_PRIORITY_URGENT_DISPLAY));
        assert_eq!(attempts, vec![ANDROID_PRIORITY_URGENT_DISPLAY]);

        attempts.clear();
        let got = raise_android_priority(Some(0), |target| {
            attempts.push(target);
            target == ANDROID_PRIORITY_DISPLAY
        });
        assert_eq!(got, Some(ANDROID_PRIORITY_DISPLAY));
        assert_eq!(
            attempts,
            vec![ANDROID_PRIORITY_URGENT_DISPLAY, ANDROID_PRIORITY_DISPLAY]
        );

        attempts.clear();
        let got = raise_android_priority(Some(10), |target| {
            attempts.push(target);
            false
        });
        assert_eq!(got, None);
        assert_eq!(
            attempts,
            vec![ANDROID_PRIORITY_URGENT_DISPLAY, ANDROID_PRIORITY_DISPLAY]
        );

        for inherited in [-10, ANDROID_PRIORITY_URGENT_DISPLAY] {
            attempts.clear();
            let got = raise_android_priority(Some(inherited), |target| {
                attempts.push(target);
                true
            });
            assert_eq!(got, None);
            assert!(attempts.is_empty());
        }

        for inherited in [-6, ANDROID_PRIORITY_DISPLAY] {
            attempts.clear();
            let got = raise_android_priority(Some(inherited), |target| {
                attempts.push(target);
                false
            });
            assert_eq!(got, None);
            assert_eq!(attempts, vec![ANDROID_PRIORITY_URGENT_DISPLAY]);
        }

        attempts.clear();
        let got = raise_android_priority(None, |target| {
            attempts.push(target);
            target == ANDROID_PRIORITY_DISPLAY
        });
        assert_eq!(got, Some(ANDROID_PRIORITY_DISPLAY));
        assert_eq!(
            attempts,
            vec![ANDROID_PRIORITY_URGENT_DISPLAY, ANDROID_PRIORITY_DISPLAY]
        );
    }

    #[test]
    fn win32_priority_raises_toward_above_normal_without_downgrade_or_error_write() {
        assert!(should_raise_win32_priority(-2));
        assert!(should_raise_win32_priority(-1));
        assert!(should_raise_win32_priority(0));
        assert!(!should_raise_win32_priority(WIN32_PRIORITY_ABOVE_NORMAL));
        assert!(!should_raise_win32_priority(2));
        assert!(!should_raise_win32_priority(15));
        assert!(!should_raise_win32_priority(i32::MAX));
    }
}
