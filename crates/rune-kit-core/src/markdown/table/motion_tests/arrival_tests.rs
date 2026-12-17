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

type Card = Runtime<(String, MarkdownStyle)>;

// Isolate the cell clip from a scrolling document's streaming bottom mask.
fn card(src: &str) -> Card {
    let kit = Kit::neutral(true);
    let style = MarkdownStyle::from_kit(&kit).table_card(&kit).table_full_width(false).text_width(680.0);
    let mut rt = Runtime::new(
        (src.to_owned(), style),
        |(src, style): &(String, MarkdownStyle), _| {
            let doc = Markdown::new(src.as_str()).streaming(true).streaming_motion(true).scroll_wide(true);
            let doc = doc.link_pill(|url| (url == "plugin:chip").then(|| {
                let logo = rune::Pixels::new();
                logo.set(8, 8, vec![255; 8 * 8 * 4]);
                (rune::PillStyle::new().bg(rune::Color::WHITE).ring(rune::Color::BLACK, 1.0).radius(999.0), Some(logo))
            }));
            let doc = doc.inline_math_renderer(|raw, _| {
                let w = if raw == "$wide$" { 240 } else { 60 };
                let pixels = rune::Pixels::new();
                pixels.set(w, 12, vec![255; w as usize * 12 * 4]);
                Some(rune::InlineImage::new(pixels, w as f32, 9.0, 3.0))
            });
            col().w(680.0).child(doc.render(style))
        },
        (720.0, 400.0),
        Env::new(true, 2.0),
    );
    rt.set_paint_keep_strict(true);
    rt.set_outline_gliding(false);
    rt.frame(0.0);
    rt
}

fn append(rt: &mut Card, chunk: &str) {
    rt.update(|(src, _), tx| {
        tx.instant();
        src.push_str(chunk);
    });
}

// A rounded card can put the cell clip on a layer. Use the visible part
// of each mask so an overflowing word isn't counted in the next cell.
fn masks<S: 'static>(rt: &Runtime<S>, cell: &ElementInfo) -> impl Iterator<Item = ([f32; 4], [f32; 4])> {
    use rune::render::{KIND_GLYPH, KIND_LAYER, KIND_LAYER_END};
    let [x, y, w, h] = cell.rect;
    let mut layers = Vec::<[f32; 4]>::new();
    rt.instances.iter().filter_map(move |g| {
        let kind = g.params[1];
        if kind == KIND_LAYER_END {
            layers.pop().expect("unbalanced layer");
            return None;
        }
        let [mut l, mut t, mut r, mut b] = g.clip.map(|v| v / 2.0);
        if let Some(&[x0, y0, x1, y1]) = layers.last() {
            (l, t, r, b) = (l.max(x0), t.max(y0), r.min(x1), b.min(y1));
        }
        if kind == KIND_LAYER {
            layers.push([l, t, r, b]);
            return None;
        }
        if kind != KIND_GLYPH || g.fill[3] <= 0.0 { return None; }
        let [gx, gy, gw, gh] = g.rect.map(|v| v / 2.0);
        let (x0, x1) = (gx.max(l), (gx + gw).min(r));
        let (y0, y1) = (gy.max(t), (gy + gh).min(b));
        if x0 >= x1 || y0 >= y1 || !(x..x + w).contains(&((x0 + x1) * 0.5)) || !(y..y + h).contains(&((y0 + y1) * 0.5)) {
            return None;
        }
        Some(([gx - x, gy - y, gw, gh], [l - x, t - y, r - x, b - y]))
    })
}

// The fixtures use one mask per digit or letter.
fn ink<S: 'static>(rt: &Runtime<S>, cell: &ElementInfo, tick: usize) -> Vec<[f32; 4]> {
    masks(rt, cell).map(|(rect, clip)| {
        let [x, y, w, h] = rect;
        let [l, t, r, b] = clip;
        assert!(x >= l - 0.25 && x + w <= r + 0.25 && y >= t - 0.25 && y + h <= b + 0.25,
            "clipped mask at {tick}, {}: {rect:?} vs {clip:?}", cell.path);
        rect
    }).collect()
}

#[test]
fn first_card_rows_reveal_whole_values_and_align_their_ink_in_flight() {
    let mut rt = card("| ID | State | Count | Qty |\n|---|:---:|---:|---|\n");
    append(&mut rt, "| 1111111111111111 | 2222222222222222 | 3333333333333333 | 4444444444444444 |\n| 8888888888 | 88 | 88 | 1");
    let mut seen = [0; 4];
    let mut previous = [0, 2, 2, 1];
    for tick in 0..90 {
        if tick == 1 { append(&mut rt, " 55555555 |"); }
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
        for (j, count) in [10, 2, 2, 9].into_iter().enumerate() {
            let cell = at(&format!("/r1/c{j}"));
            let label = at(&format!("/r1/c{j}/#0"));
            assert!((label.rect[2] - at(&format!("/th/c{j}/#0")).rect[2]).abs() < 0.05,
                "label detached at {tick}, column {j}: {:?} inside {:?}", label.rect, cell.rect);
            let masks = ink(&rt, cell, tick);
            assert!(masks.len() >= previous[j], "lost prefix at {tick}, column {j}: {masks:?}");
            previous[j] = masks.len();
            if masks.len() != count {
                assert!(tick < 30 && matches!((j, masks.len()), (0, 0) | (3, 1)),
                    "partial word at {tick}, column {j}: {masks:?}, cell {:?}, label {:?} -> {:?}, text {:?}",
                    cell.rect, label.rect, label.target, label.text_size);
                continue;
            }
            let left = masks[0][0];
            let last = masks.last().unwrap();
            let right = last[0] + last[2];
            if j == 1 { assert!(((left + right) - cell.rect[2]).abs() < 4.0, "center drift at {tick}"); }
            if j == 2 { assert!((right - (cell.rect[2] - 12.0)).abs() < 2.0, "end drift at {tick}"); }
            if cell.target[2] - cell.rect[2] > 2.0 { seen[j] += 1; }
        }
    }
    assert!(seen.iter().all(|&n| n >= 2), "no in-flight ink: {seen:?}");
    assert!(!rt.animating);
}

