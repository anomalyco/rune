//! [`App::playground`](crate::App::playground): a storybook built into the window (⌘⇧D). Its
//! stories, grouped by type, are the app's scenes and its own [`Story`]s and pages. One shows
//! at a time on a plain stage, live and interactive, with a column beside it for that story's
//! triggers and controls. Nothing touches the app's real state.
//!
//! While it's open, handlers in the stage act on the stage's state: a fresh scene state, a
//! story's own state, or the real state for a [`Playground::page`]. Its own controls act on
//! `Controls`, beside it, through `crate::states::States`. The real state keeps polling
//! throughout and is back, untouched, after Back.

use std::any::Any;
use std::rc::Rc;
use std::time::Duration;

use crate::app::tooling_hooks::ErasedPlayground;
use crate::states::{States, StatesRef};
use crate::tok::{self, Theme, radius, type_};
use rune_el::shortcuts::Shortcut;
use crate::{Color, Cx, El, Icon, Key, KeyEvent, OverlaySpec, ScrollSpec, Tx, col, el, icon, row, spacer, text, text_input};

/// The bar's height when the playground is closed, hairline included.
#[doc(hidden)] pub const BAR: f32 = 26.0;
#[doc(hidden)] pub const SIDEBAR: f32 = 200.0;
#[doc(hidden)] pub const SIDE: f32 = 264.0;
#[doc(hidden)] pub const HEADER: f32 = 38.0;
#[doc(hidden)] pub const BAND: f32 = 28.0;
#[doc(hidden)] pub const ROW: f32 = 28.0;
#[doc(hidden)] pub const CONTROL: f32 = 24.0;
#[doc(hidden)] pub use crate::runtime::driver::FILTER;
/// How far each level of the story list indents.
#[doc(hidden)] pub const INDENT: f32 = 12.0;

#[doc(hidden)] pub mod folds;
#[doc(hidden)] pub mod list;
#[doc(hidden)] pub mod live;
#[doc(hidden)] pub mod nav;
#[doc(hidden)] pub mod open;
#[doc(hidden)] pub mod region;
#[doc(hidden)] pub mod stage;
#[doc(hidden)] pub mod story;
#[doc(hidden)] pub mod testing;
#[doc(hidden)] pub mod time;
#[doc(hidden)] pub mod tree;
#[doc(hidden)] pub mod variants;
#[doc(hidden)] pub mod view;
#[doc(hidden)] pub mod widths;

#[doc(hidden)] pub use live::{Live, LiveCore};
use live::{SceneOps, TypedStage};
use folds::Folds;
use widths::Widths;
pub use open::slug;
#[doc(hidden)] pub use region::{Keyboard, Moved, Region};
#[doc(hidden)] pub use stage::call;
pub use stage::{Play, Stage, Step};
use stage::{SCROLL_MARGIN, Staged, Trigger, View, trigger, trigger_tx};
pub use story::Story;
use story::OwnStory;
#[doc(hidden)] pub use crate::runtime::driver::stage_element;
use time::StageTime;
use tree::Row;

