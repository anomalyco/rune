//! The stage: triggers and their steps on the logical clock, and the state handlers, keys and
//! polls reach while the playground is open.

use super::*;

/// A step a trigger runs, now or later on the logical clock, as a fn: see [`Play::after`].
/// Triggers and `Play::after` take closures too.
pub type Step<X> = fn(&mut X, &mut Play<'_, X>);

/// How the stage lays a story out, from [`Story::stage`] or [`Playground::stage`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum Stage {
    /// Sized as a window sizes its root, to the stage or the size picked beside it, in the
    /// stage's middle.
    #[default]
    Center,
    /// For content taller than the stage: laid out at the stage's width inside a 24 pt margin,
    /// at its own height, from the top, and the stage scrolls.
    Scroll,
    /// Edge to edge across the whole stage, whatever size is picked beside it: for a story the
    /// size of a window.
    Fill,
}

/// [`Stage::Scroll`]'s margin.
#[doc(hidden)] pub const SCROLL_MARGIN: f32 = 24.0;

/// A step queued on a stage, which runs once.
#[doc(hidden)] pub type Queued<X> = Box<dyn FnOnce(&mut X, &mut Play<'_, X>)>;

/// A story's view, or a scene's side view, of state `X`.
#[doc(hidden)] pub type View<X> = Box<dyn Fn(&X, &mut Cx<X>) -> El>;

/// What a trigger's steps get beside their state: the frame's [`Tx`] (`Play` derefs to it),
/// [`Play::after`] for the steps that follow and [`Play::press`] for keys.
pub struct Play<'a, X> {
    tx: &'a mut Tx,
    script: &'a mut Vec<(f64, Queued<X>)>,
    pressed: &'a mut Vec<KeyEvent>,
    now: f64,
}

impl<X> Play<'_, X> {
    /// Runs `step` `secs` after this one, on the runtime's logical clock. Times count from when
    /// this step was due, not from the frame that ran it, so a replay runs the same every time,
    /// headless runs included. Non-finite delays (`NaN`, `±infinity`) never run; negative finite
    /// delays run at once.
    pub fn after(&mut self, secs: f64, step: impl FnOnce(&mut X, &mut Play<'_, X>) + 'static) {
        if !secs.is_finite() { return; }
        let at = self.now + secs.max(0.0);
        if !at.is_finite() { return; }
        self.script.push((at, Box::new(step)));
    }

    /// Drops every step still queued on this stage, a loop's next one included, so a trigger
    /// can take over from a running one; steps queued after it in this step still run. The
    /// stage's state and its running animations are left alone.
    pub fn clear(&mut self) {
        self.script.clear();
    }

    /// When this step was due, on the runtime's clock.
    pub fn now(&self) -> f64 {
        self.now
    }

    /// Presses `key` on the stage, as a person would with the stage holding the keyboard: it
    /// goes the way a real key does, through focus, `on_key` handlers and shortcuts, on the
    /// frame this step runs, after the step's own changes. That frame counts as input, so a
    /// scroll the key asks for moves as one under a hand does. Pass a [`Key`] for a plain key,
    /// or a [`KeyEvent`] for one with modifiers. It stands in for a person's key in the app, so
    /// a letter reaches the app and not the story's triggers: a step that wants another
    /// trigger's behaviour calls that code directly.
    pub fn press(&mut self, key: impl Into<KeyEvent>) {
        self.pressed.push(key.into());
    }
}

impl<X> std::ops::Deref for Play<'_, X> {
    type Target = Tx;
    fn deref(&self) -> &Tx {
        self.tx
    }
}

impl<X> std::ops::DerefMut for Play<'_, X> {
    fn deref_mut(&mut self) -> &mut Tx {
        self.tx
    }
}

/// A trigger: a step on a single-letter key, shown as a button in the side column.
#[doc(hidden)] pub struct Trigger<X> {
    #[doc(hidden)] pub key: char,
    #[doc(hidden)] pub label: &'static str,
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub run: Rc<dyn Fn(&mut X, &mut Play<'_, X>)>,
}

impl<X: 'static> Trigger<X> {
    /// Its step, to queue.
    #[doc(hidden)] pub fn queued(&self) -> Queued<X> {
        let run = self.run.clone();
        Box::new(move |x, play| {
            // The trigger is input even though its step runs in the next frame's poll.
            play.tx.asked_motion = true;
            run(x, play);
        })
    }
}

#[doc(hidden)] pub use crate::runtime::driver::call;

/// `view` as the playground keeps it: called through the hot-patch table in a hot build when
/// it's a fn or a zero-sized closure with no drop glue, as [`call`] does. A closure that captures
/// (or needs drop) runs as built: subsecond would take a pointer-sized one's captures for code,
/// and duplicating a `Drop` ZST would double-drop it on unwind.
#[doc(hidden)] pub fn view<X: 'static>(view: impl Fn(&X, &mut Cx<X>) -> El + 'static) -> View<X> {
    Box::new(move |x, cx| hot_view(&view, x, cx))
}

