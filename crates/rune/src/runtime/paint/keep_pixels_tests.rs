#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::*;
use crate::{Color, Cx, El, Env, ImageFilter, LoopSpec, Pixels, PixelsWrap, Runtime, ScrollSpec, SurfaceFit, TextStyle, col, el, row, text};

fn solid_pixels(w: u32, h: u32, rgba: [u8; 4]) -> Pixels {
    let px = Pixels::new();
    px.set(w, h, rgba.repeat((w * h) as usize));
    px
}

fn idx<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some(key)).unwrap()
}

fn assert_same<S: 'static>(copy: &Runtime<S>, fresh: &Runtime<S>, label: &str) {
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(&copy.core().instances),
        bytemuck::cast_slice::<Instance, u8>(&fresh.core().instances),
        "{label}: instances differ",
    );
    assert_eq!(copy.core().marks, fresh.core().marks, "{label}: marks differ");
    assert_eq!(copy.core().hit.hits, fresh.core().hit.hits, "{label}: hits differ");
    assert_eq!(copy.core().paint.drawn, fresh.core().paint.drawn, "{label}: drawn rects differ");
}

#[test]
fn still_pixels_node_and_ancestor_are_copied_when_unchanged() {
    struct State {
        plain: Pixels,
        tinted: Pixels,
        fitted: Pixels,
        nearest: Pixels,
        wrapped: Pixels,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let toolbar = row()
            .key("toolbar")
            .gap(6.0)
            .child(el().key("plain").size(16.0, 16.0).pixels(&s.plain))
            .child(el().key("tinted").size(16.0, 16.0).pixels(&s.tinted).pixels_tint(Color { r: 0.2, g: 0.7, b: 1.0, a: 1.0 }))
            .child(el().key("fitted").size(24.0, 16.0).pixels_fit(&s.fitted, SurfaceFit::Fit))
            .child(el().key("nearest").size(16.0, 16.0).pixels(&s.nearest).image_filter(ImageFilter::Nearest))
            .child(el().key("wrapped").size(24.0, 16.0).pixels_wrap(&s.wrapped, [2.0, 1.0, 8.0, 8.0], PixelsWrap::Repeat))
            .child(text("Tools").key("label").font(TextStyle::new(12.0, 400.0)));
        col()
            .w_full()
            .h_full()
            .padding(8.0)
            .gap(8.0)
            .child(el().key("spinner").size(12.0, 12.0).fill(Color::WHITE).looping(LoopSpec::rotation(1.0)))
            .child(toolbar)
    }
    let make = || {
        Runtime::new(
            State {
                plain: solid_pixels(8, 8, [255, 0, 0, 255]),
                tinted: solid_pixels(8, 8, [255, 255, 255, 255]),
                fitted: solid_pixels(4, 8, [0, 255, 0, 255]),
                nearest: solid_pixels(4, 4, [0, 0, 255, 255]),
                wrapped: solid_pixels(4, 4, [255, 255, 0, 255]),
            },
            view,
            (320.0, 120.0),
            Env::new(true, 2.0),
        )
    };
    let dt = 1.0 / 60.0;
    let (mut strict, mut copy, mut fresh) = (make(), make(), make());
    strict.set_paint_keep_strict(true);
    for rt in [&mut strict, &mut copy, &mut fresh] {
        rt.frame(0.0);
        rt.frame(dt);
    }
    copy.core_mut().paint.keep.or_insert().force_copy = true;
    for f in 0..4 {
        strict.frame(dt);
        copy.frame(dt);
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        fresh.frame(dt);
        assert_same(&copy, &fresh, &format!("frame {f}"));
    }
    assert_eq!(strict.paint_keep_mismatches(), 0);
    for key in ["toolbar", "plain", "tinted", "fitted", "nearest", "wrapped"] {
        let i = idx(&copy, key);
        assert!(copy.core().paint.keep.or_init().recs[i].keep(), "{key} should be keepable");
    }
    // Toolbar + its 6 children (7 nodes) are copied on every spinner frame.
    assert!(
        copy.core().paint.keep.or_init().last_kept >= 7,
        "expected toolbar and pixel children to be copied, got {}",
        copy.core().paint.keep.or_init().last_kept,
    );
}

