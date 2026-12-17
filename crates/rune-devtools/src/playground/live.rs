//! [`Live`] and [`LiveCore`]: a window's playground while it runs, and the requests that move it.

use super::*;

/// An own-state story (`Story<P>`, type-erased) together with its live stage while open.
#[doc(hidden)] pub struct OwnedStory {
    #[doc(hidden)] pub story: Box<dyn OwnStory>,
    #[doc(hidden)] pub stage: Option<Box<dyn Any>>,
}

/// Precomputed `S`-independent story metadata used by the list, side column, navigation and
/// layout without touching the app's state type.
#[doc(hidden)] pub struct StoryMeta {
    #[doc(hidden)] pub path: &'static str,
    #[doc(hidden)] pub group: &'static str,
    #[doc(hidden)] pub name: &'static str,
    #[doc(hidden)] pub layout: Stage,
    #[doc(hidden)] pub frame: Option<(f32, f32)>,
    #[doc(hidden)] pub has_triggers: bool,
    #[doc(hidden)] pub triggers: Vec<(char, &'static str)>,
    #[doc(hidden)] pub variants: Vec<&'static str>,
    #[doc(hidden)] pub side_keys: bool,
    #[doc(hidden)] pub is_live_page: bool,
}

/// Inputs [`Live::new`] extracts from a typed `Playground<S>` and `AppSpec<S>` to build
/// [`LiveCore`] once, non-generically.
#[doc(hidden)] pub struct LiveInit {
    #[doc(hidden)] pub scenes: Vec<&'static str>,
    #[doc(hidden)] pub pages: Vec<(&'static str, Option<Box<dyn OwnStory>>)>,
    #[doc(hidden)] pub triggers: Vec<(usize, char, &'static str)>,
    #[doc(hidden)] pub side_keys: Vec<usize>,
    #[doc(hidden)] pub stages: Vec<(usize, Stage)>,
    #[doc(hidden)] pub variants: Vec<(usize, &'static str)>,
    #[doc(hidden)] pub sizes: Vec<(&'static str, (f32, f32))>,
    #[doc(hidden)] pub shortcut: Option<Shortcut>,
    #[doc(hidden)] pub menu: bool,
    #[doc(hidden)] pub bar: bool,
    #[doc(hidden)] pub show: Option<fn(&str) -> bool>,
    #[doc(hidden)] pub folds: Folds,
    #[doc(hidden)] pub widths: Widths,
    #[doc(hidden)] pub group_order: Vec<&'static str>,
}

/// Narrow boundary through which non-generic [`LiveCore`] request handling reaches the typed
/// scene state and real app state `S`.
#[doc(hidden)] pub trait SceneOps {
    fn real(&self) -> &dyn Any;
    fn keep(&mut self);
    fn clear_scene(&mut self);
    fn build_scene(&mut self, selected: usize, variant: usize, clock: crate::SceneClock) -> crate::SceneSetup;
    fn trigger_scene(&mut self, selected: usize, key: char, now: f64);
}

static REPLAY_ONLY: &[(char, &str)] = &[('r', "Replay")];

