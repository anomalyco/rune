//! Live rect & scroll-offset registry for [`SortableList`](super::SortableList).
//!
//! Uses [`El::drawn_rect_into`] and [`El::chain_scroll_offset`] so measured item/header/body
//! rects and viewport scroll position stay current on every frame with zero extra view rebuilds.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use rune::{El, Live, ScrollPos};

use super::layout::{SortableGroupLayout, SortableItemLayout, SortableLayout};

/// Upper bound on cached list entries across views; once exceeded, stale entries clear and
/// rebuild cleanly on their next commit.
const KEPT: usize = 64;

pub(crate) struct MeasuredItem {
    pub id: String,
    pub label: String,
    pub rect: Live<[f32; 4]>,
}

pub(crate) struct MeasuredGroup {
    pub id: Option<String>,
    pub label: String,
    pub collapsed: bool,
    pub header_rect: Option<Live<[f32; 4]>>,
    pub body_rect: Live<[f32; 4]>,
    pub items: Vec<MeasuredItem>,
}

/// Shared live measurement handles for one [`SortableList`](super::SortableList).
pub(crate) struct SortableMeasure {
    viewport_rect: Live<[f32; 4]>,
    scroll_pos: Cell<ScrollPos>,
    has_viewport: Cell<bool>,
    groups: RefCell<Vec<MeasuredGroup>>,
}

thread_local! {
    static MEASURES: RefCell<HashMap<(u64, String), Rc<SortableMeasure>>> = RefCell::new(HashMap::new());
}

/// Returns the live measurement handle for the sortable list keyed `list_key` in the current
/// runtime.
pub(crate) fn for_list(list_key: &str) -> Rc<SortableMeasure> {
    let id = (rune::current_runtime_id(), list_key.to_owned());
    MEASURES.with(|map| {
        let mut map = map.borrow_mut();
        if map.len() >= KEPT && !map.contains_key(&id) {
            map.clear();
        }
        map.entry(id)
            .or_insert_with(|| {
                Rc::new(SortableMeasure {
                    viewport_rect: Live::new([0.0; 4]),
                    scroll_pos: Cell::new(ScrollPos::default()),
                    has_viewport: Cell::new(false),
                    groups: RefCell::new(Vec::new()),
                })
            })
            .clone()
    })
}

/// Wires an external scroll viewport `scroll` so a [`SortableList`](super::SortableList) with key
/// `list_key` can read its drawn rect and scroll offset for edge auto-scroll.
///
/// Pair this with [`SortableList::scroll_viewport_key`](super::SortableList::scroll_viewport_key)
/// when the list lives inside an app-owned scroll container instead of using
/// [`SortableList::scrollable`](super::SortableList::scrollable).
pub fn watch_scroll_viewport(scroll: El, list_key: &str) -> El {
    let m = for_list(list_key);
    watch_scroll_inner(scroll, &m)
}

pub(crate) fn watch_scroll_inner(scroll: El, m: &Rc<SortableMeasure>) -> El {
    m.has_viewport.set(true);
    let rect = m.viewport_rect.clone();
    let shared = m.clone();
    scroll.drawn_rect_into(&rect).chain_scroll_offset(move |at| shared.scroll_pos.set(at))
}

impl SortableMeasure {
    /// Replaces the tracked group/item handles for the current view build, seeding each new
    /// `Live<[f32; 4]>` with the previous rect for that key so already-measured rects stay valid
    /// immediately before the next paint completes.
    pub(crate) fn sync_groups(&self, next: Vec<MeasuredGroup>) {
        let mut prev = self.groups.borrow_mut();
        let mut old_headers: HashMap<Option<String>, [f32; 4]> = HashMap::new();
        let mut old_bodies: HashMap<Option<String>, [f32; 4]> = HashMap::new();
        let mut old_items: HashMap<String, [f32; 4]> = HashMap::new();

        for g in prev.iter() {
            if let Some(ref hr) = g.header_rect {
                old_headers.insert(g.id.clone(), hr.get());
            }
            old_bodies.insert(g.id.clone(), g.body_rect.get());
            for it in &g.items {
                old_items.insert(it.id.clone(), it.rect.get());
            }
        }

        for g in &next {
            if let Some(ref hr) = g.header_rect
                && let Some(&r) = old_headers.get(&g.id)
            {
                hr.set(r);
            }
            if let Some(&r) = old_bodies.get(&g.id) {
                g.body_rect.set(r);
            }
            for it in &g.items {
                if let Some(&r) = old_items.get(&it.id) {
                    it.rect.set(r);
                }
            }
        }
        *prev = next;
    }

    /// Updates the cached vertical scroll offset immediately after an auto-scroll step, before
    /// the next paint's `on_scroll_offset` arrives.
    pub(crate) fn set_scroll_y(&self, y: f32) {
        let mut pos = self.scroll_pos.get();
        pos.offset[1] = y;
        self.scroll_pos.set(pos);
    }

    /// Reads a plain-data [`SortableLayout`] snapshot from the live rect handles.
    pub(crate) fn snapshot(&self) -> SortableLayout {
        let groups = self
            .groups
            .borrow()
            .iter()
            .map(|g| SortableGroupLayout {
                id: g.id.clone(),
                label: g.label.clone(),
                header_rect: g.header_rect.as_ref().map(Live::get),
                body_rect: Some(g.body_rect.get()),
                collapsed: g.collapsed,
                items: g
                    .items
                    .iter()
                    .map(|it| SortableItemLayout {
                        id: it.id.clone(),
                        label: it.label.clone(),
                        rect: it.rect.get(),
                    })
                    .collect(),
            })
            .collect();

        let pos = self.scroll_pos.get();
        let vr = self.viewport_rect.get();
        let viewport_rect = (self.has_viewport.get() && vr[3] > 0.0).then_some(vr);

        SortableLayout {
            groups,
            viewport_rect,
            scroll_offset: pos.offset[1],
            max_scroll: pos.max[1],
        }
    }
}
