//! Interactive scaled geometry stage for the offline `.runecap` viewer.
//!
//! Renders captured viewport bounds, recorded element boxes (both unchanged and changed with
//! before-ghost outlines), element motion trails across neighboring frames, and explicit banners
//! for geometry-trim gaps and Rewind-disabled (freeze-time semantic-only) captures.

use crate::runtime::HashSet;
use crate::tok::{self, radius, type_};
use crate::{Color, El, Spring, col, el, oklch, row, spacer, text};

use super::ViewerActions;
use super::analysis::{DeltaKind, ElementDelta, StageTransform, SuspiciousFrame};
use super::machine::{LoadedViewer, STAGE_PAD_PT};

/// Half-window of neighboring frames drawn for an element's motion trail.
const TRAIL_HALF_WINDOW: usize = 45;

/// Cap rendered unchanged boxes on stage so 30k-element captures stay crisp and fast.
const MAX_UNCHANGED_STAGE_BOXES: usize = 512;

/// Cap rendered changed boxes on stage (preserving jumps and the selected element) so dense
/// 30k-delta frames never stall layout or rendering.
const MAX_CHANGED_STAGE_BOXES: usize = 512;

#[doc(hidden)] pub fn jump_color() -> Color {
    oklch(0.68, 0.20, 25.0)
}

#[doc(hidden)] pub fn moved_color() -> Color {
    oklch(0.84, 0.15, 85.0)
}

#[doc(hidden)] pub fn appeared_color() -> Color {
    oklch(0.76, 0.15, 150.0)
}

#[doc(hidden)] pub fn disappeared_color() -> Color {
    oklch(0.70, 0.16, 15.0)
}

#[doc(hidden)] pub fn selected_color() -> Color {
    oklch(0.74, 0.16, 245.0)
}

#[doc(hidden)] pub fn perf_color() -> Color {
    oklch(0.74, 0.17, 310.0)
}

#[doc(hidden)] pub fn idle_gap_color() -> Color {
    oklch(0.55, 0.03, 255.0)
}

#[doc(hidden)] pub fn delta_color(d: &ElementDelta) -> Color {
    if d.jump {
        jump_color()
    } else {
        match d.kind {
            DeltaKind::Appeared => appeared_color(),
            DeltaKind::Disappeared => disappeared_color(),
            DeltaKind::Moved
            | DeltaKind::Resized
            | DeltaKind::MovedAndResized
            | DeltaKind::Faded => moved_color(),
        }
    }
}

