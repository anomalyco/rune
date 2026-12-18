use super::{Checked, ElColdSlot, LiveRegion, VisualColdSlot, el, grid, icon, text, text_input};
use crate::cold::{Cold, SharedBox};
use crate::memo::Built;
use crate::tooling::test_alloc::allocs;
use crate::{Color, Icon, TextEdit, TextStyle};

static TEST_ICON: Icon = Icon {
    name: "noop-cold-test-icon",
    view: 16.0,
    body: r#"<path d="M0 0"/>"#,
};

#[test]
fn noop_a11y_and_disabled_setters_skip_cold_allocs_and_clones() {
    // Default false values on a bare element allocate nothing.
    let before = allocs();
    let bare = el()
        .invalid(false)
        .busy(false)
        .aria_disabled(false)
        .aria_disabled_pressable(false)
        .multiselectable(false)
        .required(false)
        .read_only(false)
        .disabled(false);
    assert_eq!(allocs() - before, 0);
    assert!(bare.cold.is_empty());

    // Default false values when `ElCold` and `A11yMore` already exist must not clone or allocate `FocusSpec`.
    let with_more = el().label_static("Field").description_static("Help");
    assert!(with_more.cold.a11y.more.is_some());
    assert!(with_more.cold.focus.is_empty());
    let clone = with_more.clone();
    let before = allocs();
    let same = clone
        .invalid(false)
        .busy(false)
        .aria_disabled(false)
        .aria_disabled_pressable(false)
        .multiselectable(false)
        .required(false)
        .read_only(false)
        .disabled(false);
    assert_eq!(allocs() - before, 0);
    assert!(ElColdSlot::cold_ptr_eq(&with_more.cold, &same.cold));
    assert!(same.cold.focus.is_empty());

    // Clearing `aria_disabled(true)` via `disabled(false)` must not allocate `FocusSpec`.
    let aria_only = el().aria_disabled(true);
    assert!(aria_only.cold.focus.is_empty());
    let cleared = aria_only.clone().disabled(false);
    assert!(!cleared.cold.a11y.disabled);
    assert!(cleared.cold.focus.is_empty());
    assert!(aria_only.cold.a11y.disabled);

    // Matching true flags preserve sharing across clones and memo placeholders.
    let active = el()
        .invalid(true)
        .busy(true)
        .aria_disabled_pressable(true)
        .multiselectable(true)
        .required(true)
        .read_only(true)
        .disabled(true);
    let clone = active.clone();
    let before = allocs();
    let same_active = clone
        .invalid(true)
        .busy(true)
        .aria_disabled(true)
        .aria_disabled_pressable(true)
        .multiselectable(true)
        .required(true)
        .read_only(true)
        .disabled(true);
    assert_eq!(allocs() - before, 0);
    assert!(ElColdSlot::cold_ptr_eq(&active.cold, &same_active.cold));
    assert!(Cold::ptr_eq(&active.cold.focus, &same_active.cold.focus));

    let (built, _) = Built::new(active.clone(), 1.0, false, None);
    let placeholder = built.placeholder(None);
    assert!(placeholder.cold.get_cold_only().is_none());
    let before = allocs();
    let hit = placeholder.invalid(true).disabled(true).read_only(true);
    assert_eq!(allocs() - before, 0);
    assert!(hit.cold.get_cold_only().is_none());
    assert!(ElColdSlot::cold_ptr_eq(&built.root.cold, &hit.cold));

    // Flipping back to false forks and clears without mutating the original.
    let reset = active
        .clone()
        .invalid(false)
        .busy(false)
        .aria_disabled_pressable(false)
        .multiselectable(false)
        .required(false)
        .read_only(false)
        .disabled(false);
    assert!(!ElColdSlot::cold_ptr_eq(&active.cold, &reset.cold));
    assert!(!reset.cold.a11y.disabled);
    assert!(!reset.cold.focus.disabled);
    assert!(!reset.cold.focus.enabled);
    assert!(reset.cold.focus.opt_out);
    let m = reset.cold.a11y.more.as_deref().unwrap();
    assert!(!m.invalid());
    assert!(!m.busy());
    assert!(!m.disabled_pressable());
    assert!(!m.multiselectable());
    assert!(!m.required());
    assert!(!m.read_only());
    assert!(active.cold.a11y.more.as_deref().unwrap().invalid());
    assert!(active.cold.a11y.disabled);
    assert!(active.cold.focus.disabled);
}

