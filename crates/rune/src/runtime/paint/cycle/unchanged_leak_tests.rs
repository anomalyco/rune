//! Deterministic regression tests for `RUNE-3`: eliminating the 4 remaining `unchanged`-frame
//! `paint` leaks (`scroll_hold_wake` post-scroll polls, dormant `Live<f32>` `Tween::linear` +
//! stepped `DotCycle` quiet polls, settled `ScrollSlot`/`OpacityTrackSlot` post-`loop_step`
//! `idle_stamp` restoration, and finished `El::loop_times` / `reduced_motion` held-still loops
//! plus `loop_step` missed-drawable `dirty_since_build` safety).

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use crate::present::{
    ScrollChromeDriver, VerticalNativeBarSnapshot, VerticalNativeChromeSpec,
};
use crate::render::Instance;
use crate::runtime::AnimSource;
use crate::window::Presented;
use crate::{
    Color, Cx, Cycle, Direction, DotCycle, DotCycleDot, Easing, El, Env, Live, LoopSpec,
    ManualClock, Runtime, ScrollPos, ScrollSpec, TextEdit, TextStyle, Tween, col, el, icon, row,
    text, text_input,
};

const DT_60: f64 = 1.0 / 60.0;
const DT_30: f64 = 1.0 / 30.0;
const CARET_COLOR: Color = Color { r: 1.0, g: 0.25, b: 0.25, a: 1.0 };
const SEL_COLOR: Color = Color { r: 0.2, g: 0.4, b: 0.9, a: 0.3 };
const BG: Color = Color { r: 0.10, g: 0.12, b: 0.16, a: 1.0 };
const CARD: Color = Color { r: 0.18, g: 0.22, b: 0.30, a: 1.0 };
const ACCENT: Color = Color { r: 0.25, g: 0.65, b: 0.95, a: 1.0 };

const CYCLE_STOPS: &[(f32, f32)] = &[
    (0.0, 0.25),
    (0.5, 1.0),
    (1.0, 0.25),
];

static SPIN_ARC: crate::Icon = crate::Icon {
    name: "unchanged-leak-arc",
    view: 16.0,
    body: r#"<path d="M8 2A6 6 0 0 1 13.258 10.89" stroke="currentColor" stroke-width="2" stroke-linecap="round" fill="none"/>"#,
};

fn surface_config(width: u32, height: u32) -> wgpu::SurfaceConfiguration {
    wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format: wgpu::TextureFormat::Bgra8UnormSrgb,
        width,
        height,
        present_mode: wgpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: 2,
        alpha_mode: wgpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: Default::default(),
    }
}

fn simulate_gpu_upload<S: 'static>(rt: &mut Runtime<S>) {
    let core = rt.core_mut();
    core.text.atlas.dirty = None;
    for p in &mut core.text.atlas.pages {
        p.dirty = None;
    }
    let _ = core.text.atlas.take_fills();
    for p in &mut core.images.pages {
        p.dirty = None;
    }
}

fn assert_bit_identical<S: 'static>(actual: &Runtime<S>, expected: &Runtime<S>, label: &str) {
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(&actual.instances),
        bytemuck::cast_slice::<Instance, u8>(&expected.instances),
        "{label}: instances diverged from reference ordinary paint"
    );
}

fn ten_fps_dots() -> &'static [DotCycleDot] {
    static DOTS: std::sync::OnceLock<Vec<DotCycleDot>> = std::sync::OnceLock::new();
    DOTS.get_or_init(|| {
        (0..4usize)
            .map(|idx| DotCycleDot {
                x: 2.0 + idx as f32 * 3.0,
                y: 6.0,
                size: 2.0,
                radius: 0.5,
                still: 0.4,
                cycle: Some(Cycle {
                    period: 1.0,
                    phase: idx as f32 * 0.25,
                    stops: CYCLE_STOPS,
                    still: 0.4,
                    fps: 10.0,
                }),
            })
            .collect()
    })
}

fn attach_manual_clock<S: 'static>(rt: &mut Runtime<S>, start_s: f64) {
    rt.set_system_reduced_motion(false);
    rt.core_mut().wall_start = Some(crate::time::now());
    let mut clock = ManualClock::new(60.0);
    clock.seek(start_s);
    rt.core_mut().frame.set_test_clock(clock);
}

fn seek_clock<S: 'static>(rt: &mut Runtime<S>, at_s: f64) {
    rt.core_mut().frame.test_clock_mut().unwrap().seek(at_s);
}

