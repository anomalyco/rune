//! Builds a [`rune::El`] tree from [`crate::EmbedState`], reusing unchanged subtrees via
//! [`rune::memo::memo_with_hash`] and flushing queued [`TxCmd`]s onto [`rune::Tx`].

use rune::{
    Color, Cx, El, ScrollSpec, TextEdit, TextStyle, Tx, TxHandler, col, edit_access_opt, el, row,
    spacer, text, text_input,
};

use crate::host::EmbedState;
use crate::props::NodeProps;
use crate::store::{RetainedNode, TreeStore, TxCmd};
use crate::types::{ClipMode, EmbedEvent, ItemsAlign, Justify, NodeId, NodeKind, ScrollMode};

const DEFAULT_FONT_SIZE: f32 = 14.0;
const DEFAULT_FONT_WEIGHT: f32 = 400.0;

/// Rune view function rendering the retained tree inside [`EmbedState`].
///
/// Pass directly to [`rune::AppSpec::new`], [`rune::Runtime::new`], or `rune::embed::LayerHost`
/// when embedding manually.
pub fn embed_view(state: &EmbedState, _cx: &mut Cx<EmbedState>) -> El {
    let store = state.store();
    let Some(root_id) = store.root() else {
        return el().key("embed:empty");
    };
    build_node(store, root_id, 0)
}

/// Applies queued imperative commands (`Focus`, `Blur`, `ScrollTo`, `ScrollIntoView`) onto `tx`.
pub(crate) fn flush_tx_cmds(cmds: impl IntoIterator<Item = TxCmd>, tx: &mut Tx) {
    for cmd in cmds {
        match cmd {
            TxCmd::Focus { id, ring } => tx.focus(id.element_key(), ring),
            TxCmd::Blur => tx.blur(),
            TxCmd::ScrollTo { id, x, y, instant } => {
                if instant {
                    tx.scroll_to_instant(id.element_key(), x, y);
                } else {
                    tx.scroll_to(id.element_key(), x, y);
                }
            }
            TxCmd::ScrollIntoView { id } => tx.scroll_into_view(id.element_key()),
        }
    }
}

fn build_node(store: &TreeStore, id: NodeId, depth: usize) -> El {
    if depth > store.limits().max_depth {
        return el().key(id.element_key());
    }
    let Some(node) = store.node(id) else {
        return el().key(id.element_key());
    };
    if node.input_descendants == 0 {
        rune::memo::memo_with_hash(id.memo_key(), node.subtree_version, || {
            build_node_inner(store, id, node, depth)
        })
    } else {
        build_node_inner(store, id, node, depth)
    }
}

fn build_node_inner(store: &TreeStore, id: NodeId, node: &RetainedNode, depth: usize) -> El {
    let props = &node.props;
    let mut out = match node.kind {
        NodeKind::Box => el(),
        NodeKind::Row => row(),
        NodeKind::Col => col(),
        NodeKind::Spacer => spacer(),
        NodeKind::Text => {
            let content = props.text.as_deref().unwrap_or("");
            let style = build_text_style(props);
            let mut t = text(content).font(style);
            t = apply_text_props(t, props);
            t
        }
        NodeKind::TextInput => {
            let style = build_text_style(props);
            let fallback;
            let edit = match store.input(id) {
                Some(field) => &field.edit,
                None => {
                    fallback = TextEdit::default();
                    &fallback
                }
            };
            let mut field = text_input(edit, style);
            field = apply_input_props(field, id, props);
            field
        }
    };

    out = out.key(id.element_key());
    out = apply_layout_props(out, props);
    out = apply_visual_props(out, props);
    out = apply_event_and_a11y_props(out, id, node.kind, props, store.wants_rect(id));

    if node.kind.is_container() && !node.children.is_empty() {
        let next_depth = depth.saturating_add(1);
        out = out.children(
            node.children
                .iter()
                .map(|&cid| build_node(store, cid, next_depth)),
        );
    }

    out
}

fn build_text_style(props: &NodeProps) -> TextStyle {
    let size = props
        .font_size
        .filter(|&s| s > 0.0)
        .unwrap_or(DEFAULT_FONT_SIZE);
    let weight = props
        .font_weight
        .filter(|&w| w > 0.0)
        .unwrap_or(DEFAULT_FONT_WEIGHT);
    let mut style = TextStyle::new(size, weight);
    if props.mono {
        style = style.mono();
    }
    if props.italic {
        style = style.italic();
    }
    if let Some(lh) = props.line_height
        && lh > 0.0
    {
        style = style.lh(lh);
    }
    if let Some(tracking) = props.tracking {
        style = style.tracking(tracking);
    }
    style
}

