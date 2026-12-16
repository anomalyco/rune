//! `El::on_scroll_offset` and declarative `ScrollChromeDriver`: telling a scroll viewport's
//! watcher and kit scrollbar where this frame scrolled it, after the frame's scrolling steps and
//! before it draws, so live values set from it show in the same frame.
use super::*;
use crate::machine::Effects;
use crate::runtime::scroll_mode::{self, Event as ModeEvent};

use rune_el::runtime::scroll_watch::SCROLL_WATCH_STATE;

/// Inside an [`El::on_scroll_offset`](crate::El::on_scroll_offset) callback: whether a hand
/// moved this viewport's scroll offset (`scrolled`: the wheel, keys, a drag, their momentum or
/// an app's instant jump, but not following its bottom as content grows, a glide such as
/// `Tx::scroll_to_bottom`, or an anchor holding what's on screen), whether this frame ran an instant or settled
/// commit (`instant`), and the runtime's unscaled clock (`now`, the same clock [`Tx::clock`](crate::Tx::clock)
/// publishes).
#[doc(hidden)]
pub fn scroll_watch_state() -> (bool, bool, f64) { rune_el::runtime::scroll_watch::scroll_watch_state() }

enum PendingTell {
    Observer(
        std::rc::Rc<dyn Fn(crate::ScrollPos)>,
        crate::ScrollPos,
        bool,
    ),
    Return(std::rc::Rc<dyn crate::present::ScrollChromeDriver>, crate::ScrollPos, usize),
    Chrome(
        std::rc::Rc<dyn crate::present::ScrollChromeDriver>,
        crate::ScrollPos,
        bool,
        bool,
    ),
}

#[inline]
fn viewport_scroll_pos(
    n: &Node,
    scene: &Scene,
    offset: [f32; 2],
    max: [f32; 2],
    source: crate::ScrollSource,
) -> crate::ScrollPos {
    let viewport = [n.local.w, n.local.h];
    // The presented rect is snapped to the pixel grid; only a spring moves it further.
    let drawn = scene.presented(n.id).map_or(viewport, |p| {
        let near = |drawn: f32, target: f32| {
            if (drawn - target).abs() > 0.05 {
                drawn
            } else {
                target
            }
        };
        [near(p.rect.w, viewport[0]), near(p.rect.h, viewport[1])]
    });
    let direction = match n.flow() {
        crate::el::Flow::Ltr => crate::Direction::Ltr,
        crate::el::Flow::Rtl => crate::Direction::Rtl,
    };
    crate::ScrollPos::from_parts(offset, max, viewport, drawn, direction, source)
}

impl RuntimeCore {
    /// Builds the canonical [`crate::ScrollPos`] reported for scroll viewport node `i` at
    /// `(offset_x, offset_y)` and `source`.
    #[inline]
    pub(in crate::runtime) fn build_viewport_scroll_pos(
        &self,
        i: usize,
        offset: [f32; 2],
        max: [f32; 2],
        source: crate::ScrollSource,
    ) -> crate::ScrollPos {
        viewport_scroll_pos(&self.tree.nodes[i], &self.scene, offset, max, source)
    }

