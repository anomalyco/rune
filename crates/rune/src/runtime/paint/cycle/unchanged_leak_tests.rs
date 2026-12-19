//! Deterministic regression tests for `RUNE-3`: eliminating the 4 remaining `unchanged`-frame
//! `paint` leaks (`scroll_hold_wake` post-scroll polls without masking delayed loop/image wakes,
//! dormant `Live<f32>` `Tween::linear` + quantized 10 Hz `DotCycle` quiet polls, real production
//! `ScrollSlot`/`OpacityTrackSlot` settling, and finished `El::loop_times` / counter-slide pairs /
//! `reduced_motion` held-still loops plus `loop_step` missed-drawable `dirty_since_build` safety).

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use crate::present::{ScrollChromeDriver, VerticalNativeBarSnapshot, VerticalNativeChromeSpec};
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
const CYCLE_STOPS: &[(f32, f32)] = &[(0.0, 0.25), (0.5, 1.0), (1.0, 0.25)];

static SPIN_ARC: crate::Icon = crate::Icon {
    name: "unchanged-leak-arc",
    view: 16.0,
    body: r#"<path d="M8 2A6 6 0 0 1 13.258 10.89" stroke="currentColor" stroke-width="2" stroke-linecap="round" fill="none"/>"#,
};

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
                viewport_size: at.viewport, max_scroll: at.max, strip_width: 8.0, thumb_width: 4.0,
                widest_width: 4.0, edge_gap: 2.0, top_offset: 0.0, end_offset: 0.0, inset: 4.0,
                min_thumb: 24.0, clear_border: 2.0, device_pixels: 0.0, gutter: false,
                centered: false, thumb_only: false, rtl: at.direction == Direction::Rtl,
            },
            visible: at.max[1] > 0.5,
            overlay: true,
        })
    }

    fn commit_pose_scroll(
        &self, mut at: ScrollPos, _slot: [f32; 4], _thumb: [f32; 4], _overlay: bool, _now: f64,
    ) {
        at.viewport = at.drawn;
        self.pos.set(at);
    }

    fn post_pose_hold_wake_at(&self, now: f64) -> Option<f64> {
        self.hold_until.get().filter(|&until| until > now)
    }

    fn poll_expired_pose_hold(&self, now: f64) -> bool {
        if let Some(until) = self.hold_until.get() && now >= until {
            self.hold_until.set(None);
            self.expired_polls.set(self.expired_polls.get() + 1);
        }
        false
    }
}

fn surface_config(width: u32, height: u32) -> rune_gpu::SurfaceConfiguration {
    rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT, format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
        width, height, present_mode: rune_gpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: 2, alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
        view_formats: vec![], color_space: Default::default(),
    }
}

fn simulate_gpu_upload<S: 'static>(rt: &mut Runtime<S>) {
    let core = rt.core_mut();
    core.text.atlas.dirty = None;
    for p in &mut core.text.atlas.pages { p.dirty = None; }
    let _ = core.text.atlas.take_fills();
    for p in &mut core.images.pages { p.dirty = None; }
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
        (0..4usize).map(|idx| DotCycleDot {
            x: 2.0 + idx as f32 * 3.0, y: 6.0, size: 2.0, radius: 0.5, still: 0.4,
            cycle: Some(Cycle {
                period: 1.0, phase: idx as f32 * 0.25, stops: CYCLE_STOPS, still: 0.4, fps: 10.0,
            }),
        }).collect()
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

