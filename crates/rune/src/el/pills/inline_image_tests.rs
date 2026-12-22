use rune_a11y::{Node as AkNode, Role};

use crate::color::Color;
use crate::el::{col, el, rich, text};
use crate::text::{Link, Span, TextHighlight};
use crate::{Cx, El, Env, Icon, InlineIcon, InlineImage, Key, KeyEvent, Mods, PillStyle, Pixels, Runtime, ScrollSpec, Spring, TextStyle};

const HL_BG: Color = Color { r: 1.0, g: 0.9, b: 0.2, a: 0.5 };
const LINK_BLUE: Color = Color { r: 0.1, g: 0.4, b: 0.9, a: 1.0 };
const GLOBE: Icon = Icon { name: "globe", view: 16.0, body: "" };

fn px(w: u32, h: u32) -> Pixels {
    let p = Pixels::new();
    p.set(w, h, vec![255; (w * h * 4) as usize]);
    p
}

#[test]
fn span_struct_literal_remains_unchanged_and_compatible() {
    let s = Span {
        start: 0,
        end: 4,
        weight: Some(600.0),
        mono: false,
        size: None,
        color: Some(LINK_BLUE),
        bg: None,
        bg_pad: 0.0,
        underline: None,
        italic: true,
    };
    assert_eq!((s.start, s.end, s.italic), (0, 4, true));
}

