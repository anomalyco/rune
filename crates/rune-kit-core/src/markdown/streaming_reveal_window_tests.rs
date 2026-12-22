//! Regression tests for `32 -> 33` streaming reveal stability (non-windowed blocks/lists and
//! windowed `vblocks`/`vrows` promotion) and deferred `math::collect` / readiness-version
//! propagation through lazily built windowed Markdown blocks and GFM table rows.

use std::fmt::Write as _;

use rune::render::{Instance, Kind};
use rune::{Cx, ElementInfo, Env, Runtime, ScrollSpec};

use super::*;

#[cfg(all(feature = "math", not(all(target_arch = "wasm32", target_os = "unknown"))))]
const INLINE_MATH_SIZE: f32 = 1.1 / 1.21;

const DT: f64 = 1.0 / 60.0;

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    for _ in 0..180 {
        if !rt.frame(DT) {
            break;
        }
    }
}

fn find_key<S: 'static>(rt: &Runtime<S>, key: &str) -> ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element with key {key:?}"))
}

fn screen_rect<S>(rt: &Runtime<S>, g: &Instance) -> [f32; 4] {
    let off = rt.spatial_nodes().get(usize::from(g.spatial_id())).map_or([0.0; 2], |n| n.offset);
    [g.rect[0] + off[0], g.rect[1] + off[1], g.rect[2], g.rect[3]]
}

fn quads_in_rect<S: 'static>(rt: &Runtime<S>, kind: Kind, rect: [f32; 4]) -> Vec<f32> {
    let [rx, ry, rw, rh] = rect;
    rt.instances
        .iter()
        .filter_map(|q| {
            if q.kind() != Some(kind) || q.rect[2] <= 0.0 || q.rect[3] <= 0.0 {
                return None;
            }
            let r = screen_rect(rt, q);
            let cx = r[0] + r[2] * 0.5;
            let cy = r[1] + r[3] * 0.5;
            ((rx - 1.0..=rx + rw + 1.0).contains(&cx) && (ry - 1.0..=ry + rh + 1.0).contains(&cy))
                .then_some(q.fill[3])
        })
        .collect()
}

fn assert_rect_opaque<S: 'static>(rt: &Runtime<S>, kind: Kind, rect: [f32; 4], label: &str) {
    let alphas = quads_in_rect(rt, kind, rect);
    assert!(!alphas.is_empty(), "{label}: expected visible {kind:?} quads inside {rect:?}");
    assert!(
        alphas.iter().all(|&a| a > 0.99),
        "{label}: expected all {kind:?} alphas == 1.0, got {alphas:?}",
    );
}

fn assert_enters_then_settles_opaque<S: 'static>(rt: &mut Runtime<S>, key: &str, label: &str) {
    let alphas = quads_in_rect(rt, Kind::Glyph, find_key(rt, key).rect);
    assert!(
        alphas.is_empty() || alphas.iter().any(|&a| a < 0.99),
        "{label}: expected newly appended element to be entering (< 1.0), got {alphas:?}",
    );
    for _ in 0..180 {
        if !rt.frame(DT) {
            break;
        }
    }
    let settled = find_key(rt, key);
    assert!(!settled.revealing, "{label}: expected reveal to finish after settling");
    assert_rect_opaque(rt, Kind::Glyph, settled.rect, &format!("{label}-settled"));
}

fn make_paras(count: usize) -> String {
    let mut out = String::new();
    for i in 0..count {
        if i > 0 {
            out.push_str("\n\n");
        }
        write!(out, "Paragraph {i:02} steady words.").unwrap();
    }
    out
}

fn make_list(count: usize) -> String {
    let mut out = String::new();
    for i in 0..count {
        if i > 0 {
            out.push('\n');
        }
        write!(out, "- Item {i:02} steady words.").unwrap();
    }
    out
}

