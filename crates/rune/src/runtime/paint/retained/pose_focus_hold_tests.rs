//! Regression tests for `can_pose_only_frame()` on focused windows (active vs eligible caret
//! blink) and sustained `PoseOnly` wheel gestures spanning beyond `HAND_HOLD` (100 ms), plus
//! desktop GPU pixel parity against the non-retained full render path.

use std::cell::Cell;

use crate::present::{
    PopulatedRange, PoseRejectReason, RetainedLayerId, RetainedLayerSpec, ScrollConfig,
};
use crate::render::pose::StagedPoseOp;
use crate::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};
use crate::{Color, Cx, El, Env, Runtime, ScrollSpec, TextEdit, TextStyle, col, el, text, text_input};

const BG: Color = Color { r: 0.08, g: 0.10, b: 0.14, a: 1.0 };
const HEADER: Color = Color { r: 0.15, g: 0.18, b: 0.24, a: 1.0 };
const ROW_A: Color = Color { r: 0.22, g: 0.28, b: 0.38, a: 1.0 };
const ROW_B: Color = Color { r: 0.18, g: 0.24, b: 0.34, a: 1.0 };
const ACCENT: Color = Color { r: 0.20, g: 0.52, b: 0.90, a: 1.0 };

struct ListState {
    retained: bool,
    with_input: bool,
    draft: TextEdit,
    views: Cell<u32>,
}

impl ListState {
    fn new(retained: bool, with_input: bool) -> Self {
        Self {
            retained,
            with_input,
            draft: TextEdit::new("hello"),
            views: Cell::new(0),
        }
    }
}

fn list_view(s: &ListState, _: &mut Cx<ListState>) -> El {
    s.views.set(s.views.get() + 1);
    let rows = (0..60).map(|i| {
        let bg = if i % 2 == 0 { ROW_A } else { ROW_B };
        el().key(format!("row-{i}"))
            .size(280.0, 32.0)
            .fill(bg)
            .child(
                el().key(format!("dot-{i}"))
                    .absolute(8.0, 8.0)
                    .size(16.0, 16.0)
                    .fill(ACCENT),
            )
            .child(
                el().key(format!("lbl-{i}"))
                    .absolute(32.0, 8.0)
                    .child(text(format!("Item {i:02} retained scroll row")).color(Color::WHITE)),
            )
    });
    let mut scroller = col()
        .key("scroller")
        .absolute(20.0, 48.0)
        .size(280.0, 200.0)
        .scroll(ScrollSpec::default())
        .gap(4.0)
        .children(rows);
    if s.retained {
        let spec = RetainedLayerSpec::new(RetainedLayerId(1))
            .with_scroll(ScrollConfig::vertical(PopulatedRange::vertical(0.0, 2160.0), 0.0));
        scroller = scroller.retained_layer(spec);
    }
    let mut root = el()
        .w_full()
        .h_full()
        .fill(BG)
        .child(
            el().key("header")
                .absolute(0.0, 0.0)
                .size(320.0, 40.0)
                .fill(HEADER),
        )
        .child(scroller);
    if s.with_input {
        root = root.child(
            el().key("input-wrap")
                .absolute(10.0, 6.0)
                .size(180.0, 28.0)
                .child(
                    text_input(&s.draft, TextStyle::new(14.0, 400.0))
                        .key("search")
                        .w_full()
                        .h_full()
                        .on_edit(|st: &mut ListState| &mut st.draft),
                ),
        );
    }
    root
}

fn arm_on_gpu(
    rt: &mut Runtime<ListState>,
    gpu: &Gpu,
    renderer: &mut Renderer,
    offscreen: &Offscreen,
    size: (u32, u32),
) {
    let (atlas_epoch, binding_epoch) = renderer.pose_epochs();
    let (plan, rev) = {
        let bridge = rt.core().paint.present.as_deref().expect("present bridge");
        let frame = bridge.latest_frame().expect("latest frame");
        let (_, plan) = bridge
            .plan_arm_single_layer(&frame, [size.0, size.1], atlas_epoch, binding_epoch)
            .expect("plan arm single layer");
        (plan, bridge.base_stream_rev())
    };
    renderer.stage_pose_op(
        &gpu.device,
        StagedPoseOp::ArmAndDraw {
            plan,
            base_stream_rev: rev,
        },
    );
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    let clear = rt.core().clear_color();
    crate::compose::draw_default_ui(
        renderer,
        &gpu.device,
        &gpu.queue,
        &mut enc,
        &offscreen.view,
        rt.core_mut(),
        size,
        clear,
    );
    renderer.submit(&gpu.queue, enc);
}

