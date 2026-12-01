//! `Markdown::missing_image` (`MissingImage::{Glyph, AltText, Hidden}`): default broken glyph,
//! alt-text-only fallback without glyph or zoom cursor, hidden mode, margins, ready-image
//! precedence, selectable/wrap_anywhere integration, and memo invalidation.

use rune::{Cursor, Cx, El, Env, Key, KeyEvent, Mods, Runtime, col};
use rune_kit::{Kit, Markdown, MissingImage};

struct State {
    src: String,
    mode: MissingImage,
    selectable: bool,
    wrap_anywhere: bool,
    streaming: bool,
    provide_image: bool,
}

impl State {
    fn new(src: &str, mode: MissingImage) -> Self {
        Self {
            src: src.to_owned(),
            mode,
            selectable: false,
            wrap_anywhere: false,
            streaming: false,
            provide_image: false,
        }
    }
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    thread_local! {
        static PICTURE: rune::Image = {
            let cache = rune::ImageCache::new(std::sync::Arc::new(|| {}));
            let image = cache.rgba(64, 32, [40u8, 80, 120, 255].repeat(64 * 32));
            image.wait().unwrap();
            image
        };
    }
    let mut md = Markdown::new(s.src.clone())
        .missing_image(s.mode)
        .selectable(s.selectable)
        .wrap_anywhere(s.wrap_anywhere)
        .streaming(s.streaming);
    if s.provide_image {
        let pic = PICTURE.with(|p| p.clone());
        md = md.images(move |_| Some(pic.clone()));
    }
    col().w_full().child(md.build(&Kit::neutral(true)))
}

