//! Regression tests for mid-frame glyph atlas eviction invalidation across `PaintKeep`
//! (`keep_copy` and `shift::copy_shifted`), `El::cache`, and `cpu_boot` pixel output.

use super::*;
use crate::render::cpu_boot;
use crate::{Color, Cx, El, Env, Runtime, ScrollSpec, TextStyle, col, text};

const VP_W: f32 = 1400.0;
const VP_H: f32 = 760.0;
const BG: Color = Color { r: 0.08, g: 0.09, b: 0.11, a: 1.0 };

fn fill_atlas_to_two_pages(ts: &mut crate::text::TextSystem) {
    let mut quads = Vec::new();
    let sample = "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    for step in 0..200u32 {
        if ts.atlas.page_count() >= 2 {
            break;
        }
        let sz = 220.0 + step as f32 * 2.0;
        ts.glyphs(sample, TextStyle::new(sz, 400.0), 1.0, [0.0, 0.0], &mut quads);
    }
    assert_eq!(ts.atlas.page_count(), 2, "setup must open secondary atlas page");
    assert_eq!(ts.atlas.resets(), 0, "setup must not evict page 0");

    // Leave ~220-288 rows free on page 1 so a first 140px line lands on page 1 (marking page 1
    // `Use::ThisFrame`) and subsequent 140px lines overflow page 1 and evict page 0 mid-frame.
    for step in 0..200u32 {
        if ts.atlas.page_rows(1) >= 1760 {
            break;
        }
        let sz = 48.0 + step as f32 * 0.5;
        ts.glyphs(sample, TextStyle::new(sz, 400.0), 1.0, [0.0, 0.0], &mut quads);
    }
    assert_eq!(ts.atlas.page_count(), 2, "page 1 must stay the second page");
    assert_eq!(ts.atlas.resets(), 0, "fine fill must not evict page 0");
    assert!(
        ts.atlas.page_rows(1) >= 1760 && ts.atlas.page_rows(1) < 1920,
        "unexpected page 1 row fill: {}",
        ts.atlas.page_rows(1),
    );
}

fn render_cpu<S: 'static>(rt: &Runtime<S>, w: u32, h: u32) -> Vec<u8> {
    let mut pixels = vec![0u8; (w as usize) * (h as usize) * 4];
    let scene = cpu_boot::Scene::new(
        &rt.core().instances,
        &rt.core().text.atlas,
        &rt.core().images,
        (w, h),
        [BG.r, BG.g, BG.b, BG.a],
    );
    let mut target = cpu_boot::Target::new(&mut pixels, w, h);
    cpu_boot::paint(&scene, &mut target, 1).expect("cpu_boot paint succeeds");
    pixels
}

fn assert_copy_and_fresh_match<S: 'static>(copy: &Runtime<S>, fresh: &Runtime<S>, label: &str) {
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(&copy.core().instances),
        bytemuck::cast_slice::<Instance, u8>(&fresh.core().instances),
        "{label}: PaintKeep instances diverged from fresh paint",
    );
    let w = VP_W as u32;
    let h = VP_H as u32;
    assert_eq!(
        render_cpu(copy, w, h),
        render_cpu(fresh, w, h),
        "{label}: rendered pixels diverged from fresh paint",
    );
}

