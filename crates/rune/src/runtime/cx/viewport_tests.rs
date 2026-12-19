use std::cell::Cell;

use super::*;
use crate::{El, Env, Runtime, Tx, col, el, memo, region};

#[test]
fn type_sizes_stay_within_guardrails() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);
}

#[test]
fn desktop_default_matches_window_size_with_zero_keyboard_inset() {
    struct S {
        win: Cell<(f32, f32)>,
        vis: Cell<[f32; 4]>,
        unocc: Cell<(f32, f32)>,
        kb: Cell<f32>,
        resizes: Cell<bool>,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        s.win.set(cx.window_size());
        s.vis.set(cx.visible_viewport());
        s.unocc.set(cx.unoccluded_viewport_size());
        s.kb.set(cx.keyboard_inset());
        s.resizes.set(cx.keyboard_resizes_viewport());
        el().size(10.0, 10.0)
    }
    let mut rt = Runtime::new(
        S {
            win: Cell::new((0.0, 0.0)),
            vis: Cell::new([0.0; 4]),
            unocc: Cell::new((0.0, 0.0)),
            kb: Cell::new(-1.0),
            resizes: Cell::new(true),
        },
        view,
        (1280.0, 720.0),
        Env::default(),
    );
    rt.frame(0.0);
    assert_eq!(rt.state.win.get(), (1280.0, 720.0));
    assert_eq!(rt.state.vis.get(), [0.0, 0.0, 1280.0, 720.0]);
    assert_eq!(rt.state.unocc.get(), (1280.0, 720.0));
    assert_eq!(rt.state.kb.get(), 0.0);
    assert!(!rt.state.resizes.get());

    // Desktop resize updates window_size, visible_viewport, and unoccluded_viewport_size together.
    rt.set_viewport((900.0, 480.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.win.get(), (900.0, 480.0));
    assert_eq!(rt.state.vis.get(), [0.0, 0.0, 900.0, 480.0]);
    assert_eq!(rt.state.unocc.get(), (900.0, 480.0));
    assert_eq!(rt.state.kb.get(), 0.0);
    assert!(!rt.state.resizes.get());
}

#[test]
fn overlay_keyboard_open_resize_close_updates_visible_viewport_preserving_unoccluded() {
    struct S {
        win: Cell<(f32, f32)>,
        vis: Cell<[f32; 4]>,
        unocc: Cell<(f32, f32)>,
        kb: Cell<f32>,
        resizes: Cell<bool>,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        s.win.set(cx.window_size());
        s.vis.set(cx.visible_viewport());
        s.unocc.set(cx.unoccluded_viewport_size());
        s.kb.set(cx.keyboard_inset());
        s.resizes.set(cx.keyboard_resizes_viewport());
        el().size(10.0, 10.0)
    }
    let mut rt = Runtime::new(
        S {
            win: Cell::new((0.0, 0.0)),
            vis: Cell::new([0.0; 4]),
            unocc: Cell::new((0.0, 0.0)),
            kb: Cell::new(0.0),
            resizes: Cell::new(false),
        },
        view,
        (390.0, 844.0),
        Env::default(),
    );
    rt.frame(0.0);

    // iOS / Android adjustNothing keyboard open (312 pt).
    rt.set_keyboard_inset(312.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.win.get(), (390.0, 844.0));
    assert_eq!(rt.state.unocc.get(), (390.0, 844.0));
    assert_eq!(rt.state.vis.get(), [0.0, 0.0, 390.0, 532.0]);
    assert_eq!(rt.state.kb.get(), 312.0);
    assert!(!rt.state.resizes.get());

    // Resize keyboard taller (356 pt).
    rt.set_keyboard_inset(356.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.vis.get(), [0.0, 0.0, 390.0, 488.0]);
    assert_eq!(rt.state.unocc.get(), (390.0, 844.0));

    // Close keyboard.
    rt.set_keyboard_inset(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.vis.get(), [0.0, 0.0, 390.0, 844.0]);
    assert_eq!(rt.state.unocc.get(), (390.0, 844.0));
    assert_eq!(rt.state.kb.get(), 0.0);
}

#[test]
fn zoom_divides_visible_and_unoccluded_viewports_once() {
    struct S {
        vis: Cell<[f32; 4]>,
        unocc: Cell<(f32, f32)>,
        resizes: Cell<bool>,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.zoom(2.0);
        s.vis.set(cx.visible_viewport());
        s.unocc.set(cx.unoccluded_viewport_size());
        s.resizes.set(cx.keyboard_resizes_viewport());
        el().size(10.0, 10.0)
    }
    let mut rt = Runtime::new(
        S { vis: Cell::new([0.0; 4]), unocc: Cell::new((0.0, 0.0)), resizes: Cell::new(false) },
        view,
        (600.0, 800.0),
        Env::default(),
    );
    rt.set_keyboard_inset(300.0);
    rt.frame(0.0);
    assert_eq!(rt.state.vis.get(), [0.0, 0.0, 300.0, 250.0]);
    assert_eq!(rt.state.unocc.get(), (300.0, 400.0));

    // Explicit visual_viewport_y (120..500 window pt) -> (60..250 view pt, h = 190).
    rt.set_keyboard_inset(0.0);
    rt.core_mut().set_visual_viewport_y(Some((120.0, 500.0)));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.vis.get(), [0.0, 60.0, 300.0, 190.0]);

    // Explicit headless overrides divide by zoom once and clamp to window_size.
    rt.set_visible_viewport(Some([20.0, 40.0, 500.0, 600.0]));
    rt.set_unoccluded_viewport_size(Some((600.0, 1000.0)));
    rt.set_keyboard_resizes_viewport(true);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.vis.get(), [10.0, 20.0, 250.0, 300.0]);
    assert_eq!(rt.state.unocc.get(), (300.0, 500.0));
    assert!(rt.state.resizes.get());
}