fn order_triggers(mut keys: Vec<(char, &'static str)>) -> Vec<(char, &'static str)> {
    if let Some(i) = keys.iter().position(|(k, _)| *k == 'r') {
        keys[..=i].rotate_right(1);
        return keys;
    }
    let mut out = Vec::with_capacity(keys.len() + 1);
    out.push(('r', "Replay"));
    out.extend(keys);
    out
}

/// Non-generic playground UI state, story metadata, navigation, chrome and own-state stages.
///
/// Compiled once in `librune` instead of per app state type `S`; [`Live<S>`] wraps this beside
/// the typed scene/page hooks.
#[doc(hidden)] pub struct LiveCore {
    #[doc(hidden)] pub scene_count: usize,
    #[doc(hidden)] pub stories: Vec<StoryMeta>,
    /// Each story's variant, by its index into scenes then pages, until the playground closes.
    #[doc(hidden)] pub variant: Vec<usize>,
    #[doc(hidden)] pub sizes: Vec<(&'static str, (f32, f32))>,
    #[doc(hidden)] pub shortcut: Option<Shortcut>,
    /// The View menu's item takes the shortcut, so keys here leave it alone.
    #[doc(hidden)] pub menu: bool,
    #[doc(hidden)] pub bar: bool,
    /// Stories, as indices into scenes then pages, in the order the list shows them.
    #[doc(hidden)] pub order: Vec<usize>,
    /// Into scenes then pages.
    #[doc(hidden)] pub selected: usize,
    /// A group header is the list's selection rather than `selected`'s row.
    #[doc(hidden)] pub header: Option<&'static str>,
    /// Groups whose stories the list hides, until the playground closes.
    #[doc(hidden)] pub folded: Vec<&'static str>,
    /// [`Playground::folds`].
    #[doc(hidden)] pub folds: Folds,
    /// [`Playground::widths`].
    #[doc(hidden)] pub widths: Widths,
    /// The column that has the keyboard.
    #[doc(hidden)] pub keyboard: Keyboard,
    /// Whether the playground is showing. While closed, `Live::stage.scene` is `None`.
    #[doc(hidden)] pub open: bool,
    /// Own-state stories by page index (`i - scene_count`); `None` for live pages.
    #[doc(hidden)] pub owned: Vec<Option<OwnedStory>>,
    #[doc(hidden)] pub controls: Controls,
    #[doc(hidden)] pub dark: Option<bool>,
    #[doc(hidden)] pub size: usize,
    #[doc(hidden)] pub reduce_motion: bool,
    #[doc(hidden)] pub time: StageTime,
    #[doc(hidden)] pub pending: Vec<Request>,
    /// Keys the stage's steps pressed with [`Play::press`], until the runtime routes them.
    #[doc(hidden)] pub pressed: Vec<KeyEvent>,
    /// A key a step pressed is being routed: only the stage pages.
    #[doc(hidden)] pub pressing: bool,
    /// How many keys steps have pressed, which a motion gate's run reads as input.
    #[doc(hidden)] pub played: u64,
    /// The clock at the last commit or poll, which triggers start from.
    #[doc(hidden)] pub now: f64,
    /// Bumped by every select and replay, so the new stage's elements start fresh: scroll
    /// offsets, focus and animations don't carry over from the last one.
    #[doc(hidden)] pub generation: u32,
    /// The time scale the app had when the playground opened, which every new stage starts
    /// from and Back restores.
    #[doc(hidden)] pub app_time_scale: f32,
    #[doc(hidden)] pub pending_scene_setup: Option<crate::SceneSetup>,
}

