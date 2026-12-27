//! Scroll-viewport context propagation, offscreen focused-input harvesting, and memo-subtree
//! `virtual_rows` discovery during measurement.
use super::*;
use crate::el::RowBottom;
use crate::runtime::virtual_list::enclosing_growth::{
    EnclosingGrowth, GrowthLink, GrowthRowLink, OwnedGrowthLink, RideBottomLink,
};

/// Collects a culled row's fields into `inputs` for the commit to apply.
///
/// `inert` must already say whether anything above the row takes focus away: an inert ancestor,
/// the list's own `El::disabled`, or a disabled ancestor of the list. `populate_virtual_children`
/// carries that down as it windows, so a field it collects is stored unfocused and the commit
/// writes that back into its model. A remount re-collects only the row the keyboard focus is on,
/// which a disabled list cannot have: disabling one is a view change that re-measures, which
/// clears the request here, so the row a later remount builds reads `focused = false`.
#[doc(hidden)] pub fn collect_virtual_inputs(el: &El, parent: &str, index: usize, inert: bool, in_secure: bool, inputs: &mut HashMap<String, Box<InputSpec>>) {
    collect_virtual_inputs_in(el, parent, index, inert, false, false, in_secure, inputs);
}

/// Collects a culled row's focused non-input control into `out` for the commit to apply.
#[doc(hidden)] pub fn collect_virtual_focus(
    el: &El,
    row_key: &crate::el::virtual_list::RowKey,
    ctx: &crate::runtime::input::focus::virtual_focus::CollectVirtualFocusCtx<'_>,
    out: &mut Option<Box<crate::runtime::input::focus::virtual_focus::VirtualFocus>>,
) {
    if out.is_none()
        && let Some(vf) = crate::runtime::input::focus::virtual_focus::collect_virtual_focus(el, row_key, ctx)
    {
        *out = Some(Box::new(vf));
    }
}

#[inline]
fn cold_blocks_fixed_height(c: &crate::el::ElCold) -> bool {
    c.memo.is_some() || c.input.is_some() || c.rare.get().is_some_and(|r| {
        r.above.is_some() || r.portal.is_some() || r.span_y_of.is_some() || r.aspect_fit != 0.0
            || r.ride_bottom.is_some() || r.growth.is_some() || r.sticky.is_some() || !r.live.is_empty()
            || r.virtual_rows.is_some() || r.virtual_items.is_some() || r.on_path.is_some() || r.matched.is_some()
    })
}

#[inline]
#[doc(hidden)] pub fn fixed_uniform_cell_height(row: &El) -> Option<f32> {
    use rune_layout::prelude::{BoxSizing, CompactLength, Display};
    let len = |r: CompactLength| (r.tag() == CompactLength::LENGTH_TAG).then(|| r.value()).filter(|&v| v >= 0.0 && !v.is_sign_negative() && v.is_finite());
    if row.text.is_some() || row.vis.cold.get().is_some_and(|v| v.border_layout) || row.cold.get().is_some_and(cold_blocks_fixed_height) { return None; }
    let s = &row.style;
    if s.display() == Display::None || s.position().is_out_of_flow() || s.box_sizing() != BoxSizing::BorderBox
        || s.aspect_ratio().is_some() || s.is_replaced() || s.is_compressible_replaced()
        || !s.min_size().height.is_auto() || !s.max_size().height.is_auto()
    { return None; }
    let m = s.margin();
    if len(m.top.into_raw()) != Some(0.0) || len(m.bottom.into_raw()) != Some(0.0) { return None; }
    let h = len(s.size().height.into_raw())?;
    let (p, b) = (s.padding(), s.border());
    let pb_h = len(p.top.into_raw())? + len(b.top.into_raw())? + len(p.bottom.into_raw())? + len(b.bottom.into_raw())?;
    (h >= pb_h).then_some(h)
}

