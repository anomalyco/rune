use std::cell::Cell;

use crate::{Cx, EdrHeadroom, El, Env, Runtime, col, el, memo, region};

#[test]
fn default_is_sdr_one() {
    let sdr = EdrHeadroom::default();
    assert_eq!(sdr, EdrHeadroom::SDR);
    assert_eq!(sdr.current, 1.0);
    assert_eq!(sdr.potential, 1.0);
    assert_eq!(sdr.reference, None);
    assert!(!sdr.is_hdr_active());
    assert!(!sdr.is_hdr_capable());

    let rt = Runtime::new((), |_: &(), _| el(), (200.0, 100.0), Env::default());
    assert_eq!(rt.edr_headroom(), EdrHeadroom::SDR);
}

#[test]
fn clamping_and_non_finite_sanitization() {
    // Sub-1.0, zero, negative, and non-finite inputs clamp cleanly to SDR 1.0.
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -4.0, -0.0, 0.0, 0.5, 0.999] {
        let h = EdrHeadroom::new(bad, bad, Some(bad));
        assert_eq!(h.current, 1.0, "bad current {bad:?}");
        assert_eq!(h.potential, 1.0, "bad potential {bad:?}");
        if bad.is_finite() && bad > 0.0 {
            assert_eq!(h.reference, Some(1.0), "positive sub-1 reference {bad:?}");
        } else {
            assert_eq!(h.reference, None, "non-positive/non-finite reference {bad:?}");
        }
    }

    // `potential` is always raised to at least `current`.
    let raised = EdrHeadroom::new(6.0, 2.0, Some(0.0));
    assert_eq!(raised.current, 6.0);
    assert_eq!(raised.potential, 6.0);
    assert_eq!(raised.reference, None, "AppKit 0.0 reference sentinel maps to None");
    assert!(raised.is_hdr_active());
    assert!(raised.is_hdr_capable());

    // Valid HDR idle panel: capable (> 1.0) without being active yet (current == 1.0).
    let idle_xdr = EdrHeadroom::new(1.0, 16.0, None);
    assert!(!idle_xdr.is_hdr_active());
    assert!(idle_xdr.is_hdr_capable());

    // Active reference preset preserved.
    let ref_mode = EdrHeadroom::new(10.0, 16.0, Some(10.0));
    assert_eq!(ref_mode.reference, Some(10.0));

    // Direct field mutation sanitized via `sanitized()`.
    let mut dirty = EdrHeadroom::SDR;
    dirty.current = 3.5;
    dirty.potential = 1.0;
    dirty.reference = Some(-1.0);
    assert_eq!(dirty.sanitized(), EdrHeadroom::new(3.5, 3.5, None));
}

#[test]
fn from_raw_apple_normalizes_idle_active_and_invalid_values() {
    // Matches probe P1 on M3 Max Liquid Retina XDR: current=1.0, potential=16.0, reference=0.0.
    let p1 = EdrHeadroom::from_raw_apple(1.0, Some(16.0), Some(0.0));
    assert_eq!(p1, EdrHeadroom::new(1.0, 16.0, None));

    // Pre-10.15 macOS or older iOS where potential/reference selectors are absent.
    let legacy = EdrHeadroom::from_raw_apple(2.5, None, None);
    assert_eq!(legacy, EdrHeadroom::new(2.5, 2.5, None));

    // Non-finite f64 inputs stay finite and >= 1.0.
    let non_finite = EdrHeadroom::from_raw_apple(f64::NAN, Some(f64::INFINITY), Some(f64::NEG_INFINITY));
    assert_eq!(non_finite, EdrHeadroom::SDR);

    // Active reference mode.
    let reference = EdrHeadroom::from_raw_apple(8.0, Some(16.0), Some(12.5));
    assert_eq!(reference, EdrHeadroom::new(8.0, 16.0, Some(12.5)));
}

