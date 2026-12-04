//! A text field's own menu (right-click, macOS control-click, the Menu key and Shift+F10), as a
//! browser's menu over an editable field: a misspelled word's suggestions and Learn Spelling,
//! then Cut, Copy, Paste and, off macOS, Select All, then the app's Spellcheck setting
//! (`El::on_spellcheck`) and, where there are dictionaries to choose, its Spellcheck Languages
//! (`El::on_spellcheck_languages`). A field with its own `on_secondary_press` shows that instead.
//! The items read the app's names for them (`rune::set_labels`) each time the menu opens.
use super::input_click::hit;
use super::popup_fallback::{MenuKind, PopupFallbackEffect, PopupFallbackEvent, PopupFallbackState, step};
use super::*;
use crate::labels::label;
use crate::popup_menu::{PopupAnchor, Request};
use crate::{Key, Label, Mods, PopupItem, PopupMenu};

/// What a field menu's items act on once one is picked.
pub(crate) struct FieldMenu {
    path: String,
    /// The misspelled word the menu offers suggestions for: its byte range and text.
    word: Option<(usize, usize, String)>,
    suggestions: Vec<String>,
    toggle: Option<(bool, crate::el::WindowFocusFn)>,
    /// The dictionaries checking text when the menu opened, and what keeps a new choice.
    languages: Option<(Vec<String>, crate::el::LanguagesFn)>,
    /// App customization hook (`El::field_menu`) for non-built-in item picks.
    custom_pick: Option<(crate::el::FieldMenuPickFn, crate::FieldMenuContext)>,
}

impl FieldMenu {
    pub(in crate::runtime) fn path(&self) -> &str { &self.path }
}

/// A pending fallback field menu delivered to `App::on_field_menu`, awaiting
/// `Tx::resolve_field_menu`.
pub(crate) struct PendingFieldMenu {
    pub(crate) menu: PopupMenu,
    pub(crate) field: FieldMenu,
}

impl RuntimeCore {
    /// Opens field `path`'s menu at window point `at`, pressed at window point `hit_at`, or from
    /// the keyboard (`None`).
    fn field_menu_fallback_active(&self) -> bool {
        if self.host.text_menus {
            return false;
        }
        #[cfg(test)]
        if self.host.force_field_menu_fallback {
            return true;
        }
        self.host.menus.in_window || !crate::popup_menu_supported()
    }

    /// Word byte range when `(tx, ty)` lands directly on a non-whitespace word box in `e` (not
    /// in the blank space beside or below a field's text).
    fn field_word_hit(
        e: &crate::edit::TextEdit,
        l: TextFlow<'_>,
        h: input_click::Hit,
        tx: f32,
        ty: f32,
        s: f32,
        single: bool,
    ) -> Option<(usize, usize)> {
        if e.is_secure() || e.text.is_empty() {
            return None;
        }
        let (wa, wb) = input_click::unit_at(e, h, super::selectable::Unit::Word);
        if wa >= wb || e.text[wa..wb].trim().is_empty() {
            return None;
        }
        let (da, db) = e.display_selection_range(wa, wb);
        if da >= db {
            return None;
        }
        let px = tx * s;
        let max_y = (l.height() - 1e-3).max(0.0);
        let py = if single || tx < 0.0 { (ty * s).clamp(0.0, max_y) } else { (ty * s).max(0.0) };
        l.range_boxes(da, db, true)
            .into_iter()
            .any(|(bb, _)| px >= bb.x0 as f32 && px <= bb.x1 as f32 && py >= bb.y0 as f32 && py <= bb.y1 as f32)
            .then_some((wa, wb))
    }