#[test]
fn multiple_inline_images_work_inside_styled_spans_and_clickable_links_with_highlights() {
    const BODY: &str = "see ￼ and ￼ end";
    struct S {
        clicked: Vec<String>,
        highlight_image_only: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let first = BODY.find('￼').unwrap();
        let first_end = first + '￼'.len_utf8();
        let second = BODY.rfind('￼').unwrap();
        let second_end = second + '￼'.len_utf8();
        let hl = if s.highlight_image_only {
            vec![TextHighlight::new(first..first_end, HL_BG)]
        } else {
            vec![TextHighlight::new(0..BODY.len(), HL_BG)]
        };
        let t = rich(
            BODY,
            vec![
                Span::new(0, BODY.len()).italic(),
                Span::new(first, second_end).bold().color(LINK_BLUE),
            ],
        )
        .key("t")
        .font(TextStyle::new(14.0, 400.0).lh(20.0))
        .inline_image(first..first_end, InlineImage::new(px(40, 32), 20.5, 16.25, 4.75).rise(2.5))
        .inline_image(second..second_end, InlineImage::new(px(30, 24), 15.25, 10.5, 2.5).label("link formula"))
        .link(Link::new(second..second_end, "img-link"))
        .on_link(|s: &mut S, id, _| {
            s.clicked.push(id.to_owned());
        })
        .text_highlights(hl);
        col().key("root").padding(10.0).child(t)
    }

    let mut rt = Runtime::new(
        S { clicked: Vec::new(), highlight_image_only: true },
        view,
        (400.0, 120.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);

    // Two inline image quads painted, plus an image-only highlight rect matching the first image's box.
    let img_quads: Vec<[f32; 4]> = rt
        .instances
        .iter()
        .filter(|q| q.kind() == Some(crate::render::Kind::Image))
        .map(|q| q.rect)
        .collect();
    assert_eq!(img_quads.len(), 2, "both inline images painted: {img_quads:?}");

    let hl_quads: Vec<[f32; 4]> = rt
        .instances
        .iter()
        .filter(|q| q.kind() == Some(crate::render::Kind::Rect) && q.fill[3] > 0.1)
        .map(|q| q.rect)
        .collect();
    assert_eq!(hl_quads.len(), 1, "image-only highlight painted: {hl_quads:?}");
    // Highlight rect covers the first image's width (20.5 * 2 = 41 px) and height (21 * 2 = 42 px).
    assert!(hl_quads[0][2] >= 40.0, "image-only highlight width covers image: {:?}", hl_quads[0]);
    assert!(hl_quads[0][3] >= 40.0, "image-only highlight height covers tall image: {:?}", hl_quads[0]);

    // Link wrapping the second inline image speaks the image's accessible label.
    rt.a11y_activate("Test");
    let update = rt.a11y_update().expect("initial a11y tree");
    let link_node = update
        .nodes
        .iter()
        .map(|(_, n)| n)
        .find(|n| n.role() == Role::Link)
        .expect("inline link a11y node present");
    assert_eq!(link_node.label(), Some("link formula"));

    // Clicking directly on the second inline image fires its enclosing link.
    let second_center_pt = (
        (img_quads[1][0] + img_quads[1][2] * 0.5) / 2.0,
        (img_quads[1][1] + img_quads[1][3] * 0.5) / 2.0,
    );
    rt.pointer_move(second_center_pt.0, second_center_pt.1);
    rt.pointer_down(second_center_pt.0, second_center_pt.1);
    rt.pointer_up(second_center_pt.0, second_center_pt.1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicked, ["img-link"], "clicking inline image inside link activates link");

    // Switching to a full-line highlight covers the entire line + tall image without a gap.
    rt.update(|s, _| s.highlight_image_only = false);
    rt.frame(2.0 / 60.0);
    let full_hl: Vec<[f32; 4]> = rt
        .instances
        .iter()
        .filter(|q| q.kind() == Some(crate::render::Kind::Rect) && q.fill[3] > 0.1)
        .map(|q| q.rect)
        .collect();
    assert_eq!(full_hl.len(), 1, "full-line highlight merges across both images without gaps: {full_hl:?}");
    assert!(full_hl[0][3] >= 40.0, "full-line highlight covers tall raised image vertically: {:?}", full_hl[0]);
}

#[test]
fn inline_image_a11y_label_substitutes_text_runs_name_from_content_and_fingerprint_without_sibling_image() {
    const BODY: &str = "solve ￼ now";
    struct S {
        formula: String,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let start = BODY.find('￼').unwrap();
        let end = start + '￼'.len_utf8();
        let sel_text = text(BODY)
            .key("selectable")
            .font(TextStyle::new(14.0, 400.0).lh(20.0))
            .selectable(true)
            .inline_image(start..end, InlineImage::new(px(40, 20), 28.0, 10.0, 3.0).label(s.formula.clone()));
        let btn = col()
            .key("btn")
            .role("tab")
            .on_press(|_: &mut S| {})
            .child(
                text(BODY)
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .inline_image(start..end, InlineImage::new(px(40, 20), 28.0, 10.0, 3.0).label(s.formula.clone())),
            );
        let icon_text = text("visit site")
            .key("with-icon")
            .font(TextStyle::new(14.0, 400.0).lh(20.0))
            .inline_icon(6, InlineIcon::glyph(&GLOBE).label("external link"));
        col().key("root").padding(8.0).child(sel_text).child(btn).child(icon_text)
    }

    let mut rt = Runtime::new(
        S { formula: "α² + β²".to_owned() },
        view,
        (500.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    rt.a11y_activate("Test");
    let update = rt.a11y_update().expect("initial a11y tree");
    let nodes: Vec<&AkNode> = update.nodes.iter().map(|(_, n)| n).collect();

    // 1. Selectable text node has substituted value and TextRun with valid lengths/positions/widths/word_starts.
    let sel_node = nodes
        .iter()
        .find(|n| n.author_id() == Some("selectable"))
        .expect("selectable text node present");
    assert_eq!(sel_node.value(), Some("solve α² + β² now"));

    let run_id = sel_node.children().first().copied().expect("TextRun child present");
    let run_node = update
        .nodes
        .iter()
        .find_map(|(id, n)| (*id == run_id).then_some(n))
        .expect("TextRun node in update");
    assert_eq!(run_node.role(), Role::TextRun);
    let run_val = run_node.value().expect("TextRun has value");
    assert_eq!(run_val, "solve α² + β² now");

    let lengths = run_node.character_lengths();
    let positions = run_node.character_positions().expect("character_positions");
    let widths = run_node.character_widths().expect("character_widths");
    let word_starts = run_node.word_starts();

    assert_eq!(positions.len(), lengths.len());
    assert_eq!(widths.len(), lengths.len());
    let mut byte_acc = 0usize;
    for &len in lengths {
        byte_acc += usize::from(len);
        assert!(run_val.is_char_boundary(byte_acc), "cumulative length {byte_acc} is char boundary");
    }
    assert_eq!(byte_acc, run_val.len(), "character_lengths sums to spoken UTF-8 length");
    for w in positions.windows(2) {
        assert!(w[1] >= w[0] - 1e-3, "positions non-decreasing: {positions:?}");
    }
    // The 7 chars of "α² + β²" (indices 6..13) span the inline image's 28 pt box width.
    let label_w: f32 = widths[6..13].iter().sum();
    assert!((label_w - 28.0).abs() < 0.5, "substituted label chars cover image width: {label_w}");
    assert!(!word_starts.is_empty(), "word_starts populated for spoken text");
    for &ws in word_starts {
        assert!((ws as usize) < lengths.len(), "word_start {ws} in bounds of {}", lengths.len());
    }

    // 2. No sibling Role::Image node for replaced inline images (avoid double-speak),
    //    while InlineIcon::label still emits its sibling Role::Image node.
    let image_labels: Vec<Option<&str>> = nodes
        .iter()
        .filter(|n| n.role() == Role::Image)
        .map(|n| n.label())
        .collect();
    assert_eq!(image_labels, vec![Some("external link")], "only InlineIcon emits Role::Image");

    // 3. Name-from-content on button substitutes the inline image label.
    let btn_node = nodes
        .iter()
        .find(|n| n.author_id() == Some("btn"))
        .expect("button node present");
    assert_eq!(btn_node.label(), Some("solve α² + β² now"));

    // 4. Web a11y mirror clean_slice also substitutes the inline image label.
    let sel_tree_node = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("selectable")).unwrap();
    let spec = sel_tree_node.text_spec().unwrap();
    assert_eq!(crate::runtime::web_a11y::clean_slice(spec, 0, spec.content.len()), "solve α² + β² now");

    // 5. Selection & copy still keep the replaced bytes (U+FFFC), not the a11y label.
    rt.update(|_, tx| tx.select_all_text("selectable"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.selected_text().as_deref(), Some(BODY));
    rt.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } });
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.copy_request.as_ref().map(|w| w.content().text()), Some(BODY));

    // 6. Changing only the inline image's label updates both TextRun value and button name-from-content
    //    (proving a11y_print and a11y_content_prints hash the label).
    let _ = rt.a11y_update();
    rt.update(|s, _| s.formula = "E = mc^2".to_owned());
    rt.frame(3.0 / 60.0);
    let diff = rt.a11y_update().expect("label change invalidates a11y tree");
    assert!(
        diff.nodes.iter().any(|(_, n)| n.author_id() == Some("btn") && n.label() == Some("solve E = mc^2 now")),
        "button name-from-content updated when only inline image label changed",
    );
    assert!(
        diff.nodes.iter().any(|(_, n)| n.role() == Role::TextRun && n.value() == Some("solve E = mc^2 now")),
        "TextRun updated when only inline image label changed",
    );
}

