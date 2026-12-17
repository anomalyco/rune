//! Security regression tests verifying auto-sized (no explicit width/height constraint) revealed
//! `.secure()` fields and labels do not leak secret character count or line count through
//! `FrameSnapshot` box/background/border/outline/clip/caret/text geometry OR through surrounding
//! container / following-sibling positions, while preserving live on-screen revealed sizing for
//! interactive rendering.

use super::secure_redaction_tests::{
    INTER, assert_valid_masked_run, assert_zero_leak, runs_for, snapshot_to_json,
};
use crate::edit::MULTILINE_SECURE_MASK;
use crate::text::{FontConfig, TextSystem};
use crate::{
    Color, Cx, El, Env, FrameSnapshot, GrowthSpec, PaintCommand, Runtime, TextEdit, TextStyle, col,
    row, text, text_input,
};

fn inter_ts() -> TextSystem {
    TextSystem::with_config(FontConfig::new().fonts(&[INTER]).system_fonts(false))
}

fn assert_balanced(snap: &FrameSnapshot) {
    let mut depth: i32 = 0;
    for (idx, cmd) in snap.commands.iter().enumerate() {
        match cmd {
            PaintCommand::PushTransform(_)
            | PaintCommand::PushClip(_)
            | PaintCommand::PushOpacityGroup(_) => depth += 1,
            PaintCommand::Pop => {
                depth -= 1;
                assert!(depth >= 0, "unmatched Pop at command index {idx}");
            }
            _ => {}
        }
    }
    assert_eq!(depth, 0, "unclosed Push* commands remaining: depth={depth}");
}

fn node_local_size<S: 'static>(rt: &Runtime<S>, key: &str) -> (f32, f32) {
    let n = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node with key {key:?}"));
    (n.local.w, n.local.h)
}

fn node_target_rect<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node with key {key:?}"))
        .target
}