fn apply_text_props(mut out: El, props: &NodeProps) -> El {
    if let Some(spec) = &props.color
        && let Ok(c) = spec.to_color()
    {
        out = out.color(c);
    }
    if let Some(align) = props.text_align {
        out = out.align(align.to_rune());
    }
    if props.wrap_text {
        out = out.wrap();
    }
    if props.truncate {
        out = out.truncate();
    }
    if let Some(lines) = props.max_lines {
        out = out.max_lines(lines);
    }
    if props.selectable {
        out = out.selectable(true);
    }
    out
}

fn apply_input_props(mut out: El, id: NodeId, props: &NodeProps) -> El {
    if let Some(spec) = &props.color
        && let Ok(c) = spec.to_color()
    {
        out = out.color(c);
    }
    if let Some(align) = props.text_align {
        out = out.align(align.to_rune());
    }
    if let Some(placeholder) = &props.placeholder {
        let color = props
            .placeholder_color
            .as_ref()
            .and_then(|c| c.to_color().ok())
            .unwrap_or_else(|| {
                props
                    .color
                    .as_ref()
                    .and_then(|c| c.to_color().ok())
                    .unwrap_or(Color::WHITE)
                    .alpha(0.4)
            });
        out = out.placeholder(placeholder.as_str(), color);
    }
    if let Some(spec) = &props.caret_color
        && let Ok(c) = spec.to_color()
    {
        out = out.caret_color(c);
    }
    if let Some(spec) = &props.selection_color
        && let Ok(c) = spec.to_color()
    {
        out = out.selection_color(c);
    }
    if props.single_line {
        out = out.single_line();
    }
    if props.secure {
        out = out.secure();
    }
    if props.read_only {
        out = out.read_only(true);
    }
    if let Some(max_len) = props.max_len {
        out = out.max_len(max_len);
    }
    if let Some(mode) = props.input_mode {
        out = out.input_mode(mode.to_rune());
    }

    out = out
        .on_edit_opt(edit_access_opt(move |s: &mut EmbedState| {
            s.input_edit_mut(id)
        }))
        .on_input_change(move |s: &mut EmbedState, _tx| {
            s.on_runtime_input_change(id);
        });

    if props.on_submit {
        out = out.on_submit(move |s: &mut EmbedState, tx| {
            s.on_runtime_input_submit(id);
            tx.live_only();
        });
    }
    out
}

fn apply_layout_props(mut out: El, props: &NodeProps) -> El {
    if props.w_full {
        out = out.w_full();
    } else if props.w_fit {
        out = out.w_fit();
    } else if let Some(frac) = props.w_frac {
        out = out.w_frac(frac);
    } else if let Some(w) = props.w {
        out = out.w(w);
    }

    if props.h_full {
        out = out.h_full();
    } else if props.h_fit {
        out = out.h_fit();
    } else if let Some(frac) = props.h_frac {
        out = out.h_frac(frac);
    } else if let Some(h) = props.h {
        out = out.h(h);
    }

    if let Some(v) = props.min_w {
        out = out.min_w(v);
    }
    if let Some(v) = props.max_w {
        out = out.max_w(v);
    }
    if let Some(v) = props.min_h {
        out = out.min_h(v);
    }
    if let Some(v) = props.max_h {
        out = out.max_h(v);
    }
    if let Some(v) = props.grow {
        out = out.grow(v);
    }
    if let Some(v) = props.shrink {
        out = out.shrink_by(v);
    }
    if let Some(v) = props.aspect_ratio {
        out = out.aspect_ratio(v);
    }
    if let Some(v) = props.pad {
        out = out.padding(v);
    }
    if let Some(v) = props.px {
        out = out.px(v);
    }
    if let Some(v) = props.py {
        out = out.py(v);
    }
    if let Some(v) = props.pt {
        out = out.pt(v);
    }
    if let Some(v) = props.pr {
        out = out.pr(v);
    }
    if let Some(v) = props.pb {
        out = out.pb(v);
    }
    if let Some(v) = props.pl {
        out = out.pl(v);
    }
    if let Some(v) = props.mt {
        out = out.mt(v);
    }
    if let Some(v) = props.mr {
        out = out.mr(v);
    }
    if let Some(v) = props.mb {
        out = out.mb(v);
    }
    if let Some(v) = props.ml {
        out = out.ml(v);
    }
    if let Some(v) = props.gap {
        out = out.gap(v);
    }
    if props.flex_wrap {
        out = out.flex_wrap();
    }
    if let Some(align) = props.align_items {
        out = match align {
            ItemsAlign::Start => out.items_start(),
            ItemsAlign::Center => out.items_center(),
            ItemsAlign::End => out.items_end(),
            ItemsAlign::Stretch => out.items_stretch(),
            ItemsAlign::Baseline => out.items_baseline(),
        };
    }
    if let Some(justify) = props.justify {
        out = match justify {
            Justify::Start => out.justify_start(),
            Justify::Center => out.justify_center(),
            Justify::End => out.justify_end(),
            Justify::Between => out.justify_between(),
            Justify::Around => out.justify_around(),
            Justify::Evenly => out.justify_evenly(),
        };
    }
    if let Some([left, top]) = props.absolute {
        out = out.absolute(left, top);
    }
    if let Some(scroll) = props.scroll {
        out = match scroll {
            ScrollMode::Vertical => out.scroll(ScrollSpec {
                stick_bottom: false,
            }),
            ScrollMode::VerticalStickBottom => out.scroll(ScrollSpec { stick_bottom: true }),
            ScrollMode::Horizontal => out.scroll_x(),
            ScrollMode::Both => out.scroll_xy(),
        };
    }
    out
}

