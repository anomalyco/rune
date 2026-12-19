//! Subtree-scoped [`Kit`] themes: [`KitEnv`], [`KitTheme`], and the [`KitCx`] extension trait for
//! [`rune::Cx`].

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

use rune::{Color, Cx, HourCycle, Provided};

use super::ext::KitExtensions;
use super::kit::Kit;
use super::text_scale::sanitize_env_scale;

/// Maximum number of recent [`KitEnv`] snapshots cached per [`KitTheme`].
const BUILT: usize = 4;

/// What a [`KitTheme`] builds a [`Kit`] for: the window's appearance where the view reads
/// [`KitCx::kit`]. Read it from a view with [`KitEnv::of`], or build one with [`KitEnv::new`] for
/// a test or preview.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct KitEnv {
    /// [`rune::Cx::system_dark`]: the window's appearance, after any scheme the app forces.
    pub dark: bool,
    /// [`rune::theme::blends_srgb`]: the blend mode translucent tokens resolve for.
    pub srgb_blend: bool,
    /// [`rune::Cx::system_increased_contrast`].
    pub increased_contrast: bool,
    /// [`rune::Cx::accent`]: the system accent for this appearance.
    pub accent: Color,
    /// [`rune::Cx::system_text_scale`]: the window's system text scale factor (`1.0` by default).
    pub text_scale: f32,
    /// [`rune::Cx::system_hour_cycle`]: the window's system 12/24-hour clock preference
    /// ([`HourCycle::H24`] by default in [`Self::new`]).
    pub hour_cycle: HourCycle,
    /// [`rune::Cx::touch_controls`]: whether the window is using coarse touch targets (`false` by
    /// default in [`Self::new`]).
    pub touch_controls: bool,
}

impl KitEnv {
    /// `dark`, blending in sRGB, without increased contrast, with the default system accent,
    /// a `1.0` text scale, and [`HourCycle::H24`].
    pub fn new(dark: bool) -> Self {
        Self {
            dark,
            srgb_blend: true,
            increased_contrast: false,
            accent: rune::SystemAccent::default().accent(dark),
            text_scale: 1.0,
            hour_cycle: HourCycle::H24,
            touch_controls: false,
        }
    }

    /// The environment of the window `cx` is building.
    pub fn of<S>(cx: &Cx<S>) -> Self {
        Self {
            dark: cx.system_dark(),
            srgb_blend: rune::theme::blends_srgb(),
            increased_contrast: cx.system_increased_contrast(),
            accent: cx.accent(),
            text_scale: sanitize_env_scale(cx.system_text_scale()),
            hour_cycle: cx.system_hour_cycle(),
            touch_controls: cx.touch_controls(),
        }
    }

    /// Sets [`Self::srgb_blend`].
    #[inline]
    pub fn srgb_blend(mut self, on: bool) -> Self {
        self.srgb_blend = on;
        self
    }

    /// Sets [`Self::increased_contrast`].
    #[inline]
    pub fn increased_contrast(mut self, on: bool) -> Self {
        self.increased_contrast = on;
        self
    }

    /// Sets [`Self::accent`].
    #[inline]
    pub fn accent(mut self, accent: Color) -> Self {
        self.accent = accent;
        self
    }

    /// Sets [`Self::text_scale`]. Non-finite, zero, or negative values fall back to `1.0`.
    #[inline]
    pub fn text_scale(mut self, scale: f32) -> Self {
        self.text_scale = sanitize_env_scale(scale);
        self
    }

    /// Sets [`Self::hour_cycle`].
    #[inline]
    pub fn hour_cycle(mut self, cycle: HourCycle) -> Self {
        self.hour_cycle = cycle;
        self
    }

    /// Sets [`Self::touch_controls`].
    #[inline]
    pub fn touch_controls(mut self, on: bool) -> Self {
        self.touch_controls = on;
        self
    }
}

type Build = Rc<dyn Fn(&KitEnv) -> Rc<Kit>>;

struct Source {
    build: Build,
    text_scale: Option<f32>,
    touch_controls: Option<bool>,
    extensions: KitExtensions,
    built: RefCell<Vec<(KitEnv, Rc<Kit>)>>,
}

/// A [`Kit`] that follows the window: a function from [`KitEnv`] to [`Kit`], built lazily for each
/// environment and cached for the four most recently used ones.
///
/// Hold a `KitTheme` in app state and pass it to [`KitCx::with_kit`] around the part of the view
/// it styles (the whole window, a sidebar with its own theme, or a live theme preview); views
/// inside read it with [`KitCx::kit`].
///
/// Cloning a `KitTheme` is cheap and shares both its cache and its identity. Dropping the last
/// clone frees every `Kit` it cached. Constructing a new `KitTheme` — even with identical colours
/// — assigns a fresh id so memos and virtual rows built under it rebuild.
#[derive(Clone)]
pub struct KitTheme(Provided<Source>);

impl fmt::Debug for KitTheme {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KitTheme")
            .field("id", &self.0.id())
            .field("cached", &self.0.built.borrow().len())
            .finish()
    }
}

impl KitTheme {
    /// Builds a kit on demand for each [`KitEnv`]. `build` runs inside [`rune::theme::with_blend`]
    /// for `env.srgb_blend`.
    pub fn new(build: impl Fn(&KitEnv) -> Kit + 'static) -> Self {
        Self::from_source(
            Rc::new(move |env| {
                let mut kit = build(env);
                if kit.metrics.hour_cycle.is_none() {
                    kit.metrics.hour_cycle = Some(env.hour_cycle);
                }
                if kit.metrics.touch_controls.is_none() {
                    kit.metrics.touch_controls = Some(env.touch_controls);
                }
                Rc::new(kit)
            }),
            None,
            None,
            KitExtensions::new(),
        )
    }