    pub(in crate::runtime) fn build_field_menu(
        &self,
        app: &mut dyn AppDriver,
        i: usize,
        path: String,
        at: (f32, f32),
        hit_offset: Option<usize>,
    ) -> Option<(PopupMenu, FieldMenu)> {
        let input = self.tree.nodes[i].input.as_deref()?;
        let access = input.access.clone()?;
        let custom_hook = input.field_menu.clone();
        let secure = input.edit.is_secure();
        let read_only = self.is_node_read_only(i);
        let spell = input.spellcheck && !secure && !read_only;
        let toggle = std::iter::successors(Some(i), |&j| self.tree.nodes[j].parent)
            .find_map(|j| self.tree.nodes[j].handlers.on_spellcheck.clone());
        let keep = std::iter::successors(Some(i), |&j| self.tree.nodes[j].parent)
            .find_map(|j| self.tree.nodes[j].handlers.on_spellcheck_languages.clone());
        let (a, b, caret, word, suggestions, has_selection) = {
            let e = access(app.states());
            let (a, b) = e.range();
            let word = spell
                .then(|| crate::spell::misspelled(&e.text, None))
                .filter(|found| found.contains(&(a, b)))
                .map(|_| (a, b, e.text[a..b].to_owned()));
            let suggestions = word.as_ref().map(|w| crate::spell::suggest(&w.2)).unwrap_or_default();
            (a, b, e.focus, word, suggestions, e.has_any_selection())
        };
        let mut menu = PopupMenu::new();
        if word.is_some() {
            if suggestions.is_empty() {
                menu = menu.item(PopupItem::new("no-guesses", label(Label::NoGuesses)).enabled(false));
            }
            menu = menu.items(suggestions.iter().enumerate().map(|(n, s)| PopupItem::new(format!("suggestion-{n}"), s.clone())));
            menu = menu.separator().item(PopupItem::new("learn-spelling", label(Label::LearnSpelling))).separator();
        }
        let selected = has_selection && !secure;
        menu = menu
            .item(PopupItem::new("cut", label(Label::Cut)).enabled(selected && !read_only))
            .item(PopupItem::new("copy", label(Label::Copy)).enabled(selected))
            .item(PopupItem::new("paste", label(Label::Paste)).enabled(!read_only));
        if !cfg!(target_os = "macos") {
            menu = menu.item(PopupItem::new("select-all", label(Label::SelectAll)));
        }
        let toggle = (!read_only).then_some(toggle).flatten();
        let mut languages = None;
        if let Some((on, _)) = &toggle {
            menu = menu.separator().item(PopupItem::new("spellcheck", label(Label::Spellcheck)).checked(*on));
            // Desktop's dictionary picker (spellcheck.ts), where the platform has dictionaries
            // to choose: the last one stays, as the Spellcheck item is how to stop checking.
            let available = crate::spell::available_languages();
            if let Some(keep) = keep.filter(|_| !available.is_empty()) {
                let current = crate::spell::languages();
                let only = |tag: &String| current.len() == 1 && current[0] == *tag;
                // Named in the app's language, in the order of those names, as Desktop's
                // `nativeLanguageOptions` sorts its `Intl.DisplayNames`.
                let locale = crate::labels::locale();
                let name = |tag: &str| {
                    crate::labels::named(Label::Language(tag))
                        .or_else(|| locale.as_deref().and_then(|locale| crate::spell::language_name_in(tag, locale)))
                        .unwrap_or_else(|| crate::spell::language_name(tag))
                };
                let mut named: Vec<(String, &String)> = available.iter().map(|tag| (name(tag), tag)).collect();
                crate::spell::sort_names_in(&mut named, locale.as_deref().unwrap_or("en"));
                let items = named.into_iter().map(|(name, tag)| {
                    PopupItem::new(format!("language-{tag}"), name).checked(current.contains(tag)).enabled(!only(tag))
                });
                menu = menu.submenu_enabled(label(Label::SpellcheckLanguages), PopupMenu::new().items(items), *on);
                languages = Some((current, keep));
            }
        }
        let custom_pick = if let Some((build, on_pick)) = custom_hook {
            let ctx = crate::FieldMenuContext::new(
                crate::PointerPress { x: at.0, y: at.1 },
                hit_offset,
                caret,
                (a, b),
                word.as_ref().map(|(wa, wb, _)| (*wa, *wb)),
            );
            menu = build(app.states(), &ctx, menu);
            Some((on_pick, ctx))
        } else {
            None
        };
        Some((menu, FieldMenu { path, word, suggestions, toggle, languages, custom_pick }))
    }

