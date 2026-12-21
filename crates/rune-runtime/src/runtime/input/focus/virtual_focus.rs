//! Retained focus snapshot and keyboard/modal/Tab routing for offscreen virtualized non-input
//! controls (such as rows, buttons, or tree/grid items scrolled outside `El::virtual_rows` or
//! `El::virtualize`), mirroring `CommitState::virtual_inputs`.

use super::*;
use crate::edit::Key;
use crate::el::handlers::keymap::KeymapElSpec;
use crate::el::handlers::{InputKeyFn, PressFn, StepFn, StepLimitFn};
use crate::el::virtual_list::RowKey;
use crate::el::{Flow, FocusFollows, WindowFocusFn};

#[cfg(any(feature = "virtual-list", any(test, feature = "test-helpers")))]
mod collect;
#[cfg(any(feature = "virtual-list", any(test, feature = "test-helpers")))]
#[doc(hidden)]
pub use collect::collect_virtual_focus;

/// Sentinel `NodeId` stored in `ArmedSpace::Held` when an offscreen control has no retained
/// `path_ids` entry; matching falls back to `ArmedSpace::Held::path`.
pub(crate) const UNMAPPED_VIRTUAL_NODE: NodeId = NodeId(u64::MAX);

/// Inherited list-level context passed when harvesting an offscreen focused non-input control.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct CollectVirtualFocusCtx<'a> {
    #[doc(hidden)]
    pub list_path: &'a str,
    #[doc(hidden)]
    pub row_index: usize,
    #[doc(hidden)]
    pub focused_path: &'a str,
    #[doc(hidden)]
    pub inert: bool,
    #[doc(hidden)]
    pub disabled: bool,
    #[doc(hidden)]
    pub in_secure: bool,
    #[doc(hidden)]
    pub flow: Flow,
}

/// Ordered focusable `focus_group` item paths inside a multi-item unmounted virtual row, populated
/// only when the row has more than one candidate item.
#[derive(Clone)]
#[doc(hidden)]
pub enum RowGroupSiblings {
    #[doc(hidden)]
    Shared(Box<[String]>),
    #[doc(hidden)]
    Split {
        #[doc(hidden)]
        base: Box<[String]>,
        #[doc(hidden)]
        web: Box<[String]>,
    },
}

impl RowGroupSiblings {
    pub(crate) fn neighbor(&self, current: &str, forward: bool, web_focus: bool) -> Option<&str> {
        let list = match self {
            Self::Shared(s) => s,
            Self::Split { base, web } => {
                if web_focus {
                    web
                } else {
                    base
                }
            }
        };
        let pos = list.iter().position(|p| p == current)?;
        if forward {
            list.get(pos + 1).map(String::as_str)
        } else {
            pos.checked_sub(1)
                .and_then(|p| list.get(p))
                .map(String::as_str)
        }
    }
}

/// Row-internal keymap entry (`El::key_context*` / `El::on_action*`) along the path from target up
/// to the row root, ordered innermost-first.
#[derive(Clone)]
#[doc(hidden)]
pub struct VirtualKeymapEntry {
    #[doc(hidden)]
    pub path: String,
    #[doc(hidden)]
    pub spec: KeymapElSpec,
    #[doc(hidden)]
    pub flow: Flow,
    #[doc(hidden)]
    pub local_only: Option<bool>,
    #[doc(hidden)]
    pub aria_disabled: bool,
}

