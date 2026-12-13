use super::*;

#[test]
fn entering_row_joins_every_moving_column_through_the_next_promotion() {
    let dt = 1.0 / 120.0;
    for (card, delay, gaps) in [(true, 0, false), (false, 3, false), (false, 3, true)] {
        let kit = Kit::neutral(true);
        let style = MarkdownStyle::from_kit(&kit);
        let style = if card { style.table_card(&kit) } else { style };
        let style = if gaps { style.table_shrink(TableShrink::WidestFirst) } else { style };
        let mut rt = new_rt(
            StreamDoc {
                src: "| Item | Min | Max | Stock |\n|---|---|---|---|\n| Cup | 1 | 2 | yes |\n| Hat | 2 | 4 | no |\n| Red oak box | 3 | 6 | yes |".into(),
                style: style.table_full_width(gaps).table_cell_padding(12.0, 9.0).table_header_pad(12.0, 7.0).text_width(680.0),
                width: 680.0,
                streaming: true,
                streaming_motion: true,
                scroll_wide: card,
            },
            2.0,
        );
        // Join both at launch and with nonzero column velocity, across the plain table's rule.
        push_chunk(&mut rt, "\n");
        for _ in 0..delay {
            rt.frame(dt);
        }
        push_chunk(&mut rt, "| Tall maple bench | 4 | 8 | 16 left in the store |");
        for tick in 0..60 {
            if tick == 3 {
                push_chunk(&mut rt, "\n");
            }
            rt.frame(dt);
            let elements = rt.elements();
            let at = |path: &str| elements.iter().find(|e| !e.exiting && e.path.ends_with(path)).unwrap();
            let aligned = |head: &str, body: &str| {
                let a = at(head).rect;
                let b = at(body).rect;
                assert!(
                    (a[0] - b[0]).abs() < 0.05 && (a[2] - b[2]).abs() < 0.05,
                    "card={card}, gaps={gaps}, tick {tick}: {body} {b:?} detached from {head} {a:?}"
                );
            };
            if tick == 0 {
                let first = at("/th/c0");
                assert!(first.target[2] > first.rect[2] + 20.0, "first column must still be widening");
                let label = at("/r3/c0/#0");
                assert!((label.text_size.unwrap()[1] - label.target[3]).abs() < 0.05);
            }
            if tick == 3 {
                let last = at("/th/c3");
                assert!(last.target[2] > last.rect[2] + 40.0, "last column must widen on promotion");
            }
            aligned("/th", "/r3");
            for j in 0..4 {
                aligned(&format!("/th/c{j}"), &format!("/r3/c{j}"));
                aligned(&format!("/th/c{j}/#0"), &format!("/r3/c{j}/#0"));
                if gaps {
                    aligned(&format!("/th/g{j}"), &format!("/r3/g{j}"));
                }
            }
        }
    }
}

#[test]
fn first_card_rows_reveal_whole_values_and_align_their_ink_in_flight() {
    let kit = Kit::neutral(true);
    let style = MarkdownStyle::from_kit(&kit).table_card(&kit).table_full_width(false).text_width(680.0);
    // Isolate the cell clip from a scrolling document's streaming bottom mask.
    let mut rt = Runtime::new(
        (String::from("| ID | State | Count | Qty |\n|---|:---:|---:|---|\n"), style),
        |(src, style): &(String, MarkdownStyle), _| {
            col().w(680.0).child(Markdown::new(src.as_str()).streaming(true).streaming_motion(true).scroll_wide(true).render(style))
        },
        (720.0, 400.0),
        Env::new(true, 2.0),
    );
    rt.set_paint_keep_strict(true);
    rt.set_outline_gliding(false);
    rt.frame(0.0);
    // The body, its first row and the next open row mount together. Digits
    // have one mask each and both short values fit even at the starting width.
    rt.update(|(src, _), tx| {
        tx.instant();
        src.push_str("| 1111111111111111 | 2222222222222222 | 3333333333333333 | 4444444444444444 |\n| 8888888888 | 88 | 88 | 1");
    });
    let mut seen = [0; 4];
    for tick in 0..90 {
        if tick == 1 { rt.update(|(src, _), tx| { tx.instant(); src.push_str(" 55555555 |"); }); }
        rt.frame(1.0 / 120.0);
        let elements = rt.elements();
        let at = |path: &str| elements.iter().find(|e| !e.exiting && e.path.ends_with(path)).unwrap();
        let head = at("/th");
        if tick == 0 {
            assert!(head.target[2] > head.rect[2] + 100.0, "fixture needs a widening header");
        }
        for path in ["/tbc", "/r0", "/r1"] {
            assert!((at(path).rect[2] - head.rect[2]).abs() < 0.05, "tick {tick}: {path} left the header");
        }
        let label = at("/r1/c3/#0");
        assert!((label.text_size.unwrap()[1] - label.target[3]).abs() < 0.05, "extra lines on append at {tick}");
        for (j, count) in [10, 2, 2, if tick == 0 { 1 } else { 9 }].into_iter().enumerate() {
            let cell = at(&format!("/r1/c{j}"));
            let [x, y, w, h] = cell.rect.map(|v| v * 2.0);
            let masks: Vec<_> = rt.instances.iter().filter(|g| {
                g.params[1] == rune::render::KIND_GLYPH && g.fill[3] > 0.0
                    && (x..x + w).contains(&(g.rect[0] + g.rect[2] * 0.5))
                    && (y..y + h).contains(&(g.rect[1] + g.rect[3] * 0.5))
            }).collect();
            if masks.is_empty() {
                assert!(tick < 30, "missing value at {tick}, column {j}");
                continue;
            }
            assert_eq!(masks.len(), count, "partial value at {tick}, column {j}");
            for g in &masks {
                let [gx, gy, gw, gh] = g.rect;
                assert!(gx >= g.clip[0] - 0.5 && gx + gw <= g.clip[2] + 0.5
                    && gy >= g.clip[1] - 0.5 && gy + gh <= g.clip[3] + 0.5,
                    "clipped mask at {tick}, column {j}: {:?} vs {:?}", g.rect, g.clip);
            }
            let left = masks[0].rect[0];
            let last = masks.last().unwrap().rect;
            let right = last[0] + last[2];
            if j == 1 { assert!(((left + right) * 0.5 - (x + w * 0.5)).abs() < 4.0, "center drift at {tick}"); }
            if j == 2 { assert!((right - (x + w - 24.0)).abs() < 4.0, "end drift at {tick}"); }
            if cell.target[2] - cell.rect[2] > 2.0 { seen[j] += 1; }
        }
    }
    assert!(seen.iter().all(|&n| n >= 2), "no in-flight ink: {seen:?}");
    assert!(!rt.animating);
}
