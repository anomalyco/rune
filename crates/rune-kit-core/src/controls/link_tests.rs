use std::{cell::RefCell, rc::Rc};

use rune::a11y::Action;
use rune::render::{Instance, KIND_GLYPH, KIND_RECT};
use rune::{Cx, Direction, Env, Key, KeyEvent, Mods, Runtime, col};
use rune::rune_json::Value;

use super::*;
use crate::glyphs;

const LONG_URL: &str = "https://releases.example.com/builds/2026/12/rune-kit-v2-changelog-notes";
const LONG_PROSE: &str = "Read the complete migration guide and release notes for standalone links";
const LONG_RTL: &str = "اقرأ دليل الترحيل الكامل وملاحظات الإصدار التفصيلية للروابط الملتفة";

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    // Advance past the default 100 ms hover-exit ease-out tween (not snapped by Commit::Settle).
    rt.frame(0.15);
    rt.frame(1.0 / 60.0);
}

fn send_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    settle(rt);
}

fn elem<'a>(els: &'a [rune::ElementInfo], key: &str) -> &'a rune::ElementInfo {
    els.iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
}

fn by_path<'a>(els: &'a [rune::ElementInfo], suffix: &str) -> &'a rune::ElementInfo {
    els.iter()
        .find(|e| e.path.ends_with(suffix))
        .unwrap_or_else(|| panic!("missing path ending with {suffix:?}"))
}

fn has_path(els: &[rune::ElementInfo], suffix: &str) -> bool {
    els.iter().any(|e| e.path.ends_with(suffix))
}

fn premul_for<S: 'static>(rt: &Runtime<S>, c: Color) -> [f32; 4] {
    if rt.srgb_blend() { c.premul_srgb(1.0) } else { c.premul(1.0) }
}

fn approx_color(a: [f32; 4], b: [f32; 4]) -> bool {
    (0..4).all(|i| (a[i] - b[i]).abs() < 0.03)
}

fn underline_quads_in<S: 'static>(rt: &Runtime<S>, bounds: [f32; 4]) -> Vec<Instance> {
    let [bx, by, bw, bh] = bounds;
    let mut quads: Vec<Instance> = rt
        .instances
        .iter()
        .filter(|q| {
            q.params[1] == KIND_RECT
                && q.params[0] == 0.0
                && q.fill[3] > 0.5
                && q.rect[3] >= 0.5
                && q.rect[3] <= 2.5
                && q.rect[2] > 4.0
                && {
                    let cx = q.rect[0] + q.rect[2] * 0.5;
                    let cy = q.rect[1] + q.rect[3] * 0.5;
                    cx >= bx - 1.0 && cx <= bx + bw + 1.0 && cy >= by - 1.0 && cy <= by + bh + 3.0
                }
        })
        .copied()
        .collect();
    quads.sort_by(|a, b| a.rect[1].total_cmp(&b.rect[1]));
    quads
}

fn distinct_line_count(quads: &[Instance]) -> usize {
    let mut ys: Vec<f32> = Vec::new();
    for q in quads {
        if ys.last().is_none_or(|&prev| (q.rect[1] - prev).abs() >= 6.0) {
            ys.push(q.rect[1]);
        }
    }
    ys.len()
}

fn opaque_glyph_count_in<S: 'static>(rt: &Runtime<S>, bounds: [f32; 4]) -> usize {
    let [bx, by, bw, bh] = bounds;
    rt.instances
        .iter()
        .filter(|q| {
            q.params[1] == KIND_GLYPH
                && q.fill[3] > 0.05
                && {
                    let cx = q.rect[0] + q.rect[2] * 0.5;
                    let cy = q.rect[1] + q.rect[3] * 0.5;
                    cx >= bx - 2.0 && cx <= bx + bw + 2.0 && cy >= by - 2.0 && cy <= by + bh + 2.0
                }
        })
        .count()
}

fn find_a11y<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn a11y_contains_name(v: &Value, needle: &str) -> bool {
    if v["name"].as_str() == Some(needle) {
        return true;
    }
    v["children"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|c| a11y_contains_name(c, needle))
}