#[allow(clippy::too_many_arguments)]
fn collect_virtual_inputs_in(el: &El, parent: &str, index: usize, inert: bool, read_only: bool, local_only: bool, secure: bool, inputs: &mut HashMap<String, Box<InputSpec>>) {
    // Most offscreen rows hold no focused field; find that out before building any paths.
    if !crate::memo::has_focused_input(el) {
        return;
    }
    // `El::disabled` gates focus like an inert subtree, so a field it holds is collected as
    // unfocused, never as a request that would bypass the gate in `sync_requested_focus`.
    let inert = inert || el.style.is_hidden() || el.flags.has(ElFlags::INERT) || el.cold.focus.disabled;
    let parent_read_only = read_only;
    let read_only = read_only || el.cold.a11y.more.as_ref().is_some_and(|m| m.read_only());
    let child_read_only = if el.text.as_deref().is_some_and(|t| !t.cold.line_widgets.is_empty()) { parent_read_only } else { read_only };
    let local_only = el.handlers.get().and_then(|h| h.local_only).unwrap_or(local_only);
    let secure = secure || el.cold.a11y.secure;
    let input = el.cold.input.as_ref().filter(|i| i.edit.focused && i.access.is_some());
    // A memo's shared children are skipped whole when none is a focused field.
    let skip = el.memo_children().filter(|m| !m.focused_input).map_or(0, |m| m.children.len());
    if input.is_none() && el.children.is_empty() && skip == el.memo_children().map_or(0, |m| m.children.len()) {
        return;
    }
    let path = node_path(parent, el.key.as_deref(), index);
    if let Some(input) = input {
        let mut input = input.clone();
        // The model keeps its own flag; `set_focus_entry` writes the cleared one back with it.
        if inert || el.cold.focus.opt_out { input.edit.focused = false; }
        if read_only { input.read_only = true; }
        if secure {
            input.secure = true;
            input.detach_edit();
        }
        input.local_only = el.handlers.get().and_then(|h| h.local_only).unwrap_or(local_only || input.local_only);
        inputs.insert(path.clone(), input);
    }
    for (i, child) in el.all_children().enumerate().skip(skip) {
        collect_virtual_inputs_in(child, &path, i, inert, child_read_only, local_only, secure, inputs);
    }
}

impl RuntimeCore {
    /// Records which row of each virtual list holds focus, by key, so the row is still built
    /// after it scrolls out. Walks the node tree, since a key may itself contain `/`.
    #[doc(hidden)] pub fn track_focused_rows(&mut self) {
        if self.commit.virtual_items.is_empty() && self.commit.virtuals.is_empty() { return; }
        let focused = self.kbd.focus.path().and_then(|f| self.tree.find_path(f, |_| true));
        self.commit.virtual_items.track_focused_tree(&self.tree, self.kbd.focus.path(), focused);
        if self.commit.virtuals.is_empty() { return; }
        for (path, v) in self.commit.virtuals.iter_mut() {
            let Some(rest) = self.kbd.focus.path().and_then(|f| f.strip_prefix(path.as_str())).and_then(|r| r.strip_prefix('/')) else {
                v.focused_row = None;
                continue;
            };
            if let Some(mut i) = focused {
                let mut limit = self.tree.live_len();
                while limit > 0 {
                    limit -= 1;
                    let Some(p) = self.tree.parent_of(i) else { break };
                    if self.tree.get_node(p).is_some_and(|pn| pn.path == *path) {
                        v.focused_row = self.tree.node(i)
                            .key
                            .as_deref()
                            .map(crate::el::virtual_list::RowKey::from);
                        break;
                    }
                    if let Some(oi) = crate::runtime::commit::portal::portal_owner_index(&self.tree, i) {
                        i = oi;
                        continue;
                    }
                    i = p;
                }
            } else {
                let seg = rest.split_once('/').map_or(rest, |(head, _)| head);
                let decoded = crate::runtime::commit::path::decode_key_segment(seg);
                let matches = |k: &str| decoded.as_deref() == Some(k);
                if !v.focused_row.as_deref().is_some_and(matches) {
                    v.focused_row = v.keys.iter().find(|k| matches(k)).cloned();
                }
            }
        }
    }
}

