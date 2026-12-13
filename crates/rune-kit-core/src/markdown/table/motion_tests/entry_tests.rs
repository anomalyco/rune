use super::*;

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