    pub(in crate::runtime) fn field_menu(&mut self, app: &mut dyn AppDriver, path: String, at: (f32, f32), hit_at: Option<(f32, f32)>, one: &mut Tx) -> bool {
        let Some(i) = self.live(&path) else { return false };
        if self.node_disabled(i) { return false; }
        let field_key = self.tree.nodes[i].key.clone();
        let Some(input) = self.tree.nodes[i].input.as_deref() else { return false };
        if let (Some(f), Some((hx, hy))) = (input.on_pill_secondary.clone(), hit_at)
            && let Some(pill_id) = self.input_pill_at(i, hx, hy)
            && f(app.states(), &pill_id, crate::PointerPress { x: at.0, y: at.1 }, one)
        {
            return true;
        }
        let selection_change = input.selection_change.clone();
        let Some(access) = input.access.clone() else { return false };
        let (single, secure) = (input.single_line, input.edit.is_secure());
        let read_only = self.is_node_read_only(i);
        let spell = input.spellcheck && !secure && !read_only;
        let layout = self.tree.nodes[i].text_layout.clone();
        let point = hit_at.and_then(|(x, y)| self.input_text_point(i, x, y));
        let s = self.env.scale;
        let select_word = self.host.text_menus;
        if self.kbd.focus.path() != Some(path.as_str()) {
            self.set_focus(app, Some(path.clone()), false);
        }
        let (changed_sel, hit_offset) = {
            let e = access(app.states());
            e.set_single_line(single);
            let before = (e.anchor, e.focus);
            let mut hit_offset = None;
            if let (Some([tx, ty]), Some(l)) = (point, layout.as_ref().map(TextLayout::view))
                && e.preedit().is_none()
            {
                let h = hit(e, l, tx, ty, s, single);
                let caret = h.caret;
                hit_offset = Some(caret);
                let (a, b) = e.range();
                // A press in the selection keeps it for Cut and Copy. Elsewhere it moves the caret
                // there, selecting a misspelled word as Chromium does — and on a `host.text_menus`
                // touch host, selecting the word under the finger while leaving blank space beside
                // the text as a caret so the toolbar offers Paste.
                if a == b || caret < a || caret > b {
                    let word = spell
                        .then(|| crate::spell::misspelled_at(&e.text, caret))
                        .flatten()
                        .or_else(|| select_word.then(|| Self::field_word_hit(e, l, h, tx, ty, s, single)).flatten());
                    match word {
                        Some((wa, wb)) => e.set_selection(wa, wb),
                        None => {
                            e.set_caret(caret);
                            e.affinity = h.side;
                        }
                    }
                }
            }
            ((e.anchor, e.focus) != before, hit_offset)
        };
        if changed_sel && let Some(selection_change) = selection_change {
            selection_change(app.states(), one);
        }
        let Some((menu, field)) = self.build_field_menu(app, i, path.clone(), at, hit_offset) else { return false };
        if self.host.text_menus {
            self.edit.bump_touch_selection_rev();
        }
        one.commit = one.commit.instant();
        log_event!(self, "field menu {path}");
        if self.field_menu_fallback_active() && app.has_on_field_menu() {
            // One fallback menu at a time: opening over an open one resolves it first.
            if self.host.popup_fallback.is_active() {
                let effects = step(&mut self.host.popup_fallback, &mut self.host.menus.seq, PopupFallbackEvent::Supersede);
                for effect in effects {
                    match effect {
                        PopupFallbackEffect::Resolve(picked) => { self.resolve_popup_into(app, picked.as_deref(), one).ok(); }
                        PopupFallbackEffect::ResolveField(picked) => { self.resolve_field_menu_fallback(app, picked.as_deref(), one); }
                        PopupFallbackEffect::Deliver => {}
                    }
                }
            }
            self.host.field_menu_fallback = Some(Box::new(PendingFieldMenu { menu: menu.clone(), field }));
            let _ = step(&mut self.host.popup_fallback, &mut self.host.menus.seq, PopupFallbackEvent::OpenField { queued_behind: 0 });
            one.cold_mut().field_menu_opened = true;
            self.trace_event("field-menu:open");
            let request = crate::FieldMenuRequest::new(field_key, path, crate::PointerPress { x: at.0, y: at.1 }, menu);
            app.on_field_menu(request, one);
            return true;
        }
        self.host.popups.push_back(Request {
            menu,
            anchor: PopupAnchor::Point(at.0, at.1),
            on_pick: Box::new(|_, _, _| {}),
            field: Some(Box::new(field)),
            text_menu: true,
        });
        true
    }

