use super::*;


#[test]
fn text_inside_a_scale_draws_at_that_size() {
    #[derive(Clone, Copy, PartialEq)]
    enum How { Static, Live, Press }
    struct State { k: f32, how: How, pressed: u32 }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let label = crate::el::text("Hamburgefonstiv").key("label");
        let card = el().key("card").size(200.0, 80.0).on_press(|s: &mut State| s.pressed += 1).child(label);
        let card = match s.how {
            How::Static => card.scale(s.k),
            How::Live => card.live_scale(&crate::live::Live::new(s.k)),
            How::Press => card.press_scale(s.k),
        };
        col().size(300.0, 200.0).child(card)
    }
    // Device px: the glyphs' bounding box, and whether all of them sample their atlas 1:1
    // (neither filtered atlas masks nor moving outline glyphs).
    fn glyphs(rt: &Runtime<State>) -> ([f32; 4], bool) {
        let gs: Vec<_> = rt.instances.iter().filter(|q| q.kind() == Some(crate::render::Kind::Glyph)).collect();
        assert!(gs.len() >= 10, "the label draws its glyphs");
        let b = gs.iter().fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, q| {
            [b[0].min(q.rect[0]), b[1].min(q.rect[1]), b[2].max(q.rect[0] + q.rect[2]), b[3].max(q.rect[1] + q.rect[3])]
        });
        (b, gs.iter().all(|q| q.uv[2] == 0.0 && q.radii[3] == 0.0))
    }
    let run = |k: f32, how: How| {
        let mut rt = Runtime::new(State { k, how, pressed: 0 }, view, (300.0, 200.0), Env::new(true, 2.0));
        rt.frame(0.0);
        rt.frame(1.0 / 120.0);
        rt
    };
    let (rest, _) = glyphs(&run(1.0, How::Static));
    let (w, h) = (rest[2] - rest[0], rest[3] - rest[1]);
    // The card's centre in device px, which the scale is about.
    let c = [200.0, 80.0];
    for how in [How::Static, How::Live] {
        let rt = run(0.5, how);
        let (half, crisp) = glyphs(&rt);
        let (hw, hh) = (half[2] - half[0], half[3] - half[1]);
        // Windfoil mask quads include a fixed 3–4 px vertical apron (1 px either side plus the
        // y-glide row) that does not shrink with scale, so at 0.5x `hh` sits ~2 px above `h / 2`.
        assert!((hw / w - 0.5).abs() < 0.03 && (hh - h * 0.5).abs() <= 2.5, "glyphs draw at half size: {hw}x{hh} vs {w}x{h}");
        for axis in 0..2 {
            let want = c[axis] + (rest[axis] - c[axis]) * 0.5;
            assert!((half[axis] - want).abs() < 1.5, "about the card's centre: {} vs {want}", half[axis]);
        }
        assert!(crisp, "a still scale rasterizes at the scaled size");
    }

    // Static scale needs no layout change, and hits follow the drawn rect: 50..150 x 20..60.
    let mut rt = run(0.5, How::Static);
    let card = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("card")).unwrap();
    assert_eq!(card.target, [0.0, 0.0, 200.0, 80.0], "layout keeps the unscaled size");
    assert!((card.rect[0] - 50.0).abs() < 0.05 && (card.rect[2] - 100.0).abs() < 0.05, "drawn about its centre: {:?}", card.rect);
    for (x, hit) in [(20.0, 0), (100.0, 1)] {
        rt.pointer_move(x, 40.0);
        rt.pointer_down(x, 40.0);
        rt.pointer_up(x, 40.0);
        rt.frame(1.0 / 120.0);
        assert_eq!(rt.state.pressed, hit, "a press at x {x}");
    }

    // A press scale's text shrinks too; while it springs back, it samples rest-size glyphs.
    let mut rt = run(0.9, How::Press);
    rt.pointer_move(100.0, 40.0);
    rt.pointer_down(100.0, 40.0);
    for _ in 0..30 { rt.frame(1.0 / 120.0); }
    let (held, crisp) = glyphs(&rt);
    assert!(((held[2] - held[0]) / w - 0.9).abs() < 0.02, "held text is 90%: {held:?}");
    assert!(crisp, "the held size rasterizes crisp");
    rt.pointer_up(100.0, 40.0);
    rt.frame(1.0 / 120.0);
    let (moving, crisp) = glyphs(&rt);
    let mw = (moving[2] - moving[0]) / w;
    assert!(mw > 0.9 && mw < 1.0, "springing back: {mw}");
    assert!(!crisp, "a moving scale samples its rest-size glyphs");
    for _ in 0..120 { rt.frame(1.0 / 120.0); }
    assert_eq!(glyphs(&rt), (rest, true), "back at rest exactly as before");
}