#[test]
fn headless_setters_sanitize_clamp_and_dedup_noop_updates() {
    struct S {
        views: Cell<u32>,
        vis: Cell<[f32; 4]>,
        unocc: Cell<(f32, f32)>,
        resizes: Cell<bool>,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        s.views.set(s.views.get() + 1);
        s.vis.set(cx.visible_viewport());
        s.unocc.set(cx.unoccluded_viewport_size());
        s.resizes.set(cx.keyboard_resizes_viewport());
        el().size(10.0, 10.0)
    }
    let mut rt = Runtime::new(
        S {
            views: Cell::new(0),
            vis: Cell::new([0.0; 4]),
            unocc: Cell::new((0.0, 0.0)),
            resizes: Cell::new(false),
        },
        view,
        (390.0, 699.0),
        Env::default(),
    );
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);

    // Negative / NaN / Inf sanitize to 0.0; oversized rect clamps within window_size.
    rt.set_visible_viewport(Some([-10.0, 24.0, 999.0, 999.0]));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 2);
    assert_eq!(rt.state.vis.get(), [0.0, 24.0, 390.0, 675.0]);

    // Repeating an equivalent sanitized value is a no-op (no rebuild).
    rt.set_visible_viewport(Some([-0.0, 24.0, 999.0, 999.0]));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 2);

    rt.set_visible_viewport(Some([f32::NAN, f32::INFINITY, -5.0, f32::NEG_INFINITY]));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.vis.get(), [0.0, 0.0, 0.0, 0.0]);

    rt.set_unoccluded_viewport_size(Some((f32::NAN, -20.0)));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.unocc.get(), (0.0, 0.0));

    // Clearing overrides restores automatic derivation.
    rt.set_visible_viewport(None);
    rt.set_unoccluded_viewport_size(None);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.vis.get(), [0.0, 0.0, 390.0, 699.0]);
    assert_eq!(rt.state.unocc.get(), (390.0, 699.0));

    // Degenerate visual_viewport_y falls back safely to full viewport.
    rt.core_mut().set_visual_viewport_y(Some((500.0, 200.0)));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.vis.get(), [0.0, 0.0, 390.0, 699.0]);
}