#[test]
fn resting_inline_image_and_pill_image_snap_origin_and_near_native_size_across_scales() {
    const BODY: &str = "formula ￼ ok";
    struct S {
        formula_px: Pixels,
        pill_px: Pixels,
        width_pt: f32,
        ascent_pt: f32,
        descent_pt: f32,
        bleed: f32,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let start = BODY.find('￼').unwrap();
        let end = start + '￼'.len_utf8();
        // Odd-width centered container (301 vs 200 -> x = 50.5) + fractional rise + 22.4 lh.
        let t = text(BODY)
            .key("formula")
            .font(TextStyle::new(14.0, 400.0).lh(22.4))
            .inline_image(
                start..end,
                InlineImage::new(s.formula_px.clone(), s.width_pt, s.ascent_pt, s.descent_pt)
                    .bleed(s.bleed)
                    .rise(0.375),
            );
        let p = text("open @Ref now")
            .key("pill")
            .font(TextStyle::new(14.0, 400.0).lh(22.4))
            .pill_with_image(5..9, PillStyle::new().radius(4.0), s.pill_px.clone());
        col().w_full().h_full().center().child(col().w(200.0).child(t).child(p))
    }

    for scale in [1.0f32, 4.0 / 3.0, 1.5, 2.0] {
        // Exact physical bitmap dimensions rasterized at `scale`, converted back to pt with bleed
        // exactly as inline math does (so float round-trip introduces sub-pixel drift at 4/3).
        let (px_w, px_h) = (27u32, 19u32);
        let bleed = 1.0f32;
        let width_pt = px_w as f32 / scale - 2.0 * bleed;
        let height_pt = px_h as f32 / scale - 2.0 * bleed;
        let ascent_pt = height_pt * 0.72;
        let descent_pt = height_pt - ascent_pt;
        let formula_px = px(px_w, px_h);

        // Non-square pill icon whose fitted centering offset lands on .5 px.
        let pill_w = (12.0 * scale).round() as u32;
        let pill_h = pill_w.saturating_sub(1).max(1);
        let pill_px = px(pill_w, pill_h);

        let mut rt = Runtime::new(
            S { formula_px, pill_px, width_pt, ascent_pt, descent_pt, bleed },
            view,
            (301.0, 160.0),
            Env::new(true, scale),
        );
        rt.frame(0.0);

        let imgs: Vec<[f32; 4]> = rt
            .instances
            .iter()
            .filter(|q| q.kind() == Some(crate::render::Kind::Image))
            .map(|q| q.rect)
            .collect();
        assert_eq!(imgs.len(), 2, "scale={scale}: expected inline image and pill image: {imgs:?}");

        let inline_rect = imgs[0];
        assert_eq!(inline_rect[0], inline_rect[0].round(), "scale={scale}: inline image x snapped: {inline_rect:?}");
        assert_eq!(inline_rect[1], inline_rect[1].round(), "scale={scale}: inline image y snapped: {inline_rect:?}");
        assert_eq!(inline_rect[2], px_w as f32, "scale={scale}: inline image w exact native texels: {inline_rect:?}");
        assert_eq!(inline_rect[3], px_h as f32, "scale={scale}: inline image h exact native texels: {inline_rect:?}");

        let pill_rect = imgs[1];
        assert_eq!(pill_rect[0], pill_rect[0].round(), "scale={scale}: pill image x snapped: {pill_rect:?}");
        assert_eq!(pill_rect[1], pill_rect[1].round(), "scale={scale}: pill image y snapped: {pill_rect:?}");
    }
}

