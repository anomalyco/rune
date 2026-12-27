//! Floating drag-ghost configuration, custom ghost payloads, coordinate clamping, and scroll
//! wrapper assembly for [`SortableList`](super::SortableList).

use std::rc::Rc;

use rune::{El, LayoutHandler, MotionIntent, ScrollSpec, Transition, col, el, text};

use super::items::{DEFAULT_GHOST_OPACITY, drag_count_badge_key, drag_ghost_key, scroll_viewport_key};
use super::machine::{SortableState, finite_or_zero};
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
/// Window-space drag anchor fed into [`SortableMeasure::update_ghost_offset`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct GhostAnchor {
    pub raw: [f32; 2],
    pub pointer: [f32; 2],
    pub grab_offset: [f32; 2],
    pub locked_x: Option<f32>,
}

#[derive(Clone)]
pub(crate) struct PendingGhost {
    pub item_id: String,
    pub content: El,
    pub opacity: f32,
    pub is_custom: bool,
    pub flat_surface: bool,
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

#[inline(never)]
pub(crate) fn extract_ghost_payload(
    items: &mut dyn Iterator<Item = super::items::SortableItem>,
    drag_id: &str,
) -> Option<GhostPayload> {
    for item in items {
        if item.id == drag_id {
            return Some(match item.ghost {
                Some(custom) => GhostPayload { content: custom.into_el(), is_custom: true },
                None => GhostPayload {
                    content: item.content.into_el(super::items::SortableHandle::inert()),
                    is_custom: false,
                },
            });
        }
    }
    None
}

/// Applies optional horizontal axis locking and viewport/list bounds clamping to a window-space
/// ghost top-left `[x, y]` coordinate.
#[cfg(test)]
pub(crate) fn clamp_ghost_window_pos(
    raw: [f32; 2],
    locked_x: Option<f32>,
    clamp_bounds: Option<[f32; 4]>,
    ghost_size: [f32; 2],
    opts: GhostOptions,
) -> [f32; 2] {
    clamp_ghost_window_pos_with_grab(raw, None, None, locked_x, clamp_bounds, ghost_size, opts)
}

/// Applies optional horizontal axis locking and viewport/list bounds clamping while capping ghost height to `bh` and clamping
/// `grab_offset[1]` into `0.0..=capped_h` so tall items or compact custom ghosts never freeze
/// `gy` at `by`.
pub(crate) fn clamp_ghost_window_pos_with_grab(
    raw: [f32; 2],
    pointer: Option<[f32; 2]>,
    grab_offset: Option<[f32; 2]>,
    locked_x: Option<f32>,
    clamp_bounds: Option<[f32; 4]>,
    ghost_size: [f32; 2],
    opts: GhostOptions,
) -> [f32; 2] {
    let raw_x = finite_or_zero(raw[0]);
    let raw_y = finite_or_zero(raw[1]);
    let mut gx = f64::from(if opts.lock_x {
        locked_x.filter(|x| x.is_finite()).unwrap_or(raw_x)
    } else {
        raw_x
    });
    let mut gy = f64::from(raw_y);
    if opts.clamp_to_viewport
        && let Some([bx, by, bw, bh]) = clamp_bounds
        && bx.is_finite()
        && by.is_finite()
        && bw.is_finite()
        && bh.is_finite()
        && bw > 0.0
        && bh > 0.0
    {
        let (bx, by, bw, bh) = (f64::from(bx), f64::from(by), f64::from(bw), f64::from(bh));
        let gw = if ghost_size[0].is_finite() { f64::from(ghost_size[0].max(0.0)) } else { 0.0 };
        let raw_gh = if ghost_size[1].is_finite() { f64::from(ghost_size[1].max(0.0)) } else { 0.0 };
        let capped_h = raw_gh.min(bh);
        if let (Some(pt), Some(grab)) = (pointer, grab_offset)
            && pt[1].is_finite()
            && grab[1].is_finite()
        {
            let grab_y = f64::from(grab[1]);
            let clamped_grab_y = if capped_h > 0.0 { grab_y.clamp(0.0, capped_h) } else { grab_y.max(0.0) };
            gy = f64::from(pt[1]) - clamped_grab_y;
        }
        let max_x = (bx + bw - gw).max(bx);
        let max_y = (by + bh - capped_h).max(by);
        gx = gx.clamp(bx, max_x);
        gy = gy.clamp(by, max_y);
    }
    [clamp_f32(gx), clamp_f32(gy)]
}

#[inline]
fn clamp_f32(v: f64) -> f32 {
    v.clamp(f64::from(f32::MIN), f64::from(f32::MAX)) as f32
}

/// Clamps a `Lift`-mode item's vertical offset so its inner card stays inside
/// `[vy, (vy + vh - card_h).max(vy)]` (with `card_h = dragged_h.min(vh)`), returning the clamped
/// offset and the viewport height cap `Some(vh)` for `.max_h(vh).clip_soft(0.0)`.
pub(crate) fn clamp_lift_shift(
    raw_shift: f32,
    dragged_rect: Option<[f32; 4]>,
    scroll_delta: f32,
    clamp_bounds: Option<[f32; 4]>,
) -> (f32, Option<f32>) {
    let raw_shift = finite_or_zero(raw_shift);
    let (Some([_, start_y, _, dragged_h]), Some([_, vy, _, vh])) = (dragged_rect, clamp_bounds) else {
        return (raw_shift, None);
    };
    if !start_y.is_finite()
        || !dragged_h.is_finite()
        || dragged_h <= 0.0
        || !vy.is_finite()
        || !vh.is_finite()
        || vh <= 0.0
    {
        return (raw_shift, None);
    }
    let delta = f64::from(finite_or_zero(scroll_delta));
    let slot_y = f64::from(start_y) - delta;
    let vy_f64 = f64::from(vy);
    let vh_f64 = f64::from(vh);
    let card_h = f64::from(dragged_h).min(vh_f64);
    let max_y = (vy_f64 + vh_f64 - card_h).max(vy_f64);
    let clamped_y = (slot_y + f64::from(raw_shift)).clamp(vy_f64, max_y);
    (clamp_f32(clamped_y - slot_y), Some(vh))
}

/// Builds the host-level floating copy used by [`SortableDragPresentation::Ghost`](super::SortableDragPresentation::Ghost)
/// and by virtual [`SortableDragPresentation::Lift`](super::SortableDragPresentation::Lift) once
/// the source row scrolls outside the visible viewport.
///
/// When `is_custom` is `false`, forces the dragged item's measured `dragged_rect()` dimensions onto
/// the ghost (preserving exact cloned-content sizing). When `is_custom` is `true`, lets the custom
/// ghost element size naturally without stretching it to the expanded source item's height.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_ghost_el(
    list_key: &str,
    content: El,
    is_custom: bool,
    opacity: f32,
    flat_surface: bool,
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
        .layer_opacity(alpha)
        .raise()
        .transition(Transition::none())
        .motion_intent(MotionIntent::CUT)
        .a11y_hidden()
        .focusable(false)
        .hover_passes_below()
        .wheel_passes_below()
        .child(content);
    if !flat_surface {
        ghost = ghost.fill(crate::over(k.c.layer_02, k.c.bg_base));
    }
    let drag_count = snapshot.dragging_ids().len();
    if drag_count > 1 {
        ghost = ghost.child(drag_count_badge(list_key, drag_count, k));
    }
    let clamp_bh = measure
        .ghost_options()
        .clamp_to_viewport
        .then(|| measure.clamp_bounds_rect())
        .flatten()
        .map(|r| r[3])
        .filter(|&bh| bh.is_finite() && bh > 0.0);
    if !is_custom
        && let Some([_, _, w, h]) = snapshot.dragged_rect()
        && w > 0.0
        && h > 0.0
    {
        ghost = match clamp_bh {
            Some(bh) => ghost.size(w, h.min(bh)).clip_soft(0.0),
            None => ghost.size(w, h),
        };
    } else if is_custom
        && let Some(bh) = clamp_bh
    {
        ghost = ghost.max_h(bh).clip_soft(0.0);
    }
    if flat_surface { ghost } else { k.elevate(ghost, &k.elevation.raised) }
}