/// Fresh handler and focus metadata captured from an unmounted virtual row holding keyboard focus.
///
/// Rebuilt on every commit that re-measures or remounts the owning virtual list so stale closures
/// are never retained, and cleared once focus moves away or the row scrolls back into view.
#[derive(Clone)]
#[doc(hidden)]
pub struct VirtualFocus {
    #[doc(hidden)]
    pub path: String,
    #[doc(hidden)]
    pub list_path: String,
    #[doc(hidden)]
    pub row_key: RowKey,
    #[doc(hidden)]
    pub row_index: usize,
    #[doc(hidden)]
    pub key: Option<String>,
    #[doc(hidden)]
    pub role: &'static str,
    #[doc(hidden)]
    pub order: i32,
    #[doc(hidden)]
    pub flow: Flow,
    #[doc(hidden)]
    pub follows: FocusFollows,
    #[doc(hidden)]
    pub in_secure: bool,
    #[doc(hidden)]
    pub local_only: Option<bool>,
    #[doc(hidden)]
    pub enabled: bool,
    #[doc(hidden)]
    pub native_tab_focus: bool,
    #[doc(hidden)]
    pub web_pressable: bool,
    #[doc(hidden)]
    pub group_opt_out: bool,
    /// `(when_web_focus_false, when_web_focus_true)`: whether a strict ancestor inside the row
    /// takes focus or starts an inner `focus_group`, preventing membership in an enclosing group.
    #[doc(hidden)]
    pub has_row_focusable_ancestor: (bool, bool),
    /// Same-row roving `focus_group` siblings when the row contains more than one candidate item.
    #[doc(hidden)]
    pub group_siblings: Option<Box<RowGroupSiblings>>,
    #[doc(hidden)]
    pub press_on_return: Option<bool>,
    #[doc(hidden)]
    pub press_on_space_release: Option<bool>,
    #[doc(hidden)]
    pub has_highlight: bool,
    #[doc(hidden)]
    pub selected: bool,
    #[doc(hidden)]
    pub press_disabled: bool,
    #[doc(hidden)]
    pub aria_disabled: bool,
    #[doc(hidden)]
    pub on_press: Option<PressFn>,
    #[doc(hidden)]
    pub on_pressing_change: Option<(WindowFocusFn, Option<bool>)>,
    #[doc(hidden)]
    pub step: Option<StepFn>,
    #[doc(hidden)]
    pub step_limit: Option<StepLimitFn>,
    /// `(handler, local_only_override, is_target)` ordered outermost-to-target.
    #[doc(hidden)]
    pub key_previews: Vec<(InputKeyFn, Option<bool>, bool)>,
    /// `(handler, local_only_override, is_target)` ordered target-to-row-root.
    #[doc(hidden)]
    pub keys: Vec<(InputKeyFn, Option<bool>, bool)>,
    /// Row-internal keymap specs ordered innermost-first (target up to row root).
    #[doc(hidden)]
    pub keymaps: Vec<VirtualKeymapEntry>,
    #[doc(hidden)]
    pub on_focus_change: Option<(WindowFocusFn, Option<bool>)>,
    /// `(path, handler, local_only_override)` ordered innermost-first.
    #[doc(hidden)]
    pub on_focus_within_change: Vec<(String, WindowFocusFn, Option<bool>)>,
}

impl VirtualFocus {
    #[inline]
    pub(crate) fn takes_focus(&self, web_focus: bool) -> bool {
        self.enabled || self.native_tab_focus || (web_focus && self.web_pressable)
    }
}

impl RuntimeCore {
    /// Active offscreen virtual focus snapshot when focus sits on an unmounted non-input control.
    pub(crate) fn active_virtual_focus(&self) -> Option<&VirtualFocus> {
        if self.focused_index().is_some() || self.focused_input().is_some() {
            return None;
        }
        let path = self.kbd.focus.path()?;
        let vf = self.commit.virtual_focus.as_deref()?;
        if vf.path != path || !vf.takes_focus(self.commit.defaults.web_focus) {
            return None;
        }
        Some(vf)
    }

    /// Live node index of the host virtual list owning [`Self::active_virtual_focus`], if any.
    pub(crate) fn active_virtual_focus_host(&self) -> Option<usize> {
        let vf = self.active_virtual_focus()?;
        self.node_index(&vf.list_path)
    }

    /// Live, reachable, non-disabled host virtual list index for keyboard dispatch.
    pub(crate) fn reachable_virtual_focus_host(&self) -> Option<usize> {
        let vl = self.active_virtual_focus_host()?;
        (self.reachable(vl)
            && !self.tree.node(vl).focus.disabled
            && !ancestor_disabled(&self.tree.nodes, vl))
        .then_some(vl)
    }

