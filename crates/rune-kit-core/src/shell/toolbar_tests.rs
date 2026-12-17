use rune::a11y::Action;
use rune::render::{Kind, unpack_fade};
use rune::{Color, Cx, Direction, ElementInfo, Env, Runtime, TitlebarAction, col, el, row, text};

use super::*;
use crate::{Button, IconButton};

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

fn mid_x(rect: [f32; 4]) -> f32 {
    rect[0] + rect[2] * 0.5
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v.get("key").and_then(|k| k.as_str()) == Some(key) {
        return Some(v);
    }
    v.get("children")?.as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn probe_drag<S: 'static>(rt: &mut Runtime<S>, x: f32, y: f32) -> Option<TitlebarAction> {
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    {
        if rt.take_titlebar_action().is_none() {
            rt.pointer_move(x + 10.0, y);
        }
    }
    let action = rt.take_titlebar_action();
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    action
}

#[derive(Clone)]
enum CenterMode {
    Title(String),
    Box(f32),
    Composite(String),
}

struct CenterState {
    leading_w: f32,
    trailing_w: f32,
    pad: Option<f32>,
    rtl: bool,
    mode: CenterMode,
}

fn center_view(s: &CenterState, _: &mut Cx<CenterState>) -> El {
    let k = Kit::neutral(true);
    let mut bar = Toolbar::new();
    if let Some(pad) = s.pad {
        bar = bar.padding(pad);
    }
    if s.leading_w > 0.0 {
        bar = bar.leading(el().key("lead-item").size(s.leading_w, 24.0));
    }
    if s.trailing_w > 0.0 {
        bar = bar.trailing(el().key("trail-item").size(s.trailing_w, 24.0));
    }
    bar = match &s.mode {
        CenterMode::Title(t) => bar.title(t.clone()),
        CenterMode::Box(w) => bar.center(el().key("center-box").size(*w, 24.0)),
        CenterMode::Composite(t) => bar.center(
            // Deliberately no `.shrink()` on the wrapper row: `Toolbar::center` must shrink
            // composite centre rows cleanly without overflowing side controls.
            row()
                .key("center-row")
                .gap(6.0)
                .center_y()
                .child(el().key("center-icon").size(16.0, 16.0))
                .child(text(t.clone()).key("center-label").font(k.ty.ui_medium).color(k.c.text_base).truncate()),
        ),
    };
    let mut root = col().w_full().child(bar.build(&k));
    if s.rtl {
        root = root.dir(Direction::Rtl);
    }
    root
}

