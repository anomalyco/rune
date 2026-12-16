//! Logical scene clock and initial hover, focus, and shared-window setup for scene harness and
//! Playground stories.

/// The logical clock a scene fn (`AppSpec::scenes`) builds its state against. `--scene` starts
/// at time zero.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct SceneClock {
    pub now: f64,
    pub dt: f64,
}

thread_local! {
    static SCENE_CLOCK: std::cell::Cell<SceneClock> = const { std::cell::Cell::new(SceneClock { now: 0.0, dt: 0.0 }) };
}

/// Readable from scene fns, `AppSpec::init` and `AppSpec::setup`; zero anywhere else.
pub fn scene_clock() -> SceneClock {
    SCENE_CLOCK.get()
}

/// Runs `f` (a scene fn or `init`) with `clock` as the scene clock.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn with_scene_clock<T>(clock: SceneClock, f: impl FnOnce() -> T) -> T {
    struct Restore(SceneClock);
    impl Drop for Restore {
        fn drop(&mut self) { SCENE_CLOCK.set(self.0); }
    }

    let _restore = Restore(SCENE_CLOCK.replace(clock));
    f()
}

/// Hover and keyboard focus recorded during a scene fn (`AppSpec::scenes`, `AppSpec::init`,
/// `AppSpec::setup`, or a Playground story) via [`scene_hover`] and [`scene_focus`], applied
/// after initial layout and before snapshot capture.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SceneSetup {
    pub(crate) hover: Option<String>,
    pub(crate) focus: Option<(String, bool)>,
}

impl SceneSetup {
    pub(crate) fn is_empty(&self) -> bool {
        self.hover.is_none() && self.focus.is_none()
    }

    pub(crate) fn merge(&mut self, other: Self) {
        if other.hover.is_some() { self.hover = other.hover; }
        if other.focus.is_some() { self.focus = other.focus; }
    }
}

thread_local! {
    static SCENE_SETUP: std::cell::RefCell<SceneSetup> = const {
        std::cell::RefCell::new(SceneSetup { hover: None, focus: None })
    };
}

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    /// Scoped buffer for [`scene_window`] calls. `None` outside any [`with_scene_setup_windows`]
    /// scope so stray calls drop their spec immediately rather than pinning it in TLS.
    static SCENE_WINDOWS: std::cell::RefCell<Option<Vec<Box<dyn std::any::Any>>>> = const {
        std::cell::RefCell::new(None)
    };
}

/// Place the pointer at the shown centre of the element keyed `key` once the scene lays out,
/// settling hover tracks, hover groups and `on_hover_change` before frame 0 renders or snaps.
///
/// Callable from scene fns (`AppSpec::scenes`, `rune-register`, `Playground`), `AppSpec::init`
/// and `AppSpec::setup`; a later call replaces an earlier one. Does nothing if no shown
/// element matches `key`.
pub fn scene_hover(key: impl Into<String>) {
    SCENE_SETUP.with(|cell| cell.borrow_mut().hover = Some(key.into()));
}

/// Focus the element keyed `key` (or its first focusable child or inline link, as
/// [`Tx::focus`](crate::Tx::focus)) once the scene lays out, showing its focus ring when `ring` is `true`.
///
/// Callable from scene fns (`AppSpec::scenes`, `rune-register`, `Playground`), `AppSpec::init`
/// and `AppSpec::setup`; a later call replaces an earlier one. Does nothing if no shown,
/// focusable element matches `key`.
pub fn scene_focus(key: impl Into<String>, ring: bool) {
    SCENE_SETUP.with(|cell| cell.borrow_mut().focus = Some((key.into(), ring)));
}

/// Register a secondary window sharing the app's state `S` so it is hosted before frame 0 and
/// selectable with `--scene <name> --window <key>`.
///
/// Callable from scene fns (`AppSpec::scenes`, `rune-register`), `AppSpec::init` and
/// `AppSpec::setup`. Requested windows open in call order using the same key validation and
/// duplicate-key handling as [`Tx::open_shared_window`](crate::Tx::open_shared_window) and
/// [`AppHandle::open_shared_window`](crate::AppHandle::open_shared_window) (empty keys and keys
/// already open are skipped). If `S` does not match the hosting app's state type, the spec is
/// dropped cleanly (logging in debug builds). Outside a scene setup scope, in Playground previews,
/// and on `wasm32`, the spec is dropped without opening a window.
pub fn scene_window<S: 'static>(spec: crate::SharedWindowSpec<S>) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut spec = Some(spec);
        SCENE_WINDOWS.with(|cell| {
            let mut guard = cell.borrow_mut();
            if let Some(windows) = guard.as_mut()
                && let Some(spec) = spec.take()
            {
                windows.push(Box::new(spec));
            }
        });
        drop(spec);
    }
    #[cfg(target_arch = "wasm32")]
    drop(spec);
}

