//! Unified selectable-text, link, and image context menu dispatch ([`El::selection_menu`]).
//!
//! Locates the nearest allowed, non-disabled [`El::selection_menu`](crate::El::selection_menu)
//! provider (on the leaf or an enclosing container such as `El::selection_group`, `Markdown`, or
//! `CodeView`), builds a [`SelectionMenuContext`](crate::SelectionMenuContext), filters out
//! `El::secure` / `El::redacted` targets, suppresses the menu when the builder returns an empty
//! [`PopupMenu`](crate::PopupMenu), and dispatches built-in vs. custom item ids.

use super::*;

/// Outcome of queueing a selectable-text, link, or image context menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum SelectionMenuOutcome {
    /// A non-empty menu was pushed onto `self.host.popups`.
    Queued,
    /// An [`El::selection_menu`] builder ran and returned an empty [`PopupMenu`], suppressing the
    /// popup while keeping selection/handles intact and preventing fall-through.
    Suppressed,
    /// Nothing produced any menu items and no `selection_menu` provider ran.
    Empty,
}

#[inline]
fn is_builtin_selection_menu_id(id: &str) -> bool {
    matches!(
        id,
        "copy"
            | "open-link"
            | "copy-link"
            | "save-image-as"
            | "copy-image"
            | "copy-image-address"
    )
}

impl RuntimeCore {
    /// Whether node `i` is protected by [`El::secure`] or [`El::redacted`], blocking
    /// [`El::selection_menu`] even when attached to an enclosing container.
    #[inline]
    #[doc(hidden)] pub fn is_selection_menu_blocked(&self, i: usize) -> bool {
        self.tree.node_is_secure(i)
            || self
                .tree
                .get_node(i)
                .is_some_and(|n| n.text().is_some_and(|t| t.redacted))
    }

    /// Nearest allowed, non-exiting, non-disabled node from `i` upward carrying
    /// [`El::selection_menu`], stopping if a same-node or nearer [`El::on_secondary_press`]
    /// overrides it. Returns `None` for text inputs, disabled nodes, or secure/redacted nodes.
    #[doc(hidden)] pub fn selection_menu_provider(&self, i: usize) -> Option<usize> {
        let node = self.tree.get_node(i)?;
        if node.input.is_some() || self.node_disabled(i) || self.is_selection_menu_blocked(i) {
            return None;
        }
        let len = self.tree.live_len();
        for j in std::iter::successors(Some(i).filter(|&k| self.tree.is_alive(k)), |&p| self.tree.parent_of(p).filter(|&q| self.tree.is_alive(q))).take(len) {
            if self.subtree_exiting(j) || !self.allowed(j) {
                break;
            }
            let n = self.tree.node(j);
            if n.handlers.on_secondary_press.is_some()
                && !(n.input.is_some() && self.node_disabled(j))
            {
                return None;
            }
            if !self.node_disabled(j)
                && n.handlers
                    .get()
                    .and_then(|h| h.selection_menu.as_deref())
                    .is_some()
            {
                return Some(j);
            }
        }
        None
    }

    /// Best mounted node representing the active selection for resolving [`El::selection_menu`],
    /// supporting mounted selections, offscreen `virtual_rows` endpoints, and host-owned virtual
    /// selections.
    #[doc(hidden)] pub fn selection_menu_target(&self, explicit: Option<usize>) -> Option<usize> {
        if let Some(i) = explicit {
            return Some(i);
        }
        if let Some(i) = self.selection_holder() {
            return Some(i);
        }
        if let Some((anchor, _)) = self.active_host_endpoints() {
            return self
                .selection_live(&anchor.full_path())
                .or_else(|| self.selection_live(anchor.list_path()));
        }
        None
    }

    /// Unified helper that lets the nearest eligible [`El::selection_menu`] provider customize
    /// `menu`, suppresses opening when the customized menu is empty, and queues a popup request
    /// routing built-in ids (`"copy"`, `"open-link"`, `"copy-link"`, `"save-image-as"`,
    /// `"copy-image"`, `"copy-image-address"`) to `on_builtin` and all other enabled ids to
    /// `on_pick`.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn queue_selection_menu(
        &mut self,
        app: &dyn ViewDriver,
        target_i: Option<usize>,
        mut menu: crate::PopupMenu,
        anchor: (f32, f32),
        link_url: Option<String>,
        text_menu: bool,
        copy_text: Option<String>,
        on_builtin: impl FnOnce(crate::states::States<'_>, &str, &mut Tx) + 'static,
    ) -> SelectionMenuOutcome {
        let target = self.selection_menu_target(target_i);
        let blocked = target.is_some_and(|i| self.is_selection_menu_blocked(i))
            || self
                .selection_ranges()
                .iter()
                .any(|&(j, _, _)| self.is_selection_menu_blocked(j));
        let provider = if blocked {
            None
        } else {
            target.and_then(|i| self.selection_menu_provider(i))
        };
        let custom = if let Some(p) = provider
            && let Some(spec) = self.tree.node(p)
                .handlers
                .get()
                .and_then(|h| h.selection_menu.as_deref())
                .cloned()
        {
            let point = crate::PointerPress {
                x: anchor.0,
                y: anchor.1,
            };
            let anchor_rect = self.selection_anchor_rect(anchor);
            let selection = self.selection(app);
            let target_key = target.and_then(|i| self.tree.node(i).key.as_deref().map(str::to_owned));
            let target_path = target
                .map(|i| self.tree.node(i).path.to_string())
                .unwrap_or_default();
            let ctx = crate::SelectionMenuContext::new(
                point,
                copy_text.unwrap_or_default(),
                selection,
                anchor_rect,
                target_key,
                target_path,
                link_url,
            );
            menu = (spec.build)(app.states_ref(), &ctx, menu);
            if menu.entries().is_empty() {
                return SelectionMenuOutcome::Suppressed;
            }
            Some((spec.on_pick, ctx))
        } else {
            if menu.entries().is_empty() {
                return SelectionMenuOutcome::Empty;
            }
            None
        };
        self.host.popups.push_back(crate::popup_menu::Request {
            menu,
            anchor: crate::PopupAnchor::Point(anchor.0, anchor.1),
            on_pick: Box::new(move |states, picked, tx| {
                let Some(id) = picked else { return };
                if is_builtin_selection_menu_id(id) {
                    on_builtin(states, id, tx);
                } else if let Some((on_pick, ctx)) = custom {
                    on_pick(states, id, &ctx, tx);
                }
            }),
            field: None,
            text_menu,
        });
        SelectionMenuOutcome::Queued
    }

    /// Opens the selectable-text context menu for a focused `El::caret_browsing(true)` node
    /// triggered by the Menu key or Shift+F10.
    #[doc(hidden)] pub fn open_caret_browsing_selection_menu_impl(
        &mut self,
        app: &dyn ViewDriver,
        target: usize,
        fallback: (f32, f32),
    ) -> bool {
        let rect = self.selection_anchor_rect(fallback);
        let (ax, ay) = if rect[2] > 0.0 || rect[3] > 0.0 {
            (rect[0], rect[1] + rect[3])
        } else {
            fallback
        };
        let path = self.tree.node(target).path.clone();
        !matches!(
            self.queue_selection_copy_menu(app, Some(&path), ax, ay),
            SelectionMenuOutcome::Empty
        )
    }
}