    /// Handles `Tx::resolve_field_menu` during request latching.
    ///
    /// Dismissals (`None`) cancel immediately. Picks (`Some(id)`) run immediately when the target
    /// field is currently reachable, or defer until right after the commit when an active modal
    /// (such as a closing in-window `rune_kit::Menu`) currently blocks `self.live(&field.path)`.
    pub(in crate::runtime) fn latch_field_menu_resolution(
        &mut self,
        app: &mut dyn AppDriver,
        picked: Option<String>,
        one: &mut Tx,
    ) {
        // A pop-up menu (or no menu at all) owns the fallback state: a field payload left behind
        // by `cancel_popups` resetting the state to `Idle` is stale, and resolving it must not
        // step a `MenuKind::Popup` menu away.
        if !matches!(self.host.popup_fallback.kind(), Some(MenuKind::Field)) {
            self.host.field_menu_fallback = None;
            return;
        }
        let Some(pending) = self.host.field_menu_fallback.as_ref() else {
            self.host.popup_fallback = PopupFallbackState::Idle;
            return;
        };
        if let Some(id) = picked.as_deref() {
            let Some(item) = pending.menu.find(id) else {
                return;
            };
            if !item.enabled {
                return;
            }
        }
        let defer = picked.is_some()
            && self.active_modal().is_some()
            && self
                .host
                .field_menu_fallback
                .as_ref()
                .is_some_and(|p| self.live(&p.field.path).is_none());
        let effects = step(
            &mut self.host.popup_fallback,
            &mut self.host.menus.seq,
            PopupFallbackEvent::Resolve { picked, defer },
        );
        if matches!(
            self.host.popup_fallback,
            PopupFallbackState::DeferredPick { .. }
        ) {
            self.commit.dirty = true;
            return;
        }
        for effect in effects {
            if let PopupFallbackEffect::ResolveField(picked) = effect {
                self.resolve_field_menu_fallback(app, picked.as_deref(), one);
            }
        }
    }

    /// Resolves a deferred `Tx::resolve_field_menu(Some(id))` right after a commit unmounts the
    /// modal menu that covered the target field, latching its clipboard/focus effects and
    /// committing any state change in the same frame.
    pub(in crate::runtime) fn finish_deferred_field_menu(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &mut Tx,
        mut end_of_frame: Option<&mut crate::runtime::frame::EndOfFrameRequests>,
    ) {
        let PopupFallbackState::DeferredPick { kind: MenuKind::Field, .. } = &self.host.popup_fallback else { return; };
        let Some(pending) = self.host.field_menu_fallback.as_ref() else {
            self.host.popup_fallback = PopupFallbackState::Idle;
            return;
        };
        if self.live(&pending.field.path).is_none() {
            // The modal that covered the field is still mounted: keep the menu, drop the pick.
            let _ = step(&mut self.host.popup_fallback, &mut self.host.menus.seq, PopupFallbackEvent::Reopen);
            return;
        }
        let effects = step(
            &mut self.host.popup_fallback,
            &mut self.host.menus.seq,
            PopupFallbackEvent::PostCommit,
        );
        for effect in effects {
            if let PopupFallbackEffect::ResolveField(picked) = effect {
                let mut post_tx = self.transaction(app);
                self.resolve_field_menu_fallback(app, picked.as_deref(), &mut post_tx);
                self.flush_popup_post_tx(app, post_tx, tx, end_of_frame.as_deref_mut());
            }
        }
    }

