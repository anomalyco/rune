//! A text field's own menu (right-click, macOS control-click, the Menu key and Shift+F10), as a
//! browser's menu over an editable field: a misspelled word's suggestions and Learn Spelling,
//! then Cut, Copy, Paste and, off macOS, Select All, then the app's Spellcheck setting
//! (`El::on_spellcheck`) and, where there are dictionaries to choose, its Spellcheck Languages
//! (`El::on_spellcheck_languages`). A field with its own `on_secondary_press` shows that instead.
//! The items read the app's names for them (`rune::set_labels`) each time the menu opens.

#![cfg_attr(not(feature = "text-edit"), allow(dead_code))]

use super::*;
use crate::labels::label;
use crate::popup_menu::{PopupAnchor, Request};
use crate::{Key, Label, Mods, PopupItem, PopupMenu};

#[doc(hidden)] pub mod edit_action;
#[cfg(any(target_os = "ios", target_os = "windows", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use edit_action::EditAction;

#[doc(hidden)] pub use rune_el::runtime::field_menu::FieldMenu;

/// A pending fallback field menu delivered to `App::on_field_menu`, awaiting
/// `Tx::resolve_field_menu`.
#[doc(hidden)] pub struct PendingFieldMenu {
    #[doc(hidden)] pub token: u64,
    #[doc(hidden)] pub menu: PopupMenu,
    #[doc(hidden)] pub field: FieldMenu,
}

impl RuntimeCore {
    /// Opens field `path`'s menu at window point `at`, pressed at window point `hit_at`, or from
    /// the keyboard (`None`).
    fn field_menu_fallback_active(&self) -> bool {
        if self.host.text_menus {
            return false;
        }
        #[cfg(any(test, feature = "test-helpers"))]
        if self.host.force_field_menu_fallback {
            return true;
        }
        self.host.in_window_popup_menus || !crate::runtime::host_hooks::popup_menu_supported()
    }

    /// Whether `(tx, ty)` lands directly inside any painted glyph box of model byte range `(ra, rb)`
    /// in `e` using unclamped local coordinates (never in blank space or vertical padding above,
    /// beside, or below a field's text). Caret placement keeps its own clamping separately.
    fn field_range_hit(
        e: &crate::edit::TextEdit,
        l: TextFlow<'_>,
        (ra, rb): (usize, usize),
        tx: f32,
        ty: f32,
        s: f32,
    ) -> bool {
        if ra >= rb || e.text.is_empty() {
            return false;
        }
        let (da, db) = e.display_selection_range(ra, rb);
        if da >= db {
            return false;
        }
        let (px, py) = (tx * s, ty * s);
        l.range_boxes(da, db, true)
            .into_iter()
            .any(|(bb, _)| px >= bb.x0 && px <= bb.x1 && py >= bb.y0 && py <= bb.y1)
    }

    /// Whether a resolved custom-geometry or shaped-layout point lands directly inside any painted
    /// glyph box of model byte range `(ra, rb)` in `e`.
    fn resolved_range_hit(
        e: &crate::edit::TextEdit,
        geom_lines: Option<(&[crate::el::TextGeometryLine], f32, f32)>,
        layout_pt: Option<(TextFlow<'_>, [f32; 2])>,
        (ra, rb): (usize, usize),
        s: f32,
    ) -> bool {
        if ra >= rb || e.text.is_empty() {
            return false;
        }
        if let Some((lines, gx, gy)) = geom_lines {
            return crate::runtime::selection::field_lines::geometry_glyph_offset(e, lines, gx, gy)
                .is_some_and(|glyph| glyph >= ra && glyph < rb);
        }
        let Some((l, [tx, ty])) = layout_pt else {
            return false;
        };
        Self::field_range_hit(e, l, (ra, rb), tx, ty, s)
    }

    /// Whether window point `(x, y)` lands directly inside any painted glyph box of model byte
    /// range `range` in editable field node `i`, matching `resolve_input_hit`'s fallback from
    /// custom `TextGeometryLine`s to the shaped `TextLayout` when geometry is empty or yields no
    /// hit (for example non-finite line rects).
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(super) fn field_point_in_range(
        &self,
        i: usize,
        e: &crate::edit::TextEdit,
        x: f32,
        y: f32,
        range: (usize, usize),
    ) -> bool {
        let Some(n) = self.tree.get_node(i) else {
            return false;
        };
        let geom_lines = n
            .input
            .as_deref()
            .and_then(|inp| inp.geometry.as_deref())
            .filter(|lines| !lines.is_empty())
            .zip(self.input_geometry_point(i, x, y))
            .and_then(|(lines, [gx, gy])| {
                super::input_click::hit_input_geometry(e, lines, gx, gy).map(|_| (lines, gx, gy))
            });
        let layout_pt = n
            .text_layout()
            .map(TextLayout::view)
            .zip(self.input_text_point(i, x, y));
        Self::resolved_range_hit(e, geom_lines, layout_pt, range, self.env.scale)
    }

    /// Word byte range when `(tx, ty)` lands directly on a non-whitespace word box in `e` (not
    /// in the blank space or vertical padding around a field's text).
    fn field_word_hit(
        e: &crate::edit::TextEdit,
        l: TextFlow<'_>,
        h: input_click::Hit,
        tx: f32,
        ty: f32,
        s: f32,
    ) -> Option<(usize, usize)> {
        if e.is_secure() || e.text.is_empty() {
            return None;
        }
        let (wa, wb) = input_click::unit_at(e, h, super::selectable::Unit::Word);
        if wa >= wb || e.text[wa..wb].trim().is_empty() {
            return None;
        }
        Self::field_range_hit(e, l, (wa, wb), tx, ty, s).then_some((wa, wb))
    }

    #[doc(hidden)] pub fn build_field_menu_impl(
        &self,
        app: &mut dyn AppDriver,
        i: usize,
        path: String,
        at: (f32, f32),
        hit_offset: Option<usize>,
    ) -> Option<(PopupMenu, FieldMenu)> {
        self.build_field_menu_inner(app, i, path, at, hit_offset, false)
    }