#[test]
fn wrap_anywhere_constrains_in_col_items_start_and_row_without_stretching_short_links() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        col()
            .padding(8.0)
            .gap(8.0)
            .child(
                col()
                    .w(160.0)
                    .gap(6.0)
                    .child(Link::new("Short").build(&k).key("single-ref"))
                    .child(Link::new(LONG_URL).truncate().build(&k).key("trunc-col"))
                    .child(Link::new(LONG_URL).wrap_anywhere().build(&k).key("wrap-col")),
            )
            .child(
                col()
                    .w(160.0)
                    .items_start()
                    .gap(6.0)
                    .child(Link::new(LONG_URL).wrap_anywhere().build(&k).key("wrap-start"))
                    .child(Link::new("Docs").wrap_anywhere().build(&k).key("short-start")),
            )
            .child(
                row()
                    .w(160.0)
                    .child(Link::new(LONG_URL).wrap_anywhere().build(&k).key("wrap-row")),
            )
            .child(
                row()
                    .w(160.0)
                    .gap(4.0)
                    .child(el().size(40.0, 16.0).key("sibling"))
                    .child(Link::new(LONG_URL).wrap_anywhere().build(&k).key("wrap-row-sib")),
            )
    }

    let mut rt = Runtime::new((), view, (240.0, 720.0), Env::new(true, 1.0));
    settle(&mut rt);
    let els = rt.elements();

    let single_ref = elem(&els, "single-ref");
    let single_h = single_ref.rect[3];
    let single_ul = by_path(&els, "single-ref/label-wrap/underline");
    assert!((single_ul.rect[3] - 1.0).abs() < 0.05, "single-line link keeps 1pt underline bar");
    assert_eq!(single_ul.text, None, "single-line underline stays an empty bar element");

    // Truncate stays single-line, fits within 160pt, and keeps the 1pt underline bar.
    let trunc = elem(&els, "trunc-col");
    let trunc_ul = by_path(&els, "trunc-col/label-wrap/underline");
    assert!(trunc.rect[2] <= 160.5, "truncated link fits 160pt col: {:?}", trunc.rect);
    assert!(trunc.rect[3] <= single_h + 1.0, "truncated link stays single-line: {:?}", trunc.rect);
    assert!((trunc_ul.rect[3] - 1.0).abs() < 0.05, "truncated link keeps 1pt underline bar");

    // Long unbroken URL with wrap_anywhere fits and wraps cleanly in col(), col().items_start(),
    // and row() (both solo and beside a fixed sibling).
    for (key, max_w) in [
        ("wrap-col", 160.5),
        ("wrap-start", 160.5),
        ("wrap-row", 160.5),
        ("wrap-row-sib", 116.5),
    ] {
        let root = elem(&els, key);
        let label = by_path(&els, &format!("{key}/label-wrap/label"));
        assert!(root.rect[2] <= max_w, "{key} root width <= {max_w}: {:?}", root.rect);
        assert!(label.rect[2] <= max_w, "{key} label width <= {max_w}: {:?}", label.rect);
        assert!(
            label.rect[3] >= single_h * 2.0 - 2.0,
            "{key} wraps onto multiple lines (label={:?}, single_h={single_h})",
            label.rect
        );
        assert!(
            root.rect[3] >= label.rect[3] - 0.5,
            "{key} root expands vertically for wrapped label (root={:?}, label={:?})",
            root.rect,
            label.rect
        );
    }

    // Short wrapped link inside col().items_start() does NOT stretch to 160pt.
    let short_start = elem(&els, "short-start");
    assert!(
        short_start.rect[2] < 100.0,
        "short wrapped link stays compact under items_start: {:?}",
        short_start.rect
    );
    assert!(
        short_start.rect[3] <= single_h + 1.0,
        "short wrapped link stays single-line: {:?}",
        short_start.rect
    );
}

