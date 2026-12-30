//! The runtime's side of [`App::playground`](crate::App::playground): its keys, its requests,
//! and what a new stage leaves behind.

use rune_el::playground::Request;

use super::*;

/// The story list's filter field.
#[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
#[doc(hidden)] pub const FILTER: &str = "playground-filter";

/// A column of the open playground, as the keyboard sees it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(any(feature = "devtools", any(test, feature = "test-helpers"))), allow(dead_code))]
#[doc(hidden)] pub enum Region {
    #[default]
    List,
    Stage,
    Side,
}

/// What gives a column the keyboard.
#[cfg_attr(not(any(feature = "devtools", any(test, feature = "test-helpers"))), allow(dead_code))]
#[doc(hidden)] pub enum Moved {
    /// A press, or a key that asks for a column: `region` takes the keyboard, and `seen` is the
    /// focus it was made with (`None` when nothing is focused), so the column holds until focus
    /// moves again.
    Give { region: Region, seen: Option<String> },
    /// A key the stage's steps pressed holds `region` for its route. Focus was set aside for
    /// it, so the focus it last saw stays as it was.
    Hold(Region),
    /// The route is over: `region` takes the keyboard again, and `back` is the focus it puts
    /// back. `None` when the key left focus where its handler chose: the next look at focus
    /// gives the keyboard to the column it landed in.
    Resume { region: Region, back: Option<String> },
    /// Focus moved to `focus`, into `region`: none when it left every column or only a hover
    /// moved it, which takes no keys.
    Focus { focus: Option<String>, region: Option<Region> },
    /// Focus moved onto the open story's slot (`true`) or off it.
    Slot(bool),
    /// The playground closed: the list has the keyboard.
    Closed,
}

/// What a key does in the open playground, for the runtime to carry out.
#[cfg_attr(not(any(feature = "devtools", any(test, feature = "test-helpers"))), allow(dead_code))]
#[doc(hidden)] pub enum Nav {
    Pass,
    /// The playground's key, which does nothing here.
    Stay,
    Request(Request),
    /// Focus the side column's first control.
    IntoSide,
    /// The stage takes the keyboard.
    IntoStage,
    /// Focus the story list's filter field.
    Filter,
    /// Focus leaves the side column.
    OutOfSide,
    /// Focus moves this many controls along the side column.
    SideStep(isize),
}

/// Runs `view`, through the hot-patch table in a hot build, unless the frame is rebuilding from
/// the startup code after a patched view panicked.
#[doc(hidden)] pub fn call<X: 'static>(view: fn(&X, &mut Cx<X>) -> El, state: &X, cx: &mut Cx<X>) -> El {
    #[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
    if !crate::runtime::tooling_hooks::hot_originals_only() {
        return subsecond::HotFn::current(view).call((state, cx));
    }
    view(state, cx)
}

impl RuntimeCore {
    /// The node the app's view returned: the first, or with the playground attached, the one
    /// above its bar or on its stage. Root handlers (window focus, paste, file drops) are there.
    #[inline]
    #[doc(hidden)] pub fn app_root(&self) -> usize {
        self.tree.app_root()
    }

    #[inline]
    #[doc(hidden)] pub fn find_app_root(&mut self) {
        self.tree.find_app_root();
    }

    /// Whether node `i` or an ancestor has a key `is` takes.
    #[inline]
    #[doc(hidden)] pub fn under(&self, i: usize, is: impl Fn(&str) -> bool) -> bool {
        self.tree.under(i, is)
    }
}