#[test]
fn mid_frame_atlas_eviction_invalidates_paint_keep_and_matches_fresh() {
    #[derive(Clone)]
    struct State {
        stream_lines: Vec<String>,
        stream_size: f32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut stream = col().key("stream").w(1360.0).h(510.0);
        for (idx, line) in s.stream_lines.iter().enumerate() {
            stream = stream.child(
                text(line.clone())
                    .key(format!("stream-{idx}"))
                    .font(TextStyle::new(s.stream_size, 400.0))
                    .color(Color::WHITE),
            );
        }
        let user_bubble = col()
            .key("user_bubble")
            .w(600.0)
            .padding(6.0)
            .fill(Color { r: 0.16, g: 0.18, b: 0.22, a: 1.0 })
            .child(
                text("espero Pensando contexto diagnosticos")
                    .key("bubble_text")
                    .font(TextStyle::new(15.0, 400.0))
                    .color(Color::WHITE),
            );
        let composer = col()
            .key("composer")
            .w(600.0)
            .padding(6.0)
            .fill(Color { r: 0.12, g: 0.13, b: 0.16, a: 1.0 })
            .child(
                text("Ask anything...")
                    .key("placeholder_text")
                    .font(TextStyle::new(15.0, 400.0))
                    .color(Color { r: 0.7, g: 0.72, b: 0.76, a: 1.0 }),
            );
        col()
            .w_full()
            .h_full()
            .padding(8.0)
            .gap(6.0)
            .fill(BG)
            .child(stream)
            .child(user_bubble)
            .child(composer)
    }

    let dt = 1.0 / 60.0;
    let init = || State { stream_lines: vec!["a".into()], stream_size: 14.0 };
    let mut strict = Runtime::new(init(), view, (VP_W, VP_H), Env::new(true, 1.0));
    strict.set_paint_keep_strict(true);
    let mut copy = Runtime::new(init(), view, (VP_W, VP_H), Env::new(true, 1.0));
    let mut fresh = Runtime::new(init(), view, (VP_W, VP_H), Env::new(true, 1.0));

    for rt in [&mut strict, &mut copy, &mut fresh] {
        rt.frame(0.0);
        rt.frame(dt);
        fill_atlas_to_two_pages(&mut rt.core_mut().text);
        rt.frame(dt);
    }
    copy.core_mut().paint.keep.force_copy = true;

    // Warm PaintKeep with page 0 full and page 1 nearly full (still 0 resets).
    strict.frame(dt);
    copy.frame(dt);
    fresh.core_mut().paint.keep.off_once = true;
    fresh.frame(dt);
    assert!(copy.core().paint.keep.last_kept >= 4, "bubble & composer must be kept before eviction");
    assert_eq!(copy.core().text.atlas.resets(), 0);
    assert_copy_and_fresh_match(&copy, &fresh, "pre-eviction");

    // Mutate only the leading streamed node with large glyphs: line 0 lands on page 1 (marking
    // page 1 ThisFrame), lines 1-2 overflow page 1 and evict page 0 mid-frame before user_bubble
    // and composer are visited.
    let burst = vec![
        "ABCDEFGHIJKL".to_string(),
        "MNOPQRSTUVWX".to_string(),
        "YZ0123456789".to_string(),
    ];
    for rt in [&mut strict, &mut copy, &mut fresh] {
        let lines = burst.clone();
        rt.update(|s, _| {
            s.stream_lines = lines;
            s.stream_size = 140.0;
        });
    }
    strict.frame(dt);
    copy.frame(dt);
    fresh.core_mut().paint.keep.off_once = true;
    fresh.frame(dt);

    assert!(
        copy.core().text.atlas.resets() >= 1,
        "stream update must trigger mid-frame atlas eviction",
    );
    assert_eq!(strict.paint_keep_mismatches(), 0, "strict keep_check must report 0 mismatches");
    assert_copy_and_fresh_match(&copy, &fresh, "mid-frame eviction");

    // Follow-up quiet frames must keep exact pixel parity and re-engage PaintKeep cleanly.
    for step in 0..2 {
        strict.frame(dt);
        copy.frame(dt);
        fresh.core_mut().paint.keep.off_once = true;
        fresh.frame(dt);
        assert_copy_and_fresh_match(&copy, &fresh, &format!("post-eviction frame {step}"));
    }
    assert_eq!(strict.paint_keep_mismatches(), 0);
}