#[test]
fn wrapped_underline_modes_emit_per_line_quads_on_hover_focus_always_none_and_disabled() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        col()
            .w(160.0)
            .padding(8.0)
            .gap(12.0)
            .child(
                Link::new(LONG_PROSE)
                    .variant(LinkVariant::Muted)
                    .wrap()
                    .build(&k)
                    .key("hover-wrap"),
            )
            .child(
                Link::new(LONG_URL)
                    .wrap_anywhere()
                    .state(State::Hover)
                    .build(&k)
                    .key("forced-hover-wrap"),
            )
            .child(
                Link::new(LONG_PROSE)
                    .underline(LinkUnderline::Always)
                    .wrap()
                    .build(&k)
                    .key("always-wrap"),
            )
            .child(
                Link::new(LONG_PROSE)
                    .underline(LinkUnderline::None)
                    .wrap()
                    .build(&k)
                    .key("none-wrap"),
            )
            .child(
                Link::new(LONG_PROSE)
                    .wrap()
                    .disabled(true)
                    .build(&k)
                    .key("disabled-wrap"),
            )
    }

    let k = Kit::neutral(true);
    let mut rt = Runtime::new((), view, (240.0, 640.0), Env::new(true, 1.0));
    settle(&mut rt);

    let els = rt.elements();
    let hover_wrap_box = by_path(&els, "hover-wrap/label-wrap").rect;
    let forced_box = by_path(&els, "forced-hover-wrap/label-wrap").rect;
    let always_box = by_path(&els, "always-wrap/label-wrap").rect;
    let none_box = by_path(&els, "none-wrap/label-wrap").rect;
    let disabled_box = by_path(&els, "disabled-wrap/label-wrap").rect;

    // Rest state: LinkUnderline::Hover overlay is hidden (zero visible underline quads).
    let hover_ul = by_path(&els, "hover-wrap/label-wrap/underline");
    assert!(hover_ul.opacity < 0.05, "hover underline hidden at rest: {}", hover_ul.opacity);
    assert!(
        underline_quads_in(&rt, hover_wrap_box).is_empty(),
        "no visible underline quads at rest on LinkUnderline::Hover"
    );
    let rest_glyphs = opaque_glyph_count_in(&rt, hover_wrap_box);
    assert!(rest_glyphs > 10, "wrapped link renders opaque glyphs at rest");

    // Forced State::Hover on wrapped link shows per-line underlines immediately at full opacity.
    let forced_ul = by_path(&els, "forced-hover-wrap/label-wrap/underline");
    assert!((forced_ul.opacity - 1.0).abs() < 0.01, "forced hover underline at full opacity");
    let forced_quads = underline_quads_in(&rt, forced_box);
    assert!(
        distinct_line_count(&forced_quads) >= 2,
        "forced hover emits per-line underline quads: {forced_quads:?}"
    );

    // LinkUnderline::Always omits overlay element and emits per-line underline quads at rest.
    assert!(!has_path(&els, "always-wrap/label-wrap/underline"));
    let always_quads = underline_quads_in(&rt, always_box);
    assert!(
        distinct_line_count(&always_quads) >= 2,
        "LinkUnderline::Always emits per-line underline quads: {always_quads:?}"
    );

    // LinkUnderline::None and disabled wrapped links mount no underline overlay and emit zero quads.
    assert!(!has_path(&els, "none-wrap/label-wrap/underline"));
    assert!(!has_path(&els, "disabled-wrap/label-wrap/underline"));
    assert!(underline_quads_in(&rt, none_box).is_empty());
    assert!(underline_quads_in(&rt, disabled_box).is_empty());

    // Hovering hover-wrap reveals per-line underlines colored with Muted's hover ink without
    // double-drawing opaque glyphs.
    let (hx, hy) = rt.find("hover-wrap").unwrap();
    rt.pointer_move(hx, hy);
    settle(&mut rt);
    assert_eq!(rt.cursor(), Cursor::Pointer);
    let hovered_els = rt.elements();
    let hovered_ul = by_path(&hovered_els, "hover-wrap/label-wrap/underline");
    assert!(hovered_ul.opacity > 0.95, "hover lights up wrapped underline: {}", hovered_ul.opacity);
    let hovered_quads = underline_quads_in(&rt, hover_wrap_box);
    assert!(
        distinct_line_count(&hovered_quads) >= 2,
        "hovered wrapped link emits per-line underline quads: {hovered_quads:?}"
    );
    let want_ul_fill = premul_for(&rt, k.c.text_base);
    assert!(
        hovered_quads.iter().all(|q| approx_color(q.fill, want_ul_fill)),
        "Muted hover underline uses hover_ink (text_base): {hovered_quads:?}"
    );
    assert_eq!(
        opaque_glyph_count_in(&rt, hover_wrap_box),
        rest_glyphs,
        "transparent underline overlay must not double-draw opaque glyphs"
    );

    // Leaving clears the underline quads again.
    rt.pointer_leave();
    settle(&mut rt);
    assert!(by_path(&rt.elements(), "hover-wrap/label-wrap/underline").opacity < 0.05);
    assert!(underline_quads_in(&rt, hover_wrap_box).is_empty());

    // Keyboard focus also reveals per-line underlines on LinkUnderline::Hover.
    rt.update(|_, tx| tx.focus("hover-wrap", true));
    settle(&mut rt);
    assert!(by_path(&rt.elements(), "hover-wrap/label-wrap/underline").opacity > 0.95);
    let focused_quads = underline_quads_in(&rt, hover_wrap_box);
    assert!(
        distinct_line_count(&focused_quads) >= 2,
        "focused wrapped link emits per-line underline quads: {focused_quads:?}"
    );

    // Hovering LinkUnderline::None and disabled wrapped links still produces zero underline quads.
    for (key, bounds) in [("none-wrap", none_box), ("disabled-wrap", disabled_box)] {
        let (x, y) = rt.find(key).unwrap();
        rt.pointer_move(x, y);
        settle(&mut rt);
        assert!(
            underline_quads_in(&rt, bounds).is_empty(),
            "{key} must never emit underline quads on hover"
        );
    }
}