/// Copy-only visual tokens extracted from [`Kit`] for virtualized sortable rows so `'static`
/// row builder closures never clone [`Kit`] (and its elevation `Vec<Shadow>`s).
#[derive(Clone, Copy)]
pub(crate) struct SortableRowTokens {
    pub(crate) radius_sm: f32,
    pub(crate) radius_xs: f32,
    pub(crate) border_focus: rune::Color,
    pub(crate) lifted_fill: rune::Color,
    pub(crate) bg_accent: rune::Color,
    pub(crate) text_contrast: rune::Color,
    pub(crate) badge_font: rune::TextStyle,
}

impl SortableRowTokens {
    pub(crate) fn from_kit(k: &Kit) -> Self {
        Self {
            radius_sm: k.radius.sm,
            radius_xs: k.radius_xs(),
            border_focus: k.c.border_focus,
            lifted_fill: crate::over(k.c.layer_02, k.c.bg_base),
            bg_accent: k.c.bg_accent,
            text_contrast: k.c.text_contrast,
            badge_font: k.ty.small_medium,
        }
    }
}

pub(crate) fn drag_count_badge_with(
    list_key: &str,
    count: usize,
    bg_accent: rune::Color,
    font: rune::TextStyle,
    text_contrast: rune::Color,
) -> El {
    el().key(drag_count_badge_key(list_key))
        .pin(None, Some(4.0), Some(6.0), None)
        .h(18.0)
        .min_w(18.0)
        .px(5.0)
        .radius(9.0)
        .center()
        .fill(bg_accent)
        .a11y_hidden()
        .focusable(false)
        .hover_passes_below()
        .wheel_passes_below()
        .child(text(format_args!("{count}")).font(font).color(text_contrast))
}