#[test]
fn inline_image_shifts_rigidly_under_fractional_scroll_with_zero_paint_keep_mismatch() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    const BODY: &str = "check ￼ rigidly";
    struct S {
        formula_px: Pixels,
        width_pt: f32,
        ascent_pt: f32,
        descent_pt: f32,
        bleed: f32,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let start = BODY.find('￼').unwrap();
        let end = start + '￼'.len_utf8();
        el().size(241.0, 200.0).paint_contained([0.375, 0.25]).child(
            col()
                .key("scroll")
                .size(241.0, 200.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    el().size(241.0, 600.0).child(
                        text(BODY)
                            .key("formula")
                            .font(TextStyle::new(14.0, 400.0).lh(22.4))
                            .inline_image(
                                start..end,
                                InlineImage::new(s.formula_px.clone(), s.width_pt, s.ascent_pt, s.descent_pt)
                                    .bleed(s.bleed)
                                    .rise(0.375),
                            )
                            .absolute(20.5, 80.25),
                    ),
                ),
        )
    }

    let offsets = [0.25f32, 0.375, 0.5, 0.625, 0.75, 1.375, 2.125, 17.4375];
    for scale in [1.0f32, 4.0 / 3.0, 1.5, 2.0] {
        let (px_w, px_h) = (29u32, 17u32);
        let bleed = 1.0f32;
        let width_pt = px_w as f32 / scale - 2.0 * bleed;
        let height_pt = px_h as f32 / scale - 2.0 * bleed;
        let ascent_pt = height_pt * 0.68;
        let descent_pt = height_pt - ascent_pt;
        let formula_px = px(px_w, px_h);

        let mut rt = Runtime::new(
            S { formula_px, width_pt, ascent_pt, descent_pt, bleed },
            view,
            (241.0, 200.0),
            Env::new(true, scale),
        );
        #[cfg(debug_assertions)]
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);

        let img0 = rt
            .instances
            .iter()
            .find(|q| q.kind() == Some(crate::render::Kind::Image))
            .expect("initial inline image")
            .rect;
        assert_eq!(img0[0], img0[0].round(), "scale={scale}: initial x integer: {img0:?}");
        assert_eq!(img0[1], img0[1].round(), "scale={scale}: initial y integer: {img0:?}");
        assert_eq!((img0[2], img0[3]), (px_w as f32, px_h as f32));

        let rigid0_y = (0.25 * scale + 0.5).floor();
        for &y in &offsets {
            rt.update_if(|_, tx| {
                tx.scroll_to_instant("scroll", 0.0, y);
                false
            });
            rt.frame(1.0 / 60.0);
            #[cfg(debug_assertions)]
            assert_eq!(rt.paint_keep_mismatches(), 0, "scale={scale} y={y}: zero PaintKeep mismatch");

            let img = rt
                .instances
                .iter()
                .find(|q| q.kind() == Some(crate::render::Kind::Image))
                .expect("scrolled inline image")
                .rect;
            let expected_dy = ((0.25 - y) * scale + 0.5).floor() - rigid0_y;
            assert_eq!(img[0], img0[0], "scale={scale} y={y}: x unchanged during vertical scroll: {img:?} vs {img0:?}");
            assert_eq!(img[1], img0[1] + expected_dy, "scale={scale} y={y}: y shifts rigidly by {expected_dy}: {img:?} vs {img0:?}");
            assert_eq!((img[2], img[3]), (px_w as f32, px_h as f32), "scale={scale} y={y}: native size preserved");
        }
    }
}

