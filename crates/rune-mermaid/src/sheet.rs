//! Node and edge colours from `style`, `classDef`, `class`, `:::class` and `linkStyle`, and how
//! a user colour adapts to the diagram's theme.

use std::collections::HashMap;

use rune::Color;

use crate::DiagramStyle;

/// Optional CSS-like node colours from `style` or `classDef`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct NodeStyle {
    pub fill: Option<Color>,
    pub stroke: Option<Color>,
    pub color: Option<Color>,
    /// `stroke-width`, in Mermaid's px (one point each).
    pub width: Option<f32>,
}

impl NodeStyle {
    pub(crate) fn merge(self, over: NodeStyle) -> NodeStyle {
        NodeStyle {
            fill: over.fill.or(self.fill),
            stroke: over.stroke.or(self.stroke),
            color: over.color.or(self.color),
            width: over.width.or(self.width),
        }
    }

    /// Resolves `(fill, border, text)` against `paint` in Oklab so light-mode Mermaid hex fills
    /// (like `fill:#dcf5dc`) read cleanly in both dark and light themes without washing out text.
    pub(crate) fn resolve(self, paint: &DiagramStyle) -> (Color, Color, Color) {
        let fill = self.fill.map_or(paint.node_fill, |c| adapt_fill(paint.node_fill, c, 0.055, 0.035));
        let border = self.stroke.or(self.fill).map_or(paint.node_border, |c| adapt_stroke(paint.node_border, c, paint.node_fill.to_oklab()[0] < 0.5));
        let text = match self.color {
            Some(c) if (c.to_oklab()[0] - fill.to_oklab()[0]).abs() > 0.35 => c,
            _ => paint.text,
        };
        (fill, border, text)
    }
}

/// Optional edge overrides from `linkStyle`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct EdgeStyle {
    pub stroke: Option<Color>,
    pub width: Option<f32>,
}

impl EdgeStyle {
    pub(crate) fn merge(self, over: EdgeStyle) -> EdgeStyle {
        EdgeStyle { stroke: over.stroke.or(self.stroke), width: over.width.or(self.width) }
    }
}

/// Accumulates `classDef`, `class` / `:::class`, and `style` rules and resolves a node's [`NodeStyle`].
#[derive(Default)]
pub(crate) struct StyleSheet {
    defs: HashMap<String, NodeStyle>,
    classes: HashMap<String, Vec<String>>,
    inline: HashMap<String, NodeStyle>,
}

impl StyleSheet {
    pub(crate) fn class_def(&mut self, rest: &str) -> Option<()> {
        let (names, props) = rest.trim().split_once(char::is_whitespace)?;
        let st = parse_style_props(props);
        for name in names.split(',').map(str::trim).filter(|n| !n.is_empty()) {
            self.defs.insert(name.to_owned(), st);
        }
        Some(())
    }

    pub(crate) fn assign_classes(&mut self, rest: &str) -> Option<()> {
        let (targets, classes) = rest.trim().split_once(char::is_whitespace)?;
        let cls_list: Vec<&str> = classes.split(',').map(str::trim).filter(|c| !c.is_empty()).collect();
        for id in targets.split(',').map(str::trim).filter(|n| !n.is_empty()) {
            for &cls in &cls_list {
                self.add_class(id, cls);
            }
        }
        Some(())
    }

    pub(crate) fn style(&mut self, rest: &str) -> Option<()> {
        let (targets, props) = rest.trim().split_once(char::is_whitespace)?;
        let st = parse_style_props(props);
        for id in targets.split(',').map(str::trim).filter(|n| !n.is_empty()) {
            self.add_style(id, st);
        }
        Some(())
    }

    pub(crate) fn add_class(&mut self, id: &str, class: &str) {
        if !id.is_empty() && !class.is_empty() {
            // Look up by `&str` first so a repeat id allocates no key.
            match self.classes.get_mut(id) {
                Some(list) => list.push(class.to_owned()),
                None => {
                    self.classes.insert(id.to_owned(), vec![class.to_owned()]);
                }
            }
        }
    }

    pub(crate) fn add_style(&mut self, id: &str, st: NodeStyle) {
        if !id.is_empty() {
            // One borrowed probe; a repeat id merges in place and allocates no key.
            match self.inline.get_mut(id) {
                Some(cur) => *cur = cur.merge(st),
                None => {
                    self.inline.insert(id.to_owned(), NodeStyle::default().merge(st));
                }
            }
        }
    }

    /// Strips a trailing `:::class` from `raw`, recording the class assignment.
    pub(crate) fn strip_inline(&mut self, raw: &str) -> Option<String> {
        match raw.split_once(":::") {
            Some((id, cls)) => {
                let (id, cls) = (id.trim(), cls.trim());
                if id.is_empty() || cls.is_empty() {
                    return None;
                }
                self.add_class(id, cls);
                Some(id.to_owned())
            }
            None => Some(raw.trim().to_owned()),
        }
    }

    pub(crate) fn get(&self, id: &str) -> NodeStyle {
        let mut st = NodeStyle::default();
        if let Some(classes) = self.classes.get(id) {
            for cls in classes {
                if let Some(&cs) = self.defs.get(cls) {
                    st = st.merge(cs);
                }
            }
        }
        if let Some(&inline) = self.inline.get(id) {
            st = st.merge(inline);
        }
        st
    }
}