#[test]
fn wrap_with_leading_and_trailing_icons_in_ltr_and_rtl() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        col()
            .padding(8.0)
            .gap(12.0)
            .child(Link::new("One line").build(&k).key("one-line"))
            .child(
                col().w(160.0).child(
                    Link::new(LONG_PROSE)
                        .leading_icon(&glyphs::FILE_TEXT)
                        .trailing_icon(&glyphs::ARROW_RIGHT)
                        .wrap()
                        .build(&k)
                        .key("ltr-wrap"),
                ),
            )
            .child(
                col().w(160.0).dir(Direction::Rtl).child(
                    Link::new(LONG_RTL)
                        .leading_icon(&glyphs::FILE_TEXT)
                        .trailing_icon(&glyphs::ARROW_RIGHT)
                        .wrap()
                        .build(&k)
                        .key("rtl-wrap"),
                ),
            )
    }

    let mut rt = Runtime::new((), view, (240.0, 420.0), Env::new(true, 1.0));
    settle(&mut rt);
    let els = rt.elements();
    let single_h = elem(&els, "one-line").rect[3];

    let ltr_root = elem(&els, "ltr-wrap");
    let ltr_lead = by_path(&els, "ltr-wrap/leading");
    let ltr_label = by_path(&els, "ltr-wrap/label-wrap/label");
    let ltr_trail = by_path(&els, "ltr-wrap/trailing");
    assert!(ltr_root.rect[2] <= 160.5, "LTR wrapped link fits 160pt: {:?}", ltr_root.rect);
    assert!(ltr_label.rect[3] >= single_h * 2.0 - 2.0, "LTR label wraps: {:?}", ltr_label.rect);
    assert!(ltr_lead.rect[2] >= 13.5 && ltr_trail.rect[2] >= 13.5, "LTR icons keep full width");
    assert!(ltr_lead.rect[0] + ltr_lead.rect[2] <= ltr_label.rect[0] + 0.5, "LTR leading left of label");
    assert!(ltr_label.rect[0] + ltr_label.rect[2] <= ltr_trail.rect[0] + 0.5, "LTR trailing right of label");
    let ltr_mid_y = ltr_root.rect[1] + ltr_root.rect[3] * 0.5;
    assert!(((ltr_lead.rect[1] + ltr_lead.rect[3] * 0.5) - ltr_mid_y).abs() < 1.5);
    assert!(((ltr_trail.rect[1] + ltr_trail.rect[3] * 0.5) - ltr_mid_y).abs() < 1.5);

    let rtl_root = elem(&els, "rtl-wrap");
    let rtl_lead = by_path(&els, "rtl-wrap/leading");
    let rtl_label = by_path(&els, "rtl-wrap/label-wrap/label");
    let rtl_trail = by_path(&els, "rtl-wrap/trailing");
    let rtl_wrap_box = by_path(&els, "rtl-wrap/label-wrap").rect;
    assert!(rtl_root.rect[2] <= 160.5, "RTL wrapped link fits 160pt: {:?}", rtl_root.rect);
    assert!(rtl_label.rect[3] >= single_h * 2.0 - 2.0, "RTL label wraps: {:?}", rtl_label.rect);
    assert!(rtl_lead.rect[2] >= 13.5 && rtl_trail.rect[2] >= 13.5, "RTL icons keep full width");
    assert!(rtl_lead.rect[0] >= rtl_label.rect[0] + rtl_label.rect[2] - 0.5, "RTL leading right of label");
    assert!(rtl_trail.rect[0] + rtl_trail.rect[2] <= rtl_label.rect[0] + 0.5, "RTL trailing left of label");

    // Hovering RTL wrapped link draws per-line underlines across its wrapped lines.
    let (rx, ry) = rt.find("rtl-wrap").unwrap();
    rt.pointer_move(rx, ry);
    settle(&mut rt);
    let rtl_quads = underline_quads_in(&rt, rtl_wrap_box);
    assert!(
        distinct_line_count(&rtl_quads) >= 2,
        "RTL wrapped link draws per-line hover underlines: {rtl_quads:?}"
    );
}