    /// A keep resolves against drawn geometry. Refresh just the thumb before the
    /// compensated draw, without taking scroll input or calling observers again.
    pub(in crate::runtime) fn project_kept_chrome(&mut self, instant: bool) -> bool {
        let mut changed = false;
        let lists = self.node_lists();
        for &i in &lists.on_scroll_offset {
            let n = &self.tree.nodes[i];
            if n.hidden() { continue; }
            let Some(driver) = n.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.scroll_chrome.as_ref()) else { continue };
            let Some(st) = self.scroll.scrolls.get_mut(&n.id) else { continue };
            let prev = st.chrome_watch.told;
            let source = prev.map_or(crate::ScrollSource::None, |old| old.source);
            let offset = [st.x.offset as f32, st.offset as f32 + st.slack.height()];
            let max = [st.x.max as f32, st.max as f32];
            let at = viewport_scroll_pos(n, &self.scene, offset, max, source);
            if prev.is_some_and(|old| same_geometry(old, at)) {
                continue;
            }
            // Drivers without a geometry-only path still need the corrected offset
            // this frame. Fall back per driver, without replaying user callbacks.
            if !driver.project_kept_scroll(at) {
                let prev_ctx = SCROLL_WATCH_STATE.replace((false, instant, self.clock));
                driver.on_normal_scroll(at, false, instant, self.clock);
                SCROLL_WATCH_STATE.set(prev_ctx);
            }
            st.chrome_watch.note_pose_told(at);
            changed = true;
        }
        changed
    }

    // Only needed when the return interrupts a thumb length spring. The
    // binding holds its goal; read the last painted slot relative to its track.
    fn drawn_thumb_slot(&self, viewport: usize) -> Option<[f32; 2]> {
        // The scene already advanced the independent spring this tick. Use
        // the previous paint, matching IDs even if a row just remounted.
        let owner = self.tree.nodes[viewport].parent()?;
        let path = crate::child_path(&self.tree.nodes[owner].path, "scroll-bar");
        let painted = |path: &str| {
            let id = self.tree.id_of_path(path)?;
            let i = self.tree.index_of_id(id)?;
            if self.tree.built_ids.get(i) == Some(&id) { Some(i) }
            else { self.tree.built_ids.iter().position(|&old| old == id) }
        };
        let track = painted(&path)?;
        let slot = painted(&crate::child_path(&path, "thumb-slot"))?;
        let a = self.paint.drawn.get(track)?;
        let b = self.paint.drawn.get(slot)?;
        let scale = self.paint.drawn_scale_at(track);
        (scale > 1e-4 && b[3] > 0.0).then(|| [(b[1] - a[1]) / scale, b[3] / scale])
    }

    /// Calls each viewport's `on_scroll_offset` (and declarative `scroll_chrome`) whose offset or
    /// extent moved, that is new, or whose handler/driver is; true when it called any.
    pub(in crate::runtime) fn tell_scroll_offsets(&mut self, instant: bool) -> bool {
        let now = self.clock;
        let mut expired_hold = false;
        let mut calls: Vec<PendingTell> = Vec::new();
        let coast_id = match self.pointer.touch_scroll() {
            Some(super::touch::TouchScroll::Coasting { id, .. }) => Some(id),
            _ => None,
        };
        let lazy_arm_vp = self.lazy_pose_arm_viewport();
        let (wants_pose_arm, armed_root, captured_root) = self
            .paint
            .present
            .as_deref()
            .map_or((false, None, None), |b| {
                (
                    b.wants_lazy_pose_arm(),
                    b.armed_pose_layer().map(|a| a.root_node),
                    (b.contents.len() == 1).then(|| b.contents[0].root_node),
                )
            });
        let lists = self.node_lists();
        for &i in &lists.on_scroll_offset {
            let n = &self.tree.nodes[i];
            if n.hidden() {
                continue;
            }
            let obs = n.handlers.get().and_then(|h| h.on_scroll_offset.as_ref());
            let chrome = n
                .cold
                .get()
                .and_then(|c| c.rare.get())
                .and_then(|r| r.scroll_chrome.as_ref());
            if obs.is_none() && chrome.is_none() {
                continue;
            }
            let phased_for_vp = chrome.is_some() && self.scroll.wheel_phased_carries(n.id, now);
            let Some(st) = self.scroll.scrolls.get_mut(&n.id) else {
                continue;
            };
            let wheel_active = st.mode.wheel().is_some();
            let (by_hand, source) = match scroll_mode::step(&mut st.mode, ModeEvent::Take)
                .into_iter()
                .next()
            {
                Some(scroll_mode::Effect::Tell { by_hand, source }) => (by_hand, source),
                None => (false, crate::ScrollSource::None),
            };
            let offset = [st.x.offset as f32, st.offset as f32 + st.slack.height()];
            let max = [st.x.max as f32, st.max as f32];
            let at = viewport_scroll_pos(n, &self.scene, offset, max, source);
            // Preserve canonical delivery order: user `on_scroll_offset` runs strictly before kit chrome.
            if let Some(f) = obs {
                for effect in step(
                    &mut st.watch,
                    Event::Seen {
                        at,
                        handler: Some(f),
                        by_hand,
                    },
                ) {
                    let Effect::Tell { at, scrolled } = effect;
                    calls.push(PendingTell::Observer(f.clone(), at, scrolled));
                }
            }
            if let Some(c) = chrome {
                let pose_for_vp = armed_root == Some(n.id)
                    || (wants_pose_arm
                        && (lazy_arm_vp == Some(n.id) || captured_root == Some(n.id)));
                let suppress_glide = by_hand
                    || wheel_active
                    || phased_for_vp
                    || coast_id == Some(n.id)
                    || pose_for_vp;
                expired_hold |= c.poll_expired_pose_hold(now);
                for effect in step_chrome(&mut st.chrome_watch, at, c, by_hand) {
                    let Effect::Tell { at, scrolled } = effect;
                    // This driver follows the viewport directly, including when
                    // a retained layer is armed. It never starts a length spring.
                    if !by_hand && !scrolled && !phased_for_vp && coast_id != Some(n.id)
                        && st.mode.returning_to_end(st.max)
                        && matches!(at.source, crate::ScrollSource::Programmatic | crate::ScrollSource::None)
                    {
                        calls.push(PendingTell::Return(c.clone(), at, i));
                        continue;
                    }
                    calls.push(PendingTell::Chrome(
                        c.clone(),
                        at,
                        scrolled,
                        scrolled || suppress_glide,
                    ));
                }
            }
        }
        for call in &calls {
            match call {
                PendingTell::Observer(f, at, scrolled) => {
                    let prev_ctx = SCROLL_WATCH_STATE.replace((*scrolled, instant, now));
                    f(*at);
                    SCROLL_WATCH_STATE.set(prev_ctx);
                }
                PendingTell::Return(c, at, i) => {
                    let prev_ctx = SCROLL_WATCH_STATE.replace((false, instant, now));
                    c.on_return_scroll(*at, instant, now, &|| self.drawn_thumb_slot(*i));
                    SCROLL_WATCH_STATE.set(prev_ctx);
                }
                PendingTell::Chrome(c, at, scrolled, suppress_glide) => {
                    let prev_ctx = SCROLL_WATCH_STATE.replace((*scrolled, instant, now));
                    c.on_normal_scroll(*at, *suppress_glide, instant, now);
                    SCROLL_WATCH_STATE.set(prev_ctx);
                }
            }
        }
        !calls.is_empty() || expired_hold
    }
}