/// Suite 1a: Post-scroll `scroll_chrome` (`scroll_hold_wake`) admits zero-patch idle skips across
/// 12 pre-due + 12 post-due unchanged poll frames (`idle_build_skips == 24`, stepping cleanly
/// across the `0.50 s` deadline without `frame.rs::timer_step` splitting, bit-exact instances)
/// while preserving a concurrent `CaretSlotMode::Hard` blink deadline past `scroll_hold_wake`
/// expiry.
#[test]
fn post_scroll_chrome_hold_wake_skips_24_unchanged_polls_and_preserves_hard_caret() {
    struct Scene { edit: TextEdit, driver: Rc<HoldChromeDriver> }

    fn view(s: &Scene, _: &mut Cx<Scene>) -> El {
        let driver = s.driver.clone();
        col().size(320.0, 220.0).fill(BG)
            .child(
                col().key("feed").size(300.0, 140.0).scroll(ScrollSpec { stick_bottom: false })
                    .bind_path(move |_, patch| { patch.native_scroll_chrome(driver.clone()); })
                    .children((0..16usize).map(|i| {
                        el().key(format!("row-{i}")).size(280.0, 24.0).fill(CARD)
                            .child(text(format!("Item {i:02}")).color(Color::WHITE))
                    })),
            )
            .child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0)).key("composer").size(260.0, 34.0)
                    .caret(CARET_COLOR, SEL_COLOR).caret_blink(true)
                    .on_edit(|s: &mut Scene| &mut s.edit),
            )
    }

    let make = || {
        let mut edit = TextEdit::new("hello");
        edit.focused = true;
        let driver = HoldChromeDriver::new(0.50);
        let mut rt = Runtime::new(Scene { edit, driver }, view, (320.0, 220.0), Env::new(true, 1.0));
        rt.set_system_reduced_motion(false);
        rt.set_system_caret_blink(Some((1.5, 1.5)));
        rt.window_focus(true);
        rt.set_live_visible(true);
        assert!(!rt.frame(0.0));
        rt
    };

    let (mut fast, mut reference) = (make(), make());
    assert!((fast.core().motion.scroll_hold_wake().expect("scroll_hold_wake").0 - 0.50).abs() < 1e-6);
    let (_, blink_due) = fast.core().edit.caret_blink.due().expect("caret_blink.due()");
    assert!((blink_due - 1.50).abs() < 1e-6);
    assert!(fast.core().has_hard_caret_slot());

    let (build0, paint0) = (fast.core().tree.build_gen, fast.core().paint_count());

    // 1. 12 pre-due unchanged poll frames (`12 * 0.041 = 0.492 < 0.50`): zero builds, no splits.
    for step in 1..=12u64 {
        reference.core_mut().clear_idle_stamp_for_test();
        assert!(!fast.frame(0.041));
        assert!(!reference.frame(0.041));
        assert_eq!(fast.core().tree.build_gen, build0, "pre-due step {step}: must skip build");
        assert_eq!(fast.core().paint_count(), paint0, "pre-due step {step}: must skip paint");
        assert_eq!(fast.core().idle_skip_counts().0, step, "pre-due step {step}: idle_build_skips");
        assert_bit_identical(&fast, &reference, &format!("pre-due step {step}"));
        assert!(fast.core().motion.scroll_hold_wake().is_some());
    }

    // 2. Cross `0.50 s` cleanly in one frame step (`0.492 + 0.012 = 0.504`, where
    //    `0.492 + TIMER_FRAME (0.016667) = 0.508667 >= 0.504` so `timer_step` does NOT split),
    //    then run 11 more unchanged post-due poll frames (`0.504..=0.871 < 1.50`).
    for post in 1..=12u64 {
        let dt = if post == 1 { 0.012 } else { DT_30 };
        reference.core_mut().clear_idle_stamp_for_test();
        assert!(!fast.frame(dt));
        assert!(!reference.frame(dt));
        assert_eq!(fast.core().tree.build_gen, build0, "post-due step {post}: must skip build");
        assert_eq!(fast.core().paint_count(), paint0, "post-due step {post}: must skip paint");
        assert_eq!(fast.core().idle_skip_counts().0, 12 + post, "post-due step {post}");
        assert_bit_identical(&fast, &reference, &format!("post-due step {post}"));
        assert_eq!(fast.core().motion.scroll_hold_wake(), None);
        let wake = fast.wake_deadline().expect("hard caret deadline preserved after expiry");
        assert!((wake - blink_due).abs() < 1e-6, "post-due {post}: expected {blink_due}, got {wake}");
    }
    assert_eq!(fast.core().idle_skip_counts().0, 24);
    assert_eq!(fast.state.driver.expired_polls.get(), 1);

    // 3. Crossing the preserved hard caret deadline at `1.50 s` toggles bit-identically.
    let dt_to_blink = (blink_due - fast.core().clock) + 0.02;
    reference.core_mut().clear_idle_stamp_for_test();
    assert!(!fast.frame(dt_to_blink));
    assert!(!reference.frame(dt_to_blink));
    assert_bit_identical(&fast, &reference, "post-expiry hard caret toggle");
    let (_, blink_due_2) = fast.core().edit.caret_blink.due().expect("Hidden arms next wake");
    assert!(blink_due_2 > fast.core().clock + 0.5);
}

/// Suite 1b: A delayed loop wake (`0.90 s`) sitting behind an earlier `scroll_hold_wake` (`0.50 s`)
/// must NOT be masked by `MotionState::loop_wake()`'s min or dropped when `scroll_hold_wake`
/// expires at `0.50 s`.
#[test]
fn delayed_loop_wake_behind_earlier_scroll_hold_wake_is_not_masked_or_dropped() {
    struct Scene { driver: Rc<HoldChromeDriver> }

    fn view(s: &Scene, _: &mut Cx<Scene>) -> El {
        let driver = s.driver.clone();
        col().size(320.0, 220.0).fill(BG)
            .child(
                col().key("feed").size(300.0, 140.0).scroll(ScrollSpec { stick_bottom: false })
                    .bind_path(move |_, patch| { patch.native_scroll_chrome(driver.clone()); })
                    .children((0..16usize).map(|i| el().key(format!("row-{i}")).size(280.0, 24.0).fill(CARD))),
            )
            .child(
                el().key("delayed-pulse").size(24.0, 24.0).fill(ACCENT)
                    .looping(LoopSpec::scale(0.5, 0.90, 0.5, 1.0)),
            )
    }

    let make = || {
        let driver = HoldChromeDriver::new(0.50);
        let mut rt = Runtime::new(Scene { driver }, view, (320.0, 220.0), Env::new(true, 1.0));
        rt.set_system_reduced_motion(false);
        rt.set_live_visible(true);
        assert!(!rt.frame(0.0));
        rt
    };

    let (mut rt, mut reference) = (make(), make());
    assert!((rt.core().motion.scroll_hold_wake().unwrap().0 - 0.50).abs() < 1e-6);
    assert!((rt.core().motion.raw_loop_wake().unwrap().0 - 0.90).abs() < 1e-6);
    assert!((rt.core().motion.loop_wake().unwrap().0 - 0.50).abs() < 1e-6);
    assert!(
        rt.core().paint.fast.or_init().idle_stamp.is_none(),
        "delayed loop wake behind scroll_hold_wake must fail closed on idle_paint_eligible"
    );

    // Crossing `0.50 s` must rebuild (0 skips) and keep the `0.90 s` delayed loop wake intact.
    assert!(!rt.frame(0.492));
    assert!(!reference.frame(0.492));
    assert!(!rt.frame(0.012));
    assert!(!reference.frame(0.012));
    assert_eq!(rt.core().idle_skip_counts().0, 0);
    assert_eq!(rt.core().motion.scroll_hold_wake(), None);
    let wake_after = rt.wake_deadline().expect("delayed loop wake must survive expiry");
    assert!((wake_after - 0.90).abs() < 1e-6, "expected 0.90 s delayed wake, got {wake_after}");
    assert_bit_identical(&rt, &reference, "after scroll_hold_wake expiry with delayed loop");

    let anim_rt = rt.frame(0.45);
    let anim_ref = reference.frame(0.45);
    assert!(anim_rt && anim_rt == anim_ref, "delayed loop must start past 0.90 s");
    assert_bit_identical(&rt, &reference, "delayed loop started at 0.954 s");
}

