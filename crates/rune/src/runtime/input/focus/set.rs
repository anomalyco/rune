//! Focus transitions: setting focus, the entry pass and its change callbacks.

use super::*;

impl RuntimeCore {
    /// Whether `path` is inside an open menu (`role("menu")` on a modal or its child), and isn't
    /// a text field there.
    fn menu_item(&self, path: &str) -> bool {
        let Some(i) = self.live(path) else { return false };
        self.tree.nodes[i].input.is_none()
            && !self.commit.virtual_inputs.contains_key(path)
            && ancestor_indices(&self.tree.nodes, Some(i))
                .any(|j| self.tree.nodes[j].handlers.get().is_some_and(|h| h.modal.is_some()) && self.is_menu_modal(j))
    }

    /// Wrapping counter incremented whenever keyboard focus moves to a different element path.
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn focus_gen(&self) -> u64 { self.kbd.focus_gen }

    /// The occupied, non-inert, non-disabled, non-modal-blocked `NativeViewId` on the currently
    /// focused node, if any.
    fn focused_native_view_id(&self) -> Option<crate::NativeViewId> {
        let i = self.focused_index()?;
        let n = &self.tree.nodes[i];
        if n.inert() || n.focus.disabled || n.focus.opt_out {
            return None;
        }
        // During `sync_requested_focus` `tree.nodes` is temporarily swapped before
        // `refresh_modal_index`; only consult `modal_scope` when its generation matches.
        if let Some(scope) = self.kbd.modal_scope.as_ref()
            && scope.nodes_gen == self.tree.nodes_gen()
            && !scope.members.get(i).copied().unwrap_or(false)
        {
            return None;
        }
        let nv = n.native_view.as_ref()?;
        nv.takes_tab_focus().then(|| nv.id())
    }

    fn find_live_native_view_node(&self, view: crate::NativeViewId) -> Option<usize> {
        (0..self.tree.nodes.len()).rev().find(|&i| {
            self.can_focus(i)
                && self.tree.nodes[i]
                    .native_view
                    .as_ref()
                    .is_some_and(|nv| nv.id() == view && nv.takes_tab_focus())
        })
    }

    fn reconcile_native_view_focus(&mut self, moved: bool, keep_entry: bool) {
        let focused_view = self.focused_native_view_id();
        self.kbd.native_view_focus.reconcile(focused_view, moved, keep_entry);
    }

    /// Takes the latest deferred platform first-responder command for hosted `El::native_view`
    /// containers (`Enter` or `Reclaim`).
    #[cfg_attr(not(any(target_os = "macos", target_os = "ios", target_os = "windows", target_arch = "wasm32", test)), allow(dead_code))]
    #[inline]
    pub(crate) fn take_native_view_focus_command(
        &mut self,
    ) -> Option<crate::native_view::focus::ResponderCommand> {
        self.kbd.native_view_focus.take_command()
    }