#[test]
fn unread_view_skips_rebuilds_on_viewport_metric_changes() {
    struct S {
        views: Cell<u32>,
    }
    fn view(s: &S, _cx: &mut Cx<S>) -> El {
        s.views.set(s.views.get() + 1);
        el().size(10.0, 10.0)
    }
    let mut rt = Runtime::new(S { views: Cell::new(0) }, view, (390.0, 844.0), Env::default());
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);

    rt.set_visible_viewport(Some([0.0, 24.0, 390.0, 400.0]));
    rt.set_unoccluded_viewport_size(Some((390.0, 900.0)));
    rt.set_keyboard_resizes_viewport(true);
    rt.core_mut().set_visual_viewport_y(Some((24.0, 424.0)));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 1, "view that never read viewport metrics must not rebuild");
}

#[test]
fn memo_and_region_selectively_invalidate_and_replay_reads_across_unrelated_frames() {
    let _verify = crate::memo::verify::guard_region_verify(crate::memo::MemoVerifyMode::WARN);
    struct S {
        tick: u32,
        vis_builds: Cell<u32>,
        unocc_builds: Cell<u32>,
        mode_builds: Cell<u32>,
        static_builds: Cell<u32>,
        seen_vis: Cell<[f32; 4]>,
        seen_unocc: Cell<(f32, f32)>,
        seen_mode: Cell<bool>,
    }
    fn count_real_build(counter: &Cell<u32>) {
        if !crate::memo::is_verifying() {
            counter.set(counter.get() + 1);
        }
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        let vis_el = region("vis-region", || {
            count_real_build(&s.vis_builds);
            let r = cx.visible_viewport();
            if !crate::memo::is_verifying() {
                s.seen_vis.set(r);
            }
            col().child(el().key(format!("v-{}", r[3] as i32)).size(10.0, 10.0))
        });
        let unocc_el = memo("unocc-memo", 0u32, || {
            count_real_build(&s.unocc_builds);
            let u = cx.unoccluded_viewport_size();
            if !crate::memo::is_verifying() {
                s.seen_unocc.set(u);
            }
            col().child(el().key(format!("u-{}", u.1 as i32)).size(10.0, 10.0))
        });
        let mode_el = region("mode-region", || {
            count_real_build(&s.mode_builds);
            let m = cx.keyboard_resizes_viewport();
            if !crate::memo::is_verifying() {
                s.seen_mode.set(m);
            }
            col().child(el().key(if m { "resize" } else { "overlay" }).size(10.0, 10.0))
        });
        let static_el = region("static-region", || {
            count_real_build(&s.static_builds);
            col().child(el().key("static").size(10.0, 10.0))
        });
        col()
            .key(format!("root-{}", s.tick))
            .child(vis_el)
            .child(unocc_el)
            .child(mode_el)
            .child(static_el)
    }

    let warnings_before = crate::memo::region_warnings().len();
    let mut rt = Runtime::new(
        S {
            tick: 0,
            vis_builds: Cell::new(0),
            unocc_builds: Cell::new(0),
            mode_builds: Cell::new(0),
            static_builds: Cell::new(0),
            seen_vis: Cell::new([0.0; 4]),
            seen_unocc: Cell::new((0.0, 0.0)),
            seen_mode: Cell::new(false),
        },
        view,
        (390.0, 780.0),
        Env::default(),
    );
    rt.frame(0.0);
    assert_eq!((rt.state.vis_builds.get(), rt.state.unocc_builds.get(), rt.state.mode_builds.get(), rt.state.static_builds.get()), (1, 1, 1, 1));

    // Unrelated view rebuild reuses all four scopes AND replays their viewport reads.
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.vis_builds.get(), rt.state.unocc_builds.get(), rt.state.mode_builds.get(), rt.state.static_builds.get()), (1, 1, 1, 1));

    // Simulate resizes-content keyboard opening: window shrinks 780 -> 460 while unoccluded stays 780.
    // `vis-region` and `mode-region` rebuild; `unocc-memo` and `static-region` stay cached!
    rt.set_unoccluded_viewport_size(Some((390.0, 780.0)));
    rt.set_keyboard_resizes_viewport(true);
    rt.set_viewport((390.0, 460.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.seen_vis.get(), [0.0, 0.0, 390.0, 460.0]);
    assert_eq!(rt.state.seen_unocc.get(), (390.0, 780.0));
    assert!(rt.state.seen_mode.get());
    assert_eq!(rt.state.vis_builds.get(), 2, "vis-region must rebuild on visible viewport shrink");
    assert_eq!(rt.state.mode_builds.get(), 2, "mode-region must rebuild on keyboard_resizes flip");
    assert_eq!(rt.state.unocc_builds.get(), 1, "unocc-memo stays cached while pre-keyboard height is unchanged");
    assert_eq!(rt.state.static_builds.get(), 1, "unrelated static-region stays cached");

    // Changing only `visible_viewport` (e.g. Safari offsetTop pan) rebuilds only `vis-region`.
    rt.set_visible_viewport(Some([0.0, 24.0, 390.0, 400.0]));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.seen_vis.get(), [0.0, 24.0, 390.0, 400.0]);
    assert_eq!((rt.state.vis_builds.get(), rt.state.unocc_builds.get(), rt.state.mode_builds.get(), rt.state.static_builds.get()), (3, 1, 2, 1));

    // Orientation change updates `unoccluded_viewport_size` -> `unocc-memo` rebuilds.
    rt.set_visible_viewport(None);
    rt.set_unoccluded_viewport_size(None);
    rt.set_keyboard_resizes_viewport(false);
    rt.set_viewport((780.0, 390.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.seen_unocc.get(), (780.0, 390.0));
    assert_eq!(rt.state.unocc_builds.get(), 2);
    assert_eq!(rt.state.mode_builds.get(), 3);
    assert_eq!(rt.state.static_builds.get(), 1);

    let warnings_after = crate::memo::region_warnings();
    assert_eq!(
        warnings_after.len(),
        warnings_before,
        "viewport regions must never trigger stale-region warnings: {:?}",
        &warnings_after[warnings_before..]
    );
}