/// The `virtual_rows` lists in memo placeholder `el`'s shared subtree at `path`, with the scroll
/// viewport each windows against, as `window_tree` would find them. False when one can't be
/// windowed without expanding: a list built from children, or a memo given extra children.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct ScrollCtx<'a> {
    #[doc(hidden)] pub path: &'a str,
    #[doc(hidden)] pub sticky: bool,
    #[doc(hidden)] pub axes: crate::el::ScrollAxes,
    #[doc(hidden)] pub bound_w: f32,
    #[doc(hidden)] pub bound: f32,
    #[doc(hidden)] pub exact_w: Option<f32>,
    #[doc(hidden)] pub exact_h: Option<f32>,
    #[doc(hidden)] pub nested: bool,
    #[doc(hidden)] pub sole_child: bool,
    #[doc(hidden)] pub no_anchor: bool,
    #[doc(hidden)] pub anchor: bool,
    #[doc(hidden)] pub anchor_off_top: bool,
    #[doc(hidden)] pub resize_proportion: bool,
    #[doc(hidden)] pub overscroll_x: crate::el::OverscrollBehavior,
    #[doc(hidden)] pub overscroll_y: crate::el::OverscrollBehavior,
    #[doc(hidden)] pub rtl: bool,
    #[doc(hidden)] pub enclosing_growth: EnclosingGrowth<'a>,
    #[doc(hidden)] pub pending_growth_stack: Option<&'a str>,
    #[doc(hidden)] pub has_ride_stop: bool,
}

/// Axis-independent scroll-viewport context propagated through `window_tree` and
/// `windowed_lists`. A horizontal-only `.scroll_x()` wrapper updates `x` while preserving `y`
/// (with `sole_child: false`), so an inner vertical `virtual_rows` still binds to its enclosing
/// vertical `.scroll(..)` / `.scroll_xy()` viewport.
#[derive(Clone, Copy, Default)]
#[doc(hidden)] pub struct AxisScrollCtx<'a> {
    #[doc(hidden)] pub y: Option<ScrollCtx<'a>>,
    #[doc(hidden)] pub x: Option<ScrollCtx<'a>>,
    #[doc(hidden)] pub inherited_instant: bool,
    #[doc(hidden)] pub in_whole_rows: bool,
}

impl<'a> ScrollCtx<'a> {
    #[inline]
    #[doc(hidden)] pub const fn overscroll(self, horizontal: bool) -> crate::el::OverscrollBehavior {
        if horizontal { self.overscroll_x } else { self.overscroll_y }
    }

    #[doc(hidden)] pub fn from_el(path: &'a str, sticky: bool, el: &El, bound_w: f32, bound: f32, flow: crate::el::Flow) -> Self {
        let (exact_w, exact_h) = resize_proportion::exact_size(&el.style);
        let e = el.cold.scroll_edges;
        Self {
            path, sticky, axes: el.cold.scroll_axes, bound_w, bound, exact_w, exact_h,
            nested: false, sole_child: true, no_anchor: e.no_anchor, anchor: e.viewport_anchor(), anchor_off_top: e.anchor_off_top(),
            resize_proportion: e.resize_proportion, overscroll_x: e.overscroll_x,
            overscroll_y: e.overscroll_y, rtl: flow == crate::el::Flow::Rtl,
            enclosing_growth: EnclosingGrowth::Empty, pending_growth_stack: None, has_ride_stop: false,
        }
    }
}