#[test]
fn mid_frame_atlas_eviction_invalidates_scroll_shifted_paint_keep() {
    #[derive(Clone)]
    struct State {
        stream_lines: Vec<String>,
        stream_size: f32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut stream = col().key("stream").w(1360.0).h(510.0);
        for (idx, line) in s.stream_lines.iter().enumerate() {
            stream = stream.child(
                text(line.clone())
                    .key(format!("stream-{idx}"))
                    .font(TextStyle::new(s.stream_size, 400.0))
                    .color(Color::WHITE),
            );
        }
        let mut list = col().key("list").w(600.0).gap(4.0);
        for i in 0..10 {
            list = list.child(
                col()
                    .key(format!("row-{i}"))
                    .w(580.0)
                    .h(26.0)
                    .child(
                        text(format!("espero Pensando contexto {i}"))
                            .key(format!("row-text-{i}"))
                            .font(TextStyle::new(14.0, 400.0))
                            .color(Color::WHITE),
                    ),
            );
        }
        col()
            .w_full()
            .h_full()
            .padding(8.0)
            .gap(6.0)
            .fill(BG)
            .child(stream)
            .child(
                col()
                    .key("scroller")
                    .w(600.0)
                    .h(180.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(list),
            )
    }

    let dt = 1.0 / 60.0;
    let init = || State { stream_lines: vec!["a".into()], stream_size: 14.0 };
    let mut strict = Runtime::new(init(), view, (VP_W, VP_H), Env::new(true, 1.0));
    strict.set_paint_keep_strict(true);
    let mut copy = Runtime::new(init(), view, (VP_W, VP_H), Env::new(true, 1.0));
    let mut fresh = Runtime::new(init(), view, (VP_W, VP_H), Env::new(true, 1.0));

    for rt in [&mut strict, &mut copy, &mut fresh] {
        rt.frame(0.0);
        rt.frame(dt);
        fill_atlas_to_two_pages(&mut rt.core_mut().text);
        rt.frame(dt);
    }
    copy.core_mut().paint.keep.force_copy = true;

    strict.frame(dt);
    copy.frame(dt);
    fresh.core_mut().paint.keep.off_once = true;
    fresh.frame(dt);
    assert_eq!(copy.core().text.atlas.resets(), 0);

    // Combine a scroll shift on `scroller` (at y = 524..704) with a mid-frame page-0 eviction in `stream`.
    let burst = vec![
        "ABCDEFGHIJKL".to_string(),
        "MNOPQRSTUVWX".to_string(),
        "YZ0123456789".to_string(),
    ];
    for rt in [&mut strict, &mut copy, &mut fresh] {
        let lines = burst.clone();
        rt.update(|s, _| {
            s.stream_lines = lines;
            s.stream_size = 140.0;
        });
        rt.wheel(100.0, 560.0, -3.0);
    }
    strict.frame(dt);
    copy.frame(dt);
    fresh.core_mut().paint.keep.off_once = true;
    fresh.frame(dt);

    assert!(copy.core().text.atlas.resets() >= 1);
    assert_eq!(strict.paint_keep_mismatches(), 0);
    assert_copy_and_fresh_match(&copy, &fresh, "scroll-shifted mid-frame eviction");
}

#[test]
fn mid_frame_atlas_eviction_keeps_copied_prefix_valid_and_repaints_evicted_suffix() {
    #[derive(Clone)]
    struct State {
        top_text: String,
        stream_lines: Vec<String>,
        stream_size: f32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        // Distinct font size/weight so top_bubble's glyphs live strictly on page 1 with zero
        // GlyphKey overlap against bottom_placeholder on page 0.
        let top_bubble = col()
            .key("top_bubble")
            .w(600.0)
            .h(32.0)
            .padding(4.0)
            .child(
                text(s.top_text.clone())
                    .key("top_text")
                    .font(TextStyle::new(19.0, 600.0))
                    .color(Color::WHITE),
            );
        let mut stream = col().key("stream").w(1360.0).h(510.0);
        for (idx, line) in s.stream_lines.iter().enumerate() {
            stream = stream.child(
                text(line.clone())
                    .key(format!("stream-{idx}"))
                    .font(TextStyle::new(s.stream_size, 400.0))
                    .color(Color::WHITE),
            );
        }
        let bottom_placeholder = col()
            .key("bottom_placeholder")
            .w(600.0)
            .padding(4.0)
            .child(
                text("Ask anything...")
                    .key("bottom_text")
                    .font(TextStyle::new(15.0, 400.0))
                    .color(Color::WHITE),
            );
        let bottom_cached = col()
            .key("bottom_cached")
            .w(600.0)
            .padding(4.0)
            .cache()
            .child(
                text("espero Pensando contexto")
                    .key("cached_text")
                    .font(TextStyle::new(15.0, 400.0))
                    .color(Color::WHITE),
            );
        col()
            .w_full()
            .h_full()
            .padding(8.0)
            .gap(4.0)
            .fill(BG)
            .child(top_bubble)
            .child(stream)
            .child(bottom_placeholder)
            .child(bottom_cached)
    }

    let dt = 1.0 / 60.0;
    let init = || State {
        top_text: String::new(),
        stream_lines: vec!["a".into()],
        stream_size: 14.0,
    };
    let mut strict = Runtime::new(init(), view, (VP_W, VP_H), Env::new(true, 1.0));
    strict.set_paint_keep_strict(true);
    let mut copy = Runtime::new(init(), view, (VP_W, VP_H), Env::new(true, 1.0));
    let mut fresh = Runtime::new(init(), view, (VP_W, VP_H), Env::new(true, 1.0));

    // Place bottom_placeholder & bottom_cached on page 0, fill page 0 to open page 1, then
    // populate top_bubble on page 1 so copying top_bubble touches page 1 while the suffix stays
    // on page 0.
    for rt in [&mut strict, &mut copy, &mut fresh] {
        rt.frame(0.0);
        let mut quads = Vec::new();
        for step in 0..200u32 {
            if rt.core().text.atlas.page_count() >= 2 {
                break;
            }
            let sz = 220.0 + step as f32 * 2.0;
            rt.core_mut().text.glyphs(
                "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789",
                TextStyle::new(sz, 400.0),
                1.0,
                [0.0, 0.0],
                &mut quads,
            );
        }
        assert_eq!(rt.core().text.atlas.page_count(), 2);
        rt.update(|s, _| s.top_text = "espero Pensando contexto".into());
        rt.frame(dt);
        for step in 0..200u32 {
            if rt.core().text.atlas.page_rows(1) >= 1760 {
                break;
            }
            let sz = 48.0 + step as f32 * 0.5;
            rt.core_mut().text.glyphs(
                "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789",
                TextStyle::new(sz, 400.0),
                1.0,
                [0.0, 0.0],
                &mut quads,
            );
        }
        assert_eq!(rt.core().text.atlas.resets(), 0);
        rt.frame(dt);
    }
    copy.core_mut().paint.keep.force_copy = true;

    strict.frame(dt);
    copy.frame(dt);
    fresh.core_mut().paint.keep.off_once = true;
    fresh.frame(dt);
    assert!(copy.core().paint.keep.last_kept >= 4, "prefix and suffix must be kept before eviction");

    let burst = vec![
        "ABCDEFGHIJKL".to_string(),
        "MNOPQRSTUVWX".to_string(),
        "YZ0123456789".to_string(),
    ];
    for rt in [&mut strict, &mut copy, &mut fresh] {
        let lines = burst.clone();
        rt.update(|s, _| {
            s.stream_lines = lines;
            s.stream_size = 140.0;
        });
    }
    strict.frame(dt);
    copy.frame(dt);
    fresh.core_mut().paint.keep.off_once = true;
    fresh.frame(dt);

    assert!(copy.core().text.atlas.resets() >= 1);
    assert_eq!(strict.paint_keep_mismatches(), 0);
    assert_copy_and_fresh_match(&copy, &fresh, "prefix kept + suffix repainted after eviction");
}

static ATLAS_DOT_ICON: crate::Icon = crate::Icon {
    name: "atlas-dot",
    view: 16.0,
    body: r#"<rect x="0" y="0" width="1" height="1" fill="currentColor"/>"#,
};

fn glyph_instance_count<S: 'static>(rt: &Runtime<S>) -> usize {
    rt.core()
        .instances
        .iter()
        .filter(|i| i.params[1] == crate::render::KIND_GLYPH)
        .count()
}