#[test]
fn the_stationary_plate_joins_the_viewport_even_when_the_body_scrolls() {
    let mut rt = card("| ID | Qty |\n|---|---|\n");
    append(&mut rt, "| 1111111111111111 | 2222222222222222 |\n");
    for tick in 0..75 {
        if tick == 5 { append(&mut rt, &format!("| {} | 4 |\n", "8".repeat(110))); }
        rt.frame(1.0 / 120.0);
        let plate = by_key(&rt, "tb").rect;
        let viewport = by_key(&rt, "scroll").rect;
        if tick == 0 {
            assert!(by_key(&rt, "scroll").target[2] > viewport[2] + 100.0, "viewport must be widening");
        }
        assert!((plate[0] - viewport[0]).abs() < 0.05 && (plate[2] - viewport[2]).abs() < 0.05,
            "plate left viewport at {tick}: {plate:?} vs {viewport:?}");
    }
    assert!(by_key(&rt, "tbc").rect[2] > by_key(&rt, "tb").rect[2] + 100.0);
}

#[test]
fn a_later_paragraph_uses_the_empty_space_before_the_newline() {
    let kit = Kit::neutral(true);
    let mut rt = new_rt(StreamDoc {
        src: "| Day | Stop | Why |\n|---|---|---|\n| Fri | Park | Sun |\n| Sat | **North market** near the train station |".into(),
        style: MarkdownStyle::from_kit(&kit).table_card(&kit).table_full_width(false).text_width(680.0),
        width: 680.0,
        streaming: true,
        streaming_motion: true,
        scroll_wide: true,
    }, 2.0);
    rt.set_paint_keep_strict(true);
    rt.set_outline_gliding(false);
    let mut run = rune::motion_gate::Run::new(rt, 120.0);
    run.idle(0.3);
    run.step();
    let fixed = ["/r0/c0", "/r0/c1"].map(|path| by_suffix(&run.rt, path).rect);
    let cell = |rt: &Runtime<StreamDoc>| by_suffix(rt, "/r1/c2");
    let narrow = cell(&run.rt).rect[2];
    let mut prev = narrow;
    let mut target = 0.0;
    for tick in 0..252 {
        if tick < 90 && tick % 10 == 0 {
            push_chunk(&mut run.rt, " Pick up fruit and bread for the train.");
        }
        if tick == 90 {
            push_chunk(&mut run.rt, " |\n| Sun | Pier | Boat |\n");
        }
        if tick == 120 {
            run.rt.update(|d, tx| {
                tx.instant();
                d.streaming = false;
            });
        }
        run.step();
        let why = cell(&run.rt);
        let visible = ink(&run.rt, &why, tick).len();
        assert_eq!(run.rt.paint_keep_mismatches(), 0);
        assert!(why.rect[2] >= prev - 0.05, "width reversed at {tick}: {prev} -> {:?}", why.rect);
        prev = why.rect[2];
        if tick < 90 {
            assert_eq!(["/r0/c0", "/r0/c1"].map(|path| by_suffix(&run.rt, path).rect), fixed);
            target = why.target[2];
        } else {
            assert!((why.target[2] - target).abs() < 0.1, "newline changed the final width");
        }
        if tick == 89 {
            assert!(prev > narrow * 3.0 && why.rect[3] < 250.0, "still wrapped to the header: {:?}", why.rect);
            assert!(visible > 180);
        }
    }
    let findings = rune::motion_gate::check(&run.rec);
    assert!(findings.is_empty(), "{findings:#?}");
    assert!(!run.rt.animating);
}

#[test]
fn only_start_aligned_paragraphs_take_spare_width() {
    let prose = " The last train follows the river through town and turns at the old station.";
    for (mark, text, widen) in [
        ("---:", prose, false),
        (":---:", prose, false),
        ("---", " Next stop", false),
        ("---", " `one_very_long_identifier_without_spaces`", false),
        ("---", " 北口から川沿いの道をまっすぐ進んでください。橋を渡ったところに駅があります。", true),
        ("---", " התחנה נמצאת ליד הנהר במרחק הליכה קצרה מהשוק הישן.", true),
    ] {
        let mut rt = card(&format!("| Day | Why |\n|---|{mark}|\n| Fri | Sun |\n| Sat |"));
        let cell = |rt: &Card| by_suffix(rt, "/r1/c1").target[2];
        let prior = cell(&rt);
        append(&mut rt, text);
        rt.frame(1.0 / 120.0);
        if widen {
            assert!(cell(&rt) > prior * 2.0, "{text} stayed narrow");
        } else {
            assert_eq!(cell(&rt), prior, "{mark} moved for {text}");
        }
    }
}

#[test]
fn open_rtl_tables_keep_the_leading_column_in_place() {
    for src in [
        "| יום | שם |\n|---|---|\n| א | ב |\n| ג |",
        "| 1 | 2 |\n|---|---|\n| 3 | 4 |\n| 5 |",
    ] {
        let mut rt = card(src);
        let column = |rt: &Card| by_suffix(rt, "/r0/c0").target;
        let width = |rt: &Card| by_suffix(rt, "/r0/c1").target[2];
        let initial = width(&rt);
        // A numeric header takes its direction from the first strong letter.
        append(&mut rt, " התחנה");
        rt.frame(1.0 / 120.0);
        let start = column(&rt);
        append(&mut rt, " נמצאת ליד הנהר במרחק הליכה קצרה מהשוק הישן.");
        rt.frame(1.0 / 120.0);
        // Mirroring a numeric table subtracts the column from the far edge.
        assert!((width(&rt) - initial).abs() < 0.001);
        assert_eq!(column(&rt), start);
    }
}