impl<'a> AxisScrollCtx<'a> {
    #[inline]
    #[doc(hidden)] pub fn from_single(scroll: Option<ScrollCtx<'a>>) -> Self {
        match scroll {
            Some(sc) => Self {
                y: sc.axes.y().then_some(sc),
                x: sc.axes.x().then_some(sc),
                inherited_instant: false,
                in_whole_rows: false,
            },
            None => Self::default(),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn el_instant(self, el: &El) -> bool {
        el.flags.has(ElFlags::INSTANT_CHANGES)
            || (self.inherited_instant && !el.cold.animated_changes)
    }

    #[inline]
    #[doc(hidden)] pub fn pending_link<'b>(self, el: &El, path: &'b str) -> Option<GrowthLink<'b>>
    where
        'a: 'b,
    {
        if el.cold.above.is_some() || el.style.display() == Display::None {
            return None;
        }
        let sc = self.y?;
        let ride_bottom = el.cold.rare_get().and_then(|r| r.ride_bottom);
        let row = if el.style.position() != Position::Absolute {
            sc.pending_growth_stack.map(|stack_path| GrowthRowLink {
                stack_path,
                row_path: path,
                virtual_mount: el.flags.has(ElFlags::VIRTUAL_MOUNT),
                is_ride_stop: el.cold.growth.is_none() && ride_bottom != Some(RowBottom::Stretch),
            })
        } else {
            None
        };
        let ride = if sc.has_ride_stop
            && let Some(RowBottom::Move { min_top_bits }) = ride_bottom
        {
            Some(RideBottomLink { path, min_top_bits })
        } else {
            None
        };
        if row.is_none() && ride.is_none() {
            return None;
        }
        Some(GrowthLink { row, ride, prev: sc.enclosing_growth })
    }

    #[inline]
    #[doc(hidden)] pub fn enter_el<'b>(
        self,
        el: &El,
        link: Option<&'b GrowthLink<'b>>,
        el_instant: bool,
    ) -> AxisScrollCtx<'b>
    where
        'a: 'b,
    {
        let y = self.y.map(|sc| {
            if el.cold.above.is_some() {
                ScrollCtx {
                    enclosing_growth: EnclosingGrowth::Empty,
                    pending_growth_stack: None,
                    has_ride_stop: false,
                    ..sc
                }
            } else if let Some(link) = link {
                ScrollCtx {
                    enclosing_growth: EnclosingGrowth::Linked(link),
                    pending_growth_stack: None,
                    has_ride_stop: sc.has_ride_stop || link.row.is_some_and(|r| r.is_ride_stop),
                    ..sc
                }
            } else {
                ScrollCtx {
                    pending_growth_stack: None,
                    ..sc
                }
            }
        });
        AxisScrollCtx {
            y,
            x: self.x,
            inherited_instant: el_instant,
            in_whole_rows: el.cold.above.is_none() && el.cold.scroll.is_none() && self.in_whole_rows,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn effective_axes(self) -> Option<crate::el::ScrollAxes> {
        match (self.x.is_some(), self.y.is_some()) {
            (true, true) => Some(crate::el::ScrollAxes::Both),
            (false, true) => Some(crate::el::ScrollAxes::Y),
            (true, false) => Some(crate::el::ScrollAxes::X),
            (false, false) => None,
        }
    }

    #[doc(hidden)] pub fn resolve_for_window(
        self,
        path: &'a str,
        horizontal: bool,
        viewport: (f32, f32),
        warnings: &mut Option<Vec<String>>,
    ) -> (bool, ScrollCtx<'a>) {
        if let Some(ctx) = if horizontal { self.x } else { self.y } {
            return (true, ctx);
        }
        if horizontal && let Some(ctx) = self.y {
            warn_virtual_once(
                warnings,
                ["wrong-scroll-axis:", path].concat(),
                format!("horizontal virtual list at {path:?} is inside a vertical-only scroll viewport; wrap it in `.scroll_x()` or `.scroll_xy()`"),
            );
            return (true, ctx);
        }
        warn_virtual_once(
            warnings,
            ["missing-scroll:", path].concat(),
            format!("virtual stack at {path:?} is not inside a scroll viewport; wrap it in `.scroll(..)` or set `scrollY = true`"),
        );
        (
            false,
            ScrollCtx {
                path, sticky: false,
                axes: if horizontal { crate::el::ScrollAxes::X } else { crate::el::ScrollAxes::Y },
                bound_w: viewport.0, bound: viewport.1, exact_w: None, exact_h: None,
                nested: false, sole_child: false, no_anchor: true, anchor: false, anchor_off_top: false, resize_proportion: false,
                overscroll_x: crate::el::OverscrollBehavior::Auto, overscroll_y: crate::el::OverscrollBehavior::Auto, rtl: false,
                enclosing_growth: EnclosingGrowth::Empty, pending_growth_stack: None, has_ride_stop: false,
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn step_for_children(
        self, path: &'a str, el: &El, kids: &[El],
        scrolls_y: bool, is_virtual: bool, bound_w: f32, bound: f32, flow: crate::el::Flow,
    ) -> (Self, Option<usize>) {
        let scroll_allows_sole = el.cold.scroll.is_some()
            && el.cold.growth.is_none()
            && scrolls_y
            && !matches!(
                el.style.flex_direction(),
                FlexDirection::ColumnReverse
                    | FlexDirection::Row
                    | FlexDirection::RowReverse
            );
        let sole_idx = scroll_allows_sole.then(|| sole_in_flow_child_index(kids)).flatten();
        let next_instant = self.el_instant(el);
        let is_non_growth_virtual = is_virtual
            && (el.cold.virtual_grid.is_some_and(|g| g.is_active())
                || crate::el::virtual_list::resolve_horizontal(el, self.effective_axes()));
        let el_is_growth_stack = el.cold.growth.is_some() && !next_instant && !is_non_growth_virtual;
        let pending_growth = el_is_growth_stack.then_some(path);
        let blocks_ride_stop = el.cold.scroll.is_some()
            || (el.cold.growth.is_some() && next_instant && !is_non_growth_virtual);
        let inherit_y = |sc: ScrollCtx<'a>| ScrollCtx {
            nested: sc.nested || is_virtual,
            sole_child: false,
            rtl: sc.rtl || flow == crate::el::Flow::Rtl,
            pending_growth_stack: pending_growth,
            has_ride_stop: sc.has_ride_stop && !blocks_ride_stop,
            ..sc
        };
        let inherit_x = |sc: ScrollCtx<'a>| ScrollCtx {
            nested: sc.nested || is_virtual,
            sole_child: false,
            rtl: sc.rtl || flow == crate::el::Flow::Rtl,
            pending_growth_stack: None,
            has_ride_stop: false,
            ..sc
        };
        let next_whole_rows = (self.in_whole_rows && el.cold.above.is_none() && el.cold.scroll.is_none())
            || el.style.whole_rows_column();
        let next = match el.cold.scroll {
            Some(s) => {
                let fresh = ScrollCtx::from_el(path, s.stick_bottom, el, bound_w, bound, flow);
                let fresh_y = ScrollCtx { pending_growth_stack: pending_growth, ..fresh };
                let axes = el.cold.scroll_axes;
                Self {
                    y: if axes.y() { Some(fresh_y) } else { self.y.map(inherit_y) },
                    x: if axes.x() { Some(fresh) } else { self.x.map(inherit_x) },
                    inherited_instant: next_instant,
                    in_whole_rows: next_whole_rows,
                }
            }
            None => Self {
                y: self.y.map(inherit_y),
                x: self.x.map(inherit_x),
                inherited_instant: next_instant,
                in_whole_rows: next_whole_rows,
            },
        };
        (next, sole_idx)
    }

    #[inline]
    #[doc(hidden)] pub fn for_child(self, is_sole_in_flow: bool) -> Self {
        Self {
            y: self.y.map(|sc| ScrollCtx { sole_child: sc.sole_child && is_sole_in_flow, ..sc }),
            x: self.x.map(|sc| ScrollCtx { sole_child: sc.sole_child && is_sole_in_flow, ..sc }),
            inherited_instant: self.inherited_instant,
            in_whole_rows: self.in_whole_rows,
        }
    }
}

/// Returns `Some(idx)` when `children[idx]` is the unique in-flow child (neither `Display::None`
/// nor `Position::Absolute`), or `None` when zero or multiple in-flow siblings exist.
#[inline]
fn sole_in_flow_child_index(children: &[El]) -> Option<usize> {
    let mut found = None;
    for (i, c) in children.iter().enumerate() {
        if c.style.display() != Display::None && c.style.position() != Position::Absolute {
            if found.is_some() { return None; }
            found = Some(i);
        }
    }
    found
}

#[doc(hidden)] pub struct OwnedScrollCtx {
    path: String, sticky: bool, axes: crate::el::ScrollAxes, bound_w: f32, bound: f32,
    exact_w: Option<f32>, exact_h: Option<f32>, nested: bool, sole_child: bool, no_anchor: bool, anchor: bool, anchor_off_top: bool, resize_proportion: bool,
    overscroll_x: crate::el::OverscrollBehavior, overscroll_y: crate::el::OverscrollBehavior, rtl: bool,
    enclosing_growth: Vec<OwnedGrowthLink>, pending_growth_stack: Option<String>, has_ride_stop: bool,
}