#[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
impl RuntimeCore {
    /// Moves a Tx's playground requests to the runtime, for the next commit to apply before its
    /// view.
    #[doc(hidden)] pub fn latch_playground(&mut self, app: &mut dyn AppDriver, tx: &mut Tx) {
        let requests = tx.take_cold(|cold| &mut cold.playground);
        if requests.is_empty() { return; }
        // The playground swaps whole views: no fades between them.
        tx.commit = tx.commit.instant();
        let Some(playground) = app.playground_mut() else { return };
        playground.request(requests);
        self.commit.dirty = true;
    }

    /// Clears focus and ephemeral popups while the previous stage is still alive, restores
    /// `time_scale` to the app baseline, resets the playground without invoking `keep`, and
    /// queues `story`/`variant` for the next headless `--plan` shot's frame 0 commit.
    #[doc(hidden)] pub fn prepare_plan_shot(
        &mut self,
        app: &mut dyn AppDriver,
        story: &str,
        variant: Option<&str>,
    ) -> Result<(), String> {
        let was_open = match app.playground() {
            Some(p) => {
                p.check_story(story, variant)?;
                p.is_open()
            }
            None => return Err("--plan requires an enabled App::playground".into()),
        };
        if self.kbd.focus.path().is_some() {
            self.set_focus(app, None, false);
        }
        self.finish_pressing_for_stage(app);
        self.cancel_popups(app);
        self.cancel_file_dialogs(app);
        self.cancel_shares(app);
        self.cancel_auth_sessions(app);
        self.cancel_user_presence(app);
        self.cancel_payments(app);
        if let Some(p) = app.playground_mut() {
            if was_open {
                self.time_scale = p.app_time_scale();
                p.reset_story_time_scale();
            }
            p.reset_for_plan_shot(story, variant)?;
        }
        self.commit.dirty = true;
        Ok(())
    }

    /// Applies queued playground requests. Focus leaves the old stage first, while the states
    /// its fields were built for are still there; a replay keeps it in the side column.
    #[doc(hidden)] pub fn apply_playground(&mut self, app: &mut dyn AppDriver) {
        self.sync_region(app);
        let (has_pending, swaps, replays_only, was_open) = {
            let Some(playground) = app.playground() else { return };
            (playground.has_pending(), playground.pending_swaps_stage(), playground.pending_replays_only(), playground.is_open())
        };
        if !has_pending { return; }
        let keep = replays_only && self.focused_index().is_some_and(|i| self.tree.under(i, |k| k == "playground-side"));
        if swaps && !keep && self.kbd.focus.path().is_some() { self.set_focus(app, None, false); }
        if swaps { self.finish_pressing_for_stage(app); }
        let clock = self.clock;
        if !app.playground_apply(clock) { return; }
        self.commit.clear_memo(&mut self.tree, &mut self.scene);
        if swaps { self.leave_stage(app, was_open); }
        if let Some(setup) = app.playground_mut().and_then(crate::runtime::driver::PlaygroundDriver::take_scene_setup) {
            self.frame.merge_scene_setup(setup);
        }
        // A new stage state gets its first poll on the next frame, as an app's does.
        if app.playground().is_some_and(|p| p.polls()) { self.schedule_wakes([std::time::Duration::ZERO]); }
    }

    /// The old stage's elements, and the pointer's hold on them, go with its state: their
    /// handlers were built for it. Its exits end now, nothing it held hears a release or a
    /// hover ending, and the time scale it set goes back to the app's.
    fn leave_stage(&mut self, app: &mut dyn AppDriver, was_open: bool) {
        let exiting: Vec<_> = self.tree.walk_nodes().map(|(_, n)| n.id).filter(|&id| self.is_exiting(id)).collect();
        for id in exiting { self.scene.unmount(id); }
        self.drop_drag_out_request();
        self.select_step(selectable::phase::Event::Release);
        self.edit.clear_input_click();
        self.stop_drag_edge_scroll();
        self.clear_pointer_for_stage();
        self.host.clear_titlebar();
        let Some(playground) = app.playground_mut() else { return };
        if was_open {
            self.time_scale = playground.app_time_scale();
            playground.reset_story_time_scale();
        } else {
            playground.set_app_time_scale(self.time_scale);
        }
    }

    /// Keys nothing else took: Escape gives the keyboard back to the list from the stage, else
    /// goes Back.
    #[doc(hidden)] pub fn playground_key(&mut self, app: &mut dyn AppDriver, ev: &KeyEvent, one: &mut Tx) -> bool {
        let plain = !ev.mods.cmd && !ev.mods.alt && !ev.mods.ctrl && !ev.mods.shift;
        if ev.key != crate::Key::Escape || !plain || !app.playground().is_some_and(|p| p.is_open()) { return false; }
        self.sync_region(app);
        if app.playground().is_some_and(|p| p.region() != Region::List) { self.focus_list(app); } else { one.close_playground(); }
        true
    }

    /// The playground's own keys, ahead of the stage's `on_key` and focus traversal: its
    /// shortcut, and while it's open, the keys of the column that has the keyboard (see
    /// [`Region`]). A focused text field keeps its keys, and the stage all of its own.
    #[doc(hidden)] pub fn playground_nav(&mut self, app: &mut dyn AppDriver, ev: &KeyEvent, one: &mut Tx) -> bool {
        let Some(shortcut) = app.playground().map(|p| p.is_shortcut(ev)) else { return false };
        if shortcut {
            if !one.key_repeat { one.toggle_playground(); }
            return true;
        }
        // Ahead of fields too: route_key doesn't offer it again.
        if app.playground_typing() && app.has_on_key() && Tx::took(app.on_key(ev, one), one) { return true; }
        if !app.playground().is_some_and(|p| p.is_open()) { return false; }
        self.sync_region(app);
        if self.focused_input().is_some() { return self.filter_key(app, ev, one); }
        if self.on_side_keys() {
            if matches!(ev.key, crate::Key::Escape | crate::Key::Tab) {
                self.focus_list(app);
                return true;
            }
            if app.playground_mut().is_some_and(|p| p.side_key(ev, one)) { return true; }
        }
        let nav = match app.playground() {
            Some(playground) => playground.nav(ev, playground.region()),
            None => return false,
        };
        let side = self.playground_side();
        let at = self.kbd.focus.path().filter(|_| !self.kbd.focus.hovered()).and_then(|f| side.iter().position(|p| p == f));
        match nav {
            Nav::Pass => false,
            Nav::Stay => true,
            Nav::Request(request) => {
                let trigger = matches!(request, Request::Trigger(_) | Request::Replay);
                if !(trigger && one.key_repeat) { one.cold_mut().playground.push(request); }
                true
            }
            Nav::IntoSide => {
                if let Some(first) = side.first() { self.set_focus(app, Some(first.clone()), true); }
                self.give_region(app, Region::Side);
                true
            }
            Nav::IntoStage => {
                self.set_focus(app, None, true);
                self.give_region(app, Region::Stage);
                true
            }
            Nav::Filter => {
                let Some(path) = self.tree.key_path(FILTER) else { return false };
                self.set_focus(app, Some(path), true);
                true
            }
            Nav::OutOfSide => {
                self.focus_list(app);
                true
            }
            Nav::SideStep(_) if side.is_empty() => true,
            Nav::SideStep(by) => {
                let n = side.len() as isize;
                let to = match at {
                    Some(at) => (at as isize + by).rem_euclid(n),
                    None if by > 0 => 0,
                    None => n - 1,
                };
                let path = side[to as usize].clone();
                self.set_focus(app, Some(path.clone()), true);
                one.cold_mut().scroll_to.push(crate::runtime::ScrollReveal::into_view(None, path));
                true
            }
        }
    }

    /// Keys in a focused text field. In the list's filter, ↓ goes down into the matches, onto
    /// the first; Return goes to the list on the first match, if the selection isn't one; and
    /// Esc empties it, then goes to the list. Every other key edits it, and every other field
    /// keeps all its keys.
    fn filter_key(&mut self, app: &mut dyn AppDriver, ev: &KeyEvent, one: &mut Tx) -> bool {
        use crate::Key::*;
        let plain = !ev.mods.alt && !ev.mods.ctrl && !ev.mods.cmd && !ev.mods.shift;
        if self.focused_index().and_then(|i| self.tree.node(i).key.as_deref()) != Some(FILTER) || !plain { return false; }
        let Some(playground) = app.playground_mut() else { return false };
        let to = match ev.key {
            Escape if playground.clear_filter() => {
                self.commit.dirty = true;
                return true;
            }
            Down => playground.first_shown(),
            Enter => playground.first_match(),
            Escape => None,
            _ => return false,
        };
        if let Some(i) = to { one.cold_mut().playground.push(Request::Select(i)); }
        self.set_focus(app, None, true);
        true
    }

    /// The list takes the keyboard back: focus leaves the stage or the side column.
    fn focus_list(&mut self, app: &mut dyn AppDriver) {
        self.set_focus(app, None, true);
        self.give_region(app, Region::List);
    }

    /// Gives `region` the keyboard, redrawing the columns' focus.
    fn give_region(&mut self, app: &mut dyn AppDriver, region: Region) {
        let focus = self.kbd.focus.owned();
        let Some(playground) = app.playground_mut() else { return };
        if playground.moved(Moved::Give { region, seen: focus }) { self.commit.dirty = true; }
    }

    /// A press in the open playground gives its column the keyboard.
    #[doc(hidden)] pub fn playground_pointer_down(&mut self, app: &mut dyn AppDriver, x: f32) {
        let width = self.viewport.0;
        let Some(region) = app.playground().filter(|p| p.is_open()).map(|p| p.region_at(x, width)) else { return };
        self.give_region(app, region);
    }

    /// Focus that moved into a column since the last look gives that column the keyboard: a
    /// field focused in the stage, Tab into the side column. Focus a hover moved (a menu-like
    /// row under the pointer) is passed over, and so is focus leaving: the column keeps it.
    fn sync_region(&mut self, app: &mut dyn AppDriver) {
        if app.playground().is_none_or(|p| p.saw_focus(self.kbd.focus.path())) { return; }
        let at = if self.kbd.focus.hovered() { None } else { self.focused_index() };
        let region = at.map(|i| {
            if self.tree.under(i, |k| k == "playground-side") {
                Region::Side
            } else if self.tree.under(i, crate::runtime::tooling_hooks::is_playground_stage) {
                Region::Stage
            } else {
                Region::List
            }
        });
        let focus = self.kbd.focus.owned();
        let Some(playground) = app.playground_mut() else { return };
        if playground.moved(Moved::Focus { focus, region }) { self.commit.dirty = true; }
    }

    /// Polls the open stage, then queues the keys its steps pressed (`Play::press`) behind
    /// the input already waiting, so they route on this frame as a person's keys would.
    #[doc(hidden)] pub fn poll_playground(&mut self, app: &mut dyn AppDriver, clock: f64, one: &mut Tx) -> bool {
        let Some(playground) = app.playground_mut() else { return false };
        let ran = playground.poll_stage(clock, one);
        if ran { self.commit.note_state_mutated(); }
        let pressed = playground.take_pressed();
        for ev in pressed {
            self.trace_event(format_args!("press {:?}", ev.key));
            self.queue_key(ev, true);
        }
        ran
    }

    /// Routes a key a step pressed as [`Runtime::route_key`] routes a person's, with the stage
    /// holding the keyboard. Focus outside the stage (the list's filter, a side control) is set
    /// aside for it, and the keyboard goes back where the person left it.
    #[doc(hidden)] pub fn route_stage_key(&mut self, app: &mut dyn AppDriver, ev: &KeyEvent, one: &mut Tx) -> input::KeyOutcome {
        let Some(region) = app.playground().filter(|p| p.is_open()).map(|p| p.region()) else { return self.route_key(app, ev, false, one) };
        let aside = self.focused_index().filter(|&i| !self.tree.under(i, crate::runtime::tooling_hooks::is_playground_stage)).and_then(|_| self.kbd.focus.set_aside());
        if let Some(p) = app.playground_mut() {
            p.moved(Moved::Hold(Region::Stage));
            p.set_pressing(true);
        }
        let took = self.route_key(app, ev, false, one);
        if let Some(p) = app.playground_mut() { p.set_pressing(false); }
        // Focus goes back only if the key left it where it was: otherwise what it focused stays,
        // and the next look at focus gives that column the keyboard.
        let back = aside.filter(|_| self.kbd.focus.path().is_none());
        let path = back.as_ref().and_then(|aside| match aside {
            focus_machine::Focus::On { path, .. } => Some(path.clone()),
            _ => None,
        });
        let Some(p) = app.playground_mut() else { return took };
        p.moved(Moved::Resume { region, back: path });
        if let Some(aside) = back {
            self.kbd.focus.put_back(aside);
            // A key that blurred it reported the slot off; it's back.
            self.sync_side_focus(app);
        }
        took
    }

    /// The keyboard is on the open story's side controls that take keys (`Story::side_keys`),
    /// whose slot is focusable only then.
    fn on_side_keys(&self) -> bool {
        !self.kbd.focus.hovered() && self.focused_index().is_some_and(|i| self.tree.node(i).key.as_deref().is_some_and(|k| k.starts_with("playground-slot-")))
    }

    /// Tells the keyboard whether the side controls that take keys have focus, so their view
    /// can mark what the keys move; a change rebuilds the view.
    #[doc(hidden)] pub fn sync_side_focus(&mut self, app: &mut dyn AppDriver) {
        let slot = self.on_side_keys();
        if app.playground_mut().is_some_and(|p| p.moved(Moved::Slot(slot))) { self.commit.dirty = true; }
    }

    /// The paths of the focusable controls in the playground's side column, in order.
    fn playground_side(&self) -> Vec<String> {
        self.tree.walk_present().filter(|&i| self.can_focus(i) && self.tree.under(i, |k| k == "playground-side")).map(|i| self.tree.node(i).path.to_string()).collect()
    }
}