#[test]
fn pixels_update_size_change_clear_and_reload_repaint_cleanly() {
    struct State {
        steady: Pixels,
        mutable: Pixels,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .w_full()
            .h_full()
            .padding(8.0)
            .gap(8.0)
            .child(el().key("spinner").size(12.0, 12.0).fill(Color::WHITE).looping(LoopSpec::rotation(1.0)))
            .child(
                row()
                    .key("panel")
                    .gap(8.0)
                    .child(el().key("steady").size(16.0, 16.0).pixels(&s.steady))
                    .child(el().key("mutable").size(24.0, 16.0).pixels_fit(&s.mutable, SurfaceFit::Fit)),
            )
    }
    let dt = 1.0 / 60.0;
    let steady = solid_pixels(4, 4, [20, 40, 60, 255]);
    let mutable = solid_pixels(4, 4, [255, 0, 0, 255]);
    let make = || {
        Runtime::new(
            State { steady: steady.clone(), mutable: mutable.clone() },
            view,
            (240.0, 120.0),
            Env::new(true, 1.0),
        )
    };
    let (mut strict, mut copy, mut fresh) = (make(), make(), make());
    strict.set_paint_keep_strict(true);
    for rt in [&mut strict, &mut copy, &mut fresh] {
        rt.frame(0.0);
        rt.frame(dt);
    }
    copy.core_mut().paint.keep.or_insert().force_copy = true;
    let step = |strict: &mut Runtime<State>, copy: &mut Runtime<State>, fresh: &mut Runtime<State>, label: &str| {
        strict.frame(dt);
        copy.frame(dt);
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        fresh.frame(dt);
        assert_same(copy, fresh, label);
        assert_eq!(strict.paint_keep_mismatches(), 0, "{label}: strict mismatches");
    };

    step(&mut strict, &mut copy, &mut fresh, "steady copy");
    assert!(copy.core().paint.keep.or_init().last_kept >= 3, "panel + 2 children copied");

    // 1. Same-size content update: slot stays at same rect, but bytes must upload!
    let copies_before = copy.core().images.copies;
    mutable.set(4, 4, [0, 255, 0, 255].repeat(16));
    step(&mut strict, &mut copy, &mut fresh, "same-size content update");
    assert!(
        copy.core().images.copies > copies_before,
        "updated pixels must repaint and copy new bytes into the atlas",
    );
    // Steady sibling was still copied even though panel had to descend for mutable.
    assert!(copy.core().paint.keep.or_init().last_kept >= 1, "unchanged sibling still copied");
    let slot_off = {
        let img = copy.core().instances.iter().filter(|q| q.kind() == Some(crate::render::Kind::Image)).nth(1).unwrap();
        let (x, y) = (img.uv[0] as usize, img.uv[1] as usize);
        let page = &copy.core().images.pages[img.params[0] as usize];
        (y * page.width as usize + x) * 4
    };
    let img_page = copy.core().instances.iter().filter(|q| q.kind() == Some(crate::render::Kind::Image)).nth(1).unwrap().params[0] as usize;
    assert_eq!(&copy.core().images.pages[img_page].data()[slot_off..slot_off + 4], &[0, 255, 0, 255]);

    // Next frame copies the whole panel again.
    step(&mut strict, &mut copy, &mut fresh, "copy resumes after same-size update");
    assert!(copy.core().paint.keep.or_init().last_kept >= 3);

    // 2. Dimension/size change: aspect ratio and atlas rect change!
    mutable.set(8, 4, [0, 0, 255, 255].repeat(32));
    step(&mut strict, &mut copy, &mut fresh, "size change");
    step(&mut strict, &mut copy, &mut fresh, "copy resumes after size change");
    assert!(copy.core().paint.keep.or_init().last_kept >= 3);

    // 3. Clearing to empty: node stops emitting KIND_IMAGE and becomes unkeepable!
    mutable.set(0, 0, Vec::new());
    step(&mut strict, &mut copy, &mut fresh, "cleared to empty");
    assert!(!copy.core().paint.keep.or_init().recs[idx(&copy, "mutable")].keep(), "empty pixels must not be keepable");
    assert!(!copy.core().paint.keep.or_init().recs[idx(&copy, "panel")].keep(), "ancestor of empty pixels must not be keepable");

    // 4. Refilling after empty: must repaint immediately and display again!
    mutable.set(4, 4, [255, 255, 0, 255].repeat(16));
    step(&mut strict, &mut copy, &mut fresh, "refilled after empty");
    assert_eq!(
        copy.core().instances.iter().filter(|q| q.kind() == Some(crate::render::Kind::Image)).count(),
        2,
        "refilled pixels must draw again immediately",
    );
    assert!(copy.core().paint.keep.or_init().recs[idx(&copy, "mutable")].keep());
    assert!(copy.core().paint.keep.or_init().recs[idx(&copy, "panel")].keep());
    step(&mut strict, &mut copy, &mut fresh, "copy resumes after refill");
    assert!(copy.core().paint.keep.or_init().last_kept >= 3);
}