impl LiveCore {
    #[doc(hidden)] pub fn new(init: LiveInit) -> Self {
        let LiveInit { scenes, pages, triggers, side_keys, stages, variants, sizes, shortcut, menu, bar, show, folds, mut widths, group_order } = init;
        let scene_count = scenes.len();
        let mut stories = Vec::with_capacity(scene_count + pages.len());
        for (i, path) in scenes.into_iter().enumerate() {
            let (group, name) = split(path, "Scenes");
            let layout = stages.iter().rev().find(|(s, _)| *s == i).map_or(Stage::Center, |(_, stage)| *stage);
            let keys: Vec<(char, &'static str)> = triggers.iter().filter(|(s, _, _)| *s == i).map(|(_, k, l)| (*k, *l)).collect();
            let has_triggers = !keys.is_empty();
            stories.push(StoryMeta {
                path,
                group,
                name,
                layout,
                frame: None,
                has_triggers,
                triggers: order_triggers(keys),
                variants: variants.iter().filter(|(s, _)| *s == i).map(|(_, label)| *label).collect(),
                side_keys: side_keys.contains(&i),
                is_live_page: false,
            });
        }
        let mut owned = Vec::with_capacity(pages.len());
        for (path, own) in pages {
            let (group, name) = split(path, "Pages");
            match own {
                Some(story) => {
                    let keys = story.triggers();
                    let has_triggers = !keys.is_empty();
                    stories.push(StoryMeta {
                        path,
                        group,
                        name,
                        layout: story.layout(),
                        frame: story.frame(),
                        has_triggers,
                        triggers: order_triggers(keys),
                        variants: story.variants(),
                        side_keys: story.side_keys(),
                        is_live_page: false,
                    });
                    owned.push(Some(OwnedStory { story, stage: None }));
                }
                None => {
                    stories.push(StoryMeta {
                        path,
                        group,
                        name,
                        layout: Stage::Center,
                        frame: None,
                        has_triggers: false,
                        triggers: Vec::new(),
                        variants: Vec::new(),
                        side_keys: false,
                        is_live_page: true,
                    });
                    owned.push(None);
                }
            }
        }
        let controls = Controls { save_widths: widths.save.take(), ..Controls::default() };
        let count = stories.len();
        let mut core = LiveCore {
            scene_count,
            stories,
            variant: vec![0; count],
            sizes,
            shortcut,
            menu,
            bar,
            order: Vec::new(),
            selected: 0,
            header: None,
            folded: Vec::new(),
            folds,
            widths,
            keyboard: Keyboard::default(),
            open: false,
            owned,
            controls,
            dark: None,
            size: 0,
            reduce_motion: false,
            time: StageTime::default(),
            pending: Vec::new(),
            pressed: Vec::new(),
            pressing: false,
            played: 0,
            now: 0.0,
            generation: 0,
            app_time_scale: 1.0,
            pending_scene_setup: None,
        };
        let listed: Vec<usize> = (0..count).filter(|&i| i >= scene_count || show.is_none_or(|show| show(core.path(i)))).collect();
        core.order = core.tree_order(&listed, &group_order);
        core.selected = core.order.first().copied().unwrap_or(0);
        if core.folds.start { core.folded = core.all_groups(); }
        core.load_widths();
        core
    }