/// Suite 1c: A pending animated-image wake (`image_wake`, `0.80 s`) sitting behind an earlier
/// `scroll_hold_wake` (`0.30 s`) must NOT be masked by `MotionState::loop_wake()`'s min or
/// dropped when `scroll_hold_wake` expires at `0.30 s`.
#[cfg(all(not(target_arch = "wasm32"), feature = "gif"))]
#[test]
fn image_wake_behind_earlier_scroll_hold_wake_is_not_masked_or_dropped() {
    // Minimal 1x1 2-frame infinite-loop GIF: frame 0 red (800 ms = 80 centiseconds = 0x0050),
    // frame 1 green (800 ms).
    const TWO_FRAME_GIF_800MS: &[u8] = &[
        0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x01, 0x00, 0x01, 0x00, 0x91, 0x00, 0x00,
        0xFF, 0x00, 0x00, 0x00, 0xFF, 0x00, 0x00, 0x00, 0xFF, 0x00, 0x00, 0x00,
        0x21, 0xFF, 0x0B, b'N', b'E', b'T', b'S', b'C', b'A', b'P', b'E', b'2', b'.', b'0',
        0x03, 0x01, 0x00, 0x00, 0x00,
        0x21, 0xF9, 0x04, 0x00, 0x50, 0x00, 0x00, 0x00,
        0x2C, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x02, 0x02, 0x44, 0x01, 0x00,
        0x21, 0xF9, 0x04, 0x00, 0x50, 0x00, 0x00, 0x00,
        0x2C, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x02, 0x02, 0x4C, 0x01, 0x00,
        0x3B,
    ];
    let cache = crate::ImageCache::new(std::sync::Arc::new(|| {}));
    let gif = cache.load(TWO_FRAME_GIF_800MS.to_vec());
    assert_eq!(gif.wait(), Ok([1, 1]));
    assert_eq!(gif.frame_count(), 2);

    struct Scene {
        driver: Rc<HoldChromeDriver>,
        img: crate::Pixels,
    }
    fn view(s: &Scene, _: &mut Cx<Scene>) -> El {
        let driver = s.driver.clone();
        col().size(320.0, 220.0).fill(BG)
            .child(
                col().key("feed").size(300.0, 140.0).scroll(ScrollSpec { stick_bottom: false })
                    .bind_path(move |_, patch| { patch.native_scroll_chrome(driver.clone()); })
                    .children((0..16usize).map(|i| el().key(format!("row-{i}")).size(280.0, 24.0).fill(CARD))),
            )
            .child(el().key("anim-gif").size(16.0, 16.0).pixels(&s.img))
    }

    let make = || {
        let driver = HoldChromeDriver::new(0.30);
        let mut rt = Runtime::new(
            Scene { driver, img: gif.pixels().clone() },
            view, (320.0, 220.0), Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(false);
        rt.set_live_visible(true);
        assert!(!rt.frame(0.0));
        rt
    };

    let (mut rt, mut reference) = (make(), make());
    assert!((rt.core().motion.scroll_hold_wake().unwrap().0 - 0.30).abs() < 1e-6);
    assert!((rt.core().motion.image_wake().unwrap().0 - 0.80).abs() < 1e-6);
    assert!((rt.core().motion.loop_wake().unwrap().0 - 0.30).abs() < 1e-6);
    assert!(
        rt.core().paint.fast.or_init().idle_stamp.is_none(),
        "pending image_wake behind scroll_hold_wake must fail closed on idle_paint_eligible"
    );

    // Also verify the `image_wake_ok` guard directly when an image_wake is armed without
    // `had_unkeepable_image` (defending against any future image wake source).
    let prev_unkeepable = rt.core().paint.fast.or_init().had_unkeepable_image;
    if let Some(fast) = rt.core_mut().paint.fast.get_mut() { fast.had_unkeepable_image = false; }
    rt.core_mut().record_idle_paint_stamp(false, false, false);
    assert!(
        rt.core().paint.fast.or_init().idle_stamp.is_none(),
        "image_wake alone must still fail closed on idle_paint_eligible behind scroll_hold_wake"
    );
    rt.core_mut().paint.fast.or_insert().had_unkeepable_image = prev_unkeepable;

    // Crossing `0.30 s` must rebuild (0 skips) and preserve the `0.80 s` `image_wake`.
    assert!(!rt.frame(0.292));
    assert!(!reference.frame(0.292));
    assert!(!rt.frame(0.012));
    assert!(!reference.frame(0.012));
    assert_eq!(rt.core().idle_skip_counts().0, 0);
    assert_eq!(rt.core().motion.scroll_hold_wake(), None);
    let img_due = rt.core().motion.image_wake().expect("image_wake must survive scroll_hold expiry").0;
    assert!((img_due - 0.80).abs() < 1e-6, "expected 0.80 s image_wake, got {img_due}");
    assert!((rt.wake_deadline().unwrap() - 0.80).abs() < 1e-6);
    assert_bit_identical(&rt, &reference, "after scroll_hold expiry with pending image_wake");

    // Advancing past `0.80 s` flips the animated GIF to frame 1 bit-identically.
    assert!(!rt.frame(0.55));
    assert!(!reference.frame(0.55));
    assert_bit_identical(&rt, &reference, "animated GIF advanced past 0.80 s");
}

/// Suite 2: Dormant `Live<f32>` `Tween::linear` opacity binding + hard caret + 10 fps `DotCycle`
/// stays on quiet in-place patching across sub-step unchanged polls with `patched.is_empty()`,
/// unchanged `loop_steps`, quantized `0.20 s` wake cadence (never `0.26 s`), intact
/// `Presented::unchanged`, and unbroken `UploadPrefixTracker`, while real `Live::set` fails closed.
#[test]
fn dormant_live_tween_and_10fps_dot_cycle_keep_quiet_polls_zero_patch_and_quantized_wake() {
    struct Scene { edit: TextEdit, tween_op: Tween<f32>, live_badge: Live<f32> }

    fn view(s: &Scene, _: &mut Cx<Scene>) -> El {
        let mut root = col().size(360.0, 260.0).fill(BG)
            .child(el().key("dormant-tween").size(120.0, 24.0).fill(ACCENT).live_opacity(&s.tween_op))
            .child(el().key("live-badge").size(40.0, 16.0).fill(CARD).live_opacity(&s.live_badge))
            .child(
                el().key("spinner").size(16.0, 16.0).pixel_snap(false).dot_cycle(DotCycle {
                    view: 16.0, color: Color::WHITE, fps: 10.0, dots: ten_fps_dots(), essential: false,
                }),
            )
            .child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0)).key("composer").size(240.0, 32.0)
                    .caret(CARET_COLOR, SEL_COLOR).caret_blink(true)
                    .on_edit(|s: &mut Scene| &mut s.edit),
            );
        for i in 0..72usize {
            root = root.child(el().key(format!("pad-{i}")).size(4.0, 2.0).fill(CARD));
        }
        root
    }

    let make = || {
        let mut edit = TextEdit::new("abc");
        edit.focused = true;
        let mut rt = Runtime::new(
            Scene { edit, tween_op: Tween::linear(0.25, 0.75, Duration::from_millis(50)), live_badge: Live::new(0.8) },
            view, (360.0, 260.0), Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(false);
        rt.set_system_caret_blink(Some((2.0, 2.0)));
        rt.window_focus(true);
        rt.set_live_visible(true);
        rt.frame(0.0);
        rt.frame(0.10);
        rt.frame(0.0);
        rt
    };

    let (mut fast, mut reference) = (make(), make());
    let cfg = surface_config(360, 260);
    simulate_gpu_upload(&mut fast);
    let mut presented = None;
    Presented::record(&mut presented, &fast, &cfg, false);

    assert!(!fast.core().paint.keep.or_init().cycles.track_slots.is_empty());
    assert_eq!(fast.core().motion.anim_sources() & (AnimSource::TRACKS | AnimSource::LIVE), 0);
    assert_eq!(fast.core().paint.keep.or_init().cycles.dot_cycle_count, 1);
    assert!(fast.core().has_hard_caret_slot());

    let (build0, paint0) = (fast.core().tree.build_gen, fast.core().paint_count());
    let (loop_steps0, patches0) = (fast.core().paint.fast.or_init().loop_steps, fast.core().paint.fast.or_init().quiet_loop_patches);
    let gen0 = fast.upload_prefix_proof().expect("seed upload prefix proof").next_stream_gen;

    // 1. Four unchanged sub-step polls inside `[0.10, 0.20)` (`0.115, 0.130, 0.145, 0.160`):
    //    `patched.is_empty()`, unchanged `loop_steps`, quantized `0.20 s` wake (never `0.26 s`).
    for step in 1..=4u64 {
        reference.core_mut().clear_idle_stamp_for_test();
        assert!(!fast.frame(0.015));
        assert!(!reference.frame(0.015));
        assert_eq!(fast.core().tree.build_gen, build0, "sub-step {step}: must skip build");
        assert_eq!(fast.core().paint_count(), paint0, "sub-step {step}: must skip paint");
        assert_eq!(fast.core().paint.fast.or_init().quiet_loop_patches, patches0 + step);
        assert_eq!(fast.core().paint.fast.or_init().loop_steps, loop_steps0);
        let wake = fast.wake_deadline().expect("10 Hz quantized wake");
        assert!(
            (wake - 0.20).abs() < 1e-6,
            "sub-step {step} (clock={:.3}): expected 0.20 s wake, got {wake:.6}",
            fast.core().clock
        );
        assert!(presented.as_ref().unwrap().unchanged(&fast, &cfg, false, None));
        assert_eq!(fast.upload_prefix_proof().expect("proof").next_stream_gen, gen0);
        assert_bit_identical(&fast, &reference, &format!("dormant tween sub-step {step}"));
    }
    assert!((fast.core().clock - 0.16).abs() < 1e-6);

    // 2. Crossing `0.20 s` (`0.16 -> 0.195 -> 0.207`, no `timer_step` split) patches in place
    //    (`loop_steps == loop_steps0 + 1`) and advances the quantized wake to `0.30 s`.
    reference.core_mut().clear_idle_stamp_for_test();
    assert!(!fast.frame(0.035));
    assert!(!reference.frame(0.035));
    assert_eq!(fast.core().paint.fast.or_init().loop_steps, loop_steps0);
    assert!((fast.wake_deadline().unwrap() - 0.20).abs() < 1e-6);

    reference.core_mut().clear_idle_stamp_for_test();
    assert!(!fast.frame(0.012));
    assert!(!reference.frame(0.012));
    assert_eq!(fast.core().tree.build_gen, build0, "10 fps tick must patch in place");
    assert_eq!(fast.core().paint.fast.or_init().loop_steps, loop_steps0 + 1);
    assert!((fast.wake_deadline().unwrap() - 0.30).abs() < 1e-6);
    assert_bit_identical(&fast, &reference, "10 fps dot bucket tick");

    // 3. Real `Live::set` fails closed immediately to a full `build()`.
    assert!(fast.state.live_badge.set(0.35));
    assert!(reference.state.live_badge.set(0.35));
    assert!(fast.core().live_pending());
    reference.core_mut().clear_idle_stamp_for_test();
    fast.frame(DT_60);
    reference.frame(DT_60);
    assert!(fast.core().tree.build_gen > build0);
    assert_bit_identical(&fast, &reference, "real Live::set fail-closed");
}