/// A storybook for one window, given to [`App::playground`](crate::App::playground):
///
/// ```
/// # use rune::{App, AppSpec, Cx, El, Play, Playground, Story, el};
/// # struct State { devices: Vec<&'static str> }
/// # struct Upload;
/// # impl Upload { fn new() -> Self { Self } }
/// # fn devices(_: &State, _: &mut Cx<State>) -> El { el() }
/// # fn upload(_: &Upload, _: &mut Cx<Upload>) -> El { el() }
/// # fn run(_: &mut Upload, _: &mut Play<'_, Upload>) {}
/// # let spec = AppSpec::new("App", (640.0, 480.0), || State { devices: Vec::new() }, devices);
/// # let _ =
/// App::new(spec).playground(
///     Playground::<State>::new()
///         .page("Lists/Live devices", devices)
///         .trigger("Lists/Many devices", 'a', "Add device", |s, _| s.devices.push("New"))
///         .story(Story::new("Progress/Upload", Upload::new, upload).trigger('r', "Run", run))
///         .sizes(&[("Compact", (360.0, 240.0)), ("Wide", (900.0, 600.0))]),
/// )
/// # ;
/// ```
///
/// Name the app's state, as `Playground::<State>::new()`, when a closure comes before anything
/// that does: `Playground::new().trigger(.., |s, _| ..)` can't infer it (E0282).
///
/// Its stories are the window's `AppSpec::scenes`, then its pages and [`Story`]s, listed under
/// their groups: a `"Group/Name"` name puts a story in a group, and each further `/` nests a
/// group inside it (`"Sidebar/Filter buttons/Compact"`), indented a step, as deep as the path
/// goes. Groups and stories keep the order they first appear in, scenes first, unless
/// [`Playground::group_order`] names the top-level groups to list first;
/// [`Playground::start_folded`] starts them folded. Scenes without a group list under
/// "Scenes", pages and stories under "Pages". A filter field above the list (/ or a click
/// focuses it) narrows it to the stories whose path has every word typed, with their groups
/// unfolded: ↓ goes down into the matches, Return opens the first, and Esc clears it, then
/// leaves.
///
/// A scene opens as a fresh `AppSpec::init` with the scene fn applied (`App::init`'s closure
/// isn't used), polled by `AppSpec::poll` but never given `AppSpec::setup`, so it gets no
/// waker and starts nothing; with [`Playground::fresh`] it starts from the real state instead. Back drops every stage state and returns to the real one.
///
/// Keys, while it's open, go to one column at a time: the story list, the stage or the side
/// column. Its selection takes the accent (a ring for the stage), and the hint under the side
/// column lists its keys. A click in a column gives it the keyboard.
///
/// - **The list** (where it starts): ↑↓ move along it, group headers included, and J K between
///   stories (⌘↑ ⌘↓ to the first and last). On a header ← folds its group, or goes to the group
///   around it once folded, → unfolds it or steps in, and ↵ toggles it, as a click on it does;
///   ← on a story goes to its group. Groups stay folded while the app runs (see
///   [`Playground::folds`] to keep them longer). R replays the story from the start and a
///   trigger's letter runs it. → on a story, or Tab, moves to the side column, ⇧Tab to the
///   stage, and Esc or ⌘⇧D go back to the app.
/// - **The side column**: ↑↓ move between its controls, 1 to 9 pick the story's variant, a
///   trigger's letter runs it, and ←, Tab or Esc go back to the list. Side controls from
///   `side_keys` get every key first, and only Tab and Esc leave them.
/// - **The stage**: every key is the story's, through its focused element or the stage's
///   `AppSpec::on_key`, and Esc it leaves goes back to the list.
///
/// Keys the list and side column leave, ⌘-chords and digits included, go to the stage's
/// `on_key` too, so a story's shortcuts work wherever the keyboard is. From the list, Esc goes
/// to it first, and [`Playground::typing`] gives it every key first. A focused text field
/// keeps all its keys.
pub struct Playground<S: 'static>(#[doc(hidden)] pub ErasedPlayground<S>);

impl<S: 'static> From<Playground<S>> for ErasedPlayground<S> {
    #[inline]
    fn from(playground: Playground<S>) -> Self {
        playground.0
    }
}