    #[doc(hidden)] pub fn is_open(&self) -> bool {
        self.open
    }

    #[doc(hidden)] pub fn count(&self) -> usize {
        self.stories.len()
    }

    #[doc(hidden)] pub fn path(&self, i: usize) -> &'static str {
        self.stories[i].path
    }

    #[doc(hidden)] pub fn group(&self, i: usize) -> &'static str {
        self.stories[i].group
    }

    #[doc(hidden)] pub fn name(&self, i: usize) -> &'static str {
        self.stories[i].name
    }

    #[doc(hidden)] pub fn own(&self) -> Option<(&dyn OwnStory, &dyn Any)> {
        let i = self.selected.checked_sub(self.scene_count)?;
        let own = self.owned.get(i)?.as_ref()?;
        Some((own.story.as_ref(), own.stage.as_deref()?))
    }

    #[doc(hidden)] pub fn own_slot_mut(&mut self, i: usize) -> Option<&mut OwnedStory> {
        let page = i.checked_sub(self.scene_count)?;
        self.owned.get_mut(page)?.as_mut()
    }

    #[doc(hidden)] pub fn is_live_page(&self) -> bool {
        self.stories.get(self.selected).is_some_and(|s| s.is_live_page)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn is_own_page(&self) -> bool {
        self.selected.checked_sub(self.scene_count).and_then(|i| self.owned.get(i)).is_some_and(Option::is_some)
    }

    /// How the stage lays out the open story.
    #[doc(hidden)] pub fn layout(&self) -> Stage {
        self.stories.get(self.selected).map_or(Stage::Center, |s| s.layout)
    }

    /// An overlay story's dashed frame size, if the open story has one.
    #[doc(hidden)] pub fn frame(&self) -> Option<(f32, f32)> {
        self.stories.get(self.selected).and_then(|s| s.frame)
    }

    /// Whether story `i` has triggers of its own, beside R, which the list marks.
    #[doc(hidden)] pub fn has_triggers(&self, i: usize) -> bool {
        self.stories.get(i).is_some_and(|s| s.has_triggers)
    }

    /// The open story's triggers, R's first.
    #[doc(hidden)] pub fn triggers(&self) -> &[(char, &'static str)] {
        match self.stories.get(self.selected) {
            Some(story) => &story.triggers,
            None => REPLAY_ONLY,
        }
    }

    #[doc(hidden)] pub fn request(&mut self, requests: Vec<Request>) {
        self.pending.extend(requests);
    }

    #[doc(hidden)] pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    #[doc(hidden)] pub fn pending_swaps_stage(&self) -> bool {
        self.pending.iter().any(Request::swaps_stage)
    }

    /// Whether the only requests that swap the stage are replays, which keep its story.
    #[doc(hidden)] pub fn pending_replays_only(&self) -> bool {
        self.pending.iter().filter(|r| r.swaps_stage()).all(|r| matches!(r, Request::Replay | Request::Variant(_)))
    }

    #[doc(hidden)] pub fn apply_requests(&mut self, clock: f64, ops: &mut dyn SceneOps) -> bool {
        self.now = clock;
        self.load_folds();
        self.load_widths();
        let mut changed = false;
        for request in std::mem::take(&mut self.pending) {
            changed = true;
            match request {
                Request::Open(name) => self.open_story(name.as_deref(), ops),
                Request::OpenAt(name, variant) => {
                    let name = self.resolve(&name, variant.as_deref());
                    self.open_story(name.as_deref(), ops);
                }
                Request::Close => self.close(ops),
                Request::Toggle if self.open => self.close(ops),
                Request::Toggle => {
                    self.open = true;
                    if self.folds.start { self.reveal(self.selected); }
                    self.select(self.selected, ops);
                }
                Request::Select(i) => {
                    self.reveal(i);
                    self.select(i, ops);
                }
                Request::Replay => self.replay(ops),
                Request::Variant(n) if n < self.variants().len() => {
                    self.variant[self.selected] = n;
                    self.replay(ops);
                }
                Request::Variant(_) => {}
                Request::Keep => ops.keep(),
                Request::Trigger(key) => self.trigger(key, ops),
                Request::Dark(dark) => self.dark = Some(dark),
                Request::Size(i) => self.size = i,
                Request::ReduceMotion(on) => self.reduce_motion = on,
                Request::TimeScale(i) => self.time.set_scale(i),
                Request::Paused(on) => self.time.set_paused(on),
                Request::StepFrame if self.time.is_paused() => self.time.step(),
                Request::StepFrame => {}
                Request::ResetTime => self.time.reset(),
                Request::Header(group) => self.header = Some(group),
                Request::Fold(group, fold) => self.fold(group, fold),
            }
        }
        // Opened on a story whose group is folded, the header stands in for its row.
        self.settle();
        changed
    }

    /// Folds a group, unfolds it, or toggles it. A filter shows every match, so folds wait
    /// until it's cleared. A selection whose row goes moves to the header that hid it.
    #[doc(hidden)] pub fn fold(&mut self, group: &'static str, fold: Option<bool>) {
        if !self.query().is_empty() { return; }
        let folded = self.folded.contains(&group);
        match fold.unwrap_or(!folded) {
            true if !folded => self.refold(|f| f.push(group)),
            false => self.refold(|f| f.retain(|g| *g != group)),
            true => {}
        }
        self.settle();
    }

    /// Story `i`'s row becomes the list's selection, its groups unfolded.
    #[doc(hidden)] pub fn reveal(&mut self, i: usize) {
        self.header = None;
        if i < self.count() {
            let groups = self.groups_of(i);
            self.refold(|f| f.retain(|g| !groups.contains(g)));
        }
    }

    /// The open story's stage made again, then its `'r'` trigger.
    #[doc(hidden)] pub fn replay(&mut self, ops: &mut dyn SceneOps) {
        if self.is_live_page() { return; }
        if let Some(own) = self.own_slot_mut(self.selected) { own.stage = None; }
        self.select(self.selected, ops);
    }

    #[doc(hidden)] pub fn close(&mut self, ops: &mut dyn SceneOps) {
        ops.keep();
        ops.clear_scene();
        self.open = false;
        self.header = None;
        self.moved(Moved::Closed);
        self.controls.filter = crate::TextEdit::default();
        self.variant.iter_mut().for_each(|v| *v = 0);
        for own in self.owned.iter_mut().flatten() { own.stage = None; }
        self.time.clear_steps();
        self.pending_scene_setup = None;
    }

    /// Shows story `i`. A stage made new, as a scene's always is, runs its `'r'` trigger.
    /// Closed, only the selection moves: nothing is staged until the playground opens.
    #[doc(hidden)] pub fn select(&mut self, i: usize, ops: &mut dyn SceneOps) {
        ops.keep();
        if let Some(own) = self.own_slot_mut(self.selected)
            && let Some(stage) = own.stage.as_mut()
        {
            own.story.stop(stage.as_mut());
        }
        self.selected = i.min(self.count().saturating_sub(1));
        if !self.open { return; }
        ops.clear_scene();
        self.generation += 1;
        self.pending_scene_setup = None;
        let scene_clock = crate::SceneClock::from_parts(self.now, 1.0 / 60.0);
        if self.selected < self.scene_count {
            let setup = ops.build_scene(self.selected, self.variant_at(), scene_clock);
            if !setup.is_empty() { self.pending_scene_setup = Some(setup); }
        } else {
            let variant = self.variant_at();
            let Some(own) = self.own_slot_mut(self.selected) else { return };
            if own.stage.is_some() { return; }
            let (stage, setup) = crate::with_scene_setup(|| {
                crate::with_scene_clock(scene_clock, || own.story.init(ops.real(), variant, scene_clock.now))
            });
            own.stage = Some(stage);
            if !setup.is_empty() { self.pending_scene_setup = Some(setup); }
        }
    }

    /// Queues the open story's trigger on `key`, to run at the next poll from now.
    #[doc(hidden)] pub fn trigger(&mut self, key: char, ops: &mut dyn SceneOps) {
        if !self.open { return; }
        let now = self.now;
        if self.selected < self.scene_count {
            ops.trigger_scene(self.selected, key, now);
            return;
        }
        if let Some(own) = self.own_slot_mut(self.selected)
            && let Some(stage) = own.stage.as_mut()
        {
            own.story.trigger(stage.as_mut(), key, now);
        }
    }

    /// Whether `ev` is the shortcut that opens and closes the playground, where no menu item
    /// takes it first.
    #[doc(hidden)] pub fn is_shortcut(&self, ev: &KeyEvent) -> bool {
        !self.menu && self.shortcut.as_ref().is_some_and(|s| s.matches_key(ev))
    }
}