/// What a viewport's `El::on_scroll_offset` has been told, and which of its handlers heard it.
#[derive(Clone, Debug, Default)]
pub(in crate::runtime) struct Watch {
    /// Where the viewport stood when the handler was last told.
    told: Option<crate::ScrollPos>,
    /// The handler that was told, held weakly: a rebuilt view's new handler hears where the
    /// viewport stands, though it didn't move. A weak reference keeps the old handler's
    /// allocation alive, so a later handler can't be built at its address and pass for it.
    handler: Option<std::rc::Weak<dyn Fn(crate::ScrollPos)>>,
}

/// Independent delivery state for a viewport's declarative [`crate::present::ScrollChromeDriver`].
#[derive(Clone, Default)]
pub(in crate::runtime) struct ChromeWatch {
    told: Option<crate::ScrollPos>,
    driver: Option<std::rc::Weak<dyn crate::present::ScrollChromeDriver>>,
}

impl std::fmt::Debug for ChromeWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChromeWatch")
            .field("told", &self.told)
            .finish_non_exhaustive()
    }
}

impl ChromeWatch {
    #[inline]
    pub(in crate::runtime) fn note_pose_told(&mut self, at: crate::ScrollPos) {
        self.told = Some(at);
    }

    #[inline]
    pub(in crate::runtime) fn clear_told(&mut self) {
        self.told = None;
    }
}

pub(in crate::runtime) enum Event<'a> {
    /// The viewport stands at `at`, its handler is `handler` (None when it has none), and a
    /// hand or an app's instant jump moved it since the last tell (`by_hand`).
    Seen {
        at: crate::ScrollPos,
        handler: Option<&'a std::rc::Rc<dyn Fn(crate::ScrollPos)>>,
        by_hand: bool,
    },
}

#[derive(Debug, PartialEq)]
pub(in crate::runtime) enum Effect {
    /// Call the handler with `at`; `scrolled` says a hand moved it since the last tell.
    Tell {
        at: crate::ScrollPos,
        scrolled: bool,
    },
}

/// Whether two scroll observations have the same viewport geometry, ignoring `source`, so
/// settling `source` back to `ScrollSource::None` on an idle frame never triggers an extra wake
/// or callback.
fn same_geometry(a: crate::ScrollPos, b: crate::ScrollPos) -> bool {
    a.offset == b.offset
        && a.max == b.max
        && a.viewport == b.viewport
        && a.drawn == b.drawn
        && a.direction == b.direction
}

/// Calls the handler when where the viewport stands changed, or when it is a new one that has
/// not heard it: the effect says what to tell it.
pub(in crate::runtime) fn step(watch: &mut Watch, event: Event<'_>) -> Effects<Effect> {
    let Event::Seen {
        at,
        handler,
        by_hand,
    } = event;
    let Some(f) = handler else {
        return Effects::none();
    };
    let prev = watch.told;
    let changed = !prev.is_some_and(|old| same_geometry(old, at));
    let new_handler = !watch
        .handler
        .as_ref()
        .is_some_and(|by| std::ptr::addr_eq(by.as_ptr(), std::rc::Rc::as_ptr(f)));
    if new_handler {
        watch.handler = Some(std::rc::Rc::downgrade(f));
    }
    if !changed && !new_handler {
        return Effects::none();
    }
    watch.told = Some(at);
    let scrolled = by_hand
        && prev.is_some_and(|old| {
            (old.offset[0] - at.offset[0]).abs() > 0.01
                || (old.offset[1] - at.offset[1]).abs() > 0.01
        });
    Effects::one(Effect::Tell { at, scrolled })
}

fn step_chrome(
    watch: &mut ChromeWatch,
    at: crate::ScrollPos,
    driver: &std::rc::Rc<dyn crate::present::ScrollChromeDriver>,
    by_hand: bool,
) -> Effects<Effect> {
    let prev = watch.told;
    let changed = !prev.is_some_and(|old| same_geometry(old, at));
    let new_driver = !watch
        .driver
        .as_ref()
        .is_some_and(|by| std::ptr::addr_eq(by.as_ptr(), std::rc::Rc::as_ptr(driver)));
    if new_driver {
        watch.driver = Some(std::rc::Rc::downgrade(driver));
    }
    if !changed && !new_driver {
        return Effects::none();
    }
    watch.told = Some(at);
    let scrolled = by_hand
        && prev.is_some_and(|old| {
            (old.offset[0] - at.offset[0]).abs() > 0.01
                || (old.offset[1] - at.offset[1]).abs() > 0.01
        });
    Effects::one(Effect::Tell { at, scrolled })
}

#[cfg(test)]
#[path = "watch_tests.rs"]
mod tests;
