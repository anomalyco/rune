use super::*;

#[test]
fn the_first_streamed_row_does_not_unwrap_from_header_widths() {
    let k = Kit::neutral(true);
    let style = MarkdownStyle::from_kit(&k)
        .table_card(&k)
        .table_font(TextStyle { weight: 440.0, tracking: -0.04, ..k.ty.ui_compact }.lh(18.0))
        .table_cell_padding(12.0, 9.0)
        .table_full_width(false)
        .text_width(680.0);
    let mut rt = new_rt(
        StreamDoc {
            src: "### Measured frame budget\n\n".into(),
            style,
            width: 680.0,
            streaming: true,
            streaming_motion: true,
            scroll_wide: true,
        },
        2.0,
    );
    // The label grows across packets before the next row supplies its newline.
    rt.update(|d, _| d.src.push_str(concat!(
        "| Regime | Batch | Work ms | Feather | Smoothness |\n",
        "| --- | --- | --- | --- | --- |\n",
        "| Slow",
    )));
    let first_cell = |rt: &Runtime<StreamDoc>| by_suffix(rt, "/r0/c0/#0");
    rt.frame(1.0 / 120.0);
    let short_width = first_cell(&rt).target[2];
    push_chunk(&mut rt, " (18");
    rt.frame(1.0 / 120.0);
    assert_eq!(first_cell(&rt).text_size.unwrap()[1], 18.0);
    push_chunk(&mut rt, " tok/s) | 100 ms | 2.1 ms | Steady 24 pt | Zero word jumps |");
    for tick in 0..80 {
        if tick == 17 {
            push_chunk(&mut rt, "\n| Medium (65 tok/s) | 100 ms | 2.4 ms | Steady 24 pt | Continuous climb |");
        }
        if tick == 33 { push_chunk(&mut rt, "\n"); }
        rt.frame(1.0 / 120.0);
        let first = first_cell(&rt);
        assert!(first.text.as_deref().unwrap().contains("tok/s"), "missing value at {tick}");
        assert!(first.target[2] > short_width);
        for j in 0..5 {
            let text = by_suffix(&rt, &format!("/r0/c{j}/#0"));
            assert_eq!(text.text_size.unwrap()[1], 18.0, "tick {tick}: {:?} in {:?}", text.text, text.rect);
        }
    }
    rt.update(|d, tx| {
        tx.instant();
        let end = d.src.find("| Slow").unwrap() + "| Slow".len();
        d.src.truncate(end);
    });
    rt.frame(1.0 / 120.0);
    assert_eq!(first_cell(&rt).target[2], short_width, "retained the longer prefix");
}

#[test]
fn a_new_card_row_clears_wrapped_text_on_an_animated_append() {
    let k = Kit::neutral(true);
    let mut rt = new_rt(
        StreamDoc {
            src: "| Item | Qty |\n|---|---:|\n| Box | 3 |\n| Red oak box | 2 |".into(),
            style: MarkdownStyle::from_kit(&k).table_card(&k).table_full_width(false).text_width(600.0),
            width: 600.0,
            streaming: true,
            streaming_motion: true,
            scroll_wide: true,
        },
        2.0,
    );
    let old = by_suffix(&rt, "/r1/c0/#0").rect;
    // The table suppresses entrances even when the surrounding update animates.
    rt.update(|d, _| d.src.push_str("\n| Blue"));
    for tick in 0..120 {
        rt.frame(1.0 / 120.0);
        let prev = by_suffix(&rt, "/r1/c0/#0");
        let next = by_suffix(&rt, "/r2/c0/#0");
        if tick == 0 {
            assert!(old[3] > 2.5 * prev.target[3], "fixture needs three lines");
            assert!(old[2] < prev.rect[2] && prev.rect[2] < prev.target[2], "column snapped");
        }
        let bottom = prev.rect[1] + prev.text_size.unwrap()[1];
        assert!(next.rect[1] >= bottom, "tick {tick}: next text at {} above {bottom}", next.rect[1]);
    }
}