/// The `S`-dependent scene hooks, live page views and active scene stage owned beside [`LiveCore`].
#[doc(hidden)] pub struct TypedStage<S: 'static> {
    /// Live-page views by page index (`i - scene_count`); `None` for own-state stories.
    #[doc(hidden)] pub live_pages: Vec<Option<View<S>>>,
    /// By the scene they're for.
    #[doc(hidden)] pub triggers: Vec<(usize, Trigger<S>)>,
    #[doc(hidden)] pub sides: Vec<(usize, Side<S>)>,
    #[doc(hidden)] pub variants: Vec<(usize, Variant<S>)>,
    #[doc(hidden)] pub init: fn() -> S,
    #[doc(hidden)] pub fresh: Option<fn(&S) -> S>,
    #[doc(hidden)] pub keep: Option<fn(&S, &mut S)>,
    #[doc(hidden)] pub typing: Option<fn(&S) -> bool>,
    /// [`Playground::dark`].
    #[doc(hidden)] pub app_dark: Option<fn(&S) -> bool>,
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub scenes: &'static [(&'static str, fn(&mut S))],
    #[doc(hidden)] pub poll: Option<fn(&mut S, f64, &mut Tx) -> bool>,
    /// The open scene's stage; always `None` while closed or showing a page.
    #[doc(hidden)] pub scene: Option<Box<Staged<S>>>,
}

#[doc(hidden)] pub struct SceneSession<'a, S: 'static> {
    stage: &'a mut TypedStage<S>,
    real: &'a mut S,
}

impl<S: 'static> SceneOps for SceneSession<'_, S> {
    fn real(&self) -> &dyn Any { self.real }

    fn keep(&mut self) {
        if let (Some(keep), Some(scene)) = (self.stage.keep, self.stage.scene.as_deref()) {
            keep(&scene.state, self.real);
        }
    }

    fn clear_scene(&mut self) {
        self.stage.scene = None;
    }

