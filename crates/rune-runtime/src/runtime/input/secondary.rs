//! The secondary gesture (right-click, macOS control-click, the Menu key and Shift+F10):
//! which element's menu it opens.
use super::*;

/// Host platform family for outside-modal secondary-press policy (Google Chrome's OS split).
#[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum SecondaryPlatform {
    Windows,
    MacOs,
    Linux,
    Web,
}

impl SecondaryPlatform {
    #[doc(hidden)] pub const CURRENT: Self = {
        #[cfg(target_arch = "wasm32")]
        { Self::Web }
        #[cfg(all(not(target_arch = "wasm32"), target_os = "windows"))]
        { Self::Windows }
        #[cfg(all(not(target_arch = "wasm32"), target_os = "macos"))]
        { Self::MacOs }
        #[cfg(all(not(target_arch = "wasm32"), not(target_os = "windows"), not(target_os = "macos")))]
        { Self::Linux }
    };
}

/// How a secondary press outside an active modal is handled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum OutsideSecondary {
    /// Leave the modal open and consume the press (`click_outside == false` or `modal_trap()`).
    Swallow,
    /// Dismiss the modal and consume the press (macOS, Linux and web menus; dialogs and selects
    /// everywhere).
    DismissSwallow,
    /// Dismiss the modal and repost the press to what lies under it (Windows menus).
    DismissRepost,
}

/// Policy for a secondary press outside an active modal: non-dismissible modals swallow
/// everywhere; otherwise `secondary_repost` (`El::modal_secondary_repost`) overrides the
/// default when set (`Some(true)` -> `DismissRepost`, `Some(false)` -> `DismissSwallow`),
/// and `None` keeps Google Chrome's per-OS split (menu modals dismiss and repost on Windows,
/// while dismissing and swallowing on macOS, Linux, web, and non-menu modals everywhere).
#[doc(hidden)] pub const fn outside_secondary_policy(
    platform: SecondaryPlatform,
    is_menu: bool,
    can_dismiss_outside: bool,
    secondary_repost: Option<bool>,
) -> OutsideSecondary {
    if !can_dismiss_outside {
        return OutsideSecondary::Swallow;
    }
    match secondary_repost {
        Some(true) => OutsideSecondary::DismissRepost,
        Some(false) => OutsideSecondary::DismissSwallow,
        None => match (platform, is_menu) {
            (SecondaryPlatform::Windows, true) => OutsideSecondary::DismissRepost,
            _ => OutsideSecondary::DismissSwallow,
        },
    }
}

impl capture::PointerState {
    /// The secondary press went to the browser's own menu: its release opens none of Rune's.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn abandon_secondary(&mut self) {
        self.clear_secondary();
        self.note_button_up(crate::PointerButton::Secondary);
    }
}

