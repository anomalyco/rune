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

fn spatial_offset<S>(rt: &Runtime<S>, g: &rune::render::Instance) -> [f32; 2] {
    rt.spatial_nodes().get(usize::from(g.spatial_id())).map_or([0.0; 2], |n| n.offset)
}

fn screen_rect<S>(rt: &Runtime<S>, g: &rune::render::Instance) -> [f32; 4] {
    let off = spatial_offset(rt, g);
    [g.rect[0] + off[0], g.rect[1] + off[1], g.rect[2], g.rect[3]]
}

fn screen_clip<S>(rt: &Runtime<S>, g: &rune::render::Instance) -> [f32; 4] {
    let nodes = rt.spatial_nodes();
    let mut sid = usize::from(g.spatial_id());
    let off = nodes.get(sid).map_or([0.0; 2], |n| n.offset);
    let mut clip = [g.clip[0] + off[0], g.clip[1] + off[1], g.clip[2] + off[0], g.clip[3] + off[1]];
    for _ in 0..4 {
        let Some(sn) = (sid != 0).then(|| nodes.get(sid)).flatten() else { break };
        clip = [
            clip[0].max(sn.clip[0]),
            clip[1].max(sn.clip[1]),
            clip[2].min(sn.clip[2]),
            clip[3].min(sn.clip[3]),
        ];
        sid = ((sn.meta >> 8) & 0xFF) as usize;
    }
    clip
}

// A rounded card can put the cell clip on a layer. Use the visible part
// of each mask so an overflowing word isn't counted in the next cell.
fn masks(rt: &Card, cell: &ElementInfo) -> impl Iterator<Item = ([f32; 4], [f32; 4])> {
    use rune::render::Kind;
    let [x, y, w, h] = cell.rect;
    let mut layers = Vec::<[f32; 4]>::new();
    rt.instances.iter().filter_map(move |g| {
        let kind = g.kind();
        if kind == Some(Kind::LayerEnd) {
            layers.pop().expect("unbalanced layer");
            return None;
        }
        let [mut l, mut t, mut r, mut b] = screen_clip(rt, g).map(|v| v / 2.0);
        if let Some(&[x0, y0, x1, y1]) = layers.last() {
            (l, t, r, b) = (l.max(x0), t.max(y0), r.min(x1), b.min(y1));
        }
        if kind == Some(Kind::Layer) {
            layers.push([l, t, r, b]);
            return None;
        }
        if kind != Some(Kind::Glyph) || g.fill[3] <= 0.0 { return None; }
        let [gx, gy, gw, gh] = screen_rect(rt, g).map(|v| v / 2.0);
        let (x0, x1) = (gx.max(l), (gx + gw).min(r));
        let (y0, y1) = (gy.max(t), (gy + gh).min(b));
        if x0 >= x1 || y0 >= y1 || !(x..x + w).contains(&((x0 + x1) * 0.5)) || !(y..y + h).contains(&((y0 + y1) * 0.5)) {
            return None;
        }
        Some(([gx - x, gy - y, gw, gh], [l - x, t - y, r - x, b - y]))
    })
}

