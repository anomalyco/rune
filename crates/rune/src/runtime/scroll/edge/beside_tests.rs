#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use super::*;
use crate::{Direction, ScrollFade, col, el, row};

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const YELLOW: Color = Color { r: 1.0, g: 1.0, b: 0.0, a: 1.0 };
const GREEN: Color = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };
const CYAN: Color = Color { r: 0.0, g: 1.0, b: 1.0, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };

fn is_rgb(i: &Instance, r: bool, g: bool, b: bool) -> bool {
    let a = i.fill[3];
    if a <= 0.0 {
        return false;
    }
    (i.fill[0] / a > 0.9) == r && (i.fill[1] / a > 0.9) == g && (i.fill[2] / a > 0.9) == b
}

fn horizontal_frozen_view(lead_cols: usize, trail_cols: usize, fade: ScrollFade, dir: Option<Direction>) -> El {
    let cell_w = if lead_cols > 1 || trail_cols > 1 { 50.0 } else { 60.0 };
    let mid_count = 8usize;
    let total_w = (lead_cols + mid_count + trail_cols) as f32 * cell_w;
    let mut band = row().key("band").w(total_w).h(40.0);
    for idx in 0..lead_cols {
        let color = if idx == 0 { RED } else { YELLOW };
        band = band.child(
            el().key(format!("l{idx}"))
                .w(cell_w)
                .h(40.0)
                .fill(color)
                .sticky_left(idx as f32 * cell_w),
        );
    }
    for idx in 0..mid_count {
        band = band.child(el().key(format!("m{idx}")).w(cell_w).h(40.0).fill(GREEN));
    }
    for rev in (0..trail_cols).rev() {
        let color = if rev == 0 { BLUE } else { CYAN };
        band = band.child(
            el().key(format!("r{rev}"))
                .w(cell_w)
                .h(40.0)
                .fill(color)
                .sticky_right(rev as f32 * cell_w),
        );
    }
    let mut vp = col()
        .key("scroll")
        .size(300.0, 120.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .scroll_x()
        .scroll_fade(fade)
        .child(band);
    if let Some(d) = dir {
        vp = vp.dir(d);
    }
    vp
}

#[test]
fn fade_beside_sticky_single_and_multi_column_scroll_sweep() {
    for (lead_cols, trail_cols, lead_inner, trail_inner) in [
        (1usize, 1usize, 60.0_f32, 240.0_f32),
        (2, 2, 100.0, 200.0),
    ] {
        for scale in [1.0_f32, 2.0] {
            let fade = ScrollFade::strength(24.0).below_sticky();
            let mut rt = Runtime::new(
                (lead_cols, trail_cols, fade),
                |&(l, t, f), _| horizontal_frozen_view(l, t, f, None),
                (300.0, 120.0),
                Env::new(true, scale),
            );
            rt.frame(0.0);

            // scroll_x = 0: leading group unstuck (no left band/fade), trailing group stuck.
            let mids: Vec<&Instance> = rt.core().instances.iter().filter(|i| is_rgb(i, false, true, false)).collect();
            assert!(!mids.is_empty(), "scale {scale} cols=({lead_cols},{trail_cols}): visible middle cells at x=0");
            for m in &mids {
                let f = crate::render::unpack_fade(m.fade).0;
                assert!(m.clip[0].abs() <= 0.5, "x=0 left clip stays viewport 0: {:?}", m.clip);
                assert!((m.clip[2] - trail_inner * scale).abs() <= 0.5, "x=0 right clip insets to trailing group: {:?}", m.clip);
                assert_eq!(f[0], 0.0, "x=0 left fade stays 0: {f:?}");
                assert!(f[2] > 0.0, "x=0 right fade active beside trailing group: {f:?}");
            }
            let r0 = rt.core().instances.iter().find(|i| is_rgb(i, false, false, true)).expect("r0 at x=0");
            assert!((r0.clip[2] - 300.0 * scale).abs() <= 0.5, "r0 keeps viewport right clip: {:?}", r0.clip);
            assert_eq!(crate::render::unpack_fade(r0.fade).0[2], 0.0, "r0 stays unfaded on right");

            // scroll_x = 150 (mid): both leading & trailing groups stuck; scrolled siblings clip & fade on both sides.
            rt.update(|_, tx| tx.scroll_to_instant("scroll", 150.0, 0.0));
            rt.frame(0.0);
            let mids: Vec<&Instance> = rt.core().instances.iter().filter(|i| is_rgb(i, false, true, false)).collect();
            assert!(!mids.is_empty(), "scale {scale} cols=({lead_cols},{trail_cols}): visible middle cells at mid");
            for m in &mids {
                let f = crate::render::unpack_fade(m.fade).0;
                assert!((m.clip[0] - lead_inner * scale).abs() <= 0.5, "mid left clip at lead inner: {:?}", m.clip);
                assert!((m.clip[2] - trail_inner * scale).abs() <= 0.5, "mid right clip at trail inner: {:?}", m.clip);
                assert!(f[0] > 0.0 && f[2] > 0.0, "mid fades both sides: {f:?}");
            }
            for (label, pred) in [
                ("l0", (true, false, false)),
                ("r0", (false, false, true)),
            ] {
                let inst = rt.core().instances.iter().find(|i| is_rgb(i, pred.0, pred.1, pred.2)).unwrap();
                let f = crate::render::unpack_fade(inst.fade).0;
                assert!(inst.clip[0].abs() <= 0.5 && (inst.clip[2] - 300.0 * scale).abs() <= 0.5, "{label} keeps outer clips: {:?}", inst.clip);
                assert_eq!((f[0], f[2]), (0.0, 0.0), "{label} stays unfaded horizontally: {f:?}");
            }
            if lead_cols == 2 {
                let l1 = rt.core().instances.iter().find(|i| is_rgb(i, true, true, false)).expect("l1 at mid");
                let r1 = rt.core().instances.iter().find(|i| is_rgb(i, false, true, true)).expect("r1 at mid");
                assert!(l1.clip[0].abs() <= 0.5 && (l1.clip[2] - 300.0 * scale).abs() <= 0.5, "l1 unclipped by l0/r1: {:?}", l1.clip);
                assert!(r1.clip[0].abs() <= 0.5 && (r1.clip[2] - 300.0 * scale).abs() <= 0.5, "r1 unclipped by r0/l1: {:?}", r1.clip);
                assert_eq!((crate::render::unpack_fade(l1.fade).0[0], crate::render::unpack_fade(l1.fade).0[2]), (0.0, 0.0));
                assert_eq!((crate::render::unpack_fade(r1.fade).0[0], crate::render::unpack_fade(r1.fade).0[2]), (0.0, 0.0));
            }

            // scroll_x = 300 (max_x): leading group stuck, trailing group unstuck (no right band/fade).
            rt.update(|_, tx| tx.scroll_to_instant("scroll", 300.0, 0.0));
            rt.frame(0.0);
            let mids: Vec<&Instance> = rt.core().instances.iter().filter(|i| is_rgb(i, false, true, false)).collect();
            assert!(!mids.is_empty(), "visible middle cells at max_x");
            for m in &mids {
                let f = crate::render::unpack_fade(m.fade).0;
                assert!((m.clip[0] - lead_inner * scale).abs() <= 0.5, "max_x left clip at lead inner: {:?}", m.clip);
                assert!((m.clip[2] - 300.0 * scale).abs() <= 0.5, "max_x right clip stays viewport right: {:?}", m.clip);
                assert!(f[0] > 0.0, "max_x left fade active: {f:?}");
                assert_eq!(f[2], 0.0, "max_x right fade stays 0: {f:?}");
            }
        }
    }
}

#[test]
fn fade_beside_sticky_rtl_mirrors_leading_and_trailing_bands() {
    let fade = ScrollFade::strength(24.0).below_sticky();
    let mut rt = Runtime::new(
        fade,
        |&f, _| horizontal_frozen_view(1, 1, f, Some(Direction::Rtl)),
        (300.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // RTL start (offset = 0): sticky_left rests at physical right (unstuck); sticky_right sticks at physical left (0..60).
    let mids0: Vec<&Instance> = rt.core().instances.iter().filter(|i| is_rgb(i, false, true, false)).collect();
    assert!(!mids0.is_empty());
    for m in &mids0 {
        let f = crate::render::unpack_fade(m.fade).0;
        assert!((m.clip[0] - 60.0).abs() <= 0.5, "RTL x=0 physical left clips at trail right 60: {:?}", m.clip);
        assert!((m.clip[2] - 300.0).abs() <= 0.5, "RTL x=0 physical right stays 300: {:?}", m.clip);
        assert!(f[0] > 0.0 && f[2] == 0.0, "RTL x=0 fades physical left only: {f:?}");
    }

    // RTL mid (offset = 150): both mirrored groups stuck.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 150.0, 0.0));
    rt.frame(0.0);
    for m in rt.core().instances.iter().filter(|i| is_rgb(i, false, true, false)) {
        let f = crate::render::unpack_fade(m.fade).0;
        assert!((m.clip[0] - 60.0).abs() <= 0.5 && (m.clip[2] - 240.0).abs() <= 0.5, "RTL mid clips [60, 240]: {:?}", m.clip);
        assert!(f[0] > 0.0 && f[2] > 0.0, "RTL mid fades both sides: {f:?}");
    }
    let lead = rt.core().instances.iter().find(|i| is_rgb(i, true, false, false)).expect("RTL lead");
    let trail = rt.core().instances.iter().find(|i| is_rgb(i, false, false, true)).expect("RTL trail");
    assert_eq!((crate::render::unpack_fade(lead.fade).0[0], crate::render::unpack_fade(lead.fade).0[2]), (0.0, 0.0));
    assert_eq!((crate::render::unpack_fade(trail.fade).0[0], crate::render::unpack_fade(trail.fade).0[2]), (0.0, 0.0));

    // RTL end (offset = 300): sticky_left stuck at physical right (240..300); sticky_right rests at physical left.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 300.0, 0.0));
    rt.frame(0.0);
    for m in rt.core().instances.iter().filter(|i| is_rgb(i, false, true, false)) {
        let f = crate::render::unpack_fade(m.fade).0;
        assert!(m.clip[0].abs() <= 0.5 && (m.clip[2] - 240.0).abs() <= 0.5, "RTL max_x clips [0, 240]: {:?}", m.clip);
        assert!(f[0] == 0.0 && f[2] > 0.0, "RTL max_x fades physical right only: {f:?}");
    }
}

#[test]
fn fade_beside_sticky_translucent_cells_clip_siblings_without_bleed() {
    fn translucent_view(_: &(), _: &mut Cx<()>) -> El {
        let mut band = row()
            .key("band")
            .w(640.0)
            .h(40.0)
            .child(el().key("l0").w(80.0).h(40.0).fill(Color { r: 1.0, g: 0.0, b: 0.0, a: 0.4 }).sticky_left(0.0));
        for idx in 0..8 {
            band = band.child(el().key(format!("m{idx}")).w(60.0).h(40.0).fill(GREEN));
        }
        band = band.child(el().key("r0").w(80.0).h(40.0).fill(Color { r: 0.0, g: 0.0, b: 1.0, a: 0.4 }).sticky_right(0.0));
        col()
            .key("scroll")
            .size(300.0, 60.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .scroll_x()
            .scroll_fade(ScrollFade::strength(24.0).below_sticky())
            .child(band)
    }

    for scale in [1.0_f32, 2.0] {
        let mut rt = Runtime::new((), translucent_view, (300.0, 60.0), Env::new(true, scale));
        rt.frame(0.0);
        // scroll_x = 110 places m1 at 30..90 (straddling 80) and m4 at 210..270 (straddling 220).
        rt.update(|_, tx| tx.scroll_to_instant("scroll", 110.0, 0.0));
        rt.frame(0.0);

        let mids: Vec<&Instance> = rt.core().instances.iter().filter(|i| is_rgb(i, false, true, false)).collect();
        assert!(!mids.is_empty());
        for m in &mids {
            assert_eq!(m.clip[0], 80.0 * scale, "scale {scale}: sibling left clip must match translucent l0 right edge");
            assert_eq!(m.clip[2], 220.0 * scale, "scale {scale}: sibling right clip must match translucent r0 left edge");
            let vis_l = m.rect[0].max(m.clip[0]);
            let vis_r = (m.rect[0] + m.rect[2]).min(m.clip[2]);
            assert!(vis_l >= 80.0 * scale && vis_r <= 220.0 * scale, "scale {scale}: zero bleed behind translucent sticky cells");
        }
        let l0 = rt.core().instances.iter().find(|i| is_rgb(i, true, false, false)).expect("translucent l0");
        let r0 = rt.core().instances.iter().find(|i| is_rgb(i, false, false, true)).expect("translucent r0");
        assert_eq!(l0.clip[0], 0.0);
        assert_eq!(r0.clip[2], 300.0 * scale);
        assert_eq!((crate::render::unpack_fade(l0.fade).0[0], crate::render::unpack_fade(l0.fade).0[2]), (0.0, 0.0));
        assert_eq!((crate::render::unpack_fade(r0.fade).0[0], crate::render::unpack_fade(r0.fade).0[2]), (0.0, 0.0));
    }
}

#[test]
fn fade_beside_sticky_end_only_and_paint_keep_parity() {
    // 1. `end_only()` suppresses the left band while keeping the right band beside stuck `r0`.
    let end_only = ScrollFade::strength(24.0).end_only().below_sticky();
    let mut ert = Runtime::new(
        end_only,
        |&f, _| horizontal_frozen_view(1, 1, f, None),
        (300.0, 120.0),
        Env::new(true, 1.0),
    );
    ert.frame(0.0);
    ert.update(|_, tx| tx.scroll_to_instant("scroll", 150.0, 0.0));
    ert.frame(0.0);
    for m in ert.core().instances.iter().filter(|i| is_rgb(i, false, true, false)) {
        let f = crate::render::unpack_fade(m.fade).0;
        assert!(m.clip[0].abs() <= 0.5 && f[0] == 0.0, "end_only suppresses left clip/fade: clip={:?} fade={f:?}", m.clip);
        assert!((m.clip[2] - 240.0).abs() <= 0.5 && f[2] > 0.0, "end_only keeps right band beside r0: clip={:?} fade={f:?}", m.clip);
    }

    // 2. `PaintKeep` incremental scroll parity matches full paint bit-for-bit at 1x and 2x.
    for scale in [1.0_f32, 2.0] {
        let fade = ScrollFade::strength(24.0).below_sticky();
        let mut rt_copy = Runtime::new(
            fade,
            |&f, _| horizontal_frozen_view(2, 2, f, None),
            (300.0, 120.0),
            Env::new(true, scale),
        );
        let mut rt_fresh = Runtime::new(
            fade,
            |&f, _| horizontal_frozen_view(2, 2, f, None),
            (300.0, 120.0),
            Env::new(true, scale),
        );
        rt_copy.core_mut().paint.keep_mut().force_copy = true;
        rt_copy.frame(0.0);
        rt_fresh.core_mut().paint.keep_mut().off_once = true;
        rt_fresh.frame(0.0);

        for (step, sx) in [0.0_f32, 5.0, 12.0, 24.0, 80.0, 150.0, 285.0, 295.0, 300.0, 150.0, 0.0]
            .into_iter()
            .enumerate()
        {
            rt_copy.update(move |_, tx| tx.scroll_to_instant("scroll", sx, 0.0));
            rt_fresh.update(move |_, tx| tx.scroll_to_instant("scroll", sx, 0.0));
            rt_copy.frame(1.0 / 60.0);
            rt_fresh.core_mut().paint.keep_mut().off_once = true;
            rt_fresh.frame(1.0 / 60.0);

            let a = bytemuck::cast_slice::<Instance, u8>(&rt_copy.core().instances);
            let b = bytemuck::cast_slice::<Instance, u8>(&rt_fresh.core().instances);
            assert_eq!(a, b, "scale={scale} step={step} sx={sx}: PaintKeep instances differ from full paint");
        }
    }
}

#[test]
fn fade_beside_sticky_scaled_paint_and_progressive_blur_parity() {
    // 1. Isolated scaled paint (`paint_at_scale(2.0)` on a 1x window) applies identical horizontal
    //    `StickyBand` insets and fades to scrolled siblings and restores outer clips on frozen cells.
    let fade = ScrollFade::strength(24.0).below_sticky();
    let mut rt_1x = Runtime::new(
        fade,
        |&f, _| horizontal_frozen_view(2, 2, f, None),
        (300.0, 120.0),
        Env::new(true, 1.0),
    );
    let mut rt_2x = Runtime::new(
        fade,
        |&f, _| horizontal_frozen_view(2, 2, f, None),
        (300.0, 120.0),
        Env::new(true, 2.0),
    );
    rt_1x.frame(0.0);
    rt_2x.frame(0.0);
    rt_1x.update(|_, tx| tx.scroll_to_instant("scroll", 150.0, 0.0));
    rt_2x.update(|_, tx| tx.scroll_to_instant("scroll", 150.0, 0.0));
    rt_1x.frame(0.0);
    rt_2x.frame(0.0);

    let scaled = rt_1x.paint_at_scale(2.0).expect("paint_at_scale(2.0) succeeds");
    let mids: Vec<&Instance> = scaled.instances.iter().filter(|i| is_rgb(i, false, true, false)).collect();
    assert!(!mids.is_empty(), "scaled walk emits visible middle cells");
    for m in &mids {
        let f = crate::render::unpack_fade(m.fade).0;
        assert!((m.clip[0] - 200.0).abs() <= 0.5, "scaled mid left clip at 2x lead inner 200: {:?}", m.clip);
        assert!((m.clip[2] - 400.0).abs() <= 0.5, "scaled mid right clip at 2x trail inner 400: {:?}", m.clip);
        assert!(f[0] > 0.0 && f[2] > 0.0, "scaled mid fades both sides: {f:?}");
    }
    let a = bytemuck::cast_slice::<Instance, u8>(&scaled.instances);
    let b = bytemuck::cast_slice::<Instance, u8>(&rt_2x.core().instances);
    assert_eq!(a, b, "paint_at_scale(2.0) must match native 2.0x live paint bit-for-bit");

    // 2. Progressive blur (`ScrollFade::blur`) with `below_sticky` preserves horizontal blur on
    //    edges without frozen columns while relocating side fades beside frozen groups.
    let blur_fade = ScrollFade::strength(24.0).blur(4.0).below_sticky();

    // 2a. Zero frozen columns: both horizontal edges keep progressive blur.
    let mut nrt = Runtime::new(
        blur_fade,
        |&f, _| horizontal_frozen_view(0, 0, f, None),
        (300.0, 120.0),
        Env::new(true, 1.0),
    );
    nrt.frame(0.0);
    nrt.update(|_, tx| tx.scroll_to_instant("scroll", 90.0, 0.0));
    nrt.frame(0.0);
    assert_eq!(nrt.core().layer_scroll_fade_blurs().len(), 1, "unfrozen below_sticky viewport allocates horizontal blur");
    let unfrozen_draw = &nrt.core().layer_scroll_fade_blurs()[0];
    assert!(
        unfrozen_draw.edges[0].sigma_edge_px > 0.0 && unfrozen_draw.edges[2].sigma_edge_px > 0.0,
        "unfrozen below_sticky viewport preserves both horizontal blur edges: {:?}",
        unfrozen_draw.edges,
    );

    // 2b. Leading frozen column only: left defers blur for the sticky band, right keeps blur.
    let mut lrt = Runtime::new(
        blur_fade,
        |&f, _| horizontal_frozen_view(1, 0, f, None),
        (300.0, 120.0),
        Env::new(true, 1.0),
    );
    lrt.frame(0.0);
    lrt.update(|_, tx| tx.scroll_to_instant("scroll", 120.0, 0.0));
    lrt.frame(0.0);
    assert_eq!(lrt.core().layer_scroll_fade_blurs().len(), 1, "unfrozen trailing edge keeps blur strip");
    let lead_only_draw = &lrt.core().layer_scroll_fade_blurs()[0];
    assert_eq!(lead_only_draw.edges[0].sigma_edge_px, 0.0, "frozen left edge defers blur");
    assert!(lead_only_draw.edges[2].sigma_edge_px > 0.0, "unfrozen right edge keeps blur");
    for m in lrt.core().instances.iter().filter(|i| is_rgb(i, false, true, false)) {
        let f = crate::render::unpack_fade(m.fade).0;
        assert!((m.clip[0] - 60.0).abs() <= 0.5, "lead-only blur left clip insets to 60: {:?}", m.clip);
        assert!(f[0] > 0.0, "lead-only blur relocates left alpha fade beside l0: {f:?}");
    }

    // 2c. Both leading & trailing frozen columns: both side fades relocate beside frozen groups.
    let mut brt = Runtime::new(
        blur_fade,
        |&f, _| horizontal_frozen_view(1, 1, f, None),
        (300.0, 120.0),
        Env::new(true, 1.0),
    );
    brt.frame(0.0);
    brt.update(|_, tx| tx.scroll_to_instant("scroll", 150.0, 0.0));
    brt.frame(0.0);
    assert!(brt.core().layer_scroll_fade_blurs().is_empty(), "both frozen horizontal edges defer blur");
    let bmids: Vec<&Instance> = brt.core().instances.iter().filter(|i| is_rgb(i, false, true, false)).collect();
    assert!(!bmids.is_empty(), "blur+below_sticky emits visible middle cells");
    for m in &bmids {
        let f = crate::render::unpack_fade(m.fade).0;
        assert!((m.clip[0] - 60.0).abs() <= 0.5, "blur+below_sticky left clip insets to 60: {:?}", m.clip);
        assert!((m.clip[2] - 240.0).abs() <= 0.5, "blur+below_sticky right clip insets to 240: {:?}", m.clip);
        assert!(f[0] > 0.0 && f[2] > 0.0, "blur+below_sticky keeps alpha fades beside frozen columns: {f:?}");
    }
}

#[test]
fn soft_fade_isolation_stays_scoped_to_below_sticky_x_subtree() {
    fn scroller(key: &'static str, fade: ScrollFade, sticky_x: bool) -> El {
        let sticky_child = if sticky_x {
            el().key("sticky").size(60.0, 40.0).fill(RED).sticky_left(0.0)
        } else {
            el().key("sticky").size(60.0, 40.0).fill(RED).sticky_top(0.0)
        };
        let band = row()
            .key("band")
            .size(600.0, 40.0)
            .fill(BLUE)
            .child(sticky_child)
            .child(el().key("mid").size(540.0, 40.0).fill(GREEN));
        col().key(key).size(300.0, 100.0).scroll_xy().scroll_fade(fade).child(band)
    }

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let below = ScrollFade::strength(24.0).below_sticky();
        let plain = ScrollFade::strength(24.0);
        // Wrapper inside `nested_outer` holds a nested horizontal scroller with a `sticky_left`
        // descendant; that sticky node belongs to `nested_inner`, not `nested_outer`.
        let nested_outer = col()
            .key("nested_outer")
            .size(300.0, 100.0)
            .scroll_xy()
            .scroll_fade(below)
            .child(
                row().key("wrap").size(600.0, 40.0).fill(BLUE).child(
                    row()
                        .key("nested_inner")
                        .size(300.0, 40.0)
                        .scroll_x()
                        .child(el().key("inner_sticky").size(60.0, 40.0).fill(RED).sticky_left(0.0))
                        .child(el().key("inner_mid").size(540.0, 40.0).fill(GREEN)),
                ),
            );
        col()
            .size(300.0, 420.0)
            .child(scroller("active", below, true))
            .child(scroller("plain", plain, true))
            .child(scroller("vert_sticky", below, false))
            .child(nested_outer)
    }

    let mut rt = Runtime::new((), view, (300.0, 420.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| {
        for key in ["active", "plain", "vert_sticky", "nested_outer"] {
            tx.scroll_to_instant(key, 120.0, 0.0);
        }
    });
    rt.frame(0.0);

    let active_mids: Vec<&Instance> = rt
        .core()
        .instances
        .iter()
        .filter(|i| i.kind() == Some(crate::render::Kind::Rect) && is_rgb(i, false, true, false) && i.rect[1] < 50.0)
        .collect();
    assert!(!active_mids.is_empty(), "active below_sticky scroller emits visible middle cell");
    for m in &active_mids {
        assert!((m.clip[0] - 60.0).abs() <= 0.5, "active middle cell clips at sticky_left edge 60: {:?}", m.clip);
        assert!(crate::render::unpack_fade(m.fade).0[0] > 0.0, "active middle cell keeps left fade");
    }

    let layer_ys: Vec<f32> = rt
        .core()
        .instances
        .iter()
        .filter(|i| i.kind() == Some(crate::render::Kind::Layer))
        .map(|i| i.rect[1])
        .collect();
    assert!(
        !layer_ys.iter().any(|&y| y < 50.0),
        "active below_sticky sticky_left row defers soft_fade_isolate: {layer_ys:?}",
    );
    for (label, expected_y) in [
        ("non-below_sticky sibling scroller", 100.0_f32),
        ("below_sticky sibling with only sticky_top", 200.0_f32),
        ("outer wrapper of nested horizontal scroller", 300.0_f32),
    ] {
        assert!(
            layer_ys.iter().any(|&y| (y - expected_y).abs() <= 0.5),
            "{label} must retain soft_fade_isolate at y={expected_y}: {layer_ys:?}",
        );
    }
    assert_eq!(layer_ys.len(), 3, "unexpected soft_fade_isolate layer count: {layer_ys:?}");
}

#[test]
fn soft_fade_isolation_stays_scoped_to_below_sticky_y_subtree() {
    #[derive(Clone, Copy)]
    enum Kind {
        StickyTop,
        StickyBottom,
        Plain,
    }
    fn scroller(key: &'static str, fade: ScrollFade, kind: Kind) -> El {
        let card = match kind {
            Kind::StickyTop => col()
                .key("card")
                .size(100.0, 300.0)
                .fill(BLUE)
                .child(el().key("hdr").size(100.0, 30.0).fill(RED).sticky_top(0.0))
                .child(el().key("body").size(100.0, 270.0).fill(GREEN)),
            Kind::StickyBottom => col()
                .key("card")
                .size(100.0, 300.0)
                .fill(BLUE)
                .child(el().key("body").size(100.0, 270.0).fill(GREEN))
                .child(el().key("ftr").size(100.0, 30.0).fill(RED).sticky_bottom(0.0)),
            Kind::Plain => col()
                .key("card")
                .size(100.0, 300.0)
                .fill(BLUE)
                .child(el().key("hdr").size(100.0, 30.0).fill(RED))
                .child(el().key("body").size(100.0, 270.0).fill(GREEN)),
        };
        col()
            .key(key)
            .size(100.0, 100.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .scroll_fade(fade)
            .child(card)
    }

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let below = ScrollFade::strength(24.0).below_sticky();
        let plain = ScrollFade::strength(24.0);
        let nested_outer = col()
            .key("nested_outer")
            .size(100.0, 100.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .scroll_fade(below)
            .child(
                col().key("wrap").size(100.0, 300.0).fill(BLUE).child(
                    col()
                        .key("nested_inner")
                        .size(100.0, 100.0)
                        .scroll(ScrollSpec { stick_bottom: false })
                        .child(el().key("inner_hdr").size(100.0, 30.0).fill(RED).sticky_top(0.0))
                        .child(el().key("inner_body").size(100.0, 200.0).fill(GREEN)),
                ),
            );
        row()
            .size(600.0, 120.0)
            .child(scroller("active", below, Kind::StickyTop))
            .child(scroller("plain", plain, Kind::StickyTop))
            .child(scroller("non_sticky", below, Kind::Plain))
            .child(nested_outer)
            .child(scroller("unscrolled", below, Kind::StickyTop))
            .child(scroller("bottom", below, Kind::StickyBottom))
    }

    let mut rt = Runtime::new((), view, (600.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| {
        for key in ["active", "plain", "non_sticky", "nested_outer"] {
            tx.scroll_to_instant(key, 0.0, 40.0);
        }
    });
    rt.frame(0.0);

    let active_hdr = rt
        .core()
        .instances
        .iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Rect) && is_rgb(i, true, false, false) && i.rect[0] < 50.0)
        .expect("active sticky_top header rect");
    assert_eq!(crate::render::unpack_fade(active_hdr.fade).0[1], 0.0, "active sticky_top header stays unfaded on top");
    let active_body = rt
        .core()
        .instances
        .iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Rect) && is_rgb(i, false, true, false) && i.rect[0] < 50.0)
        .expect("active body rect");
    assert!((active_body.clip[1] - 30.0).abs() <= 0.5, "active body clips at sticky_top edge 30: {:?}", active_body.clip);
    assert!(crate::render::unpack_fade(active_body.fade).0[1] > 0.0, "active body keeps top fade below header");

    let bottom_ftr = rt
        .core()
        .instances
        .iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Rect) && is_rgb(i, true, false, false) && i.rect[0] >= 500.0)
        .expect("bottom sticky_bottom footer rect");
    assert_eq!(crate::render::unpack_fade(bottom_ftr.fade).0[3], 0.0, "sticky_bottom footer stays unfaded on bottom");

    let layer_xs: Vec<f32> = rt
        .core()
        .instances
        .iter()
        .filter(|i| i.kind() == Some(crate::render::Kind::Layer))
        .map(|i| i.rect[0])
        .collect();
    assert!(!layer_xs.iter().any(|&x| x < 50.0), "active below_sticky sticky_top card defers soft_fade_isolate: {layer_xs:?}");
    assert!(!layer_xs.iter().any(|&x| x >= 500.0), "active below_sticky sticky_bottom card defers soft_fade_isolate: {layer_xs:?}");
    for (label, expected_x) in [
        ("non-below_sticky sibling scroller", 100.0_f32),
        ("below_sticky sibling with non-sticky child", 200.0_f32),
        ("outer wrapper of nested vertical scroller", 300.0_f32),
        ("unscrolled below_sticky sticky_top scroller", 400.0_f32),
    ] {
        assert!(
            layer_xs.iter().any(|&x| (x - expected_x).abs() <= 0.5),
            "{label} must retain soft_fade_isolate at x={expected_x}: {layer_xs:?}",
        );
    }
    assert_eq!(layer_xs.len(), 4, "unexpected soft_fade_isolate layer count: {layer_xs:?}");
}

