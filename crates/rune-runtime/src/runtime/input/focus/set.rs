//! Focus transitions: setting focus, the entry pass and its change callbacks.

use super::*;

#[doc(hidden)] pub mod fallback;

impl RuntimeCore {
    /// Whether `path` is inside an open menu (`role("menu")` on a modal or its child), and isn't
    /// a text field there.
    fn menu_item(&self, path: &str) -> bool {
        let Some(i) = self.live(path) else {
            return false;
        };
        self.tree.node(i).input.is_none()
            && !self.commit.virtual_inputs.contains_key(path)
            && ancestor_indices(&self.tree, Some(i)).any(|j| {
                self.tree.node(j)
                    .handlers
                    .get()
                    .is_some_and(|h| h.modal.is_some())
                    && self.is_menu_modal(j)
            })
    }

    /// Wrapping counter incremented whenever keyboard focus moves to a different element path.
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn focus_gen(&self) -> u64 {
        self.kbd.focus_gen
    }

    /// Records an incoming navigation key: `Tab` enters keyboard focus modality up front; other
    /// navigation keys defer that flip until focus moves, a control acts, or a new popover/modal
    /// opens in the same commit.
    #[inline]
    pub(crate) fn note_nav_key(&mut self, ev: &KeyEvent, ext_mod: bool) {
        if !ext_mod && navigates(ev) && ev.key == crate::Key::Tab {
            self.kbd.pending_nav_key = false;
            self.kbd.focus.step(focus_machine::FocusEvent::Navigated);
        } else {
            self.kbd.pending_nav_key = !ext_mod && navigates(ev);
        }
    }

    /// The occupied, non-inert, non-disabled, non-modal-blocked `NativeViewId` on the currently
    /// focused node, if any.
    fn focused_native_view_id(&self) -> Option<crate::NativeViewId> {
        let i = self.focused_index()?;
        let n = self.tree.node(i);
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
        nv.takes_tab_focus().then(|| nv.view_id())
    }

    fn find_live_native_view_node(&self, view: crate::NativeViewId) -> Option<usize> {
        crate::runtime::input::find_rev_present_safe(&self.tree, |i| {
            self.can_focus(i)
                && self.tree.node(i)
                    .native_view
                    .as_ref()
                    .is_some_and(|nv| nv.view_id() == view && nv.takes_tab_focus())
        })
    }

    fn reconcile_native_view_focus(&mut self, moved: bool, keep_entry: bool) {
        let focused_view = self.focused_native_view_id();
        self.kbd
            .native_view_focus
            .reconcile(focused_view, moved, keep_entry);
    }