fn surface_fill_rect(snap: &FrameSnapshot, key: &str) -> [f32; 4] {
    snap.commands
        .iter()
        .find_map(|c| match c {
            PaintCommand::Fill { key: Some(k), role: "surface", shape, .. } if k.as_ref() == key => {
                Some(shape.rect)
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing surface Fill command for key {key:?}"))
}

#[test]
fn auto_sized_revealed_secure_field_hides_secret_length_in_snapshot_geometry() {
    const SHORT_SECRET: &str = "iii";
    const LONG_SECRET: &str = "nineteen-char-pass!";
    assert_eq!(SHORT_SECRET.chars().count(), 3);
    assert_eq!(LONG_SECRET.chars().count(), 19);

    const BG: Color = Color { r: 0.15, g: 0.16, b: 0.2, a: 1.0 };
    const BORDER: Color = Color { r: 0.45, g: 0.5, b: 0.6, a: 1.0 };
    const OUTLINE: Color = Color { r: 0.3, g: 0.6, b: 0.9, a: 1.0 };

    struct State {
        field: TextEdit,
    }

    // Auto-sized revealed single-line secure field inside a fixed-size row (no `.w()` or `.size()`).
    fn row_view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        row().size(320.0, 80.0).items_start().child(
            text_input(&s.field, style)
                .key("pw")
                .single_line()
                .secure()
                .revealed(true)
                .padding(6.0)
                .fill(BG)
                .border(1.0, BORDER)
                .outline(1.0, 2.0, OUTLINE)
                .radius(6.0)
                .clip_rounded(6.0)
                .on_edit(|st: &mut State| &mut st.field),
        )
    }

    let make_row = |secret: &str, pos: usize| {
        let mut field = TextEdit::new(secret).secure().revealed(true);
        field.focused = true;
        field.set_selection(pos, pos);
        let mut rt = Runtime::with_text(
            State { field },
            row_view,
            (320.0, 80.0),
            Env::new(true, 1.0),
            inter_ts(),
        );
        rt.window_focus(true);
        rt
    };

    let mut rt_short = make_row(SHORT_SECRET, 1);
    let mut rt_long = make_row(LONG_SECRET, 15);

    // 1. Cold `frame_snapshot` emits identical full serialized JSON for 3-char vs 19-char secrets.
    let snap_short = rt_short.frame_snapshot(0.0).snapshot;
    let snap_long = rt_long.frame_snapshot(0.0).snapshot;
    assert_balanced(&snap_short);
    assert_balanced(&snap_long);
    assert_zero_leak(&snap_short, &[], &[SHORT_SECRET]);
    assert_zero_leak(&snap_long, &[], &[LONG_SECRET, "nineteen", "pass!"]);
    assert_eq!(rt_short.core().text.atlas.rasterized(), 0);
    assert_eq!(rt_long.core().text.atlas.rasterized(), 0);
    assert_eq!(rt_short.core().text.cached_layout_count(), 0);
    assert_eq!(rt_long.core().text.cached_layout_count(), 0);

    // Non-vacuous check: live on-screen layout STILL fits the revealed plaintext width so the user
    // can read and edit the revealed password on screen.
    let (live_w_short, _) = node_local_size(&rt_short, "pw");
    let (live_w_long, _) = node_local_size(&rt_long, "pw");
    assert!(
        live_w_long - live_w_short > 40.0,
        "expected auto-sized live layout width to differ between 3-char ({live_w_short}) and 19-char ({live_w_long}) revealed secrets"
    );

    // Non-vacuous check: snapshot actually contains surface Fill, Border, Outline, PushClip, Text,
    // and Caret commands on the auto-sized secure field.
    for snap in [&snap_short, &snap_long] {
        assert!(snap.commands.iter().any(|c| matches!(c, PaintCommand::Fill { key: Some(k), role: "surface", .. } if k.as_ref() == "pw")));
        assert!(snap.commands.iter().any(|c| matches!(c, PaintCommand::Border { .. })));
        assert!(snap.commands.iter().any(|c| matches!(c, PaintCommand::Outline { .. })));
        assert!(snap.commands.iter().any(|c| matches!(c, PaintCommand::PushClip(_))));
        assert!(snap.commands.iter().any(|c| matches!(c, PaintCommand::Caret { .. })));
        let runs = runs_for(snap, "pw");
        assert_eq!(runs.len(), 1);
        assert_valid_masked_run(runs[0], MULTILINE_SECURE_MASK);
    }
    assert_eq!(snapshot_to_json(&snap_short), snapshot_to_json(&snap_long));

    // 2. Running a live `frame` first (preserving live revealed rendering) and then `frame_snapshot`
    //    must STILL emit identical full serialized JSON with zero new atlas writes.
    let _ = rt_short.frame(0.0);
    let _ = rt_long.frame(0.0);
    let (live_w_short_after, _) = node_local_size(&rt_short, "pw");
    let (live_w_long_after, _) = node_local_size(&rt_long, "pw");
    assert!(live_w_long_after - live_w_short_after > 40.0);
    let ras_short = rt_short.core().text.atlas.rasterized();
    let ras_long = rt_long.core().text.atlas.rasterized();
    let snap_short2 = rt_short.frame_snapshot(1.0 / 60.0).snapshot;
    let snap_long2 = rt_long.frame_snapshot(1.0 / 60.0).snapshot;
    assert_eq!(rt_short.core().text.atlas.rasterized(), ras_short);
    assert_eq!(rt_long.core().text.atlas.rasterized(), ras_long);
    assert_eq!(snapshot_to_json(&snap_short2), snapshot_to_json(&snap_long2));

    // 3. Non-empty selections on auto-sized revealed fields also emit identical snapshot JSON.
    rt_short.update(|s, _| s.field.set_selection(0, 2));
    rt_long.update(|s, _| s.field.set_selection(2, 17));
    let sel_short = rt_short.frame_snapshot(1.0 / 60.0).snapshot;
    let sel_long = rt_long.frame_snapshot(1.0 / 60.0).snapshot;
    assert_eq!(snapshot_to_json(&sel_short), snapshot_to_json(&sel_long));
}

#[test]
fn auto_sized_centered_multiline_and_label_revealed_secure_nodes_match_snapshot_json() {
    const SHORT_SECRET: &str = "iii";
    const LONG_SECRET: &str = "nineteen-char-pass!";
    const MULTI_LONG: &str = "line-one\nline-two\nline-3!";

    const BG: Color = Color { r: 0.18, g: 0.2, b: 0.24, a: 1.0 };
    const BORDER: Color = Color { r: 0.5, g: 0.55, b: 0.65, a: 1.0 };

    struct State {
        field: TextEdit,
        multi: TextEdit,
        label: String,
    }

    // Tests centered auto-sized single-line input (verifying `r[0]` does not leak live width),
    // auto-sized multi-line input (verifying height does not leak line count), and auto-sized
    // revealed `.secure()` read-only text label.
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col()
            .size(320.0, 220.0)
            .child(
                col().size(320.0, 60.0).items_center().child(
                    text_input(&s.field, style)
                        .key("centered_pw")
                        .single_line()
                        .secure()
                        .revealed(true)
                        .padding(6.0)
                        .fill(BG)
                        .border(1.0, BORDER)
                        .on_edit(|st: &mut State| &mut st.field),
                ),
            )
            .child(
                col().size(320.0, 100.0).items_start().child(
                    text_input(&s.multi, style)
                        .key("multi_pw")
                        .secure()
                        .revealed(true)
                        .padding(6.0)
                        .fill(BG)
                        .border(1.0, BORDER)
                        .on_edit(|st: &mut State| &mut st.multi),
                ),
            )
            .child(
                col().size(320.0, 60.0).items_start().child(
                    text(&s.label)
                        .key("sec_label")
                        .font(style)
                        .secure()
                        .revealed(true)
                        .padding(6.0)
                        .fill(BG)
                        .border(1.0, BORDER),
                ),
            )
    }

    let make = |single: &str, multi: &str, label: &str| {
        let mut field = TextEdit::new(single).secure().revealed(true);
        field.focused = true;
        let multi_edit = TextEdit::new(multi).secure().revealed(true);
        let mut rt = Runtime::with_text(
            State { field, multi: multi_edit, label: label.to_owned() },
            view,
            (320.0, 220.0),
            Env::new(true, 1.0),
            inter_ts(),
        );
        rt.window_focus(true);
        rt
    };

    let mut rt_short = make(SHORT_SECRET, SHORT_SECRET, SHORT_SECRET);
    let mut rt_long = make(LONG_SECRET, MULTI_LONG, LONG_SECRET);

    let snap_short = rt_short.frame_snapshot(0.0).snapshot;
    let snap_long = rt_long.frame_snapshot(0.0).snapshot;
    assert_balanced(&snap_short);
    assert_balanced(&snap_long);
    assert_zero_leak(&snap_short, &[], &[SHORT_SECRET]);
    assert_zero_leak(&snap_long, &[], &[LONG_SECRET, "nineteen", "line-one", "line-two"]);
    assert_eq!(rt_short.core().text.atlas.rasterized(), 0);
    assert_eq!(rt_long.core().text.atlas.rasterized(), 0);
    assert_eq!(rt_short.core().text.cached_layout_count(), 0);
    assert_eq!(rt_long.core().text.cached_layout_count(), 0);

    // Non-vacuous: live layout widths and multi-line height truly differ on screen.
    let (cw_s, _) = node_local_size(&rt_short, "centered_pw");
    let (cw_l, _) = node_local_size(&rt_long, "centered_pw");
    let (_, mh_s) = node_local_size(&rt_short, "multi_pw");
    let (_, mh_l) = node_local_size(&rt_long, "multi_pw");
    let (lw_s, _) = node_local_size(&rt_short, "sec_label");
    let (lw_l, _) = node_local_size(&rt_long, "sec_label");
    assert!(cw_l - cw_s > 40.0);
    assert!(mh_l - mh_s > 20.0);
    assert!(lw_l - lw_s > 40.0);

    // Snapshot JSON is identical across all three auto-sized revealed secure nodes!
    for key in ["centered_pw", "multi_pw", "sec_label"] {
        assert_valid_masked_run(runs_for(&snap_short, key)[0], MULTILINE_SECURE_MASK);
        assert_valid_masked_run(runs_for(&snap_long, key)[0], MULTILINE_SECURE_MASK);
    }
    assert_eq!(snapshot_to_json(&snap_short), snapshot_to_json(&snap_long));
}

#[test]
fn auto_sized_revealed_secure_field_in_flex_row_hides_secret_length_from_following_siblings() {
    const SHORT_SECRET: &str = "iii";
    const LONG_SECRET: &str = "nineteen-char-pass!";
    const MULTI_LONG: &str = "line-one\nline-two\nline-3!";
    assert_eq!(SHORT_SECRET.chars().count(), 3);
    assert_eq!(LONG_SECRET.chars().count(), 19);

    const BG: Color = Color { r: 0.15, g: 0.16, b: 0.2, a: 1.0 };
    const BORDER: Color = Color { r: 0.45, g: 0.5, b: 0.6, a: 1.0 };
    const BADGE_BG: Color = Color { r: 0.22, g: 0.45, b: 0.72, a: 1.0 };
    const WRAP_BG: Color = Color { r: 0.2, g: 0.24, b: 0.28, a: 1.0 };

    struct State {
        field: TextEdit,
        multi: TextEdit,
    }

    // Flex row containing an auto-sized revealed `.secure()` input followed by:
    //  1) a fixed-size sibling badge box (`after_box`),
    //  2) a plain sibling text (`after_text`), and
    //  3) a flex-grow wrapping sibling text (`after_wrap`) whose wrap width depends on the
    //     preceding secure field's width.
    // Below it, a flex col containing an auto-sized multi-line revealed `.secure()` input
    // followed by a sibling box (`below_box`) whose `y` depends on the secret's line count.
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col()
            .size(460.0, 220.0)
            .gap(8.0)
            .child(
                row()
                    .size(460.0, 80.0)
                    .gap(8.0)
                    .items_start()
                    .child(
                        text_input(&s.field, style)
                            .key("pw")
                            .single_line()
                            .secure()
                            .revealed(true)
                            .padding(6.0)
                            .fill(BG)
                            .border(1.0, BORDER)
                            .on_edit(|st: &mut State| &mut st.field),
                    )
                    .child(col().key("after_box").size(24.0, 24.0).fill(BADGE_BG))
                    .child(text("Show").key("after_text").font(style))
                    .child(
                        text("Remaining row copy wraps here cleanly")
                            .key("after_wrap")
                            .font(style)
                            .wrap()
                            .grow(1.0)
                            .min_w(0.0)
                            .fill(WRAP_BG),
                    ),
            )
            .child(
                col()
                    .size(460.0, 120.0)
                    .gap(6.0)
                    .items_start()
                    .child(
                        text_input(&s.multi, style)
                            .key("multi_pw")
                            .secure()
                            .revealed(true)
                            .padding(6.0)
                            .fill(BG)
                            .border(1.0, BORDER)
                            .on_edit(|st: &mut State| &mut st.multi),
                    )
                    .child(col().key("below_box").size(40.0, 18.0).fill(BADGE_BG)),
            )
    }

    let make = |single: &str, multi: &str, pos: usize| {
        let mut field = TextEdit::new(single).secure().revealed(true);
        field.focused = true;
        field.set_selection(pos, pos);
        let multi_edit = TextEdit::new(multi).secure().revealed(true);
        let mut rt = Runtime::with_text(
            State { field, multi: multi_edit },
            view,
            (460.0, 220.0),
            Env::new(true, 1.0),
            inter_ts(),
        );
        rt.window_focus(true);
        rt
    };

    let mut rt_short = make(SHORT_SECRET, SHORT_SECRET, 1);
    let mut rt_long = make(LONG_SECRET, MULTI_LONG, 15);

    let snap_short = rt_short.frame_snapshot(0.0).snapshot;
    let snap_long = rt_long.frame_snapshot(0.0).snapshot;
    assert_balanced(&snap_short);
    assert_balanced(&snap_long);
    assert_zero_leak(&snap_short, &[], &[SHORT_SECRET]);
    assert_zero_leak(&snap_long, &[], &[LONG_SECRET, "nineteen", "line-one", "line-two"]);
    assert_eq!(rt_short.core().text.atlas.rasterized(), 0);
    assert_eq!(rt_long.core().text.atlas.rasterized(), 0);

    // Non-vacuous check: live on-screen rendering STILL measures the revealed text cleanly, so
    // the following flex-row sibling's live `x` and flex-col sibling's live `y` truly shift!
    let live_after_x_short = node_target_rect(&rt_short, "after_box")[0];
    let live_after_x_long = node_target_rect(&rt_long, "after_box")[0];
    assert!(
        live_after_x_long - live_after_x_short > 40.0,
        "expected live flex-row sibling x to shift with revealed secret width ({live_after_x_short} vs {live_after_x_long})"
    );
    let live_below_y_short = node_target_rect(&rt_short, "below_box")[1];
    let live_below_y_long = node_target_rect(&rt_long, "below_box")[1];
    assert!(
        live_below_y_long - live_below_y_short > 20.0,
        "expected live flex-col sibling y to shift with revealed multi-line height ({live_below_y_short} vs {live_below_y_long})"
    );

    // Following siblings' snapshot coordinates and full serialized FrameSnapshot JSON MUST be
    // byte-for-byte identical between 3-char and 19-char (and multi-line) secrets!
    assert_eq!(
        surface_fill_rect(&snap_short, "after_box"),
        surface_fill_rect(&snap_long, "after_box"),
        "following flex-row sibling box x must not leak revealed secret width"
    );
    assert_eq!(
        runs_for(&snap_short, "after_text")[0].baseline_origin,
        runs_for(&snap_long, "after_text")[0].baseline_origin,
        "following flex-row sibling text origin must not leak revealed secret width"
    );
    assert_eq!(
        surface_fill_rect(&snap_short, "below_box"),
        surface_fill_rect(&snap_long, "below_box"),
        "following flex-col sibling box y must not leak revealed secret line count"
    );
    let json_short = serde_json::to_string(&snapshot_to_json(&snap_short)).expect("serialize short");
    let json_long = serde_json::to_string(&snapshot_to_json(&snap_long)).expect("serialize long");
    assert_eq!(json_short, json_long);

    // Live `frame()` followed by `frame_snapshot()` preserves live sibling layout while keeping
    // serialized snapshot JSON byte-for-byte identical with zero new atlas writes.
    let _ = rt_short.frame(0.0);
    let _ = rt_long.frame(0.0);
    assert!(node_target_rect(&rt_long, "after_box")[0] - node_target_rect(&rt_short, "after_box")[0] > 40.0);
    let ras_short = rt_short.core().text.atlas.rasterized();
    let ras_long = rt_long.core().text.atlas.rasterized();
    let snap_short2 = rt_short.frame_snapshot(1.0 / 60.0).snapshot;
    let snap_long2 = rt_long.frame_snapshot(1.0 / 60.0).snapshot;
    assert_eq!(rt_short.core().text.atlas.rasterized(), ras_short);
    assert_eq!(rt_long.core().text.atlas.rasterized(), ras_long);
    assert_eq!(
        serde_json::to_string(&snapshot_to_json(&snap_short2)).expect("serialize short2"),
        serde_json::to_string(&snapshot_to_json(&snap_long2)).expect("serialize long2")
    );
}

