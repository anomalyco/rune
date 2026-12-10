//! Composable docking layer built on [`SplitPane`] and Rune's cross-window payload drag primitives.
//!
//! Exposes both the headless primitives re-exported from [`rune_headless::dock`], a standalone
//! `Kit`-styled drop-zone overlay ([`DockDropPreview`]), and a thin [`Dock`] container composing
//! nested [`SplitPane`]s and payload hover/drop while leaving pane chrome to the caller's leaf
//! closure.
//!
//! During payload drags, [`Dock`] calls [`Tx::live_only`] when the hovered drop zone is unchanged
//! and [`Tx::local_only`] when only the local window's hover preview changes (avoiding shared-state
//! bumps in multi-window apps), while leaving terminal `Leave` unrestricted on drop/end.

use std::any::{Any, TypeId};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use rune::{
    AcceptsPayloadHandler, Color, DragPayload, El, PayloadDropHandler, PayloadHover,
    PayloadHoverHandler, PointerEvent, StateAccess, StateRef, Transition, Tx, el,
};

pub use rune_headless::dock::{
    DEFAULT_EDGE_FRACTION, DEFAULT_LEAF_SPLIT_RATIO, DEFAULT_MAX_RATIO, DEFAULT_MIN_RATIO,
    DEFAULT_OUTER_EDGE_FRACTION, DEFAULT_SPLIT_RATIO, DockAxis, DockBranch, DockDropTarget,
    DockEdge, DockLayout, DockNode, DockOutcome, DockPath, DockZoneConfig, clamp_dock_ratio,
    hit_test_leaf, hit_test_outer_edge, preview_rect, resolve_drop_target,
};

use crate::Kit;
use crate::shell::{MinApplies, SplitAxis, SplitPane};

#[cfg(test)]
#[path = "dock_tests.rs"]
mod tests;

const DEFAULT_PREVIEW_FILL_ALPHA: f32 = 0.14;
const DEFAULT_PREVIEW_BORDER_WIDTH: f32 = 2.0;
const DEFAULT_PREVIEW_INSET: f32 = 4.0;
const DEFAULT_DOCK_KEY: &str = "dock";
const DEFAULT_PREVIEW_KEY: &str = "dock-drop-preview";
const KEPT_DOCKS: usize = 64;

impl From<DockAxis> for SplitAxis {
    #[inline]
    fn from(axis: DockAxis) -> Self {
        match axis { DockAxis::Horizontal => Self::Horizontal, DockAxis::Vertical => Self::Vertical }
    }
}

impl From<SplitAxis> for DockAxis {
    #[inline]
    fn from(axis: SplitAxis) -> Self {
        match axis { SplitAxis::Horizontal => Self::Horizontal, SplitAxis::Vertical => Self::Vertical }
    }
}

fn sanitize_nonneg(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value.max(0.0) } else { fallback }
}

/// Standalone `Kit`-styled drop-zone preview overlay for a [`DockEdge`].
///
/// Mount inside any pane or workspace wrapper after its content child. Uses physical edge pinning
/// and fractional sizing so it paints accurately on the first frame without RTL inversion, and
/// takes no ordinary pointer hits (`a11y_hidden`).
pub struct DockDropPreview {
    edge: DockEdge,
    fraction: f32,
    inset: f32,
    fill: Option<Color>,
    border_color: Option<Color>,
    border_width: f32,
    radius: Option<f32>,
    key: Option<String>,
}