/// Suite 2b: A paused `time_scale(0.0)` 10 Hz `DotCycle` beside a focused hard-blink caret
/// must NOT re-arm a `0.20 s` dot wake during quiet polls (`rearm_loop_wake` respects
/// `node_time_scale > 0.0` just like `arm_dot_cycle_wake`).
#[test]
fn paused_time_scale_zero_dot_cycle_does_not_arm_wake_on_quiet_polls() {
    struct Scene { edit: TextEdit }

    fn view(s: &Scene, _: &mut Cx<Scene>) -> El {
        col().size(280.0, 120.0).fill(BG)
            .child(
                el().key("paused-spinner").size(16.0, 16.0).pixel_snap(false).time_scale(0.0)
                    .dot_cycle(DotCycle {
                        view: 16.0, color: Color::WHITE, fps: 10.0, dots: ten_fps_dots(), essential: false,
                    }),
            )
            .child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0)).key("composer").size(220.0, 32.0)
                    .caret(CARET_COLOR, SEL_COLOR).caret_blink(true)
                    .on_edit(|s: &mut Scene| &mut s.edit),
            )
    }

    let make = || {
        let mut edit = TextEdit::new("paused");
        edit.focused = true;
        let mut rt = Runtime::new(Scene { edit }, view, (280.0, 120.0), Env::new(true, 1.0));
        rt.set_system_reduced_motion(false);
        rt.set_system_caret_blink(Some((2.0, 2.0)));
        rt.window_focus(true);
        rt.set_live_visible(true);
        assert!(!rt.frame(0.0));
        rt
    };

    let (mut fast, mut reference) = (make(), make());
    assert_eq!(fast.core().paint.keep.or_init().cycles.dot_cycle_count, 1);
    assert_eq!(fast.core().ambient, None, "paused time_scale(0.0) DotCycle sets no ambient period");
    let wake0 = fast.wake_deadline().expect("focused hard caret wake");
    assert!((wake0 - 2.0).abs() < 1e-6, "only 2.0 s hard caret wake should be armed, got {wake0}");

    let build0 = fast.core().tree.build_gen;
    let patches0 = fast.core().paint.fast.or_init().quiet_loop_patches;
    // Quiet poll at `0.16 s`: takes quiet patch without rebuilding AND must NOT arm a `0.20 s`
    // wake for the paused `time_scale(0.0)` DotCycle!
    reference.core_mut().clear_idle_stamp_for_test();
    assert!(!fast.frame(0.16));
    assert!(!reference.frame(0.16));
    assert_eq!(fast.core().tree.build_gen, build0, "quiet poll must skip build");
    assert_eq!(fast.core().paint.fast.or_init().quiet_loop_patches, patches0 + 1);
    let wake1 = fast.wake_deadline().expect("hard caret wake must remain armed");
    assert!(
        (wake1 - 2.0).abs() < 1e-6,
        "paused time_scale(0.0) DotCycle must NOT arm a 0.20 s wake; expected 2.0 s, got {wake1}"
    );
    assert_bit_identical(&fast, &reference, "paused time_scale(0.0) dot-cycle quiet poll");
}