    /// Focused node index, or the live host virtual list index when focus sits on an offscreen
    /// virtualized non-input control.
    #[inline]
    #[doc(hidden)]
    pub fn focused_or_virtual_host_index(&self) -> Option<usize> {
        self.focused_index()
            .or_else(|| self.active_virtual_focus_host())
    }

    /// Whether an offscreen virtual focus target activates on `Space` key-up rather than key-down.
    #[inline]
    pub(crate) fn virtual_space_activates_on_release(&self, vf: &VirtualFocus) -> bool {
        vf.press_on_space_release
            .unwrap_or(self.commit.defaults.press_on_space_release)
    }

    /// Whether an `ArmedSpace::Held` identity `(node, path)` refers to offscreen target `vf`.
    #[inline]
    pub(crate) fn armed_space_matches_virtual(
        &self,
        node: NodeId,
        path: Option<&str>,
        vf: &VirtualFocus,
    ) -> bool {
        path == Some(vf.path.as_str())
            || (node != UNMAPPED_VIRTUAL_NODE
                && self.tree.path_ids.get(vf.path.as_str()) == Some(&node))
    }

    /// Whether an `ArmedSpace::Held` identity `(node, path)` matches mounted focused node `i`
    /// (by exact `NodeId`, or by path when armed offscreen with `UNMAPPED_VIRTUAL_NODE`).
    #[inline]
    pub(crate) fn armed_space_matches_mounted(
        &self,
        node: NodeId,
        path: Option<&str>,
        i: usize,
    ) -> bool {
        let n = self.tree.node(i);
        n.id == node || (node == UNMAPPED_VIRTUAL_NODE && path == Some(n.path.as_str()))
    }

    /// Whether the active offscreen virtual focus carries row-internal keymap data.
    #[inline]
    pub(crate) fn has_virtual_keymap(&self) -> bool {
        self.active_virtual_focus()
            .is_some_and(|vf| !vf.keymaps.is_empty())
    }

    /// Returns `(host_list_idx, entries)` (innermost-first) for the active offscreen row when
    /// `chain` starts at its host virtual list node (so modal/inert/`layer_scope` already passed).
    pub(crate) fn virtual_keymaps_for_chain(
        &self,
        chain: &[usize],
    ) -> Option<(usize, &[VirtualKeymapEntry])> {
        let &first = chain.first()?;
        let vl = self.active_virtual_focus_host()?;
        if first != vl {
            return None;
        }
        let vf = self.active_virtual_focus()?;
        (!vf.keymaps.is_empty()).then_some((vl, vf.keymaps.as_slice()))
    }

    /// Stable `NodeId` key for deduplicating a row-local keymap entry in `TriedKeymapHandlers`.
    #[inline]
    pub(crate) fn virtual_keymap_node_id(&self, path: &str, idx: usize) -> NodeId {
        self.tree
            .path_ids
            .get(path)
            .copied()
            .unwrap_or(NodeId((1u64 << 63) | idx as u64))
    }

    /// Whether `path` matches an active offscreen [`VirtualFocus`] whose host list is still live,
    /// sized, visible, and enabled in `nodes`, and `path` itself is not mounted in `nodes`.
    pub(super) fn virtual_focus_can_keep_in(
        &self,
        nodes: &[Node],
        new_geom: types::NodeGeom<'_>,
        path: &str,
    ) -> bool {
        let Some(vf) = self.commit.virtual_focus.as_deref() else {
            return false;
        };
        if vf.path != path || !vf.takes_focus(self.commit.defaults.web_focus) {
            return false;
        }
        if super::sync::any_node_at_path(
            &self.tree.path_ids,
            &self.tree.node_index,
            nodes,
            path,
            |_, _| true,
        ) {
            return false;
        }
        super::sync::any_node_at_path(
            &self.tree.path_ids,
            &self.tree.node_index,
            nodes,
            &vf.list_path,
            |j, n| {
                node_sized(nodes, new_geom, j)
                    && node_visible(nodes, j)
                    && !n.focus.disabled
                    && !ancestor_disabled(nodes, j)
            },
        )
    }