#[test]
fn transient_atlas_miss_schedules_immediate_recovery_wake_and_recovers_next_frame() {
    const MAX_PAGES: u32 = crate::text::MAX_OVERFLOW_PAGES as u32;

    #[derive(Clone, Default)]
    struct State {
        show_anchors: bool,
        show_target: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().w_full().h_full().fill(BG);
        if s.show_anchors {
            for p in 0..MAX_PAGES {
                root = root.child(
                    crate::icon(&ATLAS_DOT_ICON, (32 + p) as f32)
                        .key(format!("anchor-{p}"))
                        .color(Color::WHITE)
                        .absolute(p as f32 * 44.0, 0.0),
                );
            }
        }
        if s.show_target {
            root = root.child(
                text("MMMM")
                    .key("target")
                    .font(TextStyle::new(120.0, 400.0))
                    .color(Color::WHITE)
                    .absolute(0.0, 80.0),
            );
        }
        root
    }

    let dt = 1.0 / 60.0;
    let mut rt = Runtime::new(State::default(), view, (1200.0, 1200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Populate all MAX_OVERFLOW_PAGES pages so each holds one small anchor icon plus four large
    // filler icons leaving < 22 vertical rows free, with the final page not yet marked `full`
    // (`full_count == MAX_PAGES - 1 < needed == MAX_PAGES`). Frame 1's `begin_frame(0)` then keeps
    // all pages intact, the anchors mark every page `Use::ThisFrame` with tiny `live_texels`, and
    // the new 120 px target glyphs overflow `MAX_OVERFLOW_PAGES` transiently.
    {
        let ts = &mut rt.core_mut().text;
        for p in 0..MAX_PAGES {
            let anchor = ts
                .icon_quad(&ATLAS_DOT_ICON, 32 + p, [0.0, 0.0])
                .expect("anchor icon fits on fresh atlas page");
            assert_eq!(anchor.atlas_page(), p as usize, "anchor {p} must land on page {p}");
            for filler in [1000 + p, 960 + p, 1020 + p, 990 + p] {
                let q = ts
                    .icon_quad(&ATLAS_DOT_ICON, filler, [0.0, 0.0])
                    .expect("filler icon fits on page");
                assert_eq!(q.atlas_page(), p as usize, "filler {filler} must stay on page {p}");
            }
        }
        assert_eq!(ts.atlas.page_count(), crate::text::MAX_OVERFLOW_PAGES);
        assert_eq!(ts.atlas.resets(), 0);
        assert_eq!(ts.atlas.missed(), 0);
    }

    // Frame 1: transient capacity overflow drops the target glyphs and schedules ONE immediate wake.
    rt.update(|s, _| {
        s.show_anchors = true;
        s.show_target = true;
    });
    let animating = rt.frame(dt);
    assert!(!animating, "static view must not claim continuous animation");
    assert!(rt.core().text.atlas.missed_this_frame(), "target glyphs must overflow on frame 1");
    assert!(rt.core().text.atlas.missed() > 0);
    assert_eq!(
        glyph_instance_count(&rt),
        crate::text::MAX_OVERFLOW_PAGES,
        "frame 1 must emit only the page anchors while target glyphs are dropped",
    );
    assert_eq!(
        rt.next_wake(),
        Some(std::time::Duration::ZERO),
        "transient atlas miss must schedule an immediate recovery repaint",
    );
    assert!(rt.core().paint.fast.prev_frame_missed_glyphs);

    // Frame 2 (no user input or state change): `begin_frame(0)` reclaims the low-live overflow
    // pages, recovers all 4 dropped target glyphs, clears the latch, and returns to idle.
    let animating = rt.frame(dt);
    assert!(!animating);
    assert!(!rt.core().text.atlas.missed_this_frame(), "recovery frame must place all glyphs");
    assert_eq!(
        glyph_instance_count(&rt),
        crate::text::MAX_OVERFLOW_PAGES + 4,
        "recovery frame must draw all page anchors plus all 4 recovered target glyphs",
    );
    assert_eq!(rt.next_wake(), None, "recovered runtime must go cleanly idle");
    assert!(!rt.core().paint.fast.prev_frame_missed_glyphs);
}

#[test]
fn persistent_atlas_overflow_stops_rewaking_after_second_consecutive_frame() {
    const OVERFLOW: u32 = crate::text::MAX_OVERFLOW_PAGES as u32 + 1;

    #[derive(Clone)]
    struct State {
        overflow_count: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().w_full().h_full().fill(BG);
        for i in 0..s.overflow_count {
            root = root.child(
                crate::icon(&ATLAS_DOT_ICON, (1030 + i) as f32)
                    .key(format!("big-{i}"))
                    .color(Color::WHITE)
                    .absolute(0.0, 0.0),
            );
        }
        root
    }

    let dt = 1.0 / 60.0;
    let mut rt = Runtime::new(
        State { overflow_count: OVERFLOW },
        view,
        (1200.0, 1200.0),
        Env::new(true, 1.0),
    );

    // Frame 1: MAX_OVERFLOW_PAGES + 1 oversized icons genuinely exceed `MAX_OVERFLOW_PAGES`,
    // dropping the final icon and scheduling ONE immediate recovery wake.
    let animating = rt.frame(dt);
    assert!(!animating);
    assert!(rt.core().text.atlas.missed_this_frame());
    assert_eq!(rt.core().text.atlas.missed(), 1);
    assert_eq!(glyph_instance_count(&rt), crate::text::MAX_OVERFLOW_PAGES);
    assert_eq!(rt.next_wake(), Some(std::time::Duration::ZERO));
    assert!(rt.core().paint.fast.prev_frame_missed_glyphs);

    // Frame 2: the recovery frame still genuinely exceeds `MAX_OVERFLOW_PAGES`; it must NOT
    // schedule another wake (zero infinite idle spin).
    let animating = rt.frame(dt);
    assert!(!animating);
    assert!(rt.core().text.atlas.missed_this_frame());
    assert_eq!(rt.core().text.atlas.missed(), 2);
    assert_eq!(glyph_instance_count(&rt), crate::text::MAX_OVERFLOW_PAGES);
    assert_eq!(
        rt.next_wake(),
        None,
        "consecutive overflowing frames must stop re-waking to avoid an infinite idle spin",
    );
    assert!(rt.core().paint.fast.prev_frame_missed_glyphs);

    // Frame 3: once a clean frame succeeds, `prev_frame_missed_glyphs` resets to `false`.
    rt.update(|s, _| s.overflow_count = 2);
    let animating = rt.frame(dt);
    assert!(!animating);
    assert!(!rt.core().text.atlas.missed_this_frame());
    assert_eq!(glyph_instance_count(&rt), 2);
    assert_eq!(rt.next_wake(), None);
    assert!(!rt.core().paint.fast.prev_frame_missed_glyphs);

    // Frame 4: a later overflow after a clean frame is re-armed for one-shot recovery.
    rt.update(|s, _| s.overflow_count = OVERFLOW);
    let animating = rt.frame(dt);
    assert!(!animating);
    assert!(rt.core().text.atlas.missed_this_frame());
    assert_eq!(rt.next_wake(), Some(std::time::Duration::ZERO));
    assert!(rt.core().paint.fast.prev_frame_missed_glyphs);
}

#[test]
fn scoped_paint_keep_survives_single_page_eviction_across_frames_and_mid_frame() {
    #[derive(Clone)]
    struct State {
        surviving_text: String,
        stream_lines: Vec<String>,
        stream_size: f32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut stream = col().key("stream").w(1360.0).h(440.0);
        for (idx, line) in s.stream_lines.iter().enumerate() {
            stream = stream.child(
                text(line.clone())
                    .key(format!("stream-{idx}"))
                    .font(TextStyle::new(s.stream_size, 400.0))
                    .color(Color::WHITE),
            );
        }
        let surviving_p1 = col()
            .key("surviving_p1")
            .w(900.0)
            .h(40.0)
            .padding(4.0)
            .child(
                text(s.surviving_text.clone())
                    .key("surviving_p1_text")
                    .font(TextStyle::new(24.0, 600.0))
                    .color(Color::WHITE),
            );
        let chrome_box = col()
            .key("chrome_box")
            .w(200.0)
            .h(24.0)
            .fill(Color { r: 0.22, g: 0.26, b: 0.34, a: 1.0 });
        let evicted_p0 = col()
            .key("evicted_p0")
            .w(200.0)
            .padding(4.0)
            .child(
                text("abc")
                    .key("evicted_p0_text")
                    .font(TextStyle::new(12.0, 400.0))
                    .color(Color::WHITE),
            );
        col()
            .w_full()
            .h_full()
            .padding(8.0)
            .gap(4.0)
            .fill(BG)
            .child(stream)
            .child(surviving_p1)
            .child(chrome_box)
            .child(evicted_p0)
    }

    let dt = 1.0 / 60.0;
    let init = || State {
        surviving_text: String::new(),
        stream_lines: vec!["a".into()],
        stream_size: 14.0,
    };
    let mut strict = Runtime::new(init(), view, (VP_W, VP_H), Env::new(true, 1.0));
    strict.set_paint_keep_strict(true);
    let mut copy = Runtime::new(init(), view, (VP_W, VP_H), Env::new(true, 1.0));
    let mut fresh = Runtime::new(init(), view, (VP_W, VP_H), Env::new(true, 1.0));

    // Seed evicted_p0 on page 0, fill page 0 to open page 1, then populate surviving_p1 on page 1
    // and leave ~220-288 rows free on page 1 so a stream burst evicts page 0 mid-frame.
    for rt in [&mut strict, &mut copy, &mut fresh] {
        rt.frame(0.0);
        let mut quads = Vec::new();
        for step in 0..200u32 {
            if rt.core().text.atlas.page_count() >= 2 {
                break;
            }
            let sz = 220.0 + step as f32 * 2.0;
            rt.core_mut().text.glyphs(
                "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789",
                TextStyle::new(sz, 400.0),
                1.0,
                [0.0, 0.0],
                &mut quads,
            );
        }
        assert_eq!(rt.core().text.atlas.page_count(), 2);
        rt.update(|s, _| s.surviving_text = "Surviving Page One Chrome Label 01234567".into());
        rt.frame(dt);
        for step in 0..200u32 {
            if rt.core().text.atlas.page_rows(1) >= 1760 {
                break;
            }
            let sz = 48.0 + step as f32 * 0.5;
            rt.core_mut().text.glyphs(
                "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789",
                TextStyle::new(sz, 400.0),
                1.0,
                [0.0, 0.0],
                &mut quads,
            );
        }
        assert_eq!(rt.core().text.atlas.resets(), 0);
        rt.frame(dt);
    }
    copy.core_mut().paint.keep.force_copy = true;

    // Warm PaintKeep cleanly before eviction.
    strict.frame(dt);
    copy.frame(dt);
    fresh.core_mut().paint.keep.off_once = true;
    fresh.frame(dt);
    assert_copy_and_fresh_match(&copy, &fresh, "scoped pre-eviction");

    // 1. Mid-frame single-page eviction: mutate leading `stream` so page 1 fills and evicts
    //    page 0 mid-frame before visiting surviving_p1 (page 1), chrome_box (no glyphs), and
    //    evicted_p0 (page 0). PaintKeep stays ON and keeps unaffected suffix subtrees!
    let resets_before_mid = copy.core().text.atlas.resets();
    let burst = vec![
        "ABCDEFGHIJKL".to_string(),
        "MNOPQRSTUVWX".to_string(),
        "YZ0123456789".to_string(),
    ];
    for rt in [&mut strict, &mut copy, &mut fresh] {
        let lines = burst.clone();
        rt.update(|s, _| {
            s.stream_lines = lines;
            s.stream_size = 140.0;
        });
    }
    strict.frame(dt);
    copy.frame(dt);
    fresh.core_mut().paint.keep.off_once = true;
    fresh.frame(dt);
    assert!(copy.core().text.atlas.resets() > resets_before_mid, "stream burst must trigger mid-frame eviction");
    assert!(copy.core().paint.keep.on, "mid-frame single-page eviction must keep PaintKeep enabled");
    assert!(
        copy.core().paint.keep.last_kept >= 2,
        "unaffected subtrees after mid-frame eviction must stay kept (kept={})",
        copy.core().paint.keep.last_kept,
    );
    assert_eq!(strict.paint_keep_mismatches(), 0);
    assert_copy_and_fresh_match(&copy, &fresh, "scoped mid-frame eviction");

    // 2. Frame-boundary single-page eviction: shrink `stream` back to a single small glyph, fill
    //    page 0 until `full == true` (opening temporary overflow page 2), settle one frame so
    //    page 0 has much lower live texels than surviving_p1 on page 1, then run a quiet frame
    //    where `begin_frame_with_pins` evicts page 0 while PaintKeep keeps page 1 + chrome_box.
    for rt in [&mut strict, &mut copy, &mut fresh] {
        rt.update(|s, _| {
            s.stream_lines = vec!["a".into()];
            s.stream_size = 14.0;
        });
        rt.frame(dt);
        let mut quads = Vec::new();
        for step in 0..200u32 {
            if rt.core().text.atlas.page_count() >= 3 {
                break;
            }
            let sz = 220.0 + step as f32 * 2.0;
            rt.core_mut().text.glyphs(
                "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789",
                TextStyle::new(sz, 400.0),
                1.0,
                [0.0, 0.0],
                &mut quads,
            );
        }
        assert_eq!(rt.core().text.atlas.page_count(), 3, "filler must mark page 0 full and open overflow page 2");
        rt.frame(dt);
    }
    // Re-warm PaintKeep on a clean frame with both pages 0 & 1 full (and page 2 reclaimed above),
    // or verify the frame-boundary eviction itself keeps PaintKeep ON and copies unaffected subtrees.
    let resets_before_fb = copy.core().text.atlas.resets();
    strict.frame(dt);
    copy.frame(dt);
    fresh.core_mut().paint.keep.off_once = true;
    fresh.frame(dt);
    assert!(
        copy.core().text.atlas.resets() > resets_before_fb,
        "quiet frame with both steady pages full must trigger frame-boundary eviction",
    );
    assert!(copy.core().paint.keep.on, "frame-boundary single-page eviction must keep PaintKeep enabled");
    assert!(
        copy.core().paint.keep.last_kept >= 3,
        "unaffected page-1 text and non-text chrome must be kept across frame-boundary eviction (kept={})",
        copy.core().paint.keep.last_kept,
    );
    assert_eq!(strict.paint_keep_mismatches(), 0);
    assert_copy_and_fresh_match(&copy, &fresh, "scoped frame-boundary eviction");
}
