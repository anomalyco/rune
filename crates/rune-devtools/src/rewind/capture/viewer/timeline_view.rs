//! Bottom 240 Hz frame-interval spike histogram and geometry activity scrub bar.

use crate::tok::{self, radius, type_};
use crate::{Color, El, col, el, oklch, row, spacer, text};

use super::ViewerActions;
use super::machine::{LoadedViewer, PlaybackState};
use super::stage_view::{idle_gap_color, jump_color, moved_color, perf_color, selected_color};
use crate::rewind::capture::IDLE_GAP_THRESHOLD_MS;

/// Total height of the bottom timeline panel in points.
#[doc(hidden)] pub const TIMELINE_PANEL_H: f32 = 104.0;
const INTERVAL_LANE_H: f32 = 28.0;
const ACTIVITY_LANE_H: f32 = 26.0;
const TRACK_PAD_X: f32 = 12.0;
const BAR_PITCH: f32 = 3.0;
const FULL_MOVE_PT: f32 = 40.0;
const MAX_INTERVAL_SCALE_MS: f32 = 50.0;

/// Builds the bottom dual-lane timeline scrubber and transport readout bar.
#[doc(hidden)] pub fn timeline_panel(loaded: &LoadedViewer, actions: &ViewerActions<'_>) -> El {
    let t = tok::theme(true);
    let analysis = &loaded.analysis;
    let count = analysis.retained_frame_count();
    let [_, _, panel_w, _] = crate::memo::layout_with("runecap-timeline-panel", |r| {
        r.map(|v| (v * 2.0).round() / 2.0)
    })
    .unwrap_or([0.0, 0.0, 960.0, TIMELINE_PANEL_H]);
    let track_w = (panel_w - TRACK_PAD_X * 2.0).max(120.0);

    let scrub_body = if count == 0 {
        row()
            .key("runecap-timeline-empty")
            .w_full()
            .h(INTERVAL_LANE_H + ACTIVITY_LANE_H + 4.0)
            .center()
            .radius(radius::SM)
            .fill(Color::WHITE.alpha(0.03))
            .border(0.5, t.separator)
            .child(
                text("No retained timeline frames (Rewind disabled or fully trimmed) — inspect freeze-time semantics & intervals in the right panel")
                    .font(type_::LABEL)
                    .color(t.text_secondary),
            )
    } else {
        build_dual_track(loaded, track_w, actions)
    };

    let transport = build_transport_bar(loaded, actions);

    col()
        .key("runecap-timeline-panel")
        .w_full()
        .h(TIMELINE_PANEL_H)
        .px(TRACK_PAD_X)
        .py(8.0)
        .gap(6.0)
        .fill(t.bg)
        .border(0.5, t.separator)
        .child(scrub_body)
        .child(transport)
}

