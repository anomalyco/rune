//! Floating drag-ghost configuration, custom ghost payloads, coordinate clamping, and scroll
//! wrapper assembly for [`SortableList`](super::SortableList).

use std::rc::Rc;

use rune::{El, LayoutHandler, MotionIntent, ScrollSpec, Transition, col, el, text};

use super::items::{DEFAULT_GHOST_OPACITY, drag_count_badge_key, drag_ghost_key, scroll_viewport_key};
use super::machine::SortableState;
use super::measure::{SortableMeasure, watch_scroll_inner};
use crate::Kit;

/// Opt-in positioning constraints applied to the floating drag ghost in
/// [`SortableDragPresentation::Ghost`](super::SortableDragPresentation::Ghost).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct GhostOptions {
    /// Lock the ghost's horizontal origin to the dragged item's column `x` origin.
    pub lock_x: bool,
    /// Clamp the ghost within the active scroll viewport (or list container) bounds.
    pub clamp_to_viewport: bool,
}

/// Optional per-item custom ghost content attached via [`SortableItem::ghost`](super::SortableItem::ghost)
/// or [`SortableItem::ghost_with`](super::SortableItem::ghost_with).
pub(crate) enum SortableGhostContent {
    El(El),
    Lazy(Box<dyn FnOnce() -> El>),
}

impl SortableGhostContent {
    pub(crate) fn into_el(self) -> El {
        match self {
            Self::El(el) => el,
            Self::Lazy(build) => build(),
        }
    }
}

/// Resolved ghost content for one active drag frame.
pub(crate) struct GhostPayload {
    pub content: El,
    /// `true` when supplied via [`SortableItem::ghost`](super::SortableItem::ghost) /
    /// [`SortableItem::ghost_with`](super::SortableItem::ghost_with); skips forcing the source
    /// item's full `dragged_rect()` size onto the floating ghost.
    pub is_custom: bool,
}

/// Detached ghost snapshot cached by `.inline_ghost(false).build(...)` so a subsequent
/// [`SortableList::build_ghost`](super::SortableList::build_ghost) call can render the same ghost
/// without re-supplying items.
#[derive(Clone)]
pub(crate) struct PendingGhost {
    pub item_id: String,
    pub content: El,
    pub opacity: f32,
    pub is_custom: bool,
}

pub(crate) fn fallback_ghost_size(snapshot: &SortableState, is_custom: bool) -> [f32; 2] {
    if is_custom {
        return [0.0, 0.0];
    }
    snapshot
        .dragged_rect()
        .filter(|r| r[2].is_finite() && r[3].is_finite() && r[2] > 0.0 && r[3] > 0.0)
        .map_or([0.0, 0.0], |r| [r[2], r[3]])
}

pub(crate) fn extract_ghost_payload(
    items: impl IntoIterator<Item = super::items::SortableItem>,
    drag_id: &str,
) -> Option<GhostPayload> {
    let item = items.into_iter().find(|it| it.id == drag_id)?;
    match item.ghost {
        Some(custom) => Some(GhostPayload { content: custom.into_el(), is_custom: true }),
        None => Some(GhostPayload {
            content: item.content.into_el(super::items::SortableHandle::inert()),
            is_custom: false,
        }),
    }
}

/// Applies optional horizontal axis locking and viewport/list bounds clamping to a window-space
/// ghost top-left `[x, y]` coordinate.
pub(crate) fn clamp_ghost_window_pos(
    raw: [f32; 2],
    locked_x: Option<f32>,
    clamp_bounds: Option<[f32; 4]>,
    ghost_size: [f32; 2],
    opts: GhostOptions,
) -> [f32; 2] {
    let mut gx = if opts.lock_x {
        locked_x.filter(|x| x.is_finite()).unwrap_or(raw[0])
    } else {
        raw[0]
    };
    let mut gy = raw[1];
    if opts.clamp_to_viewport
        && let Some([bx, by, bw, bh]) = clamp_bounds
        && bx.is_finite()
        && by.is_finite()
        && bw.is_finite()
        && bh.is_finite()
        && bw > 0.0
        && bh > 0.0
    {
        let gw = if ghost_size[0].is_finite() { ghost_size[0].max(0.0) } else { 0.0 };
        let gh = if ghost_size[1].is_finite() { ghost_size[1].max(0.0) } else { 0.0 };
        let max_x = (bx + bw - gw).max(bx);
        let max_y = (by + bh - gh).max(by);
        gx = gx.clamp(bx, max_x);
        gy = gy.clamp(by, max_y);
    }
    [gx, gy]
}

