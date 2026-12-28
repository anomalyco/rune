//! Held activation-key arming, disarming, keyboard long-press firing, cancellation, and
//! post-commit sync (`El::press_on_space_release` and keyboard/remote `El::on_long_press`).

use super::*;

/// Which unmodified activation key is currently held in [`ArmedSpace::Held`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ArmedKey {
    Space,
    Enter,
}

/// Focused non-input control whose unmodified `Space` or `Enter` key-down is held to activate on
/// key-up ([`crate::El::press_on_space_release`] / [`crate::Cx::press_on_space_release`]) and/or
/// fire [`crate::El::on_long_press`] once `long_press_due` elapses.
#[derive(Clone, Default)]
#[doc(hidden)] pub enum ArmedSpace {
    #[default]
    Idle,
    Held {
        key: ArmedKey,
        node: rune_motion::NodeId,
        path: Option<String>,
        /// Focused inline link index at arm time (`None` for non-link controls).
        link_index: Option<usize>,
        /// Captured `on_pressing_change` callback + `local_only` flag so unmount still delivers `false`.
        on_pressing_change: Option<(crate::el::WindowFocusFn, bool)>,
        /// Whether `on_pressing_change(true)` was actually delivered when this hold armed.
        delivered: bool,
        /// Runtime-clock deadline (`now_clock() + delay`) for firing `El::on_long_press`.
        long_press_due: Option<f64>,
        /// Whether this `Space` hold also opted into `press_on_space_release`.
        space_release: bool,
    },
}