/// Suite 3: Real production `loop_step` -> natural `frame()` settling path (zero manual
/// `keep.moved.clear()` or direct `record_idle_paint_stamp` bypasses) for both rigid `ScrollSlot`
/// and `OpacityTrackSlot`: once settled, the very next unchanged poll performs `0` extra builds.
#[test]
fn production_scroll_slot_and_opacity_track_loop_step_settle_with_zero_extra_poll_builds() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    struct ScrollCaretScene { edit: TextEdit }

    fn scroll_caret_view(s: &ScrollCaretScene, _: &mut Cx<ScrollCaretScene>) -> El {
        let list = col().w_full().pt(80.0).gap(12.0)
            .child(el().key("card-a").size(260.0, 36.0).fill(CARD))
            .child(el().key("card-b").size(260.0, 36.0).fill(ACCENT))
            .child(el().key("spacer").size(10.0, 280.0))
            .child(el().key("off-1").size(260.0, 60.0).fill(CARD));
        col().size(360.0, 420.0).fill(BG)
            .child(col().key("vp").size(320.0, 340.0).scroll(ScrollSpec { stick_bottom: false }).child(list))
            .child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0)).key("field").size(240.0, 32.0)
                    .caret(CARET_COLOR, SEL_COLOR).caret_blink(true)
                    .on_edit(|s: &mut ScrollCaretScene| &mut s.edit),
            )
    }

    let make_scroll = || {
        let mut edit = TextEdit::new("note");
        edit.focused = true;
        let mut rt = Runtime::new(ScrollCaretScene { edit }, scroll_caret_view, (360.0, 420.0), Env::new(true, 1.0));
        attach_manual_clock(&mut rt, 1.0);
        rt.set_system_caret_blink(Some((2.0, 2.0)));
        rt.window_focus(true);
        rt.set_live_visible(true);
        assert!(!rt.frame(0.0));
        rt.update(|_, tx| tx.scroll_to("vp", 0.0, 40.0));
        seek_clock(&mut rt, 1.0 + DT_60);
        rt.frame(DT_60);
        rt
    };

    let (mut scroll_fast, mut scroll_ref) = (make_scroll(), make_scroll());
    assert!(!scroll_fast.core().paint.keep.or_init().cycles.scrolls.is_empty());
    assert!(scroll_fast.core().has_active_scroll_coast());
    assert!(!scroll_fast.core().quiet_loop_slots_eligible());

    let (mut now, mut scroll_fast_steps) = (1.0 + DT_60, 0usize);
    for _ in 0..180 {
        now += DT_60;
        seek_clock(&mut scroll_fast, now);
        seek_clock(&mut scroll_ref, now);
        match scroll_fast.core_mut().loop_step(DT_60) {
            Ok(_) => scroll_fast_steps += 1,
            Err(_) => { scroll_fast.frame(DT_60); }
        }
        scroll_ref.frame(DT_60);
        assert_bit_identical(&scroll_fast, &scroll_ref, "natural scroll settle step");
        if !scroll_fast.core().animating { break; }
    }
    assert!(scroll_fast_steps >= 3, "expected rigid scroll loop_step hits, got {scroll_fast_steps}");
    assert!(!scroll_fast.core().animating && !scroll_fast.core().has_active_scroll_coast());
    assert!(scroll_fast.core().paint.fast.or_init().idle_stamp.is_some());

    let (s_build0, s_skips0) = (scroll_fast.core().tree.build_gen, scroll_fast.core().idle_skip_counts().0);
    now += DT_60;
    seek_clock(&mut scroll_fast, now);
    seek_clock(&mut scroll_ref, now);
    scroll_ref.core_mut().clear_idle_stamp_for_test();
    assert!(!scroll_fast.frame(DT_60));
    assert!(!scroll_ref.frame(DT_60));
    assert_eq!(scroll_fast.core().tree.build_gen, s_build0, "settled scroll poll: 0 extra builds");
    assert_eq!(scroll_fast.core().idle_skip_counts().0, s_skips0 + 1);
    assert_bit_identical(&scroll_fast, &scroll_ref, "post-settle scroll poll");

    let blink_due = scroll_fast.core().edit.caret_blink.due().unwrap().1;
    let target = blink_due + 0.01;
    seek_clock(&mut scroll_fast, target);
    seek_clock(&mut scroll_ref, target);
    scroll_ref.core_mut().clear_idle_stamp_for_test();
    assert!(!scroll_fast.frame(target - now));
    assert!(!scroll_ref.frame(target - now));
    assert_eq!(scroll_fast.core().tree.build_gen, s_build0, "post-settle caret toggle: 0 builds");
    assert_bit_identical(&scroll_fast, &scroll_ref, "post-settle scroll hard-caret toggle");

    // Part B: Real production `OpacityTrackSlot` driven through `loop_step` -> natural settle.
    fn opacity_view(op: &f32, _: &mut Cx<f32>) -> El {
        col().size(240.0, 120.0).fill(BG).child(
            row().key("panel").size(160.0, 48.0).opacity(*op).fill(ACCENT)
                .child(el().size(24.0, 24.0).fill(CARD))
                .child(el().size(24.0, 24.0).fill(Color::WHITE)),
        )
    }

    let make_op = || {
        let mut rt = Runtime::new(0.25f32, opacity_view, (240.0, 120.0), Env::new(true, 1.0));
        attach_manual_clock(&mut rt, 1.0);
        rt.set_live_visible(true);
        rt.frame(0.0);
        rt.update(|op, tx| { *op = 0.75; tx.motion_curve(rune_motion::Curve::tween(0.12, Easing::LINEAR)); });
        seek_clock(&mut rt, 1.0 + DT_60);
        rt.frame(DT_60);
        rt
    };

    let (mut op_rt, mut op_ref) = (make_op(), make_op());
    assert!(!op_rt.core().paint.keep.or_init().cycles.track_slots.is_empty());

    let (mut op_now, mut op_fast_steps) = (1.0 + DT_60, 0usize);
    for _ in 0..30 {
        op_now += DT_60;
        seek_clock(&mut op_rt, op_now);
        seek_clock(&mut op_ref, op_now);
        match op_rt.core_mut().loop_step(DT_60) {
            Ok(patched) => { assert!(!patched.is_empty()); op_fast_steps += 1; }
            Err(_) => { op_rt.frame(DT_60); }
        }
        op_ref.frame(DT_60);
        assert_bit_identical(&op_rt, &op_ref, "natural opacity settle step");
        if !op_rt.core().animating { break; }
    }
    assert!(op_fast_steps >= 4, "expected opacity track loop_step hits, got {op_fast_steps}");
    assert!(!op_rt.core().animating);
    assert!(op_rt.core().paint.fast.or_init().idle_stamp.is_some());

    let (build_settled, skips_settled) = (op_rt.core().tree.build_gen, op_rt.core().idle_skip_counts().0);
    op_now += DT_60;
    seek_clock(&mut op_rt, op_now);
    seek_clock(&mut op_ref, op_now);
    op_ref.core_mut().clear_idle_stamp_for_test();
    assert!(!op_rt.frame(DT_60));
    assert!(!op_ref.frame(DT_60));
    assert_eq!(op_rt.core().tree.build_gen, build_settled, "0 extra builds on next poll");
    assert_eq!(op_rt.core().idle_skip_counts().0, skips_settled + 1);
    assert_bit_identical(&op_rt, &op_ref, "post-settle opacity poll");
}

