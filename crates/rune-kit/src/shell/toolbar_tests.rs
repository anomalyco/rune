use rune::render::{Kind, unpack_fade};
use rune::{Color, Cx, ElementInfo, Env, Runtime, col, el, text};

use super::*;
use crate::IconButton;

const LONG_TITLE: &str = "Quarterly planning notes for the upcoming cross-platform design review — architecture walkthrough and milestone breakdown";
const BUTTONS: usize = 5;

struct Band {
    scale: f32,
}

fn icon_band_view(s: &Band, _: &mut Cx<Band>) -> El {
    let k = Kit::neutral(true).with_text_scale(s.scale);
    let mut bar = Toolbar::new().leading(
        text(LONG_TITLE).key("title").font(k.ty.ui_medium).truncate().shrink().min_w(0.0),
    );
    for i in 0..BUTTONS {
        bar = bar.trailing(
            IconButton::new(k.glyph.copy)
                .label(format!("Action {i}"))
                .build(&k)
                .key(format!("b{i}")),
        );
    }
    col().w_full().child(bar.build(&k))
}

fn lay_out(scale: f32, width: f32) -> Runtime<Band> {
    let mut rt = Runtime::new(Band { scale }, icon_band_view, (width, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

fn info<S: 'static>(rt: &Runtime<S>, key: &str) -> ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
}

fn assert_no_horizontal_overlap(title: [f32; 4], item_visible: [f32; 4], ctx: &str) {
    if item_visible[2] <= 0.0 {
        return;
    }
    let title_right = title[0] + title[2];
    assert!(
        item_visible[0] >= title_right - 0.5,
        "{ctx}: painted rect {item_visible:?} overlaps title {title:?} (title_right={title_right})"
    );
}

#[test]
fn leading_title_keeps_minimum_and_trailing_gives_way_across_text_scales() {
    for (scale, width, trailing_whole) in [
        (1.0_f32, 420.0_f32, true),
        (1.5, 420.0, true),
        (1.5, 320.0, false),
        (2.5, 420.0, false),
    ] {
        let natural = info(&lay_out(scale, 4000.0), "title").rect[2];
        let min = LEADING_MIN * scale;
        assert!(
            natural > min + 20.0,
            "{scale}: title natural width {natural} should exceed minimum {min}"
        );

        let rt = lay_out(scale, width);
        let title = info(&rt, "title");
        let leading = info(&rt, "leading");
        let trailing = info(&rt, "trailing");
        let first = info(&rt, "b0");
        let last = info(&rt, &format!("b{}", BUTTONS - 1));
        let fade = (TRAILING_FADE * scale).max(2.0 * GAP);

        assert!(
            title.rect[2] >= min - 0.5,
            "{scale}: title shrank to {} under minimum {min}",
            title.rect[2]
        );
        assert!(title.text_cut, "{scale}: truncated title should report text_cut");
        assert!(trailing.clips, "{scale}: non-empty trailing slot must clip");
        assert!(
            trailing.rect[0] >= leading.rect[0] + leading.rect[2] - 0.5,
            "{scale}: trailing clip edge {} crosses leading end {}",
            trailing.rect[0],
            leading.rect[0] + leading.rect[2]
        );
        assert!(
            (last.rect[0] + last.rect[2] - (width - PAD)).abs() < 0.5,
            "{scale}: last trailing item left the band's end: {:?}",
            last.rect
        );
        for i in 0..BUTTONS {
            let item = info(&rt, &format!("b{i}"));
            assert_no_horizontal_overlap(title.rect, item.visible, &format!("scale={scale} b{i}"));
        }

        if trailing_whole {
            assert!(
                title.rect[2] < natural - 0.5,
                "{scale}: title should truncate before trailing gives way: {:?}",
                title.rect
            );
            assert!(
                first.rect[0] >= title.rect[0] + title.rect[2] + fade - 0.5,
                "{scale}: trailing item entered fade while title could still shrink: title={:?} first={:?} fade={fade}",
                title.rect,
                first.rect
            );
            assert!(
                (first.visible[2] - first.rect[2]).abs() < 0.5,
                "{scale}: trailing item clipped prematurely: rect={:?} visible={:?}",
                first.rect,
                first.visible
            );
        } else {
            assert!(
                (title.rect[2] - min).abs() < 0.5,
                "{scale}: title should hold exact minimum {min}, got {:?}",
                title.rect
            );
            assert!(
                first.rect[0] < title.rect[0] + title.rect[2] + fade,
                "{scale}: trailing slot should overflow past its fade edge: title={:?} first={:?}",
                title.rect,
                first.rect
            );
        }
    }
}

#[test]
fn large_text_1_5_in_1100_point_band_clips_and_fades_clear_of_title() {
    struct Wide {
        scale: f32,
    }
    fn view(s: &Wide, _: &mut Cx<Wide>) -> El {
        let k = Kit::neutral(true).with_text_scale(s.scale);
        let mut bar = Toolbar::new().leading(
            text(LONG_TITLE).key("title").font(k.ty.ui_medium).truncate().shrink().min_w(0.0),
        );
        for i in 0..9 {
            bar = bar.trailing(
                el().key(format!("t{i}"))
                    .size(110.0, 32.0)
                    .fill(Color::WHITE),
            );
        }
        col().w_full().child(bar.build(&k))
    }

    let scale = 1.5_f32;
    let width = 1100.0_f32;
    let expected_min = LEADING_MIN * scale;
    let expected_fade = TRAILING_FADE * scale;

    let mut rt = Runtime::new(Wide { scale }, view, (width, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let title = info(&rt, "title");
    let trailing = info(&rt, "trailing");
    let title_right = title.rect[0] + title.rect[2];

    assert!(
        (title.rect[2] - expected_min).abs() < 0.5,
        "title should hold {expected_min} pt minimum at scale {scale}, got {:?}",
        title.rect
    );
    assert!(
        (trailing.rect[0] - title_right).abs() < 0.5,
        "trailing clip left {} must align with title right {title_right}",
        trailing.rect[0]
    );

    let last = info(&rt, "t8");
    assert!(
        (last.rect[0] + last.rect[2] - (width - PAD)).abs() < 0.5,
        "last trailing item must stay anchored at {}: {:?}",
        width - PAD,
        last.rect
    );

    let first = info(&rt, "t0");
    assert!(
        first.rect[0] < title_right,
        "first trailing item should overflow left of title_right to exercise clipping: {:?}",
        first.rect
    );
    for i in 0..9 {
        let item = info(&rt, &format!("t{i}"));
        assert_no_horizontal_overlap(title.rect, item.visible, &format!("1100pt t{i}"));
    }

    let trailing_instances: Vec<_> = rt
        .instances
        .iter()
        .filter(|inst| inst.params[1] == Kind::Rect.as_f32() && inst.fill[0] > 0.9 && inst.fill[1] > 0.9 && inst.fill[2] > 0.9 && inst.fill[3] > 0.9)
        .collect();
    assert!(!trailing_instances.is_empty(), "expected painted trailing rect instances");
    for inst in trailing_instances {
        assert!(
            inst.clip[0] >= title_right - 0.5,
            "trailing instance clip left {} crosses title right {title_right}",
            inst.clip[0]
        );
        let (widths, offsets) = unpack_fade(inst.fade);
        assert!(
            (widths[0] + expected_fade).abs() < 0.5,
            "expected linear leading fade -{expected_fade}, got {widths:?}"
        );
        assert!(
            offsets[0].abs() < 0.02,
            "expected fade origin at clip edge (offset ~0), got {offsets:?}"
        );
    }
}

#[test]
fn shrinkable_trailing_items_give_way_before_clipping() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true).with_text_scale(1.5);
        col().w_full().child(
            Toolbar::new()
                .leading(
                    text(LONG_TITLE).key("title").font(k.ty.ui_medium).truncate().shrink().min_w(0.0),
                )
                .trailing(el().key("search").w(220.0).h(24.0).shrink().min_w(80.0))
                .trailing(el().key("btn").size(40.0, 24.0))
                .build(&k),
        )
    }

    // 400 pt band: inner 376 = 144 (leading min) + 24 (fade) + 208 (trailing content).
    // Search (220) + gap (4) + btn (40) = 264 -> search shrinks by 56 to 164 without clipping.
    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let title = info(&rt, "title");
    let search = info(&rt, "search");
    let btn = info(&rt, "btn");
    assert!((title.rect[2] - 144.0).abs() < 0.5, "title={:?}", title.rect);
    assert!((search.rect[2] - 164.0).abs() < 0.5, "search should shrink to 164: {:?}", search.rect);
    assert!((search.visible[2] - search.rect[2]).abs() < 0.5, "search should stay unclipped");
    assert!((btn.rect[0] + btn.rect[2] - (400.0 - PAD)).abs() < 0.5, "btn={:?}", btn.rect);

    // 300 pt band: inner 276 = 144 + 24 + 108. Search hits its 80 pt minimum (80+4+40 = 124 > 108),
    // overflowing 16 pt into the 24 pt fade while staying clear of the title.
    let mut narrow = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    narrow.frame(0.0);
    let title_n = info(&narrow, "title");
    let search_n = info(&narrow, "search");
    let btn_n = info(&narrow, "btn");
    assert!((title_n.rect[2] - 144.0).abs() < 0.5, "narrow title={:?}", title_n.rect);
    assert!((search_n.rect[2] - 80.0).abs() < 0.5, "narrow search should hold min_w 80: {:?}", search_n.rect);
    assert!((btn_n.rect[0] + btn_n.rect[2] - (300.0 - PAD)).abs() < 0.5, "narrow btn={:?}", btn_n.rect);
    assert_no_horizontal_overlap(title_n.rect, search_n.visible, "narrow search");
}

#[test]
fn default_scale_wide_band_lays_out_unchanged() {
    let natural = info(&lay_out(1.0, 4000.0), "title").rect[2];
    let width = (natural + 300.0).max(900.0).ceil();
    let rt = lay_out(1.0, width);
    let bar = info(&rt, "toolbar");
    let title = info(&rt, "title");
    let last = info(&rt, &format!("b{}", BUTTONS - 1));

    assert_eq!(bar.rect, [0.0, 0.0, width, TOOLBAR_HEIGHT]);
    assert_eq!(title.rect[0], PAD);
    assert!((title.rect[2] - natural).abs() < 0.5, "title truncated with room to spare: {:?}", title.rect);
    assert!(!title.text_cut, "wide title must not report text_cut");
    assert!(
        (last.rect[0] + last.rect[2] - (width - PAD)).abs() < 0.5,
        "last trailing item moved off band end: {:?}",
        last.rect
    );
    for i in 0..BUTTONS {
        let cur = info(&rt, &format!("b{i}"));
        let expected_y = (TOOLBAR_HEIGHT - cur.rect[3]) / 2.0;
        assert!((cur.rect[1] - expected_y).abs() < 0.5, "b{i} not vertically centered: {:?}", cur.rect);
        assert_eq!(cur.visible, cur.rect, "b{i} clipped with room to spare");
        if i > 0 {
            let prev = info(&rt, &format!("b{}", i - 1));
            assert!(
                (cur.rect[0] - (prev.rect[0] + prev.rect[2] + 4.0)).abs() < 0.5,
                "trailing gap drifted between b{} and b{i}: {:?} {:?}",
                i - 1,
                prev.rect,
                cur.rect
            );
        }
    }
}

#[test]
fn empty_slots_reserve_no_extra_width_or_clip() {
    fn trailing_only(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true).with_text_scale(2.0);
        col().w_full().child(Toolbar::new().trailing(el().key("btn").size(40.0, 24.0)).build(&k))
    }
    fn leading_only(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true).with_text_scale(2.0);
        col().w_full().child(
            Toolbar::new()
                .leading(
                    text(LONG_TITLE).key("title").font(k.ty.ui_medium).truncate().shrink().min_w(0.0),
                )
                .build(&k),
        )
    }

    let mut rt_t = Runtime::new((), trailing_only, (400.0, 200.0), Env::new(true, 1.0));
    rt_t.frame(0.0);
    assert_eq!(info(&rt_t, "leading").rect[2], 0.0, "empty leading slot must have 0 width");

    let mut rt_l = Runtime::new((), leading_only, (400.0, 200.0), Env::new(true, 1.0));
    rt_l.frame(0.0);
    let trailing = info(&rt_l, "trailing");
    let title = info(&rt_l, "title");
    assert_eq!(trailing.rect[2], 0.0, "empty trailing slot must have 0 width at scale 2.0");
    assert!(!trailing.clips, "empty trailing slot should not add a clip");
    let expected_w = 400.0 - 2.0 * PAD - 2.0 * GAP;
    assert!(
        (title.rect[2] - expected_w).abs() < 0.5,
        "leading-only title lost space to empty trailing slot: got {}, expected {expected_w}",
        title.rect[2]
    );
}

