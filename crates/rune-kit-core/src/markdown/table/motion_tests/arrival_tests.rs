use super::*;

#[test]
fn entering_row_joins_every_moving_column_through_the_next_promotion() {
    let dt = 1.0 / 120.0;
    for (card, delay) in [(true, 0), (false, 3)] {
        let kit = Kit::neutral(true);
        let style = MarkdownStyle::from_kit(&kit);
        let style = if card { style.table_card(&kit) } else { style };
        let mut rt = new_rt(
            StreamDoc {
                src: "| Item | Min | Max | Stock |\n|---|---|---|---|\n| Cup | 1 | 2 | yes |\n| Hat | 2 | 4 | no |\n| Red oak box | 3 | 6 | yes |".into(),
                style: style.table_full_width(false).table_cell_padding(12.0, 9.0).table_header_pad(12.0, 7.0).text_width(680.0),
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
                    "card={card}, tick {tick}: {body} {b:?} detached from {head} {a:?}"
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
            }
        }
    }
}