#[test]
fn a_left_to_right_table_in_a_right_to_left_document_stays_put() {
    let table = "| Day | Why |\n|---|---|\n| Fri | Sun |\n| Sat |";
    let paragraph = " The last train follows the river through town and turns at the old station.";
    for src in [
        format!("שלום\n\n{table}"),
        format!("> שלום\n>\n> {}", table.replace('\n', "\n> ")),
    ] {
        let mut rt = card(&src);
        let column = |rt: &Card| by_suffix(rt, "/r0/c0").target;
        let start = column(&rt);
        assert!(start[0] > 400.0, "expected right anchoring");
        append(&mut rt, paragraph);
        rt.frame(1.0 / 120.0);
        assert_eq!(column(&rt), start);
    }
}

#[test]
fn a_long_word_in_a_middle_column_gets_room_before_the_last_paragraph() {
    let mut rt = card("| Day | Stop | Why |\n|---|---|---|\n| Fri | Park | Sun |\n| Sat |");
    let first = by_suffix(&rt, "/r0/c0").rect;
    let stop = |rt: &Card| by_suffix(rt, "/r1/c1");
    let initial = stop(&rt).rect[2];
    append(&mut rt, " **North Market** by the train station |");
    for _ in 0..80 { rt.frame(1.0 / 120.0); }
    let wide = stop(&rt).rect[2];
    assert!(wide > initial + 5.0);
    for tick in 0..90 {
        if tick % 10 == 0 { append(&mut rt, " The farmers arrive just after sunrise."); }
        rt.frame(1.0 / 120.0);
        assert_eq!(by_suffix(&rt, "/r0/c0").rect, first);
        let cell = stop(&rt);
        assert_eq!(cell.rect[2], wide);
        assert_eq!(ink(&rt, &cell, tick).len(), 28);
    }
}

#[test]
fn mixing_code_and_punctuation_keeps_the_open_cell_wide() {
    for (first, next) in [
        (" `long_identifier` re", "-renders"),
        (" Strawberry-picking", " `v`"),
        (" a Strawberry `x", "`"),
        (" a `Strawberry", "`"),
        (" \\(abcdefghijklm", "\\)"),
        (" 1 (abcdefghijklm", ")"),
    ] {
        let mut rt = card("| Day | Stop | Why |\n|---|---|---|\n| Fri | Park | Sun |\n| Sat |");
        let width = |rt: &Card| by_suffix(rt, "/r1/c1").target[2];
        let initial = width(&rt);
        append(&mut rt, first);
        rt.frame(1.0 / 120.0);
        let before = width(&rt);
        append(&mut rt, next);
        rt.frame(1.0 / 120.0);
        let after = width(&rt);
        assert!(before > initial + 5.0 && after >= before - 0.05, "{first}{next}: {initial} -> {before} -> {after}");
    }
}

#[test]
fn an_unsettled_direction_or_equation_does_not_drive_the_column() {
    let neutral = "| 1 | 2 |\n|---|---|\n| 3 | 4 |\n| 5 |";
    let named = "| Day | Why |\n|---|---|\n| Fri | Sun |\n| Sat |";
    for (start, word, end) in [
        (neutral, " Strawberry", "-picking"),
        (named, " $abcdefghijklm", "$"),
    ] {
        let mut rt = card(start);
        let width = |rt: &Card| by_suffix(rt, "/r1/c1").target[2];
        let initial = width(&rt);
        for chunk in [word, end] {
            append(&mut rt, chunk);
            rt.frame(1.0 / 120.0);
            assert!((width(&rt) - initial).abs() < 0.05, "{word}{end}: {initial} -> {}", width(&rt));
        }
    }
}

#[test]
fn a_delimiter_that_may_still_close_does_not_drive_the_column() {
    for (begin, end) in [
        (" 1 \\(abcdefghijklm", "\\)"),
        (" `a` \\(abcdefghijklm", "\\)"),
        (" [1](#\\() `x` \\(abcdefghijklm", "\\)"),
        (" **2** \\(abcdefghijklm", "\\)"),
        (" *\\(abcdefghijklm", "\\)"),
        (" **\\(abcdefghijklm", "\\)"),
        (" ~~\\(abcdefghijklm", "\\)"),
        (" [\\(abcdefghijklm", "\\)"),
        (" ![](u)\\(abcdefghijklm", "\\)"),
        (" <a>\\(abcdefghijklm", "\\)"),
        (" [[`abcdefghijklm", "`"),
    ] {
        let mut rt = card("| Day | Stop | Why |\n|---|---|---|\n| Fri | Park | Sun |\n| Sat |");
        let width = |rt: &Card| by_suffix(rt, "/r1/c1").target[2];
        let initial = width(&rt);
        for chunk in [begin, end] {
            append(&mut rt, chunk);
            rt.frame(1.0 / 120.0);
            assert_eq!(width(&rt), initial, "{begin}{end}");
        }
        append(&mut rt, " Strawberry-picking");
        rt.frame(1.0 / 120.0);
        assert!(width(&rt) > initial + 5.0);
    }
}

#[test]
fn replacing_link_text_keeps_an_open_expression_out_of_the_width() {
    let k = Kit::neutral(true);
    let style = MarkdownStyle::from_kit(&k).table_card(&k).table_full_width(false).text_width(680.0);
    for (prior, prefix) in [("#1", "1 "), ("Park", "#1 "), ("Park", "#1"), ("Park", "#1 1 ")] {
        let width = |end: &str| {
            let src = format!("| Day | Stop | Why |\n|---|---|---|\n| Fri | {prior} | Sun |\n| Sat | {prefix}{end}");
            let plan = Markdown::new(src.as_str())
                .streaming(true)
                .scroll_wide(true)
                .text_links(7u64, |run| run.match_indices("#1")
                    .map(|(at, _)| TextLink::new(at..at + 2, "ticket:1").text("999"))
                    .collect())
                .table_plan(0, &style)
                .unwrap();
            plan.column_widths()[1]
        };
        let rest = width("");
        let open = width("\\(abcdefghijklm");
        let closed = width("\\(abcdefghijklm\\)");
        assert_eq!((open, closed), (rest, rest), "{prior} / {prefix}");
        assert!(width("(abcdefghijklm)") > rest + 5.0);
    }
}