    fn build_scene(&mut self, selected: usize, variant: usize, clock: crate::SceneClock) -> crate::SceneSetup {
        let (_, f) = self.stage.scenes[selected];
        let (init, fresh) = (self.stage.init, self.stage.fresh);
        let variant = self.stage.scene_variant(selected, variant);
        let replay = self.stage.triggers.iter().find(|(i, t)| *i == selected && t.key == 'r').map(|(_, t)| t);
        let (scene, setup) = crate::with_scene_setup(|| {
            crate::with_scene_clock(clock, || {
                let mut s = fresh.map_or_else(init, |fresh| fresh(self.real));
                f(&mut s);
                if let Some(variant) = variant { variant(&mut s); }
                Staged::start(s, replay, clock.now)
            })
        });
        self.stage.scene = Some(Box::new(scene));
        setup
    }

    fn trigger_scene(&mut self, selected: usize, key: char, now: f64) {
        if let Some(scene) = &mut self.stage.scene
            && let Some((_, t)) = self.stage.triggers.iter().find(|(s, t)| *s == selected && t.key == key)
        {
            scene.script.push((now, t.queued()));
        }
    }
}

/// A window's playground while it runs.
#[doc(hidden)] pub struct Live<S: 'static> {
    #[doc(hidden)] pub core: LiveCore,
    #[doc(hidden)] pub stage: TypedStage<S>,
    /// `compose` and `apply_requests`, which the runtime reaches through these so that only an app
    /// that makes a playground (`Live::new`) links the playground's views and requests.
    #[allow(clippy::type_complexity)]
    compose: fn(&Self, &S, fn(&S, &mut Cx<S>) -> El, &mut Cx<S>, (f32, f32)) -> El,
    apply_requests: fn(&mut Self, f64, &mut S) -> bool,
    /// Trait-object casts initialized only in `Live::new`, keeping `Live<S>: PlaygroundDriver`
    /// dead-code-eliminated for apps without a playground.
    as_driver: fn(&Self) -> &dyn crate::runtime::driver::PlaygroundDriver,
    as_driver_mut: fn(&mut Self) -> &mut dyn crate::runtime::driver::PlaygroundDriver,
}

impl<S: 'static> std::ops::Deref for Live<S> {
    type Target = LiveCore;
    #[inline(always)]
    fn deref(&self) -> &LiveCore { &self.core }
}

