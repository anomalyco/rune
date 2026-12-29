use super::*;
use rune::{Cx, Env, Key, KeyEvent, Mods, PillStyle, Runtime};

static DOT: Icon = Icon {
    name: "md-test-dot",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="6" fill="currentColor"/>"#,
};

fn make_icon_px(r: u8, g: u8, b: u8) -> Pixels {
    let px = Pixels::new();
    let mut rgba = Vec::with_capacity(8 * 8 * 4);
    for _ in 0..(8 * 8) {
        rgba.extend_from_slice(&[r, g, b, 255]);
    }
    px.set(8, 8, rgba);
    px
}

fn close_color(a: [f32; 4], b: [f32; 4]) -> bool {
    (0..4).all(|i| (a[i] - b[i]).abs() < 0.02)
}

fn image_rects<S>(rt: &Runtime<S>) -> Vec<[f32; 4]> {
    rt.instances
        .iter()
        .filter(|q| q.params[1] == rune::render::KIND_IMAGE)
        .map(|q| q.rect)
        .collect()
}

#[test]
fn link_mark_draws_for_custom_scheme_with_and_without_link_icons() {
    for with_link_icons in [false, true] {
        let px = make_icon_px(40, 200, 100);
        let mut rt = Runtime::new(
            (px, with_link_icons),
            |(px, with_icons): &(Pixels, bool), _: &mut Cx<(Pixels, bool)>| {
                let icon = px.clone();
                let mut style = MarkdownStyle::neutral(true);
                if *with_icons {
                    style = style.link_icons(14.0, 4.0);
                }
                col().w(400.0).child(
                    Markdown::new("Ask [Heron](agent:heron) about it.")
                        .link_mark(move |url| {
                            url.starts_with("agent:")
                                .then(|| InlineIcon::image(icon.clone()).size(10.0).gap(5.0))
                        })
                        .render(&style),
                )
            },
            (420.0, 100.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let imgs = image_rects(&rt);
        assert_eq!(imgs.len(), 1, "with_link_icons={with_link_icons}: expected 1 mark image, got {imgs:?}");
        assert!(
            (imgs[0][2] - 10.0).abs() <= 1.0 && (imgs[0][3] - 10.0).abs() <= 1.0,
            "mark keeps its own size (10pt), got {:?}",
            imgs[0],
        );
    }

    // Glyph mark renders in its own colour without `MarkdownStyle::link_icons`.
    const GREEN: Color = Color { r: 0.1, g: 0.85, b: 0.3, a: 1.0 };
    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            col().w(400.0).child(
                Markdown::new("Ask [Heron](agent:heron) about it.")
                    .link_mark(|url| {
                        url.starts_with("agent:")
                            .then(|| InlineIcon::glyph(&DOT).size(8.0).gap(5.0).color(GREEN))
                    })
                    .render(&MarkdownStyle::neutral(true)),
            )
        },
        (420.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    let want = GREEN.premul(1.0);
    assert!(
        rt.instances.iter().any(|q| q.params[1] == rune::render::KIND_GLYPH && close_color(q.fill, want)),
        "expected glyph mark tinted in GREEN",
    );

    // Without `link_mark`, custom schemes still receive no icon from `link_icons` + `link_favicon`.
    let px = make_icon_px(200, 80, 40);
    let mut rt = Runtime::new(
        px,
        |px: &Pixels, _: &mut Cx<Pixels>| {
            let icon = px.clone();
            col().w(400.0).child(
                Markdown::new("Ask [Heron](agent:heron) about it.")
                    .link_favicon(move |_| Some(icon.clone()))
                    .render(&MarkdownStyle::neutral(true).link_icons(14.0, 4.0)),
            )
        },
        (420.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(image_rects(&rt).is_empty(), "without link_mark, non-http links stay unmarked");
}

#[test]
fn link_mark_replaces_web_link_icon_and_falls_back_on_none() {
    struct App {
        mark_px: Pixels,
        fav_px: Pixels,
        fav_asked: Rc<RefCell<Vec<String>>>,
    }

    let fav_asked: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        App {
            mark_px: make_icon_px(20, 180, 90),
            fav_px: make_icon_px(220, 120, 30),
            fav_asked: fav_asked.clone(),
        },
        |s: &App, _: &mut Cx<App>| {
            let mark_px = s.mark_px.clone();
            let fav_px = s.fav_px.clone();
            let asked = s.fav_asked.clone();
            let style = MarkdownStyle::neutral(true).link_icons(14.0, 4.0);
            col().w(560.0).child(
                Markdown::new(
                    "[Marked](https://marked.example/a) [Other](https://other.example/b) [GH](https://github.com/org/repo)",
                )
                .link_mark(move |url| {
                    (url.contains("marked.example") || url.contains("github.com"))
                        .then(|| InlineIcon::image(mark_px.clone()).size(8.0).gap(5.0))
                })
                .link_favicon(move |url| {
                    asked.borrow_mut().push(url.to_owned());
                    Some(fav_px.clone())
                })
                .render(&style),
            )
        },
        (580.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let asked = fav_asked.borrow().clone();
    assert!(!asked.is_empty());
    assert!(
        asked.iter().all(|u| u == "https://other.example/b"),
        "link_mark must suppress link_favicon on matched web links: {asked:?}",
    );

    let imgs = image_rects(&rt);
    assert_eq!(imgs.len(), 3, "expected 2 marks + 1 fallback favicon, got {imgs:?}");
    let small = imgs.iter().filter(|r| (r[2] - 8.0).abs() <= 1.0).count();
    let large = imgs.iter().filter(|r| (r[2] - 14.0).abs() <= 1.0).count();
    assert_eq!((small, large), (2, 1), "expected two 8pt marks and one 14pt favicon, got {imgs:?}");
}

#[test]
fn link_mark_skips_pills_empty_labels_and_refused_targets() {
    struct App {
        px: Pixels,
        asked: Rc<RefCell<Vec<String>>>,
    }

    let asked: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        App { px: make_icon_px(90, 140, 240), asked: asked.clone() },
        |s: &App, _: &mut Cx<App>| {
            let px = s.px.clone();
            let asked = s.asked.clone();
            col().w(600.0).child(
                Markdown::new(
                    "[Ok](agent:ok) [Pill](agent:pill) [](agent:empty) [   ](agent:blank) [No](agent:blocked)",
                )
                .link_targets(|url| url != "agent:blocked")
                .link_pill(|url| (url == "agent:pill").then(|| (PillStyle::new(), None)))
                .link_mark(move |url| {
                    asked.borrow_mut().push(url.to_owned());
                    Some(InlineIcon::image(px.clone()).size(10.0).gap(4.0))
                })
                .on_link(|_: &mut App, _| {})
                .render(&MarkdownStyle::neutral(true)),
            )
        },
        (620.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let urls = asked.borrow().clone();
    assert!(urls.iter().any(|u| u == "agent:ok"), "expected agent:ok to be queried: {urls:?}");
    for forbidden in ["agent:pill", "agent:blocked"] {
        assert!(!urls.iter().any(|u| u == forbidden), "{forbidden} must not query link_mark: {urls:?}");
    }
    let imgs = image_rects(&rt);
    assert_eq!(imgs.len(), 1, "only [Ok](agent:ok) should render a mark, got {imgs:?}");
}

#[test]
fn link_mark_draws_on_inline_code_links_while_link_icons_skip_them() {
    struct App {
        mark_px: Pixels,
        fav_px: Pixels,
        fav_asked: Rc<RefCell<Vec<String>>>,
    }

    let fav_asked: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        App {
            mark_px: make_icon_px(40, 200, 120),
            fav_px: make_icon_px(220, 100, 40),
            fav_asked: fav_asked.clone(),
        },
        |s: &App, _: &mut Cx<App>| {
            let mark_px = s.mark_px.clone();
            let fav_px = s.fav_px.clone();
            let asked = s.fav_asked.clone();
            let style = MarkdownStyle::neutral(true).link_icons(14.0, 4.0);
            col().w(720.0).child(
                Markdown::new(
                    "Ask `agent:heron`, [`wren`](agent:wren), `https://marked.example/a`, and `https://plain.example/x`.",
                )
                .autolink_code(true)
                .on_link(|_: &mut App, _| {})
                .code_link(Color::WHITE, |code| code.starts_with("agent:").then(|| code.to_owned()))
                .link_mark(move |url| {
                    (url.starts_with("agent:") || url.contains("marked.example"))
                        .then(|| InlineIcon::image(mark_px.clone()).size(8.0).gap(5.0))
                })
                .link_favicon(move |url| {
                    asked.borrow_mut().push(url.to_owned());
                    Some(fav_px.clone())
                })
                .render(&style),
            )
        },
        (740.0, 140.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    assert!(
        fav_asked.borrow().is_empty(),
        "link_favicon must still skip links inside inline code: {:?}",
        fav_asked.borrow(),
    );
    let imgs = image_rects(&rt);
    assert_eq!(imgs.len(), 3, "expected marks on the 3 matched inline-code links, got {imgs:?}");
    assert!(imgs.iter().all(|r| (r[2] - 8.0).abs() <= 1.0), "expected only 8pt marks, got {imgs:?}");

    // Table columns reserve room for a mark on a `code_link` and invalidate on unkeyed/keyed changes.
    struct TableApp {
        px: Pixels,
        mark: Option<(f32, f32)>,
        key: Option<u32>,
    }
    const TABLE_SRC: &str = "| Who | Role |\n| --- | --- |\n| `agent:heron` | Scout |";
    let col0_width = |rt: &Runtime<TableApp>| -> f32 {
        rt.elements()
            .into_iter()
            .find(|e| e.role == "cell" && e.key.as_deref() == Some("c0"))
            .expect("first body cell")
            .rect[2]
    };
    let mut trt = Runtime::new(
        TableApp { px: make_icon_px(80, 180, 220), mark: None, key: None },
        |s: &TableApp, _: &mut Cx<TableApp>| {
            let px = s.px.clone();
            let mut md = Markdown::new(TABLE_SRC)
                .code_link(Color::WHITE, |code| code.starts_with("agent:").then(|| code.to_owned()));
            if let Some((size, gap)) = s.mark {
                md = md.link_mark(move |url| {
                    (url == "agent:heron").then(|| InlineIcon::image(px.clone()).size(size).gap(gap))
                });
                if let Some(k) = s.key {
                    md = md.link_mark_key(k);
                }
            }
            col().w(480.0).child(md.render(&MarkdownStyle::neutral(true)))
        },
        (500.0, 200.0),
        Env::new(true, 1.0),
    );
    trt.frame(0.0);
    let plain_w = col0_width(&trt);
    let settle = |rt: &mut Runtime<TableApp>| {
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(0.0);
    };
    trt.update(|s, _| s.mark = Some((12.0, 6.0)));
    settle(&mut trt);
    let small_w = col0_width(&trt);
    assert!(small_w > plain_w + 12.0, "expected marked code-link col ({small_w}) > plain ({plain_w})");
    trt.update(|s, _| s.mark = Some((28.0, 8.0)));
    settle(&mut trt);
    let wide_w = col0_width(&trt);
    assert!(wide_w > small_w + 12.0, "expected wider unkeyed code-link col ({wide_w}) > small ({small_w})");
    trt.update(|s, _| {
        s.mark = Some((10.0, 4.0));
        s.key = Some(1);
    });
    settle(&mut trt);
    let keyed_small = col0_width(&trt);
    trt.update(|s, _| {
        s.mark = Some((30.0, 8.0));
        s.key = Some(2);
    });
    settle(&mut trt);
    let keyed_wide = col0_width(&trt);
    assert!(keyed_wide > keyed_small + 16.0, "expected wider keyed code-link col ({keyed_wide}) > ({keyed_small})");

    // Unkeyed `link_mark` on a settled inline-code link rebuilds when its returned icon changes.
    struct StreamApp {
        px: Pixels,
        size: Option<f32>,
    }
    let mut srt = Runtime::new(
        StreamApp { px: make_icon_px(60, 210, 140), size: None },
        |s: &StreamApp, _: &mut Cx<StreamApp>| {
            let px = s.px.clone();
            let size = s.size;
            col().w(480.0).child(
                Markdown::new("Ask `agent:heron`.\n\nTail.")
                    .streaming(true)
                    .code_link(Color::WHITE, |code| code.starts_with("agent:").then(|| code.to_owned()))
                    .link_mark(move |url| {
                        size.filter(|_| url == "agent:heron")
                            .map(|sz| InlineIcon::image(px.clone()).size(sz).gap(4.0))
                    })
                    .render(&MarkdownStyle::neutral(true)),
            )
        },
        (500.0, 160.0),
        Env::new(true, 1.0),
    );
    srt.frame(0.0);
    assert!(image_rects(&srt).is_empty());
    srt.update(|s, _| s.size = Some(10.0));
    srt.frame(1.0 / 60.0);
    assert_eq!(image_rects(&srt).len(), 1);
    srt.update(|s, _| s.size = Some(16.0));
    srt.frame(2.0 / 60.0);
    let imgs = image_rects(&srt);
    assert_eq!(imgs.len(), 1);
    assert!((imgs[0][2] - 16.0).abs() <= 1.0, "expected updated 16pt mark, got {:?}", imgs[0]);
}

#[test]
fn link_mark_stays_with_first_word_opens_and_copies_without_icon() {
    // Narrow wrap: the mark moves onto the same line as the link's first word.
    let px = make_icon_px(220, 90, 90);
    let mut wrap_rt = Runtime::new(
        px,
        |px: &Pixels, _: &mut Cx<Pixels>| {
            let icon = px.clone();
            col().w(130.0).child(
                Markdown::new("Please go ask [Heron](agent:heron) right away.")
                    .link_mark(move |url| {
                        (url == "agent:heron").then(|| InlineIcon::image(icon.clone()).size(12.0).gap(4.0))
                    })
                    .on_link(|_: &mut Pixels, _| {})
                    .render(&MarkdownStyle::neutral(true)),
            )
        },
        (150.0, 200.0),
        Env::new(true, 1.0),
    );
    wrap_rt.frame(0.0);
    let img = image_rects(&wrap_rt).into_iter().next().expect("wrapped mark image");
    let link_el = wrap_rt
        .elements()
        .into_iter()
        .find(|e| e.role == "link" && e.key.as_deref() == Some("agent:heron"))
        .expect("wrapped link element");
    let img_cy = img[1] + img[3] * 0.5;
    assert!(
        img_cy >= link_el.rect[1] - 2.0 && img_cy <= link_el.rect[1] + link_el.rect[3] + 2.0,
        "mark ({img:?}) must stay on the same line as the link's first word ({:?})",
        link_el.rect,
    );

    // Click opens the link; select-all + copy produces plain text without the icon.
    struct App {
        px: Pixels,
        opened: Vec<String>,
    }
    let mut rt = Runtime::new(
        App { px: make_icon_px(50, 180, 220), opened: Vec::new() },
        |s: &App, _: &mut Cx<App>| {
            let icon = s.px.clone();
            col().w(420.0).child(
                Markdown::new("Ask [Heron](agent:heron) now.")
                    .selectable(true)
                    .link_mark(move |url| {
                        (url == "agent:heron").then(|| InlineIcon::image(icon.clone()).size(10.0).gap(4.0))
                    })
                    .on_link(|st: &mut App, url| st.opened.push(url.to_owned()))
                    .render(&MarkdownStyle::neutral(true)),
            )
        },
        (440.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let (lx, ly) = rt.find("agent:heron").expect("link target");
    rt.pointer_move(lx, ly);
    rt.pointer_down(lx, ly);
    rt.pointer_up(lx, ly);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.opened, ["agent:heron"]);

    let img = image_rects(&rt).into_iter().next().expect("mark image");
    let iy = img[1] + img[3] * 0.5;
    rt.pointer_move(2.0, iy);
    rt.pointer_down(2.0, iy);
    rt.pointer_up(2.0, iy);
    rt.frame(2.0 / 60.0);
    let cmd = Mods { cmd: true, ..Mods::default() };
    rt.key(KeyEvent { key: Key::Command('a'), mods: cmd });
    rt.frame(3.0 / 60.0);
    rt.key(KeyEvent { key: Key::Command('c'), mods: cmd });
    rt.frame(4.0 / 60.0);
    assert_eq!(rt.copy_request.as_deref(), Some("Ask Heron now."));
}

#[test]
fn link_mark_widens_table_column_and_invalidates_width_cache() {
    struct TableApp {
        px: Pixels,
        mark: Option<(f32, f32)>,
        key: Option<u32>,
    }
    const TABLE_SRC: &str = "| Who | Role |\n| --- | --- |\n| [Heron](agent:heron) | Scout |";

    let col0_width = |rt: &Runtime<TableApp>| -> f32 {
        rt.elements()
            .into_iter()
            .find(|e| e.role == "cell" && e.key.as_deref() == Some("c0"))
            .expect("first body cell")
            .rect[2]
    };

    let mut rt = Runtime::new(
        TableApp { px: make_icon_px(120, 200, 80), mark: None, key: None },
        |s: &TableApp, _: &mut Cx<TableApp>| {
            let px = s.px.clone();
            let mark = s.mark;
            let mut md = Markdown::new(TABLE_SRC);
            if let Some((size, gap)) = mark {
                md = md.link_mark(move |url| {
                    (url == "agent:heron").then(|| InlineIcon::image(px.clone()).size(size).gap(gap))
                });
                if let Some(k) = s.key {
                    md = md.link_mark_key(k);
                }
            }
            col().w(480.0).child(md.render(&MarkdownStyle::neutral(true)))
        },
        (500.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let plain_w = col0_width(&rt);

    let settle = |rt: &mut Runtime<TableApp>| {
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(0.0);
    };

    // Unkeyed mark widens the column and invalidates when size/gap grows.
    rt.update(|s, _| s.mark = Some((12.0, 6.0)));
    settle(&mut rt);
    let small_w = col0_width(&rt);
    assert!(small_w > plain_w + 12.0, "expected marked col ({small_w}) > plain ({plain_w})");

    rt.update(|s, _| s.mark = Some((28.0, 8.0)));
    settle(&mut rt);
    let wide_w = col0_width(&rt);
    assert!(wide_w > small_w + 12.0, "expected wider unkeyed col ({wide_w}) > small ({small_w})");

    // Keyed mark invalidates cached table widths when `link_mark_key` changes.
    rt.update(|s, _| {
        s.mark = Some((10.0, 4.0));
        s.key = Some(1);
    });
    settle(&mut rt);
    let keyed_small = col0_width(&rt);
    rt.update(|s, _| {
        s.mark = Some((30.0, 8.0));
        s.key = Some(2);
    });
    settle(&mut rt);
    let keyed_wide = col0_width(&rt);
    assert!(keyed_wide > keyed_small + 16.0, "expected wider keyed col ({keyed_wide}) > ({keyed_small})");
}

#[test]
fn link_mark_key_memoises_and_invalidates_and_unkeyed_detects_changes() {
    use super::render::{memo_lookups, reset_memo_lookups};

    struct State {
        src: String,
        rev: u32,
        calls: Rc<Cell<usize>>,
        keyed: bool,
        style: MarkdownStyle,
    }

    let mut src = String::from("Ask [Heron](agent:heron) in c0.\n\n");
    for i in 1..66 {
        src.push_str(&format!("Settled paragraph {i} with plain prose.\n\n"));
    }
    src.push_str("Streaming tail");

    let calls = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        State {
            src,
            rev: 1,
            calls: calls.clone(),
            keyed: true,
            style: MarkdownStyle::neutral(true),
        },
        |s: &State, _| {
            let rev = s.rev;
            let mc = s.calls.clone();
            let px = make_icon_px((rev * 40) as u8, 120, 200);
            let mut md = Markdown::new(&s.src)
                .streaming(true)
                .on_link(|_: &mut State, _| {})
                .link_mark(move |url| {
                    mc.set(mc.get() + 1);
                    (url == "agent:heron")
                        .then(|| InlineIcon::image(px.clone()).size(6.0 + rev as f32 * 2.0).gap(4.0))
                });
            if s.keyed {
                md = md.link_mark_key(rev);
            }
            col().w(640.0).child(md.render(&s.style).key("md"))
        },
        (680.0, 3200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(calls.get() > 0);

    // Streaming token append: ZERO settled block rebuilds and ZERO link_mark re-queries.
    reset_block_builds();
    reset_memo_lookups();
    calls.set(0);
    rt.update(|s, _| s.src.push_str(" token1"));
    rt.frame(1.0 / 60.0);
    assert_eq!(block_builds(), 0, "settled mark-link chunks stay memoised across streaming tokens");
    assert_eq!(memo_lookups(), 4, "c0 (with mark link) + c1 (plain) + b64 + b65 = 4 memo lookups");
    assert_eq!(calls.get(), 0, "keyed link_mark must not re-run on memo hit");

    // Changing link_mark_key invalidates ONLY link-bearing chunk c0 (32 blocks; c1 stays cached).
    reset_block_builds();
    calls.set(0);
    rt.update(|s, _| s.rev = 2);
    rt.frame(2.0 / 60.0);
    assert_eq!(block_builds(), 32, "only link-bearing chunk c0 rebuilds on link_mark_key change");
    assert!(calls.get() > 0);

    // Unkeyed link_mark rebuilds the settled block when its returned icon changes.
    rt.update(|s, _| {
        s.keyed = false;
        s.rev = 3;
    });
    rt.frame(3.0 / 60.0);
    reset_block_builds();
    rt.update(|s, _| s.rev = 4);
    rt.frame(4.0 / 60.0);
    assert!(block_builds() >= 1, "unkeyed link_mark rebuilds settled block when output changes");
    let imgs = image_rects(&rt);
    assert_eq!(imgs.len(), 1);
    assert!((imgs[0][2] - 14.0).abs() <= 1.0, "expected updated 14pt mark, got {:?}", imgs[0]);

    // Non-streaming root-cached document also redraws on unkeyed mark change (None -> Some -> resized).
    struct StaticApp {
        px: Pixels,
        size: Option<f32>,
    }
    let mut srt = Runtime::new(
        StaticApp { px: make_icon_px(20, 220, 120), size: None },
        |s: &StaticApp, _| {
            let px = s.px.clone();
            let size = s.size;
            col().w(400.0).child(
                Markdown::new("Ask [Heron](agent:heron).")
                    .link_mark(move |url| {
                        size.filter(|_| url == "agent:heron")
                            .map(|sz| InlineIcon::image(px.clone()).size(sz).gap(4.0))
                    })
                    .render(&MarkdownStyle::neutral(true)),
            )
        },
        (420.0, 100.0),
        Env::new(true, 1.0),
    );
    srt.frame(0.0);
    assert!(image_rects(&srt).is_empty());
    srt.update(|s, _| s.size = Some(12.0));
    srt.frame(1.0 / 60.0);
    let imgs = image_rects(&srt);
    assert_eq!(imgs.len(), 1);
    assert!((imgs[0][2] - 12.0).abs() <= 1.0, "expected 12pt mark, got {:?}", imgs[0]);
}

#[test]
fn link_mark_draws_for_touching_links() {
    for src in [
        "[Alpha](agent:a) / [Beta](agent:b)",
        "[Alpha](agent:a)/[Beta](agent:b)",
        "[Alpha](agent:a)[Beta](agent:b)",
    ] {
        let px = make_icon_px(40, 200, 100);
        let mut rt = Runtime::new(
            (px, src),
            |(px, src): &(Pixels, &'static str), _: &mut Cx<(Pixels, &'static str)>| {
                let icon = px.clone();
                col().w(400.0).child(
                    Markdown::new(*src)
                        .on_link(|_: &mut (Pixels, &'static str), _| {})
                        .link_mark(move |url| {
                            url.starts_with("agent:")
                                .then(|| InlineIcon::image(icon.clone()).size(8.0).gap(5.0))
                        })
                        .render(&MarkdownStyle::neutral(true)),
                )
            },
            (420.0, 100.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let mut imgs = image_rects(&rt);
        assert_eq!(imgs.len(), 2, "src={src:?}: expected 2 mark images, got {imgs:?}");
        imgs.sort_by(|a, b| a[0].total_cmp(&b[0]));
        assert!(
            imgs[0][0] + imgs[0][2] <= imgs[1][0],
            "src={src:?}: expected disjoint mark images, got {imgs:?}",
        );
    }
}

#[test]
fn link_icon_table_column_accounts_for_pixel_rounding() {
    // Tight auto-sized table columns containing a bare link icon (`link_mark` or `link_icons`)
    // round `((size + gap) * scale).round()` during shaping, adding up to 0.5 device px (0.5 pt
    // at 1x, or e.g. 0.33 pt at 1.5x for integer `14.0 + 3.0`). Without rounding headroom, the
    // column comes up short and wraps onto 2 lines.
    const TABLE_SRC: &str =
        "| Link | Note |\n| --- | --- |\n| See [Heron](https://example.com/heron) | Ok |\n| Plain | Ok |";
    let px = make_icon_px(60, 180, 220);

    for scale in [1.0f32, 1.25, 1.5, 2.0] {
        // Fractional `link_mark` (`10.5 + 4.0 = 14.5` -> `15.0` at 1x).
        let mut rt = Runtime::new(
            px.clone(),
            |px: &Pixels, _: &mut Cx<Pixels>| {
                let icon = px.clone();
                col().w(480.0).child(
                    Markdown::new(TABLE_SRC)
                        .link_mark(move |_| Some(InlineIcon::image(icon.clone()).size(10.5).gap(4.0)))
                        .render(&MarkdownStyle::neutral(true)),
                )
            },
            (500.0, 200.0),
            Env::new(true, scale),
        );
        rt.frame(0.0);
        let els = rt.elements();
        let r0 = els.iter().find(|e| e.role == "row" && e.key.as_deref() == Some("r0")).expect("r0");
        let r1 = els.iter().find(|e| e.role == "row" && e.key.as_deref() == Some("r1")).expect("r1");
        assert!(
            (r0.rect[3] - r1.rect[3]).abs() <= 1.0,
            "link_mark at scale={scale}: tight auto-sized icon row wrapped: r0={:?} r1={:?}",
            r0.rect,
            r1.rect,
        );

        // Integer `MarkdownStyle::link_icons(14.0, 3.0)` (`17.0 * 1.5 = 25.5` -> `26.0 / 1.5 = 17.333`).
        let mut rt_icon = Runtime::new(
            px.clone(),
            |px: &Pixels, _: &mut Cx<Pixels>| {
                let icon = px.clone();
                col().w(480.0).child(
                    Markdown::new(TABLE_SRC)
                        .link_favicon(move |_| Some(icon.clone()))
                        .render(&MarkdownStyle::neutral(true).link_icons(14.0, 3.0)),
                )
            },
            (500.0, 200.0),
            Env::new(true, scale),
        );
        rt_icon.frame(0.0);
        let els = rt_icon.elements();
        let r0 = els.iter().find(|e| e.role == "row" && e.key.as_deref() == Some("r0")).expect("r0");
        let r1 = els.iter().find(|e| e.role == "row" && e.key.as_deref() == Some("r1")).expect("r1");
        assert!(
            (r0.rect[3] - r1.rect[3]).abs() <= 1.0,
            "link_icons at scale={scale}: tight auto-sized icon row wrapped: r0={:?} r1={:?}",
            r0.rect,
            r1.rect,
        );
    }
}
