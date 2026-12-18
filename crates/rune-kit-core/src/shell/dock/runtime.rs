//! Per-dock runtime state, the pointer hit resolution behind payload hover, the grouped builder
//! styles, and the callback aliases [`Dock`](super::Dock) stores.

use std::cell::RefCell;
use std::rc::Rc;

use rune::{Color, DragPayload, El, PointerEvent, StateAccess, Tx};
use rune_core::FxHashMap;

use super::{
    DEFAULT_PREVIEW_BORDER_WIDTH, DEFAULT_PREVIEW_INSET, DockDropTarget, DockLayout, DockPath, DockZoneConfig,
    hit_test_leaf, hit_test_outer_edge, resolve_drop_target,
};
use crate::Kit;
use crate::shell::{MinApplies, SplitPane};

const KEPT_DOCKS: usize = 64;

pub(super) struct DockRuntime<Id> {
    pub(super) hovered: RefCell<Option<DockDropTarget<Id>>>,
    pub(super) leaf_rects: RefCell<Vec<(Id, [f32; 4])>>,
}

impl<Id: PartialEq> DockRuntime<Id> {
    fn new() -> Self {
        Self { hovered: RefCell::new(None), leaf_rects: RefCell::new(Vec::new()) }
    }
    pub(super) fn record_leaf(&self, id: Id, rect: [f32; 4]) {
        let mut rects = self.leaf_rects.borrow_mut();
        if let Some((_, slot)) = rects.iter_mut().find(|(existing, _)| existing == &id) {
            *slot = rect;
        } else {
            rects.push((id, rect));
        }
    }
    pub(super) fn prune_for_layout(&self, layout: &DockLayout<Id>) {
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
struct DockMap<Id>(FxHashMap<String, Rc<DockRuntime<Id>>>);

impl<Id> Default for DockMap<Id> {
    fn default() -> Self {
        Self(FxHashMap::default())
    }
}

pub(super) fn kept_runtime<Id: PartialEq + 'static>(key: &str) -> Rc<DockRuntime<Id>> {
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

pub(super) fn resolve_pointer_target<Id: Clone + PartialEq>(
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
pub(super) struct SplitStyle {
    pub(super) min_pane_size: f32,
    pub(super) min_applies: MinApplies,
    pub(super) divider_width: Option<f32>,
    pub(super) handle_size: Option<f32>,
    pub(super) divider_color: Option<Color>,
    pub(super) active_divider_color: Option<Color>,
    pub(super) tab_stop: bool,
    pub(super) step: Option<[f32; 2]>,
}

#[derive(Clone, Copy)]
pub(super) struct PreviewStyle {
    pub(super) inset: f32,
    pub(super) fill: Option<Color>,
    pub(super) border_color: Option<Color>,
    pub(super) border_width: f32,
    pub(super) radius: Option<f32>,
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

pub(super) type SplitBinder = Rc<dyn Fn(SplitPane, DockPath) -> SplitPane>;
pub(super) type HoverCallback<Id> = Rc<dyn Fn(StateAccess<'_>, Option<DockDropTarget<Id>>, &mut Tx)>;
pub(super) type DropCallback<Id> = Rc<dyn Fn(StateAccess<'_>, &DragPayload, DockDropTarget<Id>, &mut Tx)>;
pub(super) type SourceIdFn<Id> = Rc<dyn Fn(&DragPayload) -> Option<Id>>;
pub(super) type PaneBuilder<'a, Id> = Box<dyn Fn(&Id) -> El + 'a>;
pub(super) type PaneKeyFn<'a, Id> = Box<dyn Fn(&Id) -> String + 'a>;
pub(super) type PreviewBuilder<'a, Id> = Box<dyn Fn(&DockDropTarget<Id>, &Kit) -> El + 'a>;
