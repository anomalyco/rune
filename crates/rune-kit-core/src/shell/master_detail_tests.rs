use super::*;
use crate::Kit;
use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, ScrollSpec, TextEdit, TextStyle, col, el, text_input};

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .rect
}

fn assert_close(got: f32, want: f32, label: &str) {
    assert!((got - want).abs() < 0.5, "{label}: got {got}, want {want}");
}

#[test]
fn should_stack_respects_threshold_and_invalid_inputs() {
    let threshold = 240.0 + 16.0 + 340.0;
    assert!(!should_stack(0.0, threshold));
    assert!(!should_stack(-10.0, threshold));
    assert!(!should_stack(f32::NAN, threshold));
    assert!(!should_stack(f32::INFINITY, threshold));
    assert!(!should_stack(threshold, threshold), "exact threshold stays side-by-side");
    assert!(!should_stack(threshold + 100.0, threshold));
    assert!(should_stack(threshold - 0.5, threshold));
    assert!(should_stack(320.0, threshold));
    assert!(!should_stack(320.0, 0.0));
    assert!(!should_stack(320.0, f32::NAN));
}

#[test]
fn builder_sanitizes_invalid_dimensions_and_blank_keys() {
    let md = MasterDetail::new(el(), el())
        .key("   ")
        .master_width(f32::NAN)
        .detail_min_width(-20.0)
        .gap(f32::INFINITY)
        .stacked_master_max_height(0.0);
    assert_eq!(md.key, None);
    assert_eq!(md.master_width, DEFAULT_MASTER_WIDTH);
    assert_eq!(md.detail_min_width, 0.0);
    assert_eq!(md.gap, DEFAULT_GAP);
    assert_eq!(md.stacked_master_max_height, None);

    let md2 = MasterDetail::new(el(), el())
        .key("rules")
        .master_width(200.0)
        .detail_min_width(300.0)
        .gap(12.0)
        .stacked_master_max_height(180.0);
    assert_eq!(md2.key.as_deref(), Some("rules"));
    assert_eq!(md2.master_width, 200.0);
    assert_eq!(md2.detail_min_width, 300.0);
    assert_eq!(md2.gap, 12.0);
    assert_eq!(md2.stacked_master_max_height, Some(180.0));
}

struct App {
    selected: usize,
    draft: TextEdit,
    stacked_max_h: Option<f32>,
}

impl Default for App {
    fn default() -> Self {
        Self {
            selected: 1,
            draft: TextEdit::new("api.example.com"),
            stacked_max_h: Some(160.0),
        }
    }
}

fn view(s: &App, _: &mut Cx<App>) -> El {
    let k = Kit::neutral(true);
    let rows = (0..12).map(|i| {
        el()
            .key(format!("item-{i}"))
            .w_full()
            .h(40.0)
            .role("option")
            .focusable(true)
            .focus_selected(s.selected == i)
            .on_press(move |s: &mut App| s.selected = i)
    });
    let master = col()
        .key("master-scroll")
        .w_full()
        .scroll(ScrollSpec { stick_bottom: false })
        .child(col().w_full().children(rows));
    let detail = col()
        .key("detail-form")
        .w_full()
        .gap(8.0)
        .child(
            text_input(&s.draft, TextStyle::new(14.0, 400.0).lh(20.0))
                .key("detail-input")
                .w_full()
                .h(32.0)
                .on_edit(|s: &mut App| &mut s.draft),
        )
        .child(el().key("detail-body").w_full().h(180.0));

    let mut md = MasterDetail::new(master, detail)
        .key("settings")
        .master_width(220.0)
        .detail_min_width(340.0)
        .gap(16.0);
    if let Some(mh) = s.stacked_max_h {
        md = md.stacked_master_max_height(mh);
    }
    col().w_full().h_full().child(md.build(&k).grow(1.0).min_h(0.0))
}