/// Concrete configuration fields stored inside [`Playground`]'s type-erased carrier.
#[doc(hidden)] pub struct PlaygroundSpec<S: 'static> {
    #[doc(hidden)] pub pages: Vec<Page<S>>,
    #[doc(hidden)] pub triggers: Vec<(&'static str, Trigger<S>)>,
    #[doc(hidden)] pub sides: Vec<(&'static str, Side<S>)>,
    #[doc(hidden)] pub stages: Vec<(&'static str, Stage)>,
    #[doc(hidden)] pub sizes: Vec<(&'static str, (f32, f32))>,
    #[doc(hidden)] pub bar: bool,
    #[doc(hidden)] pub scenes: Option<fn(&str) -> bool>,
    #[doc(hidden)] pub fresh: Option<fn(&S) -> S>,
    #[doc(hidden)] pub keep: Option<fn(&S, &mut S)>,
    #[doc(hidden)] pub variants: Vec<(&'static str, &'static str, Variant<S>)>,
    #[doc(hidden)] pub typing: Option<fn(&S) -> bool>,
    #[doc(hidden)] pub dark: Option<fn(&S) -> bool>,
    #[doc(hidden)] pub folds: Folds,
    #[doc(hidden)] pub widths: Widths,
    #[doc(hidden)] pub group_order: Vec<&'static str>,
}

impl<S: 'static> Default for Playground<S> {
    fn default() -> Self {
        Self::new()
    }
}

