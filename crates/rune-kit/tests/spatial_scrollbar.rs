//! Integration tests for `ScrollBar` pure-scroll `SpatialKind::LiveRect` and waiting-opacity
//! plateau absorption (EG1-PR7E).

#![forbid(unsafe_code)]

use rune::render::cpu_boot::{self, Scene, Target};
use rune::runtime::paint::spatial::SpatialKind;
use rune::{Color, Cx, El, Env, Runtime, ScrollBars, ScrollSpec, WheelEvent, col, el};
use rune_kit::{Kit, ScrollBar, ScrollBarStyle};

const CLEAR: [f32; 4] = [0.06, 0.07, 0.09, 1.0];

fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn live_rect_count<S: 'static>(rt: &Runtime<S>) -> usize {
    rt.core().paint.spatial.entries.iter().skip(1).filter(|e| e.is_live_rect()).count()
}

fn render_cpu<S: 'static>(rt: &Runtime<S>, w: u32, h: u32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let core = rt.core();
    let mut scene = Scene::new(&core.instances, &core.text.atlas, &core.images, (w, h), CLEAR)
        .srgb_blend(core.srgb_blend())
        .fade_stops(core.fade_stops());
    let sn = core.spatial_nodes();
    if !sn.is_empty() {
        scene = scene.spatial_nodes(sn);
    }
    cpu_boot::paint(&scene, &mut Target::new(&mut px, w, h), 1).expect("cpu_boot paints");
    px
}

fn spill_all_spatial<S: 'static>(rt: &mut Runtime<S>) {
    let ids: Vec<_> = rt.core().tree.iter_nodes().map(|n| n.id).collect();
    for id in ids {
        rt.core_mut().paint.spatial.record_spilled(id);
    }
    rt.core_mut().paint.spatial.pure_scroll_stamp = None;
}

fn assert_pixels_eq(a: &[u8], b: &[u8], w: u32, label: &str) {
    assert_eq!(a.len(), b.len());
    for (idx, (pa, pb)) in a.chunks_exact(4).zip(b.chunks_exact(4)).enumerate() {
        if pa != pb {
            panic!("{label}: diff at ({}, {}): got={pa:?} ref={pb:?}", (idx as u32) % w, (idx as u32) / w);
        }
    }
}

fn find_thumb_rect<S: 'static>(rt: &Runtime<S>) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("thumb"))
        .expect("thumb element")
        .rect
}

fn scroll_offset_y<S: 'static>(rt: &Runtime<S>, key: &str) -> f64 {
    let id = rt.core().tree.iter_nodes().find(|n| n.key.as_deref() == Some(key)).expect("vp").id;
    rt.core().scroll.scrolls.get(&id).expect("scroll state").offset
}

fn native_bar_view(state: &(f32, usize), _: &mut Cx<(f32, usize)>) -> El {
    let (scale, rows) = *state;
    let style = ScrollBarStyle::native(rgb(0.65, 0.70, 0.78), rgb(0.90, 0.94, 1.0))
        .inside()
        .device_pixels(scale);
    let vp = col()
        .key("scroll")
        .size(200.0, 200.0)
        .scroll(ScrollSpec::default())
        .children((0..rows).map(|i| {
            let c = if i % 2 == 0 { rgb(0.14, 0.17, 0.22) } else { rgb(0.19, 0.22, 0.28) };
            el().key(format!("r{i}")).size(200.0, 24.0).shrink_by(0.0).fill(c)
        }));
    col().size(200.0, 200.0).fill(rgb(0.06, 0.07, 0.09)).child(vp.scroll_bar_styled(style))
}

