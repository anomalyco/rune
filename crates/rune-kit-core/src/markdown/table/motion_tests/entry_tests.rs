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