#[test]
fn from_display_hdr_info_handles_apple_dxgi_and_unknown() {
    // Empty/default wgpu info reports unknown (`None`).
    assert_eq!(super::edr_headroom::from_display_hdr_info(&rune_gpu::DisplayHdrInfo::default()), None);

    // Apple relative headroom reported directly.
    let apple = rune_gpu::DisplayHdrInfo {
        headroom: Some(rune_gpu::DisplayHeadroom {
            current: Some(3.25),
            potential: Some(16.0),
            reference: Some(0.0),
        }),
        ..Default::default()
    };
    assert_eq!(
        super::edr_headroom::from_display_hdr_info(&apple),
        Some(EdrHeadroom::new(3.25, 16.0, None)),
    );

    // Windows DXGI HDR active: 1000 nits peak over 200 nits SDR white => 5.0x headroom.
    let dxgi_hdr = rune_gpu::DisplayHdrInfo {
        luminance: Some(rune_gpu::DisplayLuminance {
            max_nits: Some(1000.0),
            max_full_frame_nits: Some(600.0),
            min_nits: Some(0.01),
            sdr_white_nits: Some(200.0),
        }),
        coarse: Some(rune_gpu::DisplayCoarseRange {
            high_dynamic_range: Some(true),
            gamut: None,
        }),
        ..Default::default()
    };
    assert_eq!(
        super::edr_headroom::from_display_hdr_info(&dxgi_hdr),
        Some(EdrHeadroom::new(5.0, 5.0, None)),
    );

    // Windows DXGI SDR mode clamps to SDR 1.0.
    let dxgi_sdr = rune_gpu::DisplayHdrInfo {
        luminance: Some(rune_gpu::DisplayLuminance {
            max_nits: Some(1000.0),
            max_full_frame_nits: Some(600.0),
            min_nits: Some(0.01),
            sdr_white_nits: Some(200.0),
        }),
        coarse: Some(rune_gpu::DisplayCoarseRange {
            high_dynamic_range: Some(false),
            gamut: None,
        }),
        ..Default::default()
    };
    assert_eq!(super::edr_headroom::from_display_hdr_info(&dxgi_sdr), Some(EdrHeadroom::SDR));

    // Malformed zero SDR white level returns None (no divide-by-zero / infinity).
    let dxgi_bad = rune_gpu::DisplayHdrInfo {
        luminance: Some(rune_gpu::DisplayLuminance {
            max_nits: Some(1000.0),
            sdr_white_nits: Some(0.0),
            ..Default::default()
        }),
        coarse: Some(rune_gpu::DisplayCoarseRange {
            high_dynamic_range: Some(true),
            gamut: None,
        }),
        ..Default::default()
    };
    assert_eq!(super::edr_headroom::from_display_hdr_info(&dxgi_bad), None);
}

#[test]
fn headless_setter_skips_rebuild_when_view_never_reads_headroom() {
    struct S {
        views: Cell<u32>,
    }
    fn view(s: &S, _cx: &mut Cx<S>) -> El {
        s.views.set(s.views.get() + 1);
        el().key("plain").size(10.0, 10.0)
    }

    let mut rt = Runtime::new(S { views: Cell::new(0) }, view, (200.0, 100.0), Env::default());
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);
    assert_eq!(rt.edr_headroom(), EdrHeadroom::SDR);

    rt.set_edr_headroom(EdrHeadroom::new(4.0, 16.0, None));
    assert_eq!(rt.edr_headroom(), EdrHeadroom::new(4.0, 16.0, None));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 1, "view that never read cx.edr_headroom() must not rebuild");

    // Non-finite setter input sanitizes to SDR without breaking equality tracking.
    rt.set_edr_headroom(EdrHeadroom::from_raw(f32::NAN, -2.0, Some(0.0)));
    assert_eq!(rt.edr_headroom(), EdrHeadroom::SDR);
}