#[cfg(not(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers"))))]
impl RuntimeCore {
    #[inline(always)]
    #[doc(hidden)] pub fn latch_playground(&mut self, _: &mut dyn AppDriver, _: &mut Tx) {}

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline(always)]
    #[doc(hidden)] pub fn prepare_plan_shot(
        &mut self,
        _: &mut dyn AppDriver,
        _: &str,
        _: Option<&str>,
    ) -> Result<(), String> {
        Err("--plan requires an enabled App::playground".into())
    }

    #[inline(always)]
    #[doc(hidden)] pub fn apply_playground(&mut self, _: &mut dyn AppDriver) {}

    #[inline(always)]
    #[doc(hidden)] pub fn playground_key(&mut self, _: &mut dyn AppDriver, _: &KeyEvent, _: &mut Tx) -> bool {
        false
    }

    #[inline(always)]
    #[doc(hidden)] pub fn playground_nav(&mut self, _: &mut dyn AppDriver, _: &KeyEvent, _: &mut Tx) -> bool {
        false
    }

    #[inline(always)]
    #[doc(hidden)] pub fn playground_pointer_down(&mut self, _: &mut dyn AppDriver, _: f32) {}

    #[inline(always)]
    #[doc(hidden)] pub fn poll_playground(&mut self, _: &mut dyn AppDriver, _: f64, _: &mut Tx) -> bool {
        false
    }

    #[inline(always)]
    #[doc(hidden)] pub fn route_stage_key(&mut self, app: &mut dyn AppDriver, ev: &KeyEvent, one: &mut Tx) -> input::KeyOutcome {
        self.route_key(app, ev, false, one)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn sync_side_focus(&mut self, _: &mut dyn AppDriver) {}
}