#[test]
fn nested_scales_compose_about_each_mapped_centre() {
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum How { Press, Static, ProductOfOne, ThreeLevels }
    struct State { how: How, pressed: u32 }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let leaf = el().key("c").size(40.0, 40.0).on_press(|s: &mut State| s.pressed += 1);
        let inner = match s.how {
            How::Press => leaf.press_scale(0.96),
            How::Static => leaf.scale(0.8),
            How::ProductOfOne => leaf.scale(2.0),
            How::ThreeLevels => el().key("mid").size(100.0, 100.0).items_start()
                .live_scale(&crate::live::Live::new(0.8)).child(leaf.press_scale(0.9)),
        };
        col().size(400.0, 400.0).items_start()
            .child(el().key("p").size(200.0, 200.0).items_start().scale(0.5).child(inner))
    }
    let edges = |rt: &Runtime<State>| {
        let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("c")).unwrap().rect;
        [r[0], r[1], r[0] + r[2], r[1] + r[3]]
    };
    let near = |a: [f32; 4], b: [f32; 4]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.3);
    let run = |how| {
        let mut rt = Runtime::new(State { how, pressed: 0 }, view, (400.0, 400.0), Env::new(true, 2.0));
        rt.frame(0.0);
        rt.frame(1.0 / 120.0);
        rt
    };
    let press = |rt: &mut Runtime<State>, x: f32, y: f32| {
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 120.0);
    };
    // The parent draws [50, 50, 150, 150]; the child's centre (20, 20) lands at (60, 60).
    for (how, rest, held) in [
        (How::Press, [50.0, 50.0, 70.0, 70.0], Some([50.4, 50.4, 69.6, 69.6])),
        (How::Static, [52.0, 52.0, 68.0, 68.0], None),
        // 0.5 × 2.0 is 1, but the child still moves with its parent.
        (How::ProductOfOne, [40.0, 40.0, 80.0, 80.0], None),
        // The middle level draws [50, 50, 90, 90] at 0.4, putting the child's centre at 63.
        (How::ThreeLevels, [55.0, 55.0, 71.0, 71.0], Some([55.8, 55.8, 70.2, 70.2])),
    ] {
        let mut rt = run(how);
        assert!(near(edges(&rt), rest), "{how:?} at rest: {:?} vs {rest:?}", edges(&rt));
        press(&mut rt, rest[0] - 1.0, rest[1] - 1.0);
        press(&mut rt, rest[0] + 1.0, rest[1] + 1.0);
        assert_eq!(rt.state.pressed, 1, "{how:?}: hits follow the drawn rect");
        let Some(held) = held else { continue };
        let (cx, cy) = ((rest[0] + rest[2]) * 0.5, (rest[1] + rest[3]) * 0.5);
        rt.pointer_move(cx, cy);
        rt.pointer_down(cx, cy);
        for _ in 0..30 { rt.frame(1.0 / 120.0); }
        assert!(near(edges(&rt), held), "{how:?} held: {:?} vs {held:?}", edges(&rt));
        // Still hit at its resting size: a release just inside its resting corner presses.
        rt.pointer_up(rest[2] - 0.2, rest[3] - 0.2);
        rt.frame(1.0 / 120.0);
        assert_eq!(rt.state.pressed, 2, "{how:?}: a held press hits at the resting rect");
    }
}