    /// Applies inbound platform focus notifications from hosted `El::native_view` containers.
    /// Returns `true` when focus or focus-ring visibility changed and a repaint is needed.
    #[cfg_attr(not(any(target_os = "macos", target_os = "ios", target_os = "windows", target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn apply_native_view_focus_events(
        &mut self,
        app: &mut dyn AppDriver,
        events: Vec<crate::native_view::focus::PlatformFocusEvent>,
    ) -> bool {
        use crate::native_view::focus::PlatformFocusEvent;
        let mut changed = false;
        for ev in events {
            match ev {
                PlatformFocusEvent::Entered { view, seq } => {
                    if self.kbd.native_view_focus.on_entered(view, seq) && self.kbd.focus.keyboard() {
                        changed = true;
                    }
                }
                PlatformFocusEvent::Refused { view, seq } => {
                    if self.kbd.native_view_focus.on_refused(view, seq) && self.kbd.focus.keyboard() {
                        changed = true;
                    }
                }
                PlatformFocusEvent::ClickedIn { view } => {
                    let Some(idx) = self.find_live_native_view_node(view) else {
                        // Host is behind an active modal, inert, disabled, or unmounted: take
                        // platform first responder back so focus cannot escape Rune's isolation.
                        self.kbd.native_view_focus.request_reclaim(Some(view));
                        continue;
                    };
                    let path = self.tree.nodes[idx].path.clone();
                    let already = self.kbd.focus.is(&path) && !self.kbd.focus.keyboard();
                    self.kbd.native_view_focus.on_clicked_in(view);
                    if !already {
                        self.kbd.native_view_focus.set_syncing_from_platform(true);
                        let (_moved, _cb_dirty) = self.set_focus_notifying(app, Some(path.to_string()), false);
                        self.kbd.native_view_focus.set_syncing_from_platform(false);
                        changed = true;
                    }
                }
                PlatformFocusEvent::TabbedOut { view, dir } => {
                    let focused_view = self.focused_native_view_id();
                    let ios_tap_in = cfg!(target_os = "ios")
                        && self.find_live_native_view_node(view).is_some();
                    if !self.kbd.native_view_focus.accepts_tab_out(view, focused_view)
                        && !ios_tap_in
                    {
                        // Stale/duplicate exit: rescue first responder off the sentinel without
                        // double-advancing Rune focus.
                        if self.kbd.native_view_focus.owner()
                            == crate::native_view::focus::KeyboardOwner::Rune
                        {
                            self.kbd.native_view_focus.request_reclaim(Some(view));
                        }
                        continue;
                    }
                    changed |= self.step_native_view_tab_out(app, view, dir);
                }
            }
        }
        changed
    }

    pub(crate) fn set_focus(&mut self, app: &mut dyn AppDriver, path: Option<String>, keyboard: bool) -> bool {
        let (changed, cb_changed) = self.set_focus_notifying(app, path, keyboard);
        changed || cb_changed
    }

    /// Focuses the first reachable `El::autofocus` control in the current tree when nothing is
    /// focused yet (used by standalone `PopupHost` child surfaces whose root is not an `El::modal`).
    pub(crate) fn focus_autofocus(&mut self, app: &mut dyn AppDriver) -> bool {
        if self.has_focus() {
            return false;
        }
        let Some(path) = (0..self.tree.nodes.len())
            .find(|&i| self.tree.nodes[i].focus.autofocus && self.can_focus(i))
            .map(|i| self.tree.nodes[i].path.to_string())
        else {
            return false;
        };
        let _ = self.set_focus(app, Some(path), true);
        self.has_focus()
    }

    pub(in crate::runtime) fn set_focus_notifying(&mut self, app: &mut dyn AppDriver, path: Option<String>, keyboard: bool) -> (bool, bool) {
        self.set_focus_notifying_with_select(app, path, keyboard, keyboard)
    }

    pub(in crate::runtime) fn set_focus_notifying_with_select(&mut self, app: &mut dyn AppDriver, path: Option<String>, keyboard: bool, select_all: bool) -> (bool, bool) {
        self.set_focus_notifying_with_links(app, path, keyboard, select_all, link_focus::LinkFocusEntry::None)
    }

    pub(super) fn set_focus_notifying_with_links(
        &mut self,
        app: &mut dyn AppDriver,
        path: Option<String>,
        keyboard: bool,
        select_all: bool,
        link_entry: link_focus::LinkFocusEntry,
    ) -> (bool, bool) {
        let (changed, cb_changed, cb_tx) = self.set_focus_collecting_with_links(app, path, keyboard, select_all, link_entry);
        if let Some(mut cb_tx) = cb_tx {
            self.finish_focus_tx(app, &mut cb_tx);
        }
        (changed, cb_changed)
    }

    /// Sets focus like [`Self::set_focus_notifying_with_select`], returning any callback
    /// transaction instead of latching and merging it into `self.frame.pending`, so callers with
    /// an active `Tx` (such as [`Self::focus_and_reveal`]) can inspect and fold it into the same
    /// frame.
    pub(super) fn set_focus_collecting_with_links(
        &mut self,
        app: &mut dyn AppDriver,
        path: Option<String>,
        keyboard: bool,
        select_all: bool,
        link_entry: link_focus::LinkFocusEntry,
    ) -> (bool, bool, Option<Tx>) {
        let old_path = self.kbd.focus.owned();
        let moved = old_path.as_deref() != path.as_deref();
        let changed = self.set_focus_entry(app, path, keyboard, focus_machine::FocusPass::Settle, select_all);
        match link_entry {
            link_focus::LinkFocusEntry::None => {}
            link_focus::LinkFocusEntry::Enter { backward } => {
                if let Some(i) = self.focused_index() && self.tree.nodes[i].input.is_none() {
                    self.edit.enter_links(&self.tree.nodes[i], backward);
                }
            }
            link_focus::LinkFocusEntry::Index(k) => self.edit.set_link_focus(k),
        }
        let focus_cb = if moved { self.notify_focus_change(app, old_path.as_deref(), None) } else { None };
        let link_cb = self.notify_link_focus_change(app, None);
        let combined = match (focus_cb, link_cb) {
            (None, None) => None,
            (Some(a), None) | (None, Some(a)) => Some(a),
            (Some((d1, s1, mut tx1)), Some((d2, s2, tx2))) => {
                merge(&mut tx1, tx2);
                Some((d1 || d2, s1 || s2, tx1))
            }
        };
        if let Some((dirty, cb_shared, cb_tx)) = combined {
            if dirty { self.commit.dirty = true; }
            if cb_shared { app.notify_state_changed(); }
            return (changed, dirty, Some(cb_tx));
        }
        (changed, false, None)
    }

    pub(super) fn finish_focus_tx(&mut self, app: &mut dyn AppDriver, cb_tx: &mut Tx) {
        self.latch_requests(app, cb_tx);
        self.schedule_tx_wakes(cb_tx);
        merge(&mut self.frame.pending, std::mem::take(cb_tx));
    }

    /// Delivers `El::on_focus_change` and `El::on_focus_within_change` for a transition from
    /// `old_path` to the current `self.kbd.focus.path()`, leaves before enters, innermost first.
    /// Returns `(local_dirty, shared_dirty, merged_tx)`.
    pub(super) fn notify_focus_change(&mut self, app: &mut dyn AppDriver, old_path: Option<&str>, old_nodes: Option<&[Node]>) -> Option<(bool, bool, Tx)> {
        let new_path = self.kbd.focus.owned();
        let new_ref = new_path.as_deref();
        let calls: Vec<(crate::el::WindowFocusFn, bool, bool)> = {
            let find = |path: &str, within: bool, allow_old: bool| -> Option<(crate::el::WindowFocusFn, bool)> {
                let pick = |nodes: &[Node], idx: usize| {
                    let h = nodes[idx].handlers.get()?;
                    let f = if within { h.on_focus_within_change.clone() } else { h.on_focus_change.clone() }?;
                    Some((f, super::super::action::nodes_local_only(nodes, idx)))
                };
                self.tree.find_path(path, |i| allow_old || old_nodes.is_some() || !self.subtree_exiting(i))
                    .and_then(|i| pick(&self.tree.nodes, i))
                    .or_else(|| {
                        allow_old.then(|| {
                            let old = old_nodes?;
                            old.iter().enumerate()
                                .find(|(_, n)| !n.is_moved_stub() && n.path == path)
                                .and_then(|(i, _)| pick(old, i))
                        }).flatten()
                    })
            };
            let mut out = Vec::new();
            if let Some(old) = old_path {
                if let Some((f, local)) = find(old, false, true) { out.push((f, false, local)); }
                for anc in ancestor_paths(old) {
                    if new_ref.is_some_and(|n| path_holds(anc, n)) { break; }
                    if let Some((f, local)) = find(anc, true, true) { out.push((f, false, local)); }
                }
            }
            if let Some(new) = new_ref {
                if let Some((f, local)) = find(new, false, false) { out.push((f, true, local)); }
                for anc in ancestor_paths(new) {
                    if old_path.is_some_and(|o| path_holds(anc, o)) { break; }
                    if let Some((f, local)) = find(anc, true, false) { out.push((f, true, local)); }
                }
            }
            out
        };
        if calls.is_empty() { return None; }
        let mut out = Tx::default();
        let mut dirty = false;
        let mut shared_dirty = false;
        for (f, focused, node_local) in calls {
            let mut one = self.transaction(app);
            f(app.states(), focused, &mut one);
            if node_local { one.local_only = true; }
            if std::mem::take(&mut one.live_only) {
                one.commit = Commit::Animate;
                one.motion = None;
                one.follow_edge = false;
                one.color_motion = None;
            } else {
                dirty = true;
                if !one.local_only { shared_dirty = true; }
            }
            merge(&mut out, one);
        }
        Some((dirty, shared_dirty, out))
    }

    pub(super) fn set_focus_entry(&mut self, app: &mut dyn AppDriver, path: Option<String>, keyboard: bool, pass: focus_machine::FocusPass, select_all: bool) -> bool {
        self.set_focus_entry_with_inputs(app, path, keyboard, pass, select_all, None)
    }

    pub(super) fn set_focus_entry_with_inputs(
        &mut self,
        app: &mut dyn AppDriver,
        path: Option<String>,
        keyboard: bool,
        pass: focus_machine::FocusPass,
        select_all: bool,
        known_inputs: Option<&[usize]>,
    ) -> bool {
        let (keep_entry, sync_all) = pass.flags();
        self.edit.on_input_focus_change(path.as_deref());
        let moved = self.kbd.focus.path() != path.as_deref();
        let had_empty_preedit = moved && std::mem::take(&mut self.edit.ime_empty_preedit);
        let had_composition = moved && (self.composing(app) || self.app_ime_composing(app) || had_empty_preedit);
        // A field left mid-composition keeps what it showed, as a browser's does (Tab the input
        // method let through, a click on another control, `Tx::focus`).
        if had_composition && self.focused_input().is_some() {
            let mut tx = self.transaction(app);
            let finished = self.finish_field_composition(app, &mut tx);
            if finished && !tx.stays_local() {
                app.notify_state_changed();
            }
            self.latch_requests(app, &mut tx);
            merge(&mut self.frame.pending, tx);
        }
        // Tabbing away or into a field takes the selection's keyboard; a hovered row doesn't, nor
        // a menu's item (a context menu opened over the selection acts on it, as a browser's).
        if moved
            && let Some(p) = path.as_deref()
            && self.text_selection().is_some_and(|(held, _)| !path_holds(p, held))
            && (keyboard || self.node(p).is_some_and(|n| n.input.is_some()) || self.commit.virtual_inputs.contains_key(p))
            && !self.menu_item(p)
        {
            self.clear_text_selection();
        }
        let mut changed = false;
        if moved {
            let (phys_changed, phys_shared) = self.physical_focus_lost_shared(app);
            changed = phys_changed;
            if phys_shared {
                app.notify_state_changed();
            }
        }
        let prev = self.kbd.focus.path();
        let next = path.as_deref();
        if sync_all { self.kbd.synced_inputs_gen = self.kbd.synced_inputs_gen.wrapping_add(1); }
        let synced_gen = self.kbd.synced_inputs_gen;
        let synced_inputs = &mut self.kbd.synced_inputs;
        let mut sync_one = |p: &str, input: &mut crate::el::InputSpec, text_spec: Option<&mut crate::cold::SharedBox<crate::el::TextSpec>>, focused: bool| -> bool {
            let endpoint = prev == Some(p) || next == Some(p);
            let desired = focus_machine::SyncedInputFlags::of(input, focused);
            let mut flags_need_sync = false;
            if input.access.is_some() {
                if let Some((last, seen_gen)) = synced_inputs.get_mut(p) {
                    if sync_all {
                        *seen_gen = synced_gen;
                    }
                    flags_need_sync = *last != desired;
                } else {
                    flags_need_sync = desired.has_syncable();
                }
            }
            if !sync_all && !endpoint {
                return false;
            }
            let select_now = moved && focused && select_all && input.select_all_on_focus;
            let do_sync = (moved && !sync_all && endpoint)
                || flags_need_sync
                || select_now
                || input_needs_sync(input, focused, focused || input.edit.is_secure());
            if !do_sync {
                return false;
            }
            let Some(did) = sync_input_focus(input, text_spec, app.states(), focused, select_now) else { return false; };
            if input.access.is_some() {
                if let Some((last, seen_gen)) = synced_inputs.get_mut(p) {
                    *last = desired;
                    *seen_gen = synced_gen;
                } else {
                    synced_inputs.insert(p.to_owned(), (desired, synced_gen));
                }
            }
            // Calling the mutable accessor bumps a `Tracked<TextEdit>` even when the flags already
            // matched; re-measure within this commit so any enclosing `region` records the new
            // version instead of rebuilding once on the next unrelated commit.
            did || (sync_all && flags_need_sync)
        };
        let mut reveal_caret = false;
        let mut saw_revealed = false;
        let mut visit_node = |n: &mut Node| {
            #[cfg(test)]
            note_focus_input_visit();
            let Some(input_ref) = n.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.input.as_deref()) else {
                return;
            };
            let p = n.path.as_str();
            let endpoint = prev == Some(p) || next == Some(p);
            if !sync_all && !endpoint {
                if input_ref.edit.masking() == crate::edit::Masking::Shown {
                    saw_revealed = true;
                }
                return;
            }
            if let Some(ex) = n.cold.extra_mut()
                && let Some(input) = ex.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some()).and_then(|r| r.input.as_deref_mut())
            {
                let focused = next == Some(n.path.as_str());
                if moved && focused && input.reveal_caret_on_focus {
                    reveal_caret = true;
                }
                changed |= sync_one(n.path.as_str(), input, ex.text.as_mut().map(|t| &mut t.spec), focused);
                if input.edit.masking() == crate::edit::Masking::Shown {
                    saw_revealed = true;
                }
            }
        };
        if let Some(inputs) = known_inputs {
            for &i in inputs {
                visit_node(&mut self.tree.nodes[i]);
            }
        } else if self.tree.input_indices.is_fresh(self.tree.nodes_gen(), &self.tree.nodes) {
            let nodes = &mut self.tree.nodes;
            let inputs = &self.tree.input_indices.inputs;
            for &i in inputs {
                visit_node(&mut nodes[i]);
            }
        } else {
            for n in &mut self.tree.nodes {
                visit_node(n);
            }
        }
        drop(visit_node);
        if saw_revealed {
            self.commit.note_revealed();
        }
        for (p, input) in &mut self.commit.virtual_inputs {
            let focused = next == Some(p.as_str());
            if moved && focused && input.reveal_caret_on_focus {
                reveal_caret = true;
            }
            changed |= sync_one(p.as_str(), input, None, focused);
        }
        if sync_all && !synced_inputs.is_empty() {
            synced_inputs.retain(|_, (_, g)| *g == synced_gen);
        }
        if reveal_caret {
            self.edit.caret_follow = true;
        }
        let shown = (self.kbd.focus.keyboard(), self.kbd.focus.shown());
        for effect in self.kbd.focus.step(focus_machine::FocusEvent::Set { path, keyboard, keep_entry }) {
            match effect {
                focus_machine::FocusEffect::Moved => {
                    self.kbd.focus_gen = self.kbd.focus_gen.wrapping_add(1);
                    self.on_focus_moved_keymap();
                    self.cancel_pending_pastes();
                    self.ime_area = None;
                    // Only ask the host to cancel/restart IME when leaving an active composition
                    // or on Android (InputMethodManager caches the prior field's buffer). On Linux
                    // (Wayland `zwp_text_input_v3` and X11 XIM), toggling disable/enable on an
                    // idle field-to-field focus move deactivates fcitx5 and resets the active
                    // input method back to the default layout.
                    if had_composition || cfg!(target_os = "android") {
                        self.edit.ime_reset = true;
                    }
                    self.edit.caret_blink.activity();
                    self.edit.blur_links();
                }
            }
        }
        if let Some((mark, at)) = self.focused_index().and_then(|f| landmark_of(&self.tree.nodes, f).map(|m| (m, f))) {
            let (mark, at) = (self.tree.nodes[mark].path.to_string(), self.tree.nodes[at].path.to_string());
            self.kbd.focus.remember_scope(mark, at);
        }
        self.reconcile_native_view_focus(moved, keep_entry);
        self.sync_side_focus(app);
        if moved {
            self.cancel_pending_caret();
            if let Some(fi) = self.focused_index() && self.is_caret_browsing_node(&self.tree.nodes[fi]) {
                self.enter_caret_browsing_focus(fi);
            }
        }
        // A hover group keyboard focus enters or leaves hovers or rests now (`El::hover_group`).
        // Focus that stayed where it was, shown as it was (every commit's focus pass, most of
        // the time), moves no group: the frame's own interaction pass sees the rest.
        let regrouped = moved || shown != (self.kbd.focus.keyboard(), self.kbd.focus.shown());
        if regrouped && (self.tree.has_group_motion || self.tree.has_hover_scale || self.tree.has_group_scale || self.tree.has_hover_group) {
            changed |= self.update_interaction(None);
        }
        changed
    }

    /// Where focus goes when the element holding it leaves the tree or can't hold it anymore (a
    /// deleted row, a closed tab, a decided prompt, a control disabled while focused, a pane closed
    /// under it) and nothing else asked for it. It and [`Self::fallback_in_new`] (a region kept
    /// from an earlier commit, or a control rebuilt disabled) share one rule, [`rescue`], looking
    /// first inside its nearest container that survived and then further out:
    /// - **It was a Tab stop:** the next Tab stop after it in that container, else the one before,
    ///   else the container itself when it is one, then the same in the next container out; only
    ///   when no container out to the root has a Tab stop left does focus go to any control. A
    ///   keyboard user lands where Tab would go, as a desktop agent app's focus rescue does,
    ///   not on a control Tab never reaches.
    /// - **Before either:** focus that was in a roving group (on an item, or on a control inside one,
    ///   a tab's Close button) goes to another of that group's items, the next, else the previous:
    ///   the next tab, not the next tab's Close button.
    /// - **It wasn't** (an item of a roving group, a control out of the Tab order): the next control
    ///   after it that can take focus, else the one before, else the container, as a native list
    ///   hands its selection to the neighbour.
    ///
    /// Without a rescue focus fell to nothing: a screen reader went back to the window and Tab
    /// started over at its top. Windows that want focus to end with the control that held it can
    /// opt out with [`Cx::no_focus_rescue`](crate::Cx::no_focus_rescue). A modal's own focus is
    /// left to the modal machine, which returns it where it was.
    pub(super) fn focus_fallback(&self, nodes: &[Node]) -> Option<String> {
        // A field that Escape blurred and that then closed (a comment box cancelled, gone once
        // its exit ends) counts as focused: the keyboard was on it, and nothing took focus since.
        let gone = self.kbd.focus.path().or_else(|| self.kbd.focus.now_or_blurred().or(self.kbd.focus.tab_start()).filter(|_| self.kbd.focus.keyboard()))?;
        // `Tx::blur` says nothing has focus: it hands nothing on, unlike Escape or a deleted row.
        if self.kbd.focus.path().is_none() && !self.kbd.focus.handoff() { return None; }
        let Some(at) = self.tree.find_path(gone, |_| true) else {
            // An offscreen field had no layout node. Only a moved node lost its path, or one whose
            // rebuilt replacement took it over: a control rebuilt disabled (Send as its prompt
            // sends) still has to hand focus on, which `fallback_in_new` does from the new tree.
            let old = self.tree.nodes.get(*self.tree.node_index.get(self.tree.path_ids.get(gone)?)?)?;
            let disabled_here = nodes.iter().enumerate().any(|(j, n)| n.path == gone && !self.can_take_focus_in(nodes, j));
            if !old.is_moved_stub() && !disabled_here { return None; }
            return self.fallback_in_new(gone, nodes);
        };
        // The control that held it is still in the tree, even when a model cleared its flag or a
        // commit hid it: nothing takes its keyboard. One that can't hold focus any more (disabled
        // while focused, as a Send button is while its prompt sends) hands it on as if it had left,
        // as a desktop agent app's focus rescue does; focus never falls to the window.
        if nodes.iter().enumerate().any(|(j, n)| n.path == gone && self.can_take_focus_in(nodes, j)) { return None; }
        if self.kbd.focus.path().is_none() && self.tree.nodes[at].input.is_none() { return None; }
        if self.modal_containing(at).is_some() { return None; }
        let new: rustc_hash::FxHashMap<&str, usize> = nodes.iter().enumerate().map(|(j, n)| (n.path.as_str(), j)).collect();
        // Building the new tree hands an old node's path and id to the node that replaces it and
        // leaves it without a path, so a control still here can look absent. Resolve those by id.
        let at_new = |i: usize| -> Option<usize> {
            let n = &self.tree.nodes[i];
            if !n.path.is_empty() { return new.get(n.path.as_str()).copied(); }
            self.tree.node_index.get(&n.id).copied()
                .filter(|&j| nodes.get(j).is_some_and(|m| m.id == n.id))
        };
        // A node built this commit may have no box yet, and is judged by the size its old node
        // had; one laid out keeps its own box, so a collapsed or hidden control takes no focus.
        let unlaid = |j: usize| nodes[j].local.w <= 0.0 && nodes[j].local.h <= 0.0;
        let survivor = |i: usize| at_new(i)
            .filter(|&j| self.locally_focusable(&nodes[j])
                && (node_sized(nodes, j) || (unlaid(j) && node_sized(&self.tree.nodes, i)))
                && node_visible(nodes, j)
                && !ancestor_disabled(nodes, j));
        let within = |j: usize, s: usize| {
            // Compare in the new tree where both ends are in it; a node that left keeps its old
            // path, so the scan still reaches the siblings after it.
            let (p, root) = match (at_new(j), at_new(s)) {
                (Some(p), Some(r)) => (nodes[p].path.as_str(), nodes[r].path.as_str()),
                _ => (self.tree.nodes[j].path.as_str(), self.tree.nodes[s].path.as_str()),
            };
            root.is_empty() || (p.len() > root.len() && p.starts_with(root) && p.as_bytes()[root.len()] == b'/')
        };
        // Each surviving container, nearest first, with its descendants' span in the old tree.
        let mut scopes = Vec::new();
        for s in ancestor_indices(&self.tree.nodes, self.tree.nodes[at].parent()) {
            if at_new(s).is_some() {
                scopes.push((s, (s + 1..self.tree.nodes.len()).find(|&j| !within(j, s)).unwrap_or(self.tree.nodes.len())));
            }
        }
        // The container itself counts after its children, when it takes focus (a list row whose
        // comment box closed under it).
        // Focus that was in a roving group (on an item, or on a control inside one: a tab's Close
        // button) goes first to another item of that group, where the keys move inside it (the
        // next tab, not the next tab's Close button).
        let home = self.roving_home_in(&self.tree.nodes, at).and_then(at_new);
        let item = |i: usize| survivor(i).filter(|&j| home.is_some() && self.group_in(nodes, j) == home);
        let tab = |i: usize| survivor(i).filter(|&j| self.tab_stop_in(nodes, j));
        let lost_tab_stop = self.tree.nodes[at].focus.order >= 0 && self.focus_group(at).is_none();
        rescue(lost_tab_stop, at, &scopes, &item, &tab, &survivor).map(|j| nodes[j].path.to_string())
    }

    /// [`Self::focus_fallback`] when the old tree holds the part that had focus only as a moved
    /// stub (a region kept from an earlier commit, a virtual row): the nearest container of it in
    /// the new tree takes focus when it can (a diff line whose comment box closed), else its first
    /// control.
    /// A control still here that can't take focus any more (disabled while focused, inside a
    /// region kept from an earlier commit) hands it on as [`Self::focus_fallback`] does: the next
    /// control after it in its nearest container that has one, else the one before, else that
    /// container.
    pub(super) fn fallback_in_new(&self, gone: &str, nodes: &[Node]) -> Option<String> {
        if self.has_window_modal() { return None; }
        let can = |j: usize| self.locally_focusable(&nodes[j]) && node_shown(nodes, j) && !ancestor_disabled(nodes, j);
        if let Some(at) = nodes.iter().position(|n| n.path == gone) {
            if self.can_take_focus_in(nodes, at) { return None; }
            let mut scopes = Vec::new();
            let mut p = gone;
            while let Some(k) = p.rfind('/') {
                p = &p[..k];
                let Some(c) = nodes.iter().position(|n| n.path == p) else { continue };
                let inside = |m: usize| nodes[m].path.len() > p.len() && nodes[m].path.starts_with(p) && nodes[m].path.as_bytes()[p.len()] == b'/';
                scopes.push((c, (c + 1..nodes.len()).find(|&m| !inside(m)).unwrap_or(nodes.len())));
            }
            let any = |m: usize| can(m).then_some(m);
            let home = self.roving_home_in(nodes, at);
            let item = |m: usize| (can(m) && home.is_some() && self.group_in(nodes, m) == home).then_some(m);
            let tab = |m: usize| (can(m) && self.tab_stop_in(nodes, m)).then_some(m);
            return rescue(self.tab_stop_in(nodes, at), at, &scopes, &item, &tab, &any).map(|m| nodes[m].path.to_string());
        }
        let mut p = gone;
        while let Some(k) = p.rfind('/') {
            p = &p[..k];
            let Some(j) = nodes.iter().position(|n| n.path == p) else { continue };
            let inside = |m: usize| nodes[m].path.len() > p.len() && nodes[m].path.starts_with(p) && nodes[m].path.as_bytes()[p.len()] == b'/';
            return std::iter::once(j).chain((j + 1..nodes.len()).take_while(|&m| inside(m))).find(|&m| can(m)).map(|m| nodes[m].path.to_string());
        }
        None
    }
}
