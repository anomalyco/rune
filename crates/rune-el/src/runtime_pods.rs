//! Pure runtime PODs, validators, thread-local foreground capture state, and titlebar `El`
//! builders shared between `rune-el` and `rune`.

#![forbid(unsafe_code)]

pub mod titlebar;

/// App configuration normalization helpers.
pub mod app {
    /// Normalizes a wheel-notch scroll distance (window points per line/notch): positive finite
    /// values override the platform default; zero, negative, NaN, and infinite values normalize
    /// to `None` (platform default).
    #[inline]
    pub fn normalize_wheel_line(points: f32) -> Option<f32> {
        (points.is_finite() && points > 0.0).then_some(points)
    }

    /// Normalizes a wake-rate cap (Hz) for `El::reveal` word fades: finite positive values clamp
    /// to at least `1.0` Hz, while zero, negative, NaN and infinite values normalize to `0.0`
    /// (uncapped display rate).
    #[inline]
    pub fn normalize_reveal_fps(fps: f32) -> f32 {
        if fps.is_finite() && fps > 0.0 {
            fps.max(1.0)
        } else {
            0.0
        }
    }
}

/// Headless foreground hand-off request capture PODs and thread-local lease.
pub mod foreground {
    use std::cell::RefCell;

    /// A foreground hand-off request recorded on the current thread during headless runs or tests
    /// (drained via `Runtime::take_foreground_requests`).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum ForegroundRequest {
        /// `allow_foreground` was called for a specific process ID (`Some(pid)`) or any process
        /// (`None`, corresponding to Win32 `ASFW_ANY`).
        AllowProcess(Option<u32>),
        /// `bring_window_to_front` was called with a Win32 `HWND` value (`isize`).
        BringWin32WindowToFront(isize),
    }

    struct CaptureSlot {
        #[cfg(any(test, feature = "test-support"))]
        scoped_depth: usize,
        headless_runtimes: usize,
        requests: Vec<ForegroundRequest>,
    }

    thread_local! {
        static CAPTURE: RefCell<CaptureSlot> = const {
            RefCell::new(CaptureSlot {
                #[cfg(any(test, feature = "test-support"))]
                scoped_depth: 0,
                headless_runtimes: 0,
                requests: Vec::new(),
            })
        };
    }

    /// RAII lease held by `HostState` while a standalone or headless `Runtime` is alive on the
    /// creating thread.
    ///
    /// Arming on `Runtime::new` / `Runtime::with_text` / `App::headless_runtime` (and disarming on
    /// drop) enables deterministic thread-local capture even in downstream test crates that
    /// compile `rune` without `cfg(test)`, while native windowed hosts keep an unarmed lease so OS
    /// Win32 calls dispatch normally.
    pub struct HeadlessForegroundLease {
        armed: bool,
    }

    impl HeadlessForegroundLease {
        /// Creates an unarmed lease that does not enable thread-local capture.
        #[inline]
        pub const fn unarmed() -> Self {
            Self { armed: false }
        }

        /// Increments the thread-local headless runtime capture count if not already armed.
        #[inline]
        pub fn arm(&mut self) {
            if !self.armed {
                CAPTURE.with(|slot| {
                    slot.borrow_mut().headless_runtimes += 1;
                });
                self.armed = true;
            }
        }

        /// Decrements the thread-local headless runtime capture count if currently armed.
        #[inline]
        pub fn disarm(&mut self) {
            if self.armed {
                CAPTURE.with(|slot| {
                    let mut slot = slot.borrow_mut();
                    slot.headless_runtimes = slot.headless_runtimes.saturating_sub(1);
                });
                self.armed = false;
            }
        }
    }

    impl Drop for HeadlessForegroundLease {
        fn drop(&mut self) {
            self.disarm();
        }
    }

    /// Drains and returns all [`ForegroundRequest`]s captured on the current thread.
    pub fn take_requests() -> Vec<ForegroundRequest> {
        CAPTURE.with(|slot| std::mem::take(&mut slot.borrow_mut().requests))
    }

    /// Appends a [`ForegroundRequest`] to the current thread's capture buffer.
    pub fn record_request(request: ForegroundRequest) {
        CAPTURE.with(|slot| slot.borrow_mut().requests.push(request));
    }

    /// Whether the current thread has an armed headless lease or active test capture scope.
    pub fn is_thread_capturing() -> bool {
        CAPTURE.with(|slot| {
            let slot = slot.borrow();
            #[cfg(any(test, feature = "test-support"))]
            if slot.scoped_depth > 0 {
                return true;
            }
            slot.headless_runtimes > 0
        })
    }

    /// Number of armed [`HeadlessForegroundLease`] guards currently alive on this thread.
    #[cfg(any(test, feature = "test-support"))]
    pub fn headless_runtime_count() -> usize {
        CAPTURE.with(|slot| slot.borrow().headless_runtimes)
    }

    /// Runs `f` inside an isolated thread-local foreground capture scope, returning `f`'s output
    /// and every [`ForegroundRequest`] recorded on the current thread during `f`.
    ///
    /// Any outer captured requests are saved and restored when `f` returns or unwinds.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_capture<R>(f: impl FnOnce() -> R) -> (R, Vec<ForegroundRequest>) {
        struct Guard {
            saved: Vec<ForegroundRequest>,
        }

        impl Drop for Guard {
            fn drop(&mut self) {
                let saved = std::mem::take(&mut self.saved);
                CAPTURE.with(|slot| {
                    let mut slot = slot.borrow_mut();
                    slot.scoped_depth = slot.scoped_depth.saturating_sub(1);
                    slot.requests = saved;
                });
            }
        }

        let saved = CAPTURE.with(|slot| {
            let mut slot = slot.borrow_mut();
            slot.scoped_depth += 1;
            std::mem::take(&mut slot.requests)
        });
        let guard = Guard { saved };
        let out = f();
        let captured = take_requests();
        drop(guard);
        (out, captured)
    }
}