#[test]
fn soft_fade_isolation_defers_for_below_sticky_blurred_bottom_footer() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let fade = ScrollFade::strength(24.0).blur(4.0).below_sticky();
        let card = col()
            .key("card")
            .size(100.0, 300.0)
            .fill(BLUE)
            .child(el().key("body").size(100.0, 270.0).fill(GREEN))
            .child(el().key("ftr").size(100.0, 30.0).fill(RED).sticky_bottom(0.0));
        col()
            .key("scroll")
            .size(100.0, 100.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .scroll_fade(fade)
            .child(card)
    }

    let mut rt = Runtime::new((), view, (100.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    // Mid-scroll: top carries alpha `fade[1]`, bottom moves into the SFB layer (`fade[3] == 0.0`).
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 40.0));
    rt.frame(0.0);

    let blurs = rt.core().layer_scroll_fade_blurs();
    assert_eq!(blurs.len(), 1, "viewport emits one scroll-fade-blur layer");
    assert_eq!(blurs[0].edges[1].sigma_edge_px, 0.0, "top edge stays unblurred under below_sticky");
    assert!(blurs[0].edges[3].sigma_edge_px > 0.0, "bottom edge uses scroll-fade-blur");

    let non_sfb_layers = rt
        .core()
        .instances
        .iter()
        .filter(|i| i.kind() == Some(crate::render::Kind::Layer) && i.params[3] != crate::render::LAYER_SCROLL_FADE_BLUR_PARAM)
        .count();
    assert_eq!(non_sfb_layers, 0, "wrapper of sticky_bottom footer must defer soft_fade_isolate when bottom is blurred");

    let (ftr_idx, ftr) = rt
        .core()
        .instances
        .iter()
        .enumerate()
        .find(|(_, i)| i.kind() == Some(crate::render::Kind::Rect) && is_rgb(i, true, false, false))
        .expect("sticky_bottom footer rect");
    assert_eq!(crate::render::unpack_fade(ftr.fade).0[3], 0.0, "sticky_bottom footer stays unfaded on bottom");
    assert!(
        blurs[0]
            .exempt_ranges
            .iter()
            .any(|r| (r.edge_mask & (1 << 3)) != 0 && r.start <= ftr_idx as u32 && (ftr_idx as u32) < r.end),
        "sticky_bottom footer (idx={ftr_idx}) must be exempt from bottom blur: {:?}",
        blurs[0].exempt_ranges,
    );

    // At the bottom (`bottom_hidden == 0.0`), the card isolates on the top fade as usual.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 200.0));
    rt.frame(0.0);
    assert!(rt.core().layer_scroll_fade_blurs().is_empty(), "no bottom blur at scroll end");
    let non_sfb_at_end = rt
        .core()
        .instances
        .iter()
        .filter(|i| i.kind() == Some(crate::render::Kind::Layer) && i.params[3] != crate::render::LAYER_SCROLL_FADE_BLUR_PARAM)
        .count();
    assert_eq!(non_sfb_at_end, 1, "card retains soft_fade_isolate once bottom_hidden is 0");
}