/// Downcasts type-erased [`scene_window`] specs recorded in a scope to `SharedWindowSpec<S>`,
/// dropping mismatched specs cleanly (logging in debug builds).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn downcast_scene_windows<S: 'static>(
    raw: Vec<Box<dyn std::any::Any>>,
) -> Vec<crate::SharedWindowSpec<S>> {
    let mut out = Vec::with_capacity(raw.len());
    for boxed in raw {
        match boxed.downcast::<crate::SharedWindowSpec<S>>() {
            Ok(spec) => out.push(*spec),
            Err(other) => {
                #[cfg(debug_assertions)]
                eprintln!(
                    "rune: scene_window state type mismatch (expected {})",
                    std::any::type_name::<S>()
                );
                drop(other);
            }
        }
    }
    out
}

/// Runs `f` (a scene fn, `init`, `setup`, or Playground story) with fresh scene setup and
/// shared-window buffers, returning its result alongside any [`scene_hover`] / [`scene_focus`]
/// and [`scene_window`] calls it recorded. Inner buffers are restored and dropped on panic so
/// stray windows never leak across scenes or unwinds.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn with_scene_setup_windows<T>(
    f: impl FnOnce() -> T,
) -> (T, SceneSetup, Vec<Box<dyn std::any::Any>>) {
    struct Restore {
        setup: SceneSetup,
        windows: Option<Vec<Box<dyn std::any::Any>>>,
    }
    impl Drop for Restore {
        fn drop(&mut self) {
            struct RestoreWindows(Option<Vec<Box<dyn std::any::Any>>>);
            impl Drop for RestoreWindows {
                fn drop(&mut self) {
                    let leftover = SCENE_WINDOWS.with(|cell| {
                        std::mem::replace(&mut *cell.borrow_mut(), self.0.take())
                    });
                    drop(leftover);
                }
            }
            let old_setup = SCENE_SETUP.with(|cell| {
                std::mem::replace(&mut *cell.borrow_mut(), std::mem::take(&mut self.setup))
            });
            let _restore_windows = RestoreWindows(self.windows.take());
            let old_windows = SCENE_WINDOWS.with(|cell| cell.borrow_mut().take());
            drop(old_setup);
            drop(old_windows);
        }
    }

    let prev_setup = SCENE_SETUP.with(|cell| std::mem::take(&mut *cell.borrow_mut()));
    let prev_windows = SCENE_WINDOWS.with(|cell| cell.borrow_mut().replace(Vec::new()));
    let _restore = Restore { setup: prev_setup, windows: prev_windows };
    let out = f();
    let setup = SCENE_SETUP.with(|cell| std::mem::take(&mut *cell.borrow_mut()));
    let windows = SCENE_WINDOWS.with(|cell| cell.borrow_mut().take()).unwrap_or_default();
    (out, setup, windows)
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn with_scene_setup_windows<T>(
    f: impl FnOnce() -> T,
) -> (T, SceneSetup, Vec<Box<dyn std::any::Any>>) {
    struct Restore(SceneSetup);
    impl Drop for Restore {
        fn drop(&mut self) {
            let old = SCENE_SETUP.with(|cell| {
                std::mem::replace(&mut *cell.borrow_mut(), std::mem::take(&mut self.0))
            });
            drop(old);
        }
    }

    let prev = SCENE_SETUP.with(|cell| std::mem::take(&mut *cell.borrow_mut()));
    let _restore = Restore(prev);
    let out = f();
    let setup = SCENE_SETUP.with(|cell| std::mem::take(&mut *cell.borrow_mut()));
    (out, setup, Vec::new())
}

/// Runs `f` (a scene fn, `init`, `setup`, or Playground story) with a fresh scene setup buffer
/// and returns its result alongside any [`scene_hover`] / [`scene_focus`] calls it recorded.
/// Any [`scene_window`] specs recorded inside `f` are scoped to `f` and dropped on return or
/// unwind.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn with_scene_setup<T>(f: impl FnOnce() -> T) -> (T, SceneSetup) {
    let (out, setup, windows) = with_scene_setup_windows(f);
    drop(windows);
    (out, setup)
}