#[test]
fn retype_absorb_and_playground_stage_set_window_size_reset_metrics() {
    struct S {
        views: Cell<u32>,
        stage_vis: Cell<[f32; 4]>,
        stage_unocc: Cell<(f32, f32)>,
        stage_resizes: Cell<bool>,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        s.views.set(s.views.get() + 1);
        let mut stage = cx.retype::<()>();
        stage.set_window_size((200.0, 150.0));
        s.stage_vis.set(stage.visible_viewport());
        s.stage_unocc.set(stage.unoccluded_viewport_size());
        s.stage_resizes.set(stage.keyboard_resizes_viewport());
        cx.absorb(stage);
        el().size(10.0, 10.0)
    }
    let mut rt = Runtime::new(
        S {
            views: Cell::new(0),
            stage_vis: Cell::new([0.0; 4]),
            stage_unocc: Cell::new((0.0, 0.0)),
            stage_resizes: Cell::new(true),
        },
        view,
        (390.0, 460.0),
        Env::default(),
    );
    rt.set_unoccluded_viewport_size(Some((390.0, 844.0)));
    rt.set_keyboard_resizes_viewport(true);
    rt.frame(0.0);
    assert_eq!(rt.state.stage_vis.get(), [0.0, 0.0, 200.0, 150.0]);
    assert_eq!(rt.state.stage_unocc.get(), (200.0, 150.0));
    assert!(!rt.state.stage_resizes.get());

    // Read tracking absorbed from retyped child still rebuilds on host viewport change.
    rt.set_keyboard_resizes_viewport(false);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 2);
}

