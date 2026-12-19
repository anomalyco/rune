//! Tests for quiet in-place loop/icon patching during clamped-scroll and no-op-input frames,
//! `UploadPrefixProof` soundness across quiet patches, and `ScrollMode` hand-latch preservation
//! on clamped wheel events.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use crate::runtime::paint::PaintSlotExt as _;
use crate::el::{icon, row};
use crate::render::Instance;
use crate::runtime::types::AnimSource;
use crate::text::Icon;
use crate::{Color, Cx, Cycle, El, Env, Runtime, ScrollSpec, WheelEvent, col, el};
#[cfg(not(target_arch = "wasm32"))]
use crate::{TextStyle, text};

const DT_120: f64 = 1.0 / 120.0;

const BG_EVEN: Color = Color {
    r: 0.14,
    g: 0.16,
    b: 0.22,
    a: 1.0,
};
const BG_ODD: Color = Color {
    r: 0.18,
    g: 0.20,
    b: 0.27,
    a: 1.0,
};
const ACCENT: Color = Color {
    r: 0.30,
    g: 0.55,
    b: 0.90,
    a: 1.0,
};
const CYCLE_STOPS: &[(f32, f32)] = &[(0.0, 0.2), (0.5, 1.0), (1.0, 0.2)];

static ANIM_PULSE: Icon = Icon {
    name: "idle-paint-loop-anim-pulse",
    view: 24.0,
    body: r#"<path d="M2 12H22" fill="none" stroke="currentColor" stroke-width="3" stroke-linecap="butt"><animate attributeName="opacity" values="0.2;1;0.2" dur="1s" repeatCount="indefinite"/></path>"#,
};

fn assert_bit_identical<S: 'static>(actual: &Runtime<S>, expected: &Runtime<S>, label: &str) {
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(&actual.core().instances),
        bytemuck::cast_slice::<Instance, u8>(&expected.core().instances),
        "{label}: instances differ (actual len={}, expected len={})",
        actual.core().instances.len(),
        expected.core().instances.len(),
    );
    assert_eq!(
        actual.core().marks,
        expected.core().marks,
        "{label}: marks differ"
    );
    assert_eq!(
        actual.core().hit.hits,
        expected.core().hit.hits,
        "{label}: hits differ"
    );
    assert_eq!(
        actual.core().paint.drawn,
        expected.core().paint.drawn,
        "{label}: drawn rects differ"
    );
}

fn scroll_state_for<'a, S: 'static>(
    rt: &'a Runtime<S>,
    key: &str,
) -> &'a crate::runtime::types::ScrollState {
    let idx = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.named(key))
        .expect("missing scroll node");
    let id = rt.core().tree.nodes[idx].id;
    rt.core()
        .scroll
        .scrolls
        .get(&id)
        .expect("missing scroll state")
}

fn static_band(prefix: &str) -> El {
    let mut band = col().key(prefix).w_full();
    for i in 0..40usize {
        let fill = if i % 2 == 0 { BG_EVEN } else { BG_ODD };
        band = band.child(
            row()
                .key(format!("{prefix}-{i}"))
                .size(200.0, 1.0)
                .fill(fill)
                .child(
                    el().key(format!("{prefix}a-{i}"))
                        .size(20.0, 1.0)
                        .fill(ACCENT),
                ),
        );
    }
    band
}