/// Suite 4: Finished `El::loop_times(1)` (single slide AND completed still-visible counter-slide
/// pair with 2 recorded slots), `reduced_motion` held-still loops, and `loop_step` missed-drawable
/// `dirty_since_build` re-reporting safety.
#[test]
fn finished_loops_counter_slide_pair_reduced_motion_and_dirty_since_build_safety() {
    // 4a. Finished finite `El::loop_times(1)` single slide track.
    fn finite_slide_view(_: &(), _: &mut Cx<()>) -> El {
        let spec = LoopSpec::slide(0.2, [0.0, 0.0], [1.0, 0.0]).easing(Easing::LINEAR);
        col().size(200.0, 80.0).fill(BG).child(
            el().key("window").size(120.0, 16.0).clip_soft(0.0)
                .child(el().key("bar").size(30.0, 16.0).fill(ACCENT).looping(spec).loop_times(1)),
        )
    }

    let mut fin = Runtime::new((), finite_slide_view, (200.0, 80.0), Env::new(true, 1.0));
    let mut fin_ref = Runtime::new((), finite_slide_view, (200.0, 80.0), Env::new(true, 1.0));
    for rt in [&mut fin, &mut fin_ref] {
        rt.set_system_reduced_motion(false);
        rt.set_live_visible(true);
        rt.frame(0.0);
        rt.frame(0.5);
        rt.frame(DT_60);
    }
    assert!(fin.core().paint.fast.or_init().had_painted_loop && !fin.core().has_running_painted_loop());
    let (fin_build0, fin_skips0) = (fin.core().tree.build_gen, fin.core().idle_skip_counts().0);
    for step in 1..=5u64 {
        fin_ref.core_mut().clear_idle_stamp_for_test();
        assert!(!fin.frame(DT_60));
        assert!(!fin_ref.frame(DT_60));
        assert_eq!(fin.core().tree.build_gen, fin_build0, "finite step {step}: must skip build");
        assert_eq!(fin.core().idle_skip_counts().0, fin_skips0 + step);
        assert_bit_identical(&fin, &fin_ref, &format!("finished loop_times step {step}"));
    }

    // 4b. Completed still-visible counter-slide pair (`SlideKind::Counter`, `loop_count() == 2`):
    //     must NEVER trip `debug_assert!(loops <= drawn_loops)` in `loop_step`, and once settled
    //     admits zero-patch idle skipping.
    fn counter_pair_view(_: &(), _: &mut Cx<()>) -> El {
        let band = LoopSpec::slide(0.2, [0.0, 0.0], [2.0, 0.0]).easing(Easing::LINEAR);
        let counter = LoopSpec::slide(0.2, [0.0, 0.0], [-1.0, 0.0]).easing(Easing::LINEAR);
        el().size(240.0, 48.0).fill(BG).child(
            el().key("sheen-win").absolute(16.0, 12.0).size(60.0, 24.0)
                .clip_fade(10.0, 0.0, 10.0, 0.0).looping(band).loop_times(1)
                .child(
                    el().key("sheen-counter").absolute(0.0, 0.0).size(120.0, 24.0)
                        .looping(counter).loop_times(1)
                        .child(el().size(120.0, 24.0).fill(ACCENT)),
                ),
        )
    }

    let mut pair = Runtime::new((), counter_pair_view, (240.0, 48.0), Env::new(true, 1.0));
    let mut pair_ref = Runtime::new((), counter_pair_view, (240.0, 48.0), Env::new(true, 1.0));
    for rt in [&mut pair, &mut pair_ref] {
        attach_manual_clock(rt, 0.0);
        rt.set_live_visible(true);
        assert!(rt.frame(0.0));
    }
    assert_eq!(pair.core().paint.keep.or_init().cycles.slides.len(), 1);
    assert_eq!(pair.core().paint.keep.or_init().cycles.drawn_loops.len(), 2);

    let mut t_pair = 0.0;
    for _ in 0..20 {
        t_pair += DT_60;
        seek_clock(&mut pair, t_pair);
        seek_clock(&mut pair_ref, t_pair);
        if pair.core_mut().loop_step(DT_60).is_err() { pair.frame(DT_60); }
        pair_ref.frame(DT_60);
        assert_bit_identical(&pair, &pair_ref, "counter-slide pair step");
        if !pair.core().animating { break; }
    }
    assert!(!pair.core().animating, "finite counter-slide pair must finish");
    // Calling `loop_step` after completion must decline cleanly with zero `debug_assert!` panic.
    t_pair += DT_60;
    seek_clock(&mut pair, t_pair);
    assert!(pair.core_mut().loop_step(DT_60).is_err());
    seek_clock(&mut pair_ref, t_pair);
    pair.frame(DT_60);
    pair_ref.frame(DT_60);
    assert!(!pair.core().has_running_painted_loop());
    let (pair_build0, pair_skips0) = (pair.core().tree.build_gen, pair.core().idle_skip_counts().0);
    for step in 1..=5u64 {
        t_pair += DT_60;
        seek_clock(&mut pair, t_pair);
        seek_clock(&mut pair_ref, t_pair);
        pair_ref.core_mut().clear_idle_stamp_for_test();
        assert!(!pair.frame(DT_60));
        assert!(!pair_ref.frame(DT_60));
        assert_eq!(pair.core().tree.build_gen, pair_build0, "counter-slide idle step {step}");
        assert_eq!(pair.core().idle_skip_counts().0, pair_skips0 + step);
        assert_bit_identical(&pair, &pair_ref, &format!("counter-slide idle step {step}"));
    }

    // 4c. `reduced_motion` held-still non-essential loops skip `build()`.
    fn reduced_loop_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 80.0).fill(BG)
            .child(
                el().key("held-cycle").size(24.0, 24.0).fill(ACCENT).a11y_hidden().cycle(Cycle {
                    period: 1.0, phase: 0.0, stops: CYCLE_STOPS, still: 0.5, fps: Cycle::DISPLAY_RATE,
                }),
            )
            .child(icon(&SPIN_ARC, 16.0).key("held-rot").color(Color::WHITE).looping(LoopSpec::rotation(1.0).fps(30.0)))
    }

    let mut red = Runtime::new((), reduced_loop_view, (200.0, 80.0), Env::new(true, 1.0));
    let mut red_ref = Runtime::new((), reduced_loop_view, (200.0, 80.0), Env::new(true, 1.0));
    for rt in [&mut red, &mut red_ref] {
        rt.set_system_reduced_motion(true);
        rt.set_live_visible(true);
        assert!(!rt.frame(0.0));
    }
    assert!(red.core().paint.fast.or_init().had_painted_loop && !red.core().has_running_painted_loop());
    let (red_build0, red_skips0) = (red.core().tree.build_gen, red.core().idle_skip_counts().0);
    for step in 1..=5u64 {
        red_ref.core_mut().clear_idle_stamp_for_test();
        assert!(!red.frame(DT_60));
        assert!(!red_ref.frame(DT_60));
        assert_eq!(red.core().tree.build_gen, red_build0, "reduced step {step}: must skip build");
        assert_eq!(red.core().idle_skip_counts().0, red_skips0 + step);
        assert_bit_identical(&red, &red_ref, &format!("reduced_motion held step {step}"));
    }

    // 4d. `loop_step` missed-drawable `dirty_since_build` safety.
    fn stepped_slots_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 100.0).fill(BG)
            .child(
                el().key("cyc").size(20.0, 20.0).fill(ACCENT).a11y_hidden().cycle(Cycle {
                    period: 1.0, phase: 0.0, stops: CYCLE_STOPS, still: 0.5, fps: 10.0,
                }),
            )
            .child(
                el().key("dots").size(16.0, 16.0).pixel_snap(false).dot_cycle(DotCycle {
                    view: 16.0, color: Color::WHITE, fps: 10.0, dots: ten_fps_dots(), essential: false,
                }),
            )
            .child(icon(&SPIN_ARC, 16.0).key("rot").color(Color::WHITE).looping(LoopSpec::rotation(1.0).fps(10.0)))
    }

    let mut step_rt = Runtime::new((), stepped_slots_view, (200.0, 100.0), Env::new(true, 1.0));
    attach_manual_clock(&mut step_rt, 0.0);
    step_rt.set_live_visible(true);
    step_rt.frame(0.0);
    assert_eq!(step_rt.core().paint.keep.or_init().cycles.slots.len(), 1);
    assert_eq!(step_rt.core().paint.keep.or_init().cycles.dot_cycles.len(), 1);
    assert_eq!(step_rt.core().paint.keep.or_init().cycles.rotations.len(), 1);

    let mut patched_1 = Vec::new();
    let core = step_rt.core_mut();
    let (next_wall, next_t) = (core.clock + 0.12, core.t + 0.12);
    let turns_1 = core.rotation_turns(next_wall, next_t).expect("rotation turns");
    core.clock = next_wall;
    core.t = next_t;
    core.scene.set_time(next_t);
    core.sample_cycle_slots_with(&mut patched_1, true);
    core.apply_rotations_with(&turns_1, &mut patched_1, true);
    assert_eq!(patched_1.len(), 1 + 4 + 1);

    let mut patched_quiet = Vec::new();
    let turns_same = core.rotation_turns(core.clock, core.t).expect("rotation turns same");
    core.sample_cycle_slots_with(&mut patched_quiet, false);
    core.apply_rotations_with(&turns_same, &mut patched_quiet, false);
    assert!(patched_quiet.is_empty());

    let mut patched_missed = Vec::new();
    core.sample_cycle_slots_with(&mut patched_missed, true);
    core.apply_rotations_with(&turns_same, &mut patched_missed, true);
    assert_eq!(patched_missed, patched_1);
}