    /// Resolves the pending fallback field menu delivered to `App::on_field_menu` when
    /// `Tx::resolve_field_menu` runs.
    pub(in crate::runtime) fn resolve_field_menu_fallback(
        &mut self,
        app: &mut dyn AppDriver,
        picked: Option<&str>,
        one: &mut Tx,
    ) {
        let Some(pending) = self.host.field_menu_fallback.as_ref() else {
            if matches!(self.host.popup_fallback.kind(), Some(MenuKind::Field)) {
                self.host.popup_fallback = PopupFallbackState::Idle;
            }
            return;
        };
        if let Some(id) = picked {
            let Some(item) = pending.menu.find(id) else {
                return;
            };
            if !item.enabled {
                return;
            }
        }
        let Some(pending) = self.host.field_menu_fallback.take() else {
            return;
        };
        if matches!(self.host.popup_fallback.kind(), Some(MenuKind::Field)) {
            self.host.popup_fallback = PopupFallbackState::Idle;
        }
        match picked {
            Some(id) => {
                self.trace_event(format_args!("field-menu:pick:{id}"));
                self.field_menu_pick(app, pending.field, id, one);
                self.commit.dirty = true;
            }
            None => {
                self.trace_event("field-menu:cancel");
            }
        }
    }

    /// Does what `picked` in field menu `menu` asks, on its field.
    pub(in crate::runtime) fn field_menu_pick(&mut self, app: &mut dyn AppDriver, menu: FieldMenu, picked: &str, one: &mut Tx) {
        if self.kbd.focus.path() != Some(menu.path.as_str()) && self.live(&menu.path).is_some() {
            self.set_focus(app, Some(menu.path.clone()), false);
        }
        let mac = cfg!(any(target_os = "macos", target_os = "ios"));
        let command = |c| KeyEvent { key: Key::Command(c), mods: Mods { cmd: true, ctrl: !mac, logo: mac, ..Mods::default() } };
        match picked {
            "cut" => {
                self.copy_or_cut_focused(app, true, one);
            }
            "copy" => {
                self.copy_or_cut_focused(app, false, one);
            }
            "select-all" => {
                let ev = command('a');
                let layout = self.focused_layout();
                let ro = self.focused_input_read_only();
                self.with_focused(
                    app,
                    |e| if ro { e.key_in_read_only(&ev, layout.as_ref().map(TextLayout::view)) } else { e.key_in(&ev, layout.as_ref().map(TextLayout::view)) },
                    one,
                );
            }
            "paste" => {
                if !self.focused_input_read_only() {
                    one.request_paste();
                }
            }
            "learn-spelling" => {
                if let Some((_, _, word)) = &menu.word {
                    crate::spell::learn(word);
                    self.commit.dirty = true;
                }
            }
            "spellcheck" => {
                if let Some((on, f)) = menu.toggle {
                    f(app.states(), !on, one);
                }
            }
            id if id.starts_with("language-") => {
                if let (Some((mut current, keep)), Some(tag)) = (menu.languages, id.strip_prefix("language-")) {
                    match current.iter().position(|t| t == tag) {
                        Some(n) => _ = current.remove(n),
                        None => current.push(tag.to_owned()),
                    }
                    crate::spell::set_languages(&current);
                    keep(app.states(), current, one);
                    self.commit.dirty = true;
                }
            }
            "no-guesses" => {}
            id if id.starts_with("suggestion-") => {
                let n = id.strip_prefix("suggestion-").and_then(|n| n.parse::<usize>().ok());
                if !self.focused_input_read_only()
                    && let (Some((a, b, _)), Some(suggestion)) = (menu.word, n.and_then(|n| menu.suggestions.get(n).cloned()))
                {
                    self.with_focused(
                        app,
                        |e| {
                            e.set_selection(a, b);
                            e.paste(&suggestion)
                        },
                        one,
                    );
                }
            }
            id => {
                if let Some((on_pick, ctx)) = menu.custom_pick {
                    on_pick(app.states(), id, &ctx, one);
                }
            }
        }
    }
}

