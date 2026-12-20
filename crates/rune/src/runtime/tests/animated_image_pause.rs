//! Deterministic headless tests for window-level animated image pause/resume
//! (`Tx::set_animated_images_paused`, `Runtime::set_animated_images_paused`).

use super::*;
use crate::{AnimationControl, App, AppSpec, ImageCache, InlineIcon, Pixels, TextStyle};

// Minimal 1x1 3-frame infinite-loop GIF (red 100ms, green 100ms, blue 100ms).
#[cfg(not(target_arch = "wasm32"))]
const THREE_FRAME_GIF: &[u8] = &[
    0x47, 0x49, 0x46, 0x38, 0x39, 0x61, // GIF89a
    0x01, 0x00, 0x01, 0x00, 0x91, 0x00, 0x00, // 1x1, GCT flag + size 4
    0xFF, 0x00, 0x00, // 0: red
    0x00, 0xFF, 0x00, // 1: green
    0x00, 0x00, 0xFF, // 2: blue
    0x00, 0x00, 0x00, // 3: unused
    0x21, 0xFF, 0x0B, b'N', b'E', b'T', b'S', b'C', b'A', b'P', b'E', b'2', b'.', b'0',
    0x03, 0x01, 0x00, 0x00, 0x00, // loop forever
    // Frame 0: red (100ms)
    0x21, 0xF9, 0x04, 0x00, 0x0A, 0x00, 0x00, 0x00,
    0x2C, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00,
    0x02, 0x02, 0x44, 0x01, 0x00,
    // Frame 1: green (100ms)
    0x21, 0xF9, 0x04, 0x00, 0x0A, 0x00, 0x00, 0x00,
    0x2C, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00,
    0x02, 0x02, 0x4C, 0x01, 0x00,
    // Frame 2: blue (100ms)
    0x21, 0xF9, 0x04, 0x00, 0x0A, 0x00, 0x00, 0x00,
    0x2C, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00,
    0x02, 0x02, 0x54, 0x01, 0x00,
    0x3B, // trailer
];

#[cfg(not(target_arch = "wasm32"))]
fn load_three_frame_gif() -> crate::Image {
    let cache = ImageCache::new(std::sync::Arc::new(|| {}));
    let img = cache.load(THREE_FRAME_GIF.to_vec());
    assert_eq!(img.wait(), Ok([1, 1]));
    assert_eq!(img.frame_count(), 3);
    img
}