#[test]
fn keyboard_inset_read_latches_for_keyboard_inset_and_visible_viewport_only() {
    // 1. A view that reads only window_size and safe_area leaves keyboard_inset_read false.
    fn legacy_view(_: &(), cx: &mut Cx<()>) -> El {
        let _ = cx.window_size();
        let _ = cx.safe_area();
        el().size(10.0, 10.0)
    }
    let mut legacy = Runtime::new((), legacy_view, (390.0, 844.0), Env::default());
    assert!(!legacy.core().keyboard_inset_read());
    legacy.frame(0.0);
    assert!(!legacy.core().keyboard_inset_read());

    // 2. Reading cx.keyboard_inset() inside a memo latches true and survives memo reuse & relayout.
    fn kb_view(tick: &u32, cx: &mut Cx<u32>) -> El {
        let body = memo("kb-memo", 0u32, || {
            let _ = cx.keyboard_inset();
            el().key("inner").size(10.0, 10.0)
        });
        col().key(format!("root-{tick}")).child(body)
    }
    let mut kb_rt = Runtime::new(0u32, kb_view, (390.0, 844.0), Env::default());
    kb_rt.frame(0.0);
    assert!(kb_rt.core().keyboard_inset_read());
    kb_rt.update(|t, _| *t += 1);
    kb_rt.frame(1.0 / 60.0);
    assert!(kb_rt.core().keyboard_inset_read());
    kb_rt.set_viewport((400.0, 844.0), 1.0);
    kb_rt.frame(2.0 / 60.0);
    assert!(kb_rt.core().keyboard_inset_read());

    // 3. Reading cx.visible_viewport() latches true as well.
    fn vis_view(_: &(), cx: &mut Cx<()>) -> El {
        let _ = cx.visible_viewport();
        el().size(10.0, 10.0)
    }
    let mut vis_rt = Runtime::new((), vis_view, (390.0, 844.0), Env::default());
    vis_rt.frame(0.0);
    assert!(vis_rt.core().keyboard_inset_read());

    // 4. Reading cx.keyboard_inset() inside a retyped subview propagates via the shared cell.
    fn retype_view(_: &(), cx: &mut Cx<()>) -> El {
        let sub = cx.retype::<()>();
        let _ = sub.keyboard_inset();
        el().size(10.0, 10.0)
    }
    let mut retype_rt = Runtime::new((), retype_view, (390.0, 844.0), Env::default());
    retype_rt.frame(0.0);
    assert!(retype_rt.core().keyboard_inset_read());
}

#[test]
fn keyboard_inset_read_resets_per_commit_and_replays_through_memo_and_relayout() {
    #[derive(Clone, Copy)]
    enum Mode {
        None,
        Inset,
        Target,
        Visible,
        MemoInset,
        MemoTarget,
        MemoVisible,
    }
    struct S {
        mode: Mode,
        tick: u32,
        memo_builds: Cell<u32>,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        let child = match s.mode {
            Mode::None => el().key("idle").size(10.0, 10.0),
            Mode::Inset => {
                let _ = cx.keyboard_inset();
                el().key("inset").size(10.0, 10.0)
            }
            Mode::Target => {
                let _ = cx.keyboard_inset_target();
                el().key("target").size(10.0, 10.0)
            }
            Mode::Visible => {
                let _ = cx.visible_viewport();
                el().key("visible").size(10.0, 10.0)
            }
            Mode::MemoInset => memo("m-inset", 0u8, || {
                s.memo_builds.set(s.memo_builds.get() + 1);
                let _ = cx.keyboard_inset();
                el().key("mi").size(10.0, 10.0)
            }),
            Mode::MemoTarget => memo("m-target", 0u8, || {
                s.memo_builds.set(s.memo_builds.get() + 1);
                let _ = cx.keyboard_inset_target();
                el().key("mt").size(10.0, 10.0)
            }),
            Mode::MemoVisible => memo("m-visible", 0u8, || {
                s.memo_builds.set(s.memo_builds.get() + 1);
                let _ = cx.visible_viewport();
                el().key("mv").size(10.0, 10.0)
            }),
        };
        col().key(format!("r-{}", s.tick)).child(child)
    }

    let mut rt = Runtime::new(
        S { mode: Mode::None, tick: 0, memo_builds: Cell::new(0) },
        view,
        (390.0, 844.0),
        Env::default(),
    );
    rt.frame(0.0);
    assert!(!rt.core().keyboard_inset_read());
    assert!(!rt.core().app_handles_keyboard());

    // Direct reads latch for that commit, survive resize-only Relayout, and release when removed.
    rt.update(|s, _| {
        s.mode = Mode::Inset;
        s.tick += 1;
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.core().keyboard_inset_read());
    let rebuilds = rt.stats.rebuilds;
    rt.set_viewport((400.0, 844.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.rebuilds, rebuilds, "resize must take CommitKind::Relayout");
    assert!(rt.core().keyboard_inset_read(), "Relayout must preserve keyboard_inset_read");

    for mode in [Mode::None, Mode::Target, Mode::None, Mode::Visible, Mode::None] {
        rt.update(|s, _| {
            s.mode = mode;
            s.tick += 1;
        });
        rt.frame(1.0 / 60.0);
        let expect = !matches!(mode, Mode::None);
        assert_eq!(rt.core().keyboard_inset_read(), expect);
        assert_eq!(rt.core().app_handles_keyboard(), expect);
    }

    // Memo-wrapped reads replay across reused memos and release once the memo stops mounting.
    for mode in [Mode::MemoInset, Mode::MemoTarget, Mode::MemoVisible] {
        rt.state.memo_builds.set(0);
        rt.update(|s, _| {
            s.mode = mode;
            s.tick += 1;
        });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.memo_builds.get(), 1);
        assert!(rt.core().keyboard_inset_read());

        rt.update(|s, _| s.tick += 1);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.memo_builds.get(), 1, "memo must be reused on unrelated root rebuild");
        assert!(rt.core().keyboard_inset_read(), "reused memo must replay keyboard_inset_read");

        rt.update(|s, _| {
            s.mode = Mode::None;
            s.tick += 1;
        });
        rt.frame(1.0 / 60.0);
        assert!(!rt.core().keyboard_inset_read(), "unmounting memo must release keyboard_inset_read");
    }
}

