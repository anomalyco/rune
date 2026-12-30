//! Semantic [`Kit`] look derivation, default themed node/group cards, and edge-label pills.

use rune::{Color, El, col, el, row, text};
use rune_headless::node_graph::{
    DEFAULT_EDGE_WIDTH, DEFAULT_PORT_HIT_SIZE, DEFAULT_PORT_RADIUS, EdgeLabelCtx, GraphEdge,
    GraphNode, NodeGraphLook, PortSide, PortTone, port_local_anchor,
};

use crate::Kit;

/// Derives a [`NodeGraphLook`] from semantic [`Kit`] tokens.
pub fn look_from_kit(kit: &Kit) -> NodeGraphLook {
    NodeGraphLook {
        pane_fill: kit.c.bg_base,
        grid: kit.alpha(kit.c.border_muted, 0.75),
        edge: kit.c.border_strong,
        edge_hover: kit.c.text_muted,
        edge_selected: kit.c.border_focus,
        accent: kit.c.icon_accent,
        success: kit.c.success.icon,
        warning: kit.c.warning.icon,
        danger: kit.c.danger.icon,
        info: kit.c.info.icon,
        port_neutral: kit.c.icon_muted,
        port_ring: kit.c.layer_01,
        port_active_ring: kit.c.bg_base,
        marquee_fill: kit.alpha(kit.c.border_focus, 0.14),
        marquee_border: kit.c.border_focus,
        focus_ring: kit.c.border_focus,
        focus_ring_width: 2.0,
        edge_width: DEFAULT_EDGE_WIDTH,
        edge_hover_extra: 0.6,
        edge_selected_extra: 1.0,
        port_radius: DEFAULT_PORT_RADIUS,
        port_hit_size: DEFAULT_PORT_HIT_SIZE,
    }
}

/// Resolves a [`PortTone`] against a [`Kit`] for node chrome.
pub(super) fn kit_tone_color(kit: &Kit, tone: PortTone) -> Color {
    match tone {
        PortTone::Neutral => kit.c.icon_muted,
        PortTone::Accent => kit.c.icon_accent,
        PortTone::Success => kit.c.success.icon,
        PortTone::Warning => kit.c.warning.icon,
        PortTone::Danger => kit.c.danger.icon,
        PortTone::Info => kit.c.info.icon,
    }
}

/// Default [`Kit`]-styled card for auto-sized group container nodes.
pub(super) fn default_group_card(
    node: &GraphNode,
    selected: bool,
    dragging: bool,
    drop_target: bool,
    k: &Kit,
) -> El {
    let [w, h] = node.size;
    let border_width = if drop_target {
        2.0
    } else if selected || dragging {
        1.5
    } else {
        1.0
    };
    let border_color = if drop_target || selected || dragging {
        k.c.border_focus
    } else {
        k.c.border_strong
    };
    let fill_color = if drop_target {
        k.alpha(k.c.border_focus, 0.12)
    } else {
        k.alpha(k.c.layer_02, 0.45)
    };
    let accent = kit_tone_color(k, node.tone);

    let header = row()
        .w_full()
        .h(30.0)
        .px(10.0)
        .gap(6.0)
        .center_y()
        .child(el().size(7.0, 7.0).radius(3.5).fill(accent).a11y_hidden())
        .child(
            text(node.title.clone())
                .font(k.ty.ui_medium)
                .color(k.c.text_base)
                .grow(1.0)
                .shrink()
                .nowrap()
                .truncate()
                .unselectable(),
        );

    let mut content = col().w_full().h_full().child(header);
    if let Some(sub) = &node.subtitle {
        content = content.child(
            el().w_full().px(10.0).child(
                text(sub.clone())
                    .font(k.ty.small)
                    .color(k.c.text_faint)
                    .nowrap()
                    .truncate()
                    .unselectable(),
            ),
        );
    }

    let mut card = el()
        .size(w, h)
        .radius(k.radius.lg)
        .fill(fill_color)
        .border(border_width, border_color)
        .hover_border(if selected || drop_target { k.c.border_focus } else { k.c.border_strong })
        .clip_soft(0.0)
        .child(content);

    let label_max_w = (w * 0.44).max(24.0);
    for port in &node.ports {
        let Some([lx, ly]) = port_local_anchor(node, &port.id) else {
            continue;
        };
        if ly < 32.0 && matches!(port.side, PortSide::Left | PortSide::Right) {
            continue;
        }
        let label_el =
            port_caption_el(port.side, port.label.clone(), [lx, ly], [w, h], label_max_w, k);
        card = card.child(label_el);
    }
    card
}