fn mount_center(state: CenterState, width: f32) -> Runtime<CenterState> {
    let mut rt = Runtime::new(state, center_view, (width, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

#[test]
fn center_and_title_stay_geometrically_centered_with_asymmetric_sides_and_padding() {
    // Wide band with asymmetric SplitView-style leading padding (80 pt) + wide leading control
    // versus narrow trailing control: both `.title(..)` and `.center(..)` stay centred at W / 2.
    let rt = mount_center(
        CenterState {
            leading_w: 140.0,
            trailing_w: 32.0,
            pad: Some(80.0),
            rtl: false,
            mode: CenterMode::Title("Document.md".into()),
        },
        900.0,
    );
    let lead = info(&rt, "lead-item").rect;
    let title = info(&rt, "title").rect;
    let trail = info(&rt, "trail-item").rect;
    assert!((lead[0] - 80.0).abs() <= 0.5, "leading starts at custom pad: {lead:?}");
    assert!((mid_x(title) - 450.0).abs() <= 0.5, "title midpoint {} should sit at 450.0 ({title:?})", mid_x(title));
    assert!(((trail[0] + trail[2]) - (900.0 - PAD)).abs() <= 0.5, "trailing stays at band end: {trail:?}");

    let rt = mount_center(
        CenterState {
            leading_w: 140.0,
            trailing_w: 32.0,
            pad: Some(80.0),
            rtl: false,
            mode: CenterMode::Box(120.0),
        },
        900.0,
    );
    let center = info(&rt, "center-box").rect;
    assert!((center[2] - 120.0).abs() <= 0.5, "center box keeps intrinsic width: {center:?}");
    assert!((mid_x(center) - 450.0).abs() <= 0.5, "center box midpoint {} should sit at 450.0 ({center:?})", mid_x(center));
}

#[test]
fn center_slot_shifts_before_shrinking_and_truncates_between_sides_without_overlap() {
    // 1. Asymmetric medium width (600 pt): leading occupies 12 + 200 = 212 pt, trailing 28 + 12 = 40 pt.
    // Symmetric span around 300 would allow only 160 pt, but 180 pt fits cleanly in the open space.
    let rt = mount_center(
        CenterState {
            leading_w: 200.0,
            trailing_w: 28.0,
            pad: None,
            rtl: false,
            mode: CenterMode::Box(180.0),
        },
        600.0,
    );
    let lead = info(&rt, "lead-item").rect;
    let center = info(&rt, "center-box").rect;
    let trail = info(&rt, "trail-item").rect;
    assert!((center[2] - 180.0).abs() <= 0.5, "center keeps full 180 pt width before shrinking: {center:?}");
    assert!(center[0] >= lead[0] + lead[2] + GAP - 0.5, "clears leading: lead={lead:?} center={center:?}");
    assert!(center[0] + center[2] <= trail[0] - GAP + 0.5, "clears trailing: center={center:?} trail={trail:?}");

    // 2. Narrow band (420 pt) with long `.title(..)` and wide sides: both sides keep full widths
    // on the band, and the title truncates strictly in the remaining middle space.
    let rt = mount_center(
        CenterState {
            leading_w: 120.0,
            trailing_w: 100.0,
            pad: None,
            rtl: false,
            mode: CenterMode::Title(LONG_TITLE.into()),
        },
        420.0,
    );
    let lead = info(&rt, "lead-item").rect;
    let title = info(&rt, "title");
    let trail = info(&rt, "trail-item").rect;
    assert!((lead[2] - 120.0).abs() <= 0.5, "leading keeps full width: {lead:?}");
    assert!((trail[2] - 100.0).abs() <= 0.5, "trailing keeps full width: {trail:?}");
    assert!(((trail[0] + trail[2]) - (420.0 - PAD)).abs() <= 0.5, "trailing stays inside band: {trail:?}");
    assert!(title.rect[0] >= lead[0] + lead[2] + GAP - 0.5, "title clears leading: lead={lead:?} title={:?}", title.rect);
    assert!(title.rect[0] + title.rect[2] <= trail[0] - GAP + 0.5, "title clears trailing: title={:?} trail={trail:?}", title.rect);
    assert!(title.text_cut && title.rect[2] > 20.0, "title truncates inside remaining space: {title:?}");

    // 3. Narrow band (420 pt) with composite `.center(row().child(icon).child(text(..).truncate()))`.
    let rt = mount_center(
        CenterState {
            leading_w: 120.0,
            trailing_w: 100.0,
            pad: None,
            rtl: false,
            mode: CenterMode::Composite(LONG_TITLE.into()),
        },
        420.0,
    );
    let lead = info(&rt, "lead-item").rect;
    let row_r = info(&rt, "center-row").rect;
    let icon_r = info(&rt, "center-icon").rect;
    let label = info(&rt, "center-label");
    let trail = info(&rt, "trail-item").rect;
    assert!((lead[2] - 120.0).abs() <= 0.5, "leading keeps width: {lead:?}");
    assert!((trail[2] - 100.0).abs() <= 0.5, "trailing keeps width: {trail:?}");
    assert!(((trail[0] + trail[2]) - (420.0 - PAD)).abs() <= 0.5, "trailing stays inside band: {trail:?}");
    assert!(row_r[0] >= lead[0] + lead[2] + GAP - 0.5, "center row clears leading: lead={lead:?} row={row_r:?}");
    assert!(row_r[0] + row_r[2] <= trail[0] - GAP + 0.5, "center row clears trailing: row={row_r:?} trail={trail:?}");
    assert!((icon_r[2] - 16.0).abs() <= 0.5, "leading icon in center row keeps width: {icon_r:?}");
    assert!(label.text_cut, "composite center text should truncate when squeezed");
    assert!(
        label.rect[0] + label.rect[2] <= row_r[0] + row_r[2] + 0.5,
        "truncated text stays inside center row: label={:?} row={row_r:?}",
        label.rect
    );

    // 4. Empty leading slot with large traffic-light / sidebar-toggle padding still protects the
    // leading inset when squeezed.
    let rt = mount_center(
        CenterState {
            leading_w: 0.0,
            trailing_w: 40.0,
            pad: Some(118.0),
            rtl: false,
            mode: CenterMode::Title(LONG_TITLE.into()),
        },
        320.0,
    );
    let title = info(&rt, "title").rect;
    let trail = info(&rt, "trail-item").rect;
    assert!(title[0] >= 118.0 + GAP - 0.5, "title clears empty leading inset: {title:?}");
    assert!(title[0] + title[2] <= trail[0] - GAP + 0.5, "title clears trailing: title={title:?} trail={trail:?}");
    assert!(((trail[0] + trail[2]) - (320.0 - PAD)).abs() <= 0.5, "trailing stays inside band: {trail:?}");
}

#[test]
fn toolbar_label_sets_accessible_name_for_custom_center_and_preserves_title_default() {
    #[derive(Clone, Copy)]
    enum Case {
        TitleOnly,
        CustomCenterWithLabelAfter,
        CustomCenterWithLabelBefore,
        TitleOverriddenByLabel,
        BlankLabelFallsBackToTitle,
        SidesOnlyWithLabel,
        CustomCenterWithoutLabel,
    }
    fn view(case: &Case, _: &mut Cx<Case>) -> El {
        let k = Kit::neutral(true);
        let custom = || row().key("doc-title").child(text("README.md").font(k.ty.ui_medium));
        let bar = match *case {
            Case::TitleOnly => Toolbar::new().title("Project"),
            Case::CustomCenterWithLabelAfter => Toolbar::new().center(custom()).label("Document toolbar"),
            Case::CustomCenterWithLabelBefore => Toolbar::new().label("Document toolbar").center(custom()),
            Case::TitleOverriddenByLabel => Toolbar::new().title("Project").label("Workspace bar"),
            Case::BlankLabelFallsBackToTitle => Toolbar::new().title("Project").label("   "),
            Case::SidesOnlyWithLabel => Toolbar::new().leading(el().size(20.0, 20.0)).label("Actions"),
            Case::CustomCenterWithoutLabel => Toolbar::new().center(el().key("pill").size(40.0, 20.0)),
        };
        col().w_full().child(bar.build(&k))
    }

    for (case, expected_name) in [
        (Case::TitleOnly, Some("Project")),
        (Case::CustomCenterWithLabelAfter, Some("Document toolbar")),
        (Case::CustomCenterWithLabelBefore, Some("Document toolbar")),
        (Case::TitleOverriddenByLabel, Some("Workspace bar")),
        (Case::BlankLabelFallsBackToTitle, Some("Project")),
        (Case::SidesOnlyWithLabel, Some("Actions")),
        (Case::CustomCenterWithoutLabel, None),
    ] {
        let mut rt = Runtime::new(case, view, (600.0, 120.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let tree = rt.accessibility_json();
        let bar = find_a11y(&tree, "toolbar").expect("toolbar landmark in a11y tree");
        assert_eq!(bar["role"], "toolbar");
        assert_eq!(bar.get("name").and_then(|v| v.as_str()), expected_name);
    }

    // With a centre slot, accessibility reading order is leading -> center -> trailing.
    let mut rt = Runtime::new(Case::TitleOnly, view, (600.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    let bar = find_a11y(&tree, "toolbar").expect("toolbar");
    let child_keys: Vec<&str> = bar["children"]
        .as_array()
        .expect("toolbar children")
        .iter()
        .filter_map(|c| c.get("key").and_then(|k| k.as_str()))
        .collect();
    assert_eq!(child_keys, ["leading", "center", "trailing"]);
}

#[test]
fn center_slot_supports_rtl_and_preserves_window_drag_and_button_presses() {
    // RTL wide: leading sits on physical right, trailing on physical left, centre at W / 2.
    let rt = mount_center(
        CenterState {
            leading_w: 120.0,
            trailing_w: 36.0,
            pad: None,
            rtl: true,
            mode: CenterMode::Box(100.0),
        },
        800.0,
    );
    let lead = info(&rt, "lead-item").rect;
    let center = info(&rt, "center-box").rect;
    let trail = info(&rt, "trail-item").rect;
    assert!((mid_x(center) - 400.0).abs() <= 0.5, "RTL center midpoint {} should sit at 400.0 ({center:?})", mid_x(center));
    assert!(((lead[0] + lead[2]) - (800.0 - PAD)).abs() <= 0.5, "RTL leading starts at right pad: {lead:?}");
    assert!((trail[0] - PAD).abs() <= 0.5, "RTL trailing ends at left pad: {trail:?}");

    // RTL tight: long title shrinks strictly between trailing (left) and leading (right).
    let rt = mount_center(
        CenterState {
            leading_w: 100.0,
            trailing_w: 80.0,
            pad: None,
            rtl: true,
            mode: CenterMode::Title(LONG_TITLE.into()),
        },
        360.0,
    );
    let lead = info(&rt, "lead-item").rect;
    let title = info(&rt, "title");
    let trail = info(&rt, "trail-item").rect;
    assert!((trail[0] - PAD).abs() <= 0.5, "RTL tight trailing stays at left pad: {trail:?}");
    assert!(((lead[0] + lead[2]) - (360.0 - PAD)).abs() <= 0.5, "RTL tight leading stays at right pad: {lead:?}");
    assert!(title.rect[0] >= trail[0] + trail[2] + GAP - 0.5, "RTL title clears trailing: trail={trail:?} title={:?}", title.rect);
    assert!(title.rect[0] + title.rect[2] <= lead[0] - GAP + 0.5, "RTL title clears leading: title={:?} lead={lead:?}", title.rect);
    assert!(title.text_cut, "RTL tight title should truncate");

    // Interactive button in `.center(..)` accepts presses while empty wing space drags the window.
    #[derive(Default)]
    struct Clicks {
        center: usize,
    }
    fn drag_view(_: &Clicks, _: &mut Cx<Clicks>) -> El {
        let k = Kit::neutral(true);
        col().w_full().child(
            Toolbar::new()
                .leading(el().key("lead").size(40.0, 24.0))
                .center(
                    Button::new("Workspace")
                        .on_press(|s: &mut Clicks| s.center += 1)
                        .build(&k)
                        .key("center-btn"),
                )
                .trailing(el().key("trail").size(40.0, 24.0))
                .build(&k),
        )
    }
    let mut rt = Runtime::new(Clicks::default(), drag_view, (800.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let lead = info(&rt, "lead").rect;
    let btn = info(&rt, "center-btn").rect;
    let trail = info(&rt, "trail").rect;
    let y = TOOLBAR_HEIGHT * 0.5;
    assert!((mid_x(btn) - 400.0).abs() <= 0.5, "center button sits at band midpoint: {btn:?}");

    let left_gap_x = (lead[0] + lead[2] + btn[0]) * 0.5;
    assert_eq!(probe_drag(&mut rt, left_gap_x, y), Some(TitlebarAction::Drag), "empty leading wing drags window");
    let right_gap_x = (btn[0] + btn[2] + trail[0]) * 0.5;
    assert_eq!(probe_drag(&mut rt, right_gap_x, y), Some(TitlebarAction::Drag), "empty trailing wing drags window");

    rt.pointer_move(mid_x(btn), y);
    rt.pointer_down(mid_x(btn), y);
    rt.pointer_up(mid_x(btn), y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.take_titlebar_action(), None, "center button must not trigger window drag");
    assert_eq!(rt.state.center, 1, "center button must receive press");
}

#[test]
fn oversized_min_width_center_clips_clear_of_sides_and_never_steals_presses() {
    #[derive(Default)]
    struct Hits {
        lead: usize,
        center: usize,
        trail: usize,
    }
    fn view(_: &Hits, _: &mut Cx<Hits>) -> El {
        let k = Kit::neutral(true);
        col().w_full().child(
            Toolbar::new()
                .leading(el().key("lead-btn").size(120.0, 24.0).on_press(|s: &mut Hits| s.lead += 1))
                .center(
                    el().key("wide-center")
                        .size(300.0, 24.0)
                        .min_w(300.0)
                        .on_press(|s: &mut Hits| s.center += 1),
                )
                .trailing(el().key("trail-btn").size(100.0, 24.0).on_press(|s: &mut Hits| s.trail += 1))
                .build(&k),
        )
    }

    // 420 pt band: leading [12, 132], center slot [132, 308] (176 pt), trailing [308, 408].
    let mut rt = Runtime::new(Hits::default(), view, (420.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let lead = info(&rt, "lead-btn");
    let center_slot = info(&rt, "center");
    let wide = info(&rt, "wide-center");
    let trail = info(&rt, "trail-btn");
    let y = TOOLBAR_HEIGHT * 0.5;

    assert!(center_slot.clips, "center slot must clip horizontally");
    assert!(wide.rect[2] >= 299.5, "explicit min_w(300) should stay 300 pt in layout: {:?}", wide.rect);
    assert!(
        wide.visible[0] >= lead.rect[0] + lead.rect[2] - 0.5,
        "clipped center visible left {:?} overlaps leading {:?}",
        wide.visible,
        lead.rect
    );
    assert!(
        wide.visible[0] + wide.visible[2] <= trail.rect[0] + 0.5,
        "clipped center visible right {:?} overlaps trailing {:?}",
        wide.visible,
        trail.rect
    );

    // Probe inside lead-btn and trail-btn where unclipped wide-center.rect overlaps them.
    let lead_x = lead.rect[0] + lead.rect[2] - 10.0;
    assert!(wide.rect[0] <= lead_x && lead_x <= wide.rect[0] + wide.rect[2], "lead_x={lead_x} inside unclipped wide={:?}", wide.rect);
    rt.pointer_move(lead_x, y);
    rt.pointer_down(lead_x, y);
    rt.pointer_up(lead_x, y);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.lead, rt.state.center), (1, 0), "clipped center must not steal leading presses");

    let trail_x = trail.rect[0] + 10.0;
    assert!(wide.rect[0] <= trail_x && trail_x <= wide.rect[0] + wide.rect[2], "trail_x={trail_x} inside unclipped wide={:?}", wide.rect);
    rt.pointer_move(trail_x, y);
    rt.pointer_down(trail_x, y);
    rt.pointer_up(trail_x, y);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.trail, rt.state.center), (1, 0), "clipped center must not steal trailing presses");

    // Pressing inside the visible centre region still hits the centre control.
    let cx = mid_x(center_slot.rect);
    rt.pointer_move(cx, y);
    rt.pointer_down(cx, y);
    rt.pointer_up(cx, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.center, 1, "visible center region must remain pressable");
}

#[test]
fn narrow_244pt_band_collapses_center_gaps_without_overflow_in_ltr_and_rtl() {
    // 120 pt leading + 100 pt trailing + 2 * 12 pt edge padding = 244 pt exact fit with zero dead gaps.
    for rtl in [false, true] {
        let rt = mount_center(
            CenterState {
                leading_w: 120.0,
                trailing_w: 100.0,
                pad: None,
                rtl,
                mode: CenterMode::Title(LONG_TITLE.into()),
            },
            244.0,
        );
        let lead = info(&rt, "lead-item").rect;
        let center_slot = info(&rt, "center").rect;
        let trail = info(&rt, "trail-item").rect;
        assert!((lead[2] - 120.0).abs() <= 0.5, "rtl={rtl}: leading keeps full 120 pt: {lead:?}");
        assert!((trail[2] - 100.0).abs() <= 0.5, "rtl={rtl}: trailing keeps full 100 pt: {trail:?}");
        assert!(center_slot[2] <= 0.5, "rtl={rtl}: center slot collapses to 0 pt: {center_slot:?}");
        if !rtl {
            assert!((lead[0] - PAD).abs() <= 0.5, "LTR leading starts at PAD: {lead:?}");
            assert!((trail[0] - (lead[0] + lead[2])).abs() <= 0.5, "LTR trailing meets leading cleanly: {lead:?} {trail:?}");
            assert!(((trail[0] + trail[2]) - (244.0 - PAD)).abs() <= 0.5, "LTR trailing stays on 244 pt band: {trail:?}");
        } else {
            assert!((trail[0] - PAD).abs() <= 0.5, "RTL trailing starts at left PAD: {trail:?}");
            assert!((lead[0] - (trail[0] + trail[2])).abs() <= 0.5, "RTL leading meets trailing cleanly: {trail:?} {lead:?}");
            assert!(((lead[0] + lead[2]) - (244.0 - PAD)).abs() <= 0.5, "RTL leading stays on 244 pt band: {lead:?}");
        }
    }

    // Even an explicit min_w(300) custom center clips completely out at 244 pt without pushing sides.
    fn min_w_view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        col().w_full().child(
            Toolbar::new()
                .leading(el().key("lead-item").size(120.0, 24.0))
                .center(el().key("wide-center").size(300.0, 24.0).min_w(300.0))
                .trailing(el().key("trail-item").size(100.0, 24.0))
                .build(&k),
        )
    }
    let mut rt = Runtime::new((), min_w_view, (244.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let trail = info(&rt, "trail-item").rect;
    let wide = info(&rt, "wide-center");
    assert!(((trail[0] + trail[2]) - (244.0 - PAD)).abs() <= 0.5, "trailing stays inside 244 pt band: {trail:?}");
    assert!(wide.visible[2] <= 0.5, "zero-width clipped center must have 0 visible width: {:?}", wide.visible);
}

#[test]
fn side_buttons_retain_focus_when_center_mounts_and_unmounts() {
    #[derive(Default)]
    struct Toggle {
        show_center: bool,
    }
    fn view(s: &Toggle, _: &mut Cx<Toggle>) -> El {
        let k = Kit::neutral(true);
        let mut bar = Toolbar::new()
            .leading(Button::new("Back").build(&k).key("lead-btn"))
            .trailing(Button::new("Share").build(&k).key("trail-btn"));
        if s.show_center {
            bar = bar.center(text("Document.md").key("doc-title").font(k.ty.ui_medium).truncate());
        }
        col().w_full().child(bar.build(&k))
    }

    let mut rt = Runtime::new(Toggle::default(), view, (600.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Focus leading button, then toggle center None -> Some -> None.
    assert!(rt.accessibility_action("lead-btn", Action::Focus, None));
    rt.frame(1.0 / 60.0);
    assert!(info(&rt, "lead-btn").focused, "leading button should start focused");

    rt.update(|s, _| s.show_center = true);
    rt.frame(1.0 / 60.0);
    assert!(info(&rt, "lead-btn").focused, "leading button must keep focus when center mounts");

    rt.update(|s, _| s.show_center = false);
    rt.frame(1.0 / 60.0);
    assert!(info(&rt, "lead-btn").focused, "leading button must keep focus when center unmounts");

    // Focus trailing button, then toggle center None -> Some -> None.
    assert!(rt.accessibility_action("trail-btn", Action::Focus, None));
    rt.frame(1.0 / 60.0);
    assert!(info(&rt, "trail-btn").focused, "trailing button should start focused");

    rt.update(|s, _| s.show_center = true);
    rt.frame(1.0 / 60.0);
    assert!(info(&rt, "trail-btn").focused, "trailing button must keep focus when center mounts");

    rt.update(|s, _| s.show_center = false);
    rt.frame(1.0 / 60.0);
    assert!(info(&rt, "trail-btn").focused, "trailing button must keep focus when center unmounts");
}
