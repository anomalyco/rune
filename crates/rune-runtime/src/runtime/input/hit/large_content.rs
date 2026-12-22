//! Hit-testing and press activation for [`El::large_content`](crate::El::large_content)
//! (iOS `UILargeContentViewerInteraction`).

use super::*;

/// Resolved target returned by [`Runtime::large_content_at`] (and iOS
/// `largeContentViewerInteraction:itemAtPoint:`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LargeContentItem {
    node_id: NodeId,
    path: String,
    key: Option<String>,
    spec: crate::el::LargeContentSpec,
}

impl LargeContentItem {
    /// Element tree path of the matched element.
    #[inline]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Element key ([`El::key`](crate::El::key)), if set.
    #[inline]
    pub fn key(&self) -> Option<&str> {
        self.key.as_deref()
    }

    /// HUD title text, or `None` when unset.
    #[inline]
    pub fn title(&self) -> Option<&str> {
        self.spec.title()
    }

    /// Optional vector icon for the HUD, or `None` when unset.
    #[inline]
    pub fn icon(&self) -> Option<&crate::text::IconSource> {
        self.spec.icon()
    }

    /// Full [`LargeContentSpec`](crate::LargeContentSpec) carried by the element.
    #[inline]
    pub fn spec(&self) -> &crate::el::LargeContentSpec {
        &self.spec
    }

    #[inline]
    #[doc(hidden)] pub fn node_id(&self) -> NodeId {
        self.node_id
    }
}

impl RuntimeCore {
    #[inline]
    fn is_large_content_occluder(&self, i: usize) -> bool {
        let n = self.tree.node(i);
        n.vis_flags.hit()
            || n.vis.fill.a > 0.0
            || n.vis.border_width() > 0.0
            || n.text().is_some()
            || n.input.is_some()
            || n.handlers.get().is_some_and(crate::el::Handlers::takes_hit)
            || n.cold
                .get()
                .and_then(|c| c.rare.get())
                .is_some_and(|r| r.material.is_some() || r.native_view.is_some())
            || n.vis.cold.get().is_some_and(|v| {
                v.gradient.is_some()
                    || v.radial.is_some()
                    || v.pixels.is_some()
                    || v.has_surface()
                    || v.shape.is_some()
                    || v.shape_builder.is_some()
                    || v.icon.is_some()
            })
    }

    fn large_content_ancestor(&self, start: usize) -> Option<usize> {
        let mut cur = Some(start);
        while let Some(j) = cur {
            if self.subtree_exiting(j) || self.subtree_unmounted(j) || !self.allowed(j) {
                return None;
            }
            let n = self.tree.node(j);
            if n.large_content().is_some_and(|s| !s.is_empty()) {
                return Some(j);
            }
            if n.handlers.modal.is_some() {
                return None;
            }
            cur = n.parent();
        }
        None
    }