#[test]
fn label_with_custom_element_a11y_label_href_and_keyboard_activation_without_a11y_echo() {
    #[derive(Default)]
    struct App {
        presses: usize,
    }

    // Verify resolved (TextStyle, Color) forwarded to `label_with` across size, variant, state,
    // and explicit font/color overrides.
    let k = Kit::neutral(true);
    let seen = Rc::new(RefCell::new(Vec::<(TextStyle, Color)>::new()));
    let capture = |configure: fn(Link) -> Link| {
        let sink = Rc::clone(&seen);
        let base = Link::new("Custom").label_with(move |font, ink| {
            sink.borrow_mut().push((font, ink));
            text("Custom").font(font).color(ink)
        });
        let _ = configure(base).build(&k);
    };
    let custom_font = TextStyle::new(17.0, 600.0);
    let custom_ink = Color { r: 0.2, g: 0.7, b: 0.4, a: 1.0 };
    capture(|l| l.control_size(ControlSize::Small).variant(LinkVariant::Danger));
    capture(|l| l.variant(LinkVariant::Muted));
    capture(|l| l.variant(LinkVariant::Muted).state(State::Hover));
    {
        let sink = Rc::clone(&seen);
        let _ = Link::new("Override")
            .font(custom_font)
            .color(custom_ink)
            .label_with(move |font, ink| {
                sink.borrow_mut().push((font, ink));
                text("Override").font(font).color(ink)
            })
            .build(&k);
    }
    assert_eq!(
        *seen.borrow(),
        vec![
            (k.ty.small, k.c.danger.fg),
            (k.ty.ui, k.c.text_muted),
            (k.ty.ui, k.c.text_base),
            (custom_font, custom_ink),
        ]
    );

    fn view(_: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col()
            .w(160.0)
            .items_start()
            .padding(8.0)
            .gap(10.0)
            .child(
                Link::new("Fallback text")
                    .a11y_label("Open release notes")
                    .label_with(|font, ink| {
                        col()
                            .key("custom-body")
                            .shrink()
                            .min_w(0.0)
                            .child(text("Release notes").key("custom-title").font(font).color(ink).wrap())
                            .child(text("v2.4 summary").key("custom-sub").font(font).color(ink))
                    })
                    .on_press(|s: &mut App| s.presses += 1)
                    .build(&k)
                    .key("custom-action"),
            )
            .child(
                Link::new("API docs")
                    .label_with(|font, ink| {
                        row()
                            .key("href-body")
                            .shrink()
                            .min_w(0.0)
                            .child(text("API Reference").key("href-text").font(font).color(ink))
                    })
                    .href("https://example.com/api")
                    .build(&k)
                    .key("custom-href"),
            )
    }

    let mut rt = Runtime::new(App::default(), view, (240.0, 320.0), Env::new(true, 1.0));
    settle(&mut rt);

    let els = rt.elements();
    assert!(!has_path(&els, "custom-action/label-wrap"), "label_with omits label-wrap");
    assert!(!has_path(&els, "custom-action/underline"), "label_with omits default underline");
    assert!(!has_path(&els, "custom-href/label-wrap"), "label_with href omits label-wrap");
    assert!(has_path(&els, "custom-action/custom-body"));
    assert!(has_path(&els, "custom-href/href-body"));
    assert!(elem(&els, "custom-action").rect[2] <= 160.5);

    // Accessibility tree exposes role("link") and a11y_label / fallback label with zero child echo.
    let tree = rt.accessibility_json();
    let action_node = find_a11y(&tree, "custom-action").expect("custom-action in a11y tree");
    assert_eq!(action_node["role"], "link");
    assert_eq!(action_node["name"], "Open release notes");
    assert!(action_node["children"].is_null(), "custom label subtree stays hidden from a11y: {action_node}");

    let href_node = find_a11y(&tree, "custom-href").expect("custom-href in a11y tree");
    assert_eq!(href_node["role"], "link");
    assert_eq!(href_node["name"], "API docs");
    assert!(href_node["children"].is_null(), "custom href subtree stays hidden from a11y: {href_node}");

    assert!(!a11y_contains_name(&tree, "Release notes"), "no a11y echo of custom title");
    assert!(!a11y_contains_name(&tree, "v2.4 summary"), "no a11y echo of custom subtitle");
    assert!(!a11y_contains_name(&tree, "API Reference"), "no a11y echo of custom href text");

    // Assistive click + Enter + Space activate custom on_press link.
    assert!(rt.accessibility_action("custom-action", Action::Click, None));
    settle(&mut rt);
    assert_eq!(rt.state.presses, 1);

    rt.update(|_, tx| tx.focus("custom-action", true));
    settle(&mut rt);
    send_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.presses, 2, "custom Link activates on Enter");
    send_key(&mut rt, Key::Text(" ".into()));
    assert_eq!(rt.state.presses, 3, "custom Link activates on Space");

    // Pointer click and Enter/Space on custom href link open the destination URL.
    let (hx, hy) = rt.find("custom-href").unwrap();
    rt.pointer_down(hx, hy);
    rt.pointer_up(hx, hy);
    settle(&mut rt);
    assert_eq!(rt.take_url_requests(), vec!["https://example.com/api"]);

    rt.update(|_, tx| tx.focus("custom-href", true));
    settle(&mut rt);
    send_key(&mut rt, Key::Enter);
    assert_eq!(rt.take_url_requests(), vec!["https://example.com/api"]);
    send_key(&mut rt, Key::Text(" ".into()));
    assert_eq!(rt.take_url_requests(), vec!["https://example.com/api"]);
}