/// Standard host responder editing action (for example UIKit `copy:`, `cut:`, `paste:`,
/// `selectAll:`, `undo:`, `redo:`).
#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EditAction {
    Copy,
    Cut,
    Paste,
    SelectAll,
    Undo,
    Redo,
}

#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
impl RuntimeCore {
    fn focused_is_secure(&self) -> bool {
        self.focused_input().is_some_and(|i| i.edit.is_secure())
            || self.focused_index().is_some_and(|i| {
                std::iter::successors(Some(i), |&p| self.tree.nodes[p].parent)
                    .any(|k| self.tree.nodes[k].is_secure())
            })
    }

    /// Inspects the live focused `TextEdit` through its accessor so availability queries stay
    /// accurate immediately after out-of-frame edits such as `selectAll:`, `cut:`, or `undo:`.
    fn focused_edit_flags(&self, app: &mut dyn AppDriver) -> Option<(bool, bool, bool)> {
        if self.focused_input_disabled() {
            return None;
        }
        let access = self.focused_input()?.access.clone()?;
        let secure_ancestor = self.focused_is_secure();
        let edit = access(app.states());
        edit.sync_invariants();
        Some((secure_ancestor || edit.is_secure(), edit.has_any_selection(), !edit.text.is_empty()))
    }

    /// Inspects `(can_undo, can_redo)` on the live focused editable `TextEdit`.
    /// Returns `None` when no editable non-secure field is focused.
    fn focused_edit_history(&self, app: &mut dyn AppDriver) -> Option<(bool, bool)> {
        if self.focused_input_disabled() || self.focused_input_read_only() {
            return None;
        }
        let access = self.focused_input()?.access.clone()?;
        let secure_ancestor = self.focused_is_secure();
        let edit = access(app.states());
        edit.sync_invariants();
        if secure_ancestor || edit.is_secure() {
            return Some((false, false));
        }
        let (undo_len, redo_len) = edit.history_len();
        Some((undo_len > 0 || edit.preedit().is_some(), redo_len > 0))
    }

    /// Whether a host responder editing action can run right now without reading the OS clipboard.
    pub(crate) fn can_perform_edit_action(&self, app: &mut dyn AppDriver, action: EditAction) -> bool {
        match action {
            EditAction::Copy => {
                if self.focused_input().is_some() {
                    self.focused_edit_flags(app)
                        .is_some_and(|(secure, has_sel, _)| !secure && has_sel)
                } else {
                    self.has_nonempty_selection()
                }
            }
            EditAction::Cut => {
                !self.focused_input_read_only()
                    && self
                        .focused_edit_flags(app)
                        .is_some_and(|(secure, has_sel, _)| !secure && has_sel)
            }
            EditAction::Paste => self.paste_target().is_some() || self.app_paste_handler().is_some(),
            EditAction::SelectAll => {
                if self.focused_input().is_some() {
                    self.focused_edit_flags(app).is_some_and(|(_, _, non_empty)| non_empty)
                } else {
                    self.can_select_all_text()
                }
            }
            EditAction::Undo => self.focused_edit_history(app).is_some_and(|(u, _)| u),
            EditAction::Redo => self.focused_edit_history(app).is_some_and(|(_, r)| r),
        }
    }