impl<S: 'static> Playground<S> {
    /// No pages, a bar, ⌘⇧D (Ctrl+Shift+D off macOS), and enabled in debug builds only.
    pub fn new() -> Self {
        let shortcut = if cfg!(target_os = "macos") { "Shift+Cmd+D" } else { "Ctrl+Shift+D" };
        Self(ErasedPlayground::from_spec(
            PlaygroundSpec::<S> {
                pages: Vec::new(),
                triggers: Vec::new(),
                sides: Vec::new(),
                stages: Vec::new(),
                sizes: Vec::new(),
                bar: true,
                scenes: None,
                fresh: None,
                keep: None,
                variants: Vec::new(),
                typing: None,
                dark: None,
                folds: Folds::default(),
                widths: Widths::default(),
                group_order: Vec::new(),
            },
            cfg!(debug_assertions),
            shortcut.parse().ok(),
            attach_erased::<S>,
            attach_headless::<S>,
            manifest_erased::<S>,
        ))
    }

    #[doc(hidden)] pub fn inner_mut(&mut self) -> &mut PlaygroundSpec<S> {
        self.0.raw_spec_mut()
    }

    /// A page drawn by `view` from the app's live state. Its handlers change the real state,
    /// and it has no triggers or replay.
    pub fn page(mut self, name: &'static str, view: impl Fn(&S, &mut Cx<S>) -> El + 'static) -> Self {
        self.inner_mut().pages.push(Page { name, kind: Kind::Live(stage::view(view)) });
        self
    }

    /// A story with its own state: see [`Story`].
    pub fn story<P: 'static>(mut self, story: Story<P>) -> Self {
        assert!(story.real().is_none_or(|t| t == std::any::TypeId::of::<S>()), "Story::from_real({:?}) derives from another app state than this playground's", story.name);
        self.inner_mut().pages.push(Page { name: story.name, kind: Kind::Own(Box::new(story)) });
        self
    }

    /// A trigger for the scene named `scene` (its path, or just its name): `key` runs `run` on the scene's stage state, as
    /// its button in the side column does. An `'r'` trigger runs when the scene is chosen and on
    /// each replay, so its motion plays at once. See
    /// [`Story::trigger`].
    pub fn trigger(mut self, scene: &'static str, key: char, label: &'static str, run: impl Fn(&mut S, &mut Play<'_, S>) + 'static) -> Self {
        self.inner_mut().triggers.push((scene, trigger(key, label, run)));
        self
    }

    /// [`Playground::trigger`] with a step that takes just the [`Tx`]. See [`Story::trigger_tx`].
    pub fn trigger_tx(mut self, scene: &'static str, key: char, label: &'static str, run: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.inner_mut().triggers.push((scene, trigger_tx(key, label, run)));
        self
    }

    /// The app's own controls for the scene named `scene` (its path, or just its name), at the
    /// top of the side column, drawn from and acting on the scene's stage state: knobs, say.
    /// See [`Story::side`].
    pub fn side(mut self, scene: &'static str, view: impl Fn(&S, &mut Cx<S>) -> El + 'static) -> Self {
        self.inner_mut().sides.push((scene, Side::Stage(stage::view(view))));
        self
    }

    /// A variant of the scene named `scene` (its path, or just its name): `apply` runs on its
    /// state after the scene fn. See [`Story::variant`].
    pub fn variant(mut self, scene: &'static str, name: &'static str, apply: impl Fn(&mut S) + 'static) -> Self {
        self.inner_mut().variants.push((scene, name, Box::new(apply)));
        self
    }

    /// [`Playground::side`], drawn from the stage and the real state both: to mark the app's
    /// own choice beside the one the stage previews, say, with a control that calls
    /// [`Tx::keep_playground`] to write the preview back through [`Playground::keep`].
    pub fn side_real(mut self, scene: &'static str, view: impl Fn(&S, &S, &mut Cx<S>) -> El + 'static) -> Self {
        self.inner_mut().sides.push((scene, Side::Real(Box::new(view))));
        self
    }

    /// [`Playground::side`] for controls that take keys, for the scene named `scene`. See
    /// [`Story::side_keys`].
    pub fn side_keys(mut self, scene: &'static str, view: impl Fn(&S, bool, &mut Cx<S>) -> El + 'static, key: impl Fn(&mut S, &KeyEvent, &mut Tx) -> bool + 'static) -> Self {
        self.inner_mut().sides.push((scene, Side::Keys(Box::new(view), Box::new(key))));
        self
    }

    /// How the stage lays out the scene named `scene` (its path, or just its name). See
    /// [`Story::stage`].
    pub fn stage(mut self, scene: &'static str, stage: Stage) -> Self {
        self.inner_mut().stages.push((scene, stage));
        self
    }

    /// Which of `AppSpec::scenes` the list shows, by name: `|name| name.contains('/')` keeps
    /// ungrouped scenes to `--scene`. By default, all of them.
    pub fn scenes(mut self, show: fn(&str) -> bool) -> Self {
        self.inner_mut().scenes = Some(show);
        self
    }

    /// Scenes start from `fresh(&real)` rather than `AppSpec::init`, then their scene fn applies:
    /// `|real| real.clone()` previews them on a copy of the app as it is, its waker and handles
    /// included: a wake from another thread polls the stage.
    pub fn fresh(mut self, fresh: fn(&S) -> S) -> Self {
        self.inner_mut().fresh = Some(fresh);
        self
    }

    /// Runs before a scene's stage goes, on R, another story or Back, with the stage and the
    /// real state: what it copies over stays in the app, and the next [`Playground::fresh`]
    /// starts from it, so tuning in the side column sticks.
    pub fn keep(mut self, keep: fn(&S, &mut S)) -> Self {
        self.inner_mut().keep = Some(keep);
        self
    }

    /// While `typing` is true of the stage's state (a scene's, or the real state on a page),
    /// `AppSpec::on_key` gets every key before the playground and focused fields do, letters
    /// and arrows included, and what it refuses goes on as usual: for a view that takes text
    /// itself. A focused Rune field needs none of this; it keeps its keys anyway.
    pub fn typing(mut self, typing: fn(&S) -> bool) -> Self {
        self.inner_mut().typing = Some(typing);
        self
    }

    /// Whether the app is dark, read from its real state, for the playground's bar and chrome
    /// and the stage's appearance until the switch beside it changes it: for an app with its own
    /// light and dark setting. By default, the system's.
    pub fn dark(mut self, dark: fn(&S) -> bool) -> Self {
        self.inner_mut().dark = Some(dark);
        self
    }

    /// Stage sizes offered beside "Window" (the stage fills what the playground leaves).
    pub fn sizes(mut self, sizes: &[(&'static str, (f32, f32))]) -> Self {
        self.inner_mut().sizes = sizes.to_vec();
        self
    }

    /// The shortcut that opens and closes the playground, or `None` for none: by default ⌘⇧D,
    /// Ctrl+Shift+D off macOS. On macOS it's the View menu's Playground item's.
    pub fn shortcut(mut self, shortcut: Option<Shortcut>) -> Self {
        self.0.set_shortcut(shortcut);
        self
    }

    /// The bar along the window's bottom edge that opens the playground. With it, the app lays
    /// out 26 points shorter, as in a window that much shorter. Without it the app's layout is
    /// untouched and the playground opens from its shortcut, the View menu's Playground item,
    /// or [`Tx::open_playground`].
    pub fn bar(mut self, on: bool) -> Self {
        self.inner_mut().bar = on;
        self
    }

    /// Whether the window offers the playground at all; by default only in debug builds.
    pub fn enabled(mut self, on: bool) -> Self {
        self.0.set_enabled(on);
        self
    }
}

/// A scene's side column view, from [`Playground::side`], [`Playground::side_real`] or
/// [`Playground::side_keys`].
#[doc(hidden)] pub enum Side<S: 'static> {
    Stage(View<S>),
    #[allow(clippy::type_complexity)]
    Real(Box<dyn Fn(&S, &S, &mut Cx<S>) -> El>),
    Keys(SideView<S>, SideKey<S>),
}

/// A variant's setup, run on a new stage state.
#[doc(hidden)] pub type Variant<X> = Box<dyn Fn(&mut X)>;

/// A side column view that takes keys, told whether the keyboard is on it.
#[doc(hidden)] pub type SideView<X> = Box<dyn Fn(&X, bool, &mut Cx<X>) -> El>;
/// Its keys: true when it took one.
#[doc(hidden)] pub type SideKey<X> = Box<dyn Fn(&mut X, &KeyEvent, &mut Tx) -> bool>;

#[doc(hidden)] pub struct Page<S: 'static> {
    #[doc(hidden)] pub name: &'static str,
    #[doc(hidden)] pub kind: Kind<S>,
}

