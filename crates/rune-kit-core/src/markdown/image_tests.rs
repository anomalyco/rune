use std::sync::Arc;

use rune::a11y::NodeId;
use rune::{Cx, Env, ImageCache, Runtime};

use super::*;

fn test_picture(w: u32, h: u32) -> Image {
    let cache = ImageCache::new(Arc::new(|| {}));
    let image = cache.rgba(w, h, [40u8, 80, 120, 255].repeat((w * h) as usize));
    image.wait().unwrap();
    image
}

fn find_by_suffix<S: 'static>(rt: &Runtime<S>, suffix: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.path.ends_with(suffix))
        .unwrap_or_else(|| panic!("missing element ending with {suffix:?}"))
}

fn ak_node_id_by_author_id<S: 'static>(rt: &Runtime<S>, author_id: &str) -> NodeId {
    rt.accessibility_tree()
        .nodes
        .into_iter()
        .find(|(_, node)| node.author_id() == Some(author_id))
        .map(|(id, _)| id)
        .unwrap_or_else(|| panic!("missing AccessKit node with author_id {author_id:?}"))
}

#[test]
fn missing_image_glyph_leaves_six_points_before_alt_text() {
    fn view(_: &(), _: &mut rune::Cx<()>) -> El {
        Markdown::new("![Drawn diagram](missing.png)").build(&crate::Kit::neutral(true))
    }
    let mut rt = rune::Runtime::new((), view, (400.0, 200.0), rune::Env::default());
    rt.frame(0.0);
    let elements = rt.elements();
    let image = elements.iter().find(|e| e.role == "image" && e.label.as_deref() == Some("Drawn diagram")).unwrap();
    let label = elements.iter().find(|e| e.text.as_deref() == Some("Drawn diagram")).unwrap();
    assert_eq!(label.rect[0] - image.rect[0], 16.0 + 6.0);
}