#[test]
fn aligned_cell_keeps_wrapping_when_the_stream_ends_mid_spring() {
    let dt = 1.0 / 120.0;
    let mut rt = new_rt(
        StreamDoc {
            src: "| Key | Value |\n|---|---:|\n| a | short |\n| b | one two three four five six seven eight nine".into(),
            style: MarkdownStyle::neutral(true).text_width(680.0).table_full_width(false),
            width: 680.0,
            streaming: true,
            streaming_motion: true,
            scroll_wide: true,
        },
        2.0,
    );
    let cell = |rt: &Runtime<StreamDoc>| by_suffix(rt, "/r1/c1/#0");
    let line = by_suffix(&rt, "/r0/c1/#0").text_size.unwrap()[1];
    push_chunk(&mut rt, " |\n| c | ok |\n");
    rt.frame(dt);
    let before = cell(&rt);
    assert!(before.text_size.unwrap()[1] > 2.5 * line);
    rt.update(|d, tx| {
        tx.instant();
        d.streaming = false;
    });
    rt.frame(dt);
    let mid = cell(&rt);
    assert_eq!(mid.path, before.path);
    assert!(mid.rect[2] > before.rect[2] && mid.rect[2] < mid.target[2] - 50.0);
    assert!(mid.text_size.unwrap()[1] > 1.5 * line, "aligned text unwrapped ahead of the column");
    for _ in 0..120 {
        rt.frame(dt);
    }
    assert_eq!(cell(&rt).text_size.unwrap()[1], line);
    assert!(!rt.animating);
}

#[test]
fn appended_row_tracks_the_wrapped_row_above_through_promotion() {
    let dt = 1.0 / 120.0;
    for card in [true, false] {
        for delay in [0, 3] {
            let k = Kit::neutral(true);
            let style = MarkdownStyle::from_kit(&k).text_width(680.0);
            let style = if card { style.table_card(&k) } else { style };
            let mut rt = new_rt(
                StreamDoc {
                    src: "| Phase | Count |\n|---|---:|\n| idle | 1 |\n| steady load | 4 |\n| one two three four five six seven eight | 23".into(),
                    style: style.table_full_width(false),
                    width: 680.0,
                    streaming: true,
                    streaming_motion: true,
                    scroll_wide: card,
                },
                2.0,
            );
            let old = by_key(&rt, "r2");
            let path = by_suffix(&rt, "/r2/c0/#0").path;
            push_chunk(&mut rt, " |\n");
            for _ in 0..delay {
                rt.frame(dt);
            }
            push_chunk(&mut rt, "| next");
            for tick in 0..120 {
                if tick == 8 {
                    push_chunk(&mut rt, " | 7 |\n\nDone.");
                }
                if tick == 30 {
                    rt.update(|d, tx| {
                        tx.instant();
                        d.streaming = false;
                    });
                }
                rt.frame(dt);
                let prev = by_key(&rt, "r2");
                let next = by_key(&rt, "r3");
                if tick == 0 {
                    assert!(old.rect[3] > prev.target[3] + 20.0, "fixture must unwrap");
                    assert!(prev.rect[3] > prev.target[3] + 5.0, "height snapped");
                }
                let gap = next.rect[1] - prev.rect[1] - prev.rect[3];
                assert!((-0.1..=1.1).contains(&gap), "card={card}, delay={delay}, tick={tick}: gap {gap}");
                assert_eq!(by_suffix(&rt, "/r2/c0/#0").path, path);
            }
            assert!(!rt.animating, "card={card}, delay={delay}: table did not settle after stream end");
        }
    }
}