#[test]
fn growth_row_revealed_secure_field_masks_row_height_and_restores_live_paint_state() {
    const SHORT_SECRET: &str = "iii";
    const MULTI_LONG: &str = "line-one\nline-two\nline-3!";

    const STACK_BG: Color = Color { r: 0.1, g: 0.12, b: 0.15, a: 1.0 };
    const ROW_BG: Color = Color { r: 0.16, g: 0.19, b: 0.24, a: 1.0 };
    const FIELD_BG: Color = Color { r: 0.2, g: 0.22, b: 0.28, a: 1.0 };
    const BORDER: Color = Color { r: 0.45, g: 0.5, b: 0.6, a: 1.0 };
    const BADGE_BG: Color = Color { r: 0.22, g: 0.45, b: 0.72, a: 1.0 };

    struct State {
        multi: TextEdit,
        after_h: f32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col().size(360.0, 240.0).child(
            col()
                .key("stack")
                .w_full()
                .gap(6.0)
                .fill(STACK_BG)
                .growth(GrowthSpec::default())
                .child(
                    col()
                        .key("secret_row")
                        .w_full()
                        .fill(ROW_BG)
                        .clip_y()
                        .items_start()
                        .child(
                            text_input(&s.multi, style)
                                .key("multi_pw")
                                .secure()
                                .revealed(true)
                                .padding(6.0)
                                .fill(FIELD_BG)
                                .border(1.0, BORDER)
                                .on_edit(|st: &mut State| &mut st.multi),
                        ),
                )
                .child(col().key("after_row").w_full().h(s.after_h).fill(BADGE_BG)),
        )
    }

    let make = |secret: &str| {
        let multi = TextEdit::new(secret).secure().revealed(true);
        Runtime::with_text(State { multi, after_h: 16.0 }, view, (360.0, 240.0), Env::new(true, 1.0), inter_ts())
    };

    let node_idx = |rt: &Runtime<State>, key: &str| {
        rt.core()
            .tree
            .nodes
            .iter()
            .position(|n| n.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing node with key {key:?}"))
    };

    let inh_summary = |rt: &Runtime<State>| {
        rt.core()
            .paint
            .inh_scratch
            .iter()
            .map(|h| {
                let m = rt.core().paint.inh_mod_of(h);
                (
                    h.opacity,
                    m.paint_opacity,
                    m.hit_opacity,
                    m.scale,
                    h.dx,
                    h.dy,
                    rt.core().paint.inh_clip_of(h),
                    rt.core().paint.inh_paint_clip_of(h),
                    h.cold,
                    m.turn,
                    h.rigid,
                    h.flags,
                )
            })
            .collect::<Vec<_>>()
    };

    let mut rt_short = make(SHORT_SECRET);
    let mut rt_long = make(MULTI_LONG);

    // 1. Run a live frame and animate `after_row` so growth rows actively populate `row_dy`/`row_h`.
    let _ = rt_short.frame(0.0);
    let _ = rt_long.frame(0.0);
    rt_short.update(|s, _| s.after_h = 24.0);
    rt_long.update(|s, _| s.after_h = 24.0);
    let _ = rt_short.frame(1.0 / 60.0);
    let _ = rt_long.frame(1.0 / 60.0);

    let stack_s = node_idx(&rt_short, "stack");
    let stack_l = node_idx(&rt_long, "stack");
    let row_s = node_idx(&rt_short, "secret_row");
    let row_l = node_idx(&rt_long, "secret_row");

    // Non-vacuous check: growth rows are active and live `row_h` reflects revealed multi-line height.
    let live_row_h_s = rt_short.core().paint.row_h_at(row_s);
    let live_row_h_l = rt_long.core().paint.row_h_at(row_l);
    let live_stack_h_s = rt_short.core().paint.row_h_at(stack_s);
    let live_stack_h_l = rt_long.core().paint.row_h_at(stack_l);
    assert!(live_row_h_s >= 0.0 && live_row_h_l >= 0.0, "expected active growth row_h");
    assert!(
        live_row_h_l - live_row_h_s > 20.0,
        "expected live growth row_h to differ ({live_row_h_s} vs {live_row_h_l})"
    );
    assert!(
        live_stack_h_l - live_stack_h_s > 20.0,
        "expected live growth stack row_h to differ ({live_stack_h_s} vs {live_stack_h_l})"
    );
    assert!(node_target_rect(&rt_long, "after_row")[1] - node_target_rect(&rt_short, "after_row")[1] > 20.0);

    // Snapshot live paint buffers prior to `frame_snapshot(0.0)` to prove clean restoration.
    let before_row_h_l = rt_long.core().paint.row_h.clone();
    let before_row_dy_l = rt_long.core().paint.row_dy.clone();
    let before_inh_l = inh_summary(&rt_long);
    let before_inh_cold_len_l = rt_long.core().paint.inh_cold.len();
    let ras_short = rt_short.core().text.atlas.rasterized();
    let ras_long = rt_long.core().text.atlas.rasterized();

    // 2. `frame_snapshot` must mask growth-row `row_h`/`row_dy` so stack, secret_row, and
    //    after_row emit byte-for-byte identical snapshot JSON with zero new atlas writes.
    let snap_short = rt_short.frame_snapshot(0.0).snapshot;
    let snap_long = rt_long.frame_snapshot(0.0).snapshot;
    assert_balanced(&snap_short);
    assert_balanced(&snap_long);
    assert_zero_leak(&snap_short, &[], &[SHORT_SECRET]);
    assert_zero_leak(&snap_long, &[], &[MULTI_LONG, "line-one", "line-two", "line-3!"]);
    assert_eq!(rt_short.core().text.atlas.rasterized(), ras_short);
    assert_eq!(rt_long.core().text.atlas.rasterized(), ras_long);
    assert_eq!(surface_fill_rect(&snap_short, "stack"), surface_fill_rect(&snap_long, "stack"));
    assert_eq!(
        surface_fill_rect(&snap_short, "secret_row"),
        surface_fill_rect(&snap_long, "secret_row")
    );
    assert_eq!(
        surface_fill_rect(&snap_short, "after_row"),
        surface_fill_rect(&snap_long, "after_row")
    );
    assert_eq!(
        serde_json::to_string(&snapshot_to_json(&snap_short)).expect("serialize growth short"),
        serde_json::to_string(&snapshot_to_json(&snap_long)).expect("serialize growth long")
    );

    // 3. Live `inh_scratch`, `inh_cold`, `row_dy`, and `row_h` must be restored verbatim after
    //    the scratch masked snapshot pass (non-vacuous: `secret_row`'s live clip bottom exceeds
    //    its masked snapshot bottom by > 20pt).
    let masked_row_rect = surface_fill_rect(&snap_long, "secret_row");
    let masked_row_bottom = masked_row_rect[1] + masked_row_rect[3];
    let restored_clip_bot = rt_long.core().paint.inh_clip_of(&rt_long.core().paint.inh_scratch[row_l])[3];
    assert!(
        restored_clip_bot - masked_row_bottom > 20.0,
        "expected restored live inh_scratch clip bottom ({restored_clip_bot}) to exceed masked snapshot bottom ({masked_row_bottom})",
    );
    assert_eq!(rt_long.core().paint.row_h, before_row_h_l, "live row_h must be restored");
    assert_eq!(rt_long.core().paint.row_dy, before_row_dy_l, "live row_dy must be restored");
    assert_eq!(inh_summary(&rt_long), before_inh_l, "live inh_scratch must be restored");
    assert_eq!(
        rt_long.core().paint.inh_cold.len(),
        before_inh_cold_len_l,
        "live inh_cold must be restored"
    );

    // 4. Mid-growth transition (active spring `row_dy`/`row_h`/`row_mask` on one runtime vs
    //    settled on the other) must STILL produce byte-for-byte identical snapshot JSON.
    let mut rt_growing = make(SHORT_SECRET);
    rt_growing.update(|s, _| s.after_h = 24.0);
    let _ = rt_growing.frame(0.0);
    rt_growing.update(|s, _| s.multi = TextEdit::new(MULTI_LONG).secure().revealed(true));
    let _ = rt_growing.frame(1.0 / 60.0);
    let _ = rt_short.frame(1.0 / 60.0);
    let snap_settled = rt_short.frame_snapshot(0.0).snapshot;
    let snap_growing = rt_growing.frame_snapshot(0.0).snapshot;
    assert_balanced(&snap_growing);
    assert_zero_leak(&snap_growing, &[], &[MULTI_LONG, "line-one", "line-two", "line-3!"]);
    assert_eq!(
        serde_json::to_string(&snapshot_to_json(&snap_settled)).expect("serialize settled"),
        serde_json::to_string(&snapshot_to_json(&snap_growing)).expect("serialize growing")
    );
}