/// Builds the center stage column: optional gap/mode banner, interactive scaled canvas, and
/// honest recorded-geometry provenance footer.
#[doc(hidden)] pub fn stage_panel(
    loaded: &LoadedViewer,
    deltas: &[ElementDelta],
    actions: &ViewerActions<'_>,
) -> El {
    let t = tok::theme(true);
    let analysis = &loaded.analysis;
    let focus = analysis.initial_focus();

    let mut panel = col()
        .key("runecap-stage-col")
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .h_full()
        .gap(6.0)
        .px(10.0)
        .py(8.0);

    if analysis.is_rewind_disabled() {
        let rev = analysis.runecap().semantic.revision;
        let nodes = analysis.runecap().semantic.nodes.len();
        panel = panel.child(banner(
            "runecap-banner-rewind-off",
            selected_color(),
            format!(
                "Rewind timeline empty (0 frames) — showing {nodes} freeze-time semantic boxes (rev {rev}). Historical per-frame geometry was not recorded."
            ),
        ));
    }
    if focus.geometry_gap
        && let Some(target) = &focus.target
    {
        let start_obs = analysis.runecap().coverage.dropped_oldest_frames;
        let end_obs = start_obs.saturating_add(analysis.retained_frame_count() as u64);
        let msg = if analysis.is_rewind_disabled() {
            format!(
                "Earliest suspicious event ({}) occurred at observed frame #{} (no timeline geometry was recorded).",
                target.kind.short_label(),
                target.observed_frame,
            )
        } else if target.observed_frame < start_obs {
            format!(
                "Geometry gap: earliest suspicious event ({}) occurred at observed frame #{}, before retained geometry starts at #{start_obs}.",
                target.kind.short_label(),
                target.observed_frame,
            )
        } else {
            format!(
                "Geometry gap: earliest suspicious event ({}) occurred at observed frame #{}, outside the retained geometry window (#{start_obs}..#{end_obs}).",
                target.kind.short_label(),
                target.observed_frame,
            )
        };
        panel = panel.child(banner("runecap-banner-gap", moved_color(), msg));
    }

    let [_, _, stage_w, stage_h] = crate::memo::layout_with("runecap-stage-canvas", |r| {
        r.map(|v| (v * 2.0).round() / 2.0)
    })
    .unwrap_or([0.0, 0.0, 680.0, 460.0]);
    let transform = StageTransform::fit(analysis.viewport_pt(), [stage_w, stage_h], STAGE_PAD_PT);
    let vp_rect = transform.viewport_stage_rect();

    let mut canvas = (actions.stage_click)(
        el().key("runecap-stage-canvas")
            .grow(1.0)
            .w_full()
            .min_h(160.0)
            .radius(radius::MD)
            .fill(oklch(0.145, 0.004, 265.0))
            .border(0.5, t.separator)
            .clip_rounded(radius::MD)
            .motion(Spring::NONE)
            .role("group")
            .label("Captured geometry stage"),
    );

    // Outer captured viewport outline.
    canvas = canvas.child(
        el().key("runecap-stage-viewport")
            .absolute(vp_rect[0], vp_rect[1])
            .size(vp_rect[2].max(1.0), vp_rect[3].max(1.0))
            .fill(oklch(0.17, 0.004, 265.0))
            .border(1.0, Color::WHITE.alpha(0.16)),
    );

    let omitted_deltas = if analysis.is_rewind_disabled() {
        canvas = draw_freeze_time_stage(canvas, loaded, transform);
        0
    } else {
        let (next_canvas, omitted) = draw_timeline_stage(canvas, loaded, deltas, transform);
        canvas = next_canvas;
        omitted
    };

    // Subtle top-left scale & viewport badge inside the stage.
    let vp = analysis.viewport_pt();
    let dpr = analysis.runecap().identity.device_scale;
    let mode_tag = if analysis.is_rewind_disabled() {
        "Freeze-time semantics"
    } else {
        "Recorded timeline geometry"
    };
    canvas = canvas.child(
        row()
            .key("runecap-stage-hud")
            .absolute(10.0, 8.0)
            .h(20.0)
            .px(8.0)
            .center_y()
            .gap(8.0)
            .radius(4.0)
            .fill(Color::BLACK.alpha(0.55))
            .child(
                text(format!(
                    "{mode_tag}  ·  {:.0}×{:.0} pt @ {:.1}x  ·  stage {:.0}%",
                    vp[0],
                    vp[1],
                    dpr,
                    transform.scale * 100.0
                ))
                .font(type_::MONO_CAPTION.mono())
                .color(t.text_secondary),
            ),
    );

    // Overlap disclosure pill (bottom-left of stage) + non-pixel-blame note.
    let mut foot = row()
        .key("runecap-stage-footer")
        .w_full()
        .h(20.0)
        .center_y()
        .gap(8.0)
        .child(
            text("Click stage to pick recorded boxes (overlap = hit rect, not pixel-paint proof)")
                .font(type_::LABEL)
                .color(t.text_secondary),
        )
        .child(spacer());

    if loaded.overlap_candidates.len() > 1 {
        let cycle_btn = (actions.cycle_overlap)(
            row()
                .key("runecap-cycle-overlap")
                .h(20.0)
                .px(8.0)
                .center_y()
                .radius(4.0)
                .fill(selected_color().alpha(0.18))
                .border(0.5, selected_color().alpha(0.6))
                .role("button")
                .label("Cycle overlapping elements")
                .child(
                    text(format!(
                        "Overlap {}/{} (click or Tab)",
                        loaded.overlap_index + 1,
                        loaded.overlap_candidates.len()
                    ))
                    .font(type_::LABEL)
                    .color(selected_color()),
                ),
        );
        foot = foot.child(cycle_btn);
    }

    if omitted_deltas > 0 {
        foot = foot.child(
            row()
                .key("runecap-stage-omitted-deltas")
                .h(20.0)
                .px(8.0)
                .center_y()
                .radius(4.0)
                .fill(moved_color().alpha(0.16))
                .border(0.5, moved_color().alpha(0.55))
                .child(
                    text(format!("+{omitted_deltas} more deltas capped on stage"))
                        .font(type_::MONO_CAPTION.mono())
                        .color(moved_color()),
                ),
        );
    }

    if let Some(k) = loaded.current_retained_frame()
        && let Some(first_here) = analysis
            .suspicious_frames()
            .iter()
            .find(|s| s.retained_frame == Some(k))
    {
        foot = foot.child(suspicious_pill(first_here));
    }

    panel.child(canvas).child(foot)
}