#[test]
fn two_promotions_move_the_painted_words_between_their_actual_wraps() {
    let k = Kit::neutral(true);
    let table = || new_rt(
        StreamDoc {
            src: "| Item | Qty |\n|---|---:|\n| Box | 3 |\n| Red oak box | 2 |".into(),
            style: MarkdownStyle::from_kit(&k).table_card(&k).table_full_width(false)
                .table_cell_padding(12.0, 9.0).text_width(600.0),
            width: 600.0,
            streaming: true,
            streaming_motion: true,
            scroll_wide: true,
        },
        2.0,
    );
    let mut rt = table();
    rt.set_paint_keep_strict(true);
    rt.set_outline_gliding(false);
    // Track painted masks in source order, in the cell's moving coordinates.
    // The leading edge of the last word is the seventh and ninth letter.
    let ink = |rt: &Runtime<StreamDoc>, row: &str, breaks: [usize; 2], tick: usize| {
        let [x, y, w, h] = by_suffix(rt, row).rect;
        let mut occupied = std::collections::HashMap::new();
        let mut letter = 0;
        rt.instances.iter().filter_map(|g| {
            if g.params[1] != rune::render::KIND_GLYPH { return None; }
            let [gx, gy, gw, gh] = g.rect.map(|v| v / 2.0);
            if !(x..x + w).contains(&(gx + gw / 2.0)) || !(y..y + h).contains(&(gy + gh / 2.0)) {
                return None;
            }
            assert!(gy + gh <= (y + h).min(g.clip[3] / 2.0) + 0.25,
                "{row}: mask ends at {}, cell bottom {}, clip {}", gy + gh, y + h, g.clip[3] / 2.0);
            // Compare the covered texels of neighboring words, not their
            // enclosing rectangles (which include counters and AA skirts).
            let word = breaks.partition_point(|&b| b <= letter);
            let page = rt.text.atlas.page_data(g.params[2] as usize).unwrap();
            assert!(g.radii[3] == 0.0 && !g.is_lcd_glyph());
            let mut covered = 0;
            for py in 0..g.rect[3] as usize {
                let at = (g.uv[1] as usize + py) * rune::text::ATLAS_SIZE as usize + g.uv[0] as usize;
                for px in 0..g.rect[2] as usize {
                    if page[at + px] < 128 { continue; }
                    let pixel = (g.rect[0].round() as i32 + px as i32, g.rect[1].round() as i32 + py as i32);
                    if let Some(other) = occupied.insert(pixel, word) {
                        assert_eq!(other, word, "tick {tick} {row}: words share ink at {pixel:?}");
                    }
                    covered += 1;
                }
            }
            assert!(covered > 0, "missing glyph mask for {letter} at {tick} {row}");
            assert!(gx + gw <= (x + w).min(g.clip[2] / 2.0) + 0.25, "right clip at {tick} {row}");
            letter += 1;
            Some([gx - x, gy - y])
        }).collect::<Vec<_>>()
    };
    let first = ink(&rt, "/r1/c0", [3, 6], 0);
    assert_eq!(first.len(), 9);
    assert!(first[6][1] > first[0][1] + 25.0, "expected three lines: {first:?}");
    let mut last = [Some(first[6]), None];
    let mut samples = [0; 2];
    let mut max_step = [0.0_f32; 2];
    // The second promotion widens the first cell without changing where its
    // words land. Its vertical arc must match a run without that width change.
    let mut uninterrupted = table();
    uninterrupted.set_outline_gliding(false);
    for run in [&mut rt, &mut uninterrupted] {
        push_chunk(run, "\n| Return to shore | 4 |");
    }
    for tick in 0..120 {
        if tick == 3 {
            let third = by_suffix(&rt, "/r2/c0/#0");
            assert!(third.text_size.unwrap()[1] > 1.5 * by_suffix(&rt, "/r0/c0/#0").text_size.unwrap()[1]);
            push_chunk(&mut rt, "\n");
        }
        if tick == 7 { push_chunk(&mut rt, "\nMore"); }
        rt.frame(1.0 / 120.0);
        if tick < 12 {
            uninterrupted.frame(1.0 / 120.0);
            let y = |r: &Runtime<StreamDoc>| ink(r, "/r1/c0", [3, 6], tick)[6][1];
            let (actual, expected) = (y(&rt), y(&uninterrupted));
            assert!((actual - expected).abs() < 0.35, "height arc restarted at {tick}: {actual} vs {expected}");
        }
        for (j, (path, index, count)) in [("/r1/c0", 6, 9), ("/r2/c0", 8, 13)].into_iter().enumerate() {
            let masks = ink(&rt, path, [[3, 6], [6, 8]][j], tick);
            if j == 1 && masks.len() < count && last[j].is_none() && tick < 24 { continue; }
            assert_eq!(masks.len(), count, "tick {tick} {path}: {masks:?}");
            let pos = masks[index];
            if let Some(prev) = last[j] {
                let dx = pos[0] - prev[0];
                let dy = pos[1] - prev[1];
                assert!(dx >= -0.55 && dy <= 0.55, "reversal at {tick} {path}: {prev:?} -> {pos:?}");
                max_step[j] = max_step[j].max(dx.hypot(dy));
                assert!(max_step[j] < 10.0, "jump at {tick} {path}: {prev:?} -> {pos:?}");
                if dx > 0.25 { samples[j] += 1; }
            }
            last[j] = Some(pos);
        }
    }
    assert!(samples[0] >= 8 && samples[1] >= 3, "missing travel: {samples:?}");
    assert!(last[0].unwrap()[0] > first[6][0] + 30.0);
    assert!(last[1].unwrap()[0] > 50.0);
    for row in ["/r1/c0/#0", "/r2/c0/#0"] {
        assert_eq!(by_suffix(&rt, row).text_size.unwrap()[1], by_suffix(&rt, "/r0/c0/#0").text_size.unwrap()[1]);
    }
    assert!(!rt.animating);
    // Narrowing retraces the bend: clear the line above before moving left.
    rt.update(|d, tx| {
        tx.instant();
        d.src.truncate(d.src.find("\n| Return").unwrap());
    });
    for tick in 0..120 {
        rt.frame(1.0 / 120.0);
        let masks = ink(&rt, "/r1/c0", [3, 6], tick);
        assert_eq!(masks.len(), first.len(), "missing ink while narrowing at {tick}");
        let pos = masks[6];
        let prev = last[0].unwrap();
        let (dx, dy) = (pos[0] - prev[0], pos[1] - prev[1]);
        assert!(dx <= 0.55 && dy >= -0.55 && dx.hypot(dy) < 10.0,
            "narrowing at {tick}: {prev:?} -> {pos:?}");
        last[0] = Some(pos);
    }
    assert_eq!(last[0], Some(first[6]));
    eprintln!("painted word travel: {samples:?} moving samples, max steps {max_step:?} pt");
}