impl DockDropPreview {
    /// Creates a drop-zone preview overlay highlighting `edge`.
    pub fn new(edge: DockEdge) -> Self {
        Self {
            edge,
            fraction: DEFAULT_LEAF_SPLIT_RATIO,
            inset: DEFAULT_PREVIEW_INSET,
            fill: None,
            border_color: None,
            border_width: DEFAULT_PREVIEW_BORDER_WIDTH,
            radius: None,
            key: None,
        }
    }
    /// Sets the element key of the overlay wrapper (default `"dock-drop-preview"`).
    pub fn key(mut self, key: impl Into<String>) -> Self { self.key = Some(key.into()); self }
    /// Sets the fractional width (`Left`/`Right`) or height (`Top`/`Bottom`) covered (`0.0..=1.0`).
    pub fn fraction(mut self, fraction: f32) -> Self { self.fraction = clamp_dock_ratio(fraction, 0.0, 1.0); self }
    /// Sets the inner padding inset in logical points around the highlight box (default `4.0`).
    pub fn inset(mut self, points: f32) -> Self { self.inset = sanitize_nonneg(points, DEFAULT_PREVIEW_INSET); self }
    /// Overrides the translucent fill colour (default `kit.c.bg_accent.alpha(0.14)`).
    pub fn fill(mut self, color: Color) -> Self { self.fill = Some(color); self }
    /// Overrides the border colour (default `kit.c.border_focus`).
    pub fn border_color(mut self, color: Color) -> Self { self.border_color = Some(color); self }
    /// Overrides the border thickness in logical points (default `2.0`).
    pub fn border_width(mut self, points: f32) -> Self {
        self.border_width = sanitize_nonneg(points, DEFAULT_PREVIEW_BORDER_WIDTH);
        self
    }
    /// Overrides the corner radius in logical points (default `kit.radius.md`).
    pub fn radius(mut self, points: f32) -> Self { self.radius = Some(sanitize_nonneg(points, 0.0)); self }

    /// Builds the non-hit-tested preview overlay element using semantic tokens from `k`.
    pub fn build(self, k: &Kit) -> El {
        let key = self.key.unwrap_or_else(|| DEFAULT_PREVIEW_KEY.to_owned());
        let fill = self.fill.unwrap_or_else(|| k.c.bg_accent.alpha(DEFAULT_PREVIEW_FILL_ALPHA));
        let border_color = self.border_color.unwrap_or(k.c.border_focus);
        let radius = self.radius.unwrap_or(k.radius.md);
        let frac = self.fraction;

        let slot = match self.edge {
            DockEdge::Left => el().pin(Some(0.0), Some(0.0), None, Some(0.0)).w_frac(frac),
            DockEdge::Right => el().pin(None, Some(0.0), Some(0.0), Some(0.0)).w_frac(frac),
            DockEdge::Top => el().pin(Some(0.0), Some(0.0), Some(0.0), None).h_frac(frac),
            DockEdge::Bottom => el().pin(Some(0.0), None, Some(0.0), Some(0.0)).h_frac(frac),
            DockEdge::Center => el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)),
        };

        let mut highlight = el()
            .key([key.as_str(), "-fill"].concat())
            .w_full()
            .h_full()
            .fill(fill)
            .radius(radius)
            .a11y_hidden()
            .transition(Transition::none());
        if self.border_width > 0.0 {
            highlight = highlight.border(self.border_width, border_color);
        }
        slot.key(key).padding(self.inset).a11y_hidden().transition(Transition::none()).child(highlight)
    }
}

struct DockRuntime<Id> {
    hovered: RefCell<Option<DockDropTarget<Id>>>,
    leaf_rects: RefCell<Vec<(Id, [f32; 4])>>,
}

impl<Id: PartialEq> DockRuntime<Id> {
    fn new() -> Self {
        Self { hovered: RefCell::new(None), leaf_rects: RefCell::new(Vec::new()) }
    }
    fn record_leaf(&self, id: Id, rect: [f32; 4]) {
        let mut rects = self.leaf_rects.borrow_mut();
        if let Some((_, slot)) = rects.iter_mut().find(|(existing, _)| existing == &id) {
            *slot = rect;
        } else {
            rects.push((id, rect));
        }
    }
    fn prune_for_layout(&self, layout: &DockLayout<Id>) {
        self.leaf_rects.borrow_mut().retain(|(id, _)| {
            if let Some(max_id) = layout.maximized() { id == max_id && layout.contains(id) } else { layout.contains(id) }
        });
        let mut hovered = self.hovered.borrow_mut();
        let stale = match hovered.as_ref() {
            Some(DockDropTarget::Empty) => !layout.is_empty(),
            Some(DockDropTarget::Leaf { pane, .. }) => {
                !layout.contains(pane) || layout.maximized().is_some_and(|m| m != pane)
            }
            Some(DockDropTarget::Outer(_)) => layout.is_empty(),
            None => false,
        };
        if stale { *hovered = None; }
    }
}