#[test]
fn image_frame_key_survives_block_key_with_accesskit_press_and_stable_focus() {
    struct State {
        picture: Image,
        clicks: usize,
        rev: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let pic = s.picture.clone();
        col()
            .w(480.0)
            .child(text(format!("rev {}", s.rev)).key("rev"))
            .child(
                Markdown::new("![Diagram](diagram.svg)")
                    .images(move |_| Some(pic.clone()))
                    .image_frame(|el, _| {
                        el.key("open-diagram")
                            .focusable(true)
                            .on_press(|st: &mut State| st.clicks += 1)
                    })
                    .build(&crate::Kit::neutral(true))
                    .key("md"),
            )
    }

    let mut rt = Runtime::new(
        State { picture: test_picture(160, 80), clicks: 0, rev: 0 },
        view,
        (480.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let img = find_by_suffix(&rt, "md/b0/open-diagram");
    assert_eq!(img.key.as_deref(), Some("open-diagram"));
    assert_eq!(img.role, "image");
    assert_eq!(img.label.as_deref(), Some("Diagram"));
    assert!(rt.duplicate_keys().is_empty());

    let node_id_before = ak_node_id_by_author_id(&rt, "open-diagram");

    // Focus the keyed image and verify press + identity/focus survival across commits.
    rt.update(|_, tx| tx.focus("open-diagram", true));
    rt.frame(1.0 / 60.0);
    assert!(find_by_suffix(&rt, "md/b0/open-diagram").focused);

    let [x, y, w, h] = find_by_suffix(&rt, "md/b0/open-diagram").rect;
    rt.pointer_down(x + w * 0.5, y + h * 0.5);
    rt.pointer_up(x + w * 0.5, y + h * 0.5);
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.clicks, 1);

    // Re-focus and trigger an unrelated state commit: NodeId and focus stay stable.
    rt.update(|_, tx| tx.focus("open-diagram", true));
    rt.frame(3.0 / 60.0);
    rt.update(|s, _| s.rev += 1);
    rt.frame(4.0 / 60.0);
    assert!(find_by_suffix(&rt, "md/b0/open-diagram").focused);
    assert_eq!(ak_node_id_by_author_id(&rt, "open-diagram"), node_id_before);
}

#[test]
fn image_frame_key_coexists_with_caller_block_keys_without_duplicates() {
    const DOC: &str = "Intro paragraph.\n\n![Diagram](diagram.svg)\n";
    let offset = DOC.find("![Diagram]").unwrap();

    struct State {
        picture: Image,
        offset: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let pic = s.picture.clone();
        col().w(480.0).child(
            Markdown::new(DOC)
                .block_keys([(s.offset, "hero-block")])
                .images(move |_| Some(pic.clone()))
                .image_frame(|el, _| el.key("open-diagram"))
                .build(&crate::Kit::neutral(true))
                .key("md"),
        )
    }

    let mut rt = Runtime::new(
        State { picture: test_picture(160, 80), offset },
        view,
        (480.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let outer = find_by_suffix(&rt, "md/hero-block");
    let inner = find_by_suffix(&rt, "md/hero-block/open-diagram");
    assert_eq!(outer.key.as_deref(), Some("hero-block"));
    assert_eq!(inner.key.as_deref(), Some("open-diagram"));
    assert_eq!(inner.role, "image");
    assert!(rt.duplicate_keys().is_empty());
}

#[test]
fn unkeyed_and_unframed_images_carry_block_key_directly_with_zero_wrapper() {
    struct State {
        picture: Image,
        framed: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let pic = s.picture.clone();
        let mut md = Markdown::new("![Diagram](diagram.svg)").images(move |_| Some(pic.clone()));
        if s.framed {
            md = md.image_frame(|el, _| el.on_press(|_: &mut State| {}));
        }
        col().w(480.0).child(md.build(&crate::Kit::neutral(true)).key("md"))
    }

    for framed in [false, true] {
        let mut rt = Runtime::new(
            State { picture: test_picture(120, 60), framed },
            view,
            (480.0, 240.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let b0 = find_by_suffix(&rt, "md/b0");
        assert_eq!(b0.role, "image", "framed={framed}: b0 must sit directly on the image element");
        assert_eq!(b0.key.as_deref(), Some("b0"));
        let children: Vec<_> = rt
            .elements()
            .into_iter()
            .filter(|e| e.path.starts_with(&format!("{}/", b0.path)))
            .collect();
        assert!(children.is_empty(), "framed={framed}: unkeyed image must add no wrapper: {children:?}");
    }
}

#[test]
fn keyed_images_preserve_nested_paths_narrow_prose_width_and_collapsed_margins() {
    const NESTED_DOC: &str = concat!(
        "Before ![Split](split.png) After\n\n",
        "- item\n\n  ![ListPic](list.png)\n\n",
        "> ![QuotePic](quote.png)\n",
    );

    struct NestedState {
        picture: Image,
    }

    fn nested_view(s: &NestedState, _: &mut Cx<NestedState>) -> El {
        let pic = s.picture.clone();
        col().w(520.0).child(
            Markdown::new(NESTED_DOC)
                .images(move |_| Some(pic.clone()))
                .image_frame(|el, frame| el.key(format!("img-{}", frame.alt.to_ascii_lowercase())))
                .build(&crate::Kit::neutral(true))
                .key("md"),
        )
    }

    let mut nested = Runtime::new(
        NestedState { picture: test_picture(100, 50) },
        nested_view,
        (520.0, 800.0),
        Env::new(true, 1.0),
    );
    nested.frame(0.0);
    assert_eq!(find_by_suffix(&nested, "md/b1/img-split").role, "image");
    assert_eq!(find_by_suffix(&nested, "md/b3/i0/#1/b1/img-listpic").role, "image");
    assert_eq!(find_by_suffix(&nested, "md/b4/#1/b0/img-quotepic").role, "image");
    assert!(nested.duplicate_keys().is_empty());

    // Narrow keyed image under prose_width(480.0).prose_center(true) keeps its natural 120 pt max_w
    // inside the centred 480 pt prose column, and honours collapsed image_margin above and below.
    struct LayoutState {
        picture: Image,
    }

    fn layout_view(s: &LayoutState, _: &mut Cx<LayoutState>) -> El {
        let pic = s.picture.clone();
        let style = MarkdownStyle::neutral(true)
            .prose_width(480.0)
            .prose_center(true)
            .image_margin(18.0, 22.0);
        col().w(800.0).child(
            Markdown::new("Before.\n\n![Narrow](narrow.png)\n\nAfter.\n")
                .images(move |_| Some(pic.clone()))
                .image_frame(|el, _| el.key("open-narrow"))
                .render(&style)
                .key("md"),
        )
    }

    let mut layout = Runtime::new(
        LayoutState { picture: test_picture(120, 60) },
        layout_view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    layout.frame(0.0);

    let before = find_by_suffix(&layout, "md/b0").rect;
    let block = find_by_suffix(&layout, "md/b1").rect;
    let img = find_by_suffix(&layout, "md/b1/open-narrow").rect;
    let after = find_by_suffix(&layout, "md/b2").rect;

    assert!((block[0] - 160.0).abs() < 0.5 && (block[2] - 480.0).abs() < 0.5, "outer block centres at 480 pt: {block:?}");
    assert!((img[0] - 160.0).abs() < 0.5 && (img[2] - 120.0).abs() < 0.5, "narrow keyed image keeps 120 pt max_w: {img:?}");
    assert!(((block[1] - (before[1] + before[3])) - 18.0).abs() < 0.5, "top gap collapses to image_margin top 18 pt");
    assert!(((after[1] - (block[1] + block[3])) - 22.0).abs() < 0.5, "bottom gap collapses to image_margin bottom 22 pt");
}

#[test]
fn image_fallback_reserves_space_until_ready_and_falls_back_on_none() {
    struct State {
        picture: Option<Image>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let pic = s.picture.clone();
        col().w(480.0).child(
            Markdown::new("Before.\n\n![Diagram](diagram.png)\n\nAfter.\n")
                .images(move |_| pic.clone())
                .image_fallback(|src, alt| {
                    (src == "diagram.png" && alt == "Diagram")
                        .then(|| el().w_full().h(80.0).key("pending-diagram"))
                })
                .image_frame(|img, _| img.key("ready-diagram"))
                .build(&crate::Kit::neutral(true))
                .key("md"),
        )
    }

    let mut rt = Runtime::new(State { picture: None }, view, (480.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let placeholder = find_by_suffix(&rt, "md/b1/pending-diagram").rect;
    assert!((placeholder[3] - 80.0).abs() < 0.5, "placeholder height: {placeholder:?}");
    let after_pending = find_by_suffix(&rt, "md/b2").rect;

    let ready = test_picture(160, 80);
    rt.update(|s, _| s.picture = Some(ready.clone()));
    rt.frame(1.0 / 60.0);
    let shown = find_by_suffix(&rt, "md/b1/ready-diagram").rect;
    assert!((shown[3] - 80.0).abs() < 0.5, "ready image height: {shown:?}");
    let after_ready = find_by_suffix(&rt, "md/b2").rect;
    assert!(
        (after_ready[1] - after_pending[1]).abs() < 0.5,
        "following block shifted: pending={after_pending:?}, ready={after_ready:?}"
    );

    fn none_view(_: &(), _: &mut Cx<()>) -> El {
        Markdown::new("![Missing](other.png)")
            .missing_image(MissingImage::AltText)
            .image_fallback(|_, _| None)
            .build(&crate::Kit::neutral(true))
    }
    let mut rt_none = Runtime::new((), none_view, (400.0, 200.0), Env::default());
    rt_none.frame(0.0);
    let elements = rt_none.elements();
    assert!(elements.iter().any(|e| e.role == "image" && e.label.as_deref() == Some("Missing")));
    assert!(elements.iter().any(|e| e.text.as_deref() == Some("Missing")));
}