impl<S: 'static> Live<S> {
    #[doc(hidden)] pub fn new(playground: Playground<S>, spec: &crate::AppSpec<S>, menu: bool) -> Self {
        let (PlaygroundSpec { pages, triggers, sides, stages, sizes, bar, scenes: show, fresh, keep, variants, typing, dark: app_dark, folds, widths, group_order }, shortcut) = playground.0.into_parts::<PlaygroundSpec<S>>();
        let scene_names: Vec<&'static str> = spec.scenes.iter().map(|(name, _)| *name).collect();
        let mut live_pages = Vec::with_capacity(pages.len());
        let mut page_specs = Vec::with_capacity(pages.len());
        for Page { name, kind } in pages {
            match kind {
                Kind::Live(view) => { live_pages.push(Some(view)); page_specs.push((name, None)); }
                Kind::Own(own) => { live_pages.push(None); page_specs.push((name, Some(own))); }
            }
        }
        let mut typed_triggers = Vec::new();
        let mut trigger_meta = Vec::new();
        for (name, t) in triggers {
            if let Some(s) = open::resolve_scene(&scene_names, name) {
                trigger_meta.push((s, t.key, t.label));
                typed_triggers.push((s, t));
            }
        }
        let mut typed_sides = Vec::new();
        let mut side_keys = Vec::new();
        for (name, side) in sides {
            if let Some(s) = open::resolve_scene(&scene_names, name) {
                if matches!(side, Side::Keys(..)) { side_keys.push(s); }
                typed_sides.push((s, side));
            }
        }
        let stages = stages.into_iter().filter_map(|(name, stage)| Some((open::resolve_scene(&scene_names, name)?, stage))).collect();
        let mut typed_variants = Vec::new();
        let mut variant_meta = Vec::new();
        for (name, label, apply) in variants {
            if let Some(s) = open::resolve_scene(&scene_names, name) {
                variant_meta.push((s, label));
                typed_variants.push((s, apply));
            }
        }
        let core = LiveCore::new(LiveInit {
            scenes: scene_names,
            pages: page_specs,
            triggers: trigger_meta,
            side_keys,
            stages,
            variants: variant_meta,
            sizes,
            shortcut,
            menu,
            bar,
            show,
            folds,
            widths,
            group_order,
        });
        Live {
            core,
            stage: TypedStage {
                live_pages,
                triggers: typed_triggers,
                sides: typed_sides,
                variants: typed_variants,
                init: spec.init,
                fresh,
                keep,
                typing,
                app_dark,
                scenes: spec.scenes,
                poll: spec.poll,
                scene: None,
            },
            compose: Self::compose,
            apply_requests: Self::apply_requests,
            as_driver: |live| live,
            as_driver_mut: |live| live,
        }
    }

    /// The open scene's stage.
    #[doc(hidden)] pub fn scene(&self) -> Option<&Staged<S>> {
        self.stage.scene.as_deref()
    }

    #[doc(hidden)] pub fn live_page(&self) -> Option<&View<S>> {
        let i = self.core.selected.checked_sub(self.core.scene_count)?;
        self.stage.live_pages.get(i)?.as_ref()
    }

    /// The window's root: the app's view above the bar, or the playground around its stage.
    #[doc(hidden)] pub fn view(&self, app: &S, view: fn(&S, &mut Cx<S>) -> El, cx: &mut Cx<S>, viewport: (f32, f32)) -> El {
        (self.compose)(self, app, view, cx, viewport)
    }

    /// Applies the requests handlers made since the last commit; true when anything changed.
    #[doc(hidden)] pub fn apply(&mut self, clock: f64, real: &mut S) -> bool { (self.apply_requests)(self, clock, real) }

    fn apply_requests(&mut self, clock: f64, real: &mut S) -> bool {
        let mut ops = SceneSession { stage: &mut self.stage, real };
        self.core.apply_requests(clock, &mut ops)
    }

    #[doc(hidden)] pub fn driver(&self) -> &dyn crate::runtime::driver::PlaygroundDriver {
        (self.as_driver)(self)
    }

    #[doc(hidden)] pub fn driver_mut(&mut self) -> &mut dyn crate::runtime::driver::PlaygroundDriver {
        (self.as_driver_mut)(self)
    }

    /// Resets any open stage without calling `Playground::keep` (so real app state `S` stays
    /// isolated across headless `--plan` shots), selects `story`/`variant`, and queues open.
    fn reset_for_plan_shot(&mut self, story: &str, variant: Option<&str>) -> Result<(), String> {
        let (idx, variant_idx) = self.core.check_story(story, variant)?;
        if let Some(own) = self.core.own_slot_mut(self.core.selected)
            && let Some(stage) = own.stage.as_mut()
        {
            own.story.stop(stage.as_mut());
        }
        self.stage.scene = None;
        for own in self.core.owned.iter_mut().flatten() { own.stage = None; }
        self.core.open = false;
        self.core.header = None;
        self.core.dark = None;
        self.core.size = 0;
        self.core.reduce_motion = false;
        self.core.time.reset();
        self.core.pressed.clear();
        self.core.pending.clear();
        self.core.pending_scene_setup = None;
        self.core.controls.filter = crate::TextEdit::default();
        self.core.variant.fill(0);
        self.core.variant[idx] = variant_idx;
        self.core.pending.push(Request::Open(Some(story.to_owned())));
        Ok(())
    }
}

impl<S: 'static> crate::runtime::driver::PlaygroundDriver for Live<S> {
    fn is_open(&self) -> bool { self.core.is_open() }
    fn check_story(&self, story: &str, variant: Option<&str>) -> Result<(), String> {
        self.core.check_story(story, variant).map(|_| ())
    }
    fn window_size_for_stage(&self, stage: (f32, f32)) -> (f32, f32) {
        self.core.window_size_for_stage(stage)
    }
    fn reset_for_plan_shot(&mut self, story: &str, variant: Option<&str>) -> Result<(), String> {
        Live::reset_for_plan_shot(self, story, variant)
    }
    fn is_shortcut(&self, ev: &KeyEvent) -> bool { self.core.is_shortcut(ev) }
    fn request(&mut self, requests: Vec<Request>) { self.core.request(requests); }
    fn has_pending(&self) -> bool { self.core.has_pending() }
    fn pending_swaps_stage(&self) -> bool { self.core.pending_swaps_stage() }
    fn pending_replays_only(&self) -> bool { self.core.pending_replays_only() }
    fn polls(&self) -> bool { Live::polls(self) }
    fn poll_stage(&mut self, clock: f64, tx: &mut Tx) -> bool { Live::poll_stage(self, clock, tx) }
    fn take_pressed(&mut self) -> Vec<KeyEvent> { self.core.take_pressed() }
    fn pressing(&self) -> bool { self.core.pressing }
    fn set_pressing(&mut self, pressing: bool) { self.core.pressing = pressing; }
    fn app_time_scale(&self) -> f32 { self.core.app_time_scale }
    fn set_app_time_scale(&mut self, scale: f32) {
        self.core.app_time_scale = scale;
        self.core.time.reset_story(scale);
    }
    fn reset_story_time_scale(&mut self) { self.core.time.reset_story(self.core.app_time_scale); }
    fn take_step(&mut self) -> f64 { self.core.time.take_step(self.core.open) }
    fn region(&self) -> Region { self.core.region() }
    fn region_at(&self, x: f32, width: f32) -> Region { self.core.region_at(x, width) }
    fn saw_focus(&self, focus: Option<&str>) -> bool { self.core.saw_focus(focus) }
    fn moved(&mut self, moved: Moved) -> bool { self.core.moved(moved) }
    fn nav(&self, ev: &KeyEvent, region: Region) -> Nav { self.core.nav(ev, region) }
    fn side_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool { Live::side_key(self, ev, tx) }
    fn clear_filter(&mut self) -> bool { self.core.clear_filter() }
    fn first_shown(&self) -> Option<usize> { self.core.first_shown() }
    fn first_match(&self) -> Option<usize> { self.core.first_match() }
    fn take_scene_setup(&mut self) -> Option<crate::SceneSetup> { self.core.pending_scene_setup.take() }
}

impl<S: 'static> crate::runtime::driver::PlaygroundLive<S> for Live<S> {
    fn states_ref<'a>(&'a self, app: &'a S) -> StatesRef<'a> { Live::states_ref(self, app) }
    fn view(&self, app: &S, view: fn(&S, &mut Cx<S>) -> El, cx: &mut Cx<S>, viewport: (f32, f32)) -> El {
        Live::view(self, app, view, cx, viewport)
    }
    fn states<'a>(&'a mut self, app: &'a mut S) -> States<'a> { Live::states(self, app) }
    fn key_state<'a>(&'a mut self, app: &'a mut S) -> Option<&'a mut S> { Live::key_state(self, app) }
    fn stage_hears(&self, app: &S) -> bool { Live::stage_hears(self, app) }
    fn driver(&self) -> &dyn crate::runtime::driver::PlaygroundDriver { Live::driver(self) }
    fn driver_mut(&mut self) -> &mut dyn crate::runtime::driver::PlaygroundDriver { Live::driver_mut(self) }
    fn apply(&mut self, clock: f64, real: &mut S) -> bool { Live::apply(self, clock, real) }
    fn typing(&self, app: &S) -> bool { Live::typing(self, app) }
    fn played(&self) -> u64 { self.core.played }
    fn open_at(&mut self, name: Option<&str>, variant: Option<&str>) -> Result<(), String> {
        self.core.open_at(name, variant)
    }
    fn require_trigger(&self, key: char) -> Request { self.core.require_trigger(key) }
    fn stage_state(&self) -> Option<&dyn Any> { Live::stage_state(self) }
    fn stage_env(&self, app: &S, env: crate::Env) -> Option<crate::Env> { Live::stage_env(self, app, env) }
    fn as_any(&self) -> &dyn Any { self }
}