    /// Executes a host responder editing action directly against the focused field or selection,
    /// latching any resulting `copy_request` or `paste_request` immediately so the host can flush
    /// its clipboard client without waiting for the next frame tick.
    pub(crate) fn perform_edit_action(&mut self, app: &mut dyn AppDriver, action: EditAction) -> bool {
        match action {
            EditAction::Copy => {
                if self.focused_input().is_some() {
                    if !self.can_perform_edit_action(app, EditAction::Copy) {
                        return false;
                    }
                    let mut tx = self.transaction(app);
                    let ok = self.copy_or_cut_focused(app, false, &mut tx);
                    self.latch_focus(&mut tx);
                    self.latch_requests(app, &mut tx);
                    if ok {
                        self.commit.dirty = true;
                    }
                    ok
                } else if let Some((text, html)) = self.copy_content(app) {
                    let mut tx = self.transaction(app);
                    tx.copy_text_or_html(text, html);
                    self.latch_requests(app, &mut tx);
                    true
                } else {
                    false
                }
            }
            EditAction::Cut => {
                if !self.can_perform_edit_action(app, EditAction::Cut) {
                    return false;
                }
                let mut tx = self.transaction(app);
                let ok = self.copy_or_cut_focused(app, true, &mut tx);
                self.latch_focus(&mut tx);
                self.latch_requests(app, &mut tx);
                if ok {
                    self.commit.dirty = true;
                }
                ok
            }
            EditAction::Paste => {
                if let Some(target) = self.paste_target() {
                    self.edit.paste_request = Some(Some(target));
                    true
                } else if self.app_paste_handler().is_some() {
                    self.edit.paste_request = Some(None);
                    true
                } else {
                    false
                }
            }
            EditAction::SelectAll => {
                if self.focused_input().is_some() {
                    if !self.can_perform_edit_action(app, EditAction::SelectAll) {
                        return false;
                    }
                    let ev = KeyEvent {
                        key: Key::Command('a'),
                        mods: Mods { cmd: true, ..Mods::default() },
                    };
                    let layout = self.focused_layout();
                    let ro = self.focused_input_read_only();
                    let mut tx = self.transaction(app);
                    let ok = self.with_focused(
                        app,
                        |e| {
                            if ro {
                                e.key_in_read_only(&ev, layout.as_ref().map(TextLayout::view))
                            } else {
                                e.key_in(&ev, layout.as_ref().map(TextLayout::view))
                            }
                        },
                        &mut tx,
                    );
                    self.latch_focus(&mut tx);
                    self.latch_requests(app, &mut tx);
                    if ok {
                        self.commit.dirty = true;
                    }
                    ok
                } else {
                    let ok = self.select_all_key(app);
                    if ok {
                        self.commit.dirty = true;
                    }
                    ok
                }
            }
            EditAction::Undo | EditAction::Redo => {
                if !self.can_perform_edit_action(app, action) {
                    return false;
                }
                let mut tx = self.transaction(app);
                let mut changed = false;
                let _ = self.with_focused(
                    app,
                    |e| {
                        let before_hist = e.history_len();
                        let before_preedit = e.preedit().is_some();
                        if action == EditAction::Undo {
                            e.undo();
                        } else {
                            e.redo();
                        }
                        changed = e.history_len() != before_hist
                            || (before_preedit && e.preedit().is_none());
                        crate::edit::EditOutcome::default()
                    },
                    &mut tx,
                );
                self.latch_focus(&mut tx);
                self.latch_requests(app, &mut tx);
                if changed {
                    self.commit.dirty = true;
                }
                changed
            }
        }
    }
}

#[cfg(test)]
#[path = "field_menu_tests.rs"]
mod tests;
