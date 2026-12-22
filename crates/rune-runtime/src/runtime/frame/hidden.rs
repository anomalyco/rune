//! Hidden and covered host wakes, pre-show sizing builds, and post-layout scene setup.
use super::*;


impl RuntimeCore {
    /// Poll an app wake before asking for pixels. Existing frame work still takes the ordinary
    /// path; motion may continue independently when this poll changes nothing.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn app_wake(&mut self, app: &mut dyn AppDriver) -> Option<bool> {
        if !self.rests_but_motion() { return None; }
        let stale = self.poll_alone(app);
        let frame = stale || self.stale() || self.host.window_frame.is_some() || self.host.window_opacity.is_some()
            || self.frame.pending.has_immediate_wake_at(self.clock, self.frame.wall_now_ns(self.clock))
            || self.commit.virtual_fill.resuming(self.clock)
            || self.commit.virtual_items.fill_resuming(self.clock);
        self.resting_wake_frame(frame);
        Some(frame)
    }

    /// Polls a sole due app timer into a staged, un-latched [`Tx`] when `loop_step` just refused
    /// with `"timer due"`, leaving `TimerWake::Asked` armed whenever the poll runs so the
    /// immediately following fallback `frame_step` skips its initial poll unless another armed
    /// deadline comes due first.
    ///
    /// Returns `Some((prev_clock, polled_at))` only when `poll` returned `false` with a strictly
    /// timer-only `Tx` (`Tx::is_timer_only`, default `Commit::Animate`, no `request_poll`, no
    /// end-of-frame/host/effect requests, no immediate or already-due wakes at `now`), `frame.pending`
    /// is also timer-only, and no external runtime/visual state became dirty. On that fast path,
    /// only the `Tx`'s wake entries move into `frame.pending` without calling `latch_after_picks`
    /// or altering `frame.pending.commit`.
    ///
    /// Otherwise merges the raw un-latched `Tx` into `frame.pending` so the immediately following
    /// `frame_step` preserves `Tx::request_poll` for same-frame follow-up polling, defers
    /// `EndOfFrameRequests` until after input, and consumes `Tx::instant` / `Tx::settle` on that
    /// fallback frame alone. Callers must immediately run `frame_step` on `None` or retry failure;
    /// on `Ok`, callers call [`Self::cancel_timer_frame`] so pending future wakes schedule from
    /// `polled_at`.
    #[cfg(not(target_arch = "wasm32"))]
    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn try_poll_due_loop_timer(
        &mut self,
        app: &mut dyn AppDriver,
    ) -> Option<(f64, f64)> {
        let wall = self.wall_clock()?;
        if self.is_panicked()
            || !self.rests_but_motion()
            || self.has_immediate_wake_pending()
            || self.internal_poll_wake_deadline().is_some_and(|d| d <= wall)
            || self.pointer.help_wait_due(wall)
            || self.edit.spell_watch.is_some()
            || self.edit.selectable.edge.running()
            || self.scroll.drag_edge.active()
            || self.pointer.autoscroll_active()
            || self.has_pending_hover_interaction()
            || self.commit.virtual_fill.resuming(wall)
            || self.commit.virtual_items.fill_resuming(wall)
            || self.motion.scroll_hold_wake().is_some_and(|(d, _)| d <= wall)
            || !self.frame.next_wake_deadline(self.clock).is_some_and(|d| d <= wall)
            || app.playground().is_some_and(|p| p.polls())
            || !self.frame.pending.is_timer_only()
        {
            return None;
        }
        let prev_clock = self.clock;
        let commits0 = self.commit.commits;
        let dirty_shapes0 = hooks::paint::has_dirty_versioned_shape(self);
        self.frame.begin_poll_alone();
        self.clock = wall;
        // Apply any pending wake-only edits (such as a keyed-wake cancel from a no-op update)
        // before draining so cancelled wakes cannot fire and due ones are consumed once.
        self.frame.schedule_pending_wakes_from(wall);
        let view_wall_due = self.frame.drain_due_wakes_at(wall);
        if view_wall_due {
            self.commit.dirty = true;
        }
        let mask_wake = self.text.mask_cache_frame(false);
        let mut one = if app.has_poll() {
            let mut tx = self.transaction(app);
            let res = {
                let _poll =
                    crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Poll);
                self.run_poll_step(app, wall, &mut tx, false)
            };
            match res {
                Some(changed) => {
                    if changed {
                        self.commit.dirty = true;
                        self.frame.pending.polled_change = true;
                        self.commit.watch.meter.poll();
                        if !tx.stays_local() {
                            app.notify_state_changed();
                        }
                    }
                    Some((changed, tx))
                }
                None => {
                    drop(tx);
                    if let Some(after) = mask_wake {
                        self.frame.pending.wakes.push(after);
                    }
                    self.commit.dirty = true;
                    app.notify_state_changed();
                    self.resting_wake_frame(true);
                    return None;
                }
            }
        } else {
            None
        };
        let polled_at = self.clock;
        let now = self.now_clock().max(polled_at);
        let wall_now_ns = self.frame.wall_now_ns(now);
        let mask_due = mask_wake.is_some_and(|d| {
            let due = polled_at + d.as_secs_f64();
            d.is_zero() || !polled_at.is_finite() || !now.is_finite() || !due.is_finite() || due <= now
        });
        let timer_only = !view_wall_due
            && !mask_due
            && one.as_mut().is_none_or(|(changed, tx)| {
                !*changed
                    && tx.is_timer_only()
                    && !tx.has_due_wake_at(polled_at, now, wall_now_ns)
            })
            && self.frame.pending.is_timer_only()
            && !self.frame.pending.has_due_wake_at(polled_at, now, wall_now_ns)
            && self.commit.commits == commits0
            && !self.stale()
            && !self.live_pending()
            && !self.has_pending_hover_interaction()
            && self.images.all_shown_current()
            && !self.text_epoch_behind()
            && hooks::paint::has_dirty_versioned_shape(self) == dirty_shapes0
            && !self.commit.virtual_fill.resuming(now)
            && !self.commit.virtual_items.fill_resuming(now)
            && !self.poll_wake_deadline().is_some_and(|d| d <= now);
        if let Some((_, mut tx)) = one {
            if timer_only {
                tx.move_wakes_into(&mut self.frame.pending);
            } else {
                merge(&mut self.frame.pending, tx);
            }
        }
        if let Some(after) = mask_wake {
            self.frame.pending.wakes.push(after);
        }
        self.resting_wake_frame(true);
        timer_only.then_some((prev_clock, polled_at))
    }

    /// Whether `PointerState::hover_dirty` can still make `update_interaction` perform observable
    /// work, as opposed to the initial post-frame-0 flag left set by `PointerState::new()` when
    /// `finish_paint_frame` skips `update_interaction` on an inactive tree. Fails closed whenever
    /// any hover/press visual is mounted (including unhovered `hover_motion` completion tokens,
    /// uniform velocity impulses, or decay curves), any pointer/keyboard/capture interaction or
    /// active track exists, or `hover_hold` still carries pending flips, an `active_alone` owner,
    /// an active hold, or carried pre-commit state.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    fn has_pending_hover_interaction(&self) -> bool {
        self.pointer.hover_dirty
            && (self.tree.has_hover_or_press_visuals
                || self.pointer.pos.is_some()
                || self.kbd.focus.keyboard()
                || self.kbd.armed_space.is_held()
                || !self.pointer.active_tracks_empty()
                || self.pointer.captured()
                || self.pointer.hover_hold.flips_ready
                || self.pointer.hover_hold.active_alone.is_some()
                || self.pointer.hover_hold.held()
                || self.pointer.hover_hold.carried.ready)
    }

    /// A hidden or windowless host's due timer.
    #[doc(hidden)] pub fn hidden_timer_frame(&mut self, app: &mut dyn AppDriver) {
        self.frame(app, 0.0);
    }

    /// Builds what changed while a window that fits its content was hidden, before the host
    /// shows it, so the content's height (`window_frame`, a jump) is known before the window
    /// is ordered in and its first drawable taken. Lands every track, as showing does.
    /// Returns whether it built; the first frame then has nothing left to build.
    #[doc(hidden)] pub fn build_for_show(&mut self, app: &mut dyn AppDriver) -> bool {
        if !self.host.content_sizing.fits_any() || self.commit.commits == 0 || !self.stale() { return false; }
        self.settle_reveal();
        self.hidden_timer_frame(app);
        true
    }

    /// A hidden or covered host's due timer or wake. `poll` and due timers run now; the view
    /// and layout wait, dirty, for the frame that shows the host. Queued input and drag ends—
    /// whether already waiting at entry or queued by `poll` (such as `Tx::send_key`,
    /// `Play::press`, or a paste)—take a zero-dt frame without drawing (`hidden_timer_frame`)
    /// so their handlers hear them in this same wake with the poll's clock, then drain chained
    /// input through [`drain::drain_turn`]. Returns whether the last drawn frame went out of date.
    #[doc(hidden)] pub fn hidden_wake(&mut self, app: &mut dyn AppDriver) -> bool {
        self.host.covered_a11y.reset();
        self.hidden_wake_inner(app)
    }

    fn hidden_wake_inner(&mut self, app: &mut dyn AppDriver) -> bool {
        let commits = self.stats.commits;
        let mut poll_stale = false;
        let wake_clock = if self.has_pending_input() || self.drag_ends_pending() {
            self.hidden_timer_frame(app);
            self.polled_at()
        } else {
            let (stale, pending) = self.poll_hidden_or_arm_follow_up(app);
            poll_stale = stale;
            if !pending {
                return poll_stale;
            }
            let polled = self.clock;
            self.hidden_timer_frame(app);
            polled
        };
        self.drain_hidden_input(app, wake_clock);
        poll_stale || self.stats.commits != commits
    }

    /// Drains chained user input, drag ends, or held file steps left queued after a non-drawable
    /// frame through [`drain::drain_turn`], preserving `wake_clock` without re-polling. When
    /// [`drain::MAX_POLL_ROUNDS`] is hit with work still waiting, schedules a continuation wake
    /// (paced by `TIMER_FRAME` on the host) instead of spinning.
    #[doc(hidden)] pub fn drain_hidden_input(&mut self, app: &mut dyn AppDriver, wake_clock: f64) {
        if self.frame.poll_capped() {
            return;
        }
        let outcome = drain::drain_turn(
            self,
            |rt| !rt.frame.poll_capped() && rt.hidden_follow_up_waiting(),
            |rt, _| {
                rt.frame.set_follow_up_poll(wake_clock);
                rt.hidden_timer_frame(app);
            },
        );
        if outcome.capped {
            self.schedule_wakes_from(wake_clock, [std::time::Duration::ZERO]);
        }
    }

    #[inline]
    fn hidden_follow_up_waiting(&self) -> bool {
        self.has_input_waiting() || self.drag_ends_pending() || self.files_held()
    }

    /// Whether the last committed view or a mounted retained region read
    /// [`Cx::system_screen_reader`](crate::Cx::system_screen_reader).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn system_screen_reader_read(&self) -> bool {
        self.host.system_screen_reader_read || self.commit.retained.system_screen_reader_read()
    }

    /// Records whether the OS currently reports an active screen reader. Disarms any pending
    /// covered-window accessibility refresh when turned off, and marks the view dirty when the
    /// value changes and the last committed view or a mounted retained region read
    /// [`Cx::system_screen_reader`](crate::Cx::system_screen_reader).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn set_system_screen_reader(&mut self, active: bool) {
        if !active {
            self.host.covered_a11y.reset();
        }
        if self.host.system_screen_reader == active {
            return;
        }
        self.host.system_screen_reader = active;
        self.host.system_screen_reader_cell.set(active);
        if self.system_screen_reader_read() {
            self.commit.dirty = true;
        }
    }

    /// Whether non-editable static selectable text emits child `Role::TextRun` nodes. Defaults to
    /// `true` in headless runs, tests, and non-Windows hosts; Windows desktop hosts mirror
    /// `SPI_GETSCREENREADER` so background UIA probes skip eager static `Role::TextRun` fan-out.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn a11y_expand_static_text_runs(&self) -> bool {
        self.host.a11y_expand_static_text_runs
    }

    /// Sets whether non-editable static selectable text emits child `Role::TextRun` nodes.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn set_a11y_expand_static_text_runs(&mut self, expand: bool) {
        self.host.a11y_expand_static_text_runs = expand;
    }

    /// Disarms any pending covered-window screen-reader refresh deadline.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn reset_covered_a11y(&mut self) {
        self.host.covered_a11y.reset();
    }

    /// [`Runtime::hidden_wake`] for a shown window that can't draw (covered, minimised, on a
    /// locked or sleeping display). Like Chrome Blink's occluded lifecycle, ordinary updates do
    /// not rebuild the view while covered for non-screen-reader clients; the tree catches up in
    /// one frame when the window uncovers. Three exceptions build at once without drawing or
    /// motion: an assistive client's own action (handled by `hidden_wake` via pending input),
    /// the window's first activation when out of date, and a programmatic focus request
    /// (`Tx::focus`, `Tx::focus_when_shown`, `Tx::return_focus`, `Tx::blur`). When an OS screen
    /// reader is active (`host.system_screen_reader`), ordinary dirty covered updates coalesce
    /// into one non-drawing build per [`crate::a11y::covered::INTERVAL_SECS`] (1.0 s) so
    /// background changes reach the accessibility tree without waiting for uncover.
    /// Returns what `hidden_wake` does.
    #[doc(hidden)] pub fn covered_wake(&mut self, app: &mut dyn AppDriver) -> bool {
        let commits_before = self.stats.commits;
        let stale = self.hidden_wake_inner(app);
        if self.stats.commits != commits_before || self.host.covered_a11y_commit != self.commit.commits {
            self.host.covered_a11y.reset();
        }
        let dirty = self.needs_commit() || self.commit.commits == 0;
        if (self.a11y_view_changed()
            || (self.host.a11y.is_some()
                && (self.a11y_activation_build_pending() || self.has_focus_request())))
            && dirty
        {
            self.host.covered_a11y.reset();
            let wake_clock = self.polled_at();
            self.frame.set_follow_up_poll(wake_clock);
            self.hidden_timer_frame(app);
            self.drain_hidden_input(app, wake_clock);
            return stale;
        }
        let eligible_dirty = self.host.a11y.is_some() && self.host.system_screen_reader && dirty;
        let now = self.polled_at();
        let mut build_now = false;
        for crate::runtime::semantic::hooks::covered::Effect::BuildNow in
            crate::runtime::semantic::hooks::covered_step(
                &mut self.host.covered_a11y,
                crate::runtime::semantic::hooks::covered::Event::CoveredWake {
                    now,
                    eligible_dirty,
                },
            )
        {
            build_now = true;
        }
        if self.host.covered_a11y.deadline().is_some() {
            self.host.covered_a11y_commit = self.commit.commits;
        }
        if build_now {
            self.frame.set_follow_up_poll(now);
            self.hidden_timer_frame(app);
            self.drain_hidden_input(app, now);
        }
        stale
    }

    /// Whether the app has a latched or pending programmatic focus request.
    fn has_focus_request(&self) -> bool {
        self.kbd.focus_request.is_some()
            || self.frame.pending.cold().is_some_and(|cold| cold.focus_to.is_some())
            || self.frame.pending.blur
    }

    /// Programmatically focuses the element keyed `key` (as `Tx::focus(key, ring)`),
    /// used by `--script`'s `focus_key` event and `rune::scene_focus`.
    #[doc(hidden)] pub fn script_focus_key(&mut self, key: String, ring: bool) {
        self.kbd.focus_request = Some(focus_machine::FocusRequest::Focus(
            None,
            key,
            ring,
            crate::el::FocusAsk::Focus,
        ));
        self.commit.dirty = true;
    }

    #[doc(hidden)] pub fn finish_scene_setup(&mut self, app: &mut dyn AppDriver, animating: bool) -> bool {
        if !self.tree.built {
            return animating;
        }
        let Some(setup) = self.frame.take_scene_setup() else {
            return animating;
        };
        self.apply_scene_setup(app, setup)
    }

    /// Applies `rune::scene_hover` and `rune::scene_focus` once the scene's initial layout and
    /// hit tree are built, settling hover/group tracks and callbacks before frame 0 renders.
    fn apply_scene_setup(&mut self, app: &mut dyn AppDriver, setup: crate::SceneSetup) -> bool {
        let commits0 = self.commit.commits;
        let mut hovered = false;
        if let Some(key) = setup.hover
            && let Ok((x, y)) = self.find_shown(&key)
        {
            self.pointer_move(app, x, y);
            hovered = true;
            if !self.frame.queue.is_empty() || self.needs_commit() {
                self.frame.set_follow_up_poll(self.clock);
                self.frame_step(app, 0.0, 0.0, 0.0);
            }
        }
        let hover_committed = self.commit.commits != commits0;
        let mut focused = false;
        if let Some((key, ring)) = setup.focus {
            self.script_focus_key(key, ring);
            focused = true;
        }
        if !hovered && !focused {
            return self.animating;
        }
        if focused || hover_committed || self.needs_commit() || !self.frame.queue.is_empty() {
            self.settle_all();
            self.frame.set_follow_up_poll(self.clock);
            self.frame_step(app, 0.0, 0.0, 0.0);
        }
        let mut repaint = self.update_interaction(None);
        for (_, n) in self.tree.walk_nodes() {
            for prop in [P_HOVER, P_GROUP_LIT, P_HOVER_SCALE, P_GROUP_SCALE] {
                if let Some(target) = self.scene.store().target(n.id, prop)
                    && (scene_access::get_custom(&self.scene, n.id, prop) != Some(target)
                        || self.scene.store().is_animating(n.id, prop))
                {
                    scene_access::set_mounted(&mut self.scene, n.id, prop, target);
                    repaint = true;
                }
            }
        }
        if repaint {
            self.frame.set_follow_up_poll(self.clock);
            self.frame_step(app, 0.0, 0.0, 0.0);
        }
        self.animating
    }
}