#[test]
fn keyboard_inset_read_tracks_retained_regions_across_splices_and_unmount() {
    use crate::{RetainedRegion, text};

    struct S {
        region_a: RetainedRegion,
        region_b: RetainedRegion,
        mount_a: bool,
        a_read: bool,
        phase: u32,
        views: Cell<u32>,
    }

    let mut rt = Runtime::new(
        S {
            region_a: RetainedRegion::new(),
            region_b: RetainedRegion::new(),
            mount_a: true,
            a_read: false,
            phase: 0,
            views: Cell::new(0),
        },
        |s: &S, _cx: &mut Cx<S>| {
            s.views.set(s.views.get() + 1);
            let mut root = col().key("root").w_full().h_full();
            if s.mount_a {
                let panel_a = s
                    .region_a
                    .view("panel-a", |s: &S, cx: &mut Cx<S>| {
                        let body = if s.a_read {
                            memo("ret-a-kb", 0u8, || {
                                let _ = cx.keyboard_inset();
                                text("a-kb").key("a-lbl")
                            })
                        } else {
                            text(format!("a-p{}", s.phase)).key("a-lbl")
                        };
                        el().key("panel-a-body").w_full().h_full().child(body)
                    })
                    .size(160.0, 40.0);
                root = root.child(panel_a);
            }
            let panel_b = s
                .region_b
                .view("panel-b", |s: &S, _cx: &mut Cx<S>| {
                    el().key("panel-b-body")
                        .w_full()
                        .h_full()
                        .child(text(format!("b-p{}", s.phase)).key("b-lbl"))
                })
                .size(160.0, 40.0);
            root.child(panel_b)
        },
        (200.0, 120.0),
        Env::default(),
    );

    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);
    assert!(!rt.core().keyboard_inset_read());

    // Retained splice in region_a reading cx.keyboard_inset() inside a memo latches.
    rt.update_retained(|s, tx| {
        s.a_read = true;
        s.phase = 1;
        tx.instant();
        s.region_a.invalidate();
    });
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1, "must take CommitKind::Retained");
    assert_eq!(rt.retained_stats().splices, 1);
    assert!(rt.core().keyboard_inset_read());

    // Unrelated splice in region_b must NOT falsely unlatch region_a's read.
    rt.update_retained(|s, tx| {
        s.phase = 2;
        tx.instant();
        s.region_b.invalidate();
    });
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);
    assert_eq!(rt.retained_stats().splices, 2);
    assert!(rt.core().keyboard_inset_read(), "unrelated retained splice must keep latch");

    // Re-splicing region_a while its memo is reused preserves the latch.
    rt.update_retained(|s, tx| {
        s.phase = 3;
        tx.instant();
        s.region_a.invalidate();
    });
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);
    assert_eq!(rt.retained_stats().splices, 3);
    assert!(rt.core().keyboard_inset_read());

    // Removing the read in region_a releases cleanly on CommitKind::Retained.
    rt.update_retained(|s, tx| {
        s.a_read = false;
        s.phase = 4;
        tx.instant();
        s.region_a.invalidate();
    });
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);
    assert_eq!(rt.retained_stats().splices, 4);
    assert!(!rt.core().keyboard_inset_read());

    // Simultaneous splice of region_a (reading) and region_b (not reading) must not leak into region_b.
    rt.update_retained(|s, tx| {
        s.a_read = true;
        s.phase = 5;
        tx.instant();
        s.region_a.invalidate();
        s.region_b.invalidate();
    });
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);
    assert!(rt.core().keyboard_inset_read());

    rt.update_retained(|s, tx| {
        s.a_read = false;
        s.phase = 6;
        tx.instant();
        s.region_a.invalidate();
    });
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);
    assert!(
        !rt.core().keyboard_inset_read(),
        "sibling retained region must not inherit keyboard_inset_read during multi-region splice",
    );

    // Unmounting region_a while it reads releases on the outer rebuild.
    rt.update(|s, _| s.a_read = true);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().keyboard_inset_read());
    rt.update(|s, _| s.mount_a = false);
    rt.frame(1.0 / 60.0);
    assert!(!rt.core().keyboard_inset_read());
}