fn build_dual_track(loaded: &LoadedViewer, w: f32, actions: &ViewerActions<'_>) -> El {
    let analysis = &loaded.analysis;
    let len = analysis.retained_frame_count().max(1);
    let bins = ((w / BAR_PITCH) as usize).clamp(1, len);
    let pitch = w / bins as f32;
    let x_of = |k: usize| k as f32 / len as f32 * w;
    let median_ms = analysis.summary().median_interval_ms;
    let spike_threshold = median_ms.map_or(25.0, |m| (m * 2.5).max(25.0));

    let total_h = INTERVAL_LANE_H + ACTIVITY_LANE_H + 4.0;
    let mut track = (actions.scrub_drag)(
        el().key("runecap-scrub-track")
            .w(w)
            .h(total_h)
            .radius(4.0)
            .fill(oklch(0.145, 0.004, 265.0))
            .border(0.5, Color::WHITE.alpha(0.08))
            .role("slider")
            .label("Timeline frame scrubber"),
    );

    // Budget reference lines on the interval lane: 16.67 ms (60 Hz) and 8.33 ms (120 Hz).
    for (budget_ms, alpha, key) in [
        (16.67f32, 0.16, "runecap-budget-60"),
        (8.33f32, 0.10, "runecap-budget-120"),
    ] {
        let frac = (budget_ms / MAX_INTERVAL_SCALE_MS).clamp(0.0, 1.0);
        let y = INTERVAL_LANE_H - 2.0 - (INTERVAL_LANE_H - 4.0) * frac;
        track = track.child(
            el().key(key)
                .absolute(0.0, y)
                .size(w, 0.5)
                .fill(Color::WHITE.alpha(alpha)),
        );
    }

    // Lane divider.
    track = track.child(
        el().key("runecap-lane-sep")
            .absolute(0.0, INTERVAL_LANE_H + 1.5)
            .size(w, 0.5)
            .fill(Color::WHITE.alpha(0.08)),
    );

    let act_top = INTERVAL_LANE_H + 4.0;
    let log_full = (1.0 + FULL_MOVE_PT).ln();
    for b in 0..bins {
        let start = b * len / bins;
        let end = ((b + 1) * len / bins).max(start + 1).min(len);

        // Top lane: max observed frame interval in this bin (idle gaps rendered distinctly).
        let mut max_active_ms = 0.0f32;
        let mut has_idle_gap = false;
        let mut most_move = 0.0f32;
        let mut has_jump = false;
        for k in start..end {
            if let Some(dt) = analysis.frame_interval_ms(k) {
                if dt >= IDLE_GAP_THRESHOLD_MS {
                    has_idle_gap = true;
                } else {
                    max_active_ms = max_active_ms.max(dt);
                }
            }
            most_move = most_move.max(analysis.frame_activity(k));
            has_jump |= analysis.frame_has_jump(k);
        }

        let bar_x = b as f32 * pitch;
        let bar_w = (pitch - 1.0).max(1.0);

        if max_active_ms > 0.0 || has_idle_gap {
            let (frac, color) = if max_active_ms > spike_threshold {
                (
                    (max_active_ms / MAX_INTERVAL_SCALE_MS).clamp(0.18, 1.0),
                    jump_color(),
                )
            } else if max_active_ms > 0.0 {
                (
                    (max_active_ms / MAX_INTERVAL_SCALE_MS).clamp(0.10, 1.0),
                    selected_color().alpha(0.65),
                )
            } else {
                (0.95, idle_gap_color().alpha(0.55))
            };
            let h = 2.0 + (INTERVAL_LANE_H - 4.0) * frac;
            track = track.child(
                el().key(format!("runecap-dt-bin-{b}"))
                    .absolute(bar_x, INTERVAL_LANE_H - 1.0 - h)
                    .size(bar_w, h)
                    .radius(1.0)
                    .fill(color),
            );
        }

        if most_move > 0.0 || has_jump {
            let level = ((1.0 + most_move).ln() / log_full).clamp(0.10, 1.0);
            let h = 2.0 + (ACTIVITY_LANE_H - 4.0) * level;
            let color = if has_jump {
                jump_color()
            } else {
                moved_color().alpha(0.35 + 0.65 * level)
            };
            track = track.child(
                el().key(format!("runecap-mv-bin-{b}"))
                    .absolute(bar_x, act_top + ACTIVITY_LANE_H - 1.0 - h)
                    .size(bar_w, h)
                    .radius(1.0)
                    .fill(color),
            );
        }
    }

    // Perf observation pins along the divider.
    for (idx, obs) in analysis.runecap().perf_observations.iter().enumerate() {
        if let Some(local) = analysis.local_frame_index(u64::from(obs.frame_index)) {
            let px = (x_of(local) + x_of(local + 1)) * 0.5 - 1.5;
            track = track.child(
                el().key(format!("runecap-perf-pin-{idx}"))
                    .absolute(px.clamp(0.0, w - 3.0), INTERVAL_LANE_H - 1.0)
                    .size(3.0, 5.0)
                    .radius(1.0)
                    .fill(perf_color()),
            );
        }
    }

    // First suspicious frame marker pin (when retained).
    if let Some(target) = &analysis.initial_focus().target
        && let Some(local) = target.retained_frame
    {
        let sx = (x_of(local) + x_of(local + 1)) * 0.5 - 1.0;
        track = track.child(
            el().key("runecap-first-bad-pin")
                .absolute(sx.clamp(0.0, w - 2.0), 0.0)
                .size(2.0, total_h)
                .fill(jump_color().alpha(0.8)),
        );
    }

    // Current playhead needle.
    let head_x = ((x_of(loaded.frame) + x_of(loaded.frame + 1)) * 0.5 - 1.0).clamp(0.0, w - 2.0);
    track.child(
        el().key("runecap-playhead")
            .absolute(head_x, 0.0)
            .size(2.0, total_h)
            .fill(Color::WHITE),
    )
}

