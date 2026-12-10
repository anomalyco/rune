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