#[test]
fn fade_beside_sticky_insets_scrolling_parent_row_paint_and_preserves_viewport_bg() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let fade = ScrollFade::strength(24.0).below_sticky();
        let mut band = row()
            .key("band")
            .w(600.0)
            .h(40.0)
            .fill(BLUE)
            .child(el().key("l0").w(60.0).h(40.0).fill(RED).sticky_left(0.0));
        for idx in 0..8 {
            band = band.child(el().key(format!("m{idx}")).w(60.0).h(40.0).fill(GREEN));
        }
        band = band.child(el().key("r0").w(60.0).h(40.0).fill(CYAN).sticky_right(0.0));

        let direct = row()
            .key("direct")
            .size(300.0, 40.0)
            .fill(YELLOW)
            .scroll_x()
            .scroll_fade(fade)
            .child(el().key("dl0").w(60.0).h(40.0).fill(RED).sticky_left(0.0))
            .child(el().key("dm0").w(540.0).h(40.0));

        col()
            .size(300.0, 120.0)
            .child(
                col()
                    .key("scroll")
                    .size(300.0, 60.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .scroll_x()
                    .scroll_fade(fade)
                    .child(band),
            )
            .child(direct)
    }

    let mut rt_1x = Runtime::new((), view, (300.0, 120.0), Env::new(true, 1.0));
    let mut rt_2x = Runtime::new((), view, (300.0, 120.0), Env::new(true, 2.0));
    rt_1x.frame(0.0);
    rt_2x.frame(0.0);

    // At scroll_x = 0: only the trailing sticky edge (240) is stuck; left clip stays 0.
    let band_0 = rt_1x
        .core()
        .instances
        .iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Rect) && is_rgb(i, false, false, true))
        .expect("band rect at scroll 0");
    assert_eq!(band_0.clip[0], 0.0);
    assert!((band_0.clip[2] - 240.0).abs() <= 0.5, "trailing inset at scroll 0: {:?}", band_0.clip);

    // At scroll_x = 120: both leading (60) and trailing (240) edges inset & fade band's own fill.
    for rt in [&mut rt_1x, &mut rt_2x] {
        rt.update(|_, tx| {
            tx.scroll_to_instant("scroll", 120.0, 0.0);
            tx.scroll_to_instant("direct", 120.0, 0.0);
        });
        rt.frame(0.0);
    }
    for (scale, insts) in [(1.0_f32, &rt_1x.core().instances), (2.0_f32, &rt_2x.core().instances)] {
        let band_rect = insts
            .iter()
            .find(|i| i.kind() == Some(crate::render::Kind::Rect) && is_rgb(i, false, false, true))
            .expect("band rect scrolled");
        assert!((band_rect.clip[0] - 60.0 * scale).abs() <= 0.5, "scale {scale}: {:?}", band_rect.clip);
        assert!((band_rect.clip[2] - 240.0 * scale).abs() <= 0.5, "scale {scale}: {:?}", band_rect.clip);
        let (fw, fo) = crate::render::unpack_fade(band_rect.fade);
        assert!(fw[0] > 0.0 && fw[2] > 0.0, "scale {scale} fades: {fw:?}");
        assert!(fo[0] <= 0.02 && fo[2] <= 0.02, "scale {scale} fade starts at clip edges: {fo:?}");

        let direct_bg = insts
            .iter()
            .find(|i| i.kind() == Some(crate::render::Kind::Rect) && is_rgb(i, true, true, false))
            .expect("direct viewport bg");
        assert_eq!(direct_bg.clip[0], crate::render::NO_CLIP[0], "viewport's own stationary fill must not be inset");
        assert_eq!(crate::render::unpack_fade(direct_bg.fade).0[0], 0.0, "viewport's own stationary fill must not fade");
    }

    let scaled = rt_1x.paint_at_scale(2.0).expect("paint_at_scale(2.0)");
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(&scaled.instances),
        bytemuck::cast_slice::<Instance, u8>(&rt_2x.core().instances),
        "paint_at_scale(2.0) must match native 2.0x live paint bit-for-bit",
    );
}
