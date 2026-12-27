//! [`AppSpec`] and scene resolution/application helpers.

use std::borrow::Cow;

use crate::edit::KeyEvent;
use crate::el::{El, Tx};
use crate::runtime::{Cx, Waker};

pub struct AppSpec<S: 'static> {
    pub title: Cow<'static, str>,
    pub size: (f32, f32),
    /// The smallest window the user can resize to, in points (None: 420×400).
    pub min_size: Option<(f32, f32)>,
    /// Stateless initial-state constructor.
    ///
    /// Use [`AppSpec::with_init`], [`AppSpec::with_state`],
    /// [`App::new_with`](crate::App::new_with), [`App::init`](crate::App::init), or
    /// [`App::with_state`](crate::App::with_state) when initial state must capture pre-launch
    /// handles (such as channels, observers, or [`AppHandle`](crate::AppHandle)s) without
    /// thread-local globals; pair with [`AppSpec::without_init`] when `S` has no stateless
    /// constructor.
    pub init: fn() -> S,
    pub view: fn(&S, &mut Cx<S>) -> El,
    /// Named states for snapshots: each modifies the initial state.
    #[allow(clippy::type_complexity)]
    pub scenes: &'static [(&'static str, fn(&mut S))],
    /// Font files replacing the built-in Inter (empty keeps it), and the sans/mono family names
    /// (CSS lists; defaults to `("Inter", "ui-monospace")` on native, where `ui-monospace` stands
    /// for [`Family::SystemMono`](crate::Family::SystemMono)'s families loaded lazily on first
    /// mono use, and `("Inter", "IBM Plex Mono")` on web when `fonts` is empty).
    pub fonts: &'static [&'static [u8]],
    pub families: (&'static str, &'static str),
    /// Called once at startup with a waker other threads use when new data arrives.
    /// With `rune/hot` enabled, also re-runs through the patch table after each live edit
    /// before the view recommits so theme and font edits take effect without a restart.
    pub setup: Option<fn(&mut S, Waker)>,
    /// Called at the start of every frame with seconds since start (virtual when headless;
    /// skipped when a resting timer's poll already stood for it) so background data and timers
    /// can update the tree before input routes. Queued input and event handlers then run;
    /// whenever a non-`live_only` handler runs, `poll` runs again at the same frame clock before
    /// the view commits, alternating with any input `poll` itself queues (`Tx::send_key`) up to
    /// 4 follow-up rounds so work queued in a turn never waits for the next mouse move or wake.
    /// Idle frames, animation-only frames, `Tx::live_only` handlers, layout observers, and apps
    /// without `poll` run no extra poll; call `Tx::request_poll` from a `live_only` handler or
    /// outside a frame when one is still needed. Return true when state changed.
    pub poll: Option<fn(&mut S, f64, &mut Tx) -> bool>,
    /// Keys unhandled by the focused control, or every key while nothing has focus
    /// (`Tx::focused` tells which); true consumes the key. The rune README's "Key routing"
    /// lists the whole order.
    ///
    /// When an unfocused surface such as an app-drawn editor ([`El::ime_cursor`]) or canvas owns
    /// the keyboard while nothing has focus, call [`Cx::keyboard_focus_only`] on each run of
    /// `view` (or [`El::keyboard_focus_only`] per control; opt controls back in with
    /// [`El::focus_on_press`]) so pointer clicks on toolbar controls run `on_press` without taking
    /// focus while keeping them in `Tab` order. Call [`Tx::blur`] from a toolbar control's
    /// `on_press` when a keyboard-navigated activation should also return typing to `on_key` with
    /// `tx.focused().is_none()`.
    pub on_key: Option<fn(&mut S, &KeyEvent, &mut Tx) -> bool>,
}