#[doc(hidden)] pub enum Kind<S: 'static> {
    Live(View<S>),
    Own(Box<dyn OwnStory>),
}

/// A story's group and name, from its path: everything before the last `/` names its group
/// (`"Sidebar/Filter buttons"`, a group inside "Sidebar"), the rest the story.
#[doc(hidden)] pub fn split(path: &'static str, default: &'static str) -> (&'static str, &'static str) {
    path.rsplit_once('/').unwrap_or((default, path))
}

#[doc(hidden)] pub use rune_el::playground::Request;


#[doc(hidden)] pub use crate::runtime::driver::Nav;

/// The playground's own controls' state: the story list's filter field and column widths. Its
/// other controls change the playground through requests.
#[doc(hidden)] pub struct Controls {
    #[doc(hidden)] pub filter: crate::TextEdit,
    #[doc(hidden)] pub sidebar_w: f32,
    #[doc(hidden)] pub side_w: f32,
    #[doc(hidden)] pub save_widths: Option<Rc<dyn Fn(f32, f32)>>,
}

impl Default for Controls {
    fn default() -> Self {
        Self { filter: Default::default(), sidebar_w: SIDEBAR, side_w: SIDE, save_widths: None }
    }
}

/// `attach`'s signature, for `App::attach_playground`.
#[allow(unused_imports)]
#[doc(hidden)] pub use crate::app::tooling_hooks::AttachPlayground as Attach;

/// Attaches an enabled `playground` to a headless `Runtime` (closed, without macOS menu wiring).
#[doc(hidden)] pub fn attach_headless<S: 'static>(rt: &mut crate::Runtime<S>, playground: ErasedPlayground<S>, spec: &crate::AppSpec<S>) {
    rt.attach_playground(Live::new(Playground(playground), spec, false));
}