#[cfg(not(target_arch = "wasm32"))]
fn image_quad_colors<S>(rt: &Runtime<S>) -> Vec<[u8; 4]> {
    rt.instances
        .iter()
        .filter(|i| i.kind() == Some(crate::render::Kind::Image))
        .map(|i| {
            let page = &rt.core().images.pages[i.params[0] as usize];
            let x = i.uv[0] as u32;
            let y = i.uv[1] as u32;
            let off = ((y * page.width + x) * 4) as usize;
            [page.data()[off], page.data()[off + 1], page.data()[off + 2], page.data()[off + 3]]
        })
        .collect()
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn runtime_pause_clears_image_wake_holds_frame_and_resumes_smoothly() {
    let img = load_three_frame_gif();
    struct State {
        img: Pixels,
        extra: Option<Pixels>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col()
            .size(160.0, 120.0)
            .child(el().key("a").size(16.0, 16.0).pixels(&s.img));
        if let Some(extra) = &s.extra {
            root = root.child(el().key("b").size(16.0, 16.0).pixels(extra));
        }
        root
    }

    let mut rt = Runtime::new(
        State { img: img.pixels().clone(), extra: None },
        view,
        (160.0, 120.0),
        Env::new(true, 1.0),
    );
    assert!(!rt.animated_images_paused());

    rt.frame(0.0);
    assert_eq!(image_quad_colors(&rt), vec![[255, 0, 0, 255]]);
    let d0 = rt.wake_deadline().expect("animated GIF arms image wake");
    assert!((d0 - 0.1).abs() < 1e-6, "got {d0}");

    // Advance to frame 1 (green) at t = 0.12 (0.08s remaining before blue).
    rt.frame(0.12);
    assert_eq!(image_quad_colors(&rt), vec![[0, 255, 0, 255]]);
    let d1 = rt.wake_deadline().expect("frame 1 arms next wake");
    assert!((d1 - 0.2).abs() < 1e-6, "got {d1}");

    // Pausing clears the pending animated image wake immediately without rebuilding the view.
    let commits_before = rt.stats.commits;
    rt.set_animated_images_paused(true);
    assert!(rt.animated_images_paused());
    assert_eq!(rt.wake_deadline(), None, "pausing must immediately clear image wake deadline");
    assert_eq!(rt.stats.commits, commits_before, "pausing must not force a view rebuild");

    // Idempotent repeated pause is a no-op.
    rt.set_animated_images_paused(true);
    assert_eq!(rt.wake_deadline(), None);

    // Repaints across huge elapsed time while paused hold green with zero wakes and zero copies.
    let copies_before = rt.core().images.copies;
    for dt in [0.05, 0.2, 5.0, 60.0] {
        rt.frame(dt);
        assert_eq!(image_quad_colors(&rt), vec![[0, 255, 0, 255]], "frame must hold green");
        assert_eq!(rt.wake_deadline(), None, "no wake deadline may be re-armed while paused");
    }
    assert_eq!(rt.core().images.copies, copies_before, "paused repaints must copy zero frames");
    assert_eq!(rt.stats.commits, commits_before, "no spurious view rebuild while paused");

    // Newly mounted animated image while paused also starts held on frame 0 with zero wakes.
    let img_b = load_three_frame_gif();
    rt.update(|s, _| s.extra = Some(img_b.pixels().clone()));
    rt.frame(1.0);
    assert_eq!(image_quad_colors(&rt), vec![[0, 255, 0, 255], [255, 0, 0, 255]]);
    assert_eq!(rt.wake_deadline(), None);

    rt.frame(3.0);
    assert_eq!(image_quad_colors(&rt), vec![[0, 255, 0, 255], [255, 0, 0, 255]]);
    assert_eq!(rt.wake_deadline(), None);

    // Resuming marks stale for one paint pass (no view rebuild) and continues smoothly.
    let commits_at_resume = rt.stats.commits;
    rt.set_animated_images_paused(false);
    assert!(!rt.animated_images_paused());
    assert!(rt.stale(), "resume must request one paint pass to re-arm image deadlines");

    // First frame after resume (even after an idle jump of 20.0s!) re-anchors at held frames.
    rt.frame(20.0);
    assert_eq!(rt.stats.commits, commits_at_resume, "resume must not rebuild view");
    assert!(!rt.stale(), "stale clears once resumed frame paints");
    assert_eq!(image_quad_colors(&rt), vec![[0, 255, 0, 255], [255, 0, 0, 255]]);
    let now_after_resume = rt.clock;
    let next_after_resume = rt.wake_deadline().expect("resume must re-arm earliest image wake");
    assert!(
        (next_after_resume - (now_after_resume + 0.08)).abs() < 1e-6,
        "expected earliest wake 0.08s after resume ({}), got {next_after_resume}",
        now_after_resume + 0.08
    );

    // Step 0.07s: neither image has crossed its deadline yet.
    rt.frame(0.07);
    assert_eq!(image_quad_colors(&rt), vec![[0, 255, 0, 255], [255, 0, 0, 255]]);

    // Step 0.015s (total 0.085s): first image advances green -> blue; second stays on red.
    rt.frame(0.015);
    assert_eq!(image_quad_colors(&rt), vec![[0, 0, 255, 255], [255, 0, 0, 255]]);

    // Step 0.02s (total 0.105s): second image advances red -> green.
    rt.frame(0.02);
    assert_eq!(image_quad_colors(&rt), vec![[0, 0, 255, 255], [0, 255, 0, 255]]);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn tx_on_focus_and_on_visibility_pause_resume_and_preserve_unrelated_wakes() {
    struct State {
        img: Pixels,
        focused: bool,
        visible: bool,
    }
    fn init() -> State {
        State { img: load_three_frame_gif().pixels().clone(), focused: true, visible: true }
    }
    let spec = AppSpec::new(
        "PauseOnBlur",
        (160.0, 120.0),
        init,
        |s, _| {
            col()
                .size(160.0, 120.0)
                .child(el().key("gif").size(16.0, 16.0).pixels(&s.img))
        },
    );
    let mut rt = App::new(spec)
        .on_focus(|s, focused, tx| {
            s.focused = focused;
            tx.set_animated_images_paused(!s.focused || !s.visible);
        })
        .on_visibility(|s, visible, tx| {
            s.visible = visible;
            tx.set_animated_images_paused(!s.focused || !s.visible);
        })
        .headless_runtime((160.0, 120.0), Env::new(true, 1.0));
    rt.window_focus(true);
    rt.frame(0.0);
    assert!(rt.wake_deadline().is_some());

    // Arm an unrelated poll wake at t = 0.50 (later than GIF's 0.10 wake) and drain it into the queue.
    rt.update_if(|_, tx| {
        tx.wake_after(std::time::Duration::from_millis(500));
        false
    });
    rt.frame(0.0);
    assert!((rt.wake_deadline().unwrap() - 0.1).abs() < 1e-6);

    // Blur pauses animated images: GIF wake drops immediately, poll wake at 0.50 stays intact!
    rt.window_focus(false);
    assert!(rt.animated_images_paused());
    assert!(
        (rt.wake_deadline().unwrap() - 0.5).abs() < 1e-6,
        "pausing animated images must preserve unrelated poll wakes"
    );

    // Fire the preserved poll wake while still blurred: GIF stays frozen on red, no wake left.
    rt.frame(0.5);
    assert_eq!(image_quad_colors(&rt), vec![[255, 0, 0, 255]]);
    assert_eq!(rt.wake_deadline(), None);

    // Occlude while blurred -> stay paused. Refocus while still occluded -> stay paused!
    rt.set_live_visible(false);
    assert!(rt.animated_images_paused());
    rt.window_focus(true);
    assert!(rt.animated_images_paused());

    // Uncover while focused -> resumes cleanly from red with zero catch-up skip!
    rt.set_live_visible(true);
    assert!(!rt.animated_images_paused());
    rt.frame(10.0);
    assert_eq!(image_quad_colors(&rt), vec![[255, 0, 0, 255]]);
    assert!((rt.wake_deadline().unwrap() - (rt.clock + 0.1)).abs() < 1e-6);

    // Also verify non-image `loop_wake` is preserved when pausing animated images.
    let (clk, anim_t) = (rt.clock, rt.t);
    rt.core_mut().motion.arm_loop_wake(clk + 0.4, anim_t + 0.4);
    assert!((rt.wake_deadline().unwrap() - (rt.clock + 0.1)).abs() < 1e-6);
    rt.set_animated_images_paused(true);
    assert!(
        (rt.wake_deadline().unwrap() - (rt.clock + 0.4)).abs() < 1e-6,
        "pausing animated images must preserve non-image loop wakes (caret/icon/loop)"
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn inline_pill_and_per_image_control_independence_and_update_if_staleness() {
    let img = load_three_frame_gif();
    let ctrl_playing = AnimationControl::new();
    let ctrl_paused = AnimationControl::new();
    ctrl_paused.pause();
    ctrl_paused.seek_frame(2); // held on blue

    struct State {
        inline_px: Pixels,
        playing_px: Pixels,
        paused_px: Pixels,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .size(240.0, 120.0)
            .child(
                crate::text("hi go")
                    .key("line")
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .inline_icon(3, InlineIcon::image(s.inline_px.clone()).size(12.0)),
            )
            .child(el().key("playing").size(16.0, 16.0).pixels(&s.playing_px))
            .child(el().key("paused").size(16.0, 16.0).pixels(&s.paused_px))
    }

    let mut rt = Runtime::new(
        State {
            inline_px: img.pixels().clone(),
            playing_px: img.controlled(&ctrl_playing),
            paused_px: img.controlled(&ctrl_paused),
        },
        view,
        (240.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(0.1);
    assert_eq!(
        image_quad_colors(&rt),
        vec![[0, 255, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]]
    );

    // `update_if` returning false reports stale only when pause state actually changes.
    assert!(rt.update_if(|_, tx| {
        tx.set_animated_images_paused(true);
        false
    }));
    assert!(!rt.update_if(|_, tx| {
        tx.set_animated_images_paused(true);
        false
    }));
    assert_eq!(rt.wake_deadline(), None);

    // Repaint while paused (also letting PaintKeep record the paused text node).
    rt.frame(5.0);
    rt.frame(5.0);
    assert_eq!(
        image_quad_colors(&rt),
        vec![[0, 255, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]]
    );
    assert_eq!(rt.wake_deadline(), None);

    // Resume via `Tx`: PaintKeep invalidates once so inline pill re-arms its wake too,
    // while `ctrl_paused` stays parked on blue!
    assert!(rt.update_if(|_, tx| {
        tx.set_animated_images_paused(false);
        false
    }));
    rt.frame(10.0);
    assert_eq!(
        image_quad_colors(&rt),
        vec![[0, 255, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]]
    );
    assert!((rt.wake_deadline().unwrap() - (rt.clock + 0.1)).abs() < 1e-6);

    rt.frame(0.1);
    assert_eq!(
        image_quad_colors(&rt),
        vec![[0, 0, 255, 255], [0, 0, 255, 255], [0, 0, 255, 255]]
    );
    rt.frame(0.1);
    assert_eq!(
        image_quad_colors(&rt),
        vec![[255, 0, 0, 255], [255, 0, 0, 255], [0, 0, 255, 255]],
        "inline pill & playing control wrap to red while individually paused control stays blue"
    );
    assert!(!ctrl_paused.is_playing());
}

#[test]
fn animated_image_pause_tx_later_wins_and_sizes_preserved() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);

    let mut a = Tx::default();
    a.set_animated_images_paused(true);
    let mut b = Tx::default();
    b.set_animated_images_paused(false);
    a.cold_mut().merge(*b.cold.take().unwrap());
    assert_eq!(a.cold().unwrap().animated_images_paused, Some(false));
}