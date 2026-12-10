//! Right-hand 3-tab inspector panel:
//! 1. **Deltas**: selected element geometry/opacity deltas (`dx`, `dy`, `dw`, `dh`, `Δopacity`)
//!    and clickable per-frame element delta list.
//! 2. **Semantics (Freeze-Time)**: explicitly labeled freeze-time `SemanticSnapshot` +
//!    incremental `semantic_deltas` diff table (added, updated `changed_fields`, removed).
//! 3. **Diagnostics**: suspicious frames list, interval stats, surface counts, perf observations,
//!    coarse events, unsupported features, and explicit privacy & truncation omissions.

use std::fmt::Write as _;

use crate::tok::{self, radius, type_};
use crate::{El, ScrollSpec, col, el, row, spacer, text};

use super::ViewerActions;
use super::analysis::{ElementDelta, SuspiciousFrame};
use super::machine::{InspectorTab, LoadedViewer};
use super::stage_view::{
    appeared_color, delta_color, disappeared_color, jump_color, moved_color, perf_color,
    selected_color,
};
use crate::rewind::capture::{SemanticDelta, SemanticFlags, SemanticNode};

/// Width of the right-hand inspector sidebar in points.
pub(crate) const INSPECTOR_W: f32 = 340.0;

const MAX_LIST_ROWS: usize = 160;

/// Builds the right-hand 3-tab inspector panel.
pub(crate) fn inspector_panel(
    loaded: &LoadedViewer,
    deltas: &[ElementDelta],
    actions: &ViewerActions<'_>,
) -> El {
    let t = tok::theme(true);
    let tabs = row()
        .key("runecap-inspector-tabs")
        .w_full()
        .h(28.0)
        .gap(4.0)
        .center_y()
        .child((actions.set_tab)(
            tab_btn(
                "runecap-tab-deltas",
                "Deltas",
                loaded.tab == InspectorTab::Deltas,
            ),
            InspectorTab::Deltas,
        ))
        .child((actions.set_tab)(
            tab_btn(
                "runecap-tab-semantics",
                "Semantics",
                loaded.tab == InspectorTab::Semantics,
            ),
            InspectorTab::Semantics,
        ))
        .child((actions.set_tab)(
            tab_btn(
                "runecap-tab-diag",
                "Diagnostics",
                loaded.tab == InspectorTab::Diagnostics,
            ),
            InspectorTab::Diagnostics,
        ));

    let body = match loaded.tab {
        InspectorTab::Deltas => deltas_tab(loaded, deltas, actions),
        InspectorTab::Semantics => semantics_tab(loaded, actions),
        InspectorTab::Diagnostics => diagnostics_tab(loaded, actions),
    };

    col()
        .key("runecap-inspector")
        .w(INSPECTOR_W)
        .h_full()
        .min_h(0.0)
        .px(10.0)
        .py(8.0)
        .gap(8.0)
        .fill(t.bg)
        .border(0.5, t.separator)
        .child(tabs)
        .child(body)
}