#[test]
fn a_reused_table_keeps_the_departing_wrap_until_a_mark_needs_line_boxes() {
    type State = (f32, Option<String>);
    fn view((width, marked): &State, cx: &mut Cx<State>) -> El {
        if let Some(path) = marked {
            cx.mark_texts([rune::runtime::TextMark::new(path.clone(), 0..3, "red")]);
        }
        col().w_full().child(col().w(*width).child(rune::memo("table", 0, || {
            Markdown::new("| Item | Qty |\n|---|---|\n| red green blue yellow orange purple | 3 |\n")
                .streaming(true).streaming_motion(true).scroll_wide(false)
                .render(&MarkdownStyle::neutral(true).table_full_width(true))
        })))
    }
    let mut rt = Runtime::new((154.0, None), view, (640.0, 480.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let cell = |rt: &Runtime<State>| by_suffix(rt, "/r0/c0/#0");
    let before = cell(&rt);
    let line = by_suffix(&rt, "/r0/c1/#0").text_size.unwrap()[1];
    assert!(before.rect[3] > 2.5 * line);
    rt.update(|s, tx| { tx.instant(); s.0 = 560.0; });
    rt.frame(1.0 / 120.0);
    let moving = cell(&rt);
    assert!(moving.rect[3] < before.rect[3] && moving.rect[3] > 2.0 * line);
    assert!((moving.text_size.unwrap()[1] - moving.rect[3]).abs() < 0.1, "lost the memo's departing layout");
    rt.update(|s, tx| { tx.instant(); s.1 = Some(before.path); });
    rt.frame(1.0 / 120.0);
    let marked = cell(&rt);
    let lines = marked.text_size.unwrap()[1] / line;
    assert!((lines - lines.round()).abs() < 0.01, "the mark must follow real lines");
}

fn open_value(align: &str, value: &str, stretch: bool) -> Runtime<StreamDoc> {
    let kit = Kit::neutral(true);
    let mut rt = new_rt(
        StreamDoc {
            // A settled row establishes the narrow column before the value arrives.
            src: format!("| ID | Qty |\n|---|{align}|\n| 0 | 0 |\n| 1 | {value}"),
            style: MarkdownStyle::from_kit(&kit).table_card(&kit).table_full_width(stretch).text_width(680.0),
            width: if stretch { 140.0 } else { 680.0 },
            streaming: true,
            streaming_motion: true,
            scroll_wide: !stretch,
        },
        2.0,
    );
    rt.set_paint_keep_strict(true);
    rt.set_outline_gliding(false);
    rt
}

// The last cell of the open row. Include partial masks at either
// edge, even if the rounded card puts the cell's clip on a layer.
// Report the mask origin, width and alpha in cell coordinates.
fn value_ink(rt: &Runtime<StreamDoc>, tick: usize) -> Vec<[f32; 4]> {
    let [x, y, w, h] = by_suffix(rt, "/r1/c1").rect;
    rt.instances.iter().filter_map(|g| {
        if g.params[1] != rune::render::KIND_GLYPH || g.fill[3] <= 0.0 { return None; }
        let [gx, gy, gw, gh] = g.rect.map(|v| v / 2.0);
        if gx + gw <= x || gy + gh <= y { return None; }
        let [l, t, r, b] = g.clip.map(|v| v / 2.0);
        assert!(gx >= x.max(l) - 0.25 && gx + gw <= (x + w).min(r) + 0.25
            && gy >= y.max(t) - 0.25 && gy + gh <= (y + h).min(b) + 0.25,
            "cut mask at {tick}: {:?} in {:?} ({:?})", g.rect, [x, y, w, h], rt.state.src);
        Some([gx - x, gy - y, gw, g.fill[3]])
    }).collect()
}

#[test]
fn streamed_value_and_newline_together_keep_the_measured_line() {
    for (align, value, chunk, count) in [
        ("---", "", "8888888888 |\n", 10),
        ("---:", "", "8888888888 |\n", 10),
        ("---", "1", " 55555555 |\n", 9),
        ("---", "1", " `55555555` |\n", 9),
        ("---", "`1", " 55555555` |\n", 9),
    ] {
        let mut rt = open_value(align, value, false);
        let before = by_suffix(&rt, "/r1/c1/#0");
        let prefix = value_ink(&rt, 0);
        assert_eq!(prefix.len(), usize::from(!value.is_empty()));
        push_chunk(&mut rt, chunk);
        let mut visible = prefix.len();
        let mut moving = false;
        for tick in 0..75 {
            rt.frame(1.0 / 120.0);
            let label = by_suffix(&rt, "/r1/c1/#0");
            if tick == 0 {
                assert_eq!(label.path, before.path);
                assert!(before.rect[2] < label.rect[2] && label.rect[2] < label.target[2] - 20.0);
            }
            let ink = value_ink(&rt, tick);
            assert_eq!(label.text_size.unwrap()[1], before.rect[3], "extra line at {tick}");
            assert!(ink.len() >= visible && (ink.len() == prefix.len() || ink.len() == count),
                "lost prefix or partial word at {tick}: {ink:?}");
            assert!(ink.starts_with(&prefix), "prefix moved at {tick}: {ink:?}");
            visible = ink.len();
            if visible == count {
                moving |= label.rect[2] < label.target[2] - 2.0;
                if align == "---:" {
                    let [x, _, w, _] = ink[count - 1];
                    assert!((x + w - 12.0 - label.rect[2]).abs() < 2.0, "end drift at {tick}: {ink:?}");
                }
            }
        }
        assert!(moving && !rt.animating);
    }
}

#[test]
fn streamed_value_already_measured_at_both_widths_does_not_fade_again() {
    let mut rt = open_value("---", "22 33 44 55", false);
    let initial = value_ink(&rt, 0);
    assert_eq!(initial.len(), 8);
    push_chunk(&mut rt, " |\n");
    for tick in 0..75 {
        rt.frame(1.0 / 120.0);
        let ink = value_ink(&rt, tick);
        assert_eq!(ink.len(), initial.len());
        assert!(ink.iter().zip(&initial).all(|(a, b)| a[3] == b[3]), "old word faded at {tick}");
    }
}

// Measure the ink inside each mask: the quad can grow by a pixel when
// the pen crosses an atlas phase, without moving the letter by a pixel.
fn value_centers(rt: &Runtime<StreamDoc>) -> Vec<[f32; 2]> {
    let [x, y, ..] = by_suffix(rt, "/r1/c1").rect;
    rt.instances.iter().filter_map(|g| {
        let [l, t, w, h] = g.rect;
        if g.params[1] != rune::render::KIND_GLYPH || g.fill[3] <= 0.0 || l + w <= 2.0 * x || t + h <= 2.0 * y {
            return None;
        }
        let [cx, cy] = arrival_tests::mask_center(rt, g);
        Some([cx / 2.0 - x, cy / 2.0 - y])
    }).collect()
}
#[test]
fn streamed_value_appended_during_a_wrap_keeps_the_prefix_on_its_arc() {
    for suffix in ["55555555", " 55555555"] {
        check_mid_wrap_append(suffix);
    }
}

fn check_mid_wrap_append(suffix: &str) {
    let mut rt = open_value("---", "22 33 44", true);
    let mut control = open_value("---", "22 33 44", true);
    let initial = value_ink(&rt, 0);
    assert!(initial[4][1] > initial[0][1] + 10.0);
    for r in [&mut rt, &mut control] {
        r.update(|d, tx| { tx.instant(); d.width = 400.0; });
    }
    let mut visible = initial.len();
    for tick in 0..75 {
        if tick == 3 { push_chunk(&mut rt, suffix); }
        if tick == 6 { push_chunk(&mut rt, " |\n"); }
        rt.frame(1.0 / 120.0);
        control.frame(1.0 / 120.0);
        let ink = value_ink(&rt, tick);
        let expected = value_ink(&control, tick);
        assert!(ink.len() >= visible && matches!(ink.len(), 6 | 14), "partial word at {tick}: {ink:?}");
        visible = ink.len();
        if tick == 3 {
            assert!(expected[4][0] > initial[4][0] && expected[4][1] > expected[0][1] + 5.0);
        }
        let centers = value_centers(&rt);
        let reference = value_centers(&control);
        assert_eq!(centers.len(), ink.len());
        assert_eq!(reference.len(), expected.len());
        for (a, b) in centers.iter().zip(&reference) {
            assert!((a[0] - b[0]).abs() <= 0.5 && (a[1] - b[1]).abs() <= 0.5,
                "prefix jumped at {tick}: {a:?} vs {b:?}");
        }
        if visible == 14 { assert_eq!(ink[6][1], ink[0][1], "unmeasured line at {tick}"); }
    }
    assert_eq!(visible, 14);
    assert!(!rt.animating);
}

#[test]
fn appending_digits_keeps_the_old_ink_while_the_column_opens() {
    for align in ["---", ":---:", "---:"] {
        for space in ["", " "] {
            let mut rt = open_value(align, "1", false);
            let old = value_ink(&rt, 0);
            assert_eq!(old.len(), 1);
            let mut x = old[0][0];
            let mut count = 1;
            push_chunk(&mut rt, &format!("{space}55555555 |\n"));
            for tick in 0..75 {
                rt.frame(1.0 / 120.0);
                let ink = value_ink(&rt, tick);
                assert!(ink.len() >= count && matches!(ink.len(), 1 | 9),
                    "prefix absent or partial suffix at {tick} {align} {space:?}: {ink:?}");
                assert_eq!(ink[0][3], old[0][3], "prefix faded at {tick} {align}");
                assert!((ink[0][0] - x).abs() <= if tick == 0 { 0.5 } else { 2.0 },
                    "prefix jumped at {tick} {align}: {x} -> {}", ink[0][0]);
                count = ink.len();
                x = ink[0][0];
            }
            assert_eq!(count, 9);
            assert!(!rt.animating);
        }
    }
}

#[test]
fn a_paused_table_keeps_room_for_the_last_cell() {
    for scale in [1.0, 1.5, 2.0] {
        for pad in [6.0, 9.0] {
            let mut rt = new_rt(StreamDoc {
                src: "| File | Change |\n|---|---|".into(),
                style: MarkdownStyle::neutral(true).table_full_width(true)
                    .table_cell_padding(10.0, pad),
                width: 320.0,
                streaming: true,
                streaming_motion: true,
                scroll_wide: true,
            }, scale);
            for chunk in ["\n| Rust | *.rs", "\r", "\n"] {
                push_chunk(&mut rt, chunk);
                for _ in 0..144 { rt.frame(1.0 / 120.0); }
                let row = by_key(&rt, "reply").rect;
                let md = by_key(&rt, "md").rect;
                let cell = by_suffix(&rt, "/r0/c1").rect;
                let missing = md[1] + md[3] - row[1] - row[3];
                assert!(!rt.animating);
                assert!(missing.abs() * scale <= 0.5,
                    "last cell held back {missing} pt at rest: {cell:?} in {row:?}");
                cell_ink_bounds(&rt, cell, scale, "paused value");
            }
        }
    }
}