#[test]
fn focused_window_sustained_wheel_past_hand_hold_stays_pose_only_and_matches_plain_pixels() {
    let gpu = Gpu::headless();
    let size = (320u32, 280u32);
    let mut renderer_ret = Renderer::try_new(&gpu.device, OFFSCREEN_FORMAT).unwrap();
    let mut renderer_plain = Renderer::try_new(&gpu.device, OFFSCREEN_FORMAT).unwrap();
    let off_ret = Offscreen::new(&gpu.device, size.0, size.1);
    let off_plain = Offscreen::new(&gpu.device, size.0, size.1);

    let mut rt_ret = Runtime::new(
        ListState::new(true, false),
        list_view,
        (size.0 as f32, size.1 as f32),
        Env::default(),
    );
    let mut rt_plain = Runtime::new(
        ListState::new(false, false),
        list_view,
        (size.0 as f32, size.1 as f32),
        Env::default(),
    );
    // Simulate real focused desktop windows (`window_focused == Some(true)`), reduced motion off.
    rt_ret.set_system_reduced_motion(false);
    rt_plain.set_system_reduced_motion(false);
    rt_ret.window_focus(true);
    rt_plain.window_focus(true);
    rt_ret.frame(0.0);
    rt_plain.frame(0.0);
    rt_ret.pointer_move(100.0, 120.0);
    rt_plain.pointer_move(100.0, 120.0);

    // Wheel #1 arms GPU pose and sets `scroll_hold_wake` at `clock + HAND_HOLD (0.1 s)`.
    rt_ret.wheel(100.0, 120.0, -24.0);
    rt_plain.wheel(100.0, 120.0, -24.0);
    rt_ret.frame(0.016);
    rt_plain.frame(0.016);
    arm_on_gpu(&mut rt_ret, &gpu, &mut renderer_ret, &off_ret, size);
    assert!(
        rt_ret.core().paint.present.as_deref().unwrap().armed_pose_layer().is_some(),
        "focused window must arm GPU pose"
    );

    // Sustained 20-step wheel gesture at 16 ms cadence = 320 ms (> 3x HAND_HOLD = 100 ms).
    let views_before = rt_ret.state.views.get();
    for step in 0..20u32 {
        rt_ret.core_mut().clock += 0.016;
        rt_ret.wheel(100.0, 120.0, -18.0);
        rt_plain.wheel(100.0, 120.0, -18.0);
        rt_plain.frame(0.016);

        assert_eq!(
            rt_ret.core().can_pose_only_frame(),
            Ok(()),
            "step {step} ({} ms): focused window sustained wheel must stay PoseOnly",
            (step + 1) * 16
        );
        let (atlas_epoch, binding_epoch) = renderer_ret.pose_epochs();
        let plan = rt_ret
            .core_mut()
            .step_retained_pose_only([size.0, size.1], atlas_epoch, binding_epoch)
            .expect("step_retained_pose_only must succeed");
        renderer_ret.stage_pose_op(&gpu.device, StagedPoseOp::PoseOnly(plan));
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        let clear = rt_ret.core().clear_color();
        crate::compose::draw_default_ui(
            &mut renderer_ret,
            &gpu.device,
            &gpu.queue,
            &mut enc,
            &off_ret.view,
            rt_ret.core_mut(),
            size,
            clear,
        );
        renderer_ret.submit(&gpu.queue, enc);
        let submit = renderer_ret.take_last_pose_submit().expect("pose submit stats");
        rt_ret
            .core_mut()
            .paint
            .present
            .as_deref_mut()
            .unwrap()
            .note_pose_submit_succeeded_with_stats(plan.encoded_frame_id, submit);
    }

    assert_eq!(rt_ret.state.views.get(), views_before, "0 view rebuilds across 320 ms PoseOnly burst");
    let tel = rt_ret.present_pose_telemetry();
    assert_eq!(tel.pose_only_frames, 20);
    assert_eq!(tel.pose_only_16b_writes, 20);
    assert_eq!(tel.rejections[PoseRejectReason::UnrelatedDirtyOrCommit as usize], 0);

    let wake = rt_ret.wake_deadline().expect("scroll_hold_wake must remain armed");
    assert!(wake > rt_ret.core().clock, "scroll_hold_wake must be in the future after last wheel");

    // Draw plain non-retained frame at the exact same final scroll offset and assert 0-pixel diff.
    let mut enc_plain = gpu.device.create_command_encoder(&Default::default());
    let clear_plain = rt_plain.core().clear_color();
    crate::compose::draw_default_ui(
        &mut renderer_plain,
        &gpu.device,
        &gpu.queue,
        &mut enc_plain,
        &off_plain.view,
        rt_plain.core_mut(),
        size,
        clear_plain,
    );
    renderer_plain.submit(&gpu.queue, enc_plain);

    let px_ret = off_ret.read(&gpu.device);
    let px_plain = off_plain.read(&gpu.device);
    assert_eq!(px_ret.len(), px_plain.len());
    let mut diff_px = 0usize;
    let mut max_ch = 0u8;
    for (a, b) in px_ret.chunks_exact(4).zip(px_plain.chunks_exact(4)) {
        let m = a.iter().zip(b).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0);
        if m > 0 {
            diff_px += 1;
            max_ch = max_ch.max(m);
        }
    }
    assert_eq!(
        (diff_px, max_ch),
        (0, 0),
        "desktop GPU PoseOnly after 320 ms sustained scroll must match plain full render bit-for-bit"
    );
}