fn tab_btn(key: &'static str, label: &str, active: bool) -> El {
    let t = tok::theme(true);
    row()
        .key(key)
        .grow(1.0)
        .h(24.0)
        .center()
        .radius(radius::SM)
        .fill(if active {
            selected_color().alpha(0.22)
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
        .hover(t.hover)
        .press(t.press)
        .role("tab")
        .label(label)
        .child(
            text(label)
                .font(type_::LABEL)
                .color(if active { t.text } else { t.text_secondary }),
        )
}

fn deltas_tab(loaded: &LoadedViewer, deltas: &[ElementDelta], actions: &ViewerActions<'_>) -> El {
    let t = tok::theme(true);
    let analysis = &loaded.analysis;
    let mut list = col()
        .key("runecap-deltas-scroll")
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .gap(8.0)
        .scroll(ScrollSpec::default());

    // Selected element detail card.
    if let Some(sel_id) = loaded.selected_element {
        list = list.child(selected_element_card(loaded, sel_id, deltas));
    }

    if analysis.is_rewind_disabled() {
        list = list.child(card(
            "runecap-no-deltas-card",
            col()
                .gap(4.0)
                .child(section_title("Historical Timeline Geometry"))
                .child(
                    text("No timeline frames were recorded (Rewind disabled). Switch to Semantics for freeze-time node bounds and flags.")
                        .font(type_::LABEL)
                        .color(t.text_secondary)
                        .wrap(),
                ),
        ));
        return list;
    }

    let obs = analysis.observed_frame_index(loaded.frame);
    list = list.child(section_title(&format!(
        "Frame #{obs} Element Deltas ({})",
        deltas.len()
    )));

    if deltas.is_empty() {
        list = list.child(
            text("No geometry or opacity changes in this frame.")
                .font(type_::LABEL)
                .color(t.text_secondary),
        );
    } else {
        for d in deltas.iter().take(MAX_LIST_ROWS) {
            let is_sel = loaded.selected_element == Some(d.id);
            let accent = delta_color(d);
            let display_name = d.display_name();
            let item = (actions.select_element)(
                col()
                    .key(format!("runecap-delta-row-{}", d.id))
                    .w_full()
                    .px(8.0)
                    .py(6.0)
                    .gap(2.0)
                    .radius(radius::SM)
                    .fill(if is_sel {
                        selected_color().alpha(0.18)
                    } else {
                        t.card
                    })
                    .border(
                        0.5,
                        if is_sel {
                            selected_color().alpha(0.8)
                        } else if d.jump {
                            jump_color().alpha(0.65)
                        } else {
                            t.card_border
                        },
                    )
                    .hover(t.hover)
                    .role("button")
                    .label(format!("Inspect {display_name}"))
                    .child(
                        row()
                            .w_full()
                            .center_y()
                            .gap(6.0)
                            .child(el().size(7.0, 7.0).radius(3.5).fill(accent))
                            .child(text(display_name).font(type_::LABEL).color(t.text))
                            .child(spacer())
                            .child(
                                text(if d.jump { "JUMP" } else { d.kind.as_str() })
                                    .font(type_::MONO_CAPTION.mono())
                                    .color(accent),
                            ),
                    )
                    .child(
                        text(d.delta_summary())
                            .font(type_::MONO_CAPTION.mono())
                            .color(t.text_secondary),
                    ),
                Some(d.id),
            );
            list = list.child(item);
        }
    }

    list
}

fn selected_element_card(loaded: &LoadedViewer, id: u32, deltas: &[ElementDelta]) -> El {
    let analysis = &loaded.analysis;
    let name = analysis
        .element_name(id)
        .filter(|s| !s.is_empty())
        .unwrap_or("<anonymous (strict)>");
    let mut inner = col().gap(4.0).child(
        row()
            .w_full()
            .center_y()
            .child(section_title(&format!("Element #{id}")))
            .child(spacer())
            .child(
                text(name)
                    .font(type_::MONO_CAPTION.mono())
                    .color(selected_color()),
            ),
    );

    if let Some(d) = deltas.iter().find(|d| d.id == id) {
        if let Some(b) = d.before {
            inner = inner.child(kv_line(
                "Before",
                &format!(
                    "({:.2}, {:.2}) {:.2}×{:.2} op {:.3}",
                    b.rect[0], b.rect[1], b.rect[2], b.rect[3], b.opacity
                ),
            ));
        }
        if let Some(a) = d.after {
            inner = inner.child(kv_line(
                "After",
                &format!(
                    "({:.2}, {:.2}) {:.2}×{:.2} op {:.3}",
                    a.rect[0], a.rect[1], a.rect[2], a.rect[3], a.opacity
                ),
            ));
        }
        inner = inner.child(kv_line(
            "Delta",
            &format!(
                "dx {:+.2}  dy {:+.2}  dw {:+.2}  dh {:+.2}  dOp {:+.3}",
                d.dx, d.dy, d.dw, d.dh, d.d_opacity
            ),
        ));
        inner = inner.child(kv_line(
            "Max edge",
            &format!(
                "{:.2} pt{}",
                d.distance_pt,
                if d.jump { "  [JUMP]" } else { "" }
            ),
        ));
    } else if !analysis.is_rewind_disabled()
        && let Some(el_state) = loaded.cached_elements().iter().find(|e| e.id == id)
    {
        let r = el_state.shot.rect;
        inner = inner.child(kv_line(
            "Rect (unchanged)",
            &format!(
                "({:.2}, {:.2}) {:.2}×{:.2} op {:.3}",
                r[0], r[1], r[2], r[3], el_state.shot.opacity
            ),
        ));
    }

    if let Some(sem) = analysis.semantic_node(id) {
        inner = inner.child(kv_line(
            "Freeze-time role",
            &format!(
                "{}  parent={}  flags=[{}]",
                sem.role,
                sem.parent
                    .map_or_else(|| "root".to_owned(), |p| format!("#{p}")),
                format_flags(&sem.flags)
            ),
        ));
    }

    card("runecap-selected-card", inner)
}

fn semantics_tab(loaded: &LoadedViewer, actions: &ViewerActions<'_>) -> El {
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

fn diagnostics_tab(loaded: &LoadedViewer, actions: &ViewerActions<'_>) -> El {
    let t = tok::theme(true);
    let analysis = &loaded.analysis;
    let cap = analysis.runecap();
    let sum = analysis.summary();

    let mut list = col()
        .key("runecap-diag-scroll")
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .gap(8.0)
        .scroll(ScrollSpec::default());

    // 1. Suspicious frames list (clickable to seek when retained).
    list = list.child(section_title(&format!(
        "Suspicious Frames ({})",
        analysis.suspicious_frames().len()
    )));
    if analysis.suspicious_frames().is_empty() {
        list = list.child(
            text("No geometry jumps, active frame-interval spikes, or perf observations flagged.")
                .font(type_::LABEL)
                .color(t.text_secondary)
                .wrap(),
        );
    } else {
        for (idx, s) in analysis.suspicious_frames().iter().take(32).enumerate() {
            list = list.child(suspicious_row(idx, s, actions));
        }
    }

    // 2. Frame intervals & surface counts.
    let mut perf_inner = col().gap(3.0).child(section_title("Intervals & Surface"));
    let med = sum
        .median_interval_ms
        .map_or_else(|| "none".to_owned(), |v| format!("{v:.2} ms"));
    let max = sum
        .max_interval_ms
        .map_or_else(|| "none".to_owned(), |v| format!("{v:.2} ms"));
    perf_inner = perf_inner
        .child(kv_line("Active dt median / max", &format!("{med} / {max}")))
        .child(kv_line(
            "Idle pauses (>=500ms)",
            &sum.idle_gap_count.to_string(),
        ))
        .child(kv_line("Jump frames", &sum.jump_frame_count.to_string()))
        .child(kv_line(
            "Checkpoints",
            &format!(
                "{} (stride {}, {} KiB)",
                analysis.checkpoint_count(),
                analysis.checkpoint_stride(),
                analysis.checkpoint_bytes() / 1024
            ),
        ));
    if let Some(sc) = cap.surface_counts {
        perf_inner = perf_inner.child(kv_line(
            "Surface",
            &format!(
                "presents={} skipped={} timeouts={} outdated={}",
                sc.presents, sc.skipped, sc.timeouts, sc.outdated
            ),
        ));
    }
    list = list.child(card("runecap-diag-perf", perf_inner));

    // 3. Privacy & truncation omissions.
    let om = cap.privacy.omitted;
    let reasons = if cap.truncation.reasons.is_empty() {
        "none".to_owned()
    } else {
        let mut s = String::with_capacity(cap.truncation.reasons.len() * 24);
        for (i, r) in cap.truncation.reasons.iter().enumerate() {
            if i > 0 {
                s.push_str(", ");
            }
            s.push_str(r.as_str());
        }
        s
    };
    let mut omit_inner = col()
        .gap(3.0)
        .child(section_title("Privacy & Coverage Omissions"))
        .child(kv_line("Privacy mode", &cap.privacy.mode))
        .child(kv_line(
            "Omitted inputs",
            &format!(
                "ime={} keys={} sec_ev={} unmarked={} sec_nodes={} ext={}",
                om.ime_text_events,
                om.key_events,
                om.secure_events,
                om.unmarked_keys,
                om.secure_nodes,
                om.external_payloads
            ),
        ))
        .child(kv_line(
            "Frames retained / dropped",
            &format!(
                "{} / {} (obs {})",
                cap.coverage.retained_frames,
                cap.coverage.dropped_oldest_frames,
                cap.coverage.observed_frames
            ),
        ))
        .child(kv_line(
            "Truncation",
            &format!(
                "{} ({} / {} B; reasons: {reasons})",
                cap.truncation.truncated, cap.truncation.encoded_bytes, cap.truncation.byte_budget
            ),
        ));
    if !cap.unsupported_features.is_empty() {
        let mut names = String::with_capacity(cap.unsupported_features.len() * 16);
        for (i, u) in cap.unsupported_features.iter().enumerate() {
            if i > 0 {
                names.push_str(", ");
            }
            write!(names, "{}×{}", u.feature, u.count).ok();
        }
        omit_inner = omit_inner.child(kv_line("Unsupported", &names));
    }
    list = list.child(card("runecap-diag-omissions", omit_inner));

    list
}

fn suspicious_row(idx: usize, s: &SuspiciousFrame, actions: &ViewerActions<'_>) -> El {
    let t = tok::theme(true);
    let accent = match &s.kind {
        super::analysis::SuspiciousKind::GeometryJump { .. } => jump_color(),
        super::analysis::SuspiciousKind::IntervalSpike { .. } => moved_color(),
        super::analysis::SuspiciousKind::PerfObservation { .. } => perf_color(),
    };
    let status = match s.retained_frame {
        Some(local) => format!("frame #{}", local + 1),
        None => "trimmed gap".to_owned(),
    };
    let row_el = row()
        .key(format!("runecap-susp-row-{idx}"))
        .w_full()
        .px(8.0)
        .py(5.0)
        .gap(6.0)
        .center_y()
        .radius(radius::SM)
        .fill(t.card)
        .border(0.5, accent.alpha(0.55))
        .hover(t.hover)
        .child(el().size(6.0, 6.0).radius(3.0).fill(accent))
        .child(
            text(format!(
                "obs #{}  {}",
                s.observed_frame,
                s.kind.short_label()
            ))
            .font(type_::MONO_CAPTION.mono())
            .color(t.text),
        )
        .child(spacer())
        .child(text(status).font(type_::LABEL).color(t.text_secondary));

    match s.retained_frame {
        Some(local) => (actions.seek_frame)(
            row_el.role("button").label("Jump to suspicious frame"),
            local,
        ),
        None => row_el,
    }
}

fn section_title(label: &str) -> El {
    let t = tok::theme(true);
    text(label).font(type_::SECTION).color(t.text_secondary)
}

fn card(key: &'static str, child: El) -> El {
    let t = tok::theme(true);
    col()
        .key(key)
        .w_full()
        .px(8.0)
        .py(7.0)
        .radius(radius::SM)
        .fill(t.card)
        .border(0.5, t.card_border)
        .child(child)
}

fn kv_line(k: &str, v: &str) -> El {
    let t = tok::theme(true);
    row()
        .w_full()
        .gap(6.0)
        .child(text(k).font(type_::LABEL).color(t.text_secondary))
        .child(spacer())
        .child(text(v).font(type_::MONO_CAPTION.mono()).color(t.text))
}

fn format_flags(f: &SemanticFlags) -> String {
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