#[test]
fn empty_and_animated_pixels_stay_uncopyable_until_still() {
    // Minimal 1x1 2-frame infinite-loop GIF (red 100ms, green 100ms).
    #[cfg(not(target_arch = "wasm32"))]
    const TWO_FRAME_GIF: &[u8] = &[
        0x47, 0x49, 0x46, 0x38, 0x39, 0x61, // GIF89a
        0x01, 0x00, 0x01, 0x00, 0x80, 0x00, 0x00, // 1x1, GCT size 2
        0xFF, 0x00, 0x00, // color 0: red
        0x00, 0xFF, 0x00, // color 1: green
        0x21, 0xFF, 0x0B, b'N', b'E', b'T', b'S', b'C', b'A', b'P', b'E', b'2', b'.', b'0',
        0x03, 0x01, 0x00, 0x00, 0x00, // loop forever
        // Frame 0 (red, 100ms)
        0x21, 0xF9, 0x04, 0x00, 0x0A, 0x00, 0x00, 0x00,
        0x2C, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00,
        0x02, 0x02, 0x44, 0x01, 0x00,
        // Frame 1 (green, 100ms)
        0x21, 0xF9, 0x04, 0x00, 0x0A, 0x00, 0x00, 0x00,
        0x2C, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00,
        0x02, 0x02, 0x4C, 0x01, 0x00,
        0x3B, // trailer
    ];

    struct State {
        loading: Pixels,
        still: Pixels,
        anim: Pixels,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .w_full()
            .h_full()
            .padding(8.0)
            .gap(4.0)
            .child(el().key("spinner").size(12.0, 12.0).fill(Color::WHITE).looping(LoopSpec::rotation(1.0)))
            .child(el().key("loading").size(16.0, 16.0).pixels(&s.loading))
            .child(el().key("still").size(16.0, 16.0).pixels(&s.still))
            .child(el().key("anim").size(16.0, 16.0).pixels(&s.anim))
    }

    let loading = Pixels::new();
    let still = solid_pixels(4, 4, [10, 20, 30, 255]);
    #[cfg(not(target_arch = "wasm32"))]
    let anim = {
        let cache = crate::ImageCache::new(std::sync::Arc::new(|| {}));
        let img = cache.load(TWO_FRAME_GIF.to_vec());
        img.wait().expect("2-frame GIF decodes");
        img.pixels().clone()
    };
    #[cfg(target_arch = "wasm32")]
    let anim = Pixels::new();

    let mut rt = Runtime::new(
        State { loading: loading.clone(), still, anim },
        view,
        (200.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    rt.frame(0.05);
    assert!(!rt.core().paint.keep.or_init().recs[idx(&rt, "loading")].keep(), "empty loading pixels is unkeepable");
    assert!(rt.core().paint.keep.or_init().recs[idx(&rt, "still")].keep(), "still sibling stays keepable");
    assert!(!rt.core().paint.keep.or_init().recs[idx(&rt, "anim")].keep(), "animated pixels stays unkeepable");

    rt.core_mut().paint.keep.or_insert().force_copy = true;
    #[cfg(not(target_arch = "wasm32"))]
    let copies_before_anim = rt.core().images.copies;
    // Advance past frame 0's 100ms delay so frame 1 of the animation copies in.
    rt.frame(0.15);
    #[cfg(not(target_arch = "wasm32"))]
    assert!(rt.core().images.copies > copies_before_anim, "animation must advance even with force_copy");

    // Once loading finishes, the image appears and becomes keepable.
    loading.set(4, 4, [200, 100, 50, 255].repeat(16));
    rt.frame(0.016);
    assert!(rt.core().paint.keep.or_init().recs[idx(&rt, "loading")].keep(), "loaded pixels becomes keepable");
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

#[test]
fn atlas_clear_rest_and_invalidate_handle_held_pixels() {
    struct State { icon: Pixels }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .w_full()
            .h_full()
            .padding(8.0)
            .gap(8.0)
            .child(el().key("spinner").size(12.0, 12.0).fill(Color::WHITE).looping(LoopSpec::rotation(1.0)))
            .child(el().key("wrap").child(el().key("icon").size(16.0, 16.0).pixels(&s.icon)))
    }
    let dt = 1.0 / 60.0;
    let icon = solid_pixels(8, 8, [12, 34, 56, 255]);
    let mut rt = Runtime::new(State { icon: icon.clone() }, view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(dt);
    rt.core_mut().paint.keep.or_insert().force_copy = true;

    // Copied frame must still mark the slot touched so end_frame + rest retain it!
    rt.frame(dt);
    assert!(rt.core().paint.keep.or_init().last_kept >= 2, "wrap + icon copied");
    rt.core_mut().images.rest();
    assert!(rt.core().images.has_slot(&icon, 0), "held slot must survive rest()");
    rt.frame(dt);
    assert!(rt.core().paint.keep.or_init().last_kept >= 2, "continues copying after rest()");

    // Device loss invalidate keeps live slots at their old place: copy stays valid.
    rt.core_mut().images.invalidate();
    rt.frame(dt);
    assert!(rt.core().paint.keep.or_init().last_kept >= 2, "continues copying after invalidate()");

    // Clearing the atlas drops all slots: next frame must repaint and restore the slot.
    rt.core_mut().images.clear();
    assert!(!rt.core().images.has_slot(&icon, 0));
    rt.frame(dt);
    assert!(rt.core().images.has_slot(&icon, 0), "atlas clear must force repaint to restore slot");
    rt.frame(dt);
    assert!(rt.core().paint.keep.or_init().last_kept >= 2, "resumes copying once slot is restored");
}

#[test]
fn scroll_shifted_rows_with_pixels_copy_and_match_fresh() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    struct State {
        steady: Pixels,
        changing: Pixels,
    }
    const ROW_H: f32 = 32.0;
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let rows = (0..40).map(|i| {
            let px = if i == 10 { &s.changing } else { &s.steady };
            row()
                .key(format!("r{i}"))
                .w_full()
                .h(ROW_H)
                .gap(8.0)
                .child(el().key(format!("img{i}")).size(20.0, 20.0).pixels_fit(px, SurfaceFit::Fit))
                .child(el().key(format!("wrap{i}")).size(40.0, 20.0).pixels_wrap(&s.steady, [2.0, 2.0, 8.0, 8.0], PixelsWrap::Repeat))
                .child(text(format!("Row {i}")).font(TextStyle::new(12.0, 400.0)))
        });
        col()
            .w_full()
            .h_full()
            .child(col().key("list").w_full().h(240.0).scroll(ScrollSpec { stick_bottom: false }).children(rows))
    }

    for scale in [1.0f32, 1.5, 2.0] {
        let dt = 1.0 / 60.0;
        let steady = solid_pixels(8, 8, [40, 120, 220, 255]);
        let changing = solid_pixels(8, 8, [220, 80, 40, 255]);
        let make = || {
            Runtime::new(
                State { steady: steady.clone(), changing: changing.clone() },
                view,
                (300.0, 240.0),
                Env::new(true, scale),
            )
        };
        let (mut strict, mut copy, mut fresh) = (make(), make(), make());
        strict.set_paint_keep_strict(true);
        for rt in [&mut strict, &mut copy, &mut fresh] {
            rt.frame(0.0);
            rt.update(|_, tx| tx.scroll_to_y("list", 8.0 * ROW_H));
            for _ in 0..20 { rt.frame(dt); }
        }
        for key in ["r12", "img12", "wrap12"] {
            assert!(copy.core().paint.keep.or_init().recs[idx(&copy, key)].keep(), "scale={scale}: {key} should be keepable");
        }
        copy.core_mut().paint.keep.or_insert().force_copy = true;
        let mut max_kept = 0usize;
        for step in 0..6 {
            if step == 3 {
                changing.set(8, 8, [80, 220, 80, 255].repeat(64));
            }
            for rt in [&mut strict, &mut copy, &mut fresh] {
                rt.wheel(150.0, 120.0, -1.5);
            }
            strict.frame(dt);
            copy.frame(dt);
            fresh.core_mut().paint.keep.or_insert().off_once = true;
            fresh.frame(dt);
            max_kept = max_kept.max(copy.core().paint.keep.or_init().last_kept);
            assert_same(&copy, &fresh, &format!("scale={scale} step={step}"));
            assert_eq!(strict.paint_keep_mismatches(), 0, "scale={scale} step={step}");
            assert_eq!(strict.core().paint.keep.or_init().verify_mismatches, 0, "scale={scale} step={step}");
        }
        assert!(max_kept >= 20, "scale={scale}: scrolled pixel rows should copy, got {max_kept}");
    }
}

#[test]
fn pixels_update_rects_invalidates_paint_keep_and_resumes_copying() {
    struct State {
        steady: Pixels,
        stream: Pixels,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .w_full()
            .h_full()
            .padding(8.0)
            .gap(8.0)
            .child(el().key("spinner").size(12.0, 12.0).fill(Color::WHITE).looping(LoopSpec::rotation(1.0)))
            .child(
                row()
                    .key("panel")
                    .gap(8.0)
                    .child(el().key("steady").size(16.0, 16.0).pixels(&s.steady))
                    .child(el().key("stream").size(16.0, 16.0).pixels(&s.stream)),
            )
    }

    let dt = 1.0 / 60.0;
    let steady = solid_pixels(8, 8, [20, 40, 60, 255]);
    let mut fb = [10, 20, 30, 255].repeat(8 * 8);
    let stream = Pixels::from_rgba(8, 8, fb.clone());
    let make = || {
        Runtime::new(
            State { steady: steady.clone(), stream: stream.clone() },
            view,
            (200.0, 100.0),
            Env::new(true, 1.0),
        )
    };
    let (mut strict, mut copy, mut fresh) = (make(), make(), make());
    strict.set_paint_keep_strict(true);
    for rt in [&mut strict, &mut copy, &mut fresh] {
        rt.core_mut().images.set_backing(crate::pixels::Backing::Gpu);
        rt.frame(0.0);
        rt.frame(dt);
        for p in 0..rt.core().images.pages.len() {
            rt.core_mut().images.drain_page_uploads(p, false, |_, _, _, _, _| {});
        }
    }
    copy.core_mut().paint.keep.or_insert().force_copy = true;

    // 1. Steady frame + no-op update_rects (empty / out-of-bounds): PaintKeep keeps copying.
    stream.update_rects(8, 8, &fb, &[]);
    stream.update_rects(8, 8, &fb, &[[8, 0, 2, 2]]);
    strict.frame(dt);
    copy.frame(dt);
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    fresh.frame(dt);
    assert_same(&copy, &fresh, "noop update_rects");
    assert!(copy.core().paint.keep.or_init().last_kept >= 3, "panel and children should copy on no-op update_rects");

    // 2. Real sub-rect update: PaintKeep MUST NOT hold stale pixels; atlas queues the 2x2 patch.
    for y in 2..4usize {
        for x in 3..5usize {
            let off = (y * 8 + x) * 4;
            fb[off..off + 4].copy_from_slice(&[240, 50, 20, 255]);
        }
    }
    stream.update_rects(8, 8, &fb, &[[3, 2, 2, 2]]);
    strict.frame(dt);
    copy.frame(dt);
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    fresh.frame(dt);
    assert_same(&copy, &fresh, "after sub-rect update_rects");
    assert_eq!(strict.paint_keep_mismatches(), 0);

    let mut uploads = Vec::new();
    for p in 0..copy.core().images.pages.len() {
        copy.core_mut().images.drain_page_uploads(p, false, |x, y, w, h, bytes| {
            uploads.push(([x, y, w, h], bytes.to_vec()));
        });
    }
    assert_eq!(uploads.len(), 1, "PaintKeep invalidation must reach ImageAtlas and upload the 2x2 patch");
    assert_eq!([uploads[0].0[2], uploads[0].0[3]], [2, 2]);
    assert_eq!(uploads[0].1, [240, 50, 20, 255].repeat(4));

    // 3. Steady frames after partial update resume PaintKeep copying cleanly.
    for step in 0..2 {
        strict.frame(dt);
        copy.frame(dt);
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        fresh.frame(dt);
        assert_same(&copy, &fresh, &format!("steady after patch {step}"));
        assert_eq!(strict.paint_keep_mismatches(), 0);
    }
    assert!(copy.core().paint.keep.or_init().last_kept >= 3, "PaintKeep should resume copying after sub-rect update");

    // 4. Resize via update_rects also invalidates PaintKeep and repaints cleanly.
    let fb_big = [80, 180, 90, 255].repeat(12 * 8);
    stream.update_rects(12, 8, &fb_big, &[[0, 0, 2, 2]]);
    strict.frame(dt);
    copy.frame(dt);
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    fresh.frame(dt);
    assert_same(&copy, &fresh, "after resize update_rects");
    assert_eq!(strict.paint_keep_mismatches(), 0);
}

#[cfg(debug_assertions)]
#[test]
fn keep_check_suppresses_pixels_toctou_without_masking_genuine_mismatches() {
    struct State {
        steady: Pixels,
        stream: Pixels,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .w_full()
            .h_full()
            .padding(8.0)
            .gap(8.0)
            .child(el().key("spinner").size(12.0, 12.0).fill(Color::WHITE).looping(LoopSpec::rotation(1.0)))
            .child(
                row()
                    .key("panel")
                    .gap(8.0)
                    .on_press(|_: &mut State| {})
                    .child(el().key("steady").size(16.0, 16.0).pixels(&s.steady))
                    .child(el().key("stream").size(24.0, 16.0).pixels_fit(&s.stream, SurfaceFit::Fit)),
            )
    }

    let dt = 1.0 / 60.0;
    let steady = solid_pixels(4, 4, [20, 40, 60, 255]);
    let mut fb = [255, 0, 0, 255].repeat(4 * 4);
    let stream = Pixels::from_rgba(4, 4, fb.clone());
    let mut rt = Runtime::new(
        State { steady: steady.clone(), stream: stream.clone() },
        view,
        (240.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().track_marks = true;
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    rt.frame(dt);

    let panel = idx(&rt, "panel");
    let run_check_expect_clean = |rt: &mut Runtime<State>, label: &str, expect_inst_diff: bool| {
        let o = rt.core().paint.keep.or_init().old[panel] as usize;
        let (now, was) = (rt.core().paint.keep.or_init().recs[panel], rt.core().paint.keep.or_init().prev[o]);
        let now_ir = now.images(&rt.core().paint.keep.or_init().rec_extras);
        let was_ir = was.images(&rt.core().paint.keep.or_init().prev_rec_extras);
        let now_imgs = now_ir[0] as usize..now_ir[1] as usize;
        let was_imgs = was_ir[0] as usize..was_ir[1] as usize;
        assert_ne!(
            rt.core().paint.keep.or_init().images[now_imgs],
            rt.core().paint.keep.or_init().prev_images[was_imgs.clone()],
            "{label}: expected held images to differ",
        );
        assert!(
            !rt.core().paint.keep.or_init().prev_images[was_imgs].iter().all(|h| rt.core().images.can_hold(h)),
            "{label}: expected can_hold to fail after generation moved",
        );
        let bytes = bytemuck::cast_slice::<Instance, u8>;
        let now_inst = now.inst(&rt.core().paint.keep.or_init().rec_extras);
        let was_inst = was.inst(&rt.core().paint.keep.or_init().prev_rec_extras);
        let inst_diff = bytes(&rt.core().instances[now_inst[0] as usize..now_inst[1] as usize])
            != bytes(&rt.core().paint.keep.or_init().instances[was_inst[0] as usize..was_inst[1] as usize]);
        assert_eq!(inst_diff, expect_inst_diff, "{label}: unexpected instance diff state");

        // Simulate the TOCTOU: `keep_or_paint` accepted `can_hold` before the worker mutated
        // `stream`, then the fresh debug paint ran and saw the newer generation.
        rt.core_mut().paint.keep.or_insert().verify[panel] = o as u32;
        rt.core_mut().paint.keep.or_insert().verify_shift[panel] = None;
        rt.core_mut().keep_check(panel);
        assert_eq!(rt.paint_keep_mismatches(), 0, "{label}: false-positive mismatch");
    };

    // 1. Same-size Pixels::set between can_hold and fresh paint (`held images` only).
    stream.set(4, 4, [0, 255, 0, 255].repeat(16));
    rt.frame(dt);
    run_check_expect_clean(&mut rt, "same-size set", false);

    // 2. Same-size Pixels::update_rects between can_hold and fresh paint (`held images` only).
    rt.frame(dt);
    fb[0..4].copy_from_slice(&[10, 200, 30, 255]);
    stream.update_rects(4, 4, &fb, &[[0, 0, 1, 1]]);
    rt.frame(dt);
    run_check_expect_clean(&mut rt, "same-size update_rects", false);

    // 3. Dimension-changing Pixels::set (`instances` + `held images`).
    rt.frame(dt);
    stream.set(8, 4, [0, 0, 255, 255].repeat(32));
    rt.frame(dt);
    run_check_expect_clean(&mut rt, "dimension change set", true);

    // 4. Clearing Pixels to empty with track_marks enabled (`instances` + `marks` + `held images`).
    rt.frame(dt);
    stream.set(0, 0, Vec::new());
    rt.frame(dt);
    run_check_expect_clean(&mut rt, "clear to empty", true);

    // Restore steady state so `can_hold` is true again.
    stream.set(4, 4, [255, 255, 0, 255].repeat(16));
    rt.frame(dt);
    rt.frame(dt);

    // 5. Genuine `held images` mismatch while `can_hold` is STILL true must still fail/panic.
    let o = rt.core().paint.keep.or_init().old[panel] as usize;
    let was_ir = rt.core().paint.keep.or_init().prev[o].images(&rt.core().paint.keep.or_init().prev_rec_extras);
    let was_imgs = was_ir[0] as usize..was_ir[1] as usize;
    assert!(rt.core().paint.keep.or_init().prev_images[was_imgs].iter().all(|h| rt.core().images.can_hold(h)));
    let saved_now_end = rt.core().paint.keep.or_init().recs[panel].images(&rt.core().paint.keep.or_init().rec_extras)[1];
    {
        let k = rt.core_mut().paint.keep.or_insert();
        k.recs[panel].range_mut(&mut k.rec_extras, RANGE_IMAGES).unwrap()[1] -= 1;
    }
    rt.core_mut().paint.keep.or_insert().verify[panel] = o as u32;
    rt.core_mut().paint.keep.or_insert().verify_shift[panel] = None;
    let err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        rt.core_mut().keep_check(panel);
    }))
    .expect_err("genuine held-images mismatch with valid can_hold must panic in strict mode");
    let msg = err.downcast_ref::<String>().map_or("", String::as_str);
    assert!(msg.contains("held images"), "unexpected panic message: {msg}");
    assert_eq!(rt.paint_keep_mismatches(), 1);
    {
        let k = rt.core_mut().paint.keep.or_insert();
        k.recs[panel].range_mut(&mut k.rec_extras, RANGE_IMAGES).unwrap()[1] = saved_now_end;
    }

    // 6. Genuine `instances` mismatch when fresh paint placed the OLD generation (`held images`
    //    matches), even if a worker bumps `stream` *after* paint finishes, must still report.
    rt.core_mut().paint.keep.or_insert().allow_check_mismatch = true;
    let inst_idx = rt.core().paint.keep.or_init().recs[panel].inst_start as usize;
    let saved_rect = rt.core().instances[inst_idx].rect;
    rt.core_mut().instances[inst_idx].rect[0] += 1.0;
    stream.set(4, 4, [123, 45, 67, 255].repeat(16));
    rt.core_mut().keep_check(panel);
    assert_eq!(rt.paint_keep_mismatches(), 2, "pure instances mismatch must not be masked by post-paint set");
    rt.core_mut().instances[inst_idx].rect = saved_rect;

    // 7. Genuine non-image mismatch (`hits`) alongside a concurrent `Pixels::set` must still report.
    rt.frame(dt);
    rt.frame(dt);
    stream.set(4, 4, [90, 80, 70, 255].repeat(16));
    rt.frame(dt);
    let o = rt.core().paint.keep.or_init().old[panel] as usize;
    let hit_idx = rt.core().paint.keep.or_init().recs[panel].hits(&rt.core().paint.keep.or_init().rec_extras)[0] as usize;
    rt.core_mut().hit.hits[hit_idx].1[0] += 2.0;
    rt.core_mut().paint.keep.or_insert().verify[panel] = o as u32;
    rt.core_mut().paint.keep.or_insert().verify_shift[panel] = None;
    rt.core_mut().keep_check(panel);
    assert_eq!(rt.paint_keep_mismatches(), 3, "non-image hits mismatch must not be masked by Pixels race");
}