#[doc(hidden)] pub fn attach_erased<S: 'static>(
    rt: &mut crate::Runtime<S>,
    playground: Option<ErasedPlayground<S>>,
    spec: &crate::AppSpec<S>,
    open: Option<Option<String>>,
    variant: Option<String>,
    windowed: bool,
) -> Result<(), String> {
    attach(rt, playground.map(Playground), spec, open, variant, windowed)
}

/// Shows `playground` in `rt`'s window when this run offers it: an enabled playground, in a
/// window unless `RUNE_PLAYGROUND=0`, or wherever `--playground` asks for it, headless included,
/// opened at the story it names, on the variant `--variant` names.
#[doc(hidden)] pub fn attach<S: 'static>(rt: &mut crate::Runtime<S>, playground: Option<Playground<S>>, spec: &crate::AppSpec<S>, open: Option<Option<String>>, variant: Option<String>, windowed: bool) -> Result<(), String> {
    let Some(mut playground) = playground.filter(|p| p.0.is_enabled()) else { return Ok(()) };
    if open.is_none() && (!windowed || hidden_by_env()) { return Ok(()); }
    playground.inner_mut().widths.attach_prefs(windowed, &spec.title);
    let mut live = Live::new(playground, spec, windowed && cfg!(target_os = "macos"));
    live.core.queue_launch(open, variant)?;
    rt.attach_playground(live);
    Ok(())
}

/// Window size in points whose open playground stage area matches `stage` for the attached
/// playground's loaded column widths (`None` when no enabled playground is attached).
#[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", all(debug_assertions, feature = "json")))), allow(dead_code))]
#[doc(hidden)] pub fn window_size_for_stage<S: 'static>(rt: &crate::Runtime<S>, stage: (f32, f32)) -> Option<(f32, f32)> {
    rt.hooks.playground.as_deref().map(|live| live.driver().window_size_for_stage(stage))
}

/// `--playground [NAME]`'s optional story name, taking it when the next argument isn't a flag.
#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
#[doc(hidden)] pub fn arg(argv: &[String], i: &mut usize) -> Option<String> {
    let name = argv.get(*i + 1).filter(|v| !v.starts_with("--")).cloned();
    if name.is_some() { *i += 1; }
    name
}

#[doc(hidden)] pub fn hidden_by_env() -> bool {
    rune_core::env::var("RUNE_PLAYGROUND").is_some_and(|v| v == "0")
}

#[doc(hidden)] pub fn offered_by_env() -> bool {
    !hidden_by_env()
}


/// Whether `key` is the stage's, around the story's root.
#[doc(hidden)] pub fn is_stage(key: &str) -> bool {
    key.strip_prefix("playground-stage-").is_some_and(|g| g.parse::<u32>().is_ok())
}

#[doc(hidden)] pub fn manifest_erased<S: 'static>(playground: ErasedPlayground<S>, spec: &crate::AppSpec<S>) -> rune_json::Value {
    manifest(Playground(playground), spec)
}

/// Enumerates registered stories without initializing app state, fonts, a GPU or a window.
#[doc(hidden)] pub fn manifest<S: 'static>(playground: Playground<S>, spec: &crate::AppSpec<S>) -> rune_json::Value {
    let live = Live::new(playground, spec, false);
    rune_json::Value::Array(live.core.order.iter().map(|&i| {
        let s = &live.core.stories[i];
        let triggers: Vec<_> = s.triggers.iter().map(|(k, label)| rune_json::json!([k.to_string(), *label])).collect();
        rune_json::json!({
            "path": s.path, "group": s.group, "name": s.name,
            "layout": match s.layout { Stage::Center => "center", Stage::Scroll => "scroll", Stage::Fill => "fill" },
            "frame": s.frame.map(|(w, h)| [w, h]), "hasTriggers": s.has_triggers, "triggers": triggers,
            "variants": &s.variants, "sideKeys": s.side_keys, "isLivePage": s.is_live_page,
        })
    }).collect())
}