    fn build_field_menu_inner(
        &self,
        app: &mut dyn AppDriver,
        i: usize,
        path: String,
        at: (f32, f32),
        hit_offset: Option<usize>,
        spell_at_caret: bool,
    ) -> Option<(PopupMenu, FieldMenu)> {
        let input = self.tree.node(i).input.as_deref()?;
        if input.field_menu_disabled {
            return None;
        }
        let access = input.access.clone()?;
        let pill_copy_text = input.pill_copy_text.clone();
        let has_custom_copy = input.copy.is_some();
        let custom_hook = input.field_menu.clone();
        let secure = input.edit.is_secure() || self.tree.node_is_secure(i);
        let read_only = self.is_node_read_only(i);
        let spell = input.spellcheck && !secure && !read_only;
        let toggle = std::iter::successors(Some(i), |&j| self.tree.node(j).parent())
            .find_map(|j| self.tree.node(j).handlers.on_spellcheck.clone());
        let keep = std::iter::successors(Some(i), |&j| self.tree.node(j).parent())
            .find_map(|j| self.tree.node(j).handlers.on_spellcheck_languages.clone());
        let (a, b, caret, word, suggestions, has_selection, copy_text) = {
            let e = access(app.states())?;
            let is_secure = secure || e.is_secure();
            let (a, b) = e.range();
            let word = (spell && !is_secure)
                .then(|| {
                    if a < b {
                        crate::spell::misspelled(&e.text, None)
                            .contains(&(a, b))
                            .then_some((a, b))
                    } else if spell_at_caret && e.preedit().is_none() && !e.has_extra_carets() {
                        crate::spell::misspelled_at(&e.text, a)
                    } else {
                        None
                    }
                })
                .flatten()
                .filter(|&(wa, wb)| {
                    !input.is_spellcheck_explicitly_skipped(wa, wb)
                        && (e.is_plain() || !e.pills().any(|(r, _)| r.start < wb && wa < r.end))
                })
                .map(|(wa, wb)| (wa, wb, Box::<str>::from(&e.text[wa..wb])));
            let suggestions: Box<[Box<str>]> = word
                .as_ref()
                .map(|w| crate::spell::suggest(&w.2).into_iter().map(String::into_boxed_str).collect())
                .unwrap_or_default();
            let copy_text = (!is_secure && !has_custom_copy && e.has_any_selection())
                .then(|| {
                    if e.has_extra_carets() {
                        e.selected_all()
                    } else if let Some(f) = &pill_copy_text {
                        e.selected_with_pills(|id| f(id))
                    } else {
                        e.selected().to_owned()
                    }
                })
                .filter(|t| !t.is_empty());
            (a, b, e.focus, word, suggestions, e.has_any_selection(), copy_text)
        };
        let mut menu = PopupMenu::new();
        if word.is_some() {
            if suggestions.is_empty() {
                menu = menu.item(PopupItem::new("no-guesses", label(Label::NoGuesses)).enabled(false));
            }
            menu = menu.items(suggestions.iter().enumerate().map(|(n, s)| PopupItem::new(format!("suggestion-{n}"), &**s)));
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
                languages = Some((current.into_iter().map(String::into_boxed_str).collect(), keep));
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
        if menu.entries().is_empty() {
            return None;
        }
        Some((menu, FieldMenu { path: path.into_boxed_str(), word, suggestions, toggle, languages, custom_pick, copy_text }))
    }

    #[doc(hidden)] pub fn field_menu_impl(&mut self, app: &mut dyn AppDriver, path: String, at: (f32, f32), hit_at: Option<(f32, f32)>, from_touch: bool, one: &mut Tx) -> bool {
        let Some(i) = self.live(&path) else { return false };
        if self.node_disabled(i) { return false; }
        let field_key = self.tree.node(i).key.clone();
        let Some(input) = self.tree.node(i).input.as_deref() else { return false };
        if let (Some(f), Some((hx, hy))) = (input.on_pill_secondary.clone(), hit_at)
            && let Some(pill_id) = self.input_pill_at(i, hx, hy)
            && f(app.states(), &pill_id, crate::PointerPress { x: at.0, y: at.1 }, one)
        {
            return true;
        }
        let selection_change = input.selection_change.clone();
        let Some(access) = input.access.clone() else { return false };
        let has_custom_menu = !input.field_menu_disabled && input.field_menu.is_some();
        let (single, secure) = (input.single_line, input.edit.is_secure() || self.tree.node_is_secure(i));
        let read_only = self.is_node_read_only(i);
        let spell = input.spellcheck && !secure && !read_only;
        let overrides = super::input_click::ViewEditOverrides::from_input(input);
        let geometry = self.tree.node(i).input.as_deref().and_then(|inp| inp.geometry.clone());
        let geom_point = geometry.as_ref().and_then(|_| hit_at.and_then(|(x, y)| self.input_geometry_point(i, x, y)));
        let layout = self.tree.node(i).text_layout().cloned();
        let point = hit_at.and_then(|(x, y)| self.input_text_point(i, x, y));
        let s = self.env.scale;
        let select_word = self.host.text_menus || from_touch;
        if access(app.states()).is_none() { return false; }
        let focus_changed = self.kbd.focus.path() != Some(path.as_str());
        if focus_changed {
            self.set_focus(app, Some(path.clone()), false);
        }
        let (changed_sel, hit_offset) = {
            let Some(e) = access(app.states()) else { return false };
            e.set_single_line(single);
            let mut e = super::input_click::EditOverrideGuard::new(e, overrides);
            let before = (e.anchor, e.focus);
            let mut hit_offset = None;
            let geom_hit = e.preedit().is_none().then(|| {
                geometry
                    .as_deref()
                    .zip(geom_point)
                    .and_then(|(lines, [gx, gy])| {
                        super::input_click::hit_input_geometry(&e, lines, gx, gy)
                            .map(|h| (h, lines, gx, gy))
                    })
            }).flatten();
            let resolved_hit = geom_hit.map(|(h, ..)| h).or_else(|| {
                e.preedit().is_none().then(|| {
                    super::input_click::resolve_input_hit(&e, None, layout.as_ref().zip(point), s, single)
                }).flatten()
            });
            let point_in_range = |e: &crate::edit::TextEdit, ra: usize, rb: usize| -> bool {
                let geom_lines = geom_hit.map(|(_, lines, gx, gy)| (lines, gx, gy));
                let layout_pt = layout.as_ref().map(TextLayout::view).zip(point);
                Self::resolved_range_hit(e, geom_lines, layout_pt, (ra, rb), s)
            };
            if let Some(h) = resolved_hit {
                let caret = h.caret;
                hit_offset = Some(caret);
                let (a, b) = e.range();
                // A press in the selection keeps it for Cut and Copy (for touch holds / text-menu
                // hosts, only when the press lands inside the selected glyph boxes rather than
                // blank trailing space). Elsewhere it moves the caret there, selecting a misspelled
                // word when the press lands on its glyphs — and on a touch hold or `host.text_menus`
                // host, selecting the word under the finger while leaving blank space beside the
                // text as a caret so the menu offers Paste.
                let keep_selection = a < b
                    && if select_word {
                        point_in_range(&e, a, b)
                    } else {
                        caret >= a && caret <= b
                    };
                if !keep_selection {
                    let word = spell
                        .then(|| crate::spell::misspelled_at(&e.text, caret))
                        .flatten()
                        .filter(|&(wa, wb)| {
                            point_in_range(&e, wa, wb)
                                && !self
                                    .tree
                                    .get_node(i)
                                    .and_then(|n| n.input.as_deref())
                                    .is_some_and(|inp| inp.is_spellcheck_explicitly_skipped(wa, wb))
                                && (e.is_plain() || !e.pills().any(|(r, _)| r.start < wb && wa < r.end))
                        })
                        .or_else(|| {
                            (select_word && !secure)
                                .then(|| {
                                    if let Some((_, lines, gx, gy)) = geom_hit {
                                        super::input_click::geometry_word_hit(&e, lines, h, gx, gy)
                                    } else if let Some((l, [tx, ty])) = layout.as_ref().map(TextLayout::view).zip(point) {
                                        Self::field_word_hit(&e, l, h, tx, ty, s)
                                    } else {
                                        None
                                    }
                                })
                                .flatten()
                        });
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
        let Some((menu, field)) = self.build_field_menu_inner(app, i, path.clone(), at, hit_offset, hit_at.is_none()) else {
            if focus_changed || changed_sel || has_custom_menu {
                if (self.host.text_menus || from_touch) && (changed_sel || focus_changed) {
                    self.edit.bump_touch_selection_rev();
                }
                one.commit = one.commit.instant();
                return true;
            }
            return false;
        };
        if self.host.text_menus || from_touch {
            self.edit.bump_touch_selection_rev();
        }
        one.commit = one.commit.instant();
        log_event!(self, "field menu {path}");
        if self.field_menu_fallback_active() && app.has_on_field_menu() {
            self.host.field_menu_seq = self.host.field_menu_seq.wrapping_add(1);
            let token = self.host.field_menu_seq;
            self.host.deferred_field_menu_pick = None;
            self.host.field_menu_fallback = Some(Box::new(PendingFieldMenu { token, menu: menu.clone(), field }));
            one.cold_mut().field_menu_opened = true;
            self.trace_event("field-menu:open");
            let request = crate::FieldMenuRequest::new(field_key.as_deref().map(str::to_owned), path, crate::PointerPress { x: at.0, y: at.1 }, menu);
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
    #[doc(hidden)] pub fn latch_field_menu_resolution_impl(&mut self, app: &mut dyn AppDriver, picked: Option<String>, one: &mut Tx) {
        let Some(pending) = self.host.field_menu_fallback.as_ref() else { return };
        if let Some(id) = picked.as_deref() {
            let Some(item) = pending.menu.find(id) else { return };
            if !item.enabled { return; }
            if self.active_modal().is_some() && self.live(&pending.field.path).is_none() {
                self.host.deferred_field_menu_pick = Some((pending.token, id.to_owned()));
                self.commit.dirty = true;
                return;
            }
        }
        self.host.deferred_field_menu_pick = None;
        self.resolve_field_menu_fallback(app, picked.as_deref(), one);
    }

    /// Resolves a deferred `Tx::resolve_field_menu(Some(id))` right after a commit unmounts the
    /// modal menu that covered the target field, latching its clipboard/focus effects and
    /// committing any state change in the same frame.
    #[doc(hidden)] pub fn finish_deferred_field_menu_impl(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &mut Tx,
        end_of_frame: Option<&mut crate::runtime::frame::EndOfFrameRequests>,
    ) {
        let Some((token, id)) = self.host.deferred_field_menu_pick.take() else { return };
        let Some(pending) = self.host.field_menu_fallback.as_ref() else { return };
        if pending.token != token {
            return;
        }
        if self.live(&pending.field.path).is_none() {
            if self.active_modal().is_some() {
                return;
            }
            let can_copy_snapshot = id == "copy"
                && pending.field.copy_text.as_deref().is_some_and(|t| !t.is_empty());
            if !can_copy_snapshot {
                self.host.field_menu_fallback = None;
                self.trace_event("field-menu:cancel");
                return;
            }
        }
        let mut post_tx = self.transaction(app);
        self.resolve_field_menu_fallback(app, Some(&id), &mut post_tx);
        self.flush_popup_post_tx(app, post_tx, tx, end_of_frame);
    }

    /// Resolves the pending fallback field menu delivered to `App::on_field_menu` when
    /// `Tx::resolve_field_menu` runs.
    #[doc(hidden)] pub fn resolve_field_menu_fallback(&mut self, app: &mut dyn AppDriver, picked: Option<&str>, one: &mut Tx) {
        let Some(pending) = self.host.field_menu_fallback.as_ref() else { return };
        if let Some(id) = picked {
            let Some(item) = pending.menu.find(id) else { return };
            if !item.enabled { return; }
        }
        let Some(pending) = self.host.field_menu_fallback.take() else { return };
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

    /// Re-verifies that the field at `path` is still live, editable, non-secure, spellchecked,
    /// and that byte range `a..b` still holds `word` outside any `El::spellcheck_skip` range or
    /// atomic `Mark::Pill` chip before executing a cached spelling menu pick.
    fn can_apply_spelling_action(
        &self,
        app: &mut dyn AppDriver,
        path: &str,
        a: usize,
        b: usize,
        word: &str,
    ) -> bool {
        let Some(i) = self.live(path) else { return false };
        if self.node_disabled(i)
            || self.is_node_read_only(i)
            || self.tree.node_is_secure(i)
        {
            return false;
        }
        let Some(input) = self.tree.node(i).input.as_deref() else { return false };
        if !input.spellcheck
            || input.edit.is_secure()
            || input.is_spellcheck_explicitly_skipped(a, b)
        {
            return false;
        }
        let Some(access) = input.access.clone() else { return false };
        let Some(e) = access(app.states()) else { return false };
        if e.is_secure() || e.preedit().is_some() || e.text.get(a..b) != Some(word) {
            return false;
        }
        e.is_plain() || !e.pills().any(|(r, _)| r.start < b && a < r.end)
    }

    /// Does what `picked` in field menu `menu` asks, on its field.
    #[doc(hidden)] pub fn field_menu_pick_impl(&mut self, app: &mut dyn AppDriver, menu: FieldMenu, picked: &str, one: &mut Tx) {
        let menu_path = menu.path;
        let is_live = self.live(&menu_path).is_some();
        if self.kbd.focus.path() != Some(&*menu_path) && is_live {
            self.set_focus(app, Some(menu_path.as_ref().to_owned()), false);
        }
        let key_platform = self.kbd.key_platform;
        match picked {
            "cut" => {
                if is_live {
                    self.copy_or_cut_focused(app, true, one);
                }
            }
            "copy" => {
                if is_live {
                    self.copy_or_cut_focused(app, false, one);
                } else if let Some(text) = menu.copy_text.filter(|t| !t.is_empty()) {
                    one.copy_text_or_html(text, None);
                }
            }
            "select-all" if is_live => {
                let ev = KeyEvent { key: Key::Command('a'), mods: Mods { cmd: true, ..Mods::default() } };
                let layout = self.focused_layout();
                let ro = self.focused_input_read_only();
                self.with_focused(
                    app,
                    crate::InputCause::Other,
                    |e| {
                        let view = layout.as_ref().map(TextLayout::view);
                        let flow = view.as_ref().map(|f| crate::text::EditFlowRef(f));
                        if ro { e.key_in_read_only_on(&ev, flow, key_platform) } else { e.key_in_on(&ev, flow, key_platform) }
                    },
                    one,
                );
            }
            "paste" if is_live => {
                if !self.focused_input_read_only() {
                    one.request_paste();
                }
            }
            "select-all" | "paste" => {}
            "learn-spelling" => {
                if let Some((a, b, word)) = &menu.word
                    && self.can_apply_spelling_action(app, &menu_path, *a, *b, word)
                {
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
                if let (Some((current, keep)), Some(tag)) = (menu.languages, id.strip_prefix("language-")) {
                    let mut next: Vec<String> = current.into_vec().into_iter().map(String::from).collect();
                    match next.iter().position(|t| t == tag) {
                        Some(n) => _ = next.remove(n),
                        None => next.push(tag.to_owned()),
                    }
                    crate::spell::set_languages(&next);
                    keep(app.states(), next, one);
                    self.commit.dirty = true;
                }
            }
            "no-guesses" => {}
            id if id.starts_with("suggestion-") => {
                let n = id.strip_prefix("suggestion-").and_then(|n| n.parse::<usize>().ok());
                if !self.focused_input_read_only()
                    && self.kbd.focus.path() == Some(&*menu_path)
                    && let (Some((a, b, word)), Some(suggestion)) =
                        (&menu.word, n.and_then(|n| menu.suggestions.get(n)))
                    && self.can_apply_spelling_action(app, &menu_path, *a, *b, word)
                {
                    let (a, b) = (*a, *b);
                    self.with_focused(
                        app,
                        crate::InputCause::Replace,
                        |e| {
                            e.set_selection(a, b);
                            e.paste(suggestion)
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