#[test]
fn noop_read_only_and_macro_setters_preserve_sharing() {
    let edit = TextEdit::new("hello");
    let style = TextStyle::new(14.0, 400.0);
    let field = text_input(&edit, style).color(Color::BLACK);
    assert!(field.cold.a11y.more.is_none());

    let clone = field.clone();
    let before = allocs();
    let same = clone
        .invalid(false)
        .read_only(false)
        .disabled(false)
        .font(style)
        .color(Color::BLACK);
    assert_eq!(allocs() - before, 0);
    assert!(ElColdSlot::cold_ptr_eq(&field.cold, &same.cold));
    assert!(SharedBox::ptr_eq(
        field.text.as_ref().unwrap(),
        same.text.as_ref().unwrap(),
    ));
    assert!(same.cold.a11y.more.is_none());
    assert!(same.cold.focus.is_empty());

    let ro = field.clone().read_only(true);
    assert!(ro.cold.a11y.more.as_deref().unwrap().read_only());
    assert!(ro.cold.input.as_deref().unwrap().read_only);
    let clone = ro.clone();
    let before = allocs();
    let same_ro = clone.read_only(true);
    assert_eq!(allocs() - before, 0);
    assert!(ElColdSlot::cold_ptr_eq(&ro.cold, &same_ro.cold));

    let rw = ro.clone().read_only(false);
    assert!(!rw.cold.a11y.more.as_deref().unwrap().read_only());
    assert!(!rw.cold.input.as_deref().unwrap().read_only());
    assert!(ro.cold.input.as_deref().unwrap().read_only);

    // `[a11y]` setters still record explicit values on bare elements, then skip matching writes.
    let a11y_el = el()
        .checked(false)
        .a11y_hidden()
        .unselectable()
        .live_region(LiveRegion::Polite)
        .level(2)
        .expanded(false);
    assert_eq!(a11y_el.cold.a11y.checked, Some(Checked::False));
    let clone = a11y_el.clone();
    let before = allocs();
    let same_a11y = clone
        .checked(false)
        .a11y_hidden()
        .unselectable()
        .live_region(LiveRegion::Polite)
        .level(2)
        .expanded(false);
    assert_eq!(allocs() - before, 0);
    assert!(ElColdSlot::cold_ptr_eq(&a11y_el.cold, &same_a11y.cold));

    let mixed = a11y_el.clone().checked_mixed().expanded(true).level(3);
    assert!(!ElColdSlot::cold_ptr_eq(&a11y_el.cold, &mixed.cold));
    assert_eq!(mixed.cold.a11y.checked, Some(Checked::Mixed));
    assert_eq!(mixed.cold.a11y.expanded, Some(true));
    assert_eq!(mixed.cold.a11y.level, Some(3));
    assert_eq!(a11y_el.cold.a11y.checked, Some(Checked::False));

    // `[vis_cold_default]` and `[vis_cold_opt]` skip matching writes on shared `VisualCold`.
    let before = allocs();
    let bare_vis = el()
        .offset(0.0, 0.0)
        .paint_order(0)
        .icon_stroke_scale(1.0)
        .border_dash_phase(0.0)
        .blur(0.0)
        .brightness(1.0)
        .mark(0)
        .border_dash(0.0, 0.0);
    assert_eq!(allocs() - before, 0);
    assert!(bare_vis.vis.cold.is_empty());

    let styled_vis = el()
        .offset(4.0, 8.0)
        .paint_order(2)
        .icon_stroke_scale(1.5)
        .border_dash_phase(2.0)
        .blur(3.0)
        .brightness(1.25)
        .mark(7)
        .border_dash(4.0, 2.0);
    let clone = styled_vis.clone();
    let before = allocs();
    let same_vis = clone
        .offset(4.0, 8.0)
        .paint_order(2)
        .icon_stroke_scale(1.5)
        .border_dash_phase(2.0)
        .blur(3.0)
        .brightness(1.25)
        .mark(7)
        .border_dash(4.0, 2.0);
    assert_eq!(allocs() - before, 0);
    assert!(VisualColdSlot::cold_ptr_eq(
        &styled_vis.vis.cold,
        &same_vis.vis.cold,
    ));
    assert!(Cold::ptr_eq(
        &styled_vis.vis.cold.rare,
        &same_vis.vis.cold.rare,
    ));

    let changed_vis = styled_vis.clone().offset(1.0, 2.0).border_dash(0.0, 0.0);
    assert!(!VisualColdSlot::cold_ptr_eq(
        &styled_vis.vis.cold,
        &changed_vis.vis.cold,
    ));
    assert_eq!(changed_vis.vis.cold.offset, [1.0, 2.0]);
    assert_eq!(changed_vis.vis.cold.border_dash, None);
    assert_eq!(styled_vis.vis.cold.border_dash, Some([4.0, 2.0]));

    let grad = el().linear_gradient(0.0, [(0.0, Color::BLACK), (1.0, Color::WHITE)]);
    let same_grad = grad
        .clone()
        .linear_gradient(0.0, [(0.0, Color::BLACK), (1.0, Color::WHITE)]);
    assert!(VisualColdSlot::cold_ptr_eq(
        &grad.vis.cold,
        &same_grad.vis.cold,
    ));
    assert!(Cold::ptr_eq(&grad.vis.cold.rare, &same_grad.vis.cold.rare));
}