impl<S: 'static> Runtime<S> {
    /// Attaches a live playground to this runtime and keeps `has_playground` in sync.
    #[cfg_attr(not(any(feature = "devtools", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn attach_playground(&mut self, live: impl driver::PlaygroundLive<S> + 'static) {
        self.hooks.playground = Some(Box::new(live));
        self.tree.attach_playground();
    }
}

#[cfg(any(feature = "devtools", any(test, feature = "test-helpers")))]
impl<S: 'static> Runtime<S> {
    /// Opens the playground at `story` (its `"Group/Name"` path, its name, or its path's
    /// `slug`), on `variant` (by number from 1, or by name) if given,
    /// as `--playground NAME --variant V` and [`Tx::open_playground_at`] do. Like a handler's
    /// [`Tx::open_playground`], it applies on a frame; this one takes
    /// two that advance no time, so on return the stage is made and the steps its `'r'`
    /// trigger runs at once have run. Steps queued with `Play::after` run as later frames
    /// reach them. Opening the story already open makes a scene's stage again, and a story's
    /// only with a variant.
    ///
    /// Panics without a playground (see [`App::headless_runtime`](crate::App::headless_runtime)),
    /// or when it has no such story or variant, listing those it has.
    pub fn open_playground(&mut self, story: &str, variant: Option<&str>) {
        let live = self.hooks.playground.as_mut().expect(NO_PLAYGROUND);
        live.open_at(Some(story), variant).unwrap_or_else(|e| panic!("{e}"));
        self.settle_playground(Request::Open(Some(story.to_owned())));
    }

    /// Runs the open story's trigger on `key`, as its letter or its button in the side column
    /// does: `'r'` makes the stage again and replays. As with [`Runtime::open_playground`],
    /// its first step has run on return, and its `Play::after` steps wait for their frames.
    ///
    /// Panics when the playground isn't open, or its story has no trigger on `key`.
    pub fn playground_trigger(&mut self, key: char) {
        let live = self.hooks.playground.as_ref().expect("the playground isn't open: call Runtime::open_playground first");
        let request = live.require_trigger(key);
        self.settle_playground(request);
    }

    /// Queues `request` as a handler does, then takes two frames that advance no time: the
    /// first applies it, the second runs the steps it made due now.
    fn settle_playground(&mut self, request: Request) {
        self.update(move |_, tx| tx.cold_mut().playground.push(request));
        self.frame(0.0);
        self.frame(0.0);
    }

    /// The open story's stage state: a scene's `S`, or a `Story`'s own state. `None` while
    /// the playground is closed, on a `Playground::page` (whose stage is the real state,
    /// `self.state`), or when `P` isn't the stage's type. `self.state` stays the app's real
    /// state throughout.
    pub fn playground_state<P: 'static>(&self) -> Option<&P> {
        self.hooks.playground.as_ref()?.stage_state()?.downcast_ref()
    }

    /// The [`Env`] the open playground stage's view is built with (a story's, a scene's, or a
    /// `Playground::page`'s): `self.env` with `system_dark` set from the stage's appearance
    /// switch (or `Playground::dark` before the switch is toggled). `None` when no playground
    /// is attached or while the playground is closed.
    ///
    /// A [`Compositor`](crate::compose::Compositor) drawing over marks on the stage can read
    /// `f.rt.playground_env().unwrap_or(f.rt.env()).system_dark` so its ink follows the stage's
    /// appearance instead of only the host window's.
    pub fn playground_env(&self) -> Option<Env> {
        self.hooks.playground.as_ref()?.stage_env(&self.state, self.env)
    }

    /// The element keyed or pathed `key` on the open story's stage, as of the last frame: its
    /// rect, text, role and the rest. The playground's list and side column aren't searched;
    /// [`Runtime::find`] and [`Runtime::elements`] see the whole window.
    pub fn playground_element(&self, key: &str) -> Option<ElementInfo> {
        if !self.hooks.playground.as_ref().is_some_and(|p| p.driver().is_open()) {
            return None;
        }
        let all = self.elements();
        let i = stage_element(&all, key)?;
        all.into_iter().nth(i)
    }
}

#[cfg(any(feature = "devtools", any(test, feature = "test-helpers")))]
const NO_PLAYGROUND: &str = "this runtime has no playground: build it with App::headless_runtime from an App whose App::playground is enabled";

/// The index in `all` of the element keyed or pathed `key` on the stage, not exiting.
#[cfg(any(feature = "devtools", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub fn stage_element(all: &[ElementInfo], key: &str) -> Option<usize> {
    let named = |i: &usize| !all[*i].exiting && (all[*i].key.as_deref() == Some(key) || all[*i].path == key);
    let in_stage = |i: &usize| {
        std::iter::successors(Some(*i), |&j| all[j].parent)
            .any(|j| all[j].key.as_deref().is_some_and(crate::runtime::tooling_hooks::is_playground_stage))
    };
    (0..all.len()).filter(named).find(in_stage)
}
