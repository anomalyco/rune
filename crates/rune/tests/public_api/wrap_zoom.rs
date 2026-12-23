use rune::{Cx, El, Env, Runtime, TextStyle, col, row, text};

fn view(_: &(), cx: &mut Cx<()>) -> El {
    cx.zoom(1.1);
    let label = |t: &str, key: &str| {
        row().padding(6.0).child(text(t).key(key).font(TextStyle::new(14.0, 500.0)))
    };
    let actions = row()
        .flex_wrap()
        .gap(8.0)
        .max_w_frac(1.0)
        .child(label("Show in folder", "a"))
        .child(label("Reload from disk", "b"));
    let said = text("Something went wrong and this sentence says what")
        .wrap()
        .grow(1.0)
        .flex_basis(260.0)
        .min_w(0.0);
    col().size(800.0, 600.0).child(
        col().w(300.0).child(
            row()
                .w_full()
                .flex_wrap()
                .items_start()
                .gap(8.0)
                .child(said)
                .child(actions),
        ),
    )
}

#[test]
fn two_labels_share_a_line_in_a_row_as_wide_as_both() {
    let mut rt = Runtime::new((), view, (800.0, 600.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let top = |key: &str| rt.presented(key).unwrap().0[1];
    assert_eq!(top("a"), top("b"));
}

#[test]
fn wrapping_row_at_max_content_keeps_single_line_across_zooms_and_scales() {
    struct Cfg {
        zoom: f32,
        left: &'static str,
        right: &'static str,
    }

    fn build(cfg: &Cfg, cx: &mut Cx<Cfg>) -> El {
        cx.zoom(cfg.zoom);
        let label = |t: &str, key: &str| {
            row().padding(6.0).child(text(t).key(key).font(TextStyle::new(14.0, 500.0)))
        };
        let actions = row()
            .flex_wrap()
            .gap(8.0)
            .max_w_frac(1.0)
            .child(label(cfg.left, "a"))
            .child(label(cfg.right, "b"));
        let said = text("Something went wrong and this sentence says what")
            .wrap()
            .grow(1.0)
            .flex_basis(260.0)
            .min_w(0.0);
        col().size(800.0, 600.0).child(
            col().w(300.0).child(
                row()
                    .w_full()
                    .flex_wrap()
                    .items_start()
                    .gap(8.0)
                    .child(said)
                    .child(actions),
            ),
        )
    }

    let pairs = [
        ("Show in folder", "Reload from disk"),
        ("Keep current", "Replace file"),
        ("Open log", "Retry now"),
    ];
    for scale in [1.0_f32, 2.0_f32] {
        for &(left, right) in &pairs {
            for pct in (70..=150).step_by(5) {
                let zoom = pct as f32 / 100.0;
                let mut rt = Runtime::new(
                    Cfg { zoom, left, right },
                    build,
                    (800.0, 600.0),
                    Env::new(true, scale),
                );
                rt.frame(0.0);
                let top_a = rt.presented("a").unwrap().0[1];
                let top_b = rt.presented("b").unwrap().0[1];
                assert_eq!(
                    top_a, top_b,
                    "wrapped unexpectedly for ({left:?}, {right:?}) at zoom={zoom} scale={scale}",
                );
            }
        }
    }
}

#[test]
fn wrapping_row_too_narrow_still_wraps_last_item() {
    fn build(_: &(), cx: &mut Cx<()>) -> El {
        cx.zoom(1.1);
        let label = |t: &str, key: &str| {
            row().padding(6.0).child(text(t).key(key).font(TextStyle::new(14.0, 500.0)))
        };
        // Both labels + 8 pt gap need ~240 pt; capping the row to 200 pt must still wrap.
        let actions = row()
            .w(200.0)
            .flex_wrap()
            .gap(8.0)
            .child(label("Show in folder", "a"))
            .child(label("Reload from disk", "b"));
        col().size(800.0, 600.0).child(actions)
    }

    let mut rt = Runtime::new((), build, (800.0, 600.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let top_a = rt.presented("a").unwrap().0[1];
    let top_b = rt.presented("b").unwrap().0[1];
    assert!(top_b > top_a + 10.0, "expected second label on a new line, got a={top_a} b={top_b}");
}