/// Builds the host-level floating copy used by [`SortableDragPresentation::Ghost`](super::SortableDragPresentation::Ghost)
/// and by virtual [`SortableDragPresentation::Lift`](super::SortableDragPresentation::Lift) once
/// the source row scrolls outside the visible viewport.
///
/// When `is_custom` is `false`, forces the dragged item's measured `dragged_rect()` dimensions onto
/// the ghost (preserving exact cloned-content sizing). When `is_custom` is `true`, lets the custom
/// ghost element size naturally without stretching it to the expanded source item's height.
pub(crate) fn build_ghost_el(
    list_key: &str,
    content: El,
    is_custom: bool,
    opacity: f32,
    snapshot: &SortableState,
    measure: &SortableMeasure,
    k: &Kit,
) -> El {
    let alpha = if opacity.is_finite() { opacity.clamp(0.0, 1.0) } else { DEFAULT_GHOST_OPACITY };
    let mut ghost = el()
        .key(drag_ghost_key(list_key))
        .absolute(0.0, 0.0)
        .live_offset(measure.ghost_offset())
        .drawn_rect_into(measure.ghost_rect())
        .radius(k.radius.sm)
        .fill(crate::over(k.c.layer_02, k.c.bg_base))
        .layer_opacity(alpha)
        .raise()
        .transition(Transition::none())
        .motion_intent(MotionIntent::CUT)
        .a11y_hidden()
        .focusable(false)
        .hover_passes_below()
        .wheel_passes_below()
        .child(content);
    let drag_count = snapshot.dragging_ids().len();
    if drag_count > 1 {
        ghost = ghost.child(drag_count_badge(list_key, drag_count, k));
    }
    if !is_custom
        && let Some([_, _, w, h]) = snapshot.dragged_rect()
        && w > 0.0
        && h > 0.0
    {
        ghost = ghost.size(w, h);
    }
    k.elevate(ghost, &k.elevation.raised)
}

pub(crate) fn drag_count_badge(list_key: &str, count: usize, k: &Kit) -> El {
    el().key(drag_count_badge_key(list_key))
        .pin(None, Some(4.0), Some(6.0), None)
        .h(18.0)
        .min_w(18.0)
        .px(5.0)
        .radius(9.0)
        .center()
        .fill(k.c.bg_accent)
        .a11y_hidden()
        .focusable(false)
        .hover_passes_below()
        .wheel_passes_below()
        .child(text(count.to_string()).font(k.ty.small_medium).color(k.c.text_contrast))
}