/// Adapts a user colour `c` into a subtle Oklab fill harmonious with `base`.
pub(crate) fn adapt_fill(base: Color, c: Color, dark_lift: f32, light_drop: f32) -> Color {
    let base_l = base.to_oklab()[0];
    let dark = base_l < 0.5;
    let [_, a, b, _] = c.to_oklab();
    let chroma = a.hypot(b);
    if chroma < 0.01 {
        return oklab_mix(base, c, 0.2);
    }
    let scale = (chroma * 0.9).clamp(0.032, 0.075) / chroma;
    let l = if dark { (base_l + dark_lift).min(0.42) } else { (base_l - light_drop).max(0.82) };
    Color::from_oklab([l, a * scale, b * scale, base.a])
}

pub(crate) fn adapt_stroke(base: Color, c: Color, dark: bool) -> Color {
    let [_, a, b, _] = c.to_oklab();
    let chroma = a.hypot(b);
    if chroma < 0.01 {
        return oklab_mix(base, c, 0.35);
    }
    let scale = (chroma * 1.1).clamp(0.07, 0.13) / chroma;
    Color::from_oklab([if dark { 0.58 } else { 0.60 }, a * scale, b * scale, 1.0])
}

pub(crate) fn oklab_mix(a: Color, b: Color, t: f32) -> Color {
    let (a, b) = (a.to_oklab(), b.to_oklab());
    Color::from_oklab([0, 1, 2, 3].map(|i| if i == 3 { a[3] } else { a[i] + (b[i] - a[i]) * t }))
}

pub(crate) fn parse_style_props(props: &str) -> NodeStyle {
    let mut out = NodeStyle::default();
    for part in props.split([',', ';']) {
        let Some((k, v)) = part.split_once(':') else { continue };
        let v = v.trim().trim_end_matches("!important").trim();
        match k.trim() {
            "fill" => out.fill = parse_color_spec(v),
            "stroke" => out.stroke = parse_color_spec(v),
            "color" => out.color = parse_color_spec(v),
            "stroke-width" => out.width = parse_px(v).map(|w| w.clamp(0.0, 5.0)),
            _ => {}
        }
    }
    out
}

/// A CSS length in px (`2px`, `2`).
pub(crate) fn parse_px(v: &str) -> Option<f32> {
    v.trim_end_matches("px").trim().parse::<f32>().ok().filter(|w| w.is_finite())
}

pub(crate) fn parse_edge_style_props(props: &str) -> EdgeStyle {
    let mut out = EdgeStyle::default();
    for part in props.split([',', ';']) {
        let Some((k, v)) = part.split_once(':') else { continue };
        let v = v.trim().trim_end_matches("!important").trim();
        match k.trim() {
            "stroke" => out.stroke = parse_color_spec(v),
            "stroke-width" => out.width = parse_px(v).map(|w| w.clamp(0.75, 5.0)),
            _ => {}
        }
    }
    out
}

/// `#hex`, `rgb(r, g, b)`, `rgba(r, g, b, a)`, or a common CSS colour word.
pub(crate) fn parse_color_spec(s: &str) -> Option<Color> {
    let s = s.trim();
    if let Some(c) = rune::color::hex(s) {
        return Some(c);
    }
    let rgb_inner = if s.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("rgb(")) {
        s[4..].strip_suffix(')')
    } else if s.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("rgba(")) {
        s[5..].strip_suffix(')')
    } else {
        None
    };
    if let Some(inner) = rgb_inner {
        let mut parts = inner.split(',');
        let parse_ch = |raw: &str| raw.trim().parse::<f32>().ok().filter(|v| v.is_finite());
        let r = parse_ch(parts.next()?)?;
        let g = parse_ch(parts.next()?)?;
        let b = parse_ch(parts.next()?)?;
        let a = match parts.next() {
            Some(raw) => parse_ch(raw)?,
            None => 1.0,
        };
        if parts.next().is_some() {
            return None;
        }
        let [r, g, b] = [r, g, b].map(|v| rune::color::srgb_decode((v / 255.0).clamp(0.0, 1.0)));
        return Some(Color { r, g, b, a: a.clamp(0.0, 1.0) });
    }
    let bytes = s.as_bytes();
    if !s.is_ascii() || bytes.len() > 16 {
        return None;
    }
    let mut buf = [0u8; 16];
    for (dst, &b) in buf.iter_mut().zip(bytes) {
        *dst = b.to_ascii_lowercase();
    }
    let lower = std::str::from_utf8(&buf[..bytes.len()]).ok()?;
    let hex = match lower {
        "red" | "crimson" | "salmon" | "lightcoral" | "pink" => "#ef4444",
        "green" | "lightgreen" | "palegreen" | "emerald" | "lime" => "#22c55e",
        "blue" | "lightblue" | "skyblue" | "dodgerblue" => "#3b82f6",
        "yellow" | "lightyellow" | "gold" | "amber" | "orange" => "#eab308",
        "purple" | "violet" | "lavender" | "magenta" => "#a855f7",
        "cyan" | "aqua" | "teal" | "turquoise" => "#06b6d4",
        "gray" | "grey" | "lightgray" | "lightgrey" | "silver" => "#9ca3af",
        _ => return None,
    };
    rune::color::hex(hex)
}