#[test]
fn native_bar_pure_scroll_parity_1x_and_150x_and_resize_and_drag() {
    for scale in [1.0f32, 1.5f32] {
        let (pw, ph) = ((200.0 * scale) as u32, (200.0 * scale) as u32);
        let mut rt = Runtime::new((scale, 80usize), native_bar_view, (200.0, 200.0), Env::new(true, scale));
        let mut ref_rt = Runtime::new((scale, 80usize), native_bar_view, (200.0, 200.0), Env::new(true, scale));
        rt.core_mut().reduced_motion = true;
        ref_rt.core_mut().reduced_motion = true;
        rt.frame(0.0);
        rt.pointer_move(60.0, 60.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        ref_rt.frame(0.0);
        ref_rt.pointer_move(60.0, 60.0);
        spill_all_spatial(&mut ref_rt);
        ref_rt.frame(1.0 / 60.0);
        spill_all_spatial(&mut ref_rt);
        ref_rt.frame(1.0 / 60.0);

        assert_eq!(live_rect_count(&rt), 0, "idle native_bar must use 0 LiveRect slots");
        let mut pure_hits = 0usize;
        let mut saw_blit = false;
        let thumb_start = find_thumb_rect(&rt);
        for tick in 1..=20 {
            let gen0 = rt.core().tree.build_gen;
            let revs0: Vec<u64> = rt.draw_chunks().iter().map(|c| c.revision).collect();
            rt.wheel(60.0, 60.0, -16.0);
            rt.frame(1.0 / 60.0);
            spill_all_spatial(&mut ref_rt);
            ref_rt.wheel(60.0, 60.0, -16.0);
            ref_rt.frame(1.0 / 60.0);
            assert!(ref_rt.spatial_nodes().is_empty(), "reference must paint at sid=0");
            if rt.core().tree.build_gen == gen0 {
                pure_hits += 1;
                let revs1: Vec<u64> = rt.draw_chunks().iter().map(|c| c.revision).collect();
                assert_eq!(revs1, revs0, "scale={scale} tick={tick}: chunk revisions must hold");
                if rt.damage_hints().is_some_and(|h| h.scroll_blit.is_some()) {
                    saw_blit = true;
                }
            }
            assert_pixels_eq(&render_cpu(&rt, pw, ph), &render_cpu(&ref_rt, pw, ph), pw, &format!("native {scale} t={tick}"));
        }
        assert!(pure_hits >= 10, "scale={scale}: expected >= 10 pure scroll hits, got {pure_hits}");
        assert!(saw_blit, "scale={scale}: expected ScrollBlit hint during native_bar pure scroll");
        assert!(
            rt.core().paint.spatial.entries.iter().skip(1).any(|e| e.kind == SpatialKind::LiveRect),
            "scale={scale}: expected promoted LiveRect entry"
        );

        // Hit-test drag at shifted thumb position moves scroll offset.
        let thumb_now = find_thumb_rect(&rt);
        assert!(thumb_now[1] > thumb_start[1] + 8.0, "thumb must shift downward");
        let off_before_drag = scroll_offset_y(&rt, "scroll");
        let tx = thumb_now[0] + thumb_now[2] * 0.5;
        let ty = thumb_now[1] + thumb_now[3] * 0.5;
        rt.pointer_move(tx, ty);
        rt.pointer_down(tx, ty);
        rt.pointer_move(tx, ty - 16.0);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(tx, ty - 16.0);
        rt.frame(1.0 / 60.0);
        assert!(scroll_offset_y(&rt, "scroll") < off_before_drag - 1.0, "dragging shifted thumb must scroll");

        // Content growth resizes thumb and fails closed cleanly.
        let gen_before_grow = rt.core().tree.build_gen;
        rt.state.1 = 400;
        rt.core_mut().commit.dirty = true;
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.core().tree.build_gen > gen_before_grow);
    }
}

#[test]
fn scroll_view_hold_plateau_and_expiry() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let style = ScrollBarStyle::scroll_view(&k).hover_target();
        let vp = col()
            .key("scroll")
            .size(200.0, 200.0)
            .scroll(ScrollSpec::default())
            .children((0..120).map(|i| {
                let c = if i % 2 == 0 { rgb(0.14, 0.17, 0.22) } else { rgb(0.19, 0.22, 0.28) };
                el().key(format!("r{i}")).size(200.0, 24.0).shrink_by(0.0).fill(c)
            }));
        col().size(200.0, 200.0).child(vp.scroll_bar_styled(style))
    }
    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.set_system_scroll_bars(ScrollBars::WhenScrolling);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    // Trigger one precise scroll pulse and let the 200 ms Blend::Merge CSS_FADE finish into the
    // 800 ms Mode::Waiting hold plateau without restarting the fade-in tween every frame.
    rt.wheel_event(WheelEvent::new(0.0, -32.0).at(60.0, 60.0).precise(true).notch(false));
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
        if rt.core().scene.store().running() && rt.core().scene.store().waiting_until().is_some() {
            break;
        }
    }
    let mut plateau_hits = 0usize;
    let mut saw_waiting = false;
    for _ in 0..20 {
        let gen0 = rt.core().tree.build_gen;
        rt.wheel_event(WheelEvent::new(0.0, -12.0).at(60.0, 60.0).precise(true).notch(false));
        rt.frame(1.0 / 60.0);
        if rt.core().scene.store().running() && rt.core().scene.store().waiting_until().is_some() {
            saw_waiting = true;
            if rt.core().tree.build_gen == gen0 {
                plateau_hits += 1;
            }
        }
    }
    assert!(saw_waiting, "scroll_view must enter Mode::Waiting during 800 ms hold");
    assert!(plateau_hits >= 5, "expected pure scroll hits during 800 ms hold, got {plateau_hits}");

    // Advance past hold + 200 ms fade-out: exits fast path and fades to 0.0.
    let gen0 = rt.core().tree.build_gen;
    for _ in 0..100 {
        rt.frame(1.0 / 60.0);
    }
    let track_id = rt.core().tree.iter_nodes().find(|n| n.key.as_deref() == Some("scroll-bar")).unwrap().id;
    assert!(rt.core().tree.build_gen > gen0);
    assert!(rt.core().scene.presented(track_id).unwrap().opacity <= 0.001);
}