impl<S: 'static> AppSpec<S> {
    /// The required parts; everything else at its default. Literals that set a few more fields
    /// end with `..AppSpec::new(..)`, so new fields don't break them.
    pub fn new(
        title: impl Into<Cow<'static, str>>,
        size: (f32, f32),
        init: fn() -> S,
        view: fn(&S, &mut Cx<S>) -> El,
    ) -> Self {
        super::ensure_host_hooks();
        AppSpec {
            title: title.into(),
            size,
            min_size: None,
            init,
            view,
            scenes: &[],
            fonts: &[],
            families: ("Inter", "ui-monospace"),
            setup: None,
            poll: None,
            on_key: None,
        }
    }

    /// Like [`Self::new`], for state types initialized via a capturing closure or pre-built value
    /// ([`Self::with_init`], [`Self::with_state`], [`App::new_with`](crate::App::new_with),
    /// [`App::init`](crate::App::init), or [`App::with_state`](crate::App::with_state)) rather
    /// than a stateless `fn() -> S`.
    ///
    /// Launching the resulting spec without supplying an initializer panics with guidance pointing
    /// to those methods.
    pub fn without_init(
        title: impl Into<Cow<'static, str>>,
        size: (f32, f32),
        view: fn(&S, &mut Cx<S>) -> El,
    ) -> Self {
        Self::new(title, size, missing_spec_init::<S>, view)
    }

    /// Converts this spec into an [`App`](crate::App) whose initial state is built by `init`
    /// instead of [`Self::init`], allowing callers to move pre-launch handles into `S` without
    /// thread-local globals. Scenes (`--scene`) and saved-state restoration still apply on top.
    ///
    /// Equivalent to [`App::new_with(self, init)`](crate::App::new_with).
    pub fn with_init(self, init: impl FnOnce() -> S + 'static) -> crate::App<S> {
        crate::App::new_with(self, init)
    }

    /// Converts this spec into an [`App`](crate::App) seeded with an already-constructed `state`
    /// instead of calling [`Self::init`]. Scenes (`--scene`) and saved-state restoration still
    /// apply on top.
    ///
    /// Equivalent to `App::new(self).with_state(state)`.
    pub fn with_state(self, state: S) -> crate::App<S> {
        crate::App::new(self).with_state(state)
    }
}

#[cold]
#[inline(never)]
fn missing_spec_init<S>() -> S {
    panic!(
        "AppSpec::without_init requires a state initializer: supply one with \
         AppSpec::with_init, AppSpec::with_state, App::new_with, App::init, or App::with_state"
    );
}

pub fn initial_state<S: 'static>(spec: &AppSpec<S>, scene: Option<&str>) -> S {
    with_scene(spec, (spec.init)(), scene)
}

/// `state` with the named scene applied.
#[doc(hidden)] pub fn with_scene<S: 'static>(spec: &AppSpec<S>, mut s: S, scene: Option<&str>) -> S {
    apply_scene(spec, &mut s, scene);
    s
}

#[cold]
#[inline(never)]
fn missing_scene_error(name: &str, names: &mut dyn Iterator<Item = &'static str>) -> String {
    let mut out = format!("no scene {name:?}; scenes: ");
    for (i, scene) in names.enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        out.push_str(scene);
    }
    out
}

/// Resolves `name` in `spec.scenes`, returning the scene callback or the CLI error message.
#[doc(hidden)] pub fn resolve_scene<S: 'static>(
    spec: &AppSpec<S>,
    name: &str,
) -> Result<fn(&mut S), String> {
    spec.scenes
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, f)| *f)
        .ok_or_else(|| missing_scene_error(name, &mut spec.scenes.iter().map(|(n, _)| *n)))
}

/// Applies the named scene to `s`, returning an error when `scene` is not in `spec.scenes`.
#[doc(hidden)] pub fn try_apply_scene<S: 'static>(
    spec: &AppSpec<S>,
    s: &mut S,
    scene: Option<&str>,
) -> Result<(), String> {
    if let Some(name) = scene {
        let f = resolve_scene(spec, name)?;
        f(s);
    }
    Ok(())
}

/// Applies the named scene to `s`.
#[doc(hidden)] pub fn apply_scene<S: 'static>(spec: &AppSpec<S>, s: &mut S, scene: Option<&str>) {
    try_apply_scene(spec, s, scene).unwrap_or_else(|e| super::start::die(&e));
}