    /// Clears `commit.virtual_focus` when focus has moved away from its recorded path.
    #[inline]
    pub(super) fn prune_virtual_focus_if_moved(&mut self) {
        if self
            .commit
            .virtual_focus
            .as_deref()
            .is_some_and(|vf| self.kbd.focus.path() != Some(vf.path.as_str()))
        {
            self.commit.virtual_focus = None;
        }
    }

    /// Resolves inherited `El::local_only` for an offscreen virtual focus handler.
    pub(crate) fn virtual_focus_local_only(&self, vf: &VirtualFocus, local: Option<bool>) -> bool {
        local.unwrap_or_else(|| {
            self.node_index(&vf.list_path)
                .map(|i| self.is_node_local_only(i))
                .unwrap_or(false)
        })
    }

    /// Whether the active offscreen virtual focus carries inherited `El::secure` ancestry.
    #[inline]
    pub(crate) fn virtual_focus_is_secure(&self) -> bool {
        self.active_virtual_focus().is_some_and(|vf| {
            vf.in_secure
                || self
                    .node_index(&vf.list_path)
                    .is_some_and(|idx| self.tree.node_is_secure(idx))
        })
    }

    /// Fallback lookup for `on_focus_change` / `on_focus_within_change` handlers of an offscreen
    /// virtual control when absent from `self.tree` and `old_nodes`.
    pub(super) fn find_virtual_focus_handler(
        &self,
        path: &str,
        within: bool,
        allow_old: bool,
        old_nodes: Option<&[Node]>,
    ) -> Option<(WindowFocusFn, bool)> {
        let lookup = |vf: &VirtualFocus| -> Option<(WindowFocusFn, bool)> {
            let resolve_local = |local: Option<bool>| {
                local.unwrap_or_else(|| {
                    self.tree
                        .find_path(&vf.list_path, |_| true)
                        .map(|i| self.is_node_local_only(i))
                        .or_else(|| {
                            allow_old
                                .then(|| {
                                    let old = old_nodes?;
                                    old.iter()
                                        .enumerate()
                                        .find(|(_, n)| !n.is_moved_stub() && n.path == vf.list_path)
                                        .map(|(i, _)| {
                                            super::super::action::nodes_local_only(old, i)
                                        })
                                })
                                .flatten()
                        })
                        .unwrap_or(false)
                })
            };
            if within {
                vf.on_focus_within_change
                    .iter()
                    .find(|(p, _, _)| p == path)
                    .map(|(_, f, l)| (f.clone(), resolve_local(*l)))
            } else if vf.path == path {
                vf.on_focus_change
                    .as_ref()
                    .map(|(f, l)| (f.clone(), resolve_local(*l)))
            } else {
                None
            }
        };
        self.commit
            .virtual_focus
            .as_deref()
            .and_then(lookup)
            .or_else(|| {
                allow_old
                    .then(|| self.commit.prev_virtual_focus.as_deref().and_then(lookup))
                    .flatten()
            })
    }

    /// Mounted roving `focus_group` that `vf` is a direct logical item of, if any.
    pub(super) fn virtual_focus_group(&self, vf: &VirtualFocus) -> Option<usize> {
        let web = self.commit.defaults.web_focus;
        let blocked = if web {
            vf.has_row_focusable_ancestor.1
        } else {
            vf.has_row_focusable_ancestor.0
        };
        if vf.group_opt_out || blocked {
            return None;
        }
        let vl = self.node_index(&vf.list_path)?;
        for i in ancestor_indices(&self.tree.nodes, Some(vl)) {
            if self.tree.node(i).focus.group {
                return Some(i);
            }
            if node_takes_focus(self.tree.node(i), web) {
                return None;
            }
        }
        None
    }