#[test]
fn xy_paired_scrollbars_and_40_idle_bars_slot_budget() {
    fn xy_view(_: &(), _: &mut Cx<()>) -> El {
        let v = ScrollBarStyle::native(rgb(0.6, 0.7, 0.8), rgb(0.9, 0.9, 1.0)).inside().always_visible();
        let h = ScrollBarStyle::native(rgb(0.6, 0.7, 0.8), rgb(0.9, 0.9, 1.0)).horizontal().inside().always_visible();
        let vp = col()
            .key("scroll")
            .size(200.0, 200.0)
            .scroll_xy()
            .child(el().key("canvas").size(1600.0, 1600.0).fill(rgb(0.15, 0.18, 0.22)));
        col().size(200.0, 200.0).child(vp.scroll_bars_xy_styled(v, h))
    }
    let mut rt = Runtime::new((), xy_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.core_mut().reduced_motion = true;
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(live_rect_count(&rt), 0);
    let mut pure_hits = 0usize;
    for _ in 0..16 {
        let gen0 = rt.core().tree.build_gen;
        rt.wheel_xy(60.0, 60.0, -10.0, -10.0);
        rt.frame(1.0 / 60.0);
        if rt.core().tree.build_gen == gen0 {
            pure_hits += 1;
        }
    }
    assert!(live_rect_count(&rt) <= 2, "XY bars must use at most 2 LiveRect slots");
    assert!(pure_hits >= 8, "expected XY pure scroll hits, got {pure_hits}");

    fn forty_idle(_: &(), _: &mut Cx<()>) -> El {
        let style = ScrollBarStyle::native(rgb(0.6, 0.7, 0.8), rgb(0.9, 0.9, 1.0)).inside().always_visible();
        col().size(400.0, 400.0).children((0..40).map(|i| {
            col()
                .key(format!("s{i}"))
                .size(400.0, 10.0)
                .scroll(ScrollSpec::default())
                .child(el().size(400.0, 100.0))
                .scroll_bar_styled(style)
        }))
    }
    let mut idle = Runtime::new((), forty_idle, (400.0, 400.0), Env::new(true, 1.0));
    idle.frame(0.0);
    idle.frame(1.0 / 60.0);
    assert_eq!(live_rect_count(&idle), 0, "40 idle scrollbars must consume 0 LiveRect slots");

    // thumb_only bar: shifted press-strip misses old y and accepts drag at new y.
    fn thumb_only_view(_: &(), _: &mut Cx<()>) -> El {
        let style = ScrollBarStyle::native(rgb(0.6, 0.7, 0.8), rgb(0.9, 0.9, 1.0))
            .inside()
            .thumb_only()
            .always_visible();
        let vp = col()
            .key("scroll")
            .size(200.0, 200.0)
            .scroll(ScrollSpec::default())
            .children((0..80).map(|i| el().key(format!("r{i}")).size(200.0, 24.0).shrink_by(0.0)));
        col().size(200.0, 200.0).child(vp.scroll_bar_styled(style))
    }
    let mut hit_rt = Runtime::new((), thumb_only_view, (200.0, 200.0), Env::new(true, 1.0));
    hit_rt.core_mut().reduced_motion = true;
    hit_rt.frame(0.0);
    hit_rt.frame(1.0 / 60.0);
    let old_thumb = find_thumb_rect(&hit_rt);
    for _ in 0..45 {
        hit_rt.wheel(60.0, 60.0, -16.0);
        hit_rt.frame(1.0 / 60.0);
    }
    let new_thumb = find_thumb_rect(&hit_rt);
    assert!(new_thumb[1] > old_thumb[1] + old_thumb[3] + 4.0, "thumb must clear old y");
    let tx = new_thumb[0] + new_thumb[2] * 0.5;
    let off0 = scroll_offset_y(&hit_rt, "scroll");
    let old_y = old_thumb[1] + 4.0;
    hit_rt.pointer_move(tx, old_y);
    hit_rt.pointer_down(tx, old_y);
    hit_rt.pointer_move(tx, old_y + 20.0);
    hit_rt.frame(1.0 / 60.0);
    hit_rt.pointer_up(tx, old_y + 20.0);
    hit_rt.frame(1.0 / 60.0);
    assert!((scroll_offset_y(&hit_rt, "scroll") - off0).abs() < 0.5, "old thumb y must miss");
    let new_y = new_thumb[1] + new_thumb[3] * 0.5;
    hit_rt.pointer_move(tx, new_y);
    hit_rt.pointer_down(tx, new_y);
    hit_rt.pointer_move(tx, new_y - 20.0);
    hit_rt.frame(1.0 / 60.0);
    hit_rt.pointer_up(tx, new_y - 20.0);
    hit_rt.frame(1.0 / 60.0);
    assert!(scroll_offset_y(&hit_rt, "scroll") < off0 - 1.0, "new thumb y must drag");
}