fn draw_timeline_stage(
    mut canvas: El,
    loaded: &LoadedViewer,
    deltas: &[ElementDelta],
    transform: StageTransform,
) -> (El, usize) {
    let analysis = &loaded.analysis;
    let elements = loaded.cached_elements();

    // 1. Unchanged recorded boxes (muted outlines, capped for very large trees).
    if loaded.show_unchanged {
        let changed_ids: HashSet<u32> = deltas.iter().map(|d| d.id).collect();
        let mut drawn = 0usize;
        for item in elements {
            if changed_ids.contains(&item.id) {
                continue;
            }
            if drawn >= MAX_UNCHANGED_STAGE_BOXES {
                break;
            }
            drawn += 1;
            let r = transform.viewport_to_stage(item.shot.rect);
            let is_selected = loaded.selected_element == Some(item.id);
            let alpha = 0.08 + 0.14 * item.shot.opacity.clamp(0.0, 1.0);
            let (bw, bc) = if is_selected {
                (2.0, selected_color())
            } else {
                (0.5, Color::WHITE.alpha(alpha))
            };
            canvas = canvas.child(
                el().key(format!("runecap-el-{}", item.id))
                    .absolute(r[0], r[1])
                    .size(r[2].max(1.0), r[3].max(1.0))
                    .border(bw, bc)
                    .fill(if is_selected {
                        selected_color().alpha(0.12)
                    } else {
                        Color::TRANSPARENT
                    }),
            );
        }
    }

    // 2. Motion trail across neighboring frames for the selected element (or first jump element).
    if loaded.show_trails {
        let trail_id = loaded
            .selected_element
            .or_else(|| deltas.iter().find(|d| d.jump).map(|d| d.id));
        if let Some(id) = trail_id {
            let trail = analysis.element_trail(id, loaded.frame, TRAIL_HALF_WINDOW);
            let mut prev_center: Option<[f32; 2]> = None;
            for sample in trail {
                let cx = sample.shot.rect[0] + sample.shot.rect[2] * 0.5;
                let cy = sample.shot.rect[1] + sample.shot.rect[3] * 0.5;
                let pt = transform.point_to_stage(cx, cy);
                let moved = prev_center
                    .is_none_or(|p| (p[0] - pt[0]).abs() > 0.4 || (p[1] - pt[1]).abs() > 0.4);
                prev_center = Some(pt);
                if !moved && sample.local_frame != loaded.frame {
                    continue;
                }
                let is_now = sample.local_frame == loaded.frame;
                let r = if is_now {
                    4.0
                } else if sample.jump {
                    3.0
                } else {
                    1.75
                };
                let c = if sample.jump {
                    jump_color()
                } else if is_now {
                    selected_color()
                } else {
                    Color::WHITE.alpha(0.55)
                };
                canvas = canvas.child(
                    el().key(format!("runecap-trail-{id}-{}", sample.local_frame))
                        .absolute(pt[0] - r, pt[1] - r)
                        .size(r * 2.0, r * 2.0)
                        .radius(r)
                        .fill(c),
                );
            }
        }
    }

    // 3. Changed elements in this frame (capped to prevent dense-frame layout DoS while
    //    always retaining jumps, top movers, and the user's selected element).
    let mut visible_deltas: Vec<&ElementDelta> =
        deltas.iter().take(MAX_CHANGED_STAGE_BOXES).collect();
    if let Some(sel_id) = loaded.selected_element
        && deltas.len() > MAX_CHANGED_STAGE_BOXES
        && !visible_deltas.iter().any(|d| d.id == sel_id)
        && let Some(sel_delta) = deltas[MAX_CHANGED_STAGE_BOXES..]
            .iter()
            .find(|d| d.id == sel_id)
    {
        visible_deltas.push(sel_delta);
    }
    let omitted = deltas.len().saturating_sub(visible_deltas.len());
    for d in visible_deltas.into_iter().rev() {
        let color = delta_color(d);
        let is_selected = loaded.selected_element == Some(d.id);
        if let (Some(b), Some(_)) = (d.before, d.after) {
            let br = transform.viewport_to_stage(b.rect);
            canvas = canvas.child(
                el().key(format!("runecap-was-{}", d.id))
                    .absolute(br[0], br[1])
                    .size(br[2].max(1.0), br[3].max(1.0))
                    .border(1.0, color.alpha(0.35)),
            );
        }
        let Some(now_shot) = d.after.or(d.before) else {
            continue;
        };
        let nr = transform.viewport_to_stage(now_shot.rect);
        let border_col = if is_selected { selected_color() } else { color };
        let border_w = if is_selected {
            2.25
        } else if d.jump {
            2.0
        } else {
            1.25
        };
        canvas = canvas.child(
            el().key(format!("runecap-now-{}", d.id))
                .absolute(nr[0], nr[1])
                .size(nr[2].max(1.0), nr[3].max(1.0))
                .border(border_w, border_col)
                .fill(border_col.alpha(if is_selected { 0.16 } else { 0.06 })),
        );

        if is_selected || d.jump {
            let tag_y = if nr[1] >= 22.0 {
                nr[1] - 19.0
            } else {
                nr[1] + nr[3] + 2.0
            };
            canvas = canvas.child(
                row()
                    .key(format!("runecap-tag-{}", d.id))
                    .absolute(nr[0].max(6.0), tag_y)
                    .h(17.0)
                    .px(5.0)
                    .center_y()
                    .radius(3.0)
                    .fill(border_col)
                    .child(
                        text(format!("{}  {}", d.display_name(), d.delta_summary()))
                            .font(type_::LABEL)
                            .color(Color::BLACK),
                    ),
            );
        }
    }

    (canvas, omitted)
}