impl RuntimeCore {
    /// Whether node `i` or any of its ancestors is marked disabled (`El::disabled` or
    /// `El::aria_disabled`).
    #[doc(hidden)] pub fn node_disabled(&self, i: usize) -> bool {
        focus::ancestor_indices(&self.tree, Some(i))
            .any(|k| self.tree.node(k).a11y.disabled)
    }

    /// Whether node `i` is an enabled editable text field eligible for its own field menu.
    fn editable_field_menu(&self, i: usize) -> bool {
        self.tree.get_node(i).and_then(|n| n.input.as_ref()).is_some_and(|spec| spec.access.is_some())
            && !self.node_disabled(i)
    }

    /// The single reachable editor inside a `role("textbox")` container that handles secondary
    /// presses (its own `on_secondary_press`, or its editable `field_menu`).
    fn textbox_secondary_input(&self, i: usize) -> Option<usize> {
        if self.tree.get_node(i).is_none_or(|n| n.role() != "textbox") { return None; }
        let matches = |j: usize| {
            let n = self.tree.node(j);
            n.input.is_some()
                && (n.handlers.on_secondary_press.is_some()
                    || n.input.as_ref().is_some_and(|spec| spec.access.is_some()))
                && self.reachable(j)
                && !self.node_disabled(j)
                && j != i && self.tree.contains_descendant(i, j)
        };
        if let Some(indices) = self.tree.fresh_input_indices() {
            let start = if indices.preorder && !self.tree.has_exiting() { indices.inputs.partition_point(|&j| j <= i) } else { 0 };
            let mut inputs = indices.inputs[start..].iter().copied().filter(|&j| matches(j));
            let first = inputs.next()?;
            return inputs.next().is_none().then_some(first);
        }
        let mut inputs = self.tree.walk_nodes().filter_map(|(j, _)| matches(j).then_some(j));
        let first = inputs.next()?;
        inputs.next().is_none().then_some(first)
    }

    /// The nearest element with `on_secondary_press` (or a link with `on_link_secondary`) at
    /// (x, y), else the selectable text there (its Copy menu): an app's context menu on a row
    /// wins over its text's.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn secondary_target(&self, x: f32, y: f32) -> Option<&str> {
        self.secondary_target_for(x, y, false)
    }

    /// The nearest secondary-press target at `(x, y)`, enabling the `selection_group` descendant fallback only
    /// for touch long-presses (`from_touch == true`) so desktop mouse right-clicks on untargeted
    /// wrappers keep unchanged targeting behavior.
    #[doc(hidden)] pub fn secondary_target_for(&self, x: f32, y: f32, from_touch: bool) -> Option<&str> {
        let id = self.top_hit_id_at(x, y)?;
        let start = self.tree.slot_of_id(id)?;
        let mut text: Option<(usize, &str)> = None;
        let mut group = None;
        let mut first = true;
        for index in focus::ancestor_indices(&self.tree, Some(start)) {
            let n = self.tree.node(index);
            if self.subtree_exiting(index) || !self.allowed(index) { break; }
            if !self.node_disabled(index) && (n.handlers.on_secondary_press.is_some() || self.secondary_link_at(index, x, y).is_some()) {
                return Some(&n.path);
            }
            // A text field's own menu (`field_menu`) or an explicitly opted-in `El::image_menu`
            // wins over its ancestors' `on_secondary_press`.
            if self.editable_field_menu(index) { return Some(&n.path); }
            if !self.node_disabled(index) && self.has_image_menu(index) { return Some(&n.path); }
            // A `role("textbox")` wrapper's padding routes secondary presses to its single editor.
            if first && let Some(input_i) = self.textbox_secondary_input(index) {
                return Some(&self.tree.node(input_i).path);
            }
            first = false;
            if group.is_none() && n.selection_group() {
                group = Some(index);
            }
            if text.is_none() && (self.default_link_at(index, x, y).is_some() || self.is_selectable(index)) {
                text = Some((index, n.path.as_str()));
            }
            // A nearer `El::selection_menu` wins over an outer `El::on_secondary_press`
            // (while `on_secondary_press` on this same or a nearer node already won above).
            if !self.node_disabled(index)
                && n.handlers.get().is_some_and(|h| h.selection_menu.is_some())
            {
                if let Some((ti, path)) = text
                    && !self.node_disabled(ti)
                    && !self.is_selection_menu_blocked(ti)
                {
                    return Some(path);
                }
                if from_touch
                    && let Some(g) = group
                    && let Some(child) = self.secondary_group_selectable_at(g, start, x, y)
                    && !self.node_disabled(child)
                    && !self.is_selection_menu_blocked(child)
                {
                    return Some(self.tree.node(child).path.as_str());
                }
            }
        }
        if let Some((_, path)) = text {
            return Some(path);
        }
        if !from_touch {
            return None;
        }
        let g = group?;
        let child = self.secondary_group_selectable_at(g, start, x, y)?;
        Some(self.tree.node(child).path.as_str())
    }

    /// Touch-only fallback for `secondary_target_for` when the top hit `start` is a non-selectable
    /// wrapper inside selection group `g` (for example a `virtual_rows` row wrapper): returns the
    /// topmost unoccluded shown selectable descendant of `start` belonging to `g` whose visible
    /// clipped bounds cover `(x, y)`. Requiring `node_holds(start, j)` and checking paint-order
    /// surface occlusion guarantees neither sibling `.hit()` overlays nor non-selectable painted
    /// overlays inside the same wrapper leak secondary presses to text painted beneath them.
    fn secondary_group_selectable_at(&self, g: usize, start: usize, x: f32, y: f32) -> Option<usize> {
        let mut hits: Vec<usize> = Vec::new();
        for j in self.group_texts(g) {
            if j == start || !self.node_holds(start, j) || !self.allowed(j) {
                continue;
            }
            if focus::ancestor_indices(&self.tree, self.tree.node(j).parent())
                .take_while(|&p| p != start)
                .any(|p| {
                    let pn = self.tree.node(p);
                    pn.handlers.on_secondary_press.is_some() || pn.handlers.modal.is_some()
                })
            {
                continue;
            }
            let Some(r) = self.shown_box(j) else { continue };
            let inside = if self.turn_of(j).is_some() {
                self.node_contains(j, x, y)
            } else {
                x >= r[0] && x < r[2] && y >= r[1] && y < r[3] && self.node_contains(j, x, y)
            };
            if inside && !self.secondary_candidate_occluded_at(j, x, y) {
                hits.push(j);
            }
        }
        match hits.len() {
            0 => None,
            1 => Some(hits[0]),
            _ => {
                let order = self.paint.layer_paint_order();
                if order.is_empty() {
                    hits.last().copied()
                } else {
                    hits.into_iter().max_by_key(|&j| {
                        order.iter().position(|&idx| idx as usize == j).unwrap_or(j)
                    })
                }
            }
        }
    }

    /// Whether any visible painted surface drawn strictly above `candidate` in paint order
    /// occludes view point `(x, y)` (such as a non-selectable opaque sibling overlay inside the
    /// same wrapper).
    fn secondary_candidate_occluded_at(&self, candidate: usize, x: f32, y: f32) -> bool {
        let probe = [x, y, x + 1e-3, y + 1e-3];
        self.drawn_above_node(candidate, probe).into_iter().any(|occ| {
            occ.alpha > 0.001
                && x >= occ.rect[0]
                && x < occ.rect[0] + occ.rect[2]
                && y >= occ.rect[1]
                && y < occ.rect[1] + occ.rect[3]
        })
    }

    /// Whether active modal `i` is a menu modal (`role == "menu"` on itself or a non-modal direct
    /// child of a wrapper), excluding dialogs (`"dialog"`, `"alertdialog"`) and select listboxes
    /// (`"listbox"`).
    #[doc(hidden)] pub fn is_menu_modal(&self, i: usize) -> bool {
        focus::is_menu_modal_in(&self.tree, i)
    }

    /// The live modal that becomes active if `modal` closes, if any (for nested-modal repost checks).
    #[doc(hidden)] pub fn outer_modal_path(&self, modal: usize) -> Option<String> {
        super::find_rev_present_safe(&self.tree, |j| {
            let n = self.tree.node(j); j != modal && !n.hidden() && n.handlers.get().is_some_and(|h| h.modal.is_some()) && !self.subtree_exiting(j) && !self.subtree_unmounted(j)
        }).map(|j| self.tree.node(j).path.to_string())
    }

    /// Reposting is allowed only after `modal` actually closed without a brand-new modal opening
    /// in its place; falling back to an already-open outer modal keeps that outer modal's
    /// `ModalScope` in effect.
    #[doc(hidden)] pub fn repost_allowed(&self, modal: &str, outer: Option<&str>) -> bool {
        let current = self.active_modal().map(|i| self.tree.node(i).path.as_str());
        !self.has_active_modal_path(modal) && (current.is_none() || current == outer)
    }

    /// Repost guard for either a dismissed modal (`is_scrim == false`) or a dismissed non-modal
    /// scrim (`is_scrim == true`, requiring the scrim to be unmounted and no new modal opened).
    fn secondary_repost_allowed(&self, path: &str, outer: Option<&str>, is_scrim: bool) -> bool {
        if is_scrim {
            self.tree.find_path(path, |i| !self.subtree_exiting(i) && !self.subtree_unmounted(i)).is_none()
                && self.active_modal().map(|i| self.tree.node(i).path.as_str()) == outer
        } else {
            self.repost_allowed(path, outer)
        }
    }

    /// Under `Cx::web_focus` a right-click focuses the control it's on, as Chromium's mousedown
    /// does, so focus is back on it when its menu closes.
    fn secondary_focus_control(&self, i: usize) -> Option<String> {
        if !self.commit.defaults.web_focus { return None; }
        let c = focus::ancestor_indices(&self.tree, Some(i))
            .find(|&j| self.can_focus(j) && (self.tree.node(j).input.is_some() || self.allows_press_focus(self.tree.node(j))))?;
        self.tree.node(c).input.is_none().then(|| self.tree.node(c).path.to_string())
    }

    /// Capture a secondary gesture without activating primary actions or text selection.
    pub fn secondary_down(&mut self, x: f32, y: f32) {
        self.observe_pointer_down(x, y, Some(crate::PointerButton::Secondary), None, |rt| rt.secondary_down_inner(x, y, SecondaryPlatform::CURRENT, false));
    }

    /// Touch long-press secondary capture: carries no mouse press-activation classification.
    #[doc(hidden)] pub fn secondary_down_touch(&mut self, x: f32, y: f32) {
        self.observe_pointer_down(x, y, None, None, |rt| rt.secondary_down_inner(x, y, SecondaryPlatform::CURRENT, true));
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn secondary_down_for(&mut self, x: f32, y: f32, platform: SecondaryPlatform) {
        self.observe_pointer_down(x, y, Some(crate::PointerButton::Secondary), None, |rt| rt.secondary_down_inner(x, y, platform, false));
    }

    fn secondary_down_inner(&mut self, x: f32, y: f32, platform: SecondaryPlatform, touch: bool) {
        self.kbd.access_keys.disarm_alt_tap();
        self.cancel_pending_keymap();
        if !self.pointer.is_touch_input() {
            self.sync_primary_pointer(cx::PrimaryPointer::Hover);
        }
        if self.record_raw_pointer_button(crate::PointerButton::Secondary, true) {
            let _ = self.disarm_space_for_pointer(None);
            return;
        }
        let (x, y) = self.locked_point(x, y);
        self.interrupt_scroll_coast(None);
        let starts_gesture = !self.pointer.any_button_down() && !self.pointer.captured();
        self.pointer.note_button_down(crate::PointerButton::Secondary);
        let prev_pos = self.pointer.pos;
        self.pointer.pos = Some((x, y));
        self.queue_press_finish_ime();
        if self.finish_autoscroll_press(crate::PointerButton::Secondary, x, y, touch, starts_gesture) { return; }
        let activation = (!touch).then(|| self.classify_mouse_press());
        if starts_gesture { self.queue_any_press(crate::PointerButton::Secondary, x, y, touch, activation); }
        self.release_hover_hold();
        self.kbd.focus.step(focus_machine::FocusEvent::Pointed); self.kbd.pending_nav_key = false;
        self.dismiss_help();
        if let Some(i) = self.modal_blocking_point(x, y) {
            let _ = self.disarm_space_for_pointer(None);
            self.pointer.clear_press_clicks();
            self.pointer.clear_tint();
            let modal = self.tree.node(i).handlers.modal.as_ref();
            let can_dismiss_outside = modal.is_some_and(|m| m.outside && m.dismiss.is_some());
            let secondary_repost = modal.and_then(|m| m.secondary_repost);
            match outside_secondary_policy(platform, self.is_menu_modal(i), can_dismiss_outside, secondary_repost) {
                OutsideSecondary::Swallow => {
                    self.pointer.set_secondary(capture::Secondary::Dismissed);
                }
                OutsideSecondary::DismissSwallow => {
                    self.frame.queue.push_press(Action::Dismiss(self.tree.node(i).path.to_string()), activation);
                    self.pointer.set_secondary(capture::Secondary::Dismissed);
                }
                OutsideSecondary::DismissRepost => {
                    let modal = self.tree.node(i).path.clone();
                    let outer = self.outer_modal_path(i);
                    self.frame.queue.push_press(Action::Dismiss(modal.to_string()), activation);
                    self.pointer.set_secondary(capture::Secondary::DismissRepost { modal: modal.to_string(), outer, down: (x, y), left: false, activation, is_scrim: false, touch });
                }
            }
            return;
        }
        self.tint_down(x, y, crate::PointerButton::Secondary);
        let had_press_held = self.pointer.press.is_held();
        let secondary_drag = self.secondary_drag_down(x, y, touch, activation);
        if !secondary_drag { let _ = self.disarm_space_for_pointer(None); }
        let path = self.secondary_target_for(x, y, touch).map(str::to_owned);
        let i = path.as_ref().and_then(|p| self.tree.find_path(p, |_| true));
        if !secondary_drag
            && let Some(idx) = i
            && self.tree.node(idx).handlers.secondary_repost
            && self.tree.node(idx).handlers.on_secondary_press.is_some()
        {
            let scrim = self.tree.node(idx).path.clone();
            let outer = self.active_modal().map(|m| self.tree.node(m).path.to_string());
            let point = self.pointer_event(idx, x, y).with_touch(touch);
            let clicks = self.count_secondary_press(&scrim, (x, y), touch, had_press_held, true);
            self.pointer.clear_tint();
            self.frame.queue.push_press(Action::SecondaryPress(scrim.to_string(), point, clicks), activation);
            self.pointer.set_secondary(capture::Secondary::DismissRepost { modal: scrim.to_string(), outer, down: (x, y), left: false, activation, is_scrim: true, touch });
            return;
        }
        let clicks = match path.as_deref() {
            Some(p) => self.count_secondary_press(p, (x, y), touch, had_press_held, !secondary_drag),
            None => {
                if !secondary_drag {
                    self.pointer.clear_press_clicks();
                }
                1
            }
        };
        self.pointer.set_secondary(match path {
            Some(path) => capture::Secondary::Held { path, link: i.and_then(|i| self.secondary_link_kind_at(i, x, y)), left: false, activation, touch, clicks },
            None => capture::Secondary::Up,
        });
        if !touch && (self.pointer.secondary_held() || secondary_drag) && prev_pos.is_some_and(|p| p != (x, y)) {
            self.refresh_hover(x, y);
        }
        self.secondary_region_down(x, y, self.pointer.secondary_held() || secondary_drag);
        if let Some(control) = i.and_then(|i| self.secondary_focus_control(i)) { self.frame.queue.push(Action::FocusControl(control)); }
        self.queue_press_within(crate::PointerButton::Secondary, x, y, None, activation);
    }

    fn count_secondary_press(
        &mut self,
        path: &str,
        at: (f32, f32),
        touch: bool,
        had_press_held: bool,
        clear_primary: bool,
    ) -> u32 {
        if touch || had_press_held {
            self.pointer.clear_press_clicks();
            1
        } else {
            let now = self.now_clock();
            self.pointer
                .press_clicks
                .secondary_press(path, now, at, self.double_click_interval, clear_primary)
        }
    }

    /// Starts a secondary-button drag when no press is already held and an allowed, non-exiting
    /// ancestor under (x, y) opted into `PointerButton::Secondary` via [`El::pointer_buttons`]
    /// and has `on_drag`.
    fn secondary_drag_down(&mut self, x: f32, y: f32, touch: bool, activation: Option<crate::PressActivation>) -> bool {
        if self.pointer.press.is_held() {
            self.pointer.clear_press_clicks();
            return false;
        }
        let hit = self.top_hit_id_at(x, y)
            .and_then(|id| self.tree.slot_of_id(id));
        let Some(di) = focus::ancestor_indices(&self.tree, hit)
            .take_while(|&i| !self.subtree_exiting(i) && self.allowed(i))
            .find(|&i| !self.node_disabled(i) && self.drags_with(i, crate::PointerButton::Secondary))
        else {
            return false;
        };
        let now = self.input_clock();
        let path = self.tree.node(di).path.clone();
        let clicks = if touch {
            self.pointer.clear_press_clicks();
            1
        } else {
            self.pointer.press_click(&path, crate::PointerButton::Secondary, now, (x, y), self.double_click_interval, false)
        };
        let d = self.down_drag(di, x, y, clicks, touch);
        let drag_handler = self.tree.node(di).handlers.on_drag.clone();
        let has_drag = drag_handler.is_some();
        let mut held = capture::Held::new(path.to_string(), d, crate::PointerButton::Secondary, (x, y), now, false, None)
            .drag_handler(drag_handler)
            .activation(activation)
            .velocity(self.start_drag_velocity(touch));
        held.click_slop = self.tree.node(di).handlers.click_slop.filter(|_| !touch);
        held.touch = touch;
        self.pointer.hold_press(held);
        self.begin_pressing_observer();
        if has_drag {
            self.frame.queue.push_press(Action::Drag(path, d, crate::PointerButton::Secondary), activation);
        }
        true
    }

    /// A middle or secondary press at (x, y), with no primary press held: what a primary press
    /// there would take shows pressed until the button comes up (`capture::Tint`).
    #[doc(hidden)] pub fn tint_down(&mut self, x: f32, y: f32, button: crate::PointerButton) {
        if self.pointer.press.held().is_some_and(|h| h.button == crate::PointerButton::Primary) { return; }
        let path = self.primary_target(x, y).filter(|&i| self.allowed(i) && !self.subtree_exiting(i)).map(|i| self.tree.node(i).path.clone());
        self.pointer.set_tint(path.map_or(capture::Tint::Up, |path| capture::Tint::Held { path: path.to_string(), button }));
    }

    /// What the secondary press being held is on, for a browser that shows its own context
    /// menu: `"app"` when an element's menu or a link's takes it (Rune draws that), `"field"` on
    /// a text field, `"text"` on selectable text alone, `""` on nothing of Rune's.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[doc(hidden)] pub fn secondary_claim(&self) -> &'static str {
        match self.secondary_claim_web() { "app_field" => "app", claim => claim }
    }

    /// Like [`Self::secondary_claim`], returning `"app_field"` when an app-owned menu claims the
    /// currently focused text field so `Shift+Right-click` on web arms only that field.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[doc(hidden)] pub fn secondary_claim_web(&self) -> &'static str {
        if self.pointer.press.held().is_some_and(|h| h.button == crate::PointerButton::Secondary) {
            return "app";
        }
        let (path, link) = match self.pointer.secondary() {
            capture::Secondary::Dismissed | capture::Secondary::DismissRepost { .. } => return "app",
            capture::Secondary::Held { path, link, .. } => (path, link),
            capture::Secondary::Up => return "",
        };
        let Some(i) = self.live(path) else { return "" };
        let n = self.tree.node(i);
        let disabled = self.node_disabled(i);
        if n.input.is_some() && disabled { return ""; }
        let focused_field = !disabled && self.kbd.focus.path() == Some(path)
            && n.input.as_deref().is_some_and(|input| input.access.is_some());
        let explicit_link = matches!(link, Some(capture::SecondaryLink::Explicit(_)));
        let image_menu = self.has_image_menu(i);
        if !disabled && (explicit_link || n.handlers.on_secondary_press.is_some() || image_menu)
            || self.selection_menu_provider(i).is_some()
        {
            return if focused_field && n.handlers.on_secondary_press.is_some() && !explicit_link && !image_menu { "app_field" } else { "app" };
        }
        if matches!(link, Some(capture::SecondaryLink::Default(_))) {
            return if self.is_selectable(i) { "text" } else { "" };
        }
        // On a misspelled word, a pill with a secondary handler, or a customized/disabled field
        // menu, Rune claims the gesture so the browser's own context menu stays closed.
        if let Some(input) = n.input.as_deref()
            && input.access.is_some()
        {
            let on_pill = input.on_pill_secondary.is_some()
                && self.pointer.pos.and_then(|(x, y)| self.input_pill_at(i, x, y)).is_some();
            if on_pill || input.field_menu.is_some() || input.field_menu_disabled || self.on_misspelled_word(path) {
                return if focused_field { "app_field" } else { "app" };
            }
            return "field";
        }
        "text"
    }

    /// The pointer is over a word field `path`'s spell checker marks.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    fn on_misspelled_word(&self, path: &str) -> bool {
        let Some(i) = self.live(path) else { return false };
        let n = self.tree.node(i);
        let (Some(input), Some((x, y))) = (n.input.as_deref(), self.pointer.pos) else { return false };
        if !input.spellcheck || input.edit.is_secure() || self.tree.node_is_secure(i) || self.is_node_read_only(i) { return false; }
        let Some(caret) = self.input_hit_at(i, &input.edit, x, y, input.single_line).map(|h| h.caret) else { return false };
        hooks::spell_misspelled_at(&input.edit.text, caret)
            .is_some_and(|(a, b)| !input.is_spellcheck_skipped(a, b) && self.field_point_in_range(i, &input.edit, x, y, (a, b)))
    }

    /// The secondary press went to the browser's own menu: its release opens none of Rune's.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn secondary_abandon(&mut self) {
        self.pointer.abandon_secondary();
    }

    #[doc(hidden)] pub fn secondary_up(&mut self, app: &dyn ViewDriver, x: f32, y: f32) { self.observe_pointer_up(x, y, Some(crate::PointerButton::Secondary), None, false, |rt| rt.secondary_up_inner(app, x, y)); }
    #[doc(hidden)] pub fn secondary_up_touch(&mut self, app: &dyn ViewDriver, x: f32, y: f32) { self.observe_pointer_up(x, y, None, None, false, |rt| rt.secondary_up_inner(app, x, y)); }
    fn secondary_up_inner(&mut self, app: &dyn ViewDriver, x: f32, y: f32) {
        if self.record_raw_pointer_button(crate::PointerButton::Secondary, false) {
            return;
        }
        let (x, y) = self.locked_point(x, y);
        self.pointer.note_button_up(crate::PointerButton::Secondary);
        let mut drag_left = false;
        let had_secondary_drag = self.pointer.press.held().is_some_and(|h| h.button == crate::PointerButton::Secondary);
        let dragged = if had_secondary_drag {
            drag_left = self.pointer.press.held().is_some_and(|h| h.left);
            self.release_without_hover_sync(app, x, y)
        } else {
            false
        };
        self.pointer.pos = Some((x, y));
        self.pointer.release_tint(crate::PointerButton::Secondary);
        if self.pointer.autoscroll_release(crate::PointerButton::Secondary) { return; }
        self.secondary_region_up(x, y);
        let (path, down_link, left, activation, from_touch, clicks) = match self.pointer.take_secondary() {
            capture::Secondary::Held { path, link, left, activation, touch, clicks } => (Some(path), link, left, activation, touch, clicks),
            capture::Secondary::Up | capture::Secondary::Dismissed => (None, None, false, None, false, 0),
            capture::Secondary::DismissRepost { modal, outer, down, left, activation, is_scrim, touch } => {
                let dismiss_pending = self.frame.queue.iter().any(|a| match a {
                    Action::Dismiss(p) if !is_scrim => *p == modal,
                    Action::SecondaryPress(p, ..) if is_scrim => *p == modal,
                    _ => false,
                });
                if dismiss_pending || !self.tree.built || self.commit.dirty {
                    self.frame.queue.push_press(
                        Action::SecondaryRepost {
                            inner: Box::new(action::SecondaryRepost { modal, outer, down, up: (x, y), is_scrim, touch }),
                        },
                        activation,
                    );
                } else if self.secondary_repost_allowed(&modal, outer.as_deref(), is_scrim) {
                    self.queue_secondary_repost(app, down, (x, y), touch, activation);
                }
                let was_left = left || drag_left;
                if had_secondary_drag && !was_left {
                    self.refresh_hover(x, y);
                }
                self.leave_after_release(was_left);
                return;
            }
        };
        if !dragged
            && let Some(path) = path
            && self.secondary_target_for(x, y, from_touch) == Some(path.as_str())
        {
            let i = self.tree.find_path(&path, |_| true);
            let point = i.map_or(
                PointerEvent::from_parts(x, y, 0.0, 0.0, x, y, self.pointer.any_button_down(), self.pointer.current_telemetry()),
                |i| self.pointer_event(i, x, y),
            ).with_touch(from_touch);
            let link = i.and_then(|i| self.secondary_link_kind_at(i, x, y));
            // Like a primary link press, it must end on the link it began on; one that moved
            // onto, off or between links opens nothing.
            match (link, down_link) {
                (Some(capture::SecondaryLink::Explicit(k)), Some(capture::SecondaryLink::Explicit(d))) if k == d => {
                    self.frame.queue.push_press(Action::LinkSecondary(path, k, point, true, clicks), activation);
                }
                (Some(capture::SecondaryLink::Default(k)), Some(capture::SecondaryLink::Default(d))) if k == d => {
                    self.open_link_menu(app, &path, k, x, y, Some((x, y)));
                }
                (None, None)
                    if !self.open_image_menu_at(app, &path, x, y)
                        && !self.selection_menu(app, &path, x, y, from_touch)
                        && !self.queue_field_menu(&path, x, y, from_touch) =>
                {
                    self.frame.queue.push_press(Action::SecondaryPress(path, point, clicks), activation);
                }
                _ => {}
            }
        }
        let was_left = left || drag_left;
        if !was_left && (self.in_viewport(x, y) || self.pointer_captured()) {
            self.refresh_hover(x, y);
        }
        self.leave_after_release(was_left);
    }

    /// Resolves a reposted secondary click (`down` -> `up`) on the live, post-dismiss tree.
    fn resolve_repost_target(&self, (dx, dy): (f32, f32), (ux, uy): (f32, f32), touch: bool) -> Option<(usize, String, Option<capture::SecondaryLink>, PointerEvent)> {
        let path = self.secondary_target_for(dx, dy, touch)?.to_owned();
        if self.secondary_target_for(ux, uy, touch) != Some(path.as_str()) { return None; }
        let i = self.live(&path)?;
        let down_link = self.secondary_link_kind_at(i, dx, dy);
        let up_link = self.secondary_link_kind_at(i, ux, uy);
        let link = match (up_link, down_link) {
            (Some(k), Some(d)) if k == d => Some(k),
            (None, None) => None,
            _ => return None,
        };
        Some((i, path, link, self.pointer_event(i, ux, uy).with_touch(touch)))
    }

    /// Cross-frame repost: dismissal already committed and rebuilt hit-testing, so queue the
    /// target's secondary action directly on release.
    fn queue_secondary_repost(&mut self, app: &dyn ViewDriver, down: (f32, f32), up: (f32, f32), touch: bool, activation: Option<crate::PressActivation>) {
        let Some((i, path, link, point)) = self.resolve_repost_target(down, up, touch) else { return };
        if let Some(control) = self.secondary_focus_control(i) {
            self.frame.queue.push(Action::FocusControl(control));
        }
        let had_press_held = self.pointer.press.is_held();
        match link {
            Some(capture::SecondaryLink::Explicit(k)) => {
                let clicks = self.count_secondary_press(&path, up, touch, had_press_held, true);
                self.frame.queue.push_press(Action::LinkSecondary(path, k, point, true, clicks), activation);
            }
            Some(capture::SecondaryLink::Default(k)) => { self.open_link_menu(app, &path, k, up.0, up.1, Some(up)); }
            None if !self.open_image_menu_at(app, &path, up.0, up.1)
                && !self.selection_menu(app, &path, up.0, up.1, touch)
                && !self.queue_field_menu(&path, up.0, up.1, touch) =>
            {
                let clicks = self.count_secondary_press(&path, up, touch, had_press_held, true);
                self.frame.queue.push_press(Action::SecondaryPress(path, point, clicks), activation);
            }
            None => {}
        }
    }

    /// Same-frame repost: runs after `Action::Dismiss` commits so `ModalScope` and
    /// `register_node_hits` are freshly rebuilt for the post-dismiss tree.
    #[doc(hidden)] pub fn run_secondary_repost(
        &mut self,
        app: &mut dyn AppDriver,
        repost: action::SecondaryRepost,
        one: &mut Tx,
    ) -> bool {
        let action::SecondaryRepost { modal, outer, down, up, is_scrim, touch } = repost;
        if !self.secondary_repost_allowed(&modal, outer.as_deref(), is_scrim) { return false; }
        if !self.tree.built {
            self.scene.present();
            self.begin_exit_mask();
            self.build();
            self.end_exit_mask();
        }
        if let Some(target) = self
            .secondary_target_for(down.0, down.1, touch)
            .filter(|&p| self.secondary_target_for(up.0, up.1, touch) == Some(p))
            .and_then(|p| self.live(p))
        {
            self.fill_text_near_node(target);
        }
        let Some((i, path, link, point)) = self.resolve_repost_target(down, up, touch) else { return false };
        if let Some(control) = self.secondary_focus_control(i) {
            self.set_focus(app, Some(control), false);
        }
        let had_press_held = self.pointer.press.is_held();
        match link {
            Some(capture::SecondaryLink::Explicit(k)) => {
                let clicks = self.count_secondary_press(&path, up, touch, had_press_held, true);
                one.button = crate::PointerButton::Secondary;
                one.touch_tap = point.touch();
                one.press_point = Some(Box::new(point));
                one.press_clicks = clicks;
                self.secondary_press_link(app, &path, k, point, one)
            }
            Some(capture::SecondaryLink::Default(k)) => self.open_link_menu(app, &path, k, up.0, up.1, Some(up)),
            None => {
                if self.open_image_menu_at(app, &path, up.0, up.1) { return true; }
                if self.selection_menu(app, &path, up.0, up.1, touch) { return true; }
                if self.tree.node(i).handlers.on_secondary_press.is_none() && self.editable_field_menu(i) {
                    return self.field_menu(app, path, up, Some(up), touch, one);
                }
                if self.node_disabled(i) { return false; }
                let Some(f) = self.tree.node(i).handlers.on_secondary_press.clone() else { return false };
                log_event!(self, "secondary press {path}");
                one.press_clicks = self.count_secondary_press(&path, up, touch, had_press_held, true);
                f(app.states(), point, one);
                true
            }
        }
    }

    /// A secondary press at (x, y) on text field `path` with no `on_secondary_press` of its own:
    /// its menu (`field_menu`), queued.
    fn queue_field_menu(&mut self, path: &str, x: f32, y: f32, from_touch: bool) -> bool {
        let Some(i) = self.live(path) else { return false };
        if self.tree.node(i).handlers.on_secondary_press.is_some() || !self.editable_field_menu(i) { return false; }
        self.frame.queue.push(Action::FieldMenu(path.to_owned(), (x, y), Some((x, y)), from_touch));
        true
    }

    /// The Menu key, or Shift+F10, that nothing before it took: the focused element's context
    /// menu. That is its focused link's `on_link_secondary`, else its active descendant's
    /// `on_secondary_press` when mounted (a tree or list keeping focus on its container), else
    /// its own or its nearest ancestor's `on_secondary_press`, at the bottom-left of that
    /// element, where a menu opens below it as AppKit's and Windows' keyboard menus do.
    #[doc(hidden)] pub fn context_menu_key(&mut self, app: &mut dyn AppDriver, ev: &KeyEvent, tx: &mut Tx) -> bool {
        let m = ev.mods;
        let plain = !m.cmd && !m.ctrl && !m.alt && !m.logo;
        let menu_key = match ev.key {
            crate::Key::ContextMenu => plain,
            crate::Key::Function(10) => plain && m.shift,
            _ => false,
        };
        let Some(focused) = self.focused_index().filter(|&i| menu_key && self.can_focus(i)) else { return false };
        if self.focused_link_menu(app, focused, tx) || self.focused_link_default_menu(app, focused) { return true; }
        let [fx0, fy0, fx1, fy1] = self.drawn_box(focused);
        if let Some(active) = self.a11y_active_descendant(focused) {
            let inside = focus::ancestor_indices(&self.tree, self.tree.get_node(active).and_then(|n| n.parent())).any(|p| p == focused);
            let disabled_input = self.tree.node(focused).input.is_some() && self.node_disabled(focused);
            if !disabled_input
                && (inside || self.tree.node(focused).input.is_some())
                && self.allowed(active)
            {
                let drawn = self.paint.drawn.get(active).is_some_and(|d| d[2] > 0.0 || d[3] > 0.0);
                let [mut x, _, _, mut y] = self.drawn_box(if drawn { active } else { focused });
                if inside && drawn {
                    x = x.clamp(fx0, fx1);
                    y = y.clamp(fy0, fy1);
                }
                if !self.node_disabled(active) && let Some(f) = self.tree.node(active).handlers.on_secondary_press.clone() {
                    let path = self.tree.node(active).path.clone();
                    let point = self.pointer_event(active, x, y).with_mouse();
                    log_event!(self, "secondary press {path}");
                    f(app.states(), point, tx);
                    return true;
                }
                if !self.node_disabled(active) && self.has_image_menu(active) {
                    let path = self.tree.node(active).path.clone();
                    return self.open_image_menu_at(app, &path, x, y);
                }
            }
        }
        let (x, y) = (fx0, fy1);
        if self.tree.node(focused).handlers.on_secondary_press.is_none() && self.editable_field_menu(focused) {
            let path = self.tree.node(focused).path.clone();
            return self.field_menu(app, path.to_string(), (x, y), None, false, tx);
        }
        let caret_browse =
            self.is_caret_browsing_node(self.tree.node(focused)) && !self.node_disabled(focused);
        let caret_target = caret_browse.then(|| {
            if self.caret_browsing_selection_in(focused) {
                self.selection_holder().unwrap_or(focused)
            } else {
                focused
            }
        });
        let len = self.tree.live_len();
        let mut index = caret_target.unwrap_or(focused);
        for _ in 0..len {
            let Some(n) = self.tree.get_node(index) else { break };
            if !self.allowed(index) { break; }
            if !self.node_disabled(index) && let Some(f) = n.handlers.on_secondary_press.clone() {
                let path = n.path.clone();
                let point = self.pointer_event(index, x, y).with_mouse();
                log_event!(self, "secondary press {path}");
                f(app.states(), point, tx);
                return true;
            }
            if !self.node_disabled(index) && self.has_image_menu(index) {
                let path = n.path.clone();
                return self.open_image_menu_at(app, &path, x, y);
            }
            if let Some(target) = caret_target
                && !self.node_disabled(index)
                && n.handlers.get().is_some_and(|h| h.selection_menu.is_some())
                && !self.is_selection_menu_blocked(target)
            {
                return self.open_caret_browsing_selection_menu(app, target, (x, y));
            }
            let Some(p) = n.parent() else { break };
            index = p;
        }
        if let Some(target) = caret_target {
            return self.open_caret_browsing_selection_menu(app, target, (x, y));
        }
        false
    }
}