#[test]
fn unrelated_loop_wake_is_never_clobbered_by_pose_scroll_hold_and_due_caret_yields() {
    let mut rt = Runtime::new(
        ListState::new(true, true),
        list_view,
        (320.0, 280.0),
        Env::default(),
    );
    rt.set_system_reduced_motion(false);
    rt.window_focus(true);
    rt.frame(0.0);
    rt.pointer_move(100.0, 120.0);

    rt.wheel(100.0, 120.0, -20.0);
    rt.frame(0.016);
    {
        let bridge = rt.core_mut().paint.present.as_deref_mut().unwrap();
        let frame = bridge.latest_frame().unwrap();
        let (armed, _) = bridge.plan_arm_single_layer(&frame, [320, 280], 1, 1).unwrap();
        let _ = bridge.commit_armed_pose(armed);
    }

    // 1. An unrelated `loop_wake` due at `clock + 0.02` must NOT be erased when a `PoseOnly` wheel
    //    slides `scroll_hold_wake` forward to `clock + 0.10`.
    let unrelated_due = rt.core().clock + 0.02;
    rt.core_mut().motion.arm_loop_wake(unrelated_due, unrelated_due);
    rt.core_mut().clock += 0.01;
    rt.wheel(100.0, 120.0, -10.0);
    assert_eq!(
        rt.core().can_pose_only_frame(),
        Ok(()),
        "future unrelated loop_wake must still allow PoseOnly before its deadline"
    );
    rt.core_mut().clock = unrelated_due + 0.001;
    assert_eq!(
        rt.core().can_pose_only_frame(),
        Err(PoseRejectReason::UnrelatedDirtyOrCommit),
        "due unrelated loop_wake must NOT be clobbered by scroll_hold_wake sliding"
    );

    // 2. When a focused text input has an active hard-blinking caret, `PoseOnly` stays allowed
    //    between blink toggles and yields when the blink deadline comes due.
    rt.core_mut().motion.clear_loop_wake();
    rt.click("search");
    rt.frame(0.016);
    rt.wheel(100.0, 120.0, -10.0);
    rt.frame(0.016);
    {
        let bridge = rt.core_mut().paint.present.as_deref_mut().unwrap();
        let frame = bridge.latest_frame().unwrap();
        let (armed, _) = bridge.plan_arm_single_layer(&frame, [320, 280], 1, 1).unwrap();
        let _ = bridge.commit_armed_pose(armed);
    }
    if let Some((_, blink_due)) = rt.core().edit.caret_blink.due() {
        rt.wheel(100.0, 120.0, -10.0);
        assert_eq!(
            rt.core().can_pose_only_frame(),
            Ok(()),
            "between discrete caret blink toggles PoseOnly may still run"
        );
        rt.core_mut().clock = blink_due + 0.001;
        assert_eq!(
            rt.core().can_pose_only_frame(),
            Err(PoseRejectReason::UnrelatedDirtyOrCommit),
            "due hard-blink caret must yield from PoseOnly so the caret toggles on schedule"
        );
    }
}