pub(crate) fn finalize_eager_ghost(
    list_key: &str,
    presentation: super::items::SortableDragPresentation,
    ghost_payload: Option<GhostPayload>,
    snapshot: &SortableState,
    measure: &SortableMeasure,
    cache_detached: bool,
    k: &Kit,
) -> (Option<El>, Option<PendingGhost>) {
    let (super::items::SortableDragPresentation::Ghost { opacity, .. }, Some(payload)) =
        (presentation, ghost_payload)
    else {
        return (None, None);
    };
    let fallback = fallback_ghost_size(snapshot, payload.is_custom);
    measure.set_ghost_meta(payload.is_custom, fallback);
    measure.update_ghost_offset(snapshot.ghost_position(), snapshot.ghost_locked_x());
    let pending = cache_detached.then(|| PendingGhost {
        item_id: snapshot.dragging_id().unwrap_or_default().to_owned(),
        content: payload.content.clone(),
        opacity,
        is_custom: payload.is_custom,
    });
    let el = build_ghost_el(list_key, payload.content, payload.is_custom, opacity, snapshot, measure, k);
    (Some(el), pending)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_detached_ghost<S: 'static>(
    list_key: &str,
    presentation: super::items::SortableDragPresentation,
    ghost_lock_x: Option<bool>,
    ghost_clamp_to_viewport: Option<bool>,
    content: super::list::ListContent<S>,
    snapshot: &SortableState,
    k: &Kit,
) -> Option<El> {
    let drag_id = match snapshot.phase() {
        super::machine::SortablePhase::PointerDragging { item_id, .. } => item_id.as_str(),
        _ => return None,
    };
    let measure = super::measure::for_list(list_key);
    measure.configure_host_mode(false, false, false);
    if ghost_lock_x.is_some() || ghost_clamp_to_viewport.is_some() {
        let prev = measure.ghost_options();
        measure.set_ghost_options(GhostOptions {
            lock_x: ghost_lock_x.unwrap_or(prev.lock_x),
            clamp_to_viewport: ghost_clamp_to_viewport.unwrap_or(prev.clamp_to_viewport),
        });
    }
    let resolved: Option<(El, bool, f32)> = match (presentation, content) {
        (super::items::SortableDragPresentation::Ghost { opacity, .. }, super::list::ListContent::Flat(items))
            if !items.is_empty() =>
        {
            extract_ghost_payload(items, drag_id).map(|p| (p.content, p.is_custom, opacity))
        }
        (super::items::SortableDragPresentation::Ghost { opacity, .. }, super::list::ListContent::Grouped(groups))
            if !groups.is_empty() =>
        {
            extract_ghost_payload(groups.into_iter().flat_map(|g| g.items), drag_id)
                .map(|p| (p.content, p.is_custom, opacity))
        }
        _ => None,
    }
    .or_else(|| measure.detached_ghost_for(drag_id).map(|p| (p.content, p.is_custom, p.opacity)))
    .or_else(|| {
        let super::items::SortableDragPresentation::Ghost { opacity, .. } = presentation else {
            return None;
        };
        measure
            .virtual_measure()
            .cached_drag_content(drag_id)
            .map(|(el, is_custom)| (el, is_custom, opacity))
    });
    let (content, is_custom, opacity) = resolved?;
    let fallback = fallback_ghost_size(snapshot, is_custom);
    measure.set_ghost_meta(is_custom, fallback);
    measure.update_ghost_offset(snapshot.ghost_position(), snapshot.ghost_locked_x());
    Some(build_ghost_el(list_key, content, is_custom, opacity, snapshot, &measure, k))
}

pub(crate) struct ScrollWrapOptions {
    pub inline_ghost: bool,
    pub no_scroll_anchor: bool,
    pub transparent_wrappers: bool,
    pub on_viewport_layout: Option<LayoutHandler>,
    pub decorate_viewport: Option<Box<dyn FnOnce(El) -> El>>,
}

pub(crate) fn wrap_with_scroll(
    list_key: &str,
    list: El,
    ghost_el: Option<El>,
    scroll: Option<ScrollSpec>,
    opts: ScrollWrapOptions,
    measure: &Rc<SortableMeasure>,
) -> El {
    let list = list.drawn_rect_into(measure.list_rect());
    if let Some(spec) = scroll {
        let sk = scroll_viewport_key(list_key);
        let mut viewport = col().key(sk).w_full().h_full().min_h(0.0).scroll(spec).child(list);
        if opts.transparent_wrappers {
            viewport = viewport.role("none");
        }
        if opts.no_scroll_anchor {
            viewport = viewport.no_scroll_anchor();
        }
        if let Some(layout) = opts.on_viewport_layout {
            viewport = viewport.chain_on_layout_handler(layout);
        }
        if let Some(decorate) = opts.decorate_viewport {
            viewport = decorate(viewport);
        }
        let viewport = watch_scroll_inner(viewport, measure);
        let mut host = el().key(format!("{list_key}-host")).w_full().h_full().min_h(0.0).child(viewport);
        if opts.transparent_wrappers {
            host = host.role("none");
        }
        if opts.inline_ghost {
            host = host.drawn_rect_into(measure.host_rect()).children(ghost_el);
        }
        host
    } else if opts.inline_ghost {
        list.children(ghost_el)
    } else {
        list
    }
}