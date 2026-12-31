use rune_motion::NodeId;
use crate::el::KeyboardDismissMode;
use crate::runtime::input::action::Action;
use crate::runtime::RuntimeCore;
pub use rune_el::runtime::cx::keyboard_inset::*;

impl RuntimeCore {
    #[inline]
    #[doc(hidden)] pub fn effective_keyboard_reduced_motion(&self) -> bool {
        self.reduced_motion || self.host.system_reduced_motion
    }

    /// Animates [`Cx::keyboard_inset`](crate::Cx::keyboard_inset) smoothly from its current live
    /// value to `target` over `duration_secs` along `curve`, snapping immediately when
    /// `duration_secs <= 0.0` or Reduce Motion is active.
    pub fn animate_keyboard_inset(&mut self, target: f32, duration_secs: f32, curve: KeyboardCurve) {
        let reduced = self.effective_keyboard_reduced_motion();
        if self.host.animate_keyboard_inset(target, duration_secs, curve, reduced) {
            self.commit.dirty = true;
            if !self.host.keyboard_inset_animating() && self.host.keyboard_inset() > 0.0 {
                self.edit.caret_follow = true;
            }
        }
    }

    /// Advances any active keyboard-inset animation by `elapsed` seconds (scaled by `time_scale`)
    /// before this frame's commit so views reading `Cx::keyboard_inset()` see the interpolated
    /// height on the exact frame.
    #[doc(hidden)] pub fn step_keyboard_inset(&mut self, elapsed: f64) {
        if !self.host.keyboard_inset_animating() {
            return;
        }
        let step_dt = if self.time_scale.is_finite() && self.time_scale > 0.0 {
            elapsed.max(0.0) * f64::from(self.time_scale)
        } else {
            0.0
        };
        let reduced = self.effective_keyboard_reduced_motion();
        let (changed, landed_positive) = self.host.step_keyboard_inset(step_dt, reduced);
        if changed {
            self.commit.dirty = true;
        }
        if landed_positive {
            self.edit.caret_follow = true;
        }
    }

    /// Takes and clears the pending soft-keyboard dismissal request raised by a scroll viewport's
    /// [`KeyboardDismissMode::OnDrag`] or [`KeyboardDismissMode::Interactive`] gesture.
    #[inline]
    pub fn take_keyboard_dismiss_request(&mut self) -> bool {
        self.host.keyboard_inset.take_dismiss_request()
    }

    /// Whether a scroll viewport gesture has requested soft-keyboard dismissal and the host has
    /// not yet consumed the request.
    #[inline]
    pub fn keyboard_dismiss_requested(&self) -> bool {
        self.host.keyboard_inset.dismiss_requested()
    }

    /// Whether a [`KeyboardDismissMode::Interactive`] touch drag has crossed into the keyboard
    /// band and is actively pulling the keyboard height with the finger.
    #[inline]
    pub fn keyboard_interactive_dismiss_active(&self) -> bool {
        self.host.keyboard_inset.is_interactive_engaged()
    }

    /// Configures how the active platform host executes [`KeyboardDismissMode::Interactive`].
    #[inline]
    #[doc(hidden)] pub fn set_interactive_keyboard_mode(&mut self, mode: InteractiveKeyboardMode) {
        self.host.keyboard_inset.set_interactive_mode(mode);
    }

    /// Takes the latest pending [`InteractiveKeyboardCommand`] queued while in
    /// [`InteractiveKeyboardMode::HostDriven`].
    #[inline]
    #[doc(hidden)] pub fn take_interactive_keyboard_command(&mut self) -> Option<InteractiveKeyboardCommand> {
        self.host.keyboard_inset.take_interactive_command()
    }

    /// Applies a live host-reported keyboard inset sample without aborting an engaged
    /// [`InteractiveKeyboardMode::HostDriven`] drag.
    #[doc(hidden)] pub fn set_host_keyboard_inset(&mut self, points: f32) {
        if self.host.keyboard_inset.set_host_sample(points) {
            self.host.languages_gen = self.host.languages_gen.wrapping_add(1);
            self.commit.dirty = true;
            if self.host.keyboard_inset() > 0.0 && !self.host.keyboard_inset.is_interactive_engaged() {
                self.edit.caret_follow = true;
            }
        }
    }

    /// Returns whether a software keyboard is open and view-space point `(x, y)` sits inside a
    /// reachable vertical scroll viewport configured with [`KeyboardDismissMode::Interactive`].
    #[doc(hidden)] pub fn has_interactive_keyboard_dismiss_at(&self, x: f32, y: f32) -> bool {
        if !x.is_finite() || !y.is_finite() {
            return false;
        }
        if self.host.keyboard_inset.target() <= 0.0 && self.host.keyboard_inset.current() <= 0.0 {
            return false;
        }
        matches!(
            self.keyboard_dismiss_scroll_at(x, y),
            Some((_, KeyboardDismissMode::Interactive))
        )
    }

    /// Resolves the [`KeyboardDismissMode`] configured on scroll viewport `id`.
    fn scroll_keyboard_dismiss_mode(&self, id: NodeId) -> KeyboardDismissMode {
        self.tree
            .slot_of_id(id)
            .map_or(KeyboardDismissMode::None, |i| {
                self.tree.node(i).scroll_edges.keyboard_dismiss
            })
    }

    /// Finds the innermost live, reachable vertical scroll viewport at `(x, y)` that opts into
    /// keyboard dismissal (including non-overflowing scroll containers such as short chat lists).
    fn keyboard_dismiss_scroll_at(&self, x: f32, y: f32) -> Option<(NodeId, KeyboardDismissMode)> {
        let mut at = self.chain_start(x, y);
        while let Some(i) = at {
            if self.subtree_exiting(i) || !self.allowed(i) {
                break;
            }
            let n = self.tree.node(i);
            if n.scroll.is_some() && n.scroll_axes.y() {
                let mode = n.scroll_edges.keyboard_dismiss;
                return (mode != KeyboardDismissMode::None).then_some((n.id, mode));
            }
            at = n.parent();
        }
        None
    }

    /// Dismisses an open software keyboard on scroll drag (`OnDrag`): latches a host dismiss
    /// request, blurs any active editable focus, and—except on web where live `visualViewport`
    /// samples track the real browser dismissal—smoothly animates `keyboard_inset` to `0.0`.
    fn trigger_keyboard_dismiss_on_drag(&mut self) {
        self.trigger_keyboard_dismiss_on_drag_with_anim(!cfg!(target_arch = "wasm32"));
    }

    #[doc(hidden)] pub fn trigger_keyboard_dismiss_on_drag_with_anim(&mut self, animate_inset: bool) {
        let open = self.host.keyboard_inset.target() > 0.0
            || self.host.keyboard_inset.current() > 0.0
            || self.keyboard_target().is_some();
        if !open {
            return;
        }
        self.host.keyboard_inset.request_dismiss();
        if self.keyboard_target().is_some() {
            self.frame.queue.push(Action::Blur);
        }
        if animate_inset {
            let reduced = self.effective_keyboard_reduced_motion();
            if self.host.animate_keyboard_inset(
                0.0,
                DEFAULT_KEYBOARD_ANIM_SECS,
                KeyboardCurve::IosKeyboard,
                reduced,
            ) {
                self.commit.dirty = true;
            }
        } else {
            self.commit.dirty = true;
        }
    }

    /// Handles `KeyboardDismissMode` when a touch pan begins over `origin` (targeting `pan_id`
    /// if an overflowing scroll viewport claimed the pan).
    #[doc(hidden)] pub fn begin_touch_keyboard_dismiss(
        &mut self,
        origin: (f32, f32),
        horizontal: bool,
        pan_id: Option<NodeId>,
        down_time: f64,
    ) {
        let target = if let Some(id) = pan_id {
            let mode = self.scroll_keyboard_dismiss_mode(id);
            (mode != KeyboardDismissMode::None).then_some((id, mode))
        } else if !horizontal {
            self.keyboard_dismiss_scroll_at(origin.0, origin.1)
        } else {
            None
        };

        let Some((_, mode)) = target else {
            return;
        };
        match mode {
            KeyboardDismissMode::None => {}
            KeyboardDismissMode::OnDrag => self.trigger_keyboard_dismiss_on_drag(),
            KeyboardDismissMode::Interactive => {
                let fallback = cfg!(target_arch = "wasm32")
                    || self.host.keyboard_inset.interactive_mode()
                        == InteractiveKeyboardMode::FallbackOnDrag;
                if fallback {
                    self.trigger_keyboard_dismiss_on_drag();
                } else if !horizontal {
                    _ = self.host.keyboard_inset.begin_interactive(origin.1, down_time);
                }
            }
        }
    }

    /// Feeds touch movement `(y, time)` into an armed [`KeyboardDismissMode::Interactive`] drag.
    #[doc(hidden)] pub fn update_touch_keyboard_dismiss(&mut self, y: f32, time: f64) {
        if !self.host.keyboard_inset.has_interactive() {
            return;
        }
        let view_h = self.viewport.1;
        let zoom = self.zoom();
        if self.host.update_interactive_keyboard_inset(y, time, view_h, zoom) {
            self.commit.dirty = true;
        }
    }

    /// Completes or cancels an armed [`KeyboardDismissMode::Interactive`] drag when the touch ends.
    #[doc(hidden)] pub fn finish_touch_keyboard_dismiss(&mut self, cancelled: bool) {
        if !self.host.keyboard_inset.has_interactive() {
            return;
        }
        let reduced = self.effective_keyboard_reduced_motion();
        let outcome = self.host.end_interactive_keyboard_inset(cancelled, reduced);
        match outcome {
            InteractiveEndOutcome::None => {}
            InteractiveEndOutcome::Dismissed => {
                if self.keyboard_target().is_some() {
                    self.frame.queue.push(Action::Blur);
                }
                self.commit.dirty = true;
            }
            InteractiveEndOutcome::Restored => {
                self.commit.dirty = true;
            }
        }
    }
}