    /// Returns the exact same `Kit` in every environment.
    pub fn fixed(kit: Kit) -> Self {
        let kit = Rc::new(kit);
        Self::from_source(Rc::new(move |_| kit.clone()), None, None, KitExtensions::new())
    }

    fn from_source(
        build: Build,
        text_scale: Option<f32>,
        touch_controls: Option<bool>,
        extensions: KitExtensions,
    ) -> Self {
        Self(Provided::new(Source {
            build,
            text_scale,
            touch_controls,
            extensions,
            built: RefCell::new(Vec::with_capacity(BUILT)),
        }))
    }

    /// Rune's neutral kit for the window's appearance, applying [`Kit::increased_contrast`] when
    /// requested. [`KitCx::kit`] falls back to this outside any [`KitCx::with_kit`] scope.
    pub fn neutral() -> Self {
        Self::new(|env| {
            let kit = Kit::neutral(env.dark);
            if env.increased_contrast { kit.increased_contrast() } else { kit }
        })
    }

    /// Returns a new `KitTheme` (with a fresh identity for memo invalidation) that applies
    /// [`Kit::with_text_scale`] with `scale` to every kit built by `self`.
    pub fn with_text_scale(&self, scale: f32) -> Self {
        Self::from_source(
            Rc::clone(&self.0.build),
            Some(scale),
            self.0.touch_controls,
            self.0.extensions.clone(),
        )
    }

    /// Returns a new `KitTheme` (with a fresh identity for memo invalidation) that applies
    /// [`Kit::with_touch_controls`] with `touch` to every kit built by `self`.
    pub fn with_touch_controls(&self, touch: bool) -> Self {
        Self::from_source(
            Rc::clone(&self.0.build),
            self.0.text_scale,
            Some(touch),
            self.0.extensions.clone(),
        )
    }

    /// Returns a new `KitTheme` (with a fresh identity for memo invalidation) that attaches
    /// `value` via [`Kit::with_ext`] to every kit built by `self`.
    pub fn with_ext<T: Send + Sync + 'static>(&self, value: T) -> Self {
        let mut extensions = self.0.extensions.clone();
        extensions.insert(value);
        Self::from_source(Rc::clone(&self.0.build), self.0.text_scale, self.0.touch_controls, extensions)
    }

    /// Unique, never-reused identity backing memo and virtual-row invalidation.
    #[inline]
    pub fn id(&self) -> u64 {
        self.0.id()
    }

    /// Returns the kit for `env`, building and caching it if it is not among the four most recent
    /// environments (LRU).
    pub fn kit(&self, env: &KitEnv) -> Rc<Kit> {
        let mut built = self.0.built.borrow_mut();
        if let Some(i) = built.iter().position(|(e, _)| e == env) {
            if i > 0 {
                built[..=i].rotate_right(1);
            }
            return built[0].1.clone();
        }
        drop(built);
        let kit = rune::theme::with_blend(env.srgb_blend, || {
            let base = (self.0.build)(env);
            if self.0.text_scale.is_none()
                && self.0.touch_controls.is_none()
                && self.0.extensions.is_empty()
            {
                return base;
            }
            let mut kit = match self.0.text_scale {
                Some(scale) => base.with_text_scale(scale),
                None => Kit::clone(&base),
            };
            if let Some(touch) = self.0.touch_controls {
                kit.metrics.touch_controls = Some(touch);
            }
            if !self.0.extensions.is_empty() {
                kit.extensions.merge(&self.0.extensions);
            }
            Rc::new(kit)
        });
        let mut built = self.0.built.borrow_mut();
        if let Some(i) = built.iter().position(|(e, _)| e == env) {
            built[i] = (*env, kit.clone());
            if i > 0 {
                built[..=i].rotate_right(1);
            }
        } else {
            if built.len() == BUILT {
                built.pop();
            }
            built.push((*env, kit.clone()));
            built.rotate_right(1);
        }
        kit
    }
}

rune_core::tls::thread_local! {
    // Immutable default `KitTheme::neutral()` singleton; derived kits are keyed by `KitEnv` inside.
    static NEUTRAL: KitTheme = KitTheme::neutral();
}

/// Extension trait on [`rune::Cx`] for scoping and reading a [`KitTheme`] across part of the view
/// tree.
pub trait KitCx {
    /// Returns the [`Kit`] of the innermost [`Self::with_kit`] around this build for the window's
    /// current [`KitEnv`], or a cached [`KitTheme::neutral`] kit outside any `with_kit` scope.
    fn kit(&self) -> Rc<Kit>;

    /// Runs `build` with `theme` as the innermost scoped theme.
    fn with_kit<R>(&mut self, theme: &KitTheme, build: impl FnOnce(&mut Self) -> R) -> R;
}

impl<S> KitCx for Cx<S> {
    fn kit(&self) -> Rc<Kit> {
        let env = KitEnv::of(self);
        match self.provided::<Source>() {
            Some(source) => KitTheme(source).kit(&env),
            None => NEUTRAL.with(|theme| theme.kit(&env)),
        }
    }

    fn with_kit<R>(&mut self, theme: &KitTheme, build: impl FnOnce(&mut Self) -> R) -> R {
        self.provide(&theme.0, build)
    }
}

#[cfg(test)]
#[path = "theme_tests.rs"]
mod tests;