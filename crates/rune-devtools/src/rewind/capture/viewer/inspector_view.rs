//! Right-hand 3-tab inspector panel:
//! 1. **Deltas**: selected element geometry/opacity deltas (`dx`, `dy`, `dw`, `dh`, `Δopacity`)
//!    and clickable per-frame element delta list.
//! 2. **Semantics (Freeze-Time)**: explicitly labeled freeze-time `SemanticSnapshot` +
//!    incremental `semantic_deltas` diff table (added, updated `changed_fields`, removed).
//! 3. **Diagnostics**: suspicious frames list, interval stats, surface counts, perf observations,
//!    coarse events, unsupported features, and explicit privacy & truncation omissions.

#[doc(hidden)] pub mod diagnostics;
#[doc(hidden)] pub mod semantics;

use crate::tok::{self, radius, type_};
use crate::{El, ScrollSpec, col, el, row, spacer, text};

use super::ViewerActions;
use super::analysis::ElementDelta;
use super::machine::{InspectorTab, LoadedViewer};
use super::stage_view::{delta_color, jump_color, selected_color};

/// Width of the right-hand inspector sidebar in points.
#[doc(hidden)] pub const INSPECTOR_W: f32 = 340.0;

const MAX_LIST_ROWS: usize = 160;

/// Builds the right-hand 3-tab inspector panel.
#[doc(hidden)] pub fn inspector_panel(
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
        InspectorTab::Semantics => semantics::semantics_tab(loaded, actions),
        InspectorTab::Diagnostics => diagnostics::diagnostics_tab(loaded, actions),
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
                semantics::format_flags(&sem.flags)
            ),
        ));
    }

    card("runecap-selected-card", inner)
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
