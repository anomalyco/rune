//! Computing and reporting per-axis [`LayoutBounds`] for `El::on_layout_bounds*`.

use rune_core::fx::FxHashMap;
use rune_layout::length::ExpandedDimension;
use rune_layout::types::{AlignItemsKeyword, Display, FlexDirection, FlexWrap, Position};

use crate::el::layout_watch::{LayoutBound, LayoutBounds};

use super::*;

#[inline]
fn cap(bound: LayoutBound, max: Option<f32>) -> LayoutBound {
    let Some(m) = max else { return bound };
    match bound {
        LayoutBound::Fixed(v) => LayoutBound::Fixed(v.min(m)),
        LayoutBound::AtMost(v) => LayoutBound::AtMost(v.min(m)),
        LayoutBound::Unbounded => LayoutBound::AtMost(m),
    }
}

#[inline]
fn sub_bound(bound: LayoutBound, amount: f32) -> LayoutBound {
    let a = if amount.is_finite() { amount.max(0.0) } else { 0.0 };
    match bound {
        LayoutBound::Fixed(v) => LayoutBound::Fixed((v - a).max(0.0)),
        LayoutBound::AtMost(v) => LayoutBound::AtMost((v - a).max(0.0)),
        LayoutBound::Unbounded => LayoutBound::Unbounded,
    }
}

#[inline]
fn as_at_most(bound: LayoutBound) -> LayoutBound {
    match bound {
        LayoutBound::Fixed(v) | LayoutBound::AtMost(v) => LayoutBound::AtMost(v.max(0.0)),
        LayoutBound::Unbounded => LayoutBound::Unbounded,
    }
}

#[inline]
fn bound_moved(a: LayoutBound, b: LayoutBound) -> bool {
    match (a, b) {
        (LayoutBound::Unbounded, LayoutBound::Unbounded) => false,
        (LayoutBound::Fixed(x), LayoutBound::Fixed(y))
        | (LayoutBound::AtMost(x), LayoutBound::AtMost(y)) => (x - y).abs() > 0.5,
        _ => true,
    }
}

#[inline]
fn bounds_moved(a: LayoutBounds, b: LayoutBounds) -> bool {
    bound_moved(a.width, b.width) || bound_moved(a.height, b.height)
}

#[inline]
fn axis_pad_border(style: &rune_layout::LayoutStyle, horiz: bool, ctx_w: Option<f32>) -> f32 {
    let pad = style.padding();
    let bor = style.border();
    let (p0, p1, b0, b1) = if horiz {
        (pad.left, pad.right, bor.left, bor.right)
    } else {
        (pad.top, pad.bottom, bor.top, bor.bottom)
    };
    p0.resolve_to_option(ctx_w).unwrap_or(0.0).max(0.0)
        + p1.resolve_to_option(ctx_w).unwrap_or(0.0).max(0.0)
        + b0.resolve_to_option(ctx_w).unwrap_or(0.0).max(0.0)
        + b1.resolve_to_option(ctx_w).unwrap_or(0.0).max(0.0)
}

#[inline]
fn axis_margin(style: &rune_layout::LayoutStyle, horiz: bool, ctx: Option<f32>) -> f32 {
    let m = style.margin();
    let (m0, m1) = if horiz { (m.left, m.right) } else { (m.top, m.bottom) };
    m0.resolve_to_option(ctx).unwrap_or(0.0) + m1.resolve_to_option(ctx).unwrap_or(0.0)
}