fn run(s: State) -> Runtime<State> {
    let mut rt = Runtime::new(s, view, (480.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt
}

fn glyph_children(rt: &Runtime<State>, image_path: &str) -> Vec<rune::runtime::ElementInfo> {
    rt.elements()
        .into_iter()
        .filter(|e| e.path.starts_with(image_path) && e.path != image_path && e.text.is_none())
        .collect()
}

#[test]
fn missing_image_glyph_is_default_and_alt_text_drops_glyph_and_zoom_cursor() {
    assert_eq!(MissingImage::default(), MissingImage::Glyph);

    let src = "Before\n\n![Screenshot](docs/screenshot.png)\n\nAfter";

    // Default (Glyph): has 16x16 broken glyph child, alt text, role("image"), and ZoomIn cursor.
    let rt_glyph = run(State::new(src, MissingImage::Glyph));
    let img_g = rt_glyph.elements().into_iter().find(|e| e.role == "image").expect("glyph image");
    assert_eq!(img_g.label.as_deref(), Some("Screenshot"));
    let glyphs = glyph_children(&rt_glyph, &img_g.path);
    assert_eq!(glyphs.len(), 1, "Glyph mode draws the 16x16 broken-image glyph");
    assert!((glyphs[0].rect[2] - 16.0).abs() < 0.5 && (glyphs[0].rect[3] - 16.0).abs() < 0.5);

    // AltText: keeps role("image"), label, alt text, and image block margins; drops glyph and ZoomIn.
    let mut alt_state = State::new(src, MissingImage::AltText);
    alt_state.selectable = true;
    let mut rt_alt = run(alt_state);
    let img_a = rt_alt.elements().into_iter().find(|e| e.role == "image").expect("alt-text image");
    assert_eq!(img_a.label.as_deref(), Some("Screenshot"));
    assert!(glyph_children(&rt_alt, &img_a.path).is_empty(), "AltText must draw no broken-image glyph");
    let alt_text = rt_alt
        .elements()
        .into_iter()
        .find(|e| e.path.starts_with(&img_a.path) && e.text.as_deref() == Some("Screenshot"))
        .expect("alt text rendered");
    assert!((alt_text.rect[0] - img_a.rect[0]).abs() < 0.5, "alt text starts at left edge with no glyph offset");
    // Preserves image block vertical margins identically to Glyph mode.
    assert!((img_a.rect[1] - img_g.rect[1]).abs() < 0.5, "image top margin preserved: {} vs {}", img_a.rect[1], img_g.rect[1]);
    let [ax, ay, aw, ah] = alt_text.rect;
    rt_alt.pointer_move(ax + aw / 2.0, ay + ah / 2.0);
    rt_alt.frame(1.0 / 60.0);
    assert_eq!(rt_alt.cursor(), Cursor::Text, "AltText shows Text cursor when selectable, never ZoomIn");
    // Outside the text inside the row, cursor is Default (not ZoomIn).
    rt_alt.pointer_move(img_a.rect[0] + img_a.rect[2] - 4.0, ay + ah / 2.0);
    rt_alt.frame(1.0 / 60.0);
    assert_eq!(rt_alt.cursor(), Cursor::Default, "AltText must not show ZoomIn cursor");
}

#[test]
fn missing_image_hidden_omits_fallback_while_ready_picture_still_renders() {
    let src = "![Hidden alt](x.png)";
    let rt_hidden = run(State::new(src, MissingImage::Hidden));
    assert!(rt_hidden.elements().into_iter().all(|e| e.role != "image"), "Hidden omits role('image')");
    assert!(rt_hidden.elements().into_iter().all(|e| e.text.as_deref() != Some("Hidden alt")));

    // When Markdown::images provides a ready picture, it still renders under AltText and Hidden.
    for mode in [MissingImage::AltText, MissingImage::Hidden] {
        let mut st = State::new(src, mode);
        st.provide_image = true;
        let rt = run(st);
        let img = rt.elements().into_iter().find(|e| e.role == "image").expect("ready image renders");
        assert!((img.rect[2] - 64.0).abs() < 0.5 && (img.rect[3] - 32.0).abs() < 0.5, "ready image size: {:?}", img.rect);
    }
}

#[test]
fn missing_image_alt_text_supports_selectable_wrap_anywhere_and_memo_invalidation() {
    // Selectable + wrap_anywhere on AltText.
    let mut st = State::new("![ScreenshotAlt](x.png)", MissingImage::AltText);
    st.selectable = true;
    st.wrap_anywhere = true;
    let mut rt = run(st);
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    let alt_el = rt
        .elements()
        .into_iter()
        .find(|e| e.text.as_deref() == Some("ScreenshotAlt"))
        .expect("alt text");
    let [x, y, w, h] = alt_el.rect;
    rt.pointer_move(x + 1.0, y + h / 2.0);
    rt.pointer_down(x + 1.0, y + h / 2.0);
    rt.pointer_move(x + w - 1.0, y + h / 2.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(x + w - 1.0, y + h / 2.0);
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    assert_eq!(clipboard.text().as_deref().map(String::as_str), Some("ScreenshotAlt"));

    // Toggling missing_image invalidates whole-doc memo cache (streaming=false) and settled-block memo (streaming=true).
    for streaming in [false, true] {
        let mut s = State::new("![Alt](x.png)\n\nTail", MissingImage::Glyph);
        s.streaming = streaming;
        let mut rt = run(s);
        let img_g = rt.elements().into_iter().find(|e| e.role == "image").expect("glyph image");
        assert_eq!(glyph_children(&rt, &img_g.path).len(), 1);

        rt.update(|s, tx| {
            tx.instant();
            s.mode = MissingImage::AltText;
        });
        rt.frame(1.0 / 60.0);
        let img_a = rt.elements().into_iter().find(|e| e.role == "image").expect("alt image");
        assert!(glyph_children(&rt, &img_a.path).is_empty(), "streaming={streaming}: Glyph -> AltText must invalidate memo");

        rt.update(|s, tx| {
            tx.instant();
            s.mode = MissingImage::Hidden;
        });
        rt.frame(1.0 / 60.0);
        assert!(
            rt.elements().into_iter().all(|e| e.role != "image"),
            "streaming={streaming}: AltText -> Hidden must invalidate memo"
        );
    }
}