#[test]
fn gliding_and_scaled_inline_images_stay_unsnapped() {
    const BODY: &str = "eq ￼";
    struct Scaled(Pixels);
    fn scaled_view(s: &Scaled, _: &mut Cx<Scaled>) -> El {
        let start = BODY.find('￼').unwrap();
        let end = start + '￼'.len_utf8();
        col().w_full().h_full().child(
            text(BODY)
                .key("scaled")
                .font(TextStyle::new(14.0, 400.0).lh(20.0))
                .inline_image(start..end, InlineImage::new(s.0.clone(), 20.0, 12.25, 3.75).rise(0.35))
                .absolute(10.3, 20.3)
                .scale(1.25),
        )
    }
    struct Glide {
        x: f32,
        px: Pixels,
    }
    fn glide_view(s: &Glide, _: &mut Cx<Glide>) -> El {
        let start = BODY.find('￼').unwrap();
        let end = start + '￼'.len_utf8();
        col().w_full().h_full().child(
            text(BODY)
                .key("glide")
                .font(TextStyle::new(14.0, 400.0).lh(20.0))
                .inline_image(start..end, InlineImage::new(s.px.clone(), 20.0, 12.25, 3.75).rise(0.35))
                .absolute(20.5, 20.25)
                .offset(s.x, 0.0)
                .motion(Spring::new(1.2, 0.0)),
        )
    }

    let formula_px = px(20, 16);

    // 1. Scaled inline image keeps smooth fractional origin and scaled size (not snapped to 1:1).
    let mut scaled_rt = Runtime::new(Scaled(formula_px.clone()), scaled_view, (240.0, 120.0), Env::new(true, 1.0));
    scaled_rt.frame(0.0);
    let scaled_rect = scaled_rt
        .instances
        .iter()
        .find(|q| q.kind() == Some(crate::render::Kind::Image))
        .expect("scaled inline image")
        .rect;
    assert!((scaled_rect[2] - 25.0).abs() < 0.05 && (scaled_rect[3] - 20.0).abs() < 0.05, "scaled size kept: {scaled_rect:?}");
    assert!(
        (scaled_rect[0] - scaled_rect[0].round()).abs() > 1e-3 || (scaled_rect[1] - scaled_rect[1].round()).abs() > 1e-3,
        "scaled inline image stays smoothly unsnapped: {scaled_rect:?}",
    );

    // 2. Gliding inline image (mid-spring offset) moves smoothly off the pixel grid.
    let mut glide_rt = Runtime::new(Glide { x: 0.0, px: formula_px }, glide_view, (240.0, 120.0), Env::new(true, 1.0));
    glide_rt.frame(0.0);
    glide_rt.update(|s, _| s.x = 40.0);
    let mut saw_fractional_x = false;
    for _ in 0..30 {
        glide_rt.frame(1.0 / 120.0);
        if let Some(q) = glide_rt.instances.iter().find(|q| q.kind() == Some(crate::render::Kind::Image))
            && (q.rect[0] - q.rect[0].round()).abs() > 1e-3
        {
            saw_fractional_x = true;
            break;
        }
    }
    assert!(saw_fractional_x, "gliding inline image moves smoothly with fractional x");
}

#[test]
fn truncate_and_max_lines_1_preserve_inline_image_before_cut_and_fit_width() {
    const BODY: &str = "so $e^x$ grows faster than any polynomial";
    struct S {
        width: f32,
        img_w: f32,
        clamp: bool,
        img: Pixels,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let t = text(BODY)
            .key("t")
            .font(TextStyle::new(14.0, 400.0).lh(20.0))
            .inline_image(3..8, InlineImage::new(s.img.clone(), s.img_w, 9.0, 0.5));
        let t = if s.clamp { t.max_lines(1) } else { t.truncate() };
        col().w_full().child(col().w(s.width).child(t))
    }

    for clamp in [false, true] {
        let mut rt = Runtime::new(
            S { width: 120.0, img_w: 14.0, clamp, img: px(28, 19) },
            view,
            (200.0, 80.0),
            Env::new(true, 2.0),
        );
        rt.frame(0.0);

        let n = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("t")).unwrap();
        let e = n.elided.expect("narrow row must elide");
        assert!(e.head >= 8, "clamp={clamp}: inline image 3..8 sits before the cut (head={})", e.head);
        assert_eq!(e.tail, BODY.len());
        let layout = n.text_layout().and_then(crate::text::TextLayout::single).unwrap();
        assert_eq!(layout.len(), 1, "clamp={clamp}: single line");
        assert!(layout.full_width() <= 120.0 * 2.0 + 0.5, "clamp={clamp}: line fits max_w: {}", layout.full_width());
        let hidden = layout.lines().flat_map(|l| l.runs()).any(|r| r.text_range() == (3..8) && crate::text::is_hidden_size(r.font_size()));
        assert!(hidden, "clamp={clamp}: replaced $e^x$ bytes must stay hidden");

        let img_quads: Vec<[f32; 4]> = rt
            .instances
            .iter()
            .filter(|q| q.kind() == Some(crate::render::Kind::Image))
            .map(|q| q.rect)
            .collect();
        assert_eq!(img_quads.len(), 1, "clamp={clamp}: inline image before the cut must paint");
        assert!((img_quads[0][2] - 28.0).abs() < 1.0, "clamp={clamp}: drawn image width ~28px: {:?}", img_quads[0]);

        // Widening the inline image to 60pt must shrink the kept text so the line still fits strictly.
        rt.update(|s, _| s.img_w = 60.0);
        rt.frame(0.1);
        let n_wide = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("t")).unwrap();
        let e_wide = n_wide.elided.expect("wider inline image still elides");
        assert!(e_wide.head >= 8 && e_wide.head < e.head, "clamp={clamp}: wider image must leave fewer chars ({} < {})", e_wide.head, e.head);
        let layout_wide = n_wide.text_layout().and_then(crate::text::TextLayout::single).unwrap();
        assert!(layout_wide.full_width() <= 120.0 * 2.0 + 0.5, "clamp={clamp}: wider image line must not overflow: {}", layout_wide.full_width());
        let wide_quads: Vec<[f32; 4]> = rt
            .instances
            .iter()
            .filter(|q| q.kind() == Some(crate::render::Kind::Image))
            .map(|q| q.rect)
            .collect();
        assert_eq!(wide_quads.len(), 1, "clamp={clamp}: wider inline image still paints");
    }
}