fn make_table(rows: usize) -> String {
    let mut out = String::from("| ColA | ColB |\n| --- | --- |\n");
    for i in 0..rows {
        writeln!(out, "| RowA{i:02} | RowB{i:02} |").unwrap();
    }
    out
}

fn opaque_style(width: f32) -> MarkdownStyle {
    let mut s = MarkdownStyle::neutral(true).text_width(width);
    s.text = rune::Color::WHITE;
    s
}

#[test]
fn streaming_non_windowed_blocks_32_to_33_keeps_prefix_opacity_and_stable_paths() {
    for stable in [false, true] {
        let mut rt = Runtime::new(
            (make_paras(32), stable),
            |(src, stable): &(String, bool), _| {
                col().w(480.0).child(
                    Markdown::new(src.as_str())
                        .streaming(true)
                        .stable_block_paths(*stable)
                        .reveal(0.18)
                        .render(&opaque_style(480.0))
                        .key("md"),
                )
            },
            (480.0, 2400.0),
            Env::new(true, 1.0),
        );
        settle(&mut rt);
        let b0_before = find_key(&rt, "b0").path;
        let b31_before = find_key(&rt, "b31").path;
        if stable {
            assert!(b0_before.ends_with("/md/g0/c0/b0"), "got {b0_before}");
        } else {
            assert!(b0_before.ends_with("/md/b0"), "got {b0_before}");
        }

        rt.update(|(src, _), _| *src = make_paras(33));
        rt.frame(DT);

        if stable {
            assert_eq!(find_key(&rt, "b0").path, b0_before);
            assert_eq!(find_key(&rt, "b31").path, b31_before);
        }
        for i in [0, 15, 31] {
            let key = format!("b{i}");
            let el = find_key(&rt, &key);
            assert!(!el.revealing, "stable={stable} {key} must not restart reveal");
            assert_rect_opaque(&rt, Kind::Glyph, el.rect, &format!("stable={stable} {key}"));
        }
        assert_enters_then_settles_opaque(&mut rt, "b32", &format!("stable={stable} b32"));
    }
}