impl ArmedSpace {
    #[inline]
    #[doc(hidden)] pub fn is_held(&self) -> bool {
        matches!(self, Self::Held { .. })
    }

    #[inline]
    #[doc(hidden)] pub fn key(&self) -> Option<ArmedKey> {
        match self {
            Self::Idle => None,
            Self::Held { key, .. } => Some(*key),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn node(&self) -> Option<rune_motion::NodeId> {
        match self {
            Self::Idle => None,
            Self::Held { node, .. } => Some(*node),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn path(&self) -> Option<&str> {
        match self {
            Self::Idle => None,
            Self::Held { path, .. } => path.as_deref(),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn target(&self) -> Option<(rune_motion::NodeId, Option<usize>)> {
        match self {
            Self::Idle => None,
            Self::Held { node, link_index, .. } => Some((*node, *link_index)),
        }
    }

    /// Next wake deadline on the runtime clock for an armed keyboard/remote `El::on_long_press`.
    #[inline]
    #[doc(hidden)] pub fn long_press_deadline(&self) -> Option<f64> {
        match self {
            Self::Idle => None,
            Self::Held { long_press_due, .. } => *long_press_due,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn matches_key(&self, logical: &Key) -> bool {
        match self.key() {
            Some(ArmedKey::Space) => matches!(logical, Key::Text(t) if t == " "),
            Some(ArmedKey::Enter) => *logical == Key::Enter,
            None => false,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn matches_physical(&self, code: crate::PhysicalKeyCode) -> bool {
        match self.key() {
            Some(ArmedKey::Space) => code == crate::PhysicalKeyCode::Space,
            Some(ArmedKey::Enter) => {
                matches!(code, crate::PhysicalKeyCode::Enter | crate::PhysicalKeyCode::NumpadEnter)
            }
            None => false,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn matches_release(
        &self,
        logical: &Key,
        physical: Option<crate::PhysicalKeyCode>,
    ) -> bool {
        self.matches_key(logical) || physical.is_some_and(|c| self.matches_physical(c))
    }
}

impl RuntimeCore {
    /// Whether focused non-input control `i` activates on Space key-up rather than key-down.
    #[inline]
    #[doc(hidden)] pub fn space_activates_on_release(&self, i: usize) -> bool {
        self.tree.node(i)
            .focus
            .press_on_space_release
            .unwrap_or(self.commit.defaults.press_on_space_release)
    }

    /// Hold duration in seconds when focused non-input node `i` should arm a keyboard/remote
    /// `El::on_long_press` hold (not an inline link, not disabled, and declaring `on_long_press`).
    #[inline]
    pub(crate) fn key_long_press_delay(&self, i: usize) -> Option<f64> {
        if self.focused_link_index_on(i).is_some()
            || self.node_disabled(i)
            || self.node_press_disabled(i)
        {
            return None;
        }
        let spec = self.tree.node(i).handlers.long_press.as_deref()?;
        spec.on_press.as_ref()?;
        Some(spec.delay.unwrap_or_else(|| self.touch_long_press()))
    }

    /// Focused inline link index on node `i`, or `None` when no inline link on `i` has focus.
    #[inline]
    #[doc(hidden)] pub fn focused_link_index_on(&self, i: usize) -> Option<usize> {
        self.edit.link_focus().filter(|_| self.edit.link_focused(self.tree.node(i)))
    }

    /// Whether any mouse, pen, touch, raw-touch, or gesture-arena contact is currently active.
    #[inline]
    #[doc(hidden)] pub fn has_active_pointer_or_touch_contact(&self) -> bool {
        self.pointer.captured() || self.pointer.any_button_down() || self.pointer.touching()
    }

    /// Arms an unmodified `Space` or `Enter` key-down on focused control `i` when it declares
    /// `El::on_long_press` or (for `Space`) opts into `press_on_space_release`. Returns `None`
    /// when the control should activate immediately on key-down as usual.
    #[doc(hidden)] pub fn try_arm_activation_key(
        &mut self,
        app: &mut dyn AppDriver,
        i: usize,
        space: bool,
        tx: &mut Tx,
    ) -> Option<FocusKeyOutcome> {
        let space_release = space && self.space_activates_on_release(i);
        let long_press_due = self.key_long_press_delay(i).map(|d| self.now_clock() + d);
        if !space_release && long_press_due.is_none() {
            return None;
        }
        let key = if space { ArmedKey::Space } else { ArmedKey::Enter };
        Some(self.arm_key(app, i, key, space_release, long_press_due, tx))
    }

    /// Arms unmodified Space key-down on opted-in focused control `i`, engaging press tracks and
    /// delivering `on_pressing_change(true)` without firing `on_press`.
    #[doc(hidden)] pub fn arm_space(&mut self, app: &mut dyn AppDriver, i: usize, tx: &mut Tx) -> FocusKeyOutcome {
        let long_press_due = self.key_long_press_delay(i).map(|d| self.now_clock() + d);
        self.arm_key(app, i, ArmedKey::Space, true, long_press_due, tx)
    }

    fn arm_key(
        &mut self,
        app: &mut dyn AppDriver,
        i: usize,
        key: ArmedKey,
        space_release: bool,
        long_press_due: Option<f64>,
        tx: &mut Tx,
    ) -> FocusKeyOutcome {
        if self.kbd.space_arm_suppressed {
            tx.local_only = true;
            return FocusKeyOutcome::Local;
        }
        let node = self.tree.node(i).id;
        let link_index = self.focused_link_index_on(i);
        if self.kbd.armed_space.key() == Some(key)
            && self.kbd.armed_space.target().is_some_and(|(n, l)| {
                l == link_index && self.armed_space_matches_mounted(n, self.kbd.armed_space.path(), i)
            })
        {
            tx.local_only = true;
            return FocusKeyOutcome::Local;
        }
        let mut prev_flags: Option<(bool, bool, bool)> = None;
        if self.kbd.armed_space.is_held() {
            let (ran, node_local) = self.disarm_space_in_tx(app, tx);
            if ran {
                if node_local { tx.local_only = true; }
                if tx.live_only { tx.strip_live_only_motion(); }
                prev_flags = Some(crate::el::take_chain_flags(tx));
            }
        }
        let pressing_cb = self.tree.node(i).handlers.get()
            .and_then(|h| h.on_pressing_change.clone())
            .map(|f| (f, self.is_node_local_only(i)));
        let delivered = pressing_cb.is_some();
        self.kbd.armed_space = ArmedSpace::Held {
            key,
            node,
            path: Some(self.tree.node(i).path.to_string()),
            link_index,
            on_pressing_change: pressing_cb.clone(),
            delivered,
            long_press_due,
            space_release,
        };
        self.pointer.hover_dirty = true;
        let next_ran = if let Some((f, node_local)) = pressing_cb {
            f(app.states(), true, tx);
            if node_local { tx.local_only = true; }
            true
        } else {
            false
        };
        if let Some(prev) = prev_flags {
            if next_ran { crate::el::merge_chain_flags(tx, prev); }
            else { crate::el::handlers::restore_chain_flags(tx, prev); }
            FocusKeyOutcome::Handled
        } else if next_ran {
            FocusKeyOutcome::Handled
        } else {
            tx.local_only = true;
            FocusKeyOutcome::Local
        }
    }

    /// Arms unmodified Space key-down on an opted-in offscreen virtualized control, delivering
    /// `on_pressing_change(true)` without firing `on_press` until key-up.
    pub(crate) fn arm_virtual_space(
        &mut self,
        app: &mut dyn AppDriver,
        vl: usize,
        vf: &super::super::virtual_focus::VirtualFocus,
        tx: &mut Tx,
    ) -> FocusKeyOutcome {
        if self.kbd.space_arm_suppressed {
            tx.local_only = true;
            return FocusKeyOutcome::Local;
        }
        let node = self
            .tree
            .path_ids
            .get(vf.path.as_str())
            .copied()
            .unwrap_or(super::super::virtual_focus::UNMAPPED_VIRTUAL_NODE);
        if self.kbd.armed_space.key() == Some(ArmedKey::Space)
            && self.kbd.armed_space.target().is_some_and(|(n, link)| {
                link.is_none() && self.armed_space_matches_virtual(n, self.kbd.armed_space.path(), vf)
            })
        {
            tx.local_only = true;
            return FocusKeyOutcome::Local;
        }
        let mut prev_flags: Option<(bool, bool, bool)> = None;
        if self.kbd.armed_space.is_held() {
            let (ran, node_local) = self.disarm_space_in_tx(app, tx);
            if ran {
                if node_local { tx.local_only = true; }
                if tx.live_only { tx.strip_live_only_motion(); }
                prev_flags = Some(crate::el::take_chain_flags(tx));
            }
        }
        let host_local = self.is_node_local_only(vl);
        let pressing_cb = vf
            .on_pressing_change
            .as_ref()
            .map(|(f, l)| (f.clone(), l.unwrap_or(host_local)));
        let delivered = pressing_cb.is_some();
        self.kbd.armed_space = ArmedSpace::Held {
            key: ArmedKey::Space,
            node,
            path: Some(vf.path.clone()),
            link_index: None,
            on_pressing_change: pressing_cb.clone(),
            delivered,
            long_press_due: None,
            space_release: true,
        };
        self.pointer.hover_dirty = true;
        let next_ran = if let Some((f, node_local)) = pressing_cb {
            f(app.states(), true, tx);
            if node_local { tx.local_only = true; }
            true
        } else {
            false
        };
        if let Some(prev) = prev_flags {
            if next_ran { crate::el::merge_chain_flags(tx, prev); }
            else { crate::el::handlers::restore_chain_flags(tx, prev); }
            FocusKeyOutcome::Handled
        } else if next_ran {
            FocusKeyOutcome::Handled
        } else {
            tx.local_only = true;
            FocusKeyOutcome::Local
        }
    }

    /// Fires a due keyboard/remote `El::on_long_press` on the runtime frame clock (`self.clock`),
    /// disarming the held activation key so the subsequent key-up does not also fire `on_press`.
    #[doc(hidden)] pub fn fire_key_long_press(&mut self) {
        if !self.kbd.armed_space.long_press_deadline().is_some_and(|due| self.clock >= due) {
            return;
        }
        let Some((node, link_index)) = self.kbd.armed_space.target() else { return };
        let armed_path = self.kbd.armed_space.path().map(str::to_owned);
        let _ = self.take_and_queue_disarm_space(None);
        let Some(i) = self.focused_index().filter(|&i| {
            self.armed_space_matches_mounted(node, armed_path.as_deref(), i)
                && self.focused_link_index_on(i) == link_index
                && self.tree.node(i).input.is_none()
                && self.allowed(i)
                && self.can_focus(i)
                && !self.node_disabled(i)
                && !self.node_press_disabled(i)
                && !self.subtree_exiting(i)
                && self.tree.node(i).handlers.long_press.as_deref().is_some_and(|s| s.on_press.is_some())
        }) else {
            return;
        };
        let [x0, y0, x1, y1] = self.drawn_box(i);
        let (cx, cy) = ((x0 + x1) * 0.5, (y0 + y1) * 0.5);
        let ev = self.pointer_event(i, cx, cy).with_mouse();
        let target_path = self.tree.node(i).path.clone();
        self.frame.queue.push_press(Action::LongPress(target_path, ev, true), None);
    }

    /// Cancels an armed activation-key hold on unmodified Escape (consuming Escape before
    /// popovers/modals), and cancels an armed keyboard long press when any other non-modifier key
    /// goes down without consuming that key.
    #[doc(hidden)] pub fn cancel_armed_space_on_escape(&mut self, app: &mut dyn AppDriver, ev: &KeyEvent, tx: &mut Tx) -> Option<input::KeyOutcome> {
        if !self.kbd.armed_space.is_held() {
            return None;
        }
        let ext_mod = tx.key_modifier_state.hyper() || tx.key_modifier_state.xkb_meta();
        let plain = !ext_mod && ev.mods == crate::Mods::default();
        if plain && ev.key == Key::Escape {
            let (ran, node_local) = self.disarm_space_in_tx(app, tx);
            if ran {
                if node_local { tx.local_only = true; }
                return Some(input::KeyOutcome::Handled);
            }
            tx.local_only = true;
            return Some(input::KeyOutcome::Local);
        }
        if self.kbd.armed_space.long_press_deadline().is_some()
            && !(plain && self.kbd.armed_space.matches_key(&ev.key))
        {
            self.disarm_space_notifying(app);
        }
        None
    }

    fn take_armed_space_cb(&mut self) -> Option<(crate::el::WindowFocusFn, bool)> {
        let ArmedSpace::Held { node, path, on_pressing_change, delivered, .. } = std::mem::take(&mut self.kbd.armed_space) else {
            return None;
        };
        self.pointer.hover_dirty = true;
        if !delivered {
            return None;
        }
        self.tree.slot_of_id(node)
            .filter(|&i| self.tree.get_node(i).is_some_and(|n| n.id == node))
            .and_then(|i| {
                self.tree.node(i).handlers.get()?.on_pressing_change.clone()
                    .map(|f| (f, self.is_node_local_only(i)))
            })
            .or_else(|| {
                let vl = self.active_virtual_focus_host()?;
                let vf = self.active_virtual_focus()?;
                if !self.armed_space_matches_virtual(node, path.as_deref(), vf) {
                    return None;
                }
                let host_local = self.is_node_local_only(vl);
                vf.on_pressing_change
                    .as_ref()
                    .map(|(f, l)| (f.clone(), l.unwrap_or(host_local)))
            })
            .or(on_pressing_change)
    }

    /// Disarms any held activation key (and suppresses any earlier queued Space/Enter key-down)
    /// when a pointer or touch press begins, marking press visuals dirty. When `adopt_target`
    /// matches the armed `(node, link_index)` and `on_pressing_change(true)` was actually delivered
    /// at arm time, returns `true` so `begin_pressing_observer` adopts the active press
    /// (`delivered: true`) without queuing a duplicate `PressingChange(_, true, _)`. Otherwise
    /// queues `Action::PressingChange(path, false, id)` ahead of the new pointer press.
    #[doc(hidden)] pub fn disarm_space_for_pointer(
        &mut self,
        adopt_target: Option<(NodeId, Option<usize>)>,
    ) -> bool {
        self.frame.queue.suppress_queued_space();
        self.take_and_queue_disarm_space(adopt_target)
    }

    fn take_and_queue_disarm_space(
        &mut self,
        adopt_target: Option<(NodeId, Option<usize>)>,
    ) -> bool {
        let ArmedSpace::Held {
            node,
            path: armed_path,
            link_index,
            on_pressing_change,
            delivered,
            ..
        } = std::mem::take(&mut self.kbd.armed_space)
        else {
            return false;
        };
        self.pointer.hover_dirty = true;
        if !delivered {
            return false;
        }
        if adopt_target == Some((node, link_index)) {
            return true;
        }
        if let Some((fallback, _)) = on_pressing_change {
            let live_idx = self
                .tree
                .slot_of_id(node)
                .filter(|&i| self.tree.get_node(i).is_some_and(|n| n.id == node));
            let handler = live_idx
                .and_then(|i| self.tree.node(i).handlers.get()?.on_pressing_change.clone())
                .unwrap_or(fallback);
            let path = live_idx
                .map(|i| self.tree.node(i).path.clone())
                .or_else(|| armed_path.as_deref().map(types::NodePath::from))
                .unwrap_or_else(types::NodePath::empty);
            let id = self.pointer.next_pressing_id();
            self.pointer.push_pressing_gone(capture::PressingGone {
                id,
                path: path.clone(),
                handler,
                delivered: true,
            });
            self.pointer.note_pressing_queued(id);
            self.frame
                .queue
                .push_press(Action::PressingChange(path, false, id), None);
        }
        false
    }

    /// Transitions `armed_space` to `Idle` and delivers `on_pressing_change(false)` using `tx`.
    #[doc(hidden)] pub fn disarm_space_in_tx(&mut self, app: &mut dyn AppDriver, tx: &mut Tx) -> (bool, bool) {
        let Some((f, node_local)) = self.take_armed_space_cb() else { return (false, true) };
        tx.with_physical_key(None, |tx| f(app.states(), false, tx));
        (true, node_local)
    }

    /// Transitions `armed_space` to `Idle` and collects any `on_pressing_change(false)` transaction.
    #[doc(hidden)] pub fn disarm_space_collecting(&mut self, app: &mut dyn AppDriver) -> Option<(bool, bool, Tx)> {
        let (f, node_local) = self.take_armed_space_cb()?;
        let mut one = self.transaction(app);
        f(app.states(), false, &mut one);
        if node_local { one.local_only = true; }
        let (dirty, shared) = if std::mem::take(&mut one.live_only) {
            one.strip_live_only_motion();
            (false, false)
        } else {
            (true, !one.local_only)
        };
        Some((dirty, shared, one))
    }

    /// Transitions `armed_space` to `Idle`, notifying `on_pressing_change(false)` immediately.
    #[doc(hidden)] pub fn disarm_space_notifying(&mut self, app: &mut dyn AppDriver) -> bool {
        let Some((dirty, shared, mut cb_tx)) = self.disarm_space_collecting(app) else { return false };
        if dirty { self.commit.dirty = true; self.commit.note_state_mutated(); }
        if shared { app.notify_state_changed(); }
        self.finish_focus_tx(app, &mut cb_tx);
        dirty
    }

    /// After a commit, disarms any held activation-key node that is no longer focused, live,
    /// enabled, or eligible for Space-release / keyboard long press.
    #[doc(hidden)] pub fn sync_armed_space(&mut self, app: &mut dyn AppDriver) -> bool {
        let ArmedSpace::Held { key, node, ref path, link_index, long_press_due, space_release, .. } =
            self.kbd.armed_space
        else {
            return false;
        };
        let armed_path = path.clone();
        let is_space_release = key == ArmedKey::Space && space_release;
        let valid = self.focused_index().filter(|&i| {
            self.armed_space_matches_mounted(node, armed_path.as_deref(), i)
                && self.focused_link_index_on(i) == link_index
                && self.tree.node(i).input.is_none()
                && self.allowed(i)
                && self.can_focus(i)
                && !self.node_disabled(i)
                && !self.subtree_exiting(i)
        });
        if let Some(i) = valid {
            let keep_lp = long_press_due.is_some() && self.key_long_press_delay(i).is_some();
            let keep_space = is_space_release && self.space_activates_on_release(i);
            if keep_lp || keep_space {
                let mounted_id = self.tree.node(i).id;
                let fresh = self.tree.node(i).handlers.get()
                    .and_then(|h| h.on_pressing_change.clone())
                    .map(|f| (f, self.is_node_local_only(i)));
                if let ArmedSpace::Held {
                    node: held_node,
                    on_pressing_change,
                    delivered,
                    long_press_due: held_due,
                    ..
                } = &mut self.kbd.armed_space
                {
                    if *held_node == super::super::virtual_focus::UNMAPPED_VIRTUAL_NODE {
                        *held_node = mounted_id;
                    }
                    if !keep_lp {
                        *held_due = None;
                    }
                    if *delivered && let Some(fresh) = fresh {
                        *on_pressing_change = Some(fresh);
                    }
                }
                return false;
            }
        }
        if link_index.is_none()
            && is_space_release
            && long_press_due.is_none()
            && let Some(vl) = self.reachable_virtual_focus_host()
            && let Some(vf) = self.active_virtual_focus()
            && self.armed_space_matches_virtual(node, armed_path.as_deref(), vf)
            && !(vf.aria_disabled || self.node_disabled(vl))
            && self.virtual_space_activates_on_release(vf)
        {
            let host_local = self.is_node_local_only(vl);
            let fresh = vf
                .on_pressing_change
                .as_ref()
                .map(|(f, l)| (f.clone(), l.unwrap_or(host_local)));
            if let ArmedSpace::Held { on_pressing_change, delivered, .. } = &mut self.kbd.armed_space
                && *delivered
                && let Some(fresh) = fresh
            {
                *on_pressing_change = Some(fresh);
            }
            return false;
        }
        self.disarm_space_notifying(app)
    }
}