/// One map per dock id type: the runtime slot is keyed by `DockMap<Id>`'s type, so a lookup
/// borrows `key` as `&str` with no owned `(String, TypeId)` key and no `dyn Any` downcast.
struct DockMap<Id>(HashMap<String, Rc<DockRuntime<Id>>>);

impl<Id> Default for DockMap<Id> {
    fn default() -> Self {
        Self(HashMap::new())
    }
}

fn kept_runtime<Id: PartialEq + 'static>(key: &str) -> Rc<DockRuntime<Id>> {
    if rune::current_runtime_id() == 0 {
        return Rc::new(DockRuntime::new());
    }
    let slot = rune::runtime_slot(DockMap::<Id>::default, None);
    let mut guard = slot.borrow_mut();
    let map = &mut guard.0;
    // Every build looks its dock up: a hit borrows `key` and never allocates one.
    if let Some(hit) = map.get(key) {
        return Rc::clone(hit);
    }
    if map.len() >= KEPT_DOCKS {
        map.retain(|_, v| Rc::strong_count(v) > 1);
        if map.len() >= KEPT_DOCKS {
            map.clear();
        }
    }
    let created = Rc::new(DockRuntime::new());
    map.insert(key.to_owned(), Rc::clone(&created));
    created
}

fn resolve_pointer_target<Id: Clone + PartialEq>(
    layout: &DockLayout<Id>,
    rt: &DockRuntime<Id>,
    pt: PointerEvent,
    zones: DockZoneConfig,
) -> Option<DockDropTarget<Id>> {
    if layout.is_empty() {
        let inside = pt.w > 0.0 && pt.h > 0.0 && pt.x >= 0.0 && pt.y >= 0.0 && pt.x <= pt.w && pt.y <= pt.h;
        return inside.then_some(DockDropTarget::Empty);
    }
    if let Some(edge) = hit_test_outer_edge(pt.x, pt.y, pt.w, pt.h, zones.outer_edge_band) {
        return Some(DockDropTarget::Outer(edge));
    }
    let frac = zones.effective_edge_fraction();
    for (id, [lx, ly, lw, lh]) in rt.leaf_rects.borrow().iter() {
        if let Some(edge) = hit_test_leaf(pt.window_x - lx, pt.window_y - ly, *lw, *lh, frac) {
            return Some(DockDropTarget::Leaf { pane: id.clone(), edge });
        }
    }
    resolve_drop_target(layout, [0.0, 0.0, pt.w, pt.h], [pt.x, pt.y], zones)
}

#[derive(Clone, Copy, Default)]
struct SplitStyle {
    min_pane_size: f32,
    min_applies: MinApplies,
    divider_width: Option<f32>,
    handle_size: Option<f32>,
    divider_color: Option<Color>,
    active_divider_color: Option<Color>,
    tab_stop: bool,
    step: Option<[f32; 2]>,
}

#[derive(Clone, Copy)]
struct PreviewStyle {
    inset: f32,
    fill: Option<Color>,
    border_color: Option<Color>,
    border_width: f32,
    radius: Option<f32>,
}

impl Default for PreviewStyle {
    fn default() -> Self {
        Self {
            inset: DEFAULT_PREVIEW_INSET,
            fill: None,
            border_color: None,
            border_width: DEFAULT_PREVIEW_BORDER_WIDTH,
            radius: None,
        }
    }
}