#[test]
fn memo_and_region_selectively_invalidate_and_replay_reads() {
    struct S {
        tick: u32,
        views: Cell<u32>,
        region_builds: Cell<u32>,
        memo_builds: Cell<u32>,
        static_builds: Cell<u32>,
        seen_region: Cell<EdrHeadroom>,
        seen_memo: Cell<EdrHeadroom>,
    }

    fn count_real_build(counter: &Cell<u32>) {
        if !crate::memo::is_verifying() {
            counter.set(counter.get() + 1);
        }
    }

    fn view(s: &S, cx: &mut Cx<S>) -> El {
        s.views.set(s.views.get() + 1);
        let hdr_region = region("edr-region", || {
            count_real_build(&s.region_builds);
            let h = cx.edr_headroom();
            s.seen_region.set(h);
            col().child(el().key(format!("r-{}", (h.current * 10.0) as u32)).size(10.0, 10.0))
        });
        let hdr_memo = memo("edr-memo", 0u32, || {
            count_real_build(&s.memo_builds);
            let h = cx.edr_headroom();
            s.seen_memo.set(h);
            col().child(el().key(format!("m-{}", (h.potential * 10.0) as u32)).size(10.0, 10.0))
        });
        let static_region = region("edr-static", || {
            count_real_build(&s.static_builds);
            col().child(el().key("static-inner").size(10.0, 10.0))
        });
        col()
            .key(format!("root-{}", s.tick))
            .child(hdr_region)
            .child(hdr_memo)
            .child(static_region)
    }

    let warnings_before = crate::memo::region_warnings().len();
    let mut rt = Runtime::new(
        S {
            tick: 0,
            views: Cell::new(0),
            region_builds: Cell::new(0),
            memo_builds: Cell::new(0),
            static_builds: Cell::new(0),
            seen_region: Cell::new(EdrHeadroom::SDR),
            seen_memo: Cell::new(EdrHeadroom::SDR),
        },
        view,
        (200.0, 100.0),
        Env::default(),
    );

    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);
    assert_eq!(rt.state.region_builds.get(), 1);
    assert_eq!(rt.state.memo_builds.get(), 1);
    assert_eq!(rt.state.static_builds.get(), 1);
    assert_eq!(rt.state.seen_region.get(), EdrHeadroom::SDR);

    // Same headroom is a no-op.
    rt.set_edr_headroom(EdrHeadroom::SDR);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 1);

    // Unrelated root rebuild reuses all three memos/regions AND replays the EDR read flag!
    rt.update(|s, _| s.tick = 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 2);
    assert_eq!(rt.state.region_builds.get(), 1, "edr-region reused across unrelated state change");
    assert_eq!(rt.state.memo_builds.get(), 1, "edr-memo reused across unrelated state change");
    assert_eq!(rt.state.static_builds.get(), 1);

    // Now changing headroom MUST still invalidate the view (via replayed read!) and rebuild ONLY
    // the memo & region that read `cx.edr_headroom()`, leaving `edr-static` cached!
    let ramped = EdrHeadroom::new(4.5, 16.0, None);
    rt.set_edr_headroom(ramped);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 3);
    assert_eq!(rt.state.region_builds.get(), 2);
    assert_eq!(rt.state.memo_builds.get(), 2);
    assert_eq!(rt.state.static_builds.get(), 1, "unrelated region must stay cached");
    assert_eq!(rt.state.seen_region.get(), ramped);
    assert_eq!(rt.state.seen_memo.get(), ramped);
    assert!(rt.find("r-45").is_some());
    assert!(rt.find("m-160").is_some());
    assert_eq!(rt.core().commit.memo_counts(), (4, 5), "expected 3 misses on frame 1, 3 hits on unrelated rebuild, 2 misses + 1 hit on headroom change");
    assert_eq!(crate::memo::region_warnings().len(), warnings_before, "edr_headroom read must not warn in region");
}

#[test]
fn reused_memo_replays_edr_headroom_read_without_debug_verification() {
    struct S {
        tick: u32,
        views: Cell<u32>,
        memo_builds: Cell<u32>,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        s.views.set(s.views.get() + 1);
        // `memo` never runs a debug verification re-build on reuse, so this strictly exercises
        // `Replayed::edr_headroom` in both debug and release builds.
        let inner = memo("only-memo-edr", 0u32, || {
            s.memo_builds.set(s.memo_builds.get() + 1);
            let h = cx.edr_headroom();
            col().child(el().key(format!("hdr-{}", (h.current * 10.0) as u32)).size(10.0, 10.0))
        });
        col().key(format!("t-{}", s.tick)).child(inner)
    }

    let mut rt = Runtime::new(
        S { tick: 0, views: Cell::new(0), memo_builds: Cell::new(0) },
        view,
        (200.0, 100.0),
        Env::default(),
    );
    rt.frame(0.0);
    assert_eq!((rt.state.views.get(), rt.state.memo_builds.get()), (1, 1));

    // Unrelated rebuild reuses `only-memo-edr` without invoking its closure.
    rt.update(|s, _| s.tick = 1);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.views.get(), rt.state.memo_builds.get()), (2, 1));

    // Headroom change must still dirty the view via `Replayed::edr_headroom`.
    rt.set_edr_headroom(EdrHeadroom::new(3.0, 16.0, None));
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.views.get(), rt.state.memo_builds.get()), (3, 2));
    assert!(rt.find("hdr-30").is_some());
}

#[test]
fn setting_headroom_before_first_frame_is_visible_on_frame_one() {
    fn view(_: &(), cx: &mut Cx<()>) -> El {
        let h = cx.edr_headroom();
        el().key(if h.current == 8.0 && h.potential == 16.0 { "xdr" } else { "other" })
            .size(10.0, 10.0)
    }

    let mut rt = Runtime::new((), view, (200.0, 100.0), Env::default());
    rt.set_edr_headroom(EdrHeadroom::new(8.0, 16.0, Some(10.0)));
    rt.frame(0.0);
    assert!(rt.find("xdr").is_some());
    assert_eq!(rt.edr_headroom().reference, Some(10.0));
}