#[cfg(debug_assertions)]
#[test]
fn scroll_shifted_check_suppresses_pixels_toctou_and_keeps_genuine_mismatch() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    struct State {
        steady: Pixels,
        stream: Pixels,
    }
    const ROW_H: f32 = 32.0;
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let rows = (0..30).map(|i| {
            let px = if i == 10 { &s.stream } else { &s.steady };
            row()
                .key(format!("r{i}"))
                .w_full()
                .h(ROW_H)
                .child(el().key(format!("img{i}")).size(20.0, 20.0).pixels_fit(px, SurfaceFit::Fit))
        });
        col()
            .w_full()
            .h_full()
            .child(col().key("list").w_full().h(240.0).scroll(ScrollSpec { stick_bottom: false }).children(rows))
    }

    let dt = 1.0 / 60.0;
    let steady = solid_pixels(4, 4, [40, 120, 220, 255]);
    let stream = solid_pixels(4, 4, [220, 80, 40, 255]);
    let mut rt = Runtime::new(
        State { steady, stream: stream.clone() },
        view,
        (240.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_y("list", 8.0 * ROW_H));
    for _ in 0..4 {
        rt.frame(dt);
    }

    // Scroll by a uniform integer offset to capture the exact `ShiftPlan` for row 10.
    let r10 = idx(&rt, "r10");
    rt.update(|_, tx| tx.scroll_to_y("list", 8.0 * ROW_H + 8.0));
    rt.frame(dt);
    let plan = rt.core().paint.keep.or_init().verify_shift[r10].expect("row 10 should have a visible ShiftPlan");
    assert!(plan.mode == shift::ShiftMode::Visible);

    // Same-delta scroll with a simulated mid-paint `Pixels::set` resize must not report.
    stream.set(8, 4, [80, 220, 80, 255].repeat(32));
    rt.update(|_, tx| tx.scroll_to_y("list", 8.0 * ROW_H + 16.0));
    rt.frame(dt);
    let o = rt.core().paint.keep.or_init().old[r10] as usize;
    shift::check_shifted(rt.core_mut(), r10, o, plan);
    assert_eq!(rt.core().paint.keep.or_init().verify_mismatches, 0);

    // Steady scroll with a genuine `held images` mismatch (can_hold still true) must still report.
    rt.update(|_, tx| tx.scroll_to_y("list", 8.0 * ROW_H + 24.0));
    rt.frame(dt);
    let o = rt.core().paint.keep.or_init().old[r10] as usize;
    rt.core_mut().paint.keep.or_insert().allow_check_mismatch = true;
    {
        let k = rt.core_mut().paint.keep.or_insert();
        k.recs[r10].range_mut(&mut k.rec_extras, RANGE_IMAGES).unwrap()[1] -= 1;
    }
    shift::check_shifted(rt.core_mut(), r10, o, plan);
    assert_eq!(rt.core().paint.keep.or_init().verify_mismatches, 1);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn threaded_pixels_updates_produce_zero_paint_keep_mismatches() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let px = Pixels::from_rgba(16, 16, [0, 0, 0, 255].repeat(16 * 16));
    let worker_px = px.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let worker_stop = Arc::clone(&stop);
    let handle = std::thread::spawn(move || {
        let mut s = 1u8;
        let mut buf = vec![0u8; 16 * 16 * 4];
        while !worker_stop.load(Ordering::Relaxed) {
            buf.fill(s);
            if s.is_multiple_of(16) {
                worker_px.set(8, 16, vec![s; 8 * 16 * 4]);
            } else {
                let recycled = worker_px.replace(16, 16, buf);
                buf = if recycled.len() == 16 * 16 * 4 { recycled } else { vec![0u8; 16 * 16 * 4] };
            }
            s = s.wrapping_add(1);
        }
    });

    let view = |p: &Pixels, _: &mut Cx<Pixels>| {
        col()
            .child(text("Preview"))
            .child(el().w(64.0).h(64.0).pixels_fit(p, SurfaceFit::Fit))
    };
    let mut rt = Runtime::new(px, view, (200.0, 120.0), Env::default());
    rt.set_paint_keep_strict(true);
    let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        for _ in 0..400 {
            rt.frame(1.0 / 60.0);
        }
    }));
    stop.store(true, Ordering::Relaxed);
    handle.join().expect("worker thread exited cleanly");
    if let Err(payload) = run {
        std::panic::resume_unwind(payload);
    }
    assert_eq!(rt.paint_keep_mismatches(), 0);
}