impl OwnedScrollCtx {
    #[doc(hidden)] pub fn from_ctx(c: ScrollCtx<'_>) -> Self {
        Self {
            path: c.path.to_owned(), sticky: c.sticky, axes: c.axes, bound_w: c.bound_w, bound: c.bound,
            exact_w: c.exact_w, exact_h: c.exact_h, nested: c.nested, sole_child: c.sole_child,
            no_anchor: c.no_anchor, anchor: c.anchor, anchor_off_top: c.anchor_off_top, resize_proportion: c.resize_proportion,
            overscroll_x: c.overscroll_x, overscroll_y: c.overscroll_y, rtl: c.rtl,
            enclosing_growth: c.enclosing_growth.to_owned_vec(),
            pending_growth_stack: c.pending_growth_stack.map(str::to_owned),
            has_ride_stop: c.has_ride_stop,
        }
    }
    #[doc(hidden)] pub fn as_ref(&self) -> ScrollCtx<'_> {
        ScrollCtx {
            path: self.path.as_str(), sticky: self.sticky, axes: self.axes, bound_w: self.bound_w, bound: self.bound,
            exact_w: self.exact_w, exact_h: self.exact_h, nested: self.nested, sole_child: self.sole_child,
            no_anchor: self.no_anchor, anchor: self.anchor, anchor_off_top: self.anchor_off_top, resize_proportion: self.resize_proportion,
            overscroll_x: self.overscroll_x, overscroll_y: self.overscroll_y, rtl: self.rtl,
            enclosing_growth: if self.enclosing_growth.is_empty() {
                EnclosingGrowth::Empty
            } else {
                EnclosingGrowth::Slice(&self.enclosing_growth)
            },
            pending_growth_stack: self.pending_growth_stack.as_deref(),
            has_ride_stop: self.has_ride_stop,
        }
    }
}