    fn virtual_roving_follows(&self, g: usize, vf: &VirtualFocus) -> bool {
        match vf.follows {
            FocusFollows::Never => false,
            FocusFollows::Always => true,
            FocusFollows::Default => match self.tree.node(g).focus.follows {
                FocusFollows::Never => false,
                FocusFollows::Always => true,
                FocusFollows::Default => matches!(vf.role, "radio" | "tab"),
            },
        }
    }

    /// Whether the active offscreen virtual focus consumes `Return` instead of the default button.
    pub(super) fn virtual_focus_takes_return(&self) -> bool {
        let Some(vf) = self.active_virtual_focus() else {
            return false;
        };
        if vf.press_on_return == Some(false) {
            return false;
        }
        let web = self.commit.defaults.web_focus;
        vf.has_highlight
            || ((vf.press_on_return == Some(true) || self.commit.defaults.press_on_return || web)
                && vf.on_press.is_some()
                && vf.takes_focus(web))
            || self.virtual_focus_group(vf).is_some_and(|g| {
                let role = self.tree.node(g).role();
                LIST_ROLES.contains(&role)
                    || VERTICAL_ROLES.contains(&role)
                    || (vf.role == "tab"
                        && vf.on_press.is_some()
                        && vf.takes_focus(web)
                        && !self.virtual_roving_follows(g, vf))
            })
    }

    /// Dispatches `El::on_key_preview` outermost-first across mounted ancestors and the offscreen
    /// virtual focus chain.
    pub(super) fn virtual_element_key_preview(
        &self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        tx: &mut Tx,
        layer_scope: Option<usize>,
    ) -> bool {
        let Some(vl) = self.reachable_virtual_focus_host() else {
            return false;
        };
        if layer_scope.is_some_and(|l| !self.node_inside_layer(vl, l)) {
            return false;
        }
        let Some(previews) = self
            .active_virtual_focus()
            .map(|vf| vf.key_previews.clone())
        else {
            return false;
        };
        let host_local = self.is_node_local_only(vl);
        if self.dispatch_element_keys(app, vl, ev, tx, layer_scope, true) {
            return true;
        }
        let prev_on_focused = tx.key_on_focused;
        let mut took = false;
        for (f, local, is_target) in previews {
            tx.key_on_focused = is_target;
            if Tx::took(f(app.states(), ev, tx), tx) {
                if local.unwrap_or(host_local) {
                    tx.local_only = true;
                }
                took = true;
                break;
            }
        }
        tx.key_on_focused = prev_on_focused;
        took
    }

    /// Dispatches `El::on_key` innermost-first across the offscreen virtual focus chain and its
    /// mounted ancestors.
    pub(super) fn virtual_element_key(
        &self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        tx: &mut Tx,
        layer_scope: Option<usize>,
    ) -> bool {
        let Some(vl) = self.reachable_virtual_focus_host() else {
            return false;
        };
        if layer_scope.is_some_and(|l| !self.node_inside_layer(vl, l)) {
            return false;
        }
        let Some((flow, keys)) = self
            .active_virtual_focus()
            .map(|vf| (vf.flow, vf.keys.clone()))
        else {
            return false;
        };
        let host_local = self.is_node_local_only(vl);
        let rtl = std::mem::replace(&mut tx.key_rtl, flow == Flow::Rtl);
        let prev_on_focused = tx.key_on_focused;
        let mut took = false;
        for (f, local, is_target) in keys {
            tx.key_on_focused = is_target;
            if Tx::took(f(app.states(), ev, tx), tx) {
                if local.unwrap_or(host_local) {
                    tx.local_only = true;
                }
                took = true;
                break;
            }
        }
        tx.key_on_focused = prev_on_focused;
        if !took {
            took = self.dispatch_element_keys(app, vl, ev, tx, layer_scope, false);
        }
        tx.key_rtl = rtl;
        took
    }