type SplitBinder = Rc<dyn Fn(SplitPane, DockPath) -> SplitPane>;
type HoverCallback<Id> = Rc<dyn Fn(StateAccess<'_>, Option<DockDropTarget<Id>>, &mut Tx)>;
type DropCallback<Id> = Rc<dyn Fn(StateAccess<'_>, &DragPayload, DockDropTarget<Id>, &mut Tx)>;
type SourceIdFn<Id> = Rc<dyn Fn(&DragPayload) -> Option<Id>>;
type PaneBuilder<'a, Id> = Box<dyn Fn(&Id) -> El + 'a>;
type PaneKeyFn<'a, Id> = Box<dyn Fn(&Id) -> String + 'a>;
type PreviewBuilder<'a, Id> = Box<dyn Fn(&DockDropTarget<Id>, &Kit) -> El + 'a>;

/// Thin docking container composing nested [`SplitPane`]s and Rune payload drag/drop.
///
/// The app owns [`DockLayout<Id>`] and supplies leaf content/chrome via the closure passed to
/// [`Dock::new`]. Maximized panes fill the workspace without losing the underlying split tree.
pub struct Dock<'a, Id> {
    layout: &'a DockLayout<Id>,
    pane: PaneBuilder<'a, Id>,
    pane_key: Option<PaneKeyFn<'a, Id>>,
    empty: Option<El>,
    key: Option<String>,
    zones: DockZoneConfig,
    split: SplitStyle,
    preview: PreviewStyle,
    preview_with: Option<PreviewBuilder<'a, Id>>,
    explicit_hover: Option<Option<&'a DockDropTarget<Id>>>,
    bind_ratio: Option<SplitBinder>,
    bind_double: Option<SplitBinder>,
    accepts: Option<AcceptsPayloadHandler>,
    required_type: Option<TypeId>,
    on_hover: Option<HoverCallback<Id>>,
    on_drop: Option<DropCallback<Id>>,
    source_id: Option<SourceIdFn<Id>>,
}

impl<'a, Id: Clone + PartialEq + 'static> Dock<'a, Id> {
    /// Creates a docking container rendering `layout` with `pane` building each visible leaf.
    pub fn new(layout: &'a DockLayout<Id>, pane: impl Fn(&Id) -> El + 'a) -> Self {
        Self {
            layout,
            pane: Box::new(pane),
            pane_key: None,
            empty: None,
            key: None,
            zones: DockZoneConfig::default(),
            split: SplitStyle::default(),
            preview: PreviewStyle::default(),
            preview_with: None,
            explicit_hover: None,
            bind_ratio: None,
            bind_double: None,
            accepts: None,
            required_type: None,
            on_hover: None,
            on_drop: None,
            source_id: None,
        }
    }
    /// Sets the dock container's key (default `"dock"`). Give sibling docks unique keys.
    pub fn key(mut self, key: impl Into<String>) -> Self { self.key = Some(key.into()); self }
    /// Supplies a stable element key per pane `Id` so identity follows panes across moves.
    pub fn pane_key(mut self, f: impl Fn(&Id) -> String + 'a) -> Self { self.pane_key = Some(Box::new(f)); self }
    /// Sets a placeholder element rendered when `layout.is_empty()` is `true`.
    pub fn empty(mut self, content: El) -> Self { self.empty = Some(content); self }
    /// Replaces the [`DockZoneConfig`] governing drop-zone hit-testing and preview ratios.
    pub fn zones(mut self, config: DockZoneConfig) -> Self { self.zones = config; self }
    /// Sets the normalized leaf edge-zone thickness (`0.0..=0.5`, default `0.25`).
    pub fn edge_fraction(mut self, fraction: f32) -> Self { self.zones = self.zones.edge_fraction(fraction); self }
    /// Enables opt-in workspace outer-edge docking along a `points`-wide perimeter band.
    pub fn outer_edge_band(mut self, points: f32) -> Self { self.zones = self.zones.outer_edge_band(points); self }
    /// Sets the preview fraction for workspace outer-edge drop overlays (default `0.25`).
    pub fn outer_edge_fraction(mut self, fraction: f32) -> Self {
        self.zones = self.zones.outer_edge_fraction(fraction);
        self
    }
    /// Sets the preview fraction for per-leaf edge drop overlays (default `0.5`).
    pub fn leaf_split_ratio(mut self, ratio: f32) -> Self { self.zones = self.zones.leaf_split_ratio(ratio); self }
    /// Enables or disables the center drop zone on leaves (default `true`).
    pub fn allow_center(mut self, allow: bool) -> Self { self.zones = self.zones.allow_center(allow); self }
    /// Minimum size in logical points for each side of every [`SplitPane`] (default `0.0`).
    pub fn min_pane_size(mut self, points: f32) -> Self { self.split.min_pane_size = sanitize_nonneg(points, 0.0); self }
    /// Controls where [`Self::min_pane_size`] is enforced on nested [`SplitPane`]s.
    pub fn min_applies(mut self, applies: MinApplies) -> Self { self.split.min_applies = applies; self }
    /// Visible divider thickness forwarded to nested [`SplitPane`]s.
    pub fn divider_width(mut self, points: f32) -> Self { self.split.divider_width = Some(points); self }
    /// Grab-handle hit thickness forwarded to nested [`SplitPane`]s.
    pub fn handle_size(mut self, points: f32) -> Self { self.split.handle_size = Some(points); self }
    /// Resting divider line colour forwarded to nested [`SplitPane`]s.
    pub fn divider_color(mut self, color: Color) -> Self { self.split.divider_color = Some(color); self }
    /// Dragged divider line colour forwarded to nested [`SplitPane`]s.
    pub fn active_divider_color(mut self, color: Color) -> Self { self.split.active_divider_color = Some(color); self }
    /// Makes nested [`SplitPane`] divider handles keyboard Tab stops (default `false`).
    pub fn tab_stop(mut self, on: bool) -> Self { self.split.tab_stop = on; self }
    /// Keyboard step sizes `(fine, coarse)` forwarded to nested [`SplitPane`]s.
    pub fn step(mut self, fine: f32, coarse: f32) -> Self { self.split.step = Some([fine, coarse]); self }
    /// Sets the inset padding around the default [`DockDropPreview`] overlay (default `4.0`).
    pub fn preview_inset(mut self, points: f32) -> Self {
        self.preview.inset = sanitize_nonneg(points, DEFAULT_PREVIEW_INSET);
        self
    }
    /// Overrides the fill colour of the default [`DockDropPreview`] overlay.
    pub fn preview_fill(mut self, color: Color) -> Self { self.preview.fill = Some(color); self }
    /// Overrides the border width and colour of the default [`DockDropPreview`] overlay.
    pub fn preview_border(mut self, width: f32, color: Color) -> Self {
        self.preview.border_width = sanitize_nonneg(width, DEFAULT_PREVIEW_BORDER_WIDTH);
        self.preview.border_color = Some(color);
        self
    }
    /// Overrides the corner radius of the default [`DockDropPreview`] overlay.
    pub fn preview_radius(mut self, points: f32) -> Self { self.preview.radius = Some(sanitize_nonneg(points, 0.0)); self }
    /// Supplies a custom drop-zone preview overlay element for `target`.
    pub fn preview_with(mut self, f: impl Fn(&DockDropTarget<Id>, &Kit) -> El + 'a) -> Self {
        self.preview_with = Some(Box::new(f));
        self
    }
    /// Supplies an app-owned (or forced) hovered drop target for rendering the preview overlay.
    /// When omitted, [`Dock`] tracks the active hover target locally per window automatically.
    pub fn hovered(mut self, target: Option<&'a DockDropTarget<Id>>) -> Self {
        self.explicit_hover = Some(target);
        self
    }
    /// Called when a nested [`SplitPane`] divider ratio changes.
    pub fn on_ratio_change<S: 'static>(self, f: impl Fn(&mut S, DockPath, f32) + 'static) -> Self {
        self.on_ratio_change_tx(move |s: &mut S, path, ratio, _| f(s, path, ratio))
    }
    /// [`Self::on_ratio_change`] with access to the commit transaction [`Tx`].
    pub fn on_ratio_change_tx<S: 'static>(mut self, f: impl Fn(&mut S, DockPath, f32, &mut Tx) + 'static) -> Self {
        let f = Rc::new(f);
        self.bind_ratio = Some(Rc::new(move |split: SplitPane, path: DockPath| {
            let f = Rc::clone(&f);
            split.on_change_tx(move |s: &mut S, ratio, tx| f(s, path.clone(), ratio, tx))
        }));
        self
    }
    /// Called when a nested [`SplitPane`] divider handle is double-clicked (or activated by key).
    pub fn on_divider_double_press<S: 'static>(self, f: impl Fn(&mut S, DockPath) + 'static) -> Self {
        self.on_divider_double_press_tx(move |s: &mut S, path, _| f(s, path))
    }
    /// [`Self::on_divider_double_press`] with access to the commit transaction [`Tx`].
    pub fn on_divider_double_press_tx<S: 'static>(mut self, f: impl Fn(&mut S, DockPath, &mut Tx) + 'static) -> Self {
        let f = Rc::new(f);
        self.bind_double = Some(Rc::new(move |split: SplitPane, path: DockPath| {
            let f = Rc::clone(&f);
            split.on_double_press_tx(move |s: &mut S, tx| f(s, path.clone(), tx))
        }));
        self
    }
    /// Restricts which in-app [`DragPayload`]s this dock accepts (combined with `on_drop`'s type).
    pub fn accepts_payload<S: 'static>(mut self, f: impl Fn(&S, &DragPayload) -> bool + 'static) -> Self {
        self.accepts = Some(AcceptsPayloadHandler::new(f));
        self
    }
    /// Observes changes to the hovered [`DockDropTarget`]. Unchanged hover moves call
    /// [`Tx::live_only`] without calling `f`; active transitions call [`Tx::local_only`] first.
    pub fn on_hover<S: 'static>(mut self, f: impl Fn(&mut S, Option<DockDropTarget<Id>>, &mut Tx) + 'static) -> Self {
        self.on_hover = Some(Rc::new(move |state: StateAccess<'_>, target, tx| {
            if let Some(s) = state.cast::<S>() { f(s, target, tx); }
        }));
        self
    }
    /// Accepts typed in-app payloads `P` dropped onto this dock, delivering the resolved
    /// [`DockDropTarget`]. Automatically tracks hover previews locally per window.
    pub fn on_drop<S: 'static, P: Any + Send + Sync + 'static>(
        mut self,
        f: impl Fn(&mut S, &P, DockDropTarget<Id>, &mut Tx) + 'static,
    ) -> Self {
        self.required_type = Some(TypeId::of::<P>());
        self.source_id = None;
        self.on_drop = Some(Rc::new(move |state: StateAccess<'_>, payload, target, tx| {
            if let (Some(s), Some(typed)) = (state.cast::<S>(), payload.downcast_ref::<P>()) {
                f(s, typed, target, tx);
            }
        }));
        self
    }
    /// Like [`Self::on_drop`], using `source` to identify the dragged pane `Id` so no-op
    /// self-drops suppress both the hover preview overlay and the drop callback.
    pub fn on_drop_with_source<S: 'static, P: Any + Send + Sync + 'static>(
        mut self,
        source: impl Fn(&P) -> Option<Id> + 'static,
        f: impl Fn(&mut S, &P, DockDropTarget<Id>, &mut Tx) + 'static,
    ) -> Self {
        self.required_type = Some(TypeId::of::<P>());
        self.source_id = Some(Rc::new(move |p: &DragPayload| p.downcast_ref::<P>().and_then(&source)));
        self.on_drop = Some(Rc::new(move |state: StateAccess<'_>, payload, target, tx| {
            if let (Some(s), Some(typed)) = (state.cast::<S>(), payload.downcast_ref::<P>()) {
                f(s, typed, target, tx);
            }
        }));
        self
    }
    /// Convenience when the dragged payload IS the pane `Id`; suppresses no-op self-drops.
    pub fn on_pane_drop<S: 'static>(
        self,
        f: impl Fn(&mut S, &Id, DockDropTarget<Id>, &mut Tx) + 'static,
    ) -> Self
    where
        Id: Send + Sync + 'static,
    {
        self.on_drop_with_source(|id: &Id| Some(id.clone()), f)
    }

    fn build_preview(&self, target: &DockDropTarget<Id>, key: String, k: &Kit) -> El {
        if let Some(custom) = &self.preview_with { return custom(target, k); }
        let mut p = DockDropPreview::new(target.edge())
            .key(key)
            .fraction(self.zones.split_ratio_for(target))
            .inset(self.preview.inset)
            .border_width(self.preview.border_width);
        if let Some(fill) = self.preview.fill { p = p.fill(fill); }
        if let Some(border) = self.preview.border_color { p = p.border_color(border); }
        if let Some(radius) = self.preview.radius { p = p.radius(radius); }
        p.build(k)
    }

    fn render_leaf(
        &self, id: &Id, path: &DockPath, container_key: &str,
        active_hover: Option<&DockDropTarget<Id>>, rt: &Rc<DockRuntime<Id>>, track_rects: bool, k: &Kit,
    ) -> El {
        let leaf_key = match &self.pane_key {
            Some(f) => f(id),
            None => format!("{container_key}-leaf-{}", path.key_suffix()),
        };
        let preview = match active_hover {
            Some(t @ DockDropTarget::Leaf { pane, .. }) if pane == id => {
                Some(self.build_preview(t, [container_key, "-preview"].concat(), k))
            }
            _ => None,
        };
        let mut leaf = el()
            .key(leaf_key).w_full().h_full().min_w(0.0).min_h(0.0)
            .child((self.pane)(id).w_full().h_full().min_w(0.0).min_h(0.0))
            .children(preview);
        if track_rects {
            let (rt_l, id_l) = (Rc::clone(rt), id.clone());
            leaf = leaf.on_layout_any(move |rect, tx| { rt_l.record_leaf(id_l.clone(), rect); tx.live_only(); });
        }
        leaf
    }

    fn render_node(
        &self, node: &DockNode<Id>, path: &DockPath, container_key: &str,
        active_hover: Option<&DockDropTarget<Id>>, rt: &Rc<DockRuntime<Id>>, track_rects: bool, k: &Kit,
    ) -> El {
        match node {
            DockNode::Leaf(id) => self.render_leaf(id, path, container_key, active_hover, rt, track_rects, k),
            DockNode::Split { axis, ratio, first, second } => {
                let first_el = self.render_node(first, &path.with(DockBranch::First), container_key, active_hover, rt, track_rects, k);
                let second_el = self.render_node(second, &path.with(DockBranch::Second), container_key, active_hover, rt, track_rects, k);
                let mut sp = SplitPane::new((*axis).into(), *ratio, first_el, second_el)
                    .key(format!("{container_key}-split-{}", path.key_suffix()))
                    .min_sizes(self.split.min_pane_size, self.split.min_pane_size)
                    .min_applies(self.split.min_applies)
                    .tab_stop(self.split.tab_stop);
                if let Some(w) = self.split.divider_width { sp = sp.divider_width(w); }
                if let Some(h) = self.split.handle_size { sp = sp.handle_size(h); }
                if let Some(c) = self.split.divider_color { sp = sp.divider_color(c); }
                if let Some(c) = self.split.active_divider_color { sp = sp.active_color(c); }
                if let Some([fine, coarse]) = self.split.step { sp = sp.step(fine, coarse); }
                if let Some(bind) = &self.bind_ratio { sp = bind(sp, path.clone()); }
                if let Some(bind) = &self.bind_double { sp = bind(sp, path.clone()); }
                sp.build(k)
            }
        }
    }

    /// Builds the docking workspace element using semantic tokens from `k`.
    pub fn build(mut self, k: &Kit) -> El {
        let container_key = self.key.take().unwrap_or_else(|| DEFAULT_DOCK_KEY.to_owned());
        let wire_dnd = self.on_drop.is_some() || self.on_hover.is_some();
        let rt = kept_runtime::<Id>(&container_key);
        rt.prune_for_layout(self.layout);
        if let Some(explicit) = self.explicit_hover {
            *rt.hovered.borrow_mut() = explicit.cloned();
        }
        let active_hover = rt.hovered.borrow().clone();

        let body = if let Some(max_id) = self.layout.maximized() && self.layout.contains(max_id) {
            let path = self.layout.find_pane(max_id).unwrap_or_else(DockPath::root);
            self.render_leaf(max_id, &path, &container_key, active_hover.as_ref(), &rt, wire_dnd, k)
        } else if let Some(root_node) = self.layout.root() {
            self.render_node(root_node, &DockPath::root(), &container_key, active_hover.as_ref(), &rt, wire_dnd, k)
        } else {
            self.empty.take()
                .map(|e| e.w_full().h_full().min_w(0.0).min_h(0.0))
                .unwrap_or_else(|| el().key([container_key.as_str(), "-empty"].concat()).w_full().h_full())
        };

        let root_preview = match active_hover.as_ref() {
            Some(t @ (DockDropTarget::Outer(_) | DockDropTarget::Empty)) => {
                Some(self.build_preview(t, [container_key.as_str(), "-preview"].concat(), k))
            }
            _ => None,
        };

        let mut root_el = el()
            .key(container_key).w_full().h_full().min_w(0.0).min_h(0.0)
            .child(body).children(root_preview);
        if !wire_dnd { return root_el; }

        let (required_type, user_accepts) = (self.required_type, self.accepts.take());
        if required_type.is_some() || user_accepts.is_some() {
            root_el = root_el.accepts_payload_handler(AcceptsPayloadHandler::from_erased(
                move |state: StateRef<'_>, payload: &DragPayload| {
                    required_type.is_none_or(|ty| payload.type_id() == ty)
                        && user_accepts.as_ref().is_none_or(|f| f.call(state, payload))
                },
            ));
        }

        let snap = Rc::new(self.layout.clone());
        let zones = self.zones;
        let source_id = self.source_id.take();
        let on_hover_cb = self.on_hover.take();

        let (rt_h, snap_h, src_h) = (Rc::clone(&rt), Rc::clone(&snap), source_id.clone());
        root_el = root_el.on_payload_hover_handler(PayloadHoverHandler::from_erased(
            move |state: StateAccess<'_>, hover: &PayloadHover, tx: &mut Tx| {
                if hover.left() {
                    let prev = rt_h.hovered.borrow_mut().take();
                    if tx.active_app_drag().is_some() {
                        if prev.is_some() {
                            tx.local_only();
                            tx.instant();
                            if let Some(cb) = &on_hover_cb { cb(state, None, tx); }
                        } else {
                            tx.live_only();
                        }
                    } else if prev.is_some() {
                        // Drag ended (Drop/Cancel/Escape): leave `tx` unrestricted for drop/end commits.
                        if let Some(cb) = &on_hover_cb { cb(state, None, tx); }
                    }
                    return;
                }
                let mut next = hover.point().and_then(|pt| resolve_pointer_target(&snap_h, &rt_h, pt, zones));
                if let (Some(src_fn), Some(target)) = (&src_h, &next)
                    && let Some(src) = src_fn(hover.payload())
                    && snap_h.would_drop_be_noop(&src, target)
                {
                    next = None;
                }
                let changed = {
                    let mut slot = rt_h.hovered.borrow_mut();
                    if *slot == next { false } else { *slot = next.clone(); true }
                };
                if !changed { tx.live_only(); return; }
                tx.local_only();
                tx.instant();
                if let Some(cb) = &on_hover_cb { cb(state, next, tx); }
            },
        ));

        if let Some(on_drop_cb) = self.on_drop.take() {
            root_el = root_el.on_payload_drop_handler(PayloadDropHandler::from_erased(
                move |state: StateAccess<'_>, payload: &DragPayload, pt: PointerEvent, tx: &mut Tx| {
                    let Some(target) = resolve_pointer_target(&snap, &rt, pt, zones) else { return };
                    if let Some(src_fn) = &source_id
                        && let Some(src) = src_fn(payload)
                        && snap.would_drop_be_noop(&src, &target)
                    {
                        return;
                    }
                    on_drop_cb(state, payload, target, tx);
                },
            ));
        }
        root_el
    }
}