#[derive(Default)]
#[doc(hidden)] pub struct OwnedAxisScrollCtx {
    y: Option<OwnedScrollCtx>,
    x: Option<OwnedScrollCtx>,
    inherited_instant: bool,
    in_whole_rows: bool,
}

impl OwnedAxisScrollCtx {
    #[doc(hidden)] pub fn from_ctx(c: AxisScrollCtx<'_>) -> Self {
        Self {
            y: c.y.map(OwnedScrollCtx::from_ctx),
            x: c.x.map(OwnedScrollCtx::from_ctx),
            inherited_instant: c.inherited_instant,
            in_whole_rows: c.in_whole_rows,
        }
    }
    #[doc(hidden)] pub fn as_ref(&self) -> AxisScrollCtx<'_> {
        AxisScrollCtx {
            y: self.y.as_ref().map(OwnedScrollCtx::as_ref),
            x: self.x.as_ref().map(OwnedScrollCtx::as_ref),
            inherited_instant: self.inherited_instant,
            in_whole_rows: self.in_whole_rows,
        }
    }
}

/// Pre-layout horizontal scroll/clip viewport snapshot resolved for a 2D `virtual_grid`.
#[derive(Clone, Copy)]
pub(super) struct GridXPre<'a> {
    pub ext_path: Option<&'a str>,
    pub meas_w: f32,
    pub prev_sx_hidden: bool,
    pub prev_sx: Option<usize>,
    pub raw_x: f64,
    pub ok: bool,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_grid_x_prelayout<'a>(
    m: &Measurement<'_>,
    el: &El,
    is_grid: bool,
    horizontal: bool,
    has_scroll: bool,
    is_rtl: bool,
    scroll_ctx: ScrollCtx<'a>,
    scroll_x_ctx: Option<ScrollCtx<'a>>,
    relayout: bool,
) -> GridXPre<'a> {
    let disabled = GridXPre {
        ext_path: None,
        meas_w: 0.0,
        prev_sx_hidden: false,
        prev_sx: None,
        raw_x: 0.0,
        ok: false,
    };
    if !is_grid
        || horizontal
        || !has_scroll
        || is_rtl
        || !crate::el::virtual_list::grid_col_window_style_ok(&el.style)
    {
        return disabled;
    }
    // Use `.scroll_xy()` directly (`sx.path == scroll_ctx.path`) or an inner `.scroll_x()`
    // nested inside an outer `.scroll(..)` (`sx.path.len() > scroll_ctx.path.len()`). When an
    // outer `.scroll_x()` wraps an inner vertical `.scroll(..)`, bind to `scroll_ctx` so the
    // inner viewport's X clip governs `col_range` without coupling `VirtualWindowCertificate`
    // or `LayoutBoundary` to an ancestor scrollport.
    let chosen = match scroll_x_ctx {
        Some(sx) if sx.path == scroll_ctx.path || sx.path.len() > scroll_ctx.path.len() => sx,
        _ => scroll_ctx,
    };
    if chosen.rtl {
        return disabled;
    }
    let prev_sx = m.committed_node(chosen.path);
    let prev_sx_hidden = prev_sx.is_some_and(|i| m.tree.node(i).hidden());
    let first_w = if chosen.bound_w.is_finite() { chosen.bound_w } else { m.viewport.0 };
    let meas_w = match prev_sx {
        Some(i) if !m.tree.node(i).hidden() => {
            let mg = m.prev_geom(m.layout);
            let (old, root_old) = (mg.w(m.tree.node(i)), m.tree.root_slot().map(|r| mg.w(m.tree.node(r))));
            if relayout && root_old == Some(old) { first_w } else { old }
        }
        _ => first_w,
    };
    let raw_x = if chosen.axes.x() {
        m.tree.path_ids
            .get(chosen.path)
            .and_then(|id| m.scrolls.get(id))
            .map_or(0.0, |s| s.x.offset)
    } else {
        0.0
    };
    GridXPre {
        ext_path: (chosen.path != scroll_ctx.path).then_some(chosen.path),
        meas_w,
        prev_sx_hidden,
        prev_sx,
        raw_x,
        ok: true,
    }
}