/// Pure input classification state machines and PODs.
pub mod input {
    use rune_core::input_scope::press_activation::PlatformActivation;

    use crate::PressActivation;

    /// Per-window focus/press state for classifying [`PressActivation`].
    ///
    /// A window starts [`Self::Unfocused`] until it reports focus (`WindowEvent::Focused(true)`).
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub enum WindowFocusActivation {
        /// The window has not reported focus, or has lost focus.
        #[default]
        Unfocused,
        /// The window gained focus and has not yet handled a mouse press since.
        JustFocused,
        /// The window is focused and has already handled at least one mouse press since gaining
        /// focus.
        Focused,
    }

    impl WindowFocusActivation {
        /// Updates window focus state from a host `WindowEvent::Focused(focused)` transition.
        #[inline]
        pub fn on_focus(&mut self, focused: bool) {
            *self = match (*self, focused) {
                (_, false) => Self::Unfocused,
                (Self::Unfocused, true) => Self::JustFocused,
                (Self::JustFocused, true) => Self::JustFocused,
                (Self::Focused, true) => Self::Focused,
            };
        }

        /// Classifies a mouse press arriving with `platform`'s word and advances state.
        #[inline]
        pub fn on_mouse_press(&mut self, platform: PlatformActivation) -> PressActivation {
            match *self {
                Self::Unfocused => PressActivation::Activating,
                Self::JustFocused => {
                    *self = Self::Focused;
                    match platform {
                        PlatformActivation::Activating => PressActivation::Activating,
                        PlatformActivation::Ordinary => PressActivation::Ordinary,
                        PlatformActivation::Unknown => PressActivation::Unknown,
                    }
                }
                Self::Focused => match platform {
                    PlatformActivation::Activating => PressActivation::Activating,
                    PlatformActivation::Ordinary | PlatformActivation::Unknown => {
                        PressActivation::Ordinary
                    }
                },
            }
        }
    }
}

/// Native-menu string normalization helpers.
pub mod native_menu {
    /// Normalizes an optional app-menu title (`App::app_menu_title` /
    /// `AppHandle::set_app_menu_title`), trimming surrounding whitespace and treating empty or
    /// whitespace-only strings as `None`.
    #[inline]
    pub fn normalize_app_menu_title(title: Option<&str>) -> Option<&str> {
        title.map(str::trim).filter(|s| !s.is_empty())
    }
}

/// Overlay sizing type alias and rect hit helper.
pub mod overlay {
    /// Optional `(min_size, max_size)` logical-point bounds for a content-sized root.
    pub type SizeLimits = (Option<(f32, f32)>, Option<(f32, f32)>);

    /// Returns whether `(x, y)` lies inside the half-open `[left, top, right, bottom]` rectangle.
    #[inline]
    pub fn contains(rect: [f32; 4], x: f32, y: f32) -> bool {
        x >= rect[0] && y >= rect[1] && x < rect[2] && y < rect[3]
    }
}