#[inline]
fn sibling_base_size(
    rt: &RuntimeCore,
    c: usize,
    cs: &rune_layout::LayoutStyle,
    horiz: bool,
    inner: f32,
) -> f32 {
    let min_v = (if horiz { cs.min_size().width } else { cs.min_size().height })
        .resolve_to_option(Some(inner))
        .unwrap_or(0.0)
        .max(0.0);
    let max_v = (if horiz { cs.max_size().width } else { cs.max_size().height })
        .resolve_to_option(Some(inner))
        .filter(|v| v.is_finite())
        .map(|v| v.max(0.0));
    let raw = match cs.flex_basis().expand() {
        ExpandedDimension::Length(v) => v,
        ExpandedDimension::Percent(pct) => pct * inner,
        _ => {
            let dim = if horiz { cs.size().width } else { cs.size().height };
            match dim.expand() {
                ExpandedDimension::Length(v) => v,
                ExpandedDimension::Percent(pct) => pct * inner,
                _ if cs.flex_grow() > 0.0 => 0.0,
                _ => {
                    let (cw, ch) = rt.tree.geom(&rt.commit.layout).size(rt.tree.node(c));
                    if horiz { cw } else { ch }
                }
            }
        }
    };
    let clamped = if raw.is_finite() { raw.max(min_v) } else { min_v };
    match max_v {
        Some(mx) => clamped.min(mx.max(min_v)),
        None => clamped,
    }
}

impl RuntimeCore {
    fn compute_axis_bound(&self, i: usize, horiz: bool, depth: usize) -> LayoutBound {
        let layout = &self.commit.layout;
        let geom = self.tree.geom(layout);
        let n = self.tree.node(i);
        let (nw, nh) = geom.size(n);
        let laid = if horiz { nw } else { nh };
        if depth > 256 {
            return LayoutBound::Fixed(laid);
        }
        let Some(p) = n.parent() else {
            return LayoutBound::Fixed(laid);
        };
        let style = layout.style(n.taffy);
        let pn = self.tree.node(p);
        let pstyle = layout.style(pn.taffy);
        let parent_scrolls = pn.scroll.is_some()
            && if horiz { pn.scroll_axes.x() } else { pn.scroll_axes.y() };
        let (pw, ph) = geom.size(pn);
        let p_laid = if horiz { pw } else { ph };
        let p_pad_border = axis_pad_border(pstyle, horiz, Some(pw));
        let p_inner_laid = (p_laid - p_pad_border).max(0.0);
        let own_dim = if horiz { style.size().width } else { style.size().height };
        let own_max = (if horiz { style.max_size().width } else { style.max_size().height })
            .resolve_to_option(if parent_scrolls { None } else { Some(p_inner_laid) })
            .filter(|v| v.is_finite())
            .map(|v| v.max(0.0));

        match own_dim.expand() {
            ExpandedDimension::Length(_) => return LayoutBound::Fixed(laid),
            ExpandedDimension::Percent(_) => {
                if parent_scrolls {
                    return cap(LayoutBound::Unbounded, own_max);
                }
                let p_bound = self.compute_axis_bound(p, horiz, depth + 1);
                return if matches!(p_bound, LayoutBound::Unbounded) {
                    cap(LayoutBound::Unbounded, own_max)
                } else {
                    LayoutBound::Fixed(laid)
                };
            }
            _ => {}
        }

        if parent_scrolls {
            return cap(LayoutBound::Unbounded, own_max);
        }

        let p_inner = sub_bound(self.compute_axis_bound(p, horiz, depth + 1), p_pad_border);
        let own_margin = axis_margin(style, horiz, Some(p_inner_laid));
        if style.position() == Position::Absolute {
            return cap(as_at_most(sub_bound(p_inner, own_margin)), own_max);
        }

        if pstyle.display() == Display::Flex {
            let is_main =
                matches!(pstyle.flex_direction(), FlexDirection::Row | FlexDirection::RowReverse)
                    == horiz;
            if is_main {
                if style.flex_grow() > 0.0 && !matches!(p_inner, LayoutBound::Unbounded) {
                    return LayoutBound::Fixed(laid);
                }
                return match p_inner {
                    LayoutBound::Unbounded => cap(LayoutBound::Unbounded, own_max),
                    LayoutBound::Fixed(inner) | LayoutBound::AtMost(inner) => {
                        if pstyle.flex_wrap() != FlexWrap::NoWrap {
                            return cap(LayoutBound::AtMost((inner - own_margin).max(0.0)), own_max);
                        }
                        let gap_lp = if horiz { pstyle.gap().width } else { pstyle.gap().height };
                        let gap = gap_lp.resolve_to_option(Some(inner)).unwrap_or(0.0).max(0.0);
                        let mut used = own_margin;
                        let mut in_flow_count = 0usize;
                        if self.tree.topo_is_synced() {
                            for c in self.tree.children(p) {
                                if !self.tree.is_present(c) {
                                    continue;
                                }
                                let cn = self.tree.node(c);
                                if cn.hidden() {
                                    continue;
                                }
                                let cs = layout.style(cn.taffy);
                                if cs.display() == Display::None
                                    || cs.position() == Position::Absolute
                                {
                                    continue;
                                }
                                in_flow_count += 1;
                                if c == i {
                                    continue;
                                }
                                used += axis_margin(cs, horiz, Some(inner));
                                used += sibling_base_size(self, c, cs, horiz, inner);
                            }
                        }
                        if in_flow_count > 1 {
                            used += gap * (in_flow_count - 1) as f32;
                        }
                        cap(LayoutBound::AtMost((inner - used).max(0.0)), own_max)
                    }
                };
            }
            let align = style.align_self().unwrap_or_else(|| pstyle.align_items());
            let stretches = matches!(
                align.keyword,
                AlignItemsKeyword::Stretch | AlignItemsKeyword::Normal
            );
            if stretches
                && matches!(p_inner, LayoutBound::Fixed(_))
                && pstyle.flex_wrap() == FlexWrap::NoWrap
            {
                return LayoutBound::Fixed(laid);
            }
            return cap(as_at_most(sub_bound(p_inner, own_margin)), own_max);
        }

        cap(as_at_most(sub_bound(p_inner, own_margin)), own_max)
    }