// The fixtures use one mask per digit or letter.
fn ink(rt: &Card, cell: &ElementInfo, tick: usize) -> Vec<[f32; 4]> {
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
    use rune::render::Kind;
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
            let [_, top, _, height] = screen_rect(&rt, g).map(|v| v / 2.0);
            top > y + 4.0 && top + height < y + h - 4.0 && g.fill[3] > 0.0
        });
        let first = row().find(|g| g.kind() == Some(Kind::Glyph) && screen_rect(&rt, g)[0] / 2.0 >= x)
            .expect("open value must paint from the first frame");
        if first.radii[3] > 0.0 && cell.target[2] - w > 15.0 {
            // The outline shader reads its pen from radii, independently of the quad.
            let first_rect = screen_rect(&rt, first);
            let pen = (first.radii[0] + spatial_offset(&rt, first)[0]) / 2.0;
            assert!((pen - x - 12.0).abs() < 1.0 && (pen - first_rect[0] / 2.0).abs() < 3.0,
                "detached outline at {tick}: pen {pen}, quad {first_rect:?}, cell {:?}", cell.rect);
            outlines += 1;
        }
        let strike = row().find(|g| g.kind() == Some(Kind::Rect) && g.rect[3] <= 5.0 && g.rect[2] > 100.0)
            .expect("missing strike on the overwide line");
        assert!((screen_rect(&rt, strike)[0] / 2.0 - x - 12.0).abs() < 1.0, "strike slid off the value at {tick}");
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
                if g.kind() != Some(rune::render::Kind::Rect) || g.fill[3] <= 0.0 { continue; }
                let rect = screen_rect(&rt, g);
                let [l, t, width, height] = rect.map(|v| v / 2.0);
                if width < 2.0 || t < y + 5.0 || t + height > y + h - 5.0 || !(x..x + w).contains(&(l + width * 0.5)) {
                    continue;
                }
                assert!(l >= x - 0.5 && l + width <= x + w + 0.5,
                    "sliced decoration at {tick}, column {j}: {rect:?} vs {:?}", cell.rect);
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
                    let r = screen_rect(&rt, g);
                    g.kind() == Some(rune::render::Kind::Glyph) && g.fill[3] > 0.0
                        && (y..y + h).contains(&(r[1] / 2.0))
                        && (x + 7.0..x + 17.0).contains(&(r[0] / 2.0))
                }).expect("missing leading digit");
                if g.radii[3] > 0.0 {
                    assert!(outline);
                    // Windfoil keeps the resting quarter-pixel pen through
                    // the last sample, including the atlas handoff.
                    let target = 2.0 * (cell.target[0] + 12.0);
                    let pen = (target * 4.0).round() / 4.0 + 2.0 * (x - cell.target[0]);
                    let delta = g.radii[0] + spatial_offset(&rt, g)[0] - pen;
                    assert!(delta.abs() < 0.025,
                        "pen error {delta}px in {j} at {tick}: {:?}, cell {x} {w}", g.radii);
                    if cell.target[2] - w > 10.0 { *count += 1; }
                } else {
                    let rect = screen_rect(&rt, g);
                    assert_eq!(rect[0].fract(), 0.0, "fractional atlas origin in {j} at {tick}: {rect:?}");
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
    use rune::render::Kind;
    let mut rt = card("| A | B |\n|---|---|\n");
    append(&mut rt, &format!("| 11111111111111111111 | 2222222222 |\n| {prefix}[cargo test](plugin:chip) | 1 |"));
    let mut fading = false;
    for tick in 0..140 {
        rt.frame(1.0 / 480.0);
        let cell = by_suffix(&rt, "/r1/c0");
        let [x, y, w, h] = cell.rect.map(|v| 2.0 * v);
        let row = || rt.instances.iter().enumerate().filter(|(_, g)| {
            let [gx, gy, gw, gh] = screen_rect(&rt, g);
            (y..y + h).contains(&(gy + gh * 0.5)) && (x..x + w).contains(&(gx + gw * 0.5))
                && gw > 0.0 && gh > 0.0
        });
        let shapes: Vec<_> = row().filter(|(_, g)| g.kind() == Some(Kind::Rect) && g.params[0] > 0.0 && g.border[3] > 0.0).collect();
        let first = row().filter(|(_, g)| g.kind() == Some(Kind::Glyph) && g.fill[3] > 0.0).nth(prefix.trim().len());
        let logo = row().find(|(_, g)| g.kind() == Some(Kind::Image) && g.fill[3] > 0.0);
        assert_eq!(first.is_some(), logo.is_some(), "detached logo at {tick}");
        assert_eq!(first.is_none(), shapes.is_empty(), "detached background at {tick}");
        if let Some((i, _)) = first {
            let (index, image) = logo.unwrap();
            assert!(shapes.iter().all(|(j, _)| *j < i && *j < index), "foreground overpainted at {tick}");
            assert_eq!(image.fill[3], shapes[0].1.border[3], "logo faded separately at {tick}");
        }
        if let [(_, left), (_, right)] = &shapes[..] {
            fading = true;
            let (lr, rr) = (screen_rect(&rt, left), screen_rect(&rt, right));
            let (lc, rc) = (screen_clip(&rt, left), screen_clip(&rt, right));
            // These are two opacity windows on *one* capsule. An independently
            // rounded or bordered half would put a notch or a bar at the join.
            assert_eq!(lr, rr, "two shapes at {tick}");
            assert_eq!(lc[2], rc[0], "gap or overlap at {tick}");
            assert!((lr[0]..lr[0] + lr[2]).contains(&lc[2]));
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
            let r = screen_rect(&rt, g);
            g.kind() == Some(rune::render::Kind::Image) && g.fill[3] > 0.0
                && (r[2] / 2.0 - width).abs() < 0.1
                && (a.rect[1]..a.rect[1] + a.rect[3]).contains(&(r[1] / 2.0))
        });
        if let Some(g) = image(60.0) {
            let r = screen_rect(&rt, g);
            assert!((r[0] + r[2]) / 2.0 <= a.rect[0] + a.rect[2] + 0.2, "sliced math at {tick}");
        } else {
            hidden = true;
            assert!(tick < 50, "missing formula at {tick}");
        }
        let wide = image(240.0).unwrap_or_else(|| {
            let images: Vec<_> = rt.instances.iter()
                .filter(|g| g.kind() == Some(rune::render::Kind::Image))
                .map(|g| screen_rect(&rt, g))
                .collect();
            panic!("missing overwide formula at {tick}: {images:?} in {:?}", b.rect);
        });
        let wide_rect = screen_rect(&rt, wide);
        assert!((wide_rect[0] / 2.0 - b.rect[0] - 12.0).abs() < 0.2,
            "formula moved off Start at {tick}: {wide_rect:?} in {:?}", b.rect);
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
    let rect = screen_rect(rt, g);
    std::array::from_fn(|k| (rect[k] - 0.5).ceil() + moment[k] / mass)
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
            let [l, t, w0, h0] = screen_rect(rt, g);
            g.kind() == Some(rune::render::Kind::Glyph) && g.fill[3] > 0.0
                && (x..x + w).contains(&(l + w0 * 0.5)) && (y..y + h).contains(&(t + h0 * 0.5))
        }).collect();
        assert_eq!(letters.len(), 11, "lost a letter during wrap");
        if direct && letters[1].radii[3] == 0.0 { return None; }
        let ink = |i: usize| {
            let g = letters[i];
            if direct {
                assert!(g.radii[3] > 0.0);
                let off = spatial_offset(rt, g);
                return [g.radii[0] + off[0], g.radii[1] + off[1]];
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