#[test]
fn inline_image_at_or_past_cut_is_dropped_whole_without_slicing_or_leaking_raw_bytes() {
    // 1. Wide image (80pt) replacing "$e^x$" in a 50pt box: image cannot fit -> dropped cleanly,
    //    never sliced mid-range to expose "$e".
    const SHORT: &str = "so $e^x$ grows faster";
    // 2. Narrow image (14pt) replacing a long TeX string in a 90pt box: raw TeX wouldn't fit,
    //    but atomic binary search sees the 14pt image DOES fit and keeps it whole.
    const LONG_TEX: &str = r"so rac{d}{dx} e^x = e^x grows faster than any polynomial";
    struct S {
        body: &'static str,
        range: std::ops::Range<usize>,
        width: f32,
        img_w: f32,
        clamp: bool,
        img: Pixels,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let t = text(s.body)
            .key("t")
            .font(TextStyle::new(14.0, 400.0).lh(20.0))
            .inline_image(s.range.clone(), InlineImage::new(s.img.clone(), s.img_w, 9.0, 0.5));
        let t = if s.clamp { t.max_lines(1) } else { t.truncate() };
        col().w_full().child(col().w(s.width).child(t))
    }

    for clamp in [false, true] {
        let mut rt = Runtime::new(
            S { body: SHORT, range: 3..8, width: 50.0, img_w: 80.0, clamp, img: px(80, 19) },
            view,
            (200.0, 80.0),
            Env::new(true, 2.0),
        );
        // Sweep widths from very narrow to wide: head must NEVER fall inside (3, 8).
        for w in (20..220).step_by(5) {
            rt.update(|s, _| s.width = w as f32);
            rt.frame(0.0);
            let n = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("t")).unwrap();
            let imgs = rt.instances.iter().filter(|q| q.kind() == Some(crate::render::Kind::Image)).count();
            if let Some(e) = n.elided {
                assert!(e.head <= 3 || e.head >= 8, "clamp={clamp}, w={w}: head {} sliced mid-pill 3..8", e.head);
                if e.head <= 3 {
                    assert_eq!(imgs, 0, "clamp={clamp}, w={w}: dropped image must not paint");
                } else {
                    assert_eq!(imgs, 1, "clamp={clamp}, w={w}: kept image must paint");
                }
            } else {
                assert_eq!(imgs, 1, "clamp={clamp}, w={w}: uncut image must paint");
            }
        }

        // Narrow image replacing long TeX formula survives because binary search treats it atomically.
        let tex_end = LONG_TEX.find(" grows").unwrap();
        let mut rt_tex = Runtime::new(
            S { body: LONG_TEX, range: 3..tex_end, width: 90.0, img_w: 14.0, clamp, img: px(28, 19) },
            view,
            (200.0, 80.0),
            Env::new(true, 2.0),
        );
        rt_tex.frame(0.0);
        let n = rt_tex.tree.iter_nodes().find(|n| n.key.as_deref() == Some("t")).unwrap();
        let e = n.elided.expect("long TeX sentence elides in 90pt box");
        assert!(e.head >= tex_end, "clamp={clamp}: 14pt image must survive despite long TeX source (head={})", e.head);
        let imgs = rt_tex.instances.iter().filter(|q| q.kind() == Some(crate::render::Kind::Image)).count();
        assert_eq!(imgs, 1, "clamp={clamp}: surviving long-TeX image must paint");
    }
}

