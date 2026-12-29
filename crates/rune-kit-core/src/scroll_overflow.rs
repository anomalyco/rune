//! Edge chevrons over a sideways scroll viewport ([`rune::El::scroll_x`]).

use std::cell::Cell;
use std::f32::consts::FRAC_PI_2;
use std::rc::Rc;

use rune::{Anim, Color, Curve, El, Live, ScrollPos, ScrollSource, Spring, Tx, TxHandler, el, icon, row};
use rune_core::FxHashMap;

use crate::Kit;

/// Minimum hidden content (points) past an edge before its chevron appears.
const SHOW_PAST: f32 = 1.0;
/// Default chevron backing width at text scale 1, in points.
const WIDTH: f32 = 28.0;
/// Default chevron glyph size at text scale 1, in points.
const GLYPH: f32 = 16.0;
/// Smooth spring for showing and hiding each edge chevron.
const FADE: Anim = Anim::new(Curve::Spring(Spring::new(0.15, 0.0)));
/// Maximum cached edge states across runtimes before pruning unreferenced entries.
const KEPT: usize = 128;

struct Edges {
    pos: Cell<ScrollPos>,
    aim: Cell<Option<f32>>,
    shown: [Live<f32>; 2],
}

#[derive(Default)]
struct EdgeMap(FxHashMap<String, Rc<Edges>>);

fn kept(path: &str) -> Rc<Edges> {
    let slot = rune::runtime_slot(EdgeMap::default, None);
    let mut guard = slot.borrow_mut();
    let edges = &mut guard.0;
    // Every build looks its viewport up: a hit borrows `path` and never allocates a key.
    if let Some(hit) = edges.get(path) {
        return Rc::clone(hit);
    }
    if edges.len() >= KEPT {
        edges.retain(|_, e| Rc::strong_count(e) > 1);
        if edges.len() >= KEPT {
            edges.clear();
        }
    }
    let created = Rc::new(Edges {
        pos: Cell::new(ScrollPos::default()),
        aim: Cell::new(None),
        shown: [Live::new(0.0), Live::new(0.0)],
    });
    edges.insert(path.to_owned(), Rc::clone(&created));
    created
}

#[inline]
fn finite_or_zero(value: f32) -> f32 {
    if value.is_finite() { value } else { 0.0 }
}

#[inline]
fn finite_non_neg(value: f32) -> f32 {
    if value.is_finite() { value.max(0.0) } else { 0.0 }
}

fn sanitize_pos(mut at: ScrollPos) -> ScrollPos {
    at.offset[0] = finite_or_zero(at.offset[0]);
    at.offset[1] = finite_or_zero(at.offset[1]);
    at.viewport[0] = finite_non_neg(at.viewport[0]);
    at.max[0] = finite_non_neg(at.max[0]);
    at
}

impl Edges {
    fn follow(&self, at: ScrollPos) {
        let prev_offset_x = finite_or_zero(self.pos.get().offset[0]);
        let at = sanitize_pos(at);
        self.pos.set(at);
        let (offset_x, max_x) = (at.offset[0], at.max[0]);
        let next_aim = if at.source != ScrollSource::Programmatic {
            None
        } else {
            self.aim.get().and_then(|aim| {
                if !aim.is_finite() {
                    return None;
                }
                let clamped = aim.clamp(0.0, max_x);
                let dist = (f64::from(offset_x) - f64::from(aim)).abs();
                let prev_dist = (f64::from(prev_offset_x) - f64::from(aim)).abs();
                if (offset_x - clamped).abs() <= 0.5 || dist > prev_dist + 1.0 {
                    None
                } else {
                    Some(clamped)
                }
            })
        };
        self.aim.set(next_aim);
        let hidden_px = hidden_edges(at);
        for (shown, past) in self.shown.iter().zip(hidden_px) {
            shown.set(if past > SHOW_PAST { 1.0 } else { 0.0 });
        }
    }

    fn page(&self, end: bool, chevron: f32, target: &str, tx: &mut Tx) {
        let at = sanitize_pos(self.pos.get());
        let (offset_x, offset_y) = (at.offset[0], at.offset[1]);
        let (viewport_x, max_x) = (at.viewport[0], at.max[0]);
        let chevron = finite_non_neg(chevron);
        let page = finite_non_neg((viewport_x - 2.0 * chevron).max(viewport_x / 2.0));
        let from = self.aim.get().filter(|aim| aim.is_finite()).unwrap_or(offset_x).clamp(0.0, max_x);
        let to = (if end { from + page } else { from - page }).clamp(0.0, max_x);
        tx.live_only();
        if (to - offset_x).abs() <= 0.01 && self.aim.get().is_none() {
            return;
        }
        self.aim.set(Some(to));
        tx.scroll_to(target, to, offset_y);
    }
}

fn hidden_edges(at: ScrollPos) -> [f32; 2] {
    let max_x = finite_non_neg(at.max[0]);
    let offset_x = finite_or_zero(at.offset[0]).clamp(0.0, max_x);
    [offset_x, (max_x - offset_x).clamp(0.0, max_x)]
}