/// Default [`Kit`]-styled card for standard graph nodes.
pub(super) fn default_node_card(node: &GraphNode, selected: bool, dragging: bool, k: &Kit) -> El {
    let [w, h] = node.size;
    let border_width = if selected || dragging { 1.5 } else { 1.0 };
    let border_color = if selected || dragging { k.c.border_focus } else { k.c.border_base };
    let accent = kit_tone_color(k, node.tone);

    let header = row()
        .w_full()
        .h(30.0)
        .px(10.0)
        .gap(6.0)
        .center_y()
        .fill(k.c.layer_02)
        .child(el().size(7.0, 7.0).radius(3.5).fill(accent).a11y_hidden())
        .child(
            text(node.title.clone())
                .font(k.ty.ui_medium)
                .color(k.c.text_base)
                .grow(1.0)
                .shrink()
                .nowrap()
                .truncate()
                .unselectable(),
        );

    let divider = el().w_full().h(1.0).fill(k.c.border_muted).a11y_hidden();

    let mut content = col().w_full().h_full().child(header).child(divider);
    if let Some(sub) = &node.subtitle {
        content = content.child(
            el().w_full().px(10.0).pt(5.0).child(
                text(sub.clone())
                    .font(k.ty.small)
                    .color(k.c.text_faint)
                    .nowrap()
                    .truncate()
                    .unselectable(),
            ),
        );
    }

    let mut card = el()
        .size(w, h)
        .radius(k.radius.md)
        .fill(k.c.layer_01)
        .border(border_width, border_color)
        .hover_border(if selected { k.c.border_focus } else { k.c.border_strong })
        .clip_soft(0.0)
        .child(content);

    let label_max_w = (w * 0.44).max(24.0);
    for port in &node.ports {
        let Some([lx, ly]) = port_local_anchor(node, &port.id) else {
            continue;
        };
        if ly < 32.0 && matches!(port.side, PortSide::Left | PortSide::Right) {
            continue;
        }
        let caption = match &port.data_type {
            Some(dt) if w >= 180.0 => [port.label.as_str(), " (", dt.as_str(), ")"].concat(),
            _ => port.label.clone(),
        };
        let label_el = port_caption_el(port.side, caption, [lx, ly], [w, h], label_max_w, k);
        card = card.child(label_el);
    }

    let layers = if dragging { &k.elevation.floating } else { &k.elevation.raised };
    k.elevate(card, layers)
}

/// Default [`Kit`]-styled midpoint edge label pill.
pub(super) fn themed_edge_label_pill(edge: &GraphEdge, ctx: EdgeLabelCtx, k: &Kit) -> El {
    let label = edge.label.as_deref().unwrap_or("");
    let border_c = if ctx.selected { k.c.border_focus } else { k.c.border_base };
    let text_c = if ctx.selected { k.c.text_base } else { k.c.text_muted };
    let mut pill = el()
        .center()
        .px(6.0)
        .radius(k.radius.sm)
        .fill(k.c.layer_02)
        .border(1.0, border_c)
        .child(
            text(label.to_owned())
                .font(k.ty.small)
                .color(text_c)
                .nowrap()
                .truncate()
                .unselectable(),
        );
    if ctx.interactive {
        pill = pill.hover_fill(k.c.layer_03).hover_border(k.c.border_focus);
    }
    pill
}

fn port_caption_el(
    side: PortSide,
    caption: String,
    anchor: [f32; 2],
    size: [f32; 2],
    label_max_w: f32,
    k: &Kit,
) -> El {
    let [lx, ly] = anchor;
    let [w, h] = size;
    let t = text(caption)
        .font(k.ty.small)
        .color(k.c.text_muted)
        .nowrap()
        .truncate()
        .unselectable();
    let max_x = (w - label_max_w - 4.0).max(4.0);
    match side {
        PortSide::Left => el()
            .absolute(10.0, ly - 8.0)
            .unmirrored()
            .w(label_max_w)
            .h(16.0)
            .center_y()
            .a11y_hidden()
            .child(t),
        PortSide::Right => row()
            .absolute(w - label_max_w - 10.0, ly - 8.0)
            .unmirrored()
            .w(label_max_w)
            .h(16.0)
            .center_y()
            .justify_end()
            .a11y_hidden()
            .child(t),
        PortSide::Top => el()
            .absolute((lx - label_max_w * 0.5).clamp(4.0, max_x), 32.0)
            .unmirrored()
            .w(label_max_w)
            .h(14.0)
            .center()
            .a11y_hidden()
            .child(t),
        PortSide::Bottom => el()
            .absolute((lx - label_max_w * 0.5).clamp(4.0, max_x), (h - 18.0).max(32.0))
            .unmirrored()
            .w(label_max_w)
            .h(14.0)
            .center()
            .a11y_hidden()
            .child(t),
    }
}