#[test]
fn closing_a_cell_releases_literal_delimiters_before_the_row_finishes() {
    for literal in ["1 \\(abcdefghijklm", "$2.50 per passenger", "`strawberries for sale"] {
        let mut rt = card("| Day | Stop | Why |\n|---|---|---|\n| Fri | Park | Sun |\n| Sat |");
        let width = |rt: &Card| by_suffix(rt, "/r1/c1").target[2];
        let initial = width(&rt);
        append(&mut rt, &format!(" {literal} "));
        rt.frame(1.0 / 120.0);
        assert_eq!(width(&rt), initial, "pending {literal}");
        append(&mut rt, "|");
        rt.frame(1.0 / 120.0);
        let closed = width(&rt);
        assert!(closed > initial + 5.0, "closed {literal}");
        append(&mut rt, " Rain");
        rt.frame(1.0 / 120.0);
        assert_eq!(width(&rt), closed, "{literal}");
    }
}

#[test]
fn windowed_cell_closing_pipe_releases_a_literal_price() {
    let k = Kit::neutral(true);
    let style = MarkdownStyle::from_kit(&k).table_card(&k).table_full_width(false).text_width(680.0);
    let src = "a\n\n".repeat(32) + "|A|B|\n|---|---|\n|F|P|\n|S|$2.50/ticket";
    let mut rt = Runtime::new(
        (src, style),
        |(src, style): &(String, MarkdownStyle), _| {
            col().w(680.0).h_full().scroll(rune::ScrollSpec { stick_bottom: true }).child(
                Markdown::new(src.as_str()).key("doc")
                    .streaming(true).windowed(true).scroll_wide(true).render(style),
            )
        },
        (720.0, 1600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let width = |rt: &Card| by_suffix(rt, "/r1/c1").target[2];
    let initial = width(&rt);
    append(&mut rt, "|");
    rt.frame(1.0 / 120.0);
    let closed = width(&rt);
    assert!(closed > initial + 5.0, "price: {initial} -> {closed}");
    append(&mut rt, "\n");
    rt.frame(1.0 / 120.0);
    assert_eq!(width(&rt), closed);
}

#[test]
fn replacing_the_dollar_sign_does_not_turn_pending_math_into_prose() {
    let k = Kit::neutral(true);
    let style = MarkdownStyle::from_kit(&k).table_card(&k).table_full_width(false).text_width(680.0);
    let width = |end: &str| {
        let src = format!("| Day | Stop | Why |\n|---|---|---|\n| Fri | Park | Sun |\n| Sat | {end}");
        Markdown::new(src.as_str())
            .streaming(true)
            .scroll_wide(true)
            .text_links(9u64, |run| run.match_indices("$1")
                .map(|(at, _)| TextLink::new(at..at + 2, "price:1").text("USD1"))
                .collect())
            .table_plan(0, &style).unwrap().column_widths()[1]
    };
    let rest = width("");
    let open = width("$1abcdefghijklm");
    let closed = width("$1abcdefghijklm$");
    assert_eq!((open, closed), (rest, rest));
    assert!(width("$1abcdefghijklm|") > rest + 5.0);
}

#[test]
fn replacing_the_only_word_before_an_expression_with_a_number_keeps_the_column_narrow() {
    let k = Kit::neutral(true);
    let style = MarkdownStyle::from_kit(&k).table_card(&k).table_full_width(false).text_width(680.0);
    let width = |end: &str| {
        let src = format!("| Day | Stop | Why |\n|---|---|---|\n| Fri | Park | Sun |\n| Sat | PR {end}");
        Markdown::new(src.as_str())
            .streaming(true)
            .scroll_wide(true)
            .text_links(21u64, |run| run.match_indices("PR")
                .map(|(at, _)| TextLink::new(at..at + 2, "ticket:1").text("1"))
                .collect())
            .table_plan(0, &style).unwrap().column_widths()[1]
    };
    for (start, end) in [("$abcdefghijklm", "$"), ("\\(abcdefghijklm", "\\)")] {
        let initial = width("");
        assert_eq!(width(start), initial, "{start}");
        assert_eq!(width(&format!("{start}{end}")), initial);
        assert!(width(&format!("{start}|")) > initial + 5.0);
    }
}

#[test]
fn parentheses_after_markup_are_still_prose() {
    for begin in [" (abcdefghijklm", " 1 (abcdefghijklm", " 1 *(abcdefghijklm)*", " **1**(abcdefghijklm)", " \\(abcdefghijklm"] {
        let mut rt = card("| Day | Stop | Why |\n|---|---|---|\n| Fri | Park | Sun |\n| Sat |");
        let initial = by_suffix(&rt, "/r1/c1").target[2];
        append(&mut rt, begin);
        rt.frame(1.0 / 120.0);
        assert!(by_suffix(&rt, "/r1/c1").target[2] > initial + 5.0, "{begin}");
    }
}

#[test]
fn punctuation_in_a_wide_first_word_does_not_give_back_width() {
    let mut rt = card("| Day | Why |\n|---|---|\n| Fri | Sun |\n| Sat |");
    let mut previous = 0.0;
    for chunk in [" Strawberry", "-", "picking", " at the farm"] {
        append(&mut rt, chunk);
        rt.frame(1.0 / 120.0);
        let current = by_suffix(&rt, "/r1/c1").target[2];
        assert!(current >= previous - 0.05, "{chunk}: {previous} -> {current}");
        previous = current;
    }
    assert!(previous > 120.0);
}

#[test]
fn a_first_word_keeps_its_ink_as_the_last_column_opens() {
    let k = Kit::neutral(true);
    let mut rt = new_rt(StreamDoc {
        src: "| Day | Why |\n|---|---|\n| Fri | Sun |\n| Sat | ".into(),
        style: MarkdownStyle::from_kit(&k).table_card(&k).table_full_width(false).text_width(608.0),
        width: 608.0,
        streaming: true,
        streaming_motion: true,
        scroll_wide: true,
    }, 2.0);
    rt.set_outline_gliding(false);
    let text = "Market stalls on the tree-lined road offer red apples, home-baked bread and fresh fruit.";
    let mut previous = 0;
    for (tick, bytes) in text.as_bytes().chunks(5).enumerate() {
        push_chunk(&mut rt, std::str::from_utf8(bytes).unwrap());
        rt.frame(1.0 / 120.0);
        let cell = by_suffix(&rt, "/r1/c1");
        let count = ink(&rt, &cell, tick).len();
        assert!(count >= previous, "lost earlier words at {tick}: {previous} -> {count}");
        previous = count;
    }
    assert!(previous > 25);
}

#[test]
fn a_second_line_does_not_erase_the_first() {
    let mut rt = card("| ID | Qty |\n|---|---|\n");
    append(&mut rt, "| 1 | 222222222222 |\n| 2 | 1");
    let mut prefix = None;
    for tick in 0..60 {
        if tick == 1 { append(&mut rt, " 555555555555 |"); }
        rt.frame(1.0 / 120.0);
        let cell = by_suffix(&rt, "/r1/c1");
        let masks = ink(&rt, &cell, tick);
        assert!(matches!(masks.len(), 1 | 13), "missing prefix or half a word at {tick}: {masks:?}");
        let first = prefix.get_or_insert(masks[0]);
        assert!((masks[0][0] - first[0]).abs() < 0.6 && (masks[0][1] - first[1]).abs() < 0.6);
        if tick > 40 {
            assert_eq!(masks.len(), 13);
            assert!(masks[1][1] > first[1] + 10.0, "fixture must wrap");
        }
    }
}

#[test]
fn joined_aligned_rtl_and_rich_values_keep_their_lines_through_a_second_promotion() {
    let mut rt = card("| A | B | C | D |\n|---:|:---:|---:|---|\n");
    append(&mut rt, "| 11111111111 | 22222222222 | 33333333333 | 44444444444 |\n| 88 88 88 | 88 88 88 | אב אב אב | **88 88 88** |");
    let mut seen = [false; 4];
    let mut previous = [0; 4];
    let mut widths = [0.0; 4];
    for tick in 0..65 {
        if tick == 2 { append(&mut rt, "\n| 1111111111111111 | 2222222222222222 | 3333333333333333 | 4444444444444444 |\n"); }
        rt.frame(1.0 / 120.0);
        for (j, moving) in seen.iter_mut().enumerate() {
            let cell = by_suffix(&rt, &format!("/r1/c{j}"));
            let label = by_suffix(&rt, &format!("/r1/c{j}/#0"));
            if tick == 0 { widths[j] = cell.target[2]; }
            if tick == 2 {
                assert!(cell.target[2] > widths[j] + 10.0 && cell.rect[2] < widths[j],
                    "column {j} must widen again before settling");
            }
            assert!((label.text_size.unwrap()[1] - label.target[3]).abs() < 0.05,
                "re-broke column {j} at {tick}: {:?} vs {:?}", label.text_size, label.target);
            let masks = ink(&rt, &cell, tick);
            assert_eq!(masks.len() % 2, 0, "half a word in {j} at {tick}: {masks:?}");
            assert!(masks.len() >= previous[j], "lost ink in {j} at {tick}: {masks:?}");
            previous[j] = masks.len();
            if tick > 35 { assert_eq!(masks.len(), 6); }
            if masks.len() == 6 && tick >= 2 && cell.target[2] - cell.rect[2] > 4.0 {
                *moving = true;
                let left = masks.iter().map(|r| r[0]).fold(f32::INFINITY, f32::min);
                let right = masks.iter().map(|r| r[0] + r[2]).fold(f32::NEG_INFINITY, f32::max);
                let error = match j {
                    0 | 2 => cell.rect[2] - right - 12.0,
                    1 => (left + right - cell.rect[2]) * 0.5,
                    _ => left - 12.0,
                };
                assert!(error.abs() < 2.5, "detached column {j} at {tick}: {error}");
            }
        }
    }
    assert!(seen.iter().all(|&v| v), "missing moving values: {seen:?}");
}

#[test]
fn an_overwide_open_word_starts_at_its_normal_edge_before_settle() {
    let mut rt = card("| A | B | C | D |\n|---|---:|:---:|---:|\n");
    append(&mut rt, "| 1111111111 | 2222222222 | 3333333333 | 4444444444 |\n| 88888888888888888888 | 88888888888888888888 | 88888888888888888888 | 1");
    for tick in 0..65 {
        if tick == 1 { append(&mut rt, " 88888888888888888888 |"); }
        rt.frame(1.0 / 120.0);
        for j in 0..3 {
            let cell = by_suffix(&rt, &format!("/r1/c{j}"));
            // A neighboring overflow mask can overlap this cell's exact edge by
            // the clip's pixel rounding. Its own clip ends at the divider.
            let left = masks(&rt, &cell).filter(|(_, clip)| clip[2] > 0.5)
                .map(|(r, clip)| r[0].max(clip[0])).fold(f32::INFINITY, f32::min);
            assert!((left - 12.0).abs() < 2.0,
                "missing or displaced overflow in column {j} at {tick}: {left} vs {:?}; masks {:?}",
                cell.rect, masks(&rt, &cell).collect::<Vec<_>>());
        }
        // Parley falls back only on the overflowing line. The short first
        // line keeps its own alignment as the second arrives.
        let mut top = by_suffix(&rt, "/r1/c3");
        let single = by_suffix(&rt, "/r1/c0/#0");
        top.rect[3] = single.rect[1] + single.rect[3] - top.rect[1];
        let masks = ink(&rt, &top, tick);
        assert_eq!(masks.len(), 1, "lost first line at {tick}");
        let end = masks[0][0] + masks[0][2];
        assert!((top.rect[2] - end - 12.0).abs() < 2.5, "end drift at {tick}");
    }
}

#[test]
fn overflowing_outline_pens_and_strikes_follow_the_same_edge() {
    use rune::render::{KIND_GLYPH, KIND_RECT};
    let mut rt = card("| A | B |\n|---|---:|\n");
    rt.set_font_smoothing(rune::FontSmoothing::WindfoilChromium);
    rt.paint_buffers_mut().atlas.outlines.set_support(rune::text::outline::Support::Drawn);
    rt.set_outline_gliding(true);
    append(&mut rt, "| 11111111111111 | 2222222222 |\n| 1 | ~~88888888888888888888~~ |");
    let mut outlines = 0;
    for tick in 0..55 {
        rt.frame(1.0 / 120.0);
        let cell = by_suffix(&rt, "/r1/c1");
        let [x, y, w, h] = cell.rect;
        let row = || rt.instances.iter().filter(|g| {
            let [_, top, _, height] = g.rect.map(|v| v / 2.0);
            top > y + 4.0 && top + height < y + h - 4.0 && g.fill[3] > 0.0
        });
        let first = row().find(|g| g.params[1] == KIND_GLYPH && g.rect[0] / 2.0 >= x)
            .expect("open value must paint from the first frame");
        if first.radii[3] > 0.0 && cell.target[2] - w > 15.0 {
            // The outline shader reads its pen from radii, independently of the quad.
            let pen = first.radii[0] / 2.0;
            assert!((pen - x - 12.0).abs() < 1.0 && (pen - first.rect[0] / 2.0).abs() < 3.0,
                "detached outline at {tick}: pen {pen}, quad {:?}, cell {:?}", first.rect, cell.rect);
            outlines += 1;
        }
        let strike = row().find(|g| g.params[1] == KIND_RECT && g.rect[3] <= 5.0 && g.rect[2] > 100.0)
            .expect("missing strike on the overwide line");
        assert!((strike.rect[0] / 2.0 - x - 12.0).abs() < 1.0, "strike slid off the value at {tick}");
    }
    assert!(outlines >= 3, "must exercise actual moving outlines: {outlines}");
}

#[test]
fn moving_decorations_reveal_with_their_words_including_a_partial_span() {
    let mut rt = card("| A | B | C |\n|---|:---:|---:|\n");
    append(&mut rt, "| 1111111111111111 | 2222222222222222 | 3333333333333333 |\n| ~~1 55555555~~ | `88888888` | [66666666 1](https://example.org) |");
    let mut partial = [false; 3];
    for tick in 0..50 {
        rt.frame(1.0 / 120.0);
        for (j, full) in [9, 8, 9].into_iter().enumerate() {
            let cell = by_suffix(&rt, &format!("/r1/c{j}"));
            let [x, y, w, h] = cell.rect;
            let glyphs = ink(&rt, &cell, tick);
            let mut marks = Vec::new();
            for g in &rt.instances {
                if g.params[1] != rune::render::KIND_RECT || g.fill[3] <= 0.0 { continue; }
                let [l, t, width, height] = g.rect.map(|v| v / 2.0);
                if width < 2.0 || t < y + 5.0 || t + height > y + h - 5.0 || !(x..x + w).contains(&(l + width * 0.5)) {
                    continue;
                }
                assert!(l >= x - 0.5 && l + width <= x + w + 0.5,
                    "sliced decoration at {tick}, column {j}: {:?} vs {:?}", g.rect, cell.rect);
                marks.push((l - x, l + width - x));
            }
            if glyphs.len() != full {
                assert_eq!(glyphs.len(), usize::from(j != 1), "prefix at {tick}, column {j}: {glyphs:?}");
                partial[j] = true;
            }
            if tick > 30 { assert_eq!(glyphs.len(), full); }
            assert_eq!(marks.is_empty(), glyphs.is_empty(), "orphaned ink at {tick} in {j}: {marks:?} / {glyphs:?}");
            if let (Some(first), Some(last)) = (glyphs.first(), glyphs.last()) {
                let l = marks.iter().map(|m| m.0).fold(f32::INFINITY, f32::min);
                let r = marks.iter().map(|m| m.1).fold(f32::NEG_INFINITY, f32::max);
                assert!((first[0] - l).abs() < 5.5 && (last[0] + last[2] - r).abs() < 5.5,
                    "decoration left the visible words at {tick} in {j}: {marks:?} / {glyphs:?}");
            }
        }
    }
    assert_eq!(partial, [true; 3]);
}

#[test]
fn aligned_overflow_uses_the_real_pen_phase_in_stationary_and_moving_columns() {
    for outline in [true, false] {
        let mut rt = card("| A | B |\n|---:|:---:|\n");
        rt.set_font_smoothing(rune::FontSmoothing::WindfoilChromium);
        rt.paint_buffers_mut().atlas.outlines.set_support(rune::text::outline::Support::Drawn);
        rt.set_outline_gliding(outline);
        append(&mut rt, "| 111111111111 | 222222222222 |\n| 88888888888888888888 | 88888888888888888888 |");
        let mut seen = [0; 2];
        for tick in 0..70 {
            rt.frame(1.0 / 240.0);
            for (j, count) in seen.iter_mut().enumerate() {
                let cell = by_suffix(&rt, &format!("/r1/c{j}"));
                let [x, y, w, h] = cell.rect;
                let g = rt.instances.iter().rev().find(|g| {
                    g.params[1] == rune::render::KIND_GLYPH && g.fill[3] > 0.0
                        && (y..y + h).contains(&(g.rect[1] / 2.0))
                        && (x + 7.0..x + 17.0).contains(&(g.rect[0] / 2.0))
                }).expect("missing leading digit");
                if g.radii[3] > 0.0 {
                    assert!(outline);
                    // Windfoil keeps the resting quarter-pixel pen through
                    // the last sample, including the atlas handoff.
                    let target = 2.0 * (cell.target[0] + 12.0);
                    let pen = (target * 4.0).round() / 4.0 + 2.0 * (x - cell.target[0]);
                    let delta = g.radii[0] - pen;
                    assert!(delta.abs() < 0.025,
                        "pen error {delta}px in {j} at {tick}: {:?}, cell {x} {w}", g.radii);
                    if cell.target[2] - w > 10.0 { *count += 1; }
                } else {
                    assert_eq!(g.rect[0].fract(), 0.0, "fractional atlas origin in {j} at {tick}: {:?}", g.rect);
                }
            }
        }
        if outline { assert!(seen.iter().all(|&n| n >= 5), "missed a fractional glide: {seen:?}"); }
    }
}

#[test]
fn code_padding_does_not_split_the_word_or_erase_an_overwide_partial_strike() {
    let mut rt = card("| A | B |\n|---|---|\n");
    append(&mut rt, "| 111111111111 | 2222222222 |\n| (`foo`) | ~~88888~~888888888888888 |");
    let mut hidden = false;
    for tick in 0..70 {
        rt.frame(1.0 / 240.0);
        let code = by_suffix(&rt, "/r1/c0");
        let digits = by_suffix(&rt, "/r1/c1");
        let n = ink(&rt, &code, tick).len();
        assert!(matches!(n, 0 | 5), "code glue split at {tick}: {n} glyphs");
        hidden |= n == 0;
        if tick > 50 { assert_eq!(n, 5); }
        assert!(masks(&rt, &digits).next().is_some(), "partial strike erased the word at {tick}");
    }
    assert!(hidden);
}

#[test]
fn fading_pill_keeps_its_logo_outline_and_background_behind_its_ink() {
    for prefix in ["", "See "] {
        check_fading_pill(prefix);
    }
}

fn check_fading_pill(prefix: &str) {
    use rune::render::{KIND_GLYPH, KIND_IMAGE, KIND_RECT};
    let mut rt = card("| A | B |\n|---|---|\n");
    append(&mut rt, &format!("| 11111111111111111111 | 2222222222 |\n| {prefix}[cargo test](plugin:chip) | 1 |"));
    let mut fading = false;
    for tick in 0..140 {
        rt.frame(1.0 / 480.0);
        let cell = by_suffix(&rt, "/r1/c0");
        let [x, y, w, h] = cell.rect.map(|v| 2.0 * v);
        let row = || rt.instances.iter().enumerate().filter(|(_, g)| {
            let [gx, gy, gw, gh] = g.rect;
            (y..y + h).contains(&(gy + gh * 0.5)) && (x..x + w).contains(&(gx + gw * 0.5))
                && gw > 0.0 && gh > 0.0
        });
        let shapes: Vec<_> = row().filter(|(_, g)| g.params[1] == KIND_RECT && g.params[0] > 0.0 && g.border[3] > 0.0).collect();
        let first = row().filter(|(_, g)| g.params[1] == KIND_GLYPH && g.fill[3] > 0.0).nth(prefix.trim().len());
        let logo = row().find(|(_, g)| g.params[1] == KIND_IMAGE && g.fill[3] > 0.0);
        assert_eq!(first.is_some(), logo.is_some(), "detached logo at {tick}");
        assert_eq!(first.is_none(), shapes.is_empty(), "detached background at {tick}");
        if let Some((i, _)) = first {
            let (index, image) = logo.unwrap();
            assert!(shapes.iter().all(|(j, _)| *j < i && *j < index), "foreground overpainted at {tick}");
            assert_eq!(image.fill[3], shapes[0].1.border[3], "logo faded separately at {tick}");
        }
        if let [(_, left), (_, right)] = &shapes[..] {
            fading = true;
            // These are two opacity windows on *one* capsule. An independently
            // rounded or bordered half would put a notch or a bar at the join.
            assert_eq!(left.rect, right.rect, "two shapes at {tick}");
            assert_eq!(left.clip[2], right.clip[0], "gap or overlap at {tick}");
            assert!((left.rect[0]..left.rect[0] + left.rect[2]).contains(&left.clip[2]));
            assert_eq!(left.radii, right.radii);
            assert!(left.radii.iter().all(|r| *r > 0.0));
            assert!(left.border[3] > right.border[3]);
        }
        if tick > 100 { assert_eq!(shapes.len(), 1); }
    }
    assert!(fading, "second word never faded alongside the first");
}

#[test]
fn inline_math_without_glyphs_obeys_the_same_clearance_and_start_fallback() {
    let mut rt = card("| A | B |\n|---|---:|\n");
    append(&mut rt, "| 1111111111111111 | 2222222222 |\n| $x$ | $wide$ |");
    let mut hidden = false;
    for tick in 0..70 {
        rt.frame(1.0 / 240.0);
        let a = by_suffix(&rt, "/r1/c0");
        let b = by_suffix(&rt, "/r1/c1");
        let image = |width: f32| rt.instances.iter().find(|g| {
            g.params[1] == rune::render::KIND_IMAGE && g.fill[3] > 0.0
                && (g.rect[2] / 2.0 - width).abs() < 0.1
                && (a.rect[1]..a.rect[1] + a.rect[3]).contains(&(g.rect[1] / 2.0))
        });
        if let Some(g) = image(60.0) {
            assert!((g.rect[0] + g.rect[2]) / 2.0 <= a.rect[0] + a.rect[2] + 0.2, "sliced math at {tick}");
        } else {
            hidden = true;
            assert!(tick < 50, "missing formula at {tick}");
        }
        let wide = image(240.0).unwrap_or_else(|| {
            let images: Vec<_> = rt.instances.iter().filter(|g| g.params[1] == rune::render::KIND_IMAGE).map(|g| g.rect).collect();
            panic!("missing overwide formula at {tick}: {images:?} in {:?}", b.rect);
        });
        assert!((wide.rect[0] / 2.0 - b.rect[0] - 12.0).abs() < 0.2,
            "formula moved off Start at {tick}: {:?} in {:?}", wide.rect, b.rect);
    }
    assert!(hidden);
}

pub(super) fn mask_center(rt: &Runtime<StreamDoc>, g: &rune::render::Instance) -> [f32; 2] {
    assert!(g.radii[3] == 0.0 && !g.is_lcd_glyph());
    let page = rt.text.atlas.page_data(g.params[2] as usize).unwrap();
    let mut moment = [0.0; 2];
    let mut mass = 0.0;
    for y in 0..g.rect[3] as usize {
        let start = (g.uv[1] as usize + y) * rune::text::ATLAS_SIZE as usize + g.uv[0] as usize;
        for x in 0..g.rect[2] as usize {
            let a = page[start + x] as f32;
            mass += a;
            moment[0] += a * x as f32;
            moment[1] += a * y as f32;
        }
    }
    assert!(mass > 0.0);
    std::array::from_fn(|k| (g.rect[k] - 0.5).ceil() + moment[k] / mass)
}

#[test]
fn undo_the_undo_wrap_moves_ink_at_subpixel_speed_on_both_axes() {
    use rune::{FontSmoothing, text::outline::Support};
    let promoted = |direct, smoothing| {
        let k = Kit::neutral(true);
        let mut rt = new_rt(StreamDoc {
            src: "| Name | Qty |\n|---|---:|\n| Box | 3 |\n| Undo the undo | 2 |".into(),
            style: MarkdownStyle::from_kit(&k).table_card(&k).table_full_width(false)
                .table_cell_padding(12.0, 9.0).text_width(600.0),
            width: 600.0, streaming: true, streaming_motion: true, scroll_wide: true,
        }, 2.0);
        rt.set_font_smoothing(smoothing);
        rt.paint_buffers_mut().atlas.outlines.set_support(if direct { Support::Drawn } else { Support::Unavailable });
        rt.set_outline_gliding(direct);
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);
        push_chunk(&mut rt, "\n| New | 4 |");
        rt
    };
    // The same 'n' in the first and last words cancels its bearings and
    // any scrolling. A fractional atlas quad alone does not move the ink:
    // the shader fetches the texel at floor(pixel centre - rect origin).
    let relative = |rt: &Runtime<StreamDoc>, direct: bool| {
        let [x, y, w, h] = by_suffix(rt, "/r1/c0").rect.map(|v| 2.0 * v);
        let letters: Vec<_> = rt.instances.iter().filter(|g| {
            let [l, t, w0, h0] = g.rect;
            g.params[1] == rune::render::KIND_GLYPH && g.fill[3] > 0.0
                && (x..x + w).contains(&(l + w0 * 0.5)) && (y..y + h).contains(&(t + h0 * 0.5))
        }).collect();
        assert_eq!(letters.len(), 11, "lost a letter during wrap");
        if direct && letters[1].radii[3] == 0.0 { return None; }
        let ink = |i: usize| {
            let g = letters[i];
            if direct {
                assert!(g.radii[3] > 0.0);
                return [g.radii[0], g.radii[1]];
            }
            mask_center(rt, g)
        };
        let (a, b) = (ink(1), ink(8));
        Some([b[0] - a[0], b[1] - a[1]])
    };
    let mut direct = promoted(true, FontSmoothing::WindfoilChromium);
    let mut off = promoted(false, FontSmoothing::Off);
    let mut windfoil = promoted(false, FontSmoothing::WindfoilChromium);
    let mut samples = Vec::new();
    for _ in 0..180 {
        direct.frame(1.0 / 480.0);
        off.frame(1.0 / 480.0);
        windfoil.frame(1.0 / 480.0);
        if let Some(pen) = relative(&direct, true) {
            samples.push((pen, [relative(&off, false).unwrap(), relative(&windfoil, false).unwrap()]));
        }
    }
    // Each rasterizer quantizes resting pens its own way. Compare travel
    // from that resting position, not the absolute bearing of the letter.
    let &(rest, landed) = samples.last().expect("no moving outline pens");
    for (mode, end) in landed.iter().enumerate() {
        let mut peak = [0.0f32; 2];
        let mut fractional = [0; 2];
        let mut tail = Vec::new();
        for (pen, masks) in &samples {
            for k in 0..2 {
                let expected = pen[k] - rest[k];
                let measured = masks[mode][k] - end[k];
                peak[k] = peak[k].max((expected - measured).abs());
                if (measured - measured.round()).abs() > 0.15 { fractional[k] += 1; }
                if k == 1 && (0.25..2.5).contains(&expected) { tail.push((expected, measured)); }
            }
        }
        let mode = ["Off", "Windfoil"][mode];
        eprintln!("{mode}: fractional samples {fractional:?}, peak error {peak:?}px, slow tail (pen, ink): {tail:?}");
        assert!(tail.len() >= 5 && fractional.iter().all(|&n| n >= 20) && peak.iter().all(|&e| e < 0.3),
            "{mode} lost subpixel motion");
    }
}