#[test]
fn streaming_non_windowed_list_32_to_33_keeps_prefix_opacity_and_enters_new_item() {
    let mut rt = Runtime::new(
        make_list(32),
        |src: &String, _: &mut Cx<String>| {
            col().w(480.0).child(
                Markdown::new(src.as_str())
                    .streaming(true)
                    .reveal(0.18)
                    .render(&opaque_style(480.0))
                    .key("md"),
            )
        },
        (480.0, 2400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    rt.update(|src, _| *src = make_list(33));
    rt.frame(DT);

    for i in [0, 15, 31] {
        let key = format!("i{i}");
        assert_rect_opaque(&rt, Kind::Glyph, find_key(&rt, &key).rect, &key);
    }
    assert_enters_then_settles_opaque(&mut rt, "i32", "i32");
}

#[test]
fn streaming_windowed_blocks_32_to_33_keeps_prefix_opacity_and_enters_new_block() {
    let mut rt = Runtime::new(
        make_paras(32),
        |src: &String, _: &mut Cx<String>| {
            col()
                .key("vp")
                .size(480.0, 2400.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    Markdown::new(src.as_str())
                        .key("md")
                        .streaming(true)
                        .windowed(true)
                        .reveal(0.18)
                        .render(&opaque_style(480.0)),
                )
        },
        (480.0, 2400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    assert!(rt.elements().iter().all(|e| e.key.as_deref() != Some("vblocks")));

    // 32 -> 33 promotes into `vblocks`: prefix 0..32 must stay opaque; block 32 enters then settles.
    rt.update(|src, _| *src = make_paras(33));
    rt.frame(DT);
    assert!(rt.elements().iter().any(|e| !e.exiting && e.key.as_deref() == Some("vblocks")));
    for i in [0, 10, 20, 31] {
        let key = format!("b{i}");
        let el = find_key(&rt, &key);
        assert!(!el.revealing, "{key} must mount quietly on 32 -> 33 promotion");
        assert_rect_opaque(&rt, Kind::Glyph, el.rect, &key);
    }
    assert_enters_then_settles_opaque(&mut rt, "b32", "b32");

    // 33 -> 34 after settling: 0..33 stay opaque, block 33 enters then settles.
    rt.update(|src, _| *src = make_paras(34));
    rt.frame(DT);
    assert_rect_opaque(&rt, Kind::Glyph, find_key(&rt, "b32").rect, "b32-kept");
    assert_enters_then_settles_opaque(&mut rt, "b33", "b33");

    // Dropping below 32 and re-promoting to 33 still keeps 0..32 opaque.
    rt.update(|src, _| *src = make_paras(10));
    settle(&mut rt);
    assert!(rt.elements().iter().all(|e| e.key.as_deref() != Some("vblocks")));
    rt.update(|src, _| *src = make_paras(33));
    rt.frame(DT);
    assert_rect_opaque(&rt, Kind::Glyph, find_key(&rt, "b0").rect, "b0-repromote");
    assert_rect_opaque(&rt, Kind::Glyph, find_key(&rt, "b31").rect, "b31-repromote");
}

#[test]
fn streaming_windowed_table_32_to_33_keeps_prefix_opacity_and_enters_new_row() {
    let mut rt = Runtime::new(
        make_table(32),
        |src: &String, _: &mut Cx<String>| {
            col()
                .key("vp")
                .size(480.0, 2400.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    Markdown::new(src.as_str())
                        .key("md")
                        .streaming(true)
                        .windowed(true)
                        .reveal(0.18)
                        .render(&opaque_style(480.0)),
                )
        },
        (480.0, 2400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    assert!(rt.elements().iter().all(|e| e.key.as_deref() != Some("vrows")));

    rt.update(|src, _| *src = make_table(33));
    rt.frame(DT);
    assert!(rt.elements().iter().any(|e| !e.exiting && e.key.as_deref() == Some("vrows")));
    for i in [0, 15, 31] {
        let key = format!("r{i}");
        assert_rect_opaque(&rt, Kind::Glyph, find_key(&rt, &key).rect, &key);
    }
    assert_enters_then_settles_opaque(&mut rt, "r32", "r32");
}

#[cfg(all(feature = "math", not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[test]
fn windowed_blocks_and_table_collect_pending_math_and_invalidate_on_completion() {
    let _font_guard = crate::math::font_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let client = crate::math::Client::default();
    let style = opaque_style(480.0);
    let body_size = style.body.size * INLINE_MATH_SIZE;
    let table_size = style.table_font.unwrap_or(style.body).size * INLINE_MATH_SIZE;

    // 1. Warmed inline math in block 0 stays opaque across windowed 32 -> 33 promotion.
    let raw_warm = r"$w_{75056}$";
    crate::math::warm_inline_for_test(raw_warm, body_size, style.text, style.math_scale);
    let mut rt_warm = Runtime::new(
        (format!("Lead {raw_warm}\n\n{}", make_paras(31)), style.clone()),
        |(src, st): &(String, MarkdownStyle), _: &mut Cx<(String, MarkdownStyle)>| {
            col()
                .key("vp")
                .size(480.0, 2400.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    Markdown::new(src.as_str())
                        .key("md")
                        .streaming(true)
                        .windowed(true)
                        .reveal(0.18)
                        .render(st),
                )
        },
        (480.0, 2400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt_warm);
    assert_rect_opaque(&rt_warm, Kind::Image, find_key(&rt_warm, "b0").rect, "b0-math-before");
    rt_warm.update(|(src, _), _| src.push_str("\n\nParagraph 32 fresh words."));
    rt_warm.frame(DT);
    assert_rect_opaque(&rt_warm, Kind::Image, find_key(&rt_warm, "b0").rect, "b0-math-after-promote");
    assert_enters_then_settles_opaque(&mut rt_warm, "b32", "b32-math-doc");

    // 2. Two pending formulas in separate windowed blocks: both register under the same
    //    `math::collect` key without overwriting each other; completing the first advances
    //    `math::version` and draws `b0` while `b1` stays pending, and completing the second
    //    independently advances `math::version` again and draws `b1`.
    const ROW_KEY: &str = "oc-75056-windowed-blocks";
    let raw_a = r"$\alpha_{75056} + 1$";
    let raw_b = r"$\beta_{75056} + 2$";
    crate::math::insert_pending_inline_for_test(raw_a, body_size, style.text, style.math_scale);
    crate::math::insert_pending_inline_for_test(raw_b, body_size, style.text, style.math_scale);
    let doc_blocks = format!("First {raw_a}\n\nSecond {raw_b}\n\n{}", make_paras(38));
    let seen_ver = Rc::new(Cell::new(0u64));
    let mut rt_blocks = Runtime::new(
        (doc_blocks, style.clone(), Rc::clone(&seen_ver)),
        |(src, st, seen): &(String, MarkdownStyle, Rc<Cell<u64>>), _| {
            let ver = crate::math::version(ROW_KEY);
            seen.set(ver);
            let inner = rune::memo::cached(rune::memo::digest(&(0x7505_6001u64, ver)), || {
                crate::math::collect(ROW_KEY, || {
                    Markdown::new(src.as_str()).key("md").windowed(true).render(st)
                })
            });
            col().key("vp").size(480.0, 600.0).scroll(ScrollSpec { stick_bottom: false }).child(inner)
        },
        (480.0, 600.0),
        Env::new(true, 1.0),
    );
    rt_blocks.frame(0.0);
    assert!(quads_in_rect(&rt_blocks, Kind::Image, [0.0, 0.0, 480.0, 600.0]).is_empty());
    let v0 = seen_ver.get();
    crate::math::warm_inline_for_test(raw_a, body_size, style.text, style.math_scale);
    rt_blocks.invalidate();
    rt_blocks.frame(DT);
    let v1 = seen_ver.get();
    assert!(v1 > v0, "completing first lazy block formula must advance version: {v0} -> {v1}");
    assert!(
        !quads_in_rect(&rt_blocks, Kind::Image, find_key(&rt_blocks, "b0").rect).is_empty(),
        "rebuilt windowed block b0 must draw rendered inline math image",
    );
    assert!(
        quads_in_rect(&rt_blocks, Kind::Image, find_key(&rt_blocks, "b1").rect).is_empty(),
        "uncompleted second lazy block formula b1 must remain pending",
    );
    crate::math::warm_inline_for_test(raw_b, body_size, style.text, style.math_scale);
    rt_blocks.invalidate();
    rt_blocks.frame(DT);
    let v2 = seen_ver.get();
    assert!(v2 > v1, "completing second lazy block formula must advance version: {v1} -> {v2}");
    assert!(
        !quads_in_rect(&rt_blocks, Kind::Image, find_key(&rt_blocks, "b1").rect).is_empty(),
        "rebuilt windowed block b1 must draw rendered inline math image",
    );

    // 3. Pending inline math in a windowed `> 32`-row table body registers under `math::collect`
    //    and invalidates the outer memo + `vrows` when resolved.
    const TBL_KEY: &str = "oc-75056-windowed-table";
    let raw_t = r"$\gamma_{75056} + 3$";
    crate::math::insert_pending_inline_for_test(raw_t, table_size, style.text, style.math_scale);
    let mut doc_table = format!("| Expr | Val |\n| --- | --- |\n| {raw_t} | 0 |\n");
    for i in 1..40 {
        writeln!(doc_table, "| Row {i:02} | {i} |").unwrap();
    }
    let seen_tver = Rc::new(Cell::new(0u64));
    let mut rt_table = Runtime::new(
        (doc_table, style.clone(), Rc::clone(&seen_tver)),
        |(src, st, seen): &(String, MarkdownStyle, Rc<Cell<u64>>), _| {
            let ver = crate::math::version(TBL_KEY);
            seen.set(ver);
            let inner = rune::memo::cached(rune::memo::digest(&(0x7505_6002u64, ver)), || {
                crate::math::collect(TBL_KEY, || {
                    Markdown::new(src.as_str()).key("md").windowed(true).render(st)
                })
            });
            col().key("vp").size(480.0, 600.0).scroll(ScrollSpec { stick_bottom: false }).child(inner)
        },
        (480.0, 600.0),
        Env::new(true, 1.0),
    );
    rt_table.frame(0.0);
    assert!(quads_in_rect(&rt_table, Kind::Image, [0.0, 0.0, 480.0, 600.0]).is_empty());
    let tv0 = seen_tver.get();
    crate::math::warm_inline_for_test(raw_t, table_size, style.text, style.math_scale);
    rt_table.invalidate();
    rt_table.frame(DT);
    let tv1 = seen_tver.get();
    assert!(tv1 > tv0, "completing lazy table-row formula must advance version: {tv0} -> {tv1}");
    assert!(
        !quads_in_rect(&rt_table, Kind::Image, find_key(&rt_table, "r0").rect).is_empty(),
        "rebuilt windowed table row must draw rendered inline math image",
    );

    // 4. Nested `math::collect(outer, || math::collect(inner, || windowed_markdown))` propagates
    //    deferred pending math to both enclosing keys so completing it advances both versions.
    const OUTER_KEY: &str = "oc-75056-nested-outer";
    const INNER_KEY: &str = "oc-75056-nested-inner";
    let raw_n = r"$\delta_{75056} + 4$";
    crate::math::insert_pending_inline_for_test(raw_n, body_size, style.text, style.math_scale);
    let doc_nested = format!("Nested {raw_n}\n\n{}", make_paras(39));
    let seen_pair = Rc::new(Cell::new((0u64, 0u64)));
    let mut rt_nested = Runtime::new(
        (doc_nested, style.clone(), Rc::clone(&seen_pair)),
        |(src, st, seen): &(String, MarkdownStyle, Rc<Cell<(u64, u64)>>), _| {
            let outer_v = crate::math::version(OUTER_KEY);
            let inner_v = crate::math::version(INNER_KEY);
            seen.set((outer_v, inner_v));
            let outer_el = rune::memo::cached(rune::memo::digest(&(0x7505_6003u64, outer_v)), || {
                crate::math::collect(OUTER_KEY, || {
                    rune::memo::cached(rune::memo::digest(&(0x7505_6004u64, inner_v)), || {
                        crate::math::collect(INNER_KEY, || {
                            Markdown::new(src.as_str()).key("md").windowed(true).render(st)
                        })
                    })
                })
            });
            col().key("vp").size(480.0, 600.0).scroll(ScrollSpec { stick_bottom: false }).child(outer_el)
        },
        (480.0, 600.0),
        Env::new(true, 1.0),
    );
    rt_nested.frame(0.0);
    assert!(quads_in_rect(&rt_nested, Kind::Image, [0.0, 0.0, 480.0, 600.0]).is_empty());
    let (ov0, iv0) = seen_pair.get();
    crate::math::warm_inline_for_test(raw_n, body_size, style.text, style.math_scale);
    rt_nested.invalidate();
    rt_nested.frame(DT);
    let (ov1, iv1) = seen_pair.get();
    assert!(ov1 > ov0, "outer nested collect key must advance: {ov0} -> {ov1}");
    assert!(iv1 > iv0, "inner nested collect key must advance: {iv0} -> {iv1}");
    assert!(
        !quads_in_rect(&rt_nested, Kind::Image, find_key(&rt_nested, "b0").rect).is_empty(),
        "rebuilt nested windowed block must draw rendered inline math image",
    );

    drop(client);
    crate::math::hibernate_worker_for_test();
}