pub(crate) fn drag_count_badge(list_key: &str, count: usize, k: &Kit) -> El {
    drag_count_badge_with(list_key, count, k.c.bg_accent, k.ty.small_medium, k.c.text_contrast)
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
    measure.update_ghost_offset(snapshot.ghost_anchor());
    let pending = cache_detached.then(|| PendingGhost {
        item_id: snapshot.dragging_id().unwrap_or_default().to_owned(),
        content: payload.content.clone(),
        opacity,
        is_custom: payload.is_custom,
        flat_surface: false,
    });
    let el = build_ghost_el(list_key, payload.content, payload.is_custom, opacity, false, snapshot, measure, k);
    (Some(el), pending)
}

#[inline(never)]
pub(crate) fn build_detached_ghost(
    list_key: &str,
    presentation: super::items::SortableDragPresentation,
    ghost_lock_x: Option<bool>,
    ghost_clamp_to_viewport: Option<bool>,
    content: super::list::ListContent,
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
    let resolved: Option<(El, bool, f32, bool)> = match (presentation, content) {
        (super::items::SortableDragPresentation::Ghost { opacity, .. }, super::list::ListContent::Flat(items))
            if !items.is_empty() =>
        {
            extract_ghost_payload(&mut items.into_iter(), drag_id).map(|p| (p.content, p.is_custom, opacity, false))
        }
        (super::items::SortableDragPresentation::Ghost { opacity, .. }, super::list::ListContent::Grouped(groups))
            if !groups.is_empty() =>
        {
            extract_ghost_payload(&mut groups.into_iter().flat_map(|g| g.items), drag_id)
                .map(|p| (p.content, p.is_custom, opacity, false))
        }
        _ => None,
    }
    .or_else(|| measure.detached_ghost_for(drag_id).map(|p| (p.content, p.is_custom, p.opacity, p.flat_surface)))
    .or_else(|| {
        let super::items::SortableDragPresentation::Ghost { opacity, .. } = presentation else {
            return None;
        };
        measure
            .virtual_measure()
            .cached_drag_content(drag_id)
            .map(|(el, is_custom)| (el, is_custom, opacity, false))
    });
    let (content, is_custom, opacity, flat_surface) = resolved?;
    let fallback = fallback_ghost_size(snapshot, is_custom);
    measure.set_ghost_meta(is_custom, fallback);
    measure.update_ghost_offset(snapshot.ghost_anchor());
    Some(build_ghost_el(list_key, content, is_custom, opacity, flat_surface, snapshot, &measure, k))
}

pub(crate) struct ScrollWrapOptions {
    pub inline_ghost: bool,
    pub horizontal: bool,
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
        let mut viewport = if opts.horizontal {
            rune::row().key(sk).w_full().min_w(0.0).scroll_x().child(list)
        } else {
            col().key(sk).w_full().h_full().min_h(0.0).scroll(spec).child(list)
        };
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