#[test]
fn label_with_marks_custom_subtree_inert_so_focus_and_clicks_stay_on_link() {
    #[derive(Default)]
    struct App {
        link_presses: usize,
        child_presses: usize,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col()
            .w(200.0)
            .padding(8.0)
            .gap(8.0)
            .child(
                Link::new("Open profile")
                    .label_with(|font, ink| {
                        row()
                            .key("custom-wrap")
                            .gap(4.0)
                            .child(text("Profile").font(font).color(ink))
                            .child(
                                el().key("inner-btn")
                                    .role("button")
                                    .label("Inner action")
                                    .size(48.0, 20.0)
                                    .focusable(true)
                                    .on_press(|s: &mut App| s.child_presses += 1),
                            )
                    })
                    .on_press(|s: &mut App| s.link_presses += 1)
                    .build(&k)
                    .key("custom-link"),
            )
            .child(
                Link::new("Next link")
                    .on_press(|_: &mut App| {})
                    .build(&k)
                    .key("next-link"),
            )
    }

    let mut rt = Runtime::new(App::default(), view, (240.0, 160.0), Env::new(true, 1.0));
    rt.set_full_keyboard_access(true);
    settle(&mut rt);

    let focused_key = |rt: &Runtime<App>| {
        rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
    };

    // Tab moves from custom-link straight to next-link, never landing on the inert inner child.
    send_key(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("custom-link"));
    send_key(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("next-link"));
    send_key(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("custom-link"));

    // Programmatic focus on the inert inner child is rejected too.
    rt.update(|_, tx| tx.focus("inner-btn", true));
    settle(&mut rt);
    assert_ne!(focused_key(&rt).as_deref(), Some("inner-btn"));

    // Pointer click directly over the inert inner child activates the parent Link, not the child.
    let els = rt.elements();
    let inner = by_path(&els, "custom-link/custom-wrap/inner-btn");
    let cx = inner.rect[0] + inner.rect[2] * 0.5;
    let cy = inner.rect[1] + inner.rect[3] * 0.5;
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    settle(&mut rt);
    assert_eq!(rt.state.link_presses, 1, "click over inert custom child activates parent Link");
    assert_eq!(rt.state.child_presses, 0, "inert custom child must not receive pointer press");
}