fn build_transport_bar(loaded: &LoadedViewer, actions: &ViewerActions<'_>) -> El {
    let t = tok::theme(true);
    let analysis = &loaded.analysis;
    let count = analysis.retained_frame_count();
    let playing = matches!(loaded.playback, PlaybackState::Playing { .. });

    let play_btn = (actions.toggle_play)(small_btn(
        "runecap-play",
        if playing { "Pause" } else { "Play" },
        playing,
    ));
    let prev_btn = (actions.step_prev)(small_btn("runecap-prev", "Prev", false));
    let next_btn = (actions.step_next)(small_btn("runecap-next", "Next", false));
    let cadence_btn =
        (actions.cycle_cadence)(small_btn("runecap-cadence", loaded.cadence.label(), false));

    let readout = if count == 0 {
        "0 timeline frames".to_owned()
    } else {
        let obs = analysis.observed_frame_index(loaded.frame);
        let rel_ms = analysis
            .runecap()
            .timeline_frames
            .get(loaded.frame)
            .map_or(0.0, |f| f.rel_ms);
        match analysis.frame_interval_ms(loaded.frame) {
            Some(ms) if ms >= IDLE_GAP_THRESHOLD_MS => format!(
                "frame {}/{}  ·  obs #{obs}  ·  {rel_ms:+.1} ms  ·  idle {ms:.0} ms",
                loaded.frame + 1,
                count
            ),
            Some(ms) => format!(
                "frame {}/{}  ·  obs #{obs}  ·  {rel_ms:+.1} ms  ·  dt {ms:.2} ms",
                loaded.frame + 1,
                count
            ),
            None => format!(
                "frame {}/{}  ·  obs #{obs}  ·  {rel_ms:+.1} ms  ·  dt —",
                loaded.frame + 1,
                count
            ),
        }
    };

    row()
        .key("runecap-transport")
        .w_full()
        .h(24.0)
        .center_y()
        .gap(6.0)
        .child(play_btn)
        .child(prev_btn)
        .child(next_btn)
        .child(cadence_btn)
        .child(text(readout).font(type_::MONO_CAPTION.mono()).color(t.text))
        .child(spacer())
        .child(
            text("Space play  ·  ←→ step  ·  Alt+←→ suspicious  ·  J first bad  ·  1/2/3 tabs")
                .font(type_::LABEL)
                .color(t.text_secondary),
        )
}

#[doc(hidden)] pub fn small_btn(key: &'static str, label: &str, active: bool) -> El {
    let t = tok::theme(true);
    let fill = if active {
        selected_color().alpha(0.24)
    } else {
        t.card
    };
    let border = if active {
        selected_color().alpha(0.75)
    } else {
        t.card_border
    };
    row()
        .key(key)
        .h(22.0)
        .px(8.0)
        .center_y()
        .radius(radius::SM)
        .fill(fill)
        .border(0.5, border)
        .hover(t.hover)
        .press(t.press)
        .role("button")
        .label(label)
        .child(text(label).font(type_::LABEL).color(t.text))
}