fn draw_freeze_time_stage(mut canvas: El, loaded: &LoadedViewer, transform: StageTransform) -> El {
    let boxes = loaded.cached_elements();
    for item in boxes.iter().take(MAX_UNCHANGED_STAGE_BOXES) {
        let r = transform.viewport_to_stage(item.shot.rect);
        let is_selected = loaded.selected_element == Some(item.id);
        let color = if is_selected {
            selected_color()
        } else {
            Color::WHITE.alpha(0.24)
        };
        canvas = canvas.child(
            el().key(format!("runecap-sem-box-{}", item.id))
                .absolute(r[0], r[1])
                .size(r[2].max(1.0), r[3].max(1.0))
                .border(if is_selected { 2.0 } else { 0.75 }, color)
                .fill(if is_selected {
                    selected_color().alpha(0.14)
                } else {
                    Color::TRANSPARENT
                }),
        );
    }
    canvas
}

fn banner(key: &'static str, accent: Color, message: String) -> El {
    row()
        .key(key)
        .w_full()
        .px(10.0)
        .py(6.0)
        .radius(radius::SM)
        .fill(accent.alpha(0.14))
        .border(0.5, accent.alpha(0.55))
        .child(text(message).font(type_::LABEL).color(accent).wrap())
}

fn suspicious_pill(susp: &SuspiciousFrame) -> El {
    row()
        .key("runecap-stage-susp-pill")
        .h(20.0)
        .px(8.0)
        .center_y()
        .radius(4.0)
        .fill(jump_color().alpha(0.18))
        .border(0.5, jump_color().alpha(0.65))
        .child(
            text(format!(
                "Suspicious #{}: {}",
                susp.observed_frame,
                susp.kind.short_label()
            ))
            .font(type_::MONO_CAPTION.mono())
            .color(jump_color()),
        )
}