#[test]
fn max_lines_2_keeps_inline_images_on_visible_lines_and_drops_later_ones() {
    // Three inline images: one on line 1, one on line 2 before the ellipsis, one on line 3+ (dropped).
    const BODY: &str = "alpha $a$ beta\nepsilon $b$ zeta eta theta iota kappa lambda\nmu $c$ nu xi omicron";
    let a0 = BODY.find("$a$").unwrap();
    let b0 = BODY.find("$b$").unwrap();
    let c0 = BODY.find("$c$").unwrap();
    struct S {
        img_a: Pixels,
        img_b: Pixels,
        img_c: Pixels,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let a0 = BODY.find("$a$").unwrap();
        let b0 = BODY.find("$b$").unwrap();
        let c0 = BODY.find("$c$").unwrap();
        col().w_full().child(col().w(160.0).child(
            text(BODY)
                .key("t")
                .font(TextStyle::new(14.0, 400.0).lh(20.0))
                .inline_image(a0..a0 + 3, InlineImage::new(s.img_a.clone(), 16.0, 9.0, 1.0))
                .inline_image(b0..b0 + 3, InlineImage::new(s.img_b.clone(), 20.0, 9.0, 1.0))
                .inline_image(c0..c0 + 3, InlineImage::new(s.img_c.clone(), 24.0, 9.0, 1.0))
                .max_lines(2),
        ))
    }

    let mut rt = Runtime::new(
        S { img_a: px(32, 20), img_b: px(40, 20), img_c: px(48, 20) },
        view,
        (200.0, 120.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);

    let n = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("t")).unwrap();
    let e = n.elided.expect("3-line text with max_lines(2) must elide");
    assert!(e.head >= b0 + 3 && e.head <= c0, "head={} keeps $a$ ({a0}) and $b$ ({b0}) and drops $c$ ({c0})", e.head);
    let layout = n.text_layout().and_then(crate::text::TextLayout::single).unwrap();
    assert_eq!(layout.len(), 2, "clamped to 2 lines");
    let last_line = layout.lines().nth(1).unwrap();
    let last_m = last_line.metrics();
    assert!(
        last_m.indent + last_m.advance - last_m.hanging_advance <= 160.0 * 2.0 + 0.5,
        "line 2 fits strictly within 160pt"
    );

    let mut widths: Vec<f32> = rt
        .instances
        .iter()
        .filter(|q| q.kind() == Some(crate::render::Kind::Image))
        .map(|q| q.rect[2])
        .collect();
    widths.sort_by(f32::total_cmp);
    assert_eq!(widths.len(), 2, "images on lines 1 and 2 paint; line 3 image is dropped: {widths:?}");
    assert!((widths[0] - 32.0).abs() < 1.0 && (widths[1] - 40.0).abs() < 1.0, "kept exact widths of $a$ and $b$: {widths:?}");
}