#[test]
fn keyboard_shift_policy_overrides_per_commit_and_resets_to_auto() {
    use crate::KeyboardShift;

    #[derive(Clone, Copy)]
    enum ReadKind {
        None,
        Inset,
        Target,
        Visible,
    }
    struct S {
        read: ReadKind,
        policy: Option<KeyboardShift>,
        seen_inset: Cell<f32>,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        if let Some(policy) = s.policy {
            cx.keyboard_shift(policy);
        }
        match s.read {
            ReadKind::None => {}
            ReadKind::Inset => s.seen_inset.set(cx.keyboard_inset()),
            ReadKind::Target => s.seen_inset.set(cx.keyboard_inset_target()),
            ReadKind::Visible => s.seen_inset.set(cx.visible_viewport()[3]),
        }
        el().size(10.0, 10.0)
    }

    let mut rt = Runtime::new(
        S { read: ReadKind::None, policy: None, seen_inset: Cell::new(0.0) },
        view,
        (390.0, 844.0),
        Env::default(),
    );
    rt.set_keyboard_inset(312.0);
    rt.frame(0.0);
    assert_eq!(KeyboardShift::default(), KeyboardShift::Auto);
    assert!(!rt.core().keyboard_inset_read());
    assert!(!rt.core().app_handles_keyboard());

    // KeyboardShift::Enabled keeps automatic web keyboardShift active even when reading any getter.
    for read in [ReadKind::Inset, ReadKind::Target, ReadKind::Visible] {
        rt.update(|s, _| {
            s.read = read;
            s.policy = Some(KeyboardShift::Enabled);
        });
        rt.frame(1.0 / 60.0);
        assert!(rt.core().keyboard_inset_read());
        assert!(!rt.core().app_handles_keyboard());
    }
    rt.update(|s, _| {
        s.read = ReadKind::Inset;
        s.policy = Some(KeyboardShift::Enabled);
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.seen_inset.get(), 312.0);

    // KeyboardShift::Disabled suppresses automatic shift without reading any getter.
    rt.update(|s, _| {
        s.read = ReadKind::None;
        s.policy = Some(KeyboardShift::Disabled);
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.core().keyboard_inset_read());
    assert!(rt.core().app_handles_keyboard());

    // Omitting Cx::keyboard_shift on the next commit resets back to Auto.
    rt.update(|s, _| {
        s.read = ReadKind::None;
        s.policy = None;
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.core().app_handles_keyboard());

    rt.update(|s, _| s.read = ReadKind::Inset);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().app_handles_keyboard());
}
