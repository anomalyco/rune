use rune::{
    AnimExt, Beat, Color, Curve, Easing, El, Sequence, TextHighlight, Transition, canvas, col, el, text,
};

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use super::measure;
use super::model::{Kind, Piece};
use super::{CARD_PAD, Label, Scene, TITLE_GAP, room, title_font};
use crate::DiagramStyle;

mod edge;

// A route is cut around its label. Retire the whole route before its ports move, then draw
// the new one from those moving ports. The words have one owner throughout: fade them through
// the turn because a straight glide between two clear label slots can cross a node.
const RETIRE: f32 = 0.075;
const REDRAW: f32 = RETIRE + 0.095;
const LABEL: f32 = REDRAW + 0.070;
const TURN: &[Beat] = &[
    Beat::new(0.0),
    Beat::new(RETIRE as f64).opacity(0.0).easing(Easing::EASE_OUT),
    Beat::new(LABEL as f64).opacity(0.0),
    Beat::new((LABEL + 0.12) as f64).easing(Easing::EASE_OUT),
];

fn fitted(e: El, streaming: bool, turning: bool) -> El {
    const FIT: rune::Spring = rune::Spring::new(0.24, 0.0);
    if !streaming {
        return e;
    }
    let fit = FIT.delay(if turning { RETIRE } else { 0.0 });
    e.reflow_motion(fit).offset_motion(fit).scale_motion(fit)
}

type Marks<'a> = Option<&'a dyn Fn(&str) -> Vec<TextHighlight>>;

fn marked(el: El, key: &str, marks: Marks<'_>) -> El {
    if let Some(paint) = marks {
        el.text_highlights(paint(key))
    } else {
        el
    }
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
                .key(self.key.clone())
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
            .key(self.key.clone())
            .absolute(0.0, 0.0)
            .offset(self.at[0] * scale, self.at[1] * scale)
            .size(self.size[0] * scale, self.size[1] * scale)
            .transition(enter)
    }
}

impl Scene {
    /// The diagram card. `streaming`: its source is still arriving, so each node, edge and frame
    /// new since the last build comes in on its own ([`Kind::enter`]); otherwise everything shows
    /// the frame it mounts.
    pub(crate) fn el(&self, paint: &DiagramStyle, streaming: bool) -> El {
        let still = |t: Transition| if streaming { t } else { Transition::none() };
        let mut card = col()
            .w_full()
            .items_center()
            .padding(CARD_PAD)
            .radius(6.0)
            .fill(paint.surface)
            .border(0.5, paint.surface_border)
            .clip_rounded(6.0)
            .animate_layout()
            .transition(still(Transition::opacity()));
        if self.size[0] > room(paint) + 0.5 {
            // Shrunk as far as `min_scale` lets it and still too wide: its sides fade out under
            // the card's padding rather than stopping at a hard edge.
            card = card.clip_fade(CARD_PAD, 0.0, CARD_PAD, 0.0);
        }
        if let Some(title) = self.title_el(paint, streaming, None) {
            card = card.gap(TITLE_GAP).child(title);
        }
        card.child(self.diagram_el(streaming, None))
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
        (out.child(self.diagram_el(false, marks)), size)
    }

    fn title_el(&self, paint: &DiagramStyle, streaming: bool, marks: Marks<'_>) -> Option<El> {
        let still = if streaming {
            Transition::opacity()
        } else {
            Transition::none()
        };
        self.title.as_ref().map(|title| {
            marked(
                text(title.clone())
                    .key("title")
                    .font(title_font(paint))
                    .color(paint.text)
                    .transition(still),
                "title",
                marks,
            )
        })
    }