#[test]
fn dot_cycle_cpu_renderer_caps_wake_cadence_to_10_hz() {
    fn view(fps: &f32, _: &mut Cx<f32>) -> El {
        el().size(32.0, 32.0).child(
            el().key("spinner")
                .size(16.0, 16.0)
                .pixel_snap(false)
                .dot_cycle(DotCycle {
                    view: 16.0,
                    color: Color::WHITE,
                    fps: *fps,
                    dots: ten_fps_dots(),
                    essential: false,
                }),
        )
    }

    let make = |fps: f32, kind: crate::RendererKind| {
        let mut rt = Runtime::new(fps, view, (32.0, 32.0), Env::new(true, 1.0));
        attach_manual_clock(&mut rt, 0.0);
        rt.set_live_visible(true);
        rt.set_renderer_kind(kind);
        rt.frame(0.0);
        rt
    };

    let gpu = make(30.0, crate::RendererKind::Gpu);
    assert!((gpu.core().ambient.unwrap() - 1.0 / 30.0).abs() < 1e-6);
    assert!((gpu.wake_deadline().unwrap() - DT_30).abs() < 1e-6);

    let mut cpu = make(30.0, crate::RendererKind::Cpu);
    assert!((cpu.core().ambient.unwrap() - 0.1).abs() < 1e-6);
    assert!((cpu.wake_deadline().unwrap() - 0.1).abs() < 1e-6);
    assert_eq!(cpu.core().paint.keep.or_init().cycles.dot_cycles.len(), 1);

    seek_clock(&mut cpu, DT_30);
    assert_eq!(cpu.core_mut().loop_step(DT_30), Err("no loop due"));

    seek_clock(&mut cpu, 0.1);
    let patched = cpu.core_mut().loop_step(0.1).expect("cpu 10 Hz loop_step");
    assert_eq!(patched.len(), 4);
    assert!((cpu.wake_deadline().unwrap() - 0.2).abs() < 1e-6);

    seek_clock(&mut cpu, 0.2);
    assert!(cpu.core_mut().paint_cycle_tick(), "cpu 10 Hz paint_cycle_tick");
    assert!((cpu.wake_deadline().unwrap() - 0.3).abs() < 1e-6);

    // Switching back to GPU restores the full 30 Hz cadence on rebuild.
    cpu.set_renderer_kind(crate::RendererKind::Gpu);
    cpu.frame(0.0);
    assert!((cpu.core().ambient.unwrap() - 1.0 / 30.0).abs() < 1e-6);
    assert!((cpu.wake_deadline().unwrap() - 7.0 / 30.0).abs() < 1e-6);

    // Slower explicit cadence (5 Hz) stays unchanged on CPU.
    let slow = make(5.0, crate::RendererKind::Cpu);
    assert!((slow.core().ambient.unwrap() - 0.2).abs() < 1e-6);
    assert!((slow.wake_deadline().unwrap() - 0.2).abs() < 1e-6);
}