    #[inline]
    pub(super) fn compute_layout_bounds(&self, i: usize) -> LayoutBounds {
        LayoutBounds {
            width: self.compute_axis_bound(i, true, 0),
            height: self.compute_axis_bound(i, false, 0),
        }
    }

    /// Queues `Action::LayoutBounds` for `El::on_layout_bounds*` observers whose rect, scale, or
    /// per-axis bounds changed (including when a sibling changed while the rect stayed the same).
    #[cold]
    #[inline(never)]
    pub(super) fn report_layout_bounds(&mut self, quiet: bool) -> bool {
        let obs: Vec<usize> = self
            .node_lists()
            .on_layout
            .iter()
            .copied()
            .filter(|&i| {
                self.tree.get_node(i).is_some_and(|n| {
                    n.handlers
                        .get()
                        .and_then(|h| h.rare_get())
                        .is_some_and(|r| r.on_layout_bounds.is_some())
                })
            })
            .collect();
        if obs.is_empty() {
            self.tree.report_gates.bounds_fired.clear();
            return false;
        }
        let prev = std::mem::take(&mut self.tree.report_gates.bounds_fired);
        let mut next = FxHashMap::with_capacity_and_hasher(obs.len(), Default::default());
        let scale = self.env.scale.to_bits();
        let mut queued = false;
        for i in obs {
            if self.subtree_exiting(i) {
                continue;
            }
            let id = self.tree.node(i).id;
            let r = self.laid_out_tree(i);
            let b = self.compute_layout_bounds(i);
            let old = prev.get(&id).copied();
            let rect_changed = moved(old.map(|o| o.0), Some(r));
            let bounds_changed = old.is_none_or(|o| bounds_moved(o.1, b));
            let scale_changed = old.is_some_and(|o| o.2 != scale);
            if !quiet && (rect_changed || bounds_changed || scale_changed) {
                let path = self.tree.node(i).path.clone();
                self.frame.queue.push(Action::LayoutBounds(path, r, b));
                next.insert(id, (r, b, scale));
                queued = true;
            } else if let Some(o) = old.filter(|_| !quiet) {
                next.insert(id, o);
            } else {
                next.insert(id, (r, b, scale));
            }
        }
        self.tree.report_gates.bounds_fired = next;
        queued
    }
}