#[test]
fn a_changing_static_scale_keeps_the_glyph_atlas_bounded() {
    struct State { k: f32 }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(300.0, 200.0)
            .child(el().key("card").size(200.0, 80.0).scale(s.k).scale_motion(rune_motion::Curve::Instant)
                .child(crate::el::text("Hamburgefonstiv")))
    }
    let crisp = |rt: &Runtime<State>| rt.instances.iter().filter(|q| q.kind() == Some(crate::render::Kind::Glyph)).all(|q| q.uv[2] == 0.0 && q.radii[3] == 0.0);
    let mut rt = Runtime::new(State { k: 1.0 }, view, (300.0, 200.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let rest = rt.text.atlas.glyph_entries();
    // A slider or pinch: a new scale every frame, holding still now and then.
    for i in 0..1000 {
        rt.state.k = 0.5 + i as f32 * 0.0007;
        rt.invalidate();
        rt.frame(1.0 / 120.0);
        assert!(i == 0 || !crisp(&rt), "a scale changing every frame samples rest-size glyphs");
        if i % 100 == 99 { for _ in 0..30 { rt.frame(1.0 / 120.0); } }
    }
    let grown = rt.text.atlas.glyph_entries() - rest;
    assert!(grown < 1000, "1,000 scales added {grown} glyph entries (one size each would add 15,000)");
    rt.state.k = 0.75;
    rt.invalidate();
    rt.frame(1.0 / 120.0);
    assert!(!crisp(&rt));
    for _ in 0..30 { rt.frame(1.0 / 120.0); }
    assert!(crisp(&rt), "once it holds still, text rasterizes at the scale");
    assert!(!rt.frame(1.0 / 120.0), "and nothing keeps animating");
}

#[test]
fn a_held_press_scale_keeps_its_hover_and_a_scroll_cancels_it() {
    struct State { pressed: Vec<usize> }
    fn view(_: &State, _: &mut Cx<State>) -> El {
        let mut list = col().key("list").w_full();
        for i in 0..10 {
            list = list.child(el().key(format!("b{i}")).size(200.0, 40.0).hover(crate::color::oklcha(1.0, 0.0, 0.0, 0.1))
                .press_scale(0.96).on_press(move |s: &mut State| s.pressed.push(i)));
        }
        col().size(200.0, 200.0).child(col().key("scroll").size(200.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(list))
    }
    let mut rt = Runtime::new(State { pressed: Vec::new() }, view, (200.0, 200.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let id = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("b0")).unwrap().id;
    // Held at its right edge, which the shrunk row no longer covers: still hovered.
    rt.pointer_move(199.0, 20.0);
    rt.pointer_down(199.0, 20.0);
    for _ in 0..30 { rt.frame(1.0 / 120.0); }
    assert_eq!(rt.scene.get(id, P_PRESS_SCALE), Some(0.96));
    assert_eq!(rt.scene.get(id, P_HOVER), Some(1.0), "the held row keeps its highlight");
    rt.pointer_up(199.0, 20.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.state.pressed, [0]);

    // Scrolling under a held press cancels it: the row lets go, and the release presses nothing.
    for _ in 0..60 { rt.frame(1.0 / 120.0); }
    rt.pointer_move(100.0, 20.0);
    rt.pointer_down(100.0, 20.0);
    for _ in 0..10 { rt.frame(1.0 / 120.0); }
    assert!(rt.scene.get(id, P_PRESS_SCALE).unwrap() < 0.97, "held");
    rt.wheel(100.0, 100.0, -120.0);
    for _ in 0..60 { rt.frame(1.0 / 120.0); }
    assert!((rt.scene.get(id, P_PRESS_SCALE).unwrap() - 1.0).abs() < 1e-3, "the scrolled-away row springs back");
    rt.pointer_up(100.0, 20.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.state.pressed, [0], "a scroll cancels the press");
    // A fling does too.
    rt.pointer_move(100.0, 20.0);
    rt.pointer_down(100.0, 20.0);
    rt.fling(100.0, 100.0, 600.0);
    rt.pointer_up(100.0, 20.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.state.pressed, [0]);
}

#[test]
fn press_scale_shrinks_while_held_and_springs_back() {
    struct State { pressed: u32, reduced: bool }
    fn view(s: &State, cx: &mut Cx<State>) -> El {
        cx.reduced_motion(s.reduced);
        col().size(200.0, 200.0).child(el().key("tile").size(100.0, 100.0).press_scale(0.96)
            .on_press(|s: &mut State| s.pressed += 1)
            .child(el().key("dot").size(10.0, 10.0)))
    }
    fn info(rt: &Runtime<State>, key: &str) -> ElementInfo {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap()
    }
    let settle = |rt: &mut Runtime<State>| for _ in 0..90 { rt.frame(1.0 / 120.0); };
    let mut rt = Runtime::new(State { pressed: 0, reduced: false }, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let rest = info(&rt, "tile");
    assert_eq!(rest.scale, 1.0);
    // Near the right edge, which the shrunken tile no longer covers.
    rt.pointer_move(99.0, 50.0);
    rt.pointer_down(99.0, 50.0);
    settle(&mut rt);
    let held = info(&rt, "tile");
    assert!((held.scale - 0.96).abs() < 1e-4, "held scale {}", held.scale);
    assert_eq!(held.target, rest.target, "layout keeps the resting size");
    assert!((held.rect[0] - 2.0).abs() < 0.05 && (held.rect[2] - 96.0).abs() < 0.05, "shrinks about its centre: {:?}", held.rect);
    assert!((info(&rt, "dot").scale - 0.96).abs() < 1e-4, "children shrink with it");
    assert!(rt.pointer.press_inside(), "a press near the edge stays inside the resting rect");
    rt.pointer_move(150.0, 50.0);
    settle(&mut rt);
    assert!((info(&rt, "tile").scale - 1.0).abs() < 1e-4, "leaving springs back");
    rt.pointer_move(99.0, 50.0);
    rt.frame(1.0 / 120.0);
    let returning = info(&rt, "tile").scale;
    assert!(returning < 1.0 && returning > 0.96, "re-entering shrinks again, from where it was: {returning}");
    settle(&mut rt);
    rt.pointer_up(99.0, 50.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.state.pressed, 1);
    let mut last = info(&rt, "tile").scale;
    assert!(last > 0.96 && last < 1.0, "the release springs, not jumps: {last}");
    let mut peak: f32 = last;
    for _ in 0..90 {
        rt.frame(1.0 / 120.0);
        let s = info(&rt, "tile").scale;
        assert!((s - last).abs() < 0.01, "no frame jumps more than 1%: {last} -> {s}");
        peak = peak.max(s);
        last = s;
    }
    assert!((last - 1.0).abs() < 1e-4, "settles at rest: {last}");
    assert!(peak > 1.0, "the release has a little bounce: {peak}");

    let mut reduced = Runtime::new(State { pressed: 0, reduced: true }, view, (200.0, 200.0), Env::new(true, 1.0));
    reduced.frame(0.0);
    reduced.pointer_move(50.0, 50.0);
    reduced.pointer_down(50.0, 50.0);
    settle(&mut reduced);
    assert_eq!(info(&reduced, "tile").scale, 1.0, "Reduce Motion turns press scale off");
}
#[test]
fn press_offset_shifts_subtree_keeps_rest_hits_cancels_on_scroll_and_respects_reduced_motion() {
    struct State {
        pressed: u32,
        reduced: bool,
        inert: bool,
        off: [f32; 2],
        custom: bool,
    }
    fn view(s: &State, cx: &mut Cx<State>) -> El {
        cx.reduced_motion(s.reduced);
        let mut btn = crate::memo("keycap", 0u32, || {
            el().size(100.0, 40.0).fill(Color::WHITE)
                .on_press(|s: &mut State| s.pressed += 1)
                .child(el().key("label").absolute(10.0, 10.0).size(40.0, 20.0).fill(Color::BLACK))
        })
        .press_offset(s.off[0], s.off[1]);
        if s.custom {
            btn = btn.press_motion(rune_motion::Curve::linear(0.1), rune_motion::Curve::linear(0.2));
        }
        if s.inert {
            btn = btn.inert();
        }
        let cached = el().key("cached").absolute(0.0, 60.0).size(100.0, 40.0).cache()
            .child(el().key("cbtn").size(100.0, 40.0).fill(Color::WHITE)
                .press_offset(0.0, 2.0)
                .press_motion(rune_motion::Anim::INSTANT, rune_motion::Anim::INSTANT)
                .on_press(|s: &mut State| s.pressed += 1));
        col().size(200.0, 200.0).child(btn).child(cached)
    }
    let info = |rt: &Runtime<State>, key: &str| {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap()
    };
    let settle = |rt: &mut Runtime<State>| for _ in 0..90 { rt.frame(1.0 / 120.0); };

    // 1. Shifts element + child while held, keeps layout target and resting hit rect, springs back.
    let mut rt = Runtime::new(State { pressed: 0, reduced: false, inert: false, off: [1.0, 4.0], custom: false }, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let rest = info(&rt, "keycap");
    let rest_child = info(&rt, "label");
    let commits = rt.stats.commits;
    // Press 1 pt from the top edge: shifting down by 4 pt moves drawn rect below y=1, but hit rect stays resting.
    rt.pointer_move(50.0, 1.0);
    rt.pointer_down(50.0, 1.0);
    settle(&mut rt);
    let held = info(&rt, "keycap");
    let held_child = info(&rt, "label");
    assert_eq!(rt.stats.commits, commits, "press_offset runs with zero commits");
    assert_eq!(held.target, rest.target, "layout keeps the resting rect");
    assert!((held.rect[0] - (rest.rect[0] + 1.0)).abs() < 0.05 && (held.rect[1] - (rest.rect[1] + 4.0)).abs() < 0.05, "element shifts while held: {:?}", held.rect);
    assert!((held_child.rect[0] - (rest_child.rect[0] + 1.0)).abs() < 0.05 && (held_child.rect[1] - (rest_child.rect[1] + 4.0)).abs() < 0.05, "subtree shifts with it: {:?}", held_child.rect);
    assert!(rt.pointer.press_inside(), "hit rect stays at rest so a top-edge press stays inside");
    // Leaving springs back to rest; re-entering shifts again.
    rt.pointer_move(180.0, 180.0);
    settle(&mut rt);
    assert!((info(&rt, "keycap").rect[1] - rest.rect[1]).abs() < 0.05);
    rt.pointer_move(50.0, 1.0);
    settle(&mut rt);
    assert!((info(&rt, "keycap").rect[1] - (rest.rect[1] + 4.0)).abs() < 0.05);
    rt.pointer_up(50.0, 1.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.state.pressed, 1);
    settle(&mut rt);
    assert!((info(&rt, "keycap").rect[1] - rest.rect[1]).abs() < 0.05);
    assert!(!rt.animating, "idle window sleeps once press_offset settles");

    // 2. Memo reuse invalidates when press_offset changes, and (0, 0) / NaN removes it.
    rt.update(|s, _| { s.off = [0.0, 8.0]; s.custom = true; });
    rt.frame(0.0);
    rt.pointer_move(50.0, 20.0);
    rt.pointer_down(50.0, 20.0);
    rt.frame(0.0);
    rt.frame(0.05);
    let mid_down = info(&rt, "keycap").rect[1] - rest.rect[1];
    assert!((mid_down - 4.0).abs() < 0.5, "press_motion linear 0.1s down midpoint ~4.0, got {mid_down}");
    rt.frame(0.1);
    assert!((info(&rt, "keycap").rect[1] - (rest.rect[1] + 8.0)).abs() < 0.05);
    rt.pointer_up(50.0, 20.0);
    rt.frame(0.0);
    rt.frame(0.1);
    let mid_up = info(&rt, "keycap").rect[1] - rest.rect[1];
    assert!((mid_up - 4.0).abs() < 0.5, "press_motion linear 0.2s up midpoint ~4.0, got {mid_up}");
    rt.frame(0.15);
    assert!((info(&rt, "keycap").rect[1] - rest.rect[1]).abs() < 0.05);
    for off in [[0.0, 0.0], [f32::NAN, 2.0], [2.0, f32::INFINITY]] {
        rt.update(|s, _| s.off = off);
        rt.frame(0.0);
        rt.pointer_down(50.0, 20.0);
        settle(&mut rt);
        assert_eq!(info(&rt, "keycap").rect[1], rest.rect[1], "non-finite or zero press_offset {off:?} is a no-op");
        rt.pointer_up(50.0, 20.0);
        settle(&mut rt);
    }

    // 3. Cached subtree invalidates when instant press_offset changes.
    let cache_sig = |rt: &Runtime<State>| -> [u32; 4] {
        rt.instances.iter()
            .find(|i| i.kind() == Some(crate::render::Kind::Layer) && i.params[3] == 1.0)
            .expect("cached layer marker")
            .uv.map(f32::to_bits)
    };
    let sig_rest = cache_sig(&rt);
    rt.pointer_move(50.0, 80.0);
    rt.pointer_down(50.0, 80.0);
    rt.frame(1.0 / 120.0);
    assert_ne!(cache_sig(&rt), sig_rest, ".cache() invalidates on instant press_offset");
    rt.pointer_up(50.0, 80.0);
    rt.frame(1.0 / 120.0);

    // 4. Inert and Reduce Motion both disable press_offset.
    rt.update(|s, _| { s.off = [0.0, 4.0]; s.inert = true; });
    rt.frame(0.0);
    rt.pointer_move(50.0, 20.0);
    rt.pointer_down(50.0, 20.0);
    settle(&mut rt);
    assert_eq!(info(&rt, "keycap").rect[1], rest.rect[1], "inert element ignores press_offset");
    rt.pointer_up(50.0, 20.0);
    rt.update(|s, _| { s.inert = false; s.reduced = true; });
    rt.frame(0.0);
    rt.pointer_move(50.0, 20.0);
    rt.pointer_down(50.0, 20.0);
    settle(&mut rt);
    assert_eq!(info(&rt, "keycap").rect[1], rest.rect[1], "Reduce Motion turns press_offset off");
    rt.pointer_up(50.0, 20.0);

    // 5. Scrolling under a held press cancels press_offset.
    fn scroll_view(_: &(), _: &mut Cx<()>) -> El {
        let list = col().key("list").w_full().children((0..10).map(|i| {
            el().key(format!("b{i}")).size(200.0, 40.0).press_offset(0.0, 3.0).on_press(|_: &mut ()| {})
        }));
        col().size(200.0, 200.0).child(col().key("scroll").size(200.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(list))
    }
    let mut srt = Runtime::new((), scroll_view, (200.0, 200.0), Env::new(true, 1.0));
    srt.frame(0.0);
    let id = srt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("b0")).unwrap().id;
    srt.pointer_move(100.0, 20.0);
    srt.pointer_down(100.0, 20.0);
    for _ in 0..30 { srt.frame(1.0 / 120.0); }
    assert!((srt.scene.get(id, P_PRESS_OY).unwrap_or(0.0) - 3.0).abs() < 0.05);
    srt.wheel(100.0, 100.0, -120.0);
    for _ in 0..60 { srt.frame(1.0 / 120.0); }
    assert!(srt.scene.get(id, P_PRESS_OY).unwrap_or(0.0).abs() < 0.05, "scroll cancels press_offset");
}

/// A picture with one side set takes the other from its image, as SwiftUI's
/// `.resizable().aspectRatio(contentMode:)` does; both sides set keep the box.
#[test]
fn a_picture_with_one_side_sizes_the_other_from_its_image() {
    use crate::Pixels;
    use crate::SurfaceFit::{Fill, Fit};
    fn view(p: &Pixels, _: &mut Cx<Pixels>) -> El {
        crate::col().w(240.0).items_start()
            .child(el().key("w").w(120.0).pixels(p))
            .child(el().key("h").h(30.0).pixels_fit(p, Fit))
            .child(el().key("full").w_full().pixels_fit(p, Fill))
            .child(el().key("box").size(100.0, 100.0).pixels_fit(p, Fit))
            .child(el().key("neither").pixels(p))
            .child(el().key("explicit").w(120.0).aspect_ratio(4.0).pixels(p))
            .child(el().key("plain").h(25.0).aspect_ratio(2.0))
    }
    let size = |rt: &Runtime<Pixels>, key: &str| {
        let e = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap();
        [e.target[2], e.target[3]]
    };
    let px = Pixels::new();
    let mut rt = Runtime::new(px.clone(), view, (240.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(size(&rt, "w"), [120.0, 0.0], "an empty (still decoding) image has no ratio yet");
    assert_eq!(size(&rt, "explicit"), [120.0, 30.0]);
    assert_eq!(size(&rt, "plain"), [50.0, 25.0], "any box can set a ratio");

    // The image arrives without the view re-running, as a decode completing does.
    px.set(4, 2, vec![255; 4 * 4 * 2]);
    rt.frame(1.0 / 120.0);
    assert_eq!(size(&rt, "w"), [120.0, 60.0]);
    assert_eq!(size(&rt, "h"), [60.0, 30.0]);
    assert_eq!(size(&rt, "full"), [240.0, 120.0]);
    assert_eq!(size(&rt, "box"), [100.0, 100.0], "a fixed box keeps its size and letterboxes");
    assert_eq!(size(&rt, "neither"), [0.0, 0.0], "a picture with no side set is unchanged");
    assert_eq!(size(&rt, "explicit"), [120.0, 30.0], "an explicit ratio wins");
    assert!(!rt.elements().iter().any(|e| e.moving), "the new shape lands without animating");

    px.set(2, 4, vec![255; 4 * 2 * 4]);
    rt.frame(1.0 / 120.0);
    assert_eq!(size(&rt, "w"), [120.0, 240.0], "a stream that changes shape relays out");
    let commits = rt.commit.commits;
    for _ in 0..4 { rt.frame(1.0 / 120.0); }
    assert_eq!(rt.commit.commits, commits, "an unchanged image costs no commits");

    // The image lands on a frame that also re-runs the view (`Pixels::set`, then the
    // handle's `update`, or a hover that frame): it still appears at its size.
    let px = Pixels::new();
    let mut rt = Runtime::new(px.clone(), view, (240.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    px.set(4, 2, vec![255; 4 * 4 * 2]);
    rt.invalidate();
    rt.frame(1.0 / 120.0);
    let w = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("w")).unwrap();
    assert_eq!((w.rect[3], w.target[3]), (60.0, 60.0), "drawn at its size, not springing open");
    assert!(!w.moving);
}

/// A decode or stream landing after this frame read the picture's size still gets a frame
/// that sizes it, though the frame latched live values after the set.
#[test]
fn a_picture_set_mid_frame_wakes_another_frame_to_size_it() {
    use crate::Pixels;
    fn view(p: &Pixels, _: &mut Cx<Pixels>) -> El {
        col().w(240.0).items_start().child(el().key("w").w(120.0).pixels(p))
    }
    let height = |rt: &Runtime<Pixels>| rt.elements().into_iter().find(|e| e.key.as_deref() == Some("w")).unwrap().target[3];
    let px = Pixels::new();
    let mut rt = Runtime::new(px.clone(), view, (240.0, 600.0), Env::new(true, 1.0));
    let wakes = counting_waker(&mut rt);
    rt.frame(0.0);
    assert_eq!(height(&rt), 0.0);

    let set = px.clone();
    MID_FRAME.with(|hook| *hook.borrow_mut() = Some(Box::new(move || set.set(4, 2, vec![255; 4 * 4 * 2]))));
    assert!(!rt.frame(1.0 / 120.0));
    assert_eq!(wakes.load(std::sync::atomic::Ordering::Relaxed), 1);
    assert!(rt.live_pending(), "the set's wake outlives the frame it landed in");
    rt.frame(1.0 / 120.0);
    assert_eq!(height(&rt), 60.0);
    assert!(!rt.live_pending());
}

fn counting_waker<S: 'static>(rt: &mut Runtime<S>) -> Arc<std::sync::atomic::AtomicUsize> {
    let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = wakes.clone();
    rt.set_live_waker(Arc::new(move || { count.fetch_add(1, std::sync::atomic::Ordering::Relaxed); }));
    wakes
}

#[test]
fn a_picture_removed_outright_stops_waking_in_the_frame_that_removes_it() {
    use crate::Pixels;
    fn view(s: &(Pixels, bool), _: &mut Cx<(Pixels, bool)>) -> El {
        let root = el().size(8.0, 8.0);
        if s.1 { root.child(el().key("pic").size(4.0, 4.0).pixels(&s.0)) } else { root }
    }
    let px = Pixels::new();
    let mut rt = Runtime::new((px.clone(), true), view, (8.0, 8.0), Env::new(true, 1.0));
    let wakes = counting_waker(&mut rt);
    rt.frame(0.0);
    rt.update(|s, tx| { s.1 = false; tx.settle(); });
    let set = px.clone();
    MID_FRAME.with(|hook| *hook.borrow_mut() = Some(Box::new(move || set.set(1, 1, vec![255; 4]))));
    rt.frame(0.0);
    assert_eq!(wakes.load(std::sync::atomic::Ordering::Relaxed), 0, "unmounted before the set");
    assert!(!rt.live_pending());
}

/// Everything an exit still draws keeps updating: an exiting picture and a picture inside
/// an exiting element both wake until the exit ends.
#[test]
fn pictures_in_an_exit_wake_until_it_ends() {
    use crate::Pixels;
    use std::sync::atomic::Ordering::Relaxed;
    type State = (Pixels, Pixels, bool);
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let root = el().size(20.0, 20.0);
        if !s.2 { return root; }
        root.child(el().key("direct").size(4.0, 4.0).pixels(&s.0).transition(Transition::opacity()))
            .child(el().key("card").size(8.0, 8.0).transition(Transition::opacity())
                .child(el().key("child").size(4.0, 4.0).pixels(&s.1)))
    }
    let (direct, child) = (Pixels::new(), Pixels::new());
    let mut rt = Runtime::new((direct.clone(), child.clone(), true), view, (20.0, 20.0), Env::new(true, 1.0));
    let wakes = counting_waker(&mut rt);
    rt.frame(0.0);
    rt.update(|s, _| s.2 = false);
    assert!(rt.frame(0.0), "the exit runs");
    direct.set(1, 1, vec![1; 4]);
    assert_eq!(wakes.load(Relaxed), 1, "an exiting picture wakes");
    rt.frame(1.0 / 120.0);
    child.set(1, 1, vec![1; 4]);
    assert_eq!(wakes.load(Relaxed), 2, "a picture inside an exiting element wakes");
    for _ in 0..240 { if !rt.frame(1.0 / 120.0) { break; } }
    assert!(!rt.elements().iter().any(|e| e.key.as_deref() == Some("child")), "the exit ended");
    direct.set(1, 1, vec![2; 4]);
    child.set(1, 1, vec![2; 4]);
    assert_eq!(wakes.load(Relaxed), 2, "gone pictures stay asleep");
    assert!(!rt.live_pending());
}

#[test]
fn pixels_fit_source_point_matches_emitted_instances_and_cpu_rasterizer() {
    use crate::render::cpu_boot::{Scene, Target, paint};
    use crate::{Align, ImageFilter, Pixels, SurfaceFit, SurfacePlace, Tx};

    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);

    // 1. Emitted KIND_IMAGE rect matches placement_scaled across scales, modes, anchors, and unscaled.
    let wide = Pixels::new();
    wide.set(15, 5, [200, 100, 50, 255].repeat(15 * 5));
    const ORIGIN: [f32; 2] = [8.0, 12.0];
    const ELEM: [f32; 2] = [20.0, 20.0];
    for scale in [1.0f32, 1.25, 1.5, 2.0] {
        for fit in [SurfaceFit::Fit, SurfaceFit::Fill] {
            for place in [
                SurfacePlace::CENTRED,
                SurfacePlace::anchored(Align::Start, Align::End),
                SurfacePlace::anchored(Align::End, Align::Start),
                SurfacePlace::CENTRED.with_unscaled(true),
            ] {
                let mut rt = Runtime::new(
                    (wide.clone(), fit, place),
                    |(px, fit, place), _| {
                        el().size(64.0, 64.0).child(
                            el().absolute(ORIGIN[0], ORIGIN[1])
                                .size(ELEM[0], ELEM[1])
                                .pixels_fit(px, *fit)
                                .surface_anchor(place.anchor[0], place.anchor[1])
                                .surface_unscaled(place.unscaled)
                                .image_filter(ImageFilter::Nearest),
                        )
                    },
                    (64.0, 64.0),
                    Env::new(true, scale),
                );
                rt.frame(0.0);
                let inst = rt
                    .instances
                    .iter()
                    .find(|q| q.kind() == Some(crate::render::Kind::Image))
                    .expect("expected KIND_IMAGE instance");
                let (want_rect, _) = fit
                    .placement_scaled(place, ELEM, wide.size(), scale)
                    .expect("valid placement");
                let got_local = [
                    inst.rect[0] / scale - ORIGIN[0],
                    inst.rect[1] / scale - ORIGIN[1],
                    inst.rect[2] / scale,
                    inst.rect[3] / scale,
                ];
                for k in 0..4 {
                    assert!(
                        (got_local[k] - want_rect[k]).abs() < 1e-4,
                        "scale={scale} fit={fit:?} place={place:?} rect[{k}]: got {}, want {}",
                        got_local[k],
                        want_rect[k],
                    );
                }
            }
        }
    }

    // 2. Per-pixel CPU rasterizer parity on odd-ratio snapped Fit (letterbox & pillarbox) and unscaled.
    let cases = [
        (SurfaceFit::Fit, SurfacePlace::CENTRED, (9u32, 3u32), [10.0f32, 10.0], 1.0f32),
        (SurfaceFit::Fit, SurfacePlace::CENTRED, (9, 3), [10.0, 10.0], 2.0),
        (SurfaceFit::Fit, SurfacePlace::anchored(Align::Start, Align::End), (3, 9), [10.0, 10.0], 1.0),
        (SurfaceFit::Fit, SurfacePlace::CENTRED.with_unscaled(true), (5, 3), [10.0, 10.0], 1.0),
        (SurfaceFit::Fit, SurfacePlace::CENTRED.with_unscaled(true), (5, 3), [8.0, 8.0], 2.0),
    ];
    let bg = [0u8, 0, 0, 255];
    for (fit, place, (iw, ih), size_pt, scale) in cases {
        let mut rgba = Vec::with_capacity((iw * ih * 4) as usize);
        for y in 0..ih {
            for x in 0..iw {
                rgba.extend_from_slice(&[(x * 23 + 17) as u8, (y * 29 + 31) as u8, 211, 255]);
            }
        }
        let px = Pixels::from_rgba(iw, ih, rgba);
        let mut rt = Runtime::new(
            (px, fit, place, size_pt),
            |(px, fit, place, size_pt), _| {
                el().size(size_pt[0], size_pt[1])
                    .pixels_fit(px, *fit)
                    .surface_anchor(place.anchor[0], place.anchor[1])
                    .surface_unscaled(place.unscaled)
                    .image_filter(ImageFilter::Nearest)
            },
            (size_pt[0], size_pt[1]),
            Env::new(true, scale),
        );
        rt.set_srgb_blend(true);
        rt.frame(0.0);
        let (pw, ph) = ((size_pt[0] * scale).round() as u32, (size_pt[1] * scale).round() as u32);
        let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (pw, ph), [0.0, 0.0, 0.0, 1.0])
            .srgb_blend(true).spatial_nodes(rt.spatial_nodes());
        let mut buf = vec![0u8; (pw * ph * 4) as usize];
        paint(&scene, &mut Target::new(&mut buf, pw, ph), 1).expect("cpu_boot paint succeeds");

        for py in 0..ph {
            for px_i in 0..pw {
                let off = ((py * pw + px_i) * 4) as usize;
                // cpu_boot::Target stores pixels in BGRA byte order.
                let drawn = [buf[off + 2], buf[off + 1], buf[off], buf[off + 3]];
                let logical_pt = [(px_i as f32 + 0.5) / scale, (py as f32 + 0.5) / scale];
                match fit.source_point_scaled(place, size_pt, (iw, ih), logical_pt, scale) {
                    None => assert_eq!(
                        drawn, bg,
                        "expected letterbox bg at ({px_i},{py}) scale={scale} place={place:?} img=({iw},{ih})",
                    ),
                    Some([sx, sy]) => {
                        let tx = (sx.floor() as u32).min(iw - 1);
                        let ty = (sy.floor() as u32).min(ih - 1);
                        let want = [(tx * 23 + 17) as u8, (ty * 29 + 31) as u8, 211, 255];
                        assert_eq!(
                            drawn, want,
                            "texel mismatch at ({px_i},{py}) -> ({sx},{sy}) = ({tx},{ty}) scale={scale} place={place:?}",
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn pixels_fit_exact_aspect_covers_snapped_box_without_slivers_or_jitter() {
    use crate::{Color, Live, Pixels, SurfaceFit, Tx};

    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);

    // 1. Exact #4420 repro: 16:9 image pinned inside a 590 x 331.875 box at (8.0, 117.6), 1x.
    let px_16_9 = Pixels::from_rgba(16, 9, [240, 80, 40, 255].repeat(16 * 9));
    let mut rt = Runtime::new(
        px_16_9.clone(),
        |px, _| {
            el().size(800.0, 600.0).child(
                el().absolute(8.0, 117.6)
                    .size(590.0, 331.875)
                    .fill(Color::BLACK)
                    .child(
                        el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                            .pixels_fit(px, SurfaceFit::Fit),
                    ),
            )
        },
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let box_rect = rt.instances.iter().find(|q| q.kind() == Some(crate::render::Kind::Rect) && q.fill[3] > 0.0).unwrap().rect;
    let img_rect = rt.instances.iter().find(|q| q.kind() == Some(crate::render::Kind::Image)).unwrap().rect;
    assert_eq!(box_rect, [8.0, 118.0, 590.0, 331.0]);
    assert_eq!(img_rect, box_rect, "16:9 image must cover snapped box with no left/right slivers");

    // 2. Sweep fractional DPI scales, odd logical sizes, pan offsets, and zoom factors: zero slivers.
    struct Board {
        px: Pixels,
        rect: Live<[f32; 4]>,
    }
    fn board_view(s: &Board, _: &mut Cx<Board>) -> El {
        el().size(1200.0, 900.0)
            .child(
                el().key("bg")
                    .absolute(0.0, 0.0)
                    .size(100.0, 100.0)
                    .live_rect(&s.rect)
                    .fill(Color::BLACK),
            )
            .child(
                el().key("img")
                    .absolute(0.0, 0.0)
                    .size(100.0, 100.0)
                    .live_rect(&s.rect)
                    .pixels_fit(&s.px, SurfaceFit::Fit),
            )
    }
    let px_odd = Pixels::from_rgba(31, 13, [40, 200, 120, 255].repeat(31 * 13));
    for (px, iw, ih) in [(px_16_9.clone(), 16.0f32, 9.0f32), (px_odd, 31.0, 13.0)] {
        for scale in [1.0f32, 1.25, 1.5, 1.75, 2.0] {
            let live = Live::new([8.0, 117.6, 590.0, 590.0 * ih / iw]);
            let mut rt = Runtime::new(
                Board { px: px.clone(), rect: live.clone() },
                board_view,
                (1200.0, 900.0),
                Env::new(true, scale),
            );
            for (i, w) in [17.0f32, 55.5, 101.3, 199.7, 333.0, 590.0, 591.0].into_iter().enumerate() {
                let h = w * ih / iw;
                for step in 0..8 {
                    let x = 7.0 + step as f32 * 0.13 + i as f32 * 0.07;
                    let y = 11.0 + ((step * 3 + 1) % 8) as f32 * 0.13;
                    live.set([x, y, w, h]);
                    rt.frame(1.0 / 60.0);
                    let bg = rt.instances.iter().find(|q| q.kind() == Some(crate::render::Kind::Rect) && q.fill[3] > 0.0).unwrap().rect;
                    let im = rt.instances.iter().find(|q| q.kind() == Some(crate::render::Kind::Image)).unwrap().rect;
                    assert_eq!(
                        im, bg,
                        "sliver at scale={scale} aspect=({iw}x{ih}) pos=({x},{y}) size=({w},{h}): bg={bg:?} im={im:?}",
                    );
                }
            }
        }
    }

    // 3. Genuinely letterboxed 16:9 image inside a 4:3 box panning horizontally: constant height, no width sliver.
    let live = Live::new([10.0, 20.0, 589.4, 442.05]);
    let mut rt = Runtime::new(
        Board { px: px_16_9, rect: live.clone() },
        board_view,
        (1200.0, 900.0),
        Env::new(true, 1.0),
    );
    let mut widths_seen = (false, false);
    for step in 0..10 {
        live.set([10.0 + step as f32 * 0.1, 20.0, 589.4, 442.05]);
        rt.frame(1.0 / 60.0);
        let bg = rt.instances.iter().find(|q| q.kind() == Some(crate::render::Kind::Rect) && q.fill[3] > 0.0).unwrap().rect;
        let im = rt.instances.iter().find(|q| q.kind() == Some(crate::render::Kind::Image)).unwrap().rect;
        widths_seen.0 |= bg[2] == 589.0;
        widths_seen.1 |= bg[2] == 590.0;
        assert_eq!(im[0], bg[0], "step {step}: unexpected left pillarbox");
        assert_eq!(im[2], bg[2], "step {step}: unexpected right pillarbox");
        assert_eq!(im[3], 332.0, "step {step}: letterboxed height jittered during horizontal pan: {im:?}");
    }
    assert_eq!(widths_seen, (true, true), "pan must exercise both 589 px and 590 px snapped widths");
}

#[test]
fn unit_scale_odd_overflow_renders_crisp_texels_while_scaled_fill_stays_exact() {
    use crate::render::cpu_boot::{Scene, Target, paint};
    use crate::render::{Kind, shader_consts};
    use crate::{Color, Pixels, SurfaceFit, SurfacePlace};

    // 1-texel-wide vertical black/white stripes (160x96) and horizontal stripes (96x160).
    let mut v_rgba = Vec::with_capacity(160 * 96 * 4);
    for _y in 0..96 {
        for x in 0..160 {
            let v = if x % 2 == 0 { 255u8 } else { 0u8 };
            v_rgba.extend_from_slice(&[v, v, v, 255]);
        }
    }
    let v_stripes = Pixels::from_rgba(160, 96, v_rgba);

    let mut h_rgba = Vec::with_capacity(96 * 160 * 4);
    for y in 0..160 {
        let v = if y % 2 == 0 { 255u8 } else { 0u8 };
        for _x in 0..96 {
            h_rgba.extend_from_slice(&[v, v, v, 255]);
        }
    }
    let h_stripes = Pixels::from_rgba(96, 160, h_rgba);

    // 1. Default Linear filter with odd overflow at 1:1 (both unscaled and Fill at scale 1):
    // every pixel must be pure black (0) or pure white (255), never blended grey (128), and
    // each instance must stay on the direct 1:1 unit-aligned path (not IMAGE_WRAP_EXTEND).
    let cases: [(&str, Pixels, [f32; 2], SurfaceFit, bool); 4] = [
        ("unscaled-odd-x", v_stripes.clone(), [41.0, 40.0], SurfaceFit::Fit, true),
        ("unscaled-even-x", v_stripes.clone(), [40.0, 40.0], SurfaceFit::Fit, true),
        ("fill-1x-odd-x", v_stripes.clone(), [41.0, 96.0], SurfaceFit::Fill, false),
        ("unscaled-odd-y", h_stripes, [40.0, 41.0], SurfaceFit::Fit, true),
    ];
    for (label, px, size, fit, unscaled) in cases {
        let (pw, ph) = (size[0] as u32, size[1] as u32);
        let mut rt = Runtime::new(
            (px.clone(), size, fit, unscaled),
            |(p, size, fit, unscaled), _| {
                el().size(size[0], size[1])
                    .fill(Color::BLACK)
                    .pixels_fit(p, *fit)
                    .surface_unscaled(*unscaled)
            },
            (size[0], size[1]),
            Env::new(true, 1.0),
        );
        rt.set_srgb_blend(true);
        rt.frame(0.0);

        let inst = rt
            .instances
            .iter()
            .find(|q| q.kind() == Some(Kind::Image))
            .unwrap_or_else(|| panic!("{label}: missing KIND_IMAGE instance"));
        assert_ne!(
            inst.params[3] as u32,
            shader_consts::IMAGE_WRAP_EXTEND,
            "{label}: 1:1 cropped image must not route through sub-texel IMAGE_WRAP_EXTEND",
        );
        assert!(
            rune_paint::is_unit_aligned_image(inst),
            "{label}: 1:1 cropped image must qualify for unit-aligned single-tap promotion: {inst:?}",
        );

        let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (pw, ph), [0.0, 0.0, 0.0, 1.0])
            .srgb_blend(true)
            .spatial_nodes(rt.spatial_nodes());
        let mut buf = vec![0u8; (pw * ph * 4) as usize];
        paint(&scene, &mut Target::new(&mut buf, pw, ph), 1).expect("cpu_boot paint succeeds");

        let place = SurfacePlace::CENTRED.with_unscaled(unscaled);
        let img_sz = px.size();
        for y in 0..ph {
            for x in 0..pw {
                let off = ((y * pw + x) * 4) as usize;
                let r = buf[off + 2];
                assert!(
                    r == 0 || r == 255,
                    "{label}: blurred grey pixel {r} at ({x}, {y})",
                );
                let [sx, sy] = fit
                    .source_point(place, size, img_sz, [x as f32 + 0.5, y as f32 + 0.5])
                    .expect("inside visible box");
                let coord = if label == "unscaled-odd-y" { sy.floor() as u32 } else { sx.floor() as u32 };
                let want = if coord % 2 == 0 { 255u8 } else { 0u8 };
                assert_eq!(r, want, "{label}: pixel ({x}, {y}) disagrees with source_point ({sx}, {sy})");
            }
        }
    }

    // 2. Large odd-width image (3999x8) unscaled in 41x8 still lands on the direct whole-texel path
    // despite f32 round-trip rounding on normalized crop coordinates.
    let big = Pixels::from_rgba(3999, 8, [200, 100, 50, 255].repeat(3999 * 8));
    let mut rt_big = Runtime::new(
        big,
        |p, _| el().size(41.0, 8.0).pixels_fit(p, SurfaceFit::Fit).surface_unscaled(true),
        (41.0, 8.0),
        Env::new(true, 1.0),
    );
    rt_big.frame(0.0);
    let big_inst = rt_big
        .instances
        .iter()
        .find(|q| q.kind() == Some(Kind::Image))
        .expect("missing large KIND_IMAGE");
    assert_ne!(
        big_inst.params[3] as u32,
        shader_consts::IMAGE_WRAP_EXTEND,
        "large 1:1 odd-width image must stay on direct whole-texel path",
    );

    // 3. Scaled `SurfaceFit::Fill` (2x: 160x96 in 41x192 -> 69.75 texel origin) keeps exact
    // sub-texel crop routing via `IMAGE_WRAP_EXTEND` (#12413).
    let mut rt_scaled = Runtime::new(
        v_stripes,
        |p, _| el().size(41.0, 192.0).pixels_fit(p, SurfaceFit::Fill),
        (41.0, 192.0),
        Env::new(true, 1.0),
    );
    rt_scaled.frame(0.0);
    let scaled_inst = rt_scaled
        .instances
        .iter()
        .find(|q| q.kind() == Some(Kind::Image))
        .expect("missing scaled KIND_IMAGE");
    assert_eq!(
        scaled_inst.params[3] as u32,
        shader_consts::IMAGE_WRAP_EXTEND,
        "scaled fractional Fill crop must keep sub-texel IMAGE_WRAP_EXTEND path",
    );
}