/// Edge chevrons over a sideways scroll viewport ([`El::scroll_x`]):
/// `ScrollOverflow::new("tabs", row().scroll_x().scroll_edge_fade(24.0).child(list)).build(&k)`.
///
/// Each edge with content hidden past it shows a chevron on a backing in [`Self::fill`] (the
/// kit's `bg_base` by default) that fades into the content; pressing it pages the viewport toward
/// that edge, gliding on the scroll spring (or jumping under reduced motion) with zero view
/// commits via [`Live`] and [`Tx::live_only`]. Under Increase Contrast
/// ([`Kit::is_increased_contrast`]) or forced colours ([`Kit::forced`]), the backing is solid
/// with a 1 pt `border_strong` border on its inner side. A chevron with nothing past its edge is
/// hidden and takes no presses. The start edge is the left one, or right to left ([`El::dir`])
/// the right one. Chevrons are pointer affordances, neither focusable nor in the accessibility
/// tree: keyboard focus and screen readers reach content past an edge directly, and a focused
/// element scrolls into view.
///
/// Size the element returned by [`Self::build`] as the viewport would be sized: the viewport
/// shrinks to fit in it and otherwise keeps its own size, so pass `.w_full()` to fill a wider
/// wrapper. The viewport is keyed `key`; the wrapper is keyed `{key}-overflow`; the chevrons are
/// keyed `overflow-start` and `overflow-end`.
pub struct ScrollOverflow {
    key: String,
    viewport: El,
    fill: Option<Color>,
    radius: f32,
}

impl ScrollOverflow {
    /// Creates an overflow wrapper for a horizontal scroll `viewport`, keying the viewport `key`
    /// and the wrapper `{key}-overflow`.
    pub fn new(key: impl Into<String>, viewport: El) -> Self {
        ScrollOverflow { key: key.into(), viewport, fill: None, radius: 0.0 }
    }

    /// Sets the backing colour behind the chevrons (the surface the viewport sits on). Defaults
    /// to `k.c.bg_base`.
    pub fn fill(mut self, fill: Color) -> Self {
        self.fill = Some(fill);
        self
    }

    /// Rounds the outer corners of the edge chevron backings to match a rounded container without
    /// requiring `.clip_rounded(..)` on the outer wrapper (which would clip its own outer shadows).
    pub(crate) fn radius(mut self, radius: f32) -> Self {
        self.radius = finite_non_neg(radius);
        self
    }

    /// Builds the wrapped viewport and edge chevrons using tokens from `k`.
    pub fn build(self, k: &Kit) -> El {
        let mut look = Look::from_kit(k, self.fill);
        look.radius = self.radius;
        let key = self.key;
        let viewport = self.viewport.key(key.as_str()).shrink().min_w(0.0).bind_path(|path, patch| {
            let area = path.rsplit_once('/').map_or("", |(p, _)| p);
            let edges = kept(area);
            patch.on_scroll_offset(move |at| edges.follow(at));
        });
        row().key([key.as_str(), "-overflow"].concat()).items_stretch().child(viewport).bind_path(move |area, patch| {
            let edges = kept(area);
            let target = rune::child_path(area, &key);
            for end in [false, true] {
                patch.child(chevron(&look, &edges, end, target.clone()));
            }
        })
    }
}

#[derive(Clone, Copy)]
struct Look {
    fill: Color,
    border: Color,
    ink: Color,
    hover: Color,
    solid: bool,
    width: f32,
    glyph: f32,
    radius: f32,
    chevron: &'static rune::Icon,
}

impl Look {
    fn from_kit(k: &Kit, fill: Option<Color>) -> Self {
        let solid = k.is_increased_contrast() || k.forced.is_some();
        Self {
            fill: fill.unwrap_or(k.c.bg_base),
            border: k.c.border_strong,
            ink: if solid { k.c.text_strong } else { k.c.icon_base },
            hover: k.c.text_strong,
            solid,
            width: k.text_size(WIDTH),
            glyph: k.text_size(GLYPH),
            radius: 0.0,
            chevron: k.glyph.chevron_down,
        }
    }
}

fn chevron(look: &Look, edges: &Rc<Edges>, end: bool, target: String) -> El {
    let (w, clear) = (look.width, look.fill.alpha(0.0));
    let mut backing = el()
        .key(if end { "overflow-end" } else { "overflow-start" })
        .pin((!end).then_some(0.0), Some(0.0), end.then_some(0.0), Some(0.0))
        .w(w)
        .center()
        .hover_group()
        .focusable(false)
        .no_focus_ring()
        .a11y_hidden()
        .live_opacity(edges.shown[usize::from(end)].smooth_with(FADE));
    if look.radius > 0.0 {
        let corners = if end { [0.0, look.radius, look.radius, 0.0] } else { [look.radius, 0.0, 0.0, look.radius] };
        backing = backing.corners(corners);
    }
    backing = if look.solid {
        let side = if end { [0.0, 0.0, 0.0, 1.0] } else { [0.0, 1.0, 0.0, 0.0] };
        backing.fill(look.fill).border_sides(side, look.border)
    } else {
        let angle = if end { -FRAC_PI_2 } else { FRAC_PI_2 };
        backing.linear_gradient(angle, [(0.0, look.fill), (0.6, look.fill), (1.0, clear)])
    };
    let glyph = icon(look.chevron, look.glyph)
        .rotate(if end { -FRAC_PI_2 } else { FRAC_PI_2 })
        .mirror_in_rtl()
        .color(look.ink)
        .group_color(look.hover);
    let edges = edges.clone();
    backing.child(glyph).on_press(TxHandler::any(move |tx| edges.page(end, w, &target, tx)))
}

#[cfg(test)]
#[path = "scroll_overflow_tests.rs"]
mod tests;
