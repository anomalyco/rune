//! Logical scene clock and initial hover/focus setup for scene harness and Playground stories.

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

/// Runs `f` (a scene fn, `init`, `setup`, or Playground story) with a fresh scene setup buffer
/// and returns its result alongside any [`scene_hover`] / [`scene_focus`] calls it recorded.
pub(crate) fn with_scene_setup<T>(f: impl FnOnce() -> T) -> (T, SceneSetup) {
    struct Restore(SceneSetup);
    impl Drop for Restore {
        fn drop(&mut self) {
            SCENE_SETUP.with(|cell| *cell.borrow_mut() = std::mem::take(&mut self.0));
        }
    }

    let prev = SCENE_SETUP.with(|cell| std::mem::take(&mut *cell.borrow_mut()));
    let _restore = Restore(prev);
    let out = f();
    let setup = SCENE_SETUP.with(|cell| std::mem::take(&mut *cell.borrow_mut()));
    (out, setup)
}