fn apply_visual_props(mut out: El, props: &NodeProps) -> El {
    if let Some(spec) = &props.fill
        && let Ok(c) = spec.to_color()
    {
        out = out.fill(c);
    }
    if let Some(corners) = props.corners {
        out = out.corners(corners);
    } else if let Some(r) = props.radius {
        out = out.radius(r);
    }
    if let (Some(width), Some(spec)) = (props.border_width, &props.border_color)
        && width > 0.0
        && let Ok(c) = spec.to_color()
    {
        out = out.border(width, c);
    }
    if let Some(opacity) = props.opacity {
        out = out.opacity(opacity);
    }
    if let Some(clip) = props.clip {
        out = match clip {
            ClipMode::Rounded { radius } => out.clip_rounded(radius),
            ClipMode::Soft { fade } => out.clip_soft(fade),
            ClipMode::X => out.clip_x(),
            ClipMode::Y => out.clip_y(),
        };
    }
    if let Some(cursor) = props.cursor {
        out = out.cursor(cursor.to_rune());
    }
    out
}

fn apply_event_and_a11y_props(
    mut out: El,
    id: NodeId,
    kind: NodeKind,
    props: &NodeProps,
    want_rect: bool,
) -> El {
    if props.on_press {
        out = out.on_press(move |s: &mut EmbedState, tx: &mut rune::Tx| {
            let key = s.node_key_owned(id);
            s.emit(EmbedEvent::Press { id, key });
            tx.live_only();
        });
    }
    if props.on_double_press {
        out = out.on_double_press(TxHandler::new(move |s: &mut EmbedState, tx| {
            let key = s.node_key_owned(id);
            s.emit(EmbedEvent::DoublePress { id, key });
            tx.live_only();
        }));
    }
    if props.on_focus {
        let is_input = kind == NodeKind::TextInput;
        out = out.on_focus_change(move |s: &mut EmbedState, focused, tx| {
            let key = s.node_key_owned(id);
            s.emit(EmbedEvent::Focus { id, key, focused });
            if !is_input {
                tx.live_only();
            }
        });
    }
    if props.on_hover {
        out = out.on_hover_change(move |s: &mut EmbedState, hovered, tx| {
            let key = s.node_key_owned(id);
            s.emit(EmbedEvent::Hover { id, key, hovered });
            tx.live_only();
        });
    }
    if want_rect {
        out = out.on_layout_tx(move |s: &mut EmbedState, rect, tx| {
            let key = s.node_key_owned(id);
            s.emit(EmbedEvent::LayoutRect {
                id,
                key,
                rect,
                scale: tx.scale(),
            });
            tx.live_only();
        });
    }
    if let Some(focusable) = props.focusable {
        out = out.focusable(focusable);
    }
    if props.disabled {
        out = out.disabled(true);
    }
    if let Some(label) = &props.label {
        out = out.label(label.as_str());
    }
    if let Some(role) = props.role {
        out = out.role(role.as_str());
    }
    if let Some(test_id) = &props.test_id {
        out = out.test_id(test_id.as_str());
    }
    out
}