#[test]
fn clipped_trailing_button_does_not_intercept_press_over_title() {
    #[derive(Default)]
    struct Hits {
        hidden: usize,
        shown: usize,
    }
    fn view(_: &Hits, _: &mut Cx<Hits>) -> El {
        let k = Kit::neutral(true).with_text_scale(1.5);
        col().w_full().child(
            Toolbar::new()
                .leading(
                    text(LONG_TITLE).key("title").font(k.ty.ui_medium).truncate().shrink().min_w(0.0),
                )
                .trailing(
                    el().key("hidden")
                        .size(200.0, 32.0)
                        .on_press(|s: &mut Hits| s.hidden += 1),
                )
                .trailing(
                    el().key("shown")
                        .size(80.0, 32.0)
                        .on_press(|s: &mut Hits| s.shown += 1),
                )
                .build(&k),
        )
    }

    let mut rt = Runtime::new(Hits::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let title = info(&rt, "title");
    let hidden = info(&rt, "hidden");
    let shown = info(&rt, "shown");
    // Unclipped layout of `hidden` sits directly over `title`'s right half.
    let probe_x = title.rect[0] + title.rect[2] - 10.0;
    let probe_y = hidden.rect[1] + hidden.rect[3] * 0.5;
    assert!(
        hidden.rect[0] <= probe_x && probe_x <= hidden.rect[0] + hidden.rect[2],
        "probe_x={probe_x} should lie inside unclipped hidden rect {:?}",
        hidden.rect
    );
    rt.pointer_down(probe_x, probe_y);
    rt.pointer_up(probe_x, probe_y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.hidden, 0, "clipped trailing button must not capture presses over title");

    let sx = shown.rect[0] + shown.rect[2] * 0.5;
    let sy = shown.rect[1] + shown.rect[3] * 0.5;
    rt.pointer_down(sx, sy);
    rt.pointer_up(sx, sy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.shown, 1, "visible trailing button must still accept presses");
}
