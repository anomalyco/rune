//! Freeze-time semantic deltas and node details.

use super::super::stage_view::{appeared_color, disappeared_color, moved_color, selected_color};
use super::{LoadedViewer, MAX_LIST_ROWS, ViewerActions, card, kv_line, section_title};
use crate::rewind::capture::{SemanticDelta, SemanticFlags, SemanticNode};
use crate::tok::{self, radius, type_};
use crate::{El, ScrollSpec, col, row, spacer, text};

#[doc(hidden)] pub fn semantics_tab(loaded: &LoadedViewer, actions: &ViewerActions<'_>) -> El {
    let t = tok::theme(true);
    let cap = loaded.analysis.runecap();
    let mut list = col()
        .key("runecap-sem-scroll")
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .gap(8.0)
        .scroll(ScrollSpec::default());

    list = list.child(card(
        "runecap-sem-note",
        col()
            .gap(3.0)
            .child(section_title(&format!(
                "Freeze-Time Semantics (rev {})",
                cap.semantic.revision
            )))
            .child(
                text("Semantic nodes reflect the capture freeze revision, separate from historical per-frame timeline geometry.")
                    .font(type_::LABEL)
                    .color(t.text_secondary)
                    .wrap(),
            ),
    ));

    // Incremental semantic deltas section.
    list = list.child(section_title(&format!(
        "Semantic Deltas ({})",
        cap.semantic_deltas.len()
    )));
    if cap.semantic_deltas.is_empty() {
        list = list.child(
            text("No incremental semantic deltas recorded in this capture.")
                .font(type_::LABEL)
                .color(t.text_secondary),
        );
    } else {
        let mut selector = row().w_full().gap(4.0);
        for (idx, d) in cap.semantic_deltas.iter().enumerate().take(6) {
            let active = idx == loaded.selected_semantic_delta;
            selector = selector.child((actions.select_semantic_delta)(
                row()
                    .key(format!("runecap-semdelta-btn-{idx}"))
                    .h(20.0)
                    .px(6.0)
                    .center_y()
                    .radius(4.0)
                    .fill(if active {
                        selected_color().alpha(0.24)
                    } else {
                        t.card
                    })
                    .border(
                        0.5,
                        if active {
                            selected_color().alpha(0.75)
                        } else {
                            t.card_border
                        },
                    )
                    .role("button")
                    .label(format!(
                        "Semantic delta {} to {}",
                        d.base_revision, d.revision
                    ))
                    .child(
                        text(format!("r{}→r{}", d.base_revision, d.revision))
                            .font(type_::MONO_CAPTION.mono())
                            .color(t.text),
                    ),
                idx,
            ));
        }
        list = list.child(selector);
        if let Some(delta) = cap.semantic_deltas.get(loaded.selected_semantic_delta) {
            list = list.child(semantic_delta_card(delta, actions));
        }
    }

    // Freeze-time semantic nodes list.
    list = list.child(section_title(&format!(
        "Freeze-Time Nodes ({})",
        cap.semantic.nodes.len()
    )));
    for node in cap.semantic.nodes.iter().take(MAX_LIST_ROWS) {
        list = list.child(semantic_node_row(
            node,
            loaded.selected_element == Some(node.id),
            actions,
        ));
    }

    list
}

fn semantic_delta_card(delta: &SemanticDelta, actions: &ViewerActions<'_>) -> El {
    let t = tok::theme(true);
    let mut inner = col().gap(4.0).child(kv_line(
        "Summary",
        &format!(
            "+{} added  ~{} updated  -{} removed",
            delta.added.len(),
            delta.updated.len(),
            delta.removed.len()
        ),
    ));

    for n in delta.added.iter().take(16) {
        inner = inner.child((actions.select_element)(
            row()
                .key(format!("runecap-sd-add-{}", n.id))
                .w_full()
                .gap(6.0)
                .child(
                    text("+")
                        .font(type_::MONO_CAPTION.mono())
                        .color(appeared_color()),
                )
                .child(
                    text(format!(
                        "#{} {} ({})",
                        n.id,
                        n.static_name.as_deref().unwrap_or("<anon>"),
                        n.role
                    ))
                    .font(type_::MONO_CAPTION.mono())
                    .color(t.text),
                ),
            Some(n.id),
        ));
    }
    for u in delta.updated.iter().take(24) {
        inner = inner.child((actions.select_element)(
            col()
                .key(format!("runecap-sd-upd-{}", u.node.id))
                .w_full()
                .gap(1.0)
                .child(
                    text(format!(
                        "~ #{} {} ({})",
                        u.node.id,
                        u.node.static_name.as_deref().unwrap_or("<anon>"),
                        u.node.role
                    ))
                    .font(type_::MONO_CAPTION.mono())
                    .color(moved_color()),
                )
                .child(
                    text(format!("  fields: {}", u.changed_fields.join(", ")))
                        .font(type_::MONO_CAPTION.mono())
                        .color(t.text_secondary),
                ),
            Some(u.node.id),
        ));
    }
    for &id in delta.removed.iter().take(16) {
        inner = inner.child(
            text(format!("- #{id} removed"))
                .font(type_::MONO_CAPTION.mono())
                .color(disappeared_color()),
        );
    }

    card("runecap-semdelta-card", inner)
}

fn semantic_node_row(node: &SemanticNode, selected: bool, actions: &ViewerActions<'_>) -> El {
    let t = tok::theme(true);
    let label = node.static_name.as_deref().unwrap_or("<anonymous>");
    let flags = format_flags(&node.flags);
    (actions.select_element)(
        col()
            .key(format!("runecap-sem-node-{}", node.id))
            .w_full()
            .px(8.0)
            .py(5.0)
            .gap(2.0)
            .radius(radius::SM)
            .fill(if selected {
                selected_color().alpha(0.18)
            } else {
                t.card
            })
            .border(
                0.5,
                if selected {
                    selected_color().alpha(0.8)
                } else {
                    t.card_border
                },
            )
            .hover(t.hover)
            .role("button")
            .label(format!("Select semantic node #{}", node.id))
            .child(
                row()
                    .w_full()
                    .gap(6.0)
                    .child(
                        text(format!("#{} {label}", node.id))
                            .font(type_::LABEL)
                            .color(t.text),
                    )
                    .child(spacer())
                    .child(
                        text(node.role.as_str())
                            .font(type_::MONO_CAPTION.mono())
                            .color(t.text_secondary),
                    ),
            )
            .child(
                text(if flags.is_empty() {
                    format!(
                        "({:.1}, {:.1}) {:.1}×{:.1}",
                        node.rect_q[0] as f32 / 100.0,
                        node.rect_q[1] as f32 / 100.0,
                        node.rect_q[2] as f32 / 100.0,
                        node.rect_q[3] as f32 / 100.0
                    )
                } else {
                    flags
                })
                .font(type_::MONO_CAPTION.mono())
                .color(t.text_secondary),
            ),
        Some(node.id),
    )
}

#[doc(hidden)] pub fn format_flags(f: &SemanticFlags) -> String {
    let mut out = String::new();
    let mut push = |flag: &str| {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(flag);
    };
    if f.focused {
        push("focused");
    }
    if f.focusable {
        push("focusable");
    }
    if f.moving {
        push("moving");
    }
    if f.scrolling {
        push("scrolling");
    }
    if f.clips {
        push("clips");
    }
    if f.secure {
        push("secure");
    }
    if f.has_backdrop_blur {
        push("backdrop_blur");
    }
    if f.has_blur {
        push("blur");
    }
    if f.material_fallback {
        push("mat_fallback");
    }
    out
}