    /// Takes the latest deferred platform first-responder command for hosted `El::native_view`
    /// containers (`Enter` or `Reclaim`).
    #[cfg_attr(
        not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "windows",
            target_arch = "wasm32",
            all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
            any(test, feature = "test-helpers")
        )),
        allow(dead_code)
    )]
    #[inline]
    #[doc(hidden)] pub fn take_native_view_focus_command(
        &mut self,
    ) -> Option<crate::native_view::focus::ResponderCommand> {
        self.kbd.native_view_focus.take_command()
    }

    /// Applies inbound platform focus notifications from hosted `El::native_view` containers.
    /// Returns `true` when focus or focus-ring visibility changed and a repaint is needed.
    #[cfg_attr(
        not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "windows",
            target_arch = "wasm32",
            all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
            any(test, feature = "test-helpers")
        )),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn apply_native_view_focus_events(
        &mut self,
        app: &mut dyn AppDriver,
        events: Vec<crate::native_view::focus::PlatformFocusEvent>,
    ) -> bool {
        use crate::native_view::focus::PlatformFocusEvent;
        let mut changed = false;
        for ev in events {
            match ev {
                PlatformFocusEvent::Entered { view, seq } => {
                    if self.kbd.native_view_focus.on_entered(view, seq) && self.kbd.focus.keyboard()
                    {
                        changed = true;
                    }
                }
                PlatformFocusEvent::Refused { view, seq } => {
                    if self.kbd.native_view_focus.on_refused(view, seq) && self.kbd.focus.keyboard()
                    {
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
                    let path = self.tree.node(idx).path.clone();
                    let already = self.kbd.focus.is(&path) && !self.kbd.focus.keyboard();
                    self.kbd.native_view_focus.on_clicked_in(view);
                    if !already {
                        self.kbd.native_view_focus.set_syncing_from_platform(true);
                        let (_moved, _cb_dirty) =
                            self.set_focus_notifying(app, Some(path.to_string()), false);
                        self.kbd.native_view_focus.set_syncing_from_platform(false);
                        changed = true;
                    }
                }
                PlatformFocusEvent::TabbedOut { view, dir } => {
                    let focused_view = self.focused_native_view_id();
                    let ios_tap_in =
                        cfg!(target_os = "ios") && self.find_live_native_view_node(view).is_some();
                    if !self
                        .kbd
                        .native_view_focus
                        .accepts_tab_out(view, focused_view)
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

    #[doc(hidden)] pub fn set_focus(
        &mut self,
        app: &mut dyn AppDriver,
        path: Option<String>,
        keyboard: bool,
    ) -> bool {
        let (changed, cb_changed) = self.set_focus_notifying(app, path, keyboard);
        changed || cb_changed
    }

    /// Focuses the first reachable `El::autofocus` control in the current tree when nothing is
    /// focused yet (used by standalone `PopupHost` child surfaces whose root is not an `El::modal`).
    #[doc(hidden)] pub fn focus_autofocus(&mut self, app: &mut dyn AppDriver) -> bool {
        if self.has_focus() {
            return false;
        }
        let Some(path) = self.tree
            .walk_present()
            .find(|&i| self.tree.node(i).focus.autofocus && self.can_focus(i))
            .map(|i| self.tree.node(i).path.to_string())
        else {
            return false;
        };
        let _ = self.set_focus(app, Some(path), true);
        self.has_focus()
    }

    #[doc(hidden)] pub fn set_focus_notifying(
        &mut self,
        app: &mut dyn AppDriver,
        path: Option<String>,
        keyboard: bool,
    ) -> (bool, bool) {
        self.set_focus_notifying_with_select(app, path, keyboard, keyboard)
    }

    #[doc(hidden)] pub fn set_focus_notifying_with_select(
        &mut self,
        app: &mut dyn AppDriver,
        path: Option<String>,
        keyboard: bool,
        select_all: bool,
    ) -> (bool, bool) {
        self.set_focus_notifying_with_links(
            app,
            path,
            keyboard,
            select_all,
            link_focus::LinkFocusEntry::None,
        )
    }

    #[doc(hidden)] pub fn set_focus_notifying_with_links(
        &mut self,
        app: &mut dyn AppDriver,
        path: Option<String>,
        keyboard: bool,
        select_all: bool,
        link_entry: link_focus::LinkFocusEntry,
    ) -> (bool, bool) {
        let (changed, cb_changed, cb_tx) =
            self.set_focus_collecting_with_links(app, path, keyboard, select_all, link_entry);
        if let Some(mut cb_tx) = cb_tx {
            self.finish_focus_tx(app, &mut cb_tx);
        }
        (changed, cb_changed)
    }

    /// Sets focus like [`Self::set_focus_notifying_with_select`], returning any callback
    /// transaction instead of latching and merging it into `self.frame.pending`, so callers with
    /// an active `Tx` (such as [`Self::focus_and_reveal`]) can inspect and fold it into the same
    /// frame.
    #[doc(hidden)] pub fn set_focus_collecting_with_links(
        &mut self,
        app: &mut dyn AppDriver,
        path: Option<String>,
        keyboard: bool,
        select_all: bool,
        link_entry: link_focus::LinkFocusEntry,
    ) -> (bool, bool, Option<Tx>) {
        let old_path = self.kbd.focus.owned();
        let old_link = self.edit.link_focus();
        let moved = old_path.as_deref() != path.as_deref();
        let restored_prev_vf = (moved && self.commit.virtual_focus.is_some()).then(|| {
            std::mem::replace(&mut self.commit.prev_virtual_focus, self.commit.virtual_focus.clone())
        });
        let changed = self.set_focus_entry(
            app,
            path,
            keyboard,
            focus_machine::FocusPass::Settle,
            select_all,
        );
        match link_entry {
            link_focus::LinkFocusEntry::None => {}
            link_focus::LinkFocusEntry::Enter { backward } => {
                if let Some(i) = self.focused_index()
                    && self.tree.node(i).input.is_none()
                {
                    self.edit.enter_links(self.tree.node(i), backward);
                }
            }
            link_focus::LinkFocusEntry::Index(k) => self.edit.set_link_focus(k),
        }
        let focus_cb = if moved {
            self.notify_focus_change(app, old_path.as_deref(), None)
        } else {
            None
        };
        if let Some(prev) = restored_prev_vf {
            self.commit.prev_virtual_focus = prev;
        }
        let space_cb = if (moved || self.edit.link_focus() != old_link) && self.kbd.armed_space.is_held() {
            self.disarm_space_collecting(app)
        } else {
            None
        };
        let link_cb = self.notify_link_focus_change(app, None);
        let mut combined: Option<(bool, bool, Tx)> = None;
        for cb in [focus_cb, space_cb, link_cb].into_iter().flatten() {
            combined = Some(match combined {
                None => cb,
                Some((d1, s1, mut tx1)) => {
                    merge(&mut tx1, cb.2);
                    (d1 || cb.0, s1 || cb.1, tx1)
                }
            });
        }
        if let Some((dirty, cb_shared, cb_tx)) = combined {
            if dirty {
                self.commit.dirty = true;
                self.commit.note_state_mutated();
            }
            if cb_shared {
                app.notify_state_changed();
            }
            return (changed, dirty, Some(cb_tx));
        }
        (changed, false, None)
    }

    #[doc(hidden)] pub fn finish_focus_tx(&mut self, app: &mut dyn AppDriver, cb_tx: &mut Tx) {
        self.latch_requests(app, cb_tx);
        self.schedule_tx_wakes(cb_tx);
        merge(&mut self.frame.pending, std::mem::take(cb_tx));
    }

    /// Delivers `El::on_focus_change` and `El::on_focus_within_change` for a transition from
    /// `old_path` to the current `self.kbd.focus.path()`, leaves before enters, innermost first.
    /// Returns `(local_dirty, shared_dirty, merged_tx)`.
    #[doc(hidden)] pub fn notify_focus_change(
        &mut self,
        app: &mut dyn AppDriver,
        old_path: Option<&str>,
        old_nodes: Option<(&types::OldTreeScratch, &types::CommitUndo)>,
    ) -> Option<(bool, bool, Tx)> {
        let new_path = self.kbd.focus.owned();
        let new_ref = new_path.as_deref();
        let calls: Vec<(crate::el::WindowFocusFn, bool, bool, bool, &str)> = {
            let old_view = old_nodes.map(|(s, u)| self.tree.old_tree_view(s, u));
            let old_nodes = old_view.as_ref();
            let find = |path: &str,
                        within: bool,
                        allow_old: bool|
             -> Option<(crate::el::WindowFocusFn, bool)> {
                let handler = |n: &Node| {
                    let h = n.handlers.get()?;
                    if within { h.on_focus_within_change.clone() } else { h.on_focus_change.clone() }
                };
                self.tree
                    .find_path(path, |i| {
                        allow_old || old_nodes.is_some() || !self.subtree_exiting(i)
                    })
                    .and_then(|i| handler(self.tree.node(i)).map(|f| (f, self.is_node_local_only(i))))
                    .or_else(|| {
                        allow_old
                            .then(|| {
                                let old = old_nodes?;
                                let i = old.old_slot_in_undo_by_path(path)?;
                                let n = old.old_node(i)?;
                                handler(n).map(|f| (f, super::super::action::nodes_local_only_old(old, i)))
                            })
                            .flatten()
                    })
                    .or_else(|| self.find_virtual_focus_handler(path, within, allow_old, old_nodes))
            };
            let mut out = Vec::new();
            if let Some(old) = old_path {
                if let Some((f, local)) = find(old, false, true) { out.push((f, false, local, false, old)); }
                for anc in ancestor_paths(old) {
                    if new_ref.is_some_and(|n| path_holds(anc, n)) { break; }
                    if let Some((f, local)) = find(anc, true, true) { out.push((f, false, local, true, anc)); }
                }
            }
            if let Some(new) = new_ref {
                if let Some((f, local)) = find(new, false, false) { out.push((f, true, local, false, new)); }
                for anc in ancestor_paths(new) {
                    if old_path.is_some_and(|o| path_holds(anc, o)) { break; }
                    if let Some((f, local)) = find(anc, true, false) { out.push((f, true, local, true, anc)); }
                }
            }
            out
        };
        if calls.is_empty() {
            return None;
        }
        let mut out = Tx::default();
        let mut dirty = false;
        let mut shared_dirty = false;
        for (f, focused, node_local, within, path) in calls {
            let mut one = self.transaction(app);
            f(app.states(), focused, &mut one);
            if node_local { one.local_only = true; }
            if std::mem::take(&mut one.live_only) {
                one.strip_live_only_motion();
            } else {
                dirty = true;
                if !one.local_only { shared_dirty = true; }
                #[cfg(debug_assertions)]
                self.commit.watch.meter.handler(
                    if within { "on_focus_within_change" } else { "on_focus_change" },
                    Some(path),
                    None,
                );
            }
            #[cfg(not(debug_assertions))]
            let _ = (within, path);
            merge(&mut out, one);
        }
        Some((dirty, shared_dirty, out))
    }

    #[doc(hidden)] pub fn set_focus_entry(
        &mut self,
        app: &mut dyn AppDriver,
        path: Option<String>,
        keyboard: bool,
        pass: focus_machine::FocusPass,
        select_all: bool,
    ) -> bool {
        self.set_focus_entry_with_inputs(app, path, keyboard, pass, select_all, None)
    }

    #[doc(hidden)] pub fn set_focus_entry_with_inputs(
        &mut self,
        app: &mut dyn AppDriver,
        path: Option<String>,
        keyboard: bool,
        pass: focus_machine::FocusPass,
        select_all: bool,
        known_inputs: Option<&[usize]>,
    ) -> bool {
        let (keep_entry, sync_all) = pass.flags();
        let had_text_drag = self.edit.text_drag.is_engaged();
        self.edit.on_input_focus_change(path.as_deref());
        if had_text_drag && !self.edit.text_drag.is_engaged() {
            self.finish_cancelled_text_drag();
        }
        let moved = self.kbd.focus.path() != path.as_deref();
        if moved || path.is_none() { self.edit.pending_period_space = None; }
        let had_empty_preedit = moved && std::mem::take(&mut self.edit.ime_empty_preedit);
        let had_composition =
            moved && (self.composing(app) || self.app_ime_composing(app) || had_empty_preedit);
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
            && self
                .text_selection()
                .is_some_and(|(held, _)| !path_holds(p, held))
            && (keyboard
                || self.node(p).is_some_and(|n| n.input.is_some())
                || self.commit.virtual_inputs.contains_key(p))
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
        let next = path.as_deref();
        let focused_model = next.and_then(|np| {
            self.node(np)
                .and_then(|n| n.input.as_deref())
                .or_else(|| self.commit.virtual_inputs.get(np).map(Box::as_ref))
                .filter(|inp| inp.access.is_some())
                .map(|inp| inp.edit.weak_history())
        });
        let prev = self.kbd.focus.path();
        if sync_all {
            self.kbd.synced_inputs_gen = self.kbd.synced_inputs_gen.wrapping_add(1);
        }
        let synced_gen = self.kbd.synced_inputs_gen;
        let synced_inputs = &mut self.kbd.synced_inputs;
        let plan_sync = |synced_inputs: &mut rune_core::fx::FxHashMap<
            String,
            (focus_machine::SyncedInputFlags, u64),
        >,
                         p: &str,
                         input: &crate::el::InputSpec,
                         focused: bool|
         -> Option<(focus_machine::SyncedInputFlags, bool, bool)> {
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
                return None;
            }
            let select_now = moved && focused && select_all && input.select_all_on_focus;
            let do_sync = (moved && !sync_all && endpoint)
                || flags_need_sync
                || select_now
                || input_needs_sync(input, focused, focused || input.edit.is_secure());
            do_sync.then_some((desired, flags_need_sync, select_now))
        };
        let mut finished_ime = false;
        let mut apply_sync = |synced_inputs: &mut rune_core::fx::FxHashMap<
            String,
            (focus_machine::SyncedInputFlags, u64),
        >,
                              p: &str,
                              input: &mut crate::el::InputSpec,
                              text_spec: Option<&mut crate::cold::SharedBox<crate::el::TextSpec>>,
                              focused: bool,
                              desired: focus_machine::SyncedInputFlags,
                              flags_need_sync: bool,
                              select_now: bool|
         -> bool {
            let Some((did, fin)) = sync_input_focus(input, text_spec, app.states(), focused, select_now) else {
                return false;
            };
            finished_ime |= fin;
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
        let mut saw_newly_secured = false;
        let mut visit_node = |n: &mut Node| {
            #[cfg(any(test, feature = "test-helpers"))]
            note_focus_input_visit();
            let Some(cold_ref) = n.cold.get() else {
                return;
            };
            let Some(input_ref) = cold_ref.rare.get().and_then(|r| r.input.as_deref()) else {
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
            let focused = next == Some(p);
            if !focused
                && input_ref.access.is_some()
                && focused_model.as_ref().is_some_and(|m| input_ref.edit.matches_history(m))
            {
                if sync_all && let Some((_, seen_gen)) = synced_inputs.get_mut(p) {
                    *seen_gen = synced_gen;
                }
                if input_ref.edit.masking() == crate::edit::Masking::Shown {
                    saw_revealed = true;
                }
                if input_ref.edit.focused
                    && let Some(input) = n.cold.extra_mut()
                        .and_then(|ex| ex.cold.get_mut_if_some())
                        .and_then(|c| c.rare.get_mut_if_some())
                        .and_then(|r| r.input.as_deref_mut())
                {
                    input.edit.focused = false;
                }
                return;
            }
            if moved && focused && input_ref.reveal_caret_on_focus {
                reveal_caret = true;
            }
            let was_secure = n.in_secure() || n.is_secure();
            let plan = plan_sync(synced_inputs, p, input_ref, focused);
            let mut is_secure = input_ref.edit.is_secure();
            let cold_a11y_secure = cold_ref.a11y.secure;
            // Read-only fast path: skip `Rc::make_mut` on CoW-shared `NodeCold`/`InputSpec` when
            // no focus or flag sync is needed (preventing full-document clones on unchanged memo
            // or retained inputs during sibling commits).
            if let Some((desired, flags_need_sync, select_now)) = plan {
                if let Some(ex) = n.cold.extra_mut() {
                    if let Some(input) = ex
                        .cold
                        .get_mut_if_some()
                        .and_then(|c| c.rare.get_mut_if_some())
                        .and_then(|r| r.input.as_deref_mut())
                    {
                        changed |= apply_sync(
                            synced_inputs,
                            n.path.as_str(),
                            input,
                            ex.text.as_mut().map(|t| &mut t.spec),
                            focused,
                            desired,
                            flags_need_sync,
                            select_now,
                        );
                        if input.edit.masking() == crate::edit::Masking::Shown {
                            saw_revealed = true;
                        }
                        is_secure = input.edit.is_secure();
                    }
                    if is_secure
                        && !ex.cold.get().is_some_and(|c| c.a11y.secure)
                        && let Some(c) = ex.cold.get_mut_if_some()
                    {
                        c.a11y.secure = true;
                    }
                }
            } else {
                if input_ref.edit.masking() == crate::edit::Masking::Shown {
                    saw_revealed = true;
                }
                if is_secure
                    && !cold_a11y_secure
                    && let Some(c) = n.cold.get_mut_if_some()
                {
                    c.a11y.secure = true;
                }
            }
            if !was_secure && (is_secure || n.is_secure()) {
                n.flags.set(types::NodeFlags::IN_SECURE, true);
                saw_newly_secured = true;
            }
        };
        if let Some(inputs) = known_inputs {
            for &i in inputs {
                visit_node(self.tree.node_mut(i));
            }
        } else if let Some(n_inputs) = self.tree.fresh_input_indices().map(|ii| ii.inputs.len()) {
            for k in 0..n_inputs {
                let i = self.tree.input_indices.inputs[k];
                visit_node(self.tree.node_mut(i));
            }
        } else {
            self.tree.for_each_node_mut(&mut visit_node);
        }
        drop(visit_node);
        if saw_revealed {
            self.commit.note_revealed();
        }
        for (p, input) in &mut self.commit.virtual_inputs {
            let focused = next == Some(p.as_str());
            if !focused
                && input.access.is_some()
                && focused_model.as_ref().is_some_and(|m| input.edit.matches_history(m))
            {
                if sync_all && let Some((_, seen_gen)) = synced_inputs.get_mut(p.as_str()) {
                    *seen_gen = synced_gen;
                }
                if input.edit.focused {
                    input.edit.focused = false;
                }
                continue;
            }
            if moved && focused && input.reveal_caret_on_focus {
                reveal_caret = true;
            }
            if let Some((desired, flags_need_sync, select_now)) =
                plan_sync(synced_inputs, p.as_str(), input, focused)
            {
                changed |= apply_sync(
                    synced_inputs,
                    p.as_str(),
                    input,
                    None,
                    focused,
                    desired,
                    flags_need_sync,
                    select_now,
                );
            }
        }
        if sync_all && !synced_inputs.is_empty() {
            synced_inputs.retain(|_, (_, g)| *g == synced_gen);
        }
        if saw_newly_secured {
            self.note_in_place_secure_transition();
        }
        drop(apply_sync);
        if reveal_caret {
            self.edit.caret_follow = true;
        }
        if finished_ime {
            self.edit.ime_empty_preedit = false;
            self.kbd.clear_ime_key_up();
            self.edit.ime_reset = true;
            self.edit.composition_gen = self.edit.composition_gen.wrapping_add(1);
        }
        let shown = (self.kbd.focus.keyboard(), self.kbd.focus.shown());
        if !keep_entry {
            self.kbd.clear_modal_self_fallback();
        }
        for effect in self.kbd.focus.step(focus_machine::FocusEvent::Set {
            path,
            keyboard,
            keep_entry,
        }) {
            match effect {
                focus_machine::FocusEffect::Moved => {
                    self.prune_virtual_focus_if_moved();
                    self.track_focused_rows();
                    self.kbd.focus_gen = self.kbd.focus_gen.wrapping_add(1);
                    self.on_focus_moved_keymap();
                    if let Some(fi) = self.focused_index()
                        && let Some(gi) = self.focus_group(fi)
                        && self.tree.node(gi).focus_extra().is_some_and(|f| f.group_memory)
                    {
                        let gp = self.tree.node(gi).path.as_str().to_owned();
                        let fp = self.tree.node(fi).path.as_str().to_owned();
                        self.kbd.group_memory.insert(gp, fp);
                        if self.kbd.group_memory.len() > 256 {
                            self.kbd.group_memory.retain(|p, _| self.tree.index_of_path(p).is_some());
                        }
                    }
                    self.cancel_pending_pastes();
                    self.ime_area = None; self.edit.ime_area_override = None;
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
        if let Some((mark, at)) = self
            .focused_index()
            .and_then(|f| landmark_of(&self.tree, f).map(|m| (m, f)))
        {
            let (mark, at) = (
                self.tree.node(mark).path.to_string(),
                self.tree.node(at).path.to_string(),
            );
            self.kbd.focus.remember_scope(mark, at);
        }
        self.reconcile_native_view_focus(moved, keep_entry);
        self.sync_side_focus(app);
        if moved {
            self.cancel_pending_caret();
            if let Some(fi) = self.focused_index()
                && self.is_caret_browsing_node(self.tree.node(fi))
            {
                self.enter_caret_browsing_focus(fi);
            }
        }
        // A hover group keyboard focus enters or leaves hovers or rests now (`El::hover_group`).
        // Focus that stayed where it was, shown as it was (every commit's focus pass, most of
        // the time), moves no group: the frame's own interaction pass sees the rest.
        let regrouped = moved || shown != (self.kbd.focus.keyboard(), self.kbd.focus.shown());
        if regrouped
            && (self.tree.has_group_motion
                || self.tree.has_hover_scale
                || self.tree.has_group_scale
                || self.tree.has_hover_group)
        {
            changed |= self.update_interaction(None);
        }
        changed
    }
}