    fn diagram_el(&self, streaming: bool, marks: Marks<'_>) -> El {
        let [w, h] = self.full;
        let still = |t: Transition| if streaming { t } else { Transition::none() };
        // Fit destinations before springing them. Multiplying a springing canvas size by a
        // second, shrinking scale spring makes edges overshoot and reverse between updates.
        let scale = self.scale;
        let turned = streaming && self.pieces.iter().any(|p| {
            p.kind == Some(Kind::Edge) && p.key.ends_with("|v")
        });
        let mut body = el()
            .key("fit")
            .absolute(0.0, 0.0)
            .size(self.size[0], self.size[1])
            .transition(Transition::none());
        let nodes: std::collections::HashMap<_, _> = self.pieces.iter()
            .filter(|p| streaming && p.kind == Some(Kind::Node))
            .map(|p| (p.key.as_str(), p)).collect();
        for p in &self.pieces {
            // Shapes and lines draw what the labels and the figure's description say.
            let mut piece = p.el(streaming, scale);
            if streaming && p.kind == Some(Kind::Edge) {
                piece = edge::linked(piece, p, &nodes, scale);
                if turned {
                    piece = piece.enter_in_instant().enter_delay(REDRAW);
                } else if p.key.contains('>') {
                    let draw = Transition::draw();
                    piece = piece
                        .transition(Transition::asymmetric(draw, Transition::opacity()))
                        .transition_motion(draw.springs.enter, Curve::tween(RETIRE, Easing::EASE_OUT));
                }
            }
            body = body.child(fitted(piece, streaming, turned).a11y_hidden());
        }
        let label = |l: &Label, color: Color| {
            // A point of slack so rounding never breaks a measured line.
            let mut t = text(l.text.clone())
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
        // Node labels and hover groups are placed by offset, as pieces are ([`Piece::el`]).
        for (l, (key, kind)) in self.labels.iter().zip(&self.label_keys) {
            let (enter, delay) = kind.map_or((Transition::opacity(), 0.0), |k| k.label_enter());
            let x = (l.at[0] - 1.0) * scale;
            let y = l.at[1] * scale;
            let mut t = marked(label(l, l.color), key, marks)
                .origin(0.0, 0.0)
                .scale(scale)
                .key(key.clone())
                .transition(still(enter));
            if *kind == Some(Kind::Edge) && key.contains('>') {
                // A sequence reserves Rune's offset channel. Move the label on its reflow
                // frame instead, keeping the same placement before and after the turn.
                t = t.absolute(x, y);
                if turned {
                    t = t.sequence(Sequence::new(TURN));
                }
            } else {
                t = t.absolute(0.0, 0.0).offset(x, y);
            }
            if streaming && delay > 0.0 {
                t = t.enter_delay(delay);
            }
            body = body.child(fitted(t, streaming, turned));
        }
        // Over the labels, so a lit label's backing covers the one it lights. Unlit until
        // hovered, so they never animate in and their drawing moves at once. One a streaming
        // rebuild drops fades out, unseen, rather than cutting.
        for s in &self.hovers {
            let r = s.rect;
            let mut glow = el()
                .absolute(-r[0] * scale, -r[1] * scale)
                .size(w, h)
                .origin(0.0, 0.0)
                .scale(scale)
                .group_opacity(0.0, 1.0)
                .instant_changes()
                .transition(Transition::none())
                .child(
                    canvas(s.lit.clone())
                        .key("lit")
                        .absolute(0.0, 0.0)
                        .size(w, h)
                        .transition(Transition::none()),
                );
            for &i in &s.labels {
                if let Some(l) = self.labels.get(i) {
                    let t = marked(label(l, self.lit), &self.label_keys[i].0, marks);
                    glow = glow.child(
                        t.absolute(l.at[0] - 1.0, l.at[1])
                            .key(format!("t{i}"))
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
                el().key(s.key.clone())
                    .absolute(0.0, 0.0)
                    .offset(r[0] * scale, r[1] * scale)
                    .size(r[2] * scale, r[3] * scale)
                    .hover_group()
                    .transition(exit)
                    .child(glow)
                    .a11y_hidden(),
            );
        }
        el().key("diagram")
            .size(self.size[0], self.size[1])
            .transition(still(Transition::opacity()))
            .child(body)
    }
}