/// Suite 1: Post-scroll `scroll_chrome` (`scroll_hold_wake`) admits zero-patch idle skips across
/// 12 pre-due + 12 post-due unchanged poll frames (`idle_build_skips == 24`, bit-exact instances)
/// while preserving a concurrent `CaretSlotMode::Hard` blink deadline past `scroll_hold_wake`
/// expiry.
#[test]
fn post_scroll_chrome_hold_wake_skips_24_unchanged_polls_and_preserves_hard_caret() {
    struct HoldChromeDriver {
        pos: Cell<ScrollPos>,
        hold_until: Cell<Option<f64>>,
        expired_polls: Cell<u32>,
    }

    impl HoldChromeDriver {
        fn new(hold_until: f64) -> Rc<Self> {
            Rc::new(Self {
                pos: Cell::new(ScrollPos::default()),
                hold_until: Cell::new(Some(hold_until)),
                expired_polls: Cell::new(0),
            })
        }
    }

    impl ScrollChromeDriver for HoldChromeDriver {
        fn on_normal_scroll(&self, mut at: ScrollPos, _scrolled: bool, _instant: bool, _now: f64) {
            at.viewport = at.drawn;
            self.pos.set(at);
        }

        fn snapshot_vertical_native(&self, _now: f64) -> Option<VerticalNativeBarSnapshot> {
            let at = self.pos.get();
            Some(VerticalNativeBarSnapshot {
                spec: VerticalNativeChromeSpec {
                    viewport_size: at.viewport,
                    max_scroll: at.max,
                    strip_width: 8.0,
                    thumb_width: 4.0,
                    widest_width: 4.0,
                    edge_gap: 2.0,
                    top_offset: 0.0,
                    end_offset: 0.0,
                    inset: 4.0,
                    min_thumb: 24.0,
                    clear_border: 2.0,
                    device_pixels: 0.0,
                    gutter: false,
                    centered: false,
                    thumb_only: false,
                    rtl: at.direction == Direction::Rtl,
                },
                visible: at.max[1] > 0.5,
                overlay: true,
            })
        }

        fn commit_pose_scroll(
            &self,
            mut at: ScrollPos,
            _slot_local_rect: [f32; 4],
            _thumb_local_rect: [f32; 4],
            _overlay: bool,
            _now: f64,
        ) {
            at.viewport = at.drawn;
            self.pos.set(at);
        }

        fn post_pose_hold_wake_at(&self, now: f64) -> Option<f64> {
            self.hold_until.get().filter(|&until| until > now)
        }

        fn poll_expired_pose_hold(&self, now: f64) -> bool {
            if let Some(until) = self.hold_until.get()
                && now >= until
            {
                self.hold_until.set(None);
                self.expired_polls.set(self.expired_polls.get() + 1);
            }
            false
        }
    }

    struct Scene {
        edit: TextEdit,
        driver: Rc<HoldChromeDriver>,
    }

    fn view(s: &Scene, _: &mut Cx<Scene>) -> El {
        let driver = s.driver.clone();
        col()
            .size(320.0, 220.0)
            .fill(BG)
            .child(
                col()
                    .key("feed")
                    .size(300.0, 140.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .bind_path(move |_, patch| {
                        patch.native_scroll_chrome(driver.clone());
                    })
                    .children((0..16usize).map(|i| {
                        el().key(format!("row-{i}"))
                            .size(280.0, 24.0)
                            .fill(CARD)
                            .child(text(format!("Item {i:02}")).color(Color::WHITE))
                    })),
            )
            .child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("composer")
                    .size(260.0, 34.0)
                    .caret(CARET_COLOR, SEL_COLOR)
                    .caret_blink(true)
                    .on_edit(|s: &mut Scene| &mut s.edit),
            )
    }

    let make = || {
        let mut edit = TextEdit::new("hello");
        edit.focused = true;
        let driver = HoldChromeDriver::new(0.5);
        let mut rt = Runtime::new(
            Scene { edit, driver },
            view,
            (320.0, 220.0),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(false);
        rt.set_system_caret_blink(Some((1.5, 1.5)));
        rt.window_focus(true);
        rt.set_live_visible(true);
        assert!(!rt.frame(0.0));
        rt
    };

    let mut fast = make();
    let mut reference = make();

    // Frame 0 arms BOTH `scroll_hold_wake` at 0.5 s and `caret_blink.due()` at 1.5 s.
    let scroll_due = fast
        .core()
        .motion
        .scroll_hold_wake()
        .expect("scroll_chrome must arm scroll_hold_wake")
        .0;
    assert!((scroll_due - 0.5).abs() < 1e-6);
    let (_, blink_due) = fast
        .core()
        .edit
        .caret_blink
        .due()
        .expect("focused hard-blink composer must arm caret_blink.due()");
    assert!((blink_due - 1.5).abs() < 1e-6);
    assert!(
        fast.core().has_hard_caret_slot(),
        "focused hard-blink composer must record CaretSlotMode::Hard"
    );

    let build0 = fast.core().tree.build_gen;
    let paint0 = fast.core().paint_count();

    // 1. 12 pre-due unchanged poll frames (`clock` advances 0.033..=0.40 < 0.50): zero builds.
    for step in 1..=12u64 {
        reference.core_mut().clear_idle_stamp_for_test();
        assert!(!fast.frame(DT_30));
        assert!(!reference.frame(DT_30));
        assert_eq!(fast.core().tree.build_gen, build0, "pre-due step {step}: must skip build");
        assert_eq!(fast.core().paint_count(), paint0, "pre-due step {step}: must skip paint");
        assert_eq!(fast.core().idle_skip_counts().0, step, "pre-due step {step}: idle_build_skips");
        assert_bit_identical(&fast, &reference, &format!("pre-due step {step}"));
        assert!(
            fast.core().motion.scroll_hold_wake().is_some(),
            "pre-due step {step}: scroll_hold_wake stays armed"
        );
    }

    // 2. Cross `scroll_hold_wake` expiry (`0.40 -> 0.55`, clearing `motion.loop_wake` in
    //    `frame/step.rs`), then run 11 more unchanged post-due poll frames (`0.55..=0.917 < 1.5`).
    //    All 12 post-due frames still skip `build()` (`idle_build_skips == 24`), AND the
    //    concurrent `CaretSlotMode::Hard` wake (`1.5 s`) is cleanly re-armed after expiry.
    for post in 1..=12u64 {
        let dt = if post == 1 { 0.15 } else { DT_30 };
        reference.core_mut().clear_idle_stamp_for_test();
        assert!(!fast.frame(dt));
        assert!(!reference.frame(dt));
        assert_eq!(fast.core().tree.build_gen, build0, "post-due step {post}: must skip build");
        assert_eq!(fast.core().paint_count(), paint0, "post-due step {post}: must skip paint");
        assert_eq!(
            fast.core().idle_skip_counts().0,
            12 + post,
            "post-due step {post}: idle_build_skips must reach 24"
        );
        assert_bit_identical(&fast, &reference, &format!("post-due step {post}"));
        assert_eq!(
            fast.core().motion.scroll_hold_wake(),
            None,
            "post-due step {post}: expired scroll_hold_wake must stay cleared"
        );
        let wake = fast
            .wake_deadline()
            .expect("concurrent CaretSlotMode::Hard deadline must remain armed after scroll_hold_wake expiry");
        assert!(
            (wake - blink_due).abs() < 1e-6,
            "post-due step {post}: wake_deadline must stay at caret blink_due ({blink_due}), got {wake}"
        );
    }
    assert_eq!(fast.core().idle_skip_counts().0, 24);
    assert_eq!(fast.state.driver.expired_polls.get(), 1);

    // 3. Crossing the preserved hard caret deadline at `1.5 s` toggles the caret bit-identically
    //    to an ordinary paint (proving the recovered `loop_wake` was genuinely live).
    let dt_to_blink = (blink_due - fast.core().clock) + 0.02;
    reference.core_mut().clear_idle_stamp_for_test();
    assert!(!fast.frame(dt_to_blink));
    assert!(!reference.frame(dt_to_blink));
    assert_bit_identical(&fast, &reference, "post-expiry hard caret toggle");
    let (_, blink_due_2) = fast
        .core()
        .edit
        .caret_blink
        .due()
        .expect("Hidden phase must arm next hard caret wake");
    assert!(blink_due_2 > fast.core().clock + 0.5);
}

/// Suite 2: Dormant `Live<f32>` `Tween::linear` opacity binding + hard caret + 10 fps `DotCycle`
/// stays on quiet in-place patching across sub-step unchanged polls with `patched.is_empty()`,
/// unchanged `loop_steps`, `Presented::unchanged` cache intact, and unbroken `UploadPrefixTracker`,
/// while any real `Live::set` fails closed immediately.
#[test]
fn dormant_live_tween_and_10fps_dot_cycle_keep_quiet_polls_zero_patch_and_fail_closed_on_live_set() {
    struct Scene {
        edit: TextEdit,
        tween_op: Tween<f32>,
        live_badge: Live<f32>,
    }

    fn view(s: &Scene, _: &mut Cx<Scene>) -> El {
        let mut root = col()
            .size(360.0, 260.0)
            .fill(BG)
            .child(
                el().key("dormant-tween")
                    .size(120.0, 24.0)
                    .fill(ACCENT)
                    .live_opacity(&s.tween_op),
            )
            .child(
                el().key("live-badge")
                    .size(40.0, 16.0)
                    .fill(CARD)
                    .live_opacity(&s.live_badge),
            )
            .child(
                el().key("spinner")
                    .size(16.0, 16.0)
                    .pixel_snap(false)
                    .dot_cycle(DotCycle {
                        view: 16.0,
                        color: Color::WHITE,
                        fps: 10.0,
                        dots: ten_fps_dots(),
                        essential: false,
                    }),
            )
            .child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("composer")
                    .size(240.0, 32.0)
                    .caret(CARET_COLOR, SEL_COLOR)
                    .caret_blink(true)
                    .on_edit(|s: &mut Scene| &mut s.edit),
            );
        // Pad stream above `MIN_UPLOAD_PREFIX_INSTANCES` (64) so `UploadPrefixTracker` certifies.
        for i in 0..72usize {
            root = root.child(el().key(format!("pad-{i}")).size(4.0, 2.0).fill(CARD));
        }
        root
    }

    let make = || {
        let mut edit = TextEdit::new("abc");
        edit.focused = true;
        let mut rt = Runtime::new(
            Scene {
                edit,
                tween_op: Tween::linear(0.25, 0.75, Duration::from_millis(50)),
                live_badge: Live::new(0.8),
            },
            view,
            (360.0, 260.0),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(false);
        rt.set_system_caret_blink(Some((2.0, 2.0)));
        rt.window_focus(true);
        rt.set_live_visible(true);
        rt.frame(0.0);
        // Settle the 50 ms `Tween::linear` so `track_slots` retains a dormant `LiveTween` entry
        // while `AnimSource::LIVE` is 0 and `self.clock` lands cleanly on `0.10 s`.
        rt.frame(0.10);
        rt.frame(0.0);
        rt
    };

    let mut fast = make();
    let mut reference = make();
    let cfg = surface_config(360, 260);
    simulate_gpu_upload(&mut fast);
    let mut presented = None;
    Presented::record(&mut presented, &fast, &cfg, false);

    assert!(
        !fast.core().paint.keep.cycles.track_slots.is_empty(),
        "settled Tween::linear opacity binding must leave a dormant LiveTween slot in track_slots"
    );
    assert_eq!(
        fast.core().motion.anim_sources() & (AnimSource::TRACKS | AnimSource::LIVE),
        0,
        "settled Tween::linear must leave TRACKS|LIVE clear"
    );
    assert_eq!(fast.core().paint.keep.cycles.dot_cycle_count, 1);
    assert!(fast.core().has_hard_caret_slot());

    let build0 = fast.core().tree.build_gen;
    let paint0 = fast.core().paint_count();
    let loop_steps0 = fast.core().paint.fast.loop_steps;
    let patches0 = fast.core().paint.fast.quiet_loop_patches;
    let proof0 = fast
        .upload_prefix_proof()
        .expect("seed upload prefix proof above 64 instances");
    let gen0 = proof0.next_stream_gen;

    // 1. Four unchanged sub-step polls inside the same 10 fps quantization bucket
    //    (`0.10 -> 0.115 -> 0.130 -> 0.145 -> 0.160 < 0.20`): quiet loop path runs with
    //    `patched.is_empty()`, zero `build()` calls, unchanged `loop_steps`, intact
    //    `Presented::unchanged` digest cache, and unbroken `UploadPrefixTracker` stream_gen.
    for step in 1..=4u64 {
        reference.core_mut().clear_idle_stamp_for_test();
        let anim_fast = fast.frame(0.015);
        let anim_ref = reference.frame(0.015);
        assert!(!anim_fast);
        assert!(!anim_ref);
        assert_eq!(fast.core().tree.build_gen, build0, "sub-step {step}: must skip build");
        assert_eq!(fast.core().paint_count(), paint0, "sub-step {step}: must skip paint");
        assert_eq!(
            fast.core().paint.fast.quiet_loop_patches,
            patches0 + step,
            "sub-step {step}: must take quiet loop path despite dormant LiveTween slot"
        );
        assert_eq!(
            fast.core().paint.fast.loop_steps,
            loop_steps0,
            "sub-step {step}: unchanged 10 fps DotCycle + hard caret must leave loop_steps unchanged"
        );
        assert!(
            presented.as_ref().unwrap().unchanged(&fast, &cfg, false, None),
            "sub-step {step}: Presented::unchanged must stay true with digest cache intact"
        );
        let proof = fast
            .upload_prefix_proof()
            .expect("upload prefix proof must stay valid across zero-patch quiet polls");
        assert_eq!(
            proof.next_stream_gen, gen0,
            "sub-step {step}: zero-patch quiet poll must keep active_stream_gen unbroken"
        );
        assert_bit_identical(&fast, &reference, &format!("dormant tween sub-step {step}"));
    }

    // 2. Crossing the 10 fps bucket boundary (`0.160 -> 0.210`) updates the dot instances in place
    //    (`loop_steps` increments once, still zero `build()` calls, bit-identical to ordinary paint).
    reference.core_mut().clear_idle_stamp_for_test();
    assert!(!fast.frame(0.05));
    assert!(!reference.frame(0.05));
    assert_eq!(fast.core().tree.build_gen, build0, "10 fps tick must patch in place");
    assert_eq!(
        fast.core().paint.fast.loop_steps,
        loop_steps0 + 1,
        "10 fps bucket change must bump loop_steps exactly once"
    );
    assert_bit_identical(&fast, &reference, "10 fps dot bucket tick");

    // 3. A real `Live::set` immediately fails closed to a full `build()` and updates pixels
    //    bit-identically to the reference runtime.
    assert!(fast.state.live_badge.set(0.35));
    assert!(reference.state.live_badge.set(0.35));
    assert!(fast.core().live_pending(), "Live::set must mark live_pending");
    reference.core_mut().clear_idle_stamp_for_test();
    fast.frame(DT_60);
    reference.frame(DT_60);
    assert!(
        fast.core().tree.build_gen > build0,
        "real Live::set must fail closed immediately instead of taking quiet patch"
    );
    assert_bit_identical(&fast, &reference, "real Live::set fail-closed");
}

/// Suite 3: Settled `ScrollSlot` (non-empty `keep.scrolls` once coasting ends) and
/// `OpacityTrackSlot` post-`loop_step` restoration:
/// - A settled `ScrollSlot` alongside a quiet hard caret no longer vetoes quiet skipping, while
///   active scroll coasting still fails closed.
/// - When `loop_step` steps a non-quiet slot (`OpacityTrackSlot`) and lands with `!self.animating`,
///   `record_idle_paint_stamp(false, false, false)` restores `idle_stamp` so the very next
///   unchanged poll takes `0` extra builds (`idle_build_skips += 1`).
#[test]
fn settled_scroll_slot_and_post_loop_step_opacity_track_restore_idle_stamp_with_zero_extra_builds() {
    // Part A: Active `ScrollSlot` fails closed while coasting, then once settled (`!has_active_scroll_coast`
    // and `AnimSource::SCROLL == 0`) permits quiet hard-caret patching without rebuilding.
    struct ScrollCaretScene {
        edit: TextEdit,
    }

    fn scroll_caret_view(s: &ScrollCaretScene, _: &mut Cx<ScrollCaretScene>) -> El {
        let list = col()
            .w_full()
            .pt(80.0)
            .gap(12.0)
            .child(el().key("card-a").size(260.0, 36.0).fill(CARD))
            .child(el().key("card-b").size(260.0, 36.0).fill(ACCENT))
            .child(el().key("spacer").size(10.0, 280.0))
            .child(el().key("off-1").size(260.0, 60.0).fill(CARD));
        col()
            .size(360.0, 420.0)
            .fill(BG)
            .child(
                col()
                    .key("vp")
                    .size(320.0, 340.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(list),
            )
            .child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("field")
                    .size(240.0, 32.0)
                    .caret(CARET_COLOR, SEL_COLOR)
                    .caret_blink(true)
                    .on_edit(|s: &mut ScrollCaretScene| &mut s.edit),
            )
    }

    let make_scroll = || {
        let mut edit = TextEdit::new("note");
        edit.focused = true;
        let mut rt = Runtime::new(
            ScrollCaretScene { edit },
            scroll_caret_view,
            (360.0, 420.0),
            Env::new(true, 1.0),
        );
        attach_manual_clock(&mut rt, 1.0);
        rt.set_system_caret_blink(Some((0.5, 0.5)));
        rt.window_focus(true);
        rt.set_live_visible(true);
        assert!(!rt.frame(0.0));
        rt.update(|_, tx| tx.scroll_to("vp", 0.0, 40.0));
        seek_clock(&mut rt, 1.0 + DT_60);
        rt.frame(DT_60);
        rt
    };

    let mut scroll_fast = make_scroll();
    let mut scroll_ref = make_scroll();
    assert!(
        !scroll_fast.core().paint.keep.cycles.scrolls.is_empty(),
        "gliding rigid scroll viewport must record a ScrollSlot in keep.scrolls"
    );
    assert!(scroll_fast.core().has_active_scroll_coast());
    assert!(
        !scroll_fast.core().quiet_loop_slots_eligible(),
        "active scroll coast must fail closed on quiet_loop_slots_eligible"
    );

    // Advance one rigid scroll tick on `loop_step` (keeping `keep.scrolls` non-empty).
    seek_clock(&mut scroll_fast, 1.0 + 2.0 * DT_60);
    let scroll_patched = scroll_fast
        .core_mut()
        .loop_step(DT_60)
        .expect("rigid scroll must step on loop_step");
    assert!(!scroll_patched.is_empty());
    seek_clock(&mut scroll_ref, 1.0 + 2.0 * DT_60);
    scroll_ref.frame(DT_60);
    assert_bit_identical(&scroll_fast, &scroll_ref, "post-loop_step rigid scroll");

    // Settle the scroll state on both runtimes while `keep.scrolls` stays non-empty on `scroll_fast`.
    for rt in [&mut scroll_fast, &mut scroll_ref] {
        for st in rt.core_mut().scroll.scrolls.values_mut() {
            st.land(false);
        }
        rt.core_mut().motion.set_anim_sources(0);
        rt.core_mut().animating = false;
    }
    scroll_fast.core_mut().record_idle_paint_stamp(false, false, false);
    assert!(
        !scroll_fast.core().paint.keep.cycles.scrolls.is_empty(),
        "keep.scrolls remains populated after loop_step"
    );
    assert!(!scroll_fast.core().has_active_scroll_coast());
    assert!(
        scroll_fast.core().quiet_loop_slots_eligible(),
        "settled ScrollSlot must admit quiet_loop_slots_eligible"
    );

    // Crossing the hard caret blink deadline at `1.50 s` patches the caret in place via
    // `try_skip_quiet_loop_build` with 0 builds, bit-identical to `scroll_ref`.
    let s_build0 = scroll_fast.core().tree.build_gen;
    let s_patches0 = scroll_fast.core().paint.fast.quiet_loop_patches;
    seek_clock(&mut scroll_fast, 1.52);
    seek_clock(&mut scroll_ref, 1.52);
    scroll_ref.core_mut().clear_idle_stamp_for_test();
    assert!(!scroll_fast.frame(0.52 - 2.0 * DT_60));
    assert!(!scroll_ref.frame(0.52 - 2.0 * DT_60));
    assert_eq!(
        scroll_fast.core().tree.build_gen,
        s_build0,
        "settled ScrollSlot must not veto quiet hard-caret patch"
    );
    assert_eq!(
        scroll_fast.core().paint.fast.quiet_loop_patches,
        s_patches0 + 1
    );
    assert_bit_identical(&scroll_fast, &scroll_ref, "settled ScrollSlot hard-caret toggle");

    // Part B: Post-`loop_step` `OpacityTrackSlot` settling restores `idle_stamp` directly so the
    // very next unchanged poll skips `build()` with 0 extra builds.
    fn opacity_view(op: &f32, _: &mut Cx<f32>) -> El {
        col().size(240.0, 120.0).fill(BG).child(
            row()
                .key("panel")
                .size(160.0, 48.0)
                .opacity(*op)
                .fill(ACCENT)
                .child(el().size(24.0, 24.0).fill(CARD))
                .child(el().size(24.0, 24.0).fill(Color::WHITE)),
        )
    }

    let mut op_rt = Runtime::new(0.25f32, opacity_view, (240.0, 120.0), Env::new(true, 1.0));
    attach_manual_clock(&mut op_rt, 1.0);
    op_rt.set_live_visible(true);
    op_rt.frame(0.0);
    let tween = rune_motion::Curve::tween(0.12, Easing::LINEAR);
    op_rt.update(|op, tx| {
        *op = 0.75;
        tx.motion_curve(tween);
    });
    seek_clock(&mut op_rt, 1.0 + DT_60);
    op_rt.frame(DT_60);
    assert!(!op_rt.core().paint.keep.cycles.track_slots.is_empty());

    // Mid-tween `loop_step` keeps `idle_stamp == None` while `self.animating` is true.
    seek_clock(&mut op_rt, 1.0 + 2.0 * DT_60);
    let patched = op_rt
        .core_mut()
        .loop_step(DT_60)
        .expect("mid-tween opacity track must take loop_step");
    assert!(!patched.is_empty());
    assert!(op_rt.core().animating);
    assert!(
        op_rt.core().paint.fast.idle_stamp.is_none(),
        "animating non-quiet loop_step must leave idle_stamp None"
    );

    // Once `scene` settles and `!self.animating`, `record_idle_paint_stamp(false, false, false)`
    // restores `idle_stamp` so the very next unchanged poll takes 0 extra builds.
    let next_t = op_rt.core().t + 1.0;
    op_rt.core_mut().scene.set_time(next_t);
    let _ = op_rt.core_mut().scene.frame();
    op_rt.core_mut().motion.set_anim_sources(0);
    op_rt.core_mut().animating = false;
    op_rt.core_mut().paint.keep.moved.clear();
    op_rt.core_mut().paint.fast.clear_idle_stamp();
    op_rt.core_mut().record_idle_paint_stamp(false, false, false);
    assert!(
        op_rt.core().paint.fast.idle_stamp.is_some(),
        "settled post-loop_step record_idle_paint_stamp must restore idle_stamp"
    );
    let build_settled = op_rt.core().tree.build_gen;
    let skips_settled = op_rt.core().idle_skip_counts().0;
    seek_clock(&mut op_rt, 1.0 + 3.0 * DT_60);
    assert!(!op_rt.frame(DT_60));
    assert_eq!(op_rt.core().tree.build_gen, build_settled, "0 extra builds on next poll");
    assert_eq!(op_rt.core().idle_skip_counts().0, skips_settled + 1);
}

/// Suite 4: Finished `El::loop_times(1)` & `reduced_motion` held-still loops admit zero-patch idle
/// skipping (no `had_painted_loop` leak!), AND `loop_step` missed-drawable `dirty_since_build`
/// re-reporting safety keeps re-reporting mutated cycle/dot/rotation slots after an earlier step.
#[test]
fn finished_loop_times_and_reduced_motion_skip_idle_and_loop_step_preserves_dirty_since_build() {
    // 4a. Finished finite `El::loop_times(1)` slide track: once finished, `has_running_painted_loop`
    //     is false even though `had_painted_loop` was set during paint, so idle polls skip `build()`.
    fn finite_slide_view(_: &(), _: &mut Cx<()>) -> El {
        let spec = LoopSpec::slide(0.2, [0.0, 0.0], [1.0, 0.0]).easing(Easing::LINEAR);
        col().size(200.0, 80.0).fill(BG).child(
            el().key("window")
                .size(120.0, 16.0)
                .clip_soft(0.0)
                .child(
                    el().key("bar")
                        .size(30.0, 16.0)
                        .fill(ACCENT)
                        .looping(spec)
                        .loop_times(1),
                ),
        )
    }

    let mut fin = Runtime::new((), finite_slide_view, (200.0, 80.0), Env::new(true, 1.0));
    let mut fin_ref = Runtime::new((), finite_slide_view, (200.0, 80.0), Env::new(true, 1.0));
    fin.set_system_reduced_motion(false);
    fin_ref.set_system_reduced_motion(false);
    fin.set_live_visible(true);
    fin_ref.set_live_visible(true);
    fin.frame(0.0);
    fin_ref.frame(0.0);
    // Advance well past the 0.2 s single repetition so the finite track finishes cleanly.
    fin.frame(0.5);
    fin_ref.frame(0.5);
    fin.frame(DT_60);
    fin_ref.frame(DT_60);
    assert!(
        fin.core().paint.fast.had_painted_loop,
        "painted node with looping spec still sets raw had_painted_loop"
    );
    assert!(
        !fin.core().has_running_painted_loop(),
        "finished El::loop_times(1) must NOT report a running painted loop"
    );
    let fin_build0 = fin.core().tree.build_gen;
    let fin_skips0 = fin.core().idle_skip_counts().0;
    for step in 1..=5u64 {
        fin_ref.core_mut().clear_idle_stamp_for_test();
        assert!(!fin.frame(DT_60));
        assert!(!fin_ref.frame(DT_60));
        assert_eq!(fin.core().tree.build_gen, fin_build0, "finite step {step}: must skip build");
        assert_eq!(fin.core().idle_skip_counts().0, fin_skips0 + step);
        assert_bit_identical(&fin, &fin_ref, &format!("finished loop_times step {step}"));
    }

    // 4b. `reduced_motion` held-still non-essential loop: `has_running_painted_loop()` is false,
    //     so unchanged polls take zero-patch idle skips instead of rebuilding every frame.
    fn reduced_loop_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(200.0, 80.0)
            .fill(BG)
            .child(
                el().key("held-cycle")
                    .size(24.0, 24.0)
                    .fill(ACCENT)
                    .a11y_hidden()
                    .cycle(Cycle {
                        period: 1.0,
                        phase: 0.0,
                        stops: CYCLE_STOPS,
                        still: 0.5,
                        fps: Cycle::DISPLAY_RATE,
                    }),
            )
            .child(
                icon(&SPIN_ARC, 16.0)
                    .key("held-rot")
                    .color(Color::WHITE)
                    .looping(LoopSpec::rotation(1.0).fps(30.0)),
            )
    }

    let mut red = Runtime::new((), reduced_loop_view, (200.0, 80.0), Env::new(true, 1.0));
    let mut red_ref = Runtime::new((), reduced_loop_view, (200.0, 80.0), Env::new(true, 1.0));
    red.set_system_reduced_motion(true);
    red_ref.set_system_reduced_motion(true);
    red.set_live_visible(true);
    red_ref.set_live_visible(true);
    assert!(!red.frame(0.0));
    assert!(!red_ref.frame(0.0));
    assert!(
        red.core().paint.fast.had_painted_loop,
        "reduced-motion painted loop node sets raw had_painted_loop"
    );
    assert!(
        !red.core().has_running_painted_loop(),
        "reduced_motion held-still loops must NOT report a running painted loop"
    );
    let red_build0 = red.core().tree.build_gen;
    let red_skips0 = red.core().idle_skip_counts().0;
    for step in 1..=5u64 {
        red_ref.core_mut().clear_idle_stamp_for_test();
        assert!(!red.frame(DT_60));
        assert!(!red_ref.frame(DT_60));
        assert_eq!(red.core().tree.build_gen, red_build0, "reduced step {step}: must skip build");
        assert_eq!(red.core().idle_skip_counts().0, red_skips0 + step);
        assert_bit_identical(&red, &red_ref, &format!("reduced_motion held step {step}"));
    }

    // 4c. `loop_step` missed-drawable `dirty_since_build` safety:
    //     A stepped cycle + stepped `DotCycle` + paced rotation that mutated on tick 1 MUST STILL
    //     be re-reported in `patched` on a subsequent `loop_step` (`include_prior_dirty = true`)
    //     even at the exact same instant (so written instance bits do not change on tick 2),
    //     whereas `try_patch_quiet_loops` (`include_prior_dirty = false`) emits zero patches.
    fn stepped_slots_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(200.0, 100.0)
            .fill(BG)
            .child(
                el().key("cyc")
                    .size(20.0, 20.0)
                    .fill(ACCENT)
                    .a11y_hidden()
                    .cycle(Cycle {
                        period: 1.0,
                        phase: 0.0,
                        stops: CYCLE_STOPS,
                        still: 0.5,
                        fps: 10.0,
                    }),
            )
            .child(
                el().key("dots")
                    .size(16.0, 16.0)
                    .pixel_snap(false)
                    .dot_cycle(DotCycle {
                        view: 16.0,
                        color: Color::WHITE,
                        fps: 10.0,
                        dots: ten_fps_dots(),
                        essential: false,
                    }),
            )
            .child(
                icon(&SPIN_ARC, 16.0)
                    .key("rot")
                    .color(Color::WHITE)
                    .looping(LoopSpec::rotation(1.0).fps(10.0)),
            )
    }

    let mut step_rt = Runtime::new((), stepped_slots_view, (200.0, 100.0), Env::new(true, 1.0));
    attach_manual_clock(&mut step_rt, 0.0);
    step_rt.set_live_visible(true);
    step_rt.frame(0.0);
    assert_eq!(step_rt.core().paint.keep.cycles.slots.len(), 1);
    assert_eq!(step_rt.core().paint.keep.cycles.dot_cycles.len(), 1);
    assert_eq!(step_rt.core().paint.keep.cycles.rotations.len(), 1);

    // Tick 1 at +0.12 s (crosses 10 fps bucket): all three slots mutate and set dirty-since-build.
    let mut patched_1 = Vec::new();
    let core = step_rt.core_mut();
    let next_wall = core.clock + 0.12;
    let next_t = core.t + 0.12;
    let turns_1 = core
        .rotation_turns(next_wall, next_t)
        .expect("rotation turns");
    core.clock = next_wall;
    core.t = next_t;
    core.scene.set_time(next_t);
    core.sample_cycle_slots_with(&mut patched_1, true);
    core.apply_rotations_with(&turns_1, &mut patched_1, true);
    assert_eq!(
        patched_1.len(),
        1 + 4 + 1,
        "tick 1 must report cycle (1) + 4 dots + rotation (1)"
    );

    // Same-instant quiet patch (`include_prior_dirty = false`): 0 bits change -> `patched` is empty!
    let mut patched_quiet = Vec::new();
    let turns_same = core
        .rotation_turns(core.clock, core.t)
        .expect("rotation turns same");
    core.sample_cycle_slots_with(&mut patched_quiet, false);
    core.apply_rotations_with(&turns_same, &mut patched_quiet, false);
    assert!(
        patched_quiet.is_empty(),
        "unchanged quiet patch (include_prior_dirty = false) must emit empty patched list"
    );

    // Same-instant `loop_step` (`include_prior_dirty = true`): missed-drawable safety MUST
    // re-report every slot that mutated since the last full build!
    let mut patched_missed = Vec::new();
    core.sample_cycle_slots_with(&mut patched_missed, true);
    core.apply_rotations_with(&turns_same, &mut patched_missed, true);
    assert_eq!(
        patched_missed, patched_1,
        "loop_step (include_prior_dirty = true) must re-report every dirty_since_build slot"
    );
}