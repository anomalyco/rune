use super::*;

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