    /// Hit-tests the layout tree at view point `(x, y)` for the deepest live, visible, allowed
    /// element carrying [`El::large_content`](crate::El::large_content).
    ///
    /// Respects paint order, ancestor clips, scrolling, transforms, `El::inert`, opacity, and
    /// active modals, and does not punch through opaque surfaces or interactive controls painted
    /// above a bar item.
    #[doc(hidden)] pub fn large_content_item_at(&self, x: f32, y: f32) -> Option<LargeContentItem> {
        if !x.is_finite() || !y.is_finite() || !self.in_viewport(x, y) {
            return None;
        }
        if self.modal_blocking_point(x, y).is_some() {
            return None;
        }
        let order = self.paint.layer_paint_order();
        let check = |i: usize| -> Option<Option<LargeContentItem>> {
            if !self.allowed(i) || self.subtree_exiting(i) || self.subtree_unmounted(i) {
                return None;
            }
            if self.paint.drawn.get(i).is_none() {
                return None;
            }
            if self
                .paint
                .inh_scratch
                .get(i)
                .is_none_or(|h| h.anchor_hidden() || h.opacity <= 0.001)
            {
                return None;
            }
            if !self.node_contains(i, x, y) {
                return None;
            }
            if let Some(target) = self.large_content_ancestor(i) {
                let node = self.tree.node(target);
                let Some(spec) = node.large_content().cloned() else {
                    return Some(None);
                };
                return Some(Some(LargeContentItem {
                    node_id: node.id,
                    path: node.path.to_string(),
                    key: node.key.as_deref().map(str::to_owned),
                    spec,
                }));
            }
            self.is_large_content_occluder(i).then_some(None)
        };
        if order.is_empty() {
            self.tree.walk_nodes_rev().find_map(|(i, _)| check(i)).flatten()
        } else {
            order.iter().rev().find_map(|&i| check(i as usize)).flatten()
        }
    }

    /// Activates a [`LargeContentItem`]'s element (or its nearest live, enabled, modal-allowed
    /// pressable ancestor) by cancelling any lingering pointer capture and queueing its
    /// [`El::on_press`](crate::El::on_press) handler, matching UIKit's
    /// `largeContentViewerInteraction:didEndOnItem:atPoint:`.
    ///
    /// Returns `true` when a press was queued for the next frame, and `false` if the element is
    /// gone, disabled, occluded by a modal, or carries no press handler.
    #[doc(hidden)] pub fn activate_large_content_node(
        &mut self,
        node_id: NodeId,
        point: Option<(f32, f32)>,
    ) -> bool {
        let Some(i) = self.tree.index_of_id(node_id) else {
            return false;
        };
        if self.subtree_exiting(i) || self.subtree_unmounted(i) || !self.allowed(i) {
            return false;
        }
        if self.tree.node(i).large_content().is_none_or(crate::el::LargeContentSpec::is_empty) {
            return false;
        }
        if self.node_disabled(i) {
            return false;
        }
        let mut press_idx = None;
        let mut cur = Some(i);
        while let Some(j) = cur {
            if self.subtree_exiting(j)
                || self.subtree_unmounted(j)
                || !self.allowed(j)
                || self.node_disabled(j)
            {
                break;
            }
            let n = self.tree.node(j);
            if n.handlers.get().is_some_and(|h| h.on_press.is_some()) {
                press_idx = Some(j);
                break;
            }
            if n.handlers.modal.is_some() {
                break;
            }
            cur = n.parent();
        }
        let Some(target) = press_idx else {
            return false;
        };
        self.cancel_pointer();
        let press_point = point
            .filter(|&(x, y)| x.is_finite() && y.is_finite())
            .map(|(x, y)| self.pointer_event(target, x, y).with_touch(true));
        let path = self.tree.node(target).path.to_string();
        self.frame.queue.push(crate::runtime::input::action::Action::Press(
            path,
            crate::PointerButton::Primary,
            true,
            press_point,
            1,
        ));
        true
    }
}

impl<S: 'static> Runtime<S> {
    /// Hit-tests the layout tree at logical view point `(x, y)` for the deepest live, visible
    /// element carrying [`El::large_content`](crate::El::large_content).
    ///
    /// Used by iOS `UILargeContentViewerInteraction` and exposed for headless testing on every
    /// platform.
    #[inline]
    pub fn large_content_at(&self, x: f32, y: f32) -> Option<LargeContentItem> {
        self.core().large_content_item_at(x, y)
    }

    /// Hit-tests the layout tree at logical window point `(x, y)` (mapped through the installed
    /// pointer map or [`Self::zoom`]) for the deepest element carrying
    /// [`El::large_content`](crate::El::large_content).
    #[cfg(any(target_os = "ios", any(test, feature = "test-helpers")))]
    #[inline]
    #[doc(hidden)] pub fn large_content_at_window(&self, x: f32, y: f32) -> Option<LargeContentItem> {
        let (core, app) = self.split();
        let (vx, vy) = core.map_window_point(&app, x, y)?;
        core.large_content_item_at(vx, vy)
    }

    /// Activates `item` as if the user lifted their finger on it in the iOS Large Content Viewer
    /// (`largeContentViewerInteraction:didEndOnItem:atPoint:`), queueing its
    /// [`El::on_press`](crate::El::on_press) handler for the next [`Self::frame`].
    ///
    /// Returns `true` if a live, enabled press handler was queued.
    #[inline]
    pub fn activate_large_content_item(
        &mut self,
        item: &LargeContentItem,
        point: Option<(f32, f32)>,
    ) -> bool {
        self.core_mut()
            .activate_large_content_node(item.node_id(), point)
    }

    /// Like [`Self::activate_large_content_item`], taking a raw `NodeId` and logical window point
    /// from the iOS `UILargeContentViewerInteractionDelegate`.
    #[cfg(any(target_os = "ios", any(test, feature = "test-helpers")))]
    #[inline]
    #[doc(hidden)] pub fn activate_large_content_node_window(
        &mut self,
        node_id: NodeId,
        point: (f32, f32),
    ) -> bool {
        let mapped = {
            let (core, app) = self.split();
            core.map_window_point(&app, point.0, point.1)
        };
        self.core_mut().activate_large_content_node(node_id, mapped)
    }
}