fn icon_and_scroll_view(_: &(), _: &mut Cx<()>) -> El {
    // 80-instance prefix band (y=0..40) -> 24pt animated SVG icon (y=40..64) ->
    // 200pt scrollable list (y=64..264, 600pt content) -> 80-instance suffix band (y=264..304).
    let mut list = col()
        .key("list")
        .size(240.0, 200.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .on_wheel(|_: &mut (), _, _| false);
    for i in 0..60usize {
        let fill = if i % 2 == 0 { BG_EVEN } else { BG_ODD };
        list = list.child(
            row()
                .key(format!("r-{i}"))
                .size(220.0, 10.0)
                .fill(fill)
                .child(el().key(format!("ra-{i}")).size(12.0, 8.0).fill(ACCENT)),
        );
    }
    col()
        .key("root")
        .size(240.0, 320.0)
        .child(static_band("hdr"))
        .child(icon(&ANIM_PULSE, 24.0).key("spinner").color(Color::WHITE))
        .child(list)
        .child(static_band("ftr"))
}

#[test]
fn clamped_wheel_with_animated_icon_skips_full_build_and_matches_reference_bit_for_bit() {
    let mut fast = Runtime::new(
        (),
        icon_and_scroll_view,
        (240.0, 320.0),
        Env::new(true, 1.0),
    );
    let mut expected = Runtime::new(
        (),
        icon_and_scroll_view,
        (240.0, 320.0),
        Env::new(true, 1.0),
    );
    fast.core_mut().track_marks = true;
    expected.core_mut().track_marks = true;
    fast.set_paint_keep_strict(true);
    fast.set_paint_keep_copies(true);

    // Cold frame + pointer settle over the scrollable list.
    assert!(!fast.frame(0.0));
    assert!(!expected.frame(0.0));
    fast.pointer_move(120.0, 200.0);
    expected.pointer_move(120.0, 200.0);
    if let Some(fast) = expected.core_mut().paint.fast.get_mut() { fast.idle_stamp = None; }
    assert!(!fast.frame(DT_120));
    assert!(!expected.frame(DT_120));
    assert!(
        fast.core().paint.fast.or_init().idle_stamp.is_some(),
        "idle_stamp must arm after initial build with 30 Hz animated icon"
    );
    assert_bit_identical(&fast, &expected, "initial settle");

    let icon_idx = fast
        .core()
        .instances
        .iter()
        .position(|inst| inst.kind() == Some(crate::render::Kind::Glyph))
        .expect("animated icon glyph instance");
    assert!(
        fast.core().instances.len() >= 128 && icon_idx >= 64,
        "expected >=128 instances with icon past prefix floor (len={}, icon={icon_idx})",
        fast.core().instances.len()
    );

    // Phase A: repeated clamped upward wheel at offset == 0.0 across non-tick and 30 Hz icon ticks.
    let paint0 = fast.core().paint_count();
    let build0 = fast.core().tree.build_gen;
    let patches0 = fast.core().paint.fast.or_init().quiet_loop_patches;
    let mut prev_stream_gen = fast
        .upload_prefix_proof()
        .expect("seed upload prefix proof")
        .next_stream_gen;
    let mut saw_icon_tick = false;
    let mut saw_non_tick = false;
    let mut prev_uv = fast.core().instances[icon_idx].uv;

    for step in 1..=16u64 {
        let ev = WheelEvent::new(0.0, 20_000.0).at(120.0, 200.0);
        fast.wheel_event(ev);
        expected.wheel_event(ev);
        if let Some(fast) = expected.core_mut().paint.fast.get_mut() { fast.idle_stamp = None; }
        let loop_steps_before = fast.core().paint.fast.or_init().loop_steps;

        let anim_fast = fast.frame(DT_120);
        let anim_exp = expected.frame(DT_120);
        assert_eq!(
            anim_fast, anim_exp,
            "top clamped step {step}: animating mismatch"
        );
        assert!(!anim_fast, "30 Hz stepped icon must stay non-continuous");
        assert_eq!(
            fast.core().paint_count(),
            paint0,
            "top step {step}: must skip full paint"
        );
        assert_eq!(
            fast.core().tree.build_gen,
            build0,
            "top step {step}: must skip full build"
        );
        assert_eq!(
            fast.core().paint.fast.or_init().quiet_loop_patches,
            patches0 + step,
            "top step {step}: quiet loop patch count must advance"
        );
        assert_bit_identical(&fast, &expected, &format!("top clamped step {step}"));

        let st = scroll_state_for(&fast, "list");
        assert_eq!(st.offset, 0.0);
        assert!(
            !st.mode.hand().scrolling,
            "top step {step}: clamped wheel must not set scrolling"
        );
        assert!(
            !st.mode.hand().by_hand,
            "top step {step}: clamped wheel must not set by_hand"
        );

        let proof = fast
            .upload_prefix_proof()
            .expect("upload prefix proof after quiet loop patch");
        assert_eq!(proof.base_stream_gen, prev_stream_gen);
        let cur_uv = fast.core().instances[icon_idx].uv;
        if fast.core().paint.fast.or_init().loop_steps > loop_steps_before {
            saw_icon_tick = true;
            assert_ne!(
                cur_uv, prev_uv,
                "top step {step}: ticked icon must swap atlas slot"
            );
            assert_ne!(
                proof.next_stream_gen, prev_stream_gen,
                "top step {step}: patched tick must advance stream_gen"
            );
            assert!(
                proof.prefix_len <= icon_idx,
                "top step {step}: prefix_len {} must exclude patched icon {icon_idx}",
                proof.prefix_len
            );
            assert!(
                fast.core().instances.len() - proof.suffix_len > icon_idx,
                "top step {step}: suffix must exclude patched icon {icon_idx}"
            );
            assert!(fast.core().paint.fast.or_init().upload_prefix.loop_dirty_min_inst <= icon_idx);
            assert!(fast.core().paint.fast.or_init().upload_prefix.loop_dirty_max_end > icon_idx);
            prev_uv = cur_uv;
        } else {
            saw_non_tick = true;
            assert_eq!(proof.next_stream_gen, prev_stream_gen);
            assert_eq!(
                proof.prefix_len + proof.suffix_len,
                fast.core().instances.len(),
                "top step {step}: unchanged quiet tick must certify full zero-scan stream"
            );
        }
        prev_stream_gen = proof.next_stream_gen;
    }
    assert!(
        saw_icon_tick,
        "expected at least one 30 Hz animated icon tick across 16x120 Hz steps"
    );
    assert!(
        saw_non_tick,
        "expected non-tick frames between 30 Hz icon ticks"
    );

    // Phase B: moving downward wheel immediately exits fast path and scrolls to bottom (offset == max).
    let scroll_ev = WheelEvent::new(0.0, -50_000.0).at(120.0, 200.0);
    fast.wheel_event(scroll_ev);
    expected.wheel_event(scroll_ev);
    if let Some(fast) = expected.core_mut().paint.fast.get_mut() { fast.idle_stamp = None; }
    fast.frame(DT_120);
    expected.frame(DT_120);
    assert!(
        fast.core().paint_count() > paint0,
        "moving wheel must immediately exit quiet patch path and run full build"
    );
    let max_offset = scroll_state_for(&fast, "list").max;
    assert!(max_offset > 100.0, "list must overflow vertically");
    assert_eq!(scroll_state_for(&fast, "list").offset, max_offset);
    assert_bit_identical(&fast, &expected, "scrolled to bottom");

    // Advance past HAND_HOLD (0.1 s) so hover hold settles and idle_stamp re-arms at bottom.
    for _ in 0..20 {
        if let Some(fast) = expected.core_mut().paint.fast.get_mut() { fast.idle_stamp = None; }
        fast.frame(DT_120);
        expected.frame(DT_120);
    }
    assert!(
        fast.core().paint.fast.or_init().idle_stamp.is_some(),
        "idle_stamp must re-arm at bottom once hand hold settles"
    );

    // Repeated clamped downward wheel at offset == max takes the quiet patch fast path again.
    let paint_bot = fast.core().paint_count();
    let build_bot = fast.core().tree.build_gen;
    let patches_bot = fast.core().paint.fast.or_init().quiet_loop_patches;
    for step in 1..=8u64 {
        let ev = WheelEvent::new(0.0, -20_000.0).at(120.0, 200.0);
        fast.wheel_event(ev);
        expected.wheel_event(ev);
        if let Some(fast) = expected.core_mut().paint.fast.get_mut() { fast.idle_stamp = None; }
        fast.frame(DT_120);
        expected.frame(DT_120);
        assert_eq!(
            fast.core().paint_count(),
            paint_bot,
            "bottom step {step}: must skip full paint"
        );
        assert_eq!(
            fast.core().tree.build_gen,
            build_bot,
            "bottom step {step}: must skip full build"
        );
        assert_eq!(
            fast.core().paint.fast.or_init().quiet_loop_patches,
            patches_bot + step
        );
        assert_bit_identical(&fast, &expected, &format!("bottom clamped step {step}"));
    }

    // Phase C: moving upward wheel with room to scroll immediately exits fast path with zero stale instances.
    let back_ev = WheelEvent::new(0.0, 120.0).at(120.0, 200.0);
    fast.wheel_event(back_ev);
    expected.wheel_event(back_ev);
    if let Some(fast) = expected.core_mut().paint.fast.get_mut() { fast.idle_stamp = None; }
    fast.frame(DT_120);
    expected.frame(DT_120);
    assert!(
        fast.core().paint_count() > paint_bot,
        "moving upward wheel from bottom must exit quiet patch path"
    );
    assert!(scroll_state_for(&fast, "list").offset < max_offset);
    assert_bit_identical(&fast, &expected, "scrolled back up from bottom");
}

fn cycle_and_scroll_view(_: &(), _: &mut Cx<()>) -> El {
    let dot = el()
        .key("dot")
        .size(16.0, 16.0)
        .fill(Color::WHITE)
        .a11y_hidden()
        .cycle(Cycle {
            period: 1.0,
            phase: 0.0,
            stops: CYCLE_STOPS,
            still: 0.5,
            fps: Cycle::DISPLAY_RATE,
        });
    let mut list = col().key("list").size(240.0, 180.0).scroll(ScrollSpec {
        stick_bottom: false,
    });
    for i in 0..60usize {
        list = list.child(el().key(format!("cr-{i}")).size(220.0, 10.0).fill(BG_EVEN));
    }
    col()
        .key("root")
        .size(240.0, 300.0)
        .child(static_band("chdr"))
        .child(dot)
        .child(list)
        .child(static_band("cftr"))
}

#[test]
fn clamped_wheel_with_continuous_cycle_skips_full_build_bit_identically() {
    let mut fast = Runtime::new(
        (),
        cycle_and_scroll_view,
        (240.0, 300.0),
        Env::new(true, 1.0),
    );
    let mut expected = Runtime::new(
        (),
        cycle_and_scroll_view,
        (240.0, 300.0),
        Env::new(true, 1.0),
    );
    fast.core_mut().track_marks = true;
    expected.core_mut().track_marks = true;

    assert!(fast.frame(0.0), "continuous cycle must animate");
    assert!(expected.frame(0.0));
    let dot_idx = fast
        .core()
        .instances
        .iter()
        .position(|inst| {
            inst.kind() == Some(crate::render::Kind::Rect) && inst.rect[2] == 16.0 && inst.rect[3] == 16.0
        })
        .expect("cycle dot rect instance");

    let paint0 = fast.core().paint_count();
    let build0 = fast.core().tree.build_gen;
    let patches0 = fast.core().paint.fast.or_init().quiet_loop_patches;
    let mut prev_stream_gen = fast
        .upload_prefix_proof()
        .expect("seed proof")
        .next_stream_gen;

    for step in 1..=8u64 {
        fast.wheel(120.0, 150.0, 20_000.0);
        expected.wheel(120.0, 150.0, 20_000.0);
        if let Some(fast) = expected.core_mut().paint.fast.get_mut() { fast.idle_stamp = None; }
        let anim_fast = fast.frame(DT_120);
        let anim_exp = expected.frame(DT_120);
        assert!(
            anim_fast && anim_exp,
            "step {step}: continuous loop must keep animating"
        );
        assert_eq!(
            fast.core().motion.anim_sources(),
            AnimSource::LOOP,
            "step {step}: AnimSource::LOOP must stay preserved"
        );
        assert_eq!(
            fast.core().paint_count(),
            paint0,
            "step {step}: must skip full paint"
        );
        assert_eq!(
            fast.core().tree.build_gen,
            build0,
            "step {step}: must skip full build"
        );
        assert_eq!(fast.core().paint.fast.or_init().quiet_loop_patches, patches0 + step);
        assert_bit_identical(&fast, &expected, &format!("continuous cycle step {step}"));

        let proof = fast
            .upload_prefix_proof()
            .expect("quiet continuous loop proof");
        assert_eq!(proof.base_stream_gen, prev_stream_gen);
        assert_ne!(proof.next_stream_gen, prev_stream_gen);
        assert!(
            proof.prefix_len <= dot_idx,
            "step {step}: prefix {} must exclude mutated cycle dot {dot_idx}",
            proof.prefix_len
        );
        assert!(
            fast.core().instances.len() - proof.suffix_len > dot_idx,
            "step {step}: suffix must exclude mutated cycle dot {dot_idx}"
        );
        prev_stream_gen = proof.next_stream_gen;
    }

    // Moving wheel exits fast path immediately.
    fast.wheel(120.0, 150.0, -80.0);
    expected.wheel(120.0, 150.0, -80.0);
    if let Some(fast) = expected.core_mut().paint.fast.get_mut() { fast.idle_stamp = None; }
    assert!(fast.frame(DT_120));
    assert!(expected.frame(DT_120));
    assert!(fast.core().paint_count() > paint0);
    assert_bit_identical(&fast, &expected, "continuous cycle after scroll");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn clamped_wheel_with_counter_shimmer_patches_in_place_and_matches_reference() {
    fn shimmer_view(_: &(), _: &mut Cx<()>) -> El {
        let font = TextStyle::new(13.0, 400.0);
        let w = 30.0f32;
        let spec = |a: f32, b: f32| {
            rune_motion::LoopSpec::slide(1.0, [a, 0.0], [b, 0.0])
                .easing(rune_motion::Easing::LINEAR)
        };
        let lit = el()
            .key("lit")
            .absolute(0.0, 0.0)
            .w(w)
            .h_full()
            .looping(spec(1.0, -52.0 / w))
            .child(
                text("Working")
                    .font(font)
                    .color(Color::WHITE)
                    .absolute(0.0, 0.0),
            );
        let sheen = el()
            .key("sheen")
            .absolute(0.0, 0.0)
            .w(w)
            .h_full()
            .clip_fade(w / 2.0, 0.0, w / 2.0, 0.0)
            .looping(spec(-1.0, 52.0 / w))
            .child(lit);
        let label = row()
            .child(text("Working").key("label").font(font).color(Color {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 0.4,
            }))
            .child(sheen);
        let mut list = col().key("list").size(240.0, 180.0).scroll(ScrollSpec {
            stick_bottom: false,
        });
        for i in 0..30usize {
            list = list.child(el().key(format!("sr-{i}")).size(220.0, 20.0).fill(BG_EVEN));
        }
        col()
            .key("root")
            .size(240.0, 260.0)
            .child(label)
            .child(list)
    }

    let mut fast = Runtime::new((), shimmer_view, (240.0, 260.0), Env::new(true, 1.0));
    let mut expected = Runtime::new((), shimmer_view, (240.0, 260.0), Env::new(true, 1.0));
    fast.core_mut().track_marks = true;
    expected.core_mut().track_marks = true;

    assert!(fast.frame(0.0));
    assert!(expected.frame(0.0));
    // Settle the shimmer's slide anchor on one ordinary frame before testing quiet patches.
    if let Some(fast) = expected.core_mut().paint.fast.get_mut() { fast.idle_stamp = None; }
    if let Some(fast) = fast.core_mut().paint.fast.get_mut() { fast.idle_stamp = None; }
    assert!(fast.frame(DT_120));
    assert!(expected.frame(DT_120));

    let patches0 = fast.core().paint.fast.or_init().quiet_loop_patches;
    for step in 1..=16u64 {
        fast.wheel(120.0, 160.0, 20_000.0);
        expected.wheel(120.0, 160.0, 20_000.0);
        if let Some(fast) = expected.core_mut().paint.fast.get_mut() { fast.idle_stamp = None; }
        let anim_fast = fast.frame(DT_120);
        let anim_exp = expected.frame(DT_120);
        assert!(
            anim_fast && anim_exp,
            "shimmer step {step}: must stay animating"
        );
        assert_eq!(fast.core().motion.anim_sources(), AnimSource::LOOP);
        assert_eq!(
            bytemuck::cast_slice::<Instance, u8>(&fast.core().instances),
            bytemuck::cast_slice::<Instance, u8>(&expected.core().instances),
            "shimmer clamped step {step}: instances differ",
        );
        assert_eq!(
            fast.core().marks,
            expected.core().marks,
            "shimmer clamped step {step}: marks differ"
        );
        assert_eq!(
            fast.core().hit.hits,
            expected.core().hit.hits,
            "shimmer clamped step {step}: hits differ"
        );
    }
    assert!(
        fast.core().paint.fast.or_init().quiet_loop_patches > patches0,
        "expected quiet in-place shimmer patches during clamped scroll"
    );
}

#[test]
fn clamped_wheel_does_not_set_scroll_mode_hand_scrolling_or_by_hand() {
    fn xy_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("xy")
            .size(200.0, 200.0)
            .scroll_xy()
            .child(el().key("body").size(1200.0, 1200.0).fill(BG_EVEN))
    }

    let mut rt = Runtime::new((), xy_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 100.0);
    rt.frame(DT_120);

    let drain_by_hand = |rt: &mut Runtime<()>| {
        let idx = rt
            .core()
            .tree
            .nodes
            .iter()
            .position(|n| n.named("xy"))
            .unwrap();
        let id = rt.core().tree.nodes[idx].id;
        let _ = crate::runtime::scroll::mode::step(
            &mut rt.core_mut().scroll.scrolls.get_mut(&id).unwrap().mode,
            crate::runtime::scroll::mode::Event::Take,
        );
    };

    // 1. Vertical: moving wheel sets hand.direct, hand.scrolling, and hand.by_hand.
    rt.wheel(100.0, 100.0, -60.0);
    assert!(
        scroll_state_for(&rt, "xy").mode.hand().direct,
        "moving wheel sets hand.direct"
    );
    rt.frame(DT_120);
    assert!(
        scroll_state_for(&rt, "xy").mode.hand().scrolling,
        "moving wheel sets hand.scrolling"
    );
    assert!(
        scroll_state_for(&rt, "xy").mode.hand().by_hand,
        "moving wheel sets hand.by_hand"
    );

    // Scroll back to 0.0 (keeping the vertical wheel run latched within WHEEL_IDLE).
    rt.wheel(100.0, 100.0, 100.0);
    rt.frame(DT_120);
    assert_eq!(scroll_state_for(&rt, "xy").offset, 0.0);
    rt.frame(DT_120);
    drain_by_hand(&mut rt);

    // Clamped upward vertical wheel mid-run at offset == 0.0 must NOT set direct/scrolling/by_hand.
    rt.wheel(100.0, 100.0, 200.0);
    assert!(
        !scroll_state_for(&rt, "xy").mode.hand().direct,
        "clamped vertical wheel must not mark hand.direct"
    );
    rt.frame(DT_120);
    {
        let h = scroll_state_for(&rt, "xy").mode.hand();
        assert!(
            !h.direct && !h.scrolling && !h.by_hand,
            "clamped vertical wheel polluted hand latches: {h:?}"
        );
    }

    // 2. Horizontal: wait past WHEEL_IDLE (0.1 s), move right, return to 0.0 (latching horizontal run).
    for _ in 0..16 {
        rt.frame(DT_120);
    }
    rt.wheel_xy(100.0, 100.0, -80.0, 0.0);
    assert!(
        scroll_state_for(&rt, "xy").mode.hand().direct,
        "moving horizontal wheel must mark hand.direct"
    );
    rt.frame(DT_120);
    {
        let h = scroll_state_for(&rt, "xy").mode.hand();
        assert!(
            h.scrolling && h.by_hand,
            "moving horizontal wheel must set scrolling & by_hand: {h:?}"
        );
    }
    rt.wheel_xy(100.0, 100.0, 120.0, 0.0);
    rt.frame(DT_120);
    assert_eq!(scroll_state_for(&rt, "xy").x.offset, 0.0);
    rt.frame(DT_120);
    drain_by_hand(&mut rt);

    // Clamped leftward horizontal wheel mid-run at x.offset == 0.0 must NOT set direct/scrolling/by_hand.
    rt.wheel_xy(100.0, 100.0, 200.0, 0.0);
    assert!(
        !scroll_state_for(&rt, "xy").mode.hand().direct,
        "clamped horizontal wheel must not mark hand.direct"
    );
    rt.frame(DT_120);
    {
        let h = scroll_state_for(&rt, "xy").mode.hand();
        assert!(
            !h.direct && !h.scrolling && !h.by_hand,
            "clamped horizontal wheel polluted hand latches: {h:?}"
        );
    }
}
#[test]
fn passive_scroll_keep_allows_idle_build_skip_and_moved_target_rebuilds() {
    #[derive(Default)]
    struct KeepSlackScene {
        rows: usize,
        dock: f32,
    }

    fn keep_view(s: &KeepSlackScene, _: &mut Cx<KeepSlackScene>) -> El {
        let mut stack = col().key("stack").w_full().growth({
            let mut g = crate::el::GrowthSpec::default();
            g.spring = crate::Spring::new(0.08, 0.0);
            g.edge.mask_max = 0.0;
            g.edge.floor = 0.0;
            g
        });
        for i in 0..s.rows {
            stack = stack.child(
                el().key(format!("r{i}"))
                    .w_full()
                    .h(if i >= 20 { 12.0 } else { 32.0 })
                    .fill(if i % 2 == 0 { BG_EVEN } else { BG_ODD })
                    .transition(crate::Transition::none()),
            );
        }
        col()
            .size(280.0, 320.0)
            .child(
                col()
                    .key("scroll")
                    .w_full()
                    .grow(1.0)
                    .shrink()
                    .scroll(ScrollSpec { stick_bottom: true })
                    .child(stack),
            )
            .child(el().key("dock").w_full().h(s.dock).fill(ACCENT))
    }

    let make = || {
        let mut rt = Runtime::new(
            KeepSlackScene {
                rows: 20,
                dock: 110.0,
            },
            keep_view,
            (280.0, 320.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.frame(DT_120);
        rt.update(|s, tx| {
            s.dock = 36.0;
            s.rows = 21;
            tx.motion_curve(rune_motion::Curve::tween(
                0.025,
                rune_motion::Easing::EASE_OUT,
            ));
        });
        for _ in 0..48 {
            if !rt.frame(DT_120) {
                break;
            }
        }
        rt
    };

    let mut fast = make();
    let mut reference = make();
    let vp_idx = fast
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("scroll"))
        .unwrap();
    let target_idx = fast
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("r15"))
        .unwrap();
    let vp_id = fast.core().tree.nodes[vp_idx].id;
    assert!(
        fast.core().scroll.scrolls[&vp_id].slack.height().abs() > 0.5,
        "expected passive non-zero slack hold before SLACK_WAIT expires"
    );

    // Attach a passive Keep matching the target's exact drawn Y position.
    let was = (fast.core().paint.drawn[target_idx][1] - fast.core().paint.drawn[vp_idx][1])
        / fast.core().paint.drawn_scale_at(vp_idx).max(1e-4);
    let make_keep = |rt: &Runtime<KeepSlackScene>, y: f32| {
        crate::runtime::scroll::requests::Event::Arrive(
            crate::runtime::scroll::requests::Request::Capture(
                crate::runtime::scroll::sticky::Keep {
                    path: rt.core().tree.nodes[target_idx].path.clone(),
                    viewport: rt.core().tree.nodes[vp_idx].path.clone(),
                    was: y,
                    virtual_row: None,
                    hold: None,
                    fallbacks: Vec::new(),
                    explicit: false,
                },
            ),
        )
    };
    let fast_ev = make_keep(&fast, was);
    fast.core_mut().scroll.requests.step(fast_ev);
    let ref_ev = make_keep(&reference, was);
    reference.core_mut().scroll.requests.step(ref_ev);
    // Establish the IdlePaintStamp with the passive keep present.
    fast.frame(DT_120);
    reference.frame(DT_120);
    assert!(
        fast.core().scroll.requests.has_keeps(),
        "passive keep must stay alive while slack is held"
    );

    // Next quiet frame before SLACK_WAIT expires skips build() cleanly and stays bit-identical.
    let skips_before = fast.core().idle_skip_counts().0;
    let build_before = fast.core().tree.build_gen;
    fast.frame(DT_120);
    if let Some(fast) = reference.core_mut().paint.fast.get_mut() { fast.idle_stamp = None; }
    reference.frame(DT_120);
    assert_eq!(
        fast.core().tree.build_gen, build_before,
        "passive unchanged scroll keep must allow try_skip_idle_build"
    );
    assert!(fast.core().idle_skip_counts().0 > skips_before);
    assert_bit_identical(&fast, &reference, "passive scroll keep idle skip");

    // Perturbing the keep anchor (`was`) fails closed to a full rebuild.
    let moved_ev = make_keep(&fast, was + 8.0);
    fast.core_mut().scroll.requests.step(moved_ev);
    let build_before_move = fast.core().tree.build_gen;
    fast.frame(DT_120);
    assert!(
        fast.core().tree.build_gen > build_before_move,
        "moved keep target must fail closed and rebuild"
    );
}