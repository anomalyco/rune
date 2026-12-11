use rune::{Color, El, TextHighlight, Transition, canvas, col, el, text};

use super::hover::Spot;
use super::parts::{LabelKey, Piece};
use super::{CARD_PAD, Label, Op, TITLE_GAP, measure, room, title_font};
use crate::DiagramStyle;

type Marks<'a> = Option<&'a dyn Fn(&str) -> Vec<TextHighlight>>;

fn marked(el: El, key: &str, marks: Marks<'_>) -> El {
    if let Some(paint) = marks { el.text_highlights(paint(key)) } else { el }
}

/// A laid-out diagram, drawn the same way every build.
pub(crate) struct Scene {
    pub(crate) title: Option<String>,
    /// The size it's drawn at: [`Self::full`] times [`Self::scale`].
    pub(crate) size: [f32; 2],
    /// The size its pieces, labels and hovers are laid out in, before it shrinks to fit.
    pub(crate) full: [f32; 2],
    /// How much it shrinks to fit the room it has.
    pub(crate) scale: f32,
    /// Each node, edge and frame's drawing, and the rest, in drawing order.
    pub(crate) pieces: Vec<Piece>,
    pub(crate) labels: Vec<Label>,
    pub(crate) label_keys: Vec<LabelKey>,
    /// The hover groups over edges, edge labels and nodes, and what each lights up.
    pub(crate) hovers: Vec<Spot>,
    /// The hover colour.
    pub(super) lit: Color,
    /// What code inside a prose label sits on.
    pub(super) pill: Color,
    /// What the pieces draw, in the diagram's own points.
    pub(crate) ops: Vec<Op>,
    /// Translation from `ops` coordinates into `0..full` coordinates.
    pub(crate) ops_offset: [f32; 2],
}

impl Scene {
    pub(crate) fn with_title(mut self, title: Option<String>) -> Self {
        if let Some(t) = title.filter(|t| !t.trim().is_empty()) {
            self.title = Some(t);
        }
        self
    }

    /// The diagram card. `streaming`: its source is still arriving, so each node, edge and frame
    /// new since the last build comes in on its own ([`super::parts::Kind::enter`]); otherwise
    /// everything shows the frame it mounts.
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
            let t = measure(self.title.as_deref().unwrap_or_default(), title_font(paint)).size;
            size = [size[0].max(t[0] + 2.0), size[1] + t[1] + TITLE_GAP];
            out = out.gap(TITLE_GAP).child(title);
        }
        (out.child(self.diagram_el(false, marks)), size)
    }

    fn title_el(&self, paint: &DiagramStyle, streaming: bool, marks: Marks<'_>) -> Option<El> {
        let still = if streaming { Transition::opacity() } else { Transition::none() };
        self.title.as_ref().map(|title| marked(text(title.clone()).key("title").font(title_font(paint)).color(paint.text).transition(still), "title", marks))
    }

    fn diagram_el(&self, streaming: bool, marks: Marks<'_>) -> El {
        let [w, h] = self.full;
        let still = |t: Transition| if streaming { t } else { Transition::none() };
        // Fit destinations before springing them. Multiplying a springing canvas size by a
        // second, shrinking scale spring makes edges overshoot and reverse between updates.
        let scale = self.scale;
        let mut body = el().key("fit").absolute(0.0, 0.0).size(self.size[0], self.size[1]).transition(Transition::none());
        for p in &self.pieces {
            // Shapes and lines draw what the labels and the figure's description say.
            body = body.child(p.el(streaming, scale).a11y_hidden());
        }
        let label = |l: &Label, color: Color| {
            // A point of slack so rounding never breaks a measured line.
            let mut t = text(l.text.clone()).font(l.font).color(color).align(l.align).w(l.size[0] + 2.0);
            if !l.code.is_empty() {
                t = t.spans(l.code.spans(l.font, Some(self.pill))).span_radius(3.0);
            }
            if l.wrap { t.wrap() } else { t }
        };
        // Labels and hover groups are placed by offset, as pieces are ([`Piece::el`]).
        for (l, (key, kind)) in self.labels.iter().zip(&self.label_keys) {
            let (enter, delay) = kind.map_or((Transition::opacity(), 0.0), |k| k.label_enter());
            let mut t = marked(label(l, l.color), key, marks).absolute(0.0, 0.0).offset((l.at[0] - 1.0) * scale, l.at[1] * scale).origin(0.0, 0.0).scale(scale).key(key.clone()).transition(still(enter));
            if streaming && delay > 0.0 {
                t = t.enter_delay(delay);
            }
            body = body.child(t);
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
                .child(canvas(s.lit.clone()).key("lit").absolute(0.0, 0.0).size(w, h).transition(Transition::none()));
            for &i in &s.labels {
                if let Some(l) = self.labels.get(i) {
                    let t = marked(label(l, self.lit), &self.label_keys[i].0, marks);
                    glow = glow.child(t.absolute(l.at[0] - 1.0, l.at[1]).key(format!("t{i}")).transition(Transition::none()));
                }
            }
            let exit = if streaming { Transition { insertion: rune::Effect::IDENTITY, ..Transition::opacity() } } else { Transition::none() };
            body = body.child(el().key(s.key.clone()).absolute(0.0, 0.0).offset(r[0] * scale, r[1] * scale).size(r[2] * scale, r[3] * scale).hover_group().transition(exit).child(glow).a11y_hidden());
        }
        el().key("diagram").size(self.size[0], self.size[1]).transition(still(Transition::opacity())).child(body)
    }
}