#[test]
fn noop_font_and_color_skip_text_and_visual_clones() {
    let style = TextStyle::new(14.0, 400.0);
    let other_style = TextStyle::new(16.0, 600.0);

    // Un-inked default-white text still forks on `.color(Color::WHITE)` to set `inked = true`.
    let fresh = text("hello");
    let inked = fresh.clone().color(Color::WHITE);
    assert!(!SharedBox::ptr_eq(
        fresh.text.as_ref().unwrap(),
        inked.text.as_ref().unwrap(),
    ));
    assert!(!fresh.text.as_ref().unwrap().inked());
    assert!(inked.text.as_ref().unwrap().inked());

    // Text carrying `VisualCold` (e.g. `clip_rounded`) and `ElCold` (e.g. `label`) stays shared.
    let styled = text("hello")
        .clip_rounded(4.0)
        .label_static("greeting")
        .font(style)
        .color(Color::BLACK);
    let mut clone = styled.clone();
    let before = allocs();
    clone.set_font(style).set_color(Color::BLACK);
    assert_eq!(allocs() - before, 0);
    assert!(SharedBox::ptr_eq(
        styled.text.as_ref().unwrap(),
        clone.text.as_ref().unwrap(),
    ));
    assert!(VisualColdSlot::cold_ptr_eq(
        &styled.vis.cold,
        &clone.vis.cold,
    ));
    assert!(ElColdSlot::cold_ptr_eq(&styled.cold, &clone.cold));

    let recolored = styled.clone().font(other_style).color(Color::WHITE);
    assert!(!SharedBox::ptr_eq(
        styled.text.as_ref().unwrap(),
        recolored.text.as_ref().unwrap(),
    ));
    assert!(VisualColdSlot::cold_ptr_eq(
        &styled.vis.cold,
        &recolored.vis.cold,
    ));
    assert_eq!(recolored.text.as_ref().unwrap().color, Color::WHITE);
    assert_eq!(recolored.text.as_ref().unwrap().style, other_style);
    assert_eq!(styled.text.as_ref().unwrap().color, Color::BLACK);

    // Icons fork once to set `icon_inked`, then skip matching color writes.
    let fresh_icon = icon(&TEST_ICON, 16.0);
    let inked_icon = fresh_icon.clone().color(Color::WHITE);
    assert!(!VisualColdSlot::cold_ptr_eq(
        &fresh_icon.vis.cold,
        &inked_icon.vis.cold,
    ));
    assert!(!fresh_icon.vis.cold.icon_inked);
    assert!(inked_icon.vis.cold.icon_inked);
    let clone = inked_icon.clone();
    let before = allocs();
    let same_icon = clone.color(Color::WHITE);
    assert_eq!(allocs() - before, 0);
    assert!(VisualColdSlot::cold_ptr_eq(
        &inked_icon.vis.cold,
        &same_icon.vis.cold,
    ));

    // Grids fork on first color or color change, then skip matching color writes.
    let fresh_grid = grid(4, 8.0, 16.0, Vec::new());
    let colored_grid = fresh_grid.clone().color(Color::BLACK);
    assert!(!VisualColdSlot::cold_ptr_eq(
        &fresh_grid.vis.cold,
        &colored_grid.vis.cold,
    ));
    assert_eq!(colored_grid.vis.cold.grid_color, Some(Color::BLACK));
    assert_eq!(fresh_grid.vis.cold.grid_color, None);
    let clone = colored_grid.clone();
    let before = allocs();
    let same_grid = clone.color(Color::BLACK);
    assert_eq!(allocs() - before, 0);
    assert!(VisualColdSlot::cold_ptr_eq(
        &colored_grid.vis.cold,
        &same_grid.vis.cold,
    ));
    assert!(Cold::ptr_eq(
        &colored_grid.vis.cold.rare,
        &same_grid.vis.cold.rare,
    ));
}