#[test]
fn aria_disabled_keeps_focusable_and_focus_ring_while_dimming_and_suppressing_interaction() {
    #[derive(Default)]
    struct App {
        presses: usize,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col()
            .padding(8.0)
            .gap(8.0)
            .child(
                Link::new("Active")
                    .href("https://example.com/active")
                    .on_press(|s: &mut App| s.presses += 1)
                    .build(&k)
                    .key("active"),
            )
            .child(
                Link::new("Unavailable")
                    .aria_disabled(true)
                    .href("https://example.com/blocked")
                    .help("Requires admin access")
                    .on_press(|s: &mut App| s.presses += 1)
                    .build(&k)
                    .key("aria-dis"),
            )
            .child(
                Link::new("Hard disabled")
                    .disabled(true)
                    .aria_disabled(true)
                    .href("https://example.com/hard")
                    .on_press(|s: &mut App| s.presses += 1)
                    .build(&k)
                    .key("hard-dis"),
            )
    }

    let mut rt = Runtime::new(App::default(), view, (260.0, 160.0), Env::new(true, 1.0));
    rt.set_full_keyboard_access(true);
    settle(&mut rt);

    let els = rt.elements();
    let aria_el = elem(&els, "aria-dis");
    let hard_el = elem(&els, "hard-dis");
    assert!(aria_el.focusable, "aria_disabled Link stays focusable");
    assert!(!hard_el.focusable, "hard disabled Link overrides aria_disabled and is not focusable");
    assert!(aria_el.layer_opacity < 0.7, "aria_disabled Link is dimmed: {}", aria_el.layer_opacity);
    assert!(
        !has_path(&els, "aria-dis/label-wrap/underline"),
        "aria_disabled Link suppresses hover underline"
    );

    let tree = rt.accessibility_json();
    let aria_node = find_a11y(&tree, "aria-dis").expect("aria-dis a11y node");
    assert_eq!(aria_node["role"], "link");
    assert!(
        aria_node["states"].as_array().is_some_and(|a| a.iter().any(|s| s == "disabled")),
        "aria_disabled exposes disabled state: {aria_node}"
    );

    // Tab reaches aria-dis (with focus ring) and skips hard-dis.
    send_key(&mut rt, Key::Tab);
    send_key(&mut rt, Key::Tab);
    let focused_key = rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key);
    assert_eq!(focused_key.as_deref(), Some("aria-dis"));
    assert!(
        rt.elements().iter().any(|e| e.key.as_deref() == Some("aria-dis") && e.focus_visible),
        "keyboard focus on aria_disabled Link keeps focus_visible for focus ring"
    );

    // Enter, Space, pointer hover/click, and a11y Click all remain suppressed (no press, no href, no Pointer cursor).
    send_key(&mut rt, Key::Enter);
    send_key(&mut rt, Key::Text(" ".into()));
    let r = elem(&rt.elements(), "aria-dis").rect;
    let (cx, cy) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_move(cx, cy);
    settle(&mut rt);
    assert_ne!(rt.cursor(), Cursor::Pointer, "aria_disabled Link must not set Cursor::Pointer");
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    settle(&mut rt);
    rt.accessibility_action("aria-dis", Action::Click, None);
    settle(&mut rt);

    assert_eq!(rt.state.presses, 0, "aria_disabled Link suppresses on_press");
    assert!(rt.take_url_requests().is_empty(), "aria_disabled Link suppresses href");
}