#[test]
fn switches_between_side_by_side_and_full_width_stacked_at_breakpoint() {
    // Threshold = 220 + 16 + 340 = 576 pt.
    let mut rt = Runtime::new(App::default(), view, (800.0, 500.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Wide (800 >= 576): side-by-side row.
    let m = rect_of(&rt, "settings-master");
    let d = rect_of(&rt, "settings-detail");
    assert_close(m[0], 0.0, "wide master x");
    assert_close(m[2], 220.0, "wide master width");
    assert_close(m[3], 500.0, "wide master stretches to container height (no stacked cap)");
    assert_close(d[0], 236.0, "wide detail x = 220 + 16");
    assert_close(d[1], m[1], "wide detail shares y with master");
    assert_close(d[2], 564.0, "wide detail fills 800 - 220 - 16");

    // Exact threshold (576 >= 576): stays side-by-side with detail == 340 pt.
    rt.set_viewport((576.0, 500.0), 1.0);
    rt.frame(1.0 / 60.0);
    let m = rect_of(&rt, "settings-master");
    let d = rect_of(&rt, "settings-detail");
    assert_close(m[2], 220.0, "threshold master width");
    assert_close(d[0], 236.0, "threshold detail x");
    assert_close(d[2], 340.0, "threshold detail hits detail_min_width");

    // Below threshold (575 < 576): stacks vertically, both full width, master capped to 160 pt.
    rt.set_viewport((575.0, 500.0), 1.0);
    rt.frame(2.0 / 60.0);
    let m = rect_of(&rt, "settings-master");
    let d = rect_of(&rt, "settings-detail");
    assert_close(m[0], 0.0, "stacked master x");
    assert_close(m[2], 575.0, "stacked master stretches to full width");
    assert_close(m[3], 160.0, "stacked master respects stacked_master_max_height");
    assert_close(d[0], 0.0, "stacked detail x");
    assert_close(d[1], 176.0, "stacked detail y = 160 + 16 gap");
    assert_close(d[2], 575.0, "stacked detail stretches to full width");

    // Widening back above threshold restores side-by-side layout cleanly.
    rt.set_viewport((700.0, 500.0), 1.0);
    rt.frame(3.0 / 60.0);
    let m = rect_of(&rt, "settings-master");
    let d = rect_of(&rt, "settings-detail");
    assert_close(m[2], 220.0, "restored side-by-side master width");
    assert_close(m[3], 500.0, "restored side-by-side master drops stacked max_height");
    assert_close(d[0], 236.0, "restored side-by-side detail x");
    assert_close(d[2], 464.0, "restored side-by-side detail width");
}

#[test]
fn preserves_focus_selection_and_scroll_across_breakpoint() {
    let mut rt = Runtime::new(App::default(), view, (800.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Scroll the master list down (12 * 40 = 480 pt content in 400 pt viewport -> max scroll 80 pt).
    let (mx, my) = rt.find("master-scroll").expect("master-scroll");
    rt.wheel(mx, my, -60.0);
    for _ in 0..60 {
        if !rt.frame(1.0 / 60.0) && rt.wake_deadline().is_none() {
            break;
        }
    }
    let scroll_wide = rt.scroll_offset_f64("master-scroll").expect("scroll offset").1;
    assert!(scroll_wide > 20.0, "expected master list to scroll, got {scroll_wide}");

    // Focus the detail text input and select item 2 first, then refocus detail input.
    rt.click("item-2");
    rt.frame(21.0 / 60.0);
    assert_eq!(rt.state.selected, 2);

    rt.click("detail-input");
    rt.frame(22.0 / 60.0);
    assert_eq!(rt.presented_focus_key(), Some("detail-input"));
    assert!(rt.state.draft.focused, "detail input is focused before narrowing");

    // Cross the breakpoint into stacked mode: focus, selection, and master scroll all survive.
    rt.set_viewport((480.0, 400.0), 1.0);
    rt.frame(23.0 / 60.0);
    assert_eq!(rt.presented_focus_key(), Some("detail-input"), "focus survives wide -> stacked");
    assert!(rt.state.draft.focused, "TextEdit focus survives wide -> stacked");
    assert_eq!(rt.state.selected, 2, "selection survives wide -> stacked");
    let scroll_stacked = rt.scroll_offset_f64("master-scroll").expect("scroll offset").1;
    assert!(
        (scroll_stacked - scroll_wide).abs() < 1.0,
        "master scroll preserved across wide -> stacked: wide={scroll_wide}, stacked={scroll_stacked}"
    );

    // Typing into the focused detail input continues to work seamlessly after stacking.
    rt.key(KeyEvent { key: Key::Text("!".into()), mods: Mods::default() });
    rt.frame(24.0 / 60.0);
    assert!(rt.state.draft.text.ends_with('!'), "typing works after stacking: {:?}", rt.state.draft.text);

    // Cross back to wide mode: focus and scroll still survive.
    rt.set_viewport((800.0, 400.0), 1.0);
    rt.frame(25.0 / 60.0);
    assert_eq!(rt.presented_focus_key(), Some("detail-input"), "focus survives stacked -> wide");
    let scroll_restored = rt.scroll_offset_f64("master-scroll").expect("scroll offset").1;
    assert!(
        (scroll_restored - scroll_wide).abs() < 1.0,
        "master scroll preserved across stacked -> wide: wide={scroll_wide}, restored={scroll_restored}"
    );
}

#[test]
fn stacked_layout_in_auto_height_parent_never_collapses_detail() {
    fn auto_view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let md = MasterDetail::new(el().key("m").h(120.0), el().key("d").h(210.0))
            .master_width(240.0)
            .detail_min_width(340.0)
            .gap(16.0)
            .build(&k);
        col().w_full().child(md)
    }

    let mut rt = Runtime::new((), auto_view, (460.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let m = rect_of(&rt, "master-detail-master");
    let d = rect_of(&rt, "master-detail-detail");
    assert_close(m[2], 460.0, "auto-height stacked master full width");
    assert_close(m[3], 120.0, "auto-height stacked master height");
    assert_close(d[2], 460.0, "auto-height stacked detail full width");
    assert_close(d[3], 210.0, "auto-height stacked detail keeps natural height");
    assert_close(d[1], 136.0, "auto-height stacked detail y = 120 + 16");
}

#[test]
fn overflowing_threshold_saturates_to_f32_max_and_still_stacks() {
    assert_eq!(stack_threshold(240.0, 16.0, 340.0), 596.0);
    assert_eq!(stack_threshold(2.0e38, 0.0, 2.0e38), f32::MAX);
    assert_eq!(stack_threshold(f32::MAX, f32::MAX, f32::MAX), f32::MAX);
    assert_eq!(stack_threshold(f32::NAN, f32::INFINITY, -10.0), 0.0);
    assert!(should_stack(800.0, stack_threshold(f32::MAX, f32::MAX, f32::MAX)));
    assert!(!should_stack(f32::MAX, stack_threshold(f32::MAX, f32::MAX, f32::MAX)));

    fn huge_detail_view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let md = MasterDetail::new(el().key("m").h(80.0), el().key("d").h(120.0))
            .key("huge")
            .master_width(240.0)
            .detail_min_width(f32::MAX)
            .gap(16.0)
            .build(&k);
        col().w_full().h_full().child(md)
    }

    let mut rt = Runtime::new((), huge_detail_view, (800.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    let m = rect_of(&rt, "huge-master");
    let d = rect_of(&rt, "huge-detail");
    assert_close(m[2], 800.0, "huge threshold stacks master to full width");
    assert_close(d[2], 800.0, "huge threshold stacks detail to full width");
    assert!(d[1] > m[1], "detail sits below master when stacked");
}