#[allow(unsafe_code)]
fn hot_view<X: 'static, F: Fn(&X, &mut Cx<X>) -> El + 'static>(view: &F, state: &X, cx: &mut Cx<X>) -> El {
    #[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
    if !crate::hot::originals_only() {
        if let Some(f) = (view as &dyn Any).downcast_ref::<fn(&X, &mut Cx<X>) -> El>() { return call(*f, state, cx); }
        if size_of::<F>() == 0 && !std::mem::needs_drop::<F>() {
            // SAFETY: `view` is a valid, aligned shared reference to an initialized zero-sized `F`
            // with `!std::mem::needs_drop::<F>()`, so `ptr::read` reads zero bytes without
            // aliasing memory or duplicating a `Drop` obligation. The copy is passed directly to
            // the infallible `const fn` `HotFn::current` and immediately wrapped in `ManuallyDrop`
            // before `hot.call(...)`, so the temporary copy is never dropped on normal return or
            // during stack unwind even if `HotFn` itself later acquires drop state.
            let copy = unsafe { std::ptr::read(view) };
            let mut hot = std::mem::ManuallyDrop::new(subsecond::HotFn::current(copy));
            return hot.call((state, cx));
        }
    }
    view(state, cx)
}

#[doc(hidden)] pub fn trigger<X>(key: char, label: &'static str, run: impl Fn(&mut X, &mut Play<'_, X>) + 'static) -> Trigger<X> {
    let key = key.to_ascii_lowercase();
    assert!(!matches!(key, 'j' | 'k'), "J and K move between stories; give the {label:?} trigger another key");
    Trigger { key, label, run: Rc::new(run) }
}

/// A trigger whose step takes just the [`Tx`].
#[doc(hidden)] pub fn trigger_tx<X>(key: char, label: &'static str, run: impl Fn(&mut X, &mut Tx) + 'static) -> Trigger<X> {
    trigger(key, label, move |x: &mut X, play: &mut Play<'_, X>| run(x, play))
}

/// How far past the clock a step can be due and still run on this frame, in seconds.
const DUE_SLACK: f64 = 1e-6;

/// A stage's state and its triggers' queued steps.
#[doc(hidden)] pub struct Staged<X> {
    #[doc(hidden)] pub state: X,
    #[doc(hidden)] pub script: Vec<(f64, Queued<X>)>,
}

impl<X> Staged<X> {
    /// Seed the first view with the replay's time-zero state. Deliver its transaction
    /// and key presses through the normal poll, once the stage has a tree to target.
    #[doc(hidden)] pub fn start(state: X, replay: Option<&Trigger<X>>, now: f64) -> Self
    where X: 'static {
        let mut stage = Self::new(state);
        if let Some(replay) = replay {
            let mut tx = Tx { clock: now, ..Tx::default() };
            let mut pressed = Vec::new();
            stage.script.push((now, replay.queued()));
            stage.run(now, &mut tx, &mut pressed);
            stage.script.insert(0, (now, Box::new(move |_, play| {
                crate::runtime::action::merge(play.tx, tx);
                play.pressed.extend(pressed);
            })));
        }
        stage
    }

    #[doc(hidden)] pub fn new(state: X) -> Self {
        Staged { state, script: Vec::new() }
    }

    /// Runs the steps due by `t`, earliest first, each seeing the time it was due, adding the
    /// keys they press to `pressed`. Asks for a frame when the next one is due.
    #[doc(hidden)] pub fn run(&mut self, t: f64, tx: &mut Tx, pressed: &mut Vec<KeyEvent>) -> bool {
        // The clock is a running sum of frame times, so a step due on a frame can sit a rounding
        // error past it; without the slack a replay later in the clock lands a frame late.
        let t = t + DUE_SLACK;
        let mut ran = false;
        // Bounded, in case steps keep queueing more with no delay.
        for _ in 0..64 {
            let due = self.script.iter().enumerate().filter(|(_, (at, _))| at.is_finite() && *at <= t).min_by(|a, b| a.1.0.total_cmp(&b.1.0)).map(|(i, _)| i);
            let Some(i) = due else { break };
            let (at, step) = self.script.remove(i);
            tx.asked_motion = true;
            step(&mut self.state, &mut Play { tx: &mut *tx, script: &mut self.script, pressed: &mut *pressed, now: at });
            ran = true;
        }
        if let Some(next) = self.script.iter().map(|(at, _)| *at).filter(|at| at.is_finite()).min_by(f64::total_cmp)
            && let Some(wait) = Tx::wake_delay(next, t)
        {
            tx.wake_after(wait);
        }
        ran
    }
}

impl LiveCore {
    /// The keys this frame's steps pressed, to route to the stage, counting them in `played`.
    #[doc(hidden)] pub fn take_pressed(&mut self) -> Vec<KeyEvent> {
        self.played += self.pressed.len() as u64;
        std::mem::take(&mut self.pressed)
    }

    #[doc(hidden)] pub fn own_polls(&self) -> bool {
        self.own().is_some_and(|(own, stage)| own.polls(stage))
    }

    #[doc(hidden)] pub fn poll_own(&mut self, t: f64, tx: &mut Tx) -> bool {
        let Some(i) = self.selected.checked_sub(self.scene_count) else { return false };
        let Some(Some(own)) = self.owned.get_mut(i) else { return false };
        let Some(stage) = own.stage.as_mut() else { return false };
        own.story.poll(stage.as_mut(), t, tx, &mut self.pressed)
    }
}

impl<S: 'static> Live<S> {
    /// What one handler call can reach: the stage's state, or the app's while closed (or on a
    /// live page), and the playground's controls.
    #[doc(hidden)] pub fn states<'a>(&'a mut self, app: &'a mut S) -> States<'a> {
        let app = crate::runtime::handler_state(app);
        if !self.core.open { return States::two(app, &mut self.core.controls); }
        if let Some(scene) = &mut self.stage.scene { return States::two(&mut scene.state, &mut self.core.controls); }
        let stage = self.core.selected.checked_sub(self.core.scene_count)
            .and_then(|i| self.core.owned.get_mut(i)?.as_mut())
            .and_then(|own| Some(own.story.state(own.stage.as_mut()?.as_mut())));
        States::two(stage.unwrap_or(app), &mut self.core.controls)
    }

    #[doc(hidden)] pub fn states_ref<'a>(&'a self, app: &'a S) -> StatesRef<'a> {
        let app = crate::runtime::handler_state_ref(app);
        if !self.core.open { return StatesRef::two(app, &self.core.controls); }
        if let Some(scene) = &self.stage.scene { return StatesRef::two(&scene.state, &self.core.controls); }
        let stage = self.core.selected.checked_sub(self.core.scene_count)
            .and_then(|i| self.core.owned.get(i)?.as_ref())
            .and_then(|own| Some(own.story.state_ref(own.stage.as_deref()?)));
        StatesRef::two(stage.unwrap_or(app), &self.core.controls)
    }

    /// Whether the stage's `App::on_ime` hears the input method now: only while its column has
    /// the keyboard, unless [`Playground::typing`] asks for every key: in the list, a letter may
    /// be J, K or a trigger's.
    #[doc(hidden)] pub fn stage_hears(&self, app: &S) -> bool {
        !self.core.open || self.core.keyboard.region() == Region::Stage || self.typing(app)
    }

    /// The state `AppSpec::on_key` gets: the stage's when it's an app state, none on a story
    /// with its own.
    #[doc(hidden)] pub fn key_state<'a>(&'a mut self, app: &'a mut S) -> Option<&'a mut S> {
        if !self.core.open { return Some(app); }
        if self.core.is_own_page() { return None; }
        match &mut self.stage.scene {
            Some(scene) => Some(&mut scene.state),
            None => Some(app),
        }
    }

    /// Whether [`Playground::typing`] gives the stage's `on_key` every key first.
    #[doc(hidden)] pub fn typing(&self, app: &S) -> bool {
        let Some(typing) = self.stage.typing.filter(|_| self.core.open) else { return false };
        if let Some(scene) = &self.stage.scene { return typing(&scene.state); }
        if self.core.is_own_page() { return false; }
        typing(app)
    }

    #[doc(hidden)] pub fn polls(&self) -> bool {
        if !self.core.open { return false; }
        if let Some(scene) = &self.stage.scene { return self.stage.poll.is_some() || !scene.script.is_empty(); }
        self.core.own_polls()
    }

    /// Polls the stage's state after the app's own poll: its due steps, then `AppSpec::poll`
    /// for a scene or the story's own. The keys the steps press wait in [`LiveCore::take_pressed`].
    #[doc(hidden)] pub fn poll_stage(&mut self, t: f64, tx: &mut Tx) -> bool {
        self.core.now = t;
        if !self.core.open { return false; }
        if let Some(scene) = &mut self.stage.scene {
            let ran = scene.run(t, tx, &mut self.core.pressed);
            return self.stage.poll.is_some_and(|poll| poll(&mut scene.state, t, tx)) || ran;
        }
        self.core.poll_own(t, tx)
    }
}

#[cfg(test)]
#[path = "stage_tests.rs"]
mod stage_tests;
