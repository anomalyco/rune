//! Edge chevrons over a sideways scroll viewport ([`rune::El::scroll_x`]).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::f32::consts::FRAC_PI_2;
use std::rc::Rc;

use rune::{Anim, Color, Curve, El, Live, ScrollPos, ScrollSource, Spring, Tx, el, icon, row};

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

thread_local! {
    static EDGES: RefCell<HashMap<(u64, String), Rc<Edges>>> = RefCell::new(HashMap::new());
}

fn kept(path: &str) -> Rc<Edges> {
    let id = (rune::current_runtime_id(), path.to_owned());
    EDGES.with(|edges| {
        let mut edges = edges.borrow_mut();
        if edges.len() >= KEPT && !edges.contains_key(&id) {
            edges.retain(|_, e| Rc::strong_count(e) > 1);
            if edges.len() >= KEPT {
                edges.clear();
            }
        }
        edges
            .entry(id)
            .or_insert_with(|| {
                Rc::new(Edges {
                    pos: Cell::new(ScrollPos::default()),
                    aim: Cell::new(None),
                    shown: [Live::new(0.0), Live::new(0.0)],
                })
            })
            .clone()
    })
}

impl Edges {
    fn follow(&self, at: ScrollPos) {
        self.pos.set(at);
        if at.source != ScrollSource::Programmatic
            || self.aim.get().is_some_and(|aim| (at.offset[0] - aim).abs() <= 0.5)
        {
            self.aim.set(None);
        }
        let hidden_px = hidden_edges(at);
        for (shown, past) in self.shown.iter().zip(hidden_px) {
            shown.set(if past > SHOW_PAST { 1.0 } else { 0.0 });
        }
    }

    fn page(&self, end: bool, chevron: f32, target: &str, tx: &mut Tx) {
        let at = self.pos.get();
        let page = (at.viewport[0] - 2.0 * chevron).max(at.viewport[0] / 2.0);
        let from = self.aim.get().unwrap_or(at.offset[0]);
        let max = at.max[0].max(0.0);
        let to = (if end { from + page } else { from - page }).clamp(0.0, max);
        tx.live_only();
        if (to - at.offset[0]).abs() <= 0.01 && self.aim.get().is_none() {
            return;
        }
        self.aim.set(Some(to));
        tx.scroll_to(target, to, at.offset[1]);
    }
}

fn hidden_edges(at: ScrollPos) -> [f32; 2] {
    let (offset, max) = (at.offset[0], at.max[0].max(0.0));
    [offset.clamp(0.0, max), (max - offset).clamp(0.0, max)]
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
}

impl ScrollOverflow {
    /// Creates an overflow wrapper for a horizontal scroll `viewport`, keying the viewport `key`
    /// and the wrapper `{key}-overflow`.
    pub fn new(key: impl Into<String>, viewport: El) -> Self {
        ScrollOverflow { key: key.into(), viewport, fill: None }
    }

    /// Sets the backing colour behind the chevrons (the surface the viewport sits on). Defaults
    /// to `k.c.bg_base`.
    pub fn fill(mut self, fill: Color) -> Self {
        self.fill = Some(fill);
        self
    }

    /// Builds the wrapped viewport and edge chevrons using tokens from `k`.
    pub fn build(self, k: &Kit) -> El {
        let look = Look::from_kit(k, self.fill);
        let key = self.key;
        let viewport = self.viewport.key(key.clone()).shrink().min_w(0.0).bind_path(|path, patch| {
            let area = path.rsplit_once('/').map_or("", |(p, _)| p);
            let edges = kept(area);
            patch.on_scroll_offset(move |at| edges.follow(at));
        });
        row().key(format!("{key}-overflow")).items_stretch().child(viewport).bind_path(move |area, patch| {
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
        .a11y_hidden()
        .live_opacity(edges.shown[usize::from(end)].smooth_with(FADE));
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
    backing.child(glyph).on_press_tx_any(move |tx| edges.page(end, w, &target, tx))
}

#[cfg(test)]
#[path = "scroll_overflow_tests.rs"]
mod tests;