/// Updates a 2D `virtual_grid`'s measured horizontal viewport width and left offset inside its
/// horizontal scroll/clip viewport `sxi`, returning `true` when layout uncovered columns or
/// changed horizontal geometry past the overscan edge.
pub(super) fn update_grid_x_measured(
    tree: &super::types::TreeState,
    geom: super::types::NodeGeom<'_>,
    ci: usize,
    sxi: usize,
    scrolls: &HashMap<NodeId, ScrollState>,
    v: &mut crate::el::virtual_list::VirtualList,
) -> bool {
    let sn = tree.node(sxi);
    if sn.hidden() {
        return false;
    }
    let (prev_vp_w, prev_left) = (v.grid_viewport_w, v.grid_left);
    let new_vp_w = geom.w(sn);
    let new_left = f64::from(geom.target_tree(tree, ci)[0] - geom.target_tree(tree, sxi)[0]).max(0.0);
    v.grid_viewport_w = new_vp_w;
    v.grid_left = new_left;
    let raw_x = if sn.scroll_axes.x() {
        scrolls.get(&sn.id).map_or(0.0, |s| s.x.offset)
    } else {
        0.0
    };
    let local_x = raw_x - new_left;
    v.col_window_uncovered(local_x, new_vp_w)
        || (((new_vp_w - prev_vp_w).abs() > 1e-3 || (new_left - prev_left).abs() > 1e-3)
            && v.needs_col_window(local_x, new_vp_w))
}

#[doc(hidden)] pub fn exact_need_for_virtual(
    v: &crate::el::virtual_list::VirtualList,
    list_path: &str,
    scroll_path: &str,
    tx: &Tx,
    requests: &scroll::requests::Requests,
) -> crate::el::virtual_list::ExactNeed {
    use crate::el::virtual_list::{ExactNeed, VirtualList};
    let matches_any = |k: &str| VirtualList::path_matches_selector(scroll_path, k) || VirtualList::path_matches_selector(list_path, k);
    let mut need = ExactNeed::None;
    for r in requests.reveals() {
        if r.viewport == scroll_path {
            if r.at_end { return ExactNeed::All; }
            if let Some(row) = v.resolve_selector_row(list_path, &r.key) {
                need = need.merge(ExactNeed::PrefixThrough(row));
            }
        }
    }
    let Some(cold) = tx.cold().filter(|c| c.scrolls()) else { return need };
    if cold.scroll_bottom.iter().any(|(k, _)| matches_any(k))
        || cold.scroll_pages.iter().any(|(k, ..)| matches_any(k))
    {
        return ExactNeed::All;
    }
    for r in &cold.scroll_to {
        if element_path::in_scope(list_path, r.scope.as_deref())
            && let Some(row) = v.resolve_selector_row(list_path, &r.key)
        {
            need = need.merge(ExactNeed::PrefixThrough(row));
        }
    }
    for r in &cold.scroll_offsets {
        if r.anchor != ScrollKeyAnchor::None {
            if let Some(row) = v.resolve_selector_row(list_path, &r.key) {
                need = need.merge(ExactNeed::PrefixThrough(row));
            }
        } else if (if v.horizontal { r.x.is_some() } else { r.y.is_some() }) && matches_any(&r.key) {
            return ExactNeed::All;
        }
    }
    for (k, [vx, vy], _) in &cold.scroll_flings {
        let vel = if v.horizontal { *vx } else { *vy };
        if vel.is_finite() && vel != 0.0 && matches_any(k) {
            return ExactNeed::All;
        }
    }
    need
}

#[doc(hidden)] pub type WindowedList<'e> = (String, &'e El, OwnedAxisScrollCtx, f32, Option<String>, crate::el::Flow);

#[doc(hidden)] pub fn windowed_lists<'e>(el: &'e El, path: &str, scroll: AxisScrollCtx<'_>, bounds_xy: (f32, f32), group: Option<&str>, parent_flow: crate::el::Flow, out: &mut Vec<WindowedList<'e>>) -> bool {
    if !el.flags.has(ElFlags::HAS_VIRTUAL) {
        return true;
    }
    let (flow, _) = crate::el::step_direction(parent_flow, crate::el::DirEvent::of(el));
    let el_instant = scroll.el_instant(el);
    let growth_link = scroll.pending_link(el, path);
    let scroll = scroll.enter_el(el, growth_link.as_ref(), el_instant);
    let kids: &[El] = match el.memo_children() {
        Some(m) if el.children.is_empty() && !el.flags.has(ElFlags::MEMO_EXTENDED) => &m.children,
        Some(_) => return false,
        None => &el.children,
    };
    let bound_w = crate::el::virtual_list::width_bound(&el.style, bounds_xy.0);
    let bound = crate::el::virtual_list::height_bound(&el.style, bounds_xy.1);
    if el.cold.virtual_items.is_some() {
        return false;
    }
    let is_virtual = el.cold.virtual_estimate.is_some();
    let child_group = if el.flags.has(ElFlags::SELECTION_GROUP) { Some(path) } else { group };
    if is_virtual {
        if el.cold.virtual_rows.is_none() {
            return false;
        }
        out.push((path.to_owned(), el, OwnedAxisScrollCtx::from_ctx(scroll), bound_w, child_group.map(str::to_owned), flow));
    }
    let scrolls_y = el.cold.scroll.is_some() && el.cold.scroll_axes.y();
    let scrolls_x = el.cold.scroll.is_some() && el.cold.scroll_axes.x();
    let bounds_x = crate::el::virtual_list::child_bounds_x(&el.style, scrolls_x, bound_w, kids);
    let bounds = crate::el::virtual_list::child_bounds(&el.style, scrolls_y, bound, kids);
    let (scroll, sole_in_flow_idx) = scroll.step_for_children(path, el, kids, scrolls_y, is_virtual, bound_w, bound, flow);
    kids.iter().enumerate().filter(|(_, c)| c.flags.has(ElFlags::HAS_VIRTUAL)).all(|(i, child)| {
        let child_scroll = scroll.for_child(sole_in_flow_idx == Some(i));
        windowed_lists(child, &node_path(path, child.key.as_deref(), i), child_scroll, (bounds_x.of(child), bounds.of(child)), child_group, flow, out)
    })
}

#[doc(hidden)] pub fn warn_virtual_once(key_warnings: &mut Option<Vec<String>>, site: String, message: String) {
    match key_warnings.as_mut() {
        Some(out) => {
            if !out.contains(&message) {
                out.push(message);
            }
        }
        None => {
            rune_core::tls::thread_local! {
                static WARNED: std::cell::RefCell<HashSet<String>> = Default::default();
            }
            if WARNED.with_borrow_mut(|warned| warned.insert(site)) {
                eprintln!("rune: {message}");
            }
        }
    }
}

#[doc(hidden)] pub struct HintedIter<I> {
    #[doc(hidden)] pub iter: I,
    #[doc(hidden)] pub remaining: usize,
}

impl<I: Iterator> Iterator for HintedIter<I> {
    type Item = I::Item;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let item = self.iter.next()?;
        self.remaining = self.remaining.saturating_sub(1);
        Some(item)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}
