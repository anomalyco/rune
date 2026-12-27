use std::collections::HashMap;

use rune::{Color, El, TextHighlight, Transition, canvas, col, el, text};

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use super::measure;
use super::model::{Kind, Piece};
use super::{CARD_PAD, Label, Scene, TITLE_GAP, room, title_font};
use crate::DiagramStyle;

mod edge;

const FIT: rune::Spring = rune::Spring::new(0.24, 0.0);

type Marks<'a> = Option<&'a dyn Fn(&str) -> Vec<TextHighlight>>;

fn marked(el: El, key: &str, marks: Marks<'_>) -> El {
    if let Some(paint) = marks {
        el.text_highlights(paint(key))
    } else {
        el
    }
}

/// Formats a hover-group label key (`"t{index}"`) into a stack buffer without heap allocation.
#[inline]
fn fmt_hover_label_key(index: usize, buf: &mut [u8; 24]) -> &str {
    const _: () = assert!(usize::BITS <= 64);
    let mut n = index;
    let mut pos = buf.len();
    loop {
        pos -= 1;
        buf[pos] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    pos -= 1;
    buf[pos] = b't';
    core::str::from_utf8(&buf[pos..]).unwrap_or("")
}

impl Kind {
    /// How a piece of this kind enters while its diagram streams in.
    pub(crate) fn enter(self) -> Transition {
        match self {
            Kind::Node => Transition::scale(0.96),
            Kind::Edge => Transition::draw(),
            Kind::Frame => Transition::opacity(),
        }
    }

    /// How a label of this kind enters: an edge's after its line is under way.
    pub(crate) fn label_enter(self) -> (Transition, f32) {
        match self {
            Kind::Node => (Transition::scale(0.96), 0.0),
            Kind::Edge => (Transition::opacity(), 0.12),
            Kind::Frame => (Transition::opacity(), 0.0),
        }
    }
}

impl Piece {
    /// Placed by offset, not layout: a reply's growth row snaps the layout of what it holds,
    /// but an offset still springs, so a piece glides to its new place there too.
    pub(crate) fn el(&self, streaming: bool, scale: f32) -> El {
        let enter = match self.kind {
            Some(k) if streaming => k.enter(),
            None if streaming => Transition::opacity(),
            _ => Transition::none(),
        };
        if self.analytic {
            let mut shape = self.shape.clone();
            let scaled = scale.is_finite() && scale > 1.0e-4 && (scale - 1.0).abs() > 1.0e-6;
            if scaled {
                // Non-analytic `view_box` pieces keep stroke widths in points (`sc == 1.0`); divide
                // out `scale` here so node borders match edge widths at fit shrink while still
                // scaling proportionally under any outer viewer zoom.
                let inv = 1.0 / scale;
                for op in &mut shape.ops {
                    if let rune::shape::Op::Stroke { width, .. } = op {
                        *width *= inv;
                    }
                }
            }
            let mut node = canvas(shape)
                .key(self.key.as_str())
                .absolute(0.0, 0.0)
                .offset(self.at[0] * scale, self.at[1] * scale)
                .size(self.size[0], self.size[1])
                .origin(0.0, 0.0)
                .transition(enter);
            if scaled {
                node = node.scale(scale);
            }
            return node;
        }
        canvas(self.shape.clone())
            .key(self.key.as_str())
            .absolute(0.0, 0.0)
            .offset(self.at[0] * scale, self.at[1] * scale)
            .size(self.size[0] * scale, self.size[1] * scale)
            .transition(enter)
    }
}

enum Surface<'a> {
    Card { streaming: bool },
    Drawing(Marks<'a>),
}

impl Scene {
    // Open the new ranks before closing the old ones. The card's rounded
    // clip must take the same path as the drawing it frames.
    fn rank_motion(&self) -> [rune::Spring; 2] {
        let open = rune::Spring::new(0.14, 0.0);
        let close = rune::Spring::new(0.40, 0.0);
        if self.turned { [close, open] } else { [open, close] }
    }

    /// The diagram card. `streaming`: its source is still arriving, so each node, edge and frame
    /// new since the last build comes in on its own ([`Kind::enter`]); otherwise everything shows
    /// the frame it mounts.
    pub(crate) fn el(&self, paint: &DiagramStyle, streaming: bool) -> El {
        let still = |t: Transition| if streaming { t } else { Transition::none() };
        // The same card can fold while streaming, after the fence closes, or in history.
        // Only wide drawings need a side fade. The bottom follows the moving rim.
        let side = if self.size[0] > room(paint) + 0.5 { CARD_PAD } else { 0.0 };
        let mut card = col()
            .w_full()
            .items_center()
            .padding(CARD_PAD)
            .radius(6.0)
            .fill(paint.surface)
            .border(0.5, paint.surface_border)
            .clip_rounded(6.0)
            .growth_card(0.0, 0.0)
            .clip_fade(side, 0.0, side, CARD_PAD)
            .clip_fade_while_moving()
            .animate_layout()
            .transition(still(Transition::opacity()));
        if streaming {
            let rank = self.rank_motion();
            card = card.reflow_motion(FIT).reflow_turn(rank, rank);
        }
        if let Some(title) = self.title_el(paint, streaming, None) {
            card = card.gap(TITLE_GAP).child(title);
        }
        card.child(self.diagram_el(Surface::Card { streaming }))
    }

    /// The title and drawing without the card around them, and the size they take.
    pub(crate) fn drawing(&self, paint: &DiagramStyle, marks: Marks<'_>) -> (El, [f32; 2]) {
        let mut size = self.size;
        let mut out = col().items_center();
        if let Some(title) = self.title_el(paint, false, marks) {
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            let t = measure(self.title.as_deref().unwrap_or_default(), title_font(paint)).size;
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            let t = self.title_size.unwrap_or_else(|| {
                let (w, h) = rune::text::measure(
                    self.title.as_deref().unwrap_or_default(),
                    &[],
                    title_font(paint),
                    None,
                );
                [w, h]
            });
            size = [size[0].max(t[0] + 2.0), size[1] + t[1] + TITLE_GAP];
            out = out.gap(TITLE_GAP).child(title);
        }
        (out.child(self.diagram_el(Surface::Drawing(marks))), size)
    }

    fn title_el(&self, paint: &DiagramStyle, streaming: bool, marks: Marks<'_>) -> Option<El> {
        let still = if streaming {
            Transition::opacity()
        } else {
            Transition::none()
        };
        self.title.as_ref().map(|title| {
            marked(
                text(title.as_str())
                    .key("title")
                    .font(title_font(paint))
                    .color(paint.text)
                    .transition(still),
                "title",
                marks,
            )
        })
    }

    fn diagram_el(&self, surface: Surface<'_>) -> El {
        // Closing a fence can also end the stream. Keep the same linked
        // pieces on both cards; only new arrivals depend on streaming.
        // A standalone viewer never takes over a live card.
        let card = matches!(surface, Surface::Card { .. });
        let (streaming, marks) = match surface {
            Surface::Card { streaming } => (streaming, None),
            Surface::Drawing(marks) => (false, marks),
        };
        let [w, h] = self.full;
        let still = |t: Transition| if streaming { t } else { Transition::none() };
        // Fit destinations before springing them. Multiplying a springing canvas size by a
        // second, shrinking scale spring makes edges overshoot and reverse between updates.
        let scale = self.scale;
        // A straight interpolation puts the label over both ports halfway through
        // a right-angle turn. Open the new ranks before closing the old ones.
        // Keys embed user-authored Mermaid node IDs (and `edge::*` expects SipHash maps), so keep
        // `std::collections::HashMap` for HashDoS resistance and populate in a single pass.
        let mut nodes: HashMap<edge::NodeLookupKey<'_>, &Piece> = HashMap::new();
        if card {
            for p in &self.pieces {
                if p.kind == Some(Kind::Node) {
                    nodes.insert(edge::node_lookup_key(p.key.as_str()), p);
                }
            }
        }
        let rank = self.rank_motion();
        let fitted = |e: El, frame| {
            if !streaming { return e; }
            let e = e.reflow_motion(FIT).offset_motion(FIT).scale_motion(FIT);
            if nodes.is_empty() { e } else { e.reflow_turn(frame, rank) }
        };
        // The card centres the diagram. Spring both frames with the local
        // offsets or an instant growth-row update moves the origin first.
        let mut body = fitted(el().key("fit"), rank)
            .absolute(0.0, 0.0)
            .size(self.size[0], self.size[1])
            .transition(Transition::none());
        if !nodes.is_empty() {
            // One fitted point measures the scale independently of any
            // changes to a node's content or a wrapping label's width.
            let unit = el().key(edge::UNIT).absolute(0.0, 0.0).size(1.0, 1.0)
                .origin(0.0, 0.0).scale(scale).transition(Transition::none()).a11y_hidden();
            body = body.child(fitted(unit, rank));
        }
        // Edge-label keys also embed user-authored Mermaid IDs, so keep SipHash in a single pass.
        let mut tags = HashMap::new();
        if card {
            for ((key, kind), label) in self.label_keys.iter().zip(&self.labels) {
                if *kind == Some(Kind::Edge)
                    && let Some(id) = key.strip_suffix(".t0")
                {
                    tags.insert(id, edge::Tag::new(label));
                }
            }
        }
        for p in &self.pieces {
            // Shapes and lines draw what the labels and the figure's description say.
            let mut piece = p.el(streaming, scale);
            if card && p.kind == Some(Kind::Edge) {
                piece = edge::linked(piece, p, &nodes, tags.get_mut(p.key.as_str()), scale);
            }
            if card && p.kind == Some(Kind::Node) {
                piece = piece.paint_order(2);
            }
            body = body.child(fitted(piece, rank).a11y_hidden());
        }
        let label = |l: &Label, color: Color| {
            // A point of slack so rounding never breaks a measured line.
            let mut t = text(l.text.as_str())
                .font(l.font)
                .color(color)
                .align(l.align)
                .w(l.size[0] + 2.0);
            if !l.code.is_empty() {
                t = t
                    .spans(l.code.spans(l.font, Some(self.pill)))
                    .span_radius(3.0);
            }
            if l.wrap { t.wrap() } else { t }
        };
        // Labels and hover groups are placed by offset, as pieces are ([`Piece::el`]).
        for (l, (key, kind)) in self.labels.iter().zip(&self.label_keys) {
            let (enter, delay) = kind.map_or((Transition::opacity(), 0.0), |k| k.label_enter());
            // A bypass runs across ranks. Carry its cross-axis displacement on
            // the lane spring, separately from the rank position, so parallel
            // labels don't collapse onto each other as the diagram turns.
            let mut lane = [0.0; 2];
            if card && *kind == Some(Kind::Edge)
                && let Some([a, b]) = key.strip_suffix(".t0").and_then(|k| edge::resolve_ends(k, &nodes))
            {
                let i = usize::from(!self.turned);
                let mid = |n: &Piece| n.at[i] + n.size[i] * 0.5;
                lane[i] = l.at[i] + l.size[i] * 0.5 - (mid(a) + mid(b)) * 0.5;
            }
            let mut t = marked(label(l, l.color), key, marks)
                .absolute(lane[0] * scale, lane[1] * scale)
                .offset((l.at[0] - 1.0 - lane[0]) * scale, (l.at[1] - lane[1]) * scale)
                .origin(0.0, 0.0)
                .scale(scale)
                .key(key.as_str());
            let arrival = |e: El| {
                let e = e.transition(still(enter));
                if streaming && delay > 0.0 { e.enter_delay(delay) } else { e }
            };
            t = arrival(t);
            if card && *kind == Some(Kind::Edge) {
                // Chips follow all paths at order 0. All edge text comes next,
                // then nodes with their text, then the hover overlays.
                if let Some(tag) = key.strip_suffix(".t0").and_then(|id| tags.remove(id))
                    && let Some(chip) = tag.paper(key, scale, self.size)
                {
                    body = body.child(fitted(arrival(chip), rank));
                }
                t = t.paint_order(1);
            }
            if card && *kind == Some(Kind::Node) {
                // Keep a node's text on the same solid paper as its outline. A connector
                // (including the chip) passing under that node cannot show through the text.
                if let Some(node) = key.strip_suffix(".t0").and_then(|id| nodes.get(&edge::node_lookup_key(id)))
                    && let [rune::shape::Op::Fill { color, .. } | rune::shape::Op::FillDiagram { color, .. },
                        rune::shape::Op::Stroke { .. }] = node.shape.ops.as_slice()
                    && color.a == 1.0
                {
                    // Give the text its own backing. A separate scaling parent
                    // forces an offscreen affine composite as each node arrives.
                    t = t.h(l.size[1]).fill(*color);
                }
                t = t.paint_order(2);
            }
            body = body.child(fitted(t, [rank[1], rank[0]]));
        }
        // Over the labels, so a lit label's backing covers the one it lights. Unlit until
        // hovered, so they never animate in and their drawing moves at once. One a streaming
        // rebuild drops fades out, unseen, rather than cutting.
        for s in &self.hovers {
            let r = s.rect;
            let mut glow = el()
                .absolute(-r[0] * scale, -r[1] * scale)
                .size(self.size[0], self.size[1])
                .group_opacity(0.0, 1.0)
                .instant_changes()
                .transition(Transition::none())
                .child(
                    canvas(s.lit.clone())
                        .key("lit")
                        .absolute(0.0, 0.0)
                        .size(w, h)
                        .origin(0.0, 0.0)
                        .scale(scale)
                        .transition(Transition::none()),
                );
            let mut hover_key_buf = [0u8; 24];
            for &i in &s.labels {
                if let Some(l) = self.labels.get(i) {
                    let t = marked(label(l, self.lit), &self.label_keys[i].0, marks);
                    glow = glow.child(
                        t.absolute(0.0, 0.0)
                            .offset((l.at[0] - 1.0) * scale, l.at[1] * scale)
                            .origin(0.0, 0.0)
                            .scale(scale)
                            .key(fmt_hover_label_key(i, &mut hover_key_buf))
                            .transition(Transition::none()),
                    );
                }
            }
            let exit = if streaming {
                Transition {
                    insertion: rune::Effect::IDENTITY,
                    ..Transition::opacity()
                }
            } else {
                Transition::none()
            };
            body = body.child(
                el().key(s.key.as_str()).paint_order(3)
                    .absolute(0.0, 0.0)
                    .offset(r[0] * scale, r[1] * scale)
                    .size(r[2] * scale, r[3] * scale)
                    .hover_group()
                    .transition(exit)
                    .child(glow)
                    .a11y_hidden(),
            );
        }
        fitted(el().key("diagram"), rank)
            .size(self.size[0], self.size[1])
            .transition(still(Transition::opacity()))
            .child(body)
    }
}

#[cfg(test)]
#[path = "scene_fast_tests.rs"]
mod scene_fast_tests;