#[test]
fn middle_and_head_truncation_remap_pill_indices_chips_icons_and_span_boxes() {
    const BODY: &str = "pre $a$ middle $b$ words $c$ end";
    let a0 = BODY.find("$a$").unwrap();
    let b0 = BODY.find("$b$").unwrap();
    let c0 = BODY.find("$c$").unwrap();
    struct S {
        mode: u8,
        img_a: Pixels,
        img_b: Pixels,
        img_c: Pixels,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let a0 = BODY.find("$a$").unwrap();
        let b0 = BODY.find("$b$").unwrap();
        let c0 = BODY.find("$c$").unwrap();
        let t = text(BODY)
            .key("t")
            .font(TextStyle::new(14.0, 400.0).lh(20.0))
            .inline_image(a0..a0 + 3, InlineImage::new(s.img_a.clone(), 12.0, 10.0, 0.0))
            .inline_image(b0..b0 + 3, InlineImage::new(s.img_b.clone(), 20.0, 10.0, 0.0))
            .inline_image(c0..c0 + 3, InlineImage::new(s.img_c.clone(), 30.0, 10.0, 0.0));
        let (t, w) = match s.mode {
            0 => (t.truncate_middle(), 140.0),
            _ => (t.truncate_head(), 90.0),
        };
        col().w_full().child(col().w(w).child(t))
    }

    // 1. truncate_middle drops $b$ (pill 1) and keeps $a$ (pill 0, 24px) and $c$ (pill 2, 60px).
    let mut rt = Runtime::new(
        S { mode: 0, img_a: px(24, 20), img_b: px(40, 20), img_c: px(60, 20) },
        view,
        (200.0, 80.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    let n = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("t")).unwrap();
    let e = n.elided.expect("middle truncation elides");
    assert!(e.head >= a0 + 3 && e.head <= b0 && e.tail >= b0 + 3 && e.tail <= c0, "e={e:?}");
    let mut widths: Vec<f32> = rt
        .instances
        .iter()
        .filter(|q| q.kind() == Some(crate::render::Kind::Image))
        .map(|q| q.rect[2])
        .collect();
    widths.sort_by(f32::total_cmp);
    assert_eq!(widths.len(), 2, "outer images survive middle cut: {widths:?}");
    assert!((widths[0] - 24.0).abs() < 1.0 && (widths[1] - 60.0).abs() < 1.0, "must draw $a$ (24px) and $c$ (60px), not $b$: {widths:?}");

    // 2. truncate_head drops $a$ and $b$, keeps ONLY $c$ (pill 2, 60px).
    rt.update(|s, _| s.mode = 1);
    rt.frame(0.1);
    let n_head = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("t")).unwrap();
    let e_head = n_head.elided.expect("head truncation elides");
    assert_eq!(e_head.head, 0);
    assert!(e_head.tail <= c0, "head cut keeps $c$: {e_head:?}");
    let head_widths: Vec<f32> = rt
        .instances
        .iter()
        .filter(|q| q.kind() == Some(crate::render::Kind::Image))
        .map(|q| q.rect[2])
        .collect();
    assert_eq!(head_widths.len(), 1, "only $c$ paints under truncate_head: {head_widths:?}");
    assert!((head_widths[0] - 60.0).abs() < 1.0, "must map index 0 back to pill 2 ($c$, 60px), not pill 0 ($a$, 24px): {head_widths:?}");

    // 3. Regular chip pill + InlineIcon with help/label + padded SpanBox survive truncation.
    struct RichS;
    fn rich_view(_: &RichS, _: &mut Cx<RichS>) -> El {
        let chip = Color { r: 0.2, g: 0.5, b: 0.9, a: 1.0 };
        col().w_full().child(
        col()
            .w(150.0)
            .child(
                text("ask @ada about this very long topic")
                    .key("pill")
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .pill(4..8, PillStyle::new().bg(chip))
                    .truncate(),
            )
            .child(
                text("very long prefix before docs")
                    .key("icon")
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .inline_icon(0, InlineIcon::glyph(&GLOBE).label("first").help("first tip"))
                    .inline_icon(24, InlineIcon::glyph(&GLOBE).label("docs-icon").help("docs tip"))
                    .truncate_head(),
            )
            .child(
                text("tag value and a much longer trailing sentence")
                    .key("sbox")
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .span_box(0..3, crate::text::SpanBox::new().bg(chip).pad_x(10.0, 10.0))
                    .truncate(),
            ))
    }
    let mut rt_rich = Runtime::new(RichS, rich_view, (200.0, 120.0), Env::new(true, 2.0));
    rt_rich.frame(0.0);

    // Chip pill before cut draws its chip rect and fits strictly.
    let pill_node = rt_rich.tree.iter_nodes().find(|n| n.key.as_deref() == Some("pill")).unwrap();
    assert!(pill_node.elided.is_some_and(|e| e.head >= 8));
    let pill_layout = pill_node.text_layout().and_then(crate::text::TextLayout::single).unwrap();
    assert!(pill_layout.full_width() <= 150.0 * 2.0 + 0.5);
    assert!(pill_layout.inline_boxes().count() >= 2, "chip pill lead/trail boxes present in elided layout");

    // InlineIcon surviving truncate_head maps back to pill index 1 ("docs-icon"), not pill 0 ("first").
    let icon_node = rt_rich.tree.iter_nodes().find(|n| n.key.as_deref() == Some("icon")).unwrap();
    assert!(icon_node.elided.is_some());
    rt_rich.a11y_activate("Test");
    let update = rt_rich.a11y_update().expect("a11y update");
    let icon_nodes: Vec<&AkNode> = update.nodes.iter().map(|(_, n)| n).filter(|n| n.role() == Role::Image).collect();
    assert_eq!(icon_nodes.len(), 1, "only surviving trailing inline_icon appears in a11y tree");
    assert_eq!(icon_nodes[0].label(), Some("docs-icon"));
    assert_eq!(icon_nodes[0].description(), Some("docs tip"));

    // Padded SpanBox keeps its spacer boxes in elided layout and fits strictly.
    let sbox_node = rt_rich.tree.iter_nodes().find(|n| n.key.as_deref() == Some("sbox")).unwrap();
    assert!(sbox_node.elided.is_some());
    let sbox_layout = sbox_node.text_layout().and_then(crate::text::TextLayout::single).unwrap();
    assert!(sbox_layout.full_width() <= 150.0 * 2.0 + 0.5);
    assert!(sbox_layout.inline_boxes().count() >= 2, "padded SpanBox spacer boxes present in elided layout");
}