    /// Handles `Alt+Down` on a focused offscreen select-only combobox.
    pub(super) fn virtual_focus_alt_down(
        &mut self,
        app: &mut dyn AppDriver,
        physical_key: Option<crate::PhysicalKeyCode>,
        tx: &mut Tx,
    ) -> FocusKeyOutcome {
        use FocusKeyOutcome::{Handled, Ignored, Local};
        let Some(vl) = self.reachable_virtual_focus_host() else {
            return Ignored;
        };
        let Some(vf) = self
            .active_virtual_focus()
            .filter(|vf| vf.role == "combobox")
            .cloned()
        else {
            return Ignored;
        };
        if tx.key_repeat {
            tx.local_only = true;
            return Local;
        }
        if !(vf.press_disabled || self.node_press_disabled(vl))
            && let Some(f) = vf.on_press
        {
            self.kbd.focus.step(focus_machine::FocusEvent::Navigated);
            tx.with_physical_key(physical_key, |tx| f(app.states(), tx));
            if vf.local_only.unwrap_or_else(|| self.is_node_local_only(vl)) {
                tx.local_only = true;
            }
            return Handled;
        }
        self.kbd.pending_nav_key = false; tx.local_only = true;
        Local
    }

    /// Handles slider stepping, roving `focus_group` navigation/type-select, combobox open, and
    /// `Space` / `Enter` activation for an active offscreen virtual focus target.
    pub(super) fn virtual_focus_key(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        shown: bool,
        layer_scope: Option<usize>,
        physical_key: Option<crate::PhysicalKeyCode>,
        tx: &mut Tx,
    ) -> FocusKeyOutcome {
        use FocusKeyOutcome::{Handled, Ignored, Local};
        let Some(vl) = self.reachable_virtual_focus_host() else {
            return Ignored;
        };
        if ev.mods.shift && !matches!(&ev.key, Key::Text(t) if !t.trim().is_empty()) {
            return Ignored;
        }
        let Some(vf) = self.active_virtual_focus().cloned() else {
            return Ignored;
        };
        let repeat = tx.key_repeat;
        let node_local = vf.local_only.unwrap_or_else(|| self.is_node_local_only(vl));
        let disabled = vf.aria_disabled || self.node_disabled(vl);
        let press_disabled = vf.press_disabled || self.node_press_disabled(vl);

        if !disabled && let Some(step) = vf.step.clone() {
            let rtl = vf.flow == Flow::Rtl;
            let delta = match ev.key {
                Key::Left => Some(if rtl { 1 } else { -1 }),
                Key::Right => Some(if rtl { -1 } else { 1 }),
                Key::Down => Some(-1),
                Key::Up => Some(1),
                Key::PageDown => Some(-10),
                Key::PageUp => Some(10),
                _ => None,
            };
            if let Some(delta) = delta {
                self.kbd.focus.step(focus_machine::FocusEvent::Navigated);
                step(app.states(), delta, tx);
                if node_local {
                    tx.local_only = true;
                }
                return Handled;
            }
            if matches!(ev.key, Key::Home | Key::End) {
                let Some(f) = vf.step_limit.clone() else {
                    return Ignored;
                };
                self.kbd.focus.step(focus_machine::FocusEvent::Navigated);
                f(app.states(), ev.key == Key::End, tx);
                if node_local {
                    tx.local_only = true;
                }
                return Handled;
            }
        }

        if let Some(g) = self
            .virtual_focus_group(&vf)
            .filter(|&g| layer_scope.is_none_or(|l| self.node_inside_layer(g, l)))
        {
            let items: Vec<_> = self
                .tree
                .walk_present()
                .filter(|&j| self.can_focus(j) && self.focus_group(j) == Some(g))
                .collect();
            let web = self.commit.defaults.web_focus;
            let origin = super::virtual_group::GroupFocusOrigin::Virtual {
                row_key: vf.row_key.clone(),
                row_index: vf.row_index,
                has_highlight: vf.has_highlight,
                selected: vf.selected,
                prev_sibling: vf
                    .group_siblings
                    .as_deref()
                    .and_then(|s| s.neighbor(&vf.path, false, web))
                    .map(str::to_owned),
                next_sibling: vf
                    .group_siblings
                    .as_deref()
                    .and_then(|s| s.neighbor(&vf.path, true, web))
                    .map(str::to_owned),
            };
            if let Some(outcome) = self.virtual_focus_group_key_from(
                app,
                ev,
                shown,
                origin,
                g,
                &items,
                physical_key,
                tx,
            ) && outcome != Ignored
            {
                let cur_is_input = self
                    .focused_index()
                    .is_some_and(|fi| self.tree.node(fi).input.is_some());
                return if outcome == Local && cur_is_input {
                    Handled
                } else {
                    outcome
                };
            }
        } else if vf.role == "combobox" && matches!(ev.key, Key::Up | Key::Down) {
            if repeat {
                tx.local_only = true;
                return Local;
            }
            if !press_disabled && let Some(f) = vf.on_press.clone() {
                self.kbd.focus.step(focus_machine::FocusEvent::Navigated);
                tx.with_physical_key(physical_key, |tx| f(app.states(), tx));
                if node_local {
                    tx.local_only = true;
                }
                return Handled;
            }
            self.kbd.pending_nav_key = false; tx.local_only = true;
            return Local;
        }

        let space = ev.key == Key::Text(" ".into());
        if space || (ev.key == Key::Enter && self.virtual_focus_takes_return()) {
            if vf.has_highlight && !shown {
                self.kbd.focus.step(focus_machine::FocusEvent::Pointed);
                tx.local_only = true;
                return Local;
            }
            if repeat {
                tx.local_only = true;
                return Local;
            }
            if space && self.virtual_space_activates_on_release(&vf) {
                return self.arm_virtual_space(app, vl, &vf, tx);
            }
            if !press_disabled && let Some(f) = vf.on_press {
                tx.with_physical_key(physical_key, |tx| f(app.states(), tx));
                if node_local {
                    tx.local_only = true;
                }
                return Handled;
            }
            tx.local_only = true;
            return Local;
        }

        Ignored
    }

    /// Resolves the `Tab` / `Shift+Tab` anchor for an active offscreen [`VirtualFocus`] inside
    /// `order` (and within `clamp_scope`, when given): returns `Ok(pos)` when bound to a mounted
    /// roving `focus_group`'s representative stop, `Err(Some((order_rank, split)))` when positioned
    /// between mounted Tab stops, or `Err(None)` otherwise.
    pub(super) fn virtual_tab_anchor(
        &self,
        order: &[usize],
        clamp_scope: Option<usize>,
    ) -> Result<usize, Option<(i32, usize)>> {
        let Some(vf) = self.active_virtual_focus() else {
            return Err(None);
        };
        let Some(vl) = self.node_index(&vf.list_path) else {
            return Err(None);
        };
        if let Some(scope) = clamp_scope
            && vl != scope
            && !self.tree.contains_descendant(scope, vl)
        {
            return Err(None);
        }
        if let Some(g) = self.virtual_focus_group(vf)
            && let Some(pos) = order.iter().position(|&j| self.focus_group(j) == Some(g))
        {
            return Ok(pos);
        }
        let Some(v) = self.commit.virtuals.get(&vf.list_path) else {
            return Err(None);
        };
        let row_idx = v.index_of(vf.row_key.as_str()).unwrap_or(vf.row_index);
        let mut split = vl + 1;
        for c in self.tree.children(vl) {
            if self.tree.is_exiting(c) {
                continue;
            }
            if let Some(key) = self.tree.node(c).key.as_deref()
                && v.index_of(key).is_some_and(|ci| ci < row_idx)
            {
                let end = self
                    .tree
                    .walk_preorder(c)
                    .filter(|&k| self.tree.is_present(k))
                    .max()
                    .map_or(c + 1, |last| last + 1);
                split = split.max(end);
            }
        }
        let order_rank = if vf.order > 0 { vf.order } else { i32::MAX };
        Err(Some((order_rank, split)))
    }
}
