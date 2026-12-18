use rune::{Autofill, Color, Cx, El, Env, Key, KeyEvent, Mods, Runtime, TextEdit, col};

use super::{FindBar, FindBarAppearance};
use crate::{ButtonSkin, ButtonVariant, ControlSize, FindBarStatusPlacement, IconButton, IconButtonVariant, Kit};

fn find_key<'a>(els: &'a [rune::runtime::ElementInfo], key: &str) -> &'a rune::runtime::ElementInfo {
    els.iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element with key {key:?}"))
}

fn find_path<'a>(els: &'a [rune::runtime::ElementInfo], suffix: &str) -> &'a rune::runtime::ElementInfo {
    els.iter()
        .find(|e| e.path == suffix || e.path.ends_with(&format!("/{suffix}")))
        .unwrap_or_else(|| panic!("missing element at path ending with {suffix:?}"))
}

fn has_path(els: &[rune::runtime::ElementInfo], suffix: &str) -> bool {
    els.iter().any(|e| e.path == suffix || e.path.ends_with(&format!("/{suffix}")))
}

fn color_close(a: Color, b: Color) -> bool {
    (a.r - b.r).abs() < 1e-5
        && (a.g - b.g).abs() < 1e-5
        && (a.b - b.b).abs() < 1e-5
        && (a.a - b.a).abs() < 1e-5
}

fn rect_inside(inner: [f32; 4], outer: [f32; 4]) -> bool {
    inner[2] > 0.0
        && inner[3] > 0.0
        && inner[0] >= outer[0] - 0.5
        && inner[1] >= outer[1] - 0.5
        && inner[0] + inner[2] <= outer[0] + outer[2] + 0.5
        && inner[1] + inner[3] <= outer[1] + outer[3] + 0.5
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v.get("key").and_then(|k| k.as_str()) == Some(key) {
        return Some(v);
    }
    v.get("children")?.as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_state(node: &rune::rune_json::Value, state: &str) -> bool {
    node.get("states")
        .and_then(|s| s.as_array())
        .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some(state)))
}

fn click_path<S: 'static>(rt: &mut Runtime<S>, suffix: &str) {
    let els = rt.elements();
    let r = find_path(&els, suffix).rect;
    let (cx, cy) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(0.0);
}

#[test]
fn boxed_input_toggles_framed_text_input_while_preserving_search_behavior() {
    struct App {
        plain_q: TextEdit,
        boxed_q: TextEdit,
        steps: Vec<bool>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col()
            .padding(8.0)
            .gap(8.0)
            .child(
                FindBar::new(&s.plain_q)
                    .appearance(FindBarAppearance::Inline)
                    .key("plain-bar")
                    .on_edit(|s: &mut App| &mut s.plain_q)
                    .build(&k),
            )
            .child(
                FindBar::new(&s.boxed_q)
                    .appearance(FindBarAppearance::Inline)
                    .boxed_input(true)
                    .key("boxed-bar")
                    .matches(Some(0), 3)
                    .on_edit(|s: &mut App| &mut s.boxed_q)
                    .on_step(|s: &mut App, fwd, _| s.steps.push(fwd))
                    .build(&k),
            )
    }

    let mut rt = Runtime::new(
        App { plain_q: TextEdit::new("abc"), boxed_q: TextEdit::new("abc"), steps: Vec::new() },
        view,
        (460.0, 140.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let k = Kit::neutral(true);
    let els = rt.elements();
    let plain_field = find_path(&els, "plain-bar/query");
    let boxed_field = find_path(&els, "boxed-bar/query");
    assert_eq!(plain_field.fill, Color::TRANSPARENT, "default FindBar keeps TextInput::plain()");
    assert_eq!(plain_field.radius, 0.0);
    assert_eq!(boxed_field.fill, k.c.bg_base, "boxed_input(true) omits .plain() and paints framed fill");
    assert_eq!(boxed_field.radius, k.field_metrics().radius);

    rt.update(|_, tx| tx.focus("boxed-bar", false));
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.steps, vec![true]);
}

#[test]
fn root_and_sub_element_key_overrides_and_empty_fallbacks() {
    struct App {
        query: TextEdit,
        steps: Vec<bool>,
        closed: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let opt_btn = || {
            IconButton::new(k.glyph.check)
                .variant(IconButtonVariant::GhostMuted)
                .label("Match case")
                .build(&k)
                .key("case")
        };
        col()
            .padding(8.0)
            .gap(8.0)
            .child(
                FindBar::new(&s.query)
                    .key("custom-find")
                    .input_key("search-box")
                    .previous_key("up")
                    .next_key("down")
                    .close_key("dismiss")
                    .status_key("count")
                    .options_key("opts")
                    .divider_key("sep")
                    .option(opt_btn())
                    .matches(Some(1), 4)
                    .on_edit(|s: &mut App| &mut s.query)
                    .on_step(|s: &mut App, fwd, _| s.steps.push(fwd))
                    .on_close(|s: &mut App, _| s.closed += 1)
                    .build(&k),
            )
            .child(
                col().key("fallback-wrap").child(
                    FindBar::new(&s.query)
                        .key("")
                        .input_key("")
                        .previous_key("")
                        .next_key("")
                        .close_key("")
                        .status_key("")
                        .options_key("")
                        .divider_key("")
                        .option(opt_btn())
                        .matches(Some(0), 2)
                        .build(&k),
                ),
            )
    }

    let mut rt = Runtime::new(
        App { query: TextEdit::new("needle"), steps: Vec::new(), closed: 0 },
        view,
        (500.0, 140.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let els = rt.elements();

    assert_eq!(find_key(&els, "custom-find").role, "search");
    for suffix in ["search-box", "opts", "count", "sep", "up", "down", "dismiss"] {
        find_path(&els, &format!("custom-find/{suffix}"));
    }

    // Empty key overrides leave the root unkeyed and fall back to default sub-element keys.
    assert!(els.iter().all(|e| e.key.as_deref() != Some("")));
    let wrap_prefix = format!("{}/", find_key(&els, "fallback-wrap").path);
    let fallback_search = els
        .iter()
        .find(|e| e.path.starts_with(&wrap_prefix) && e.role == "search")
        .expect("fallback search root");
    assert_eq!(fallback_search.key, None, "empty root key leaves FindBar root unkeyed");
    for default_key in ["query", "options", "status", "divider", "prev", "next", "close"] {
        assert!(
            els.iter().any(|e| e.path.starts_with(&wrap_prefix) && e.key.as_deref() == Some(default_key)),
            "missing default fallback key {default_key:?} inside fallback-wrap"
        );
    }

    click_path(&mut rt, "custom-find/up");
    click_path(&mut rt, "custom-find/down");
    click_path(&mut rt, "custom-find/dismiss");
    assert_eq!(rt.state.steps, vec![false, true]);
    assert_eq!(rt.state.closed, 1);
}

#[test]
fn close_variant_skin_and_skin_with_override_only_close_button() {
    const CUSTOM_FILL: Color = Color { r: 0.14, g: 0.48, b: 0.26, a: 1.0 };
    const CUSTOM_ICON: Color = Color { r: 0.94, g: 0.98, b: 0.92, a: 1.0 };
    const ALT_FILL: Color = Color { r: 0.72, g: 0.18, b: 0.22, a: 1.0 };
    const ALT_ICON: Color = Color { r: 0.98, g: 0.90, b: 0.92, a: 1.0 };

    fn view(q: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        let k = Kit::neutral(true);
        let fixed_skin = ButtonSkin::for_variant(&k, ButtonVariant::Contrast)
            .fill(CUSTOM_FILL)
            .icon(CUSTOM_ICON)
            .sheen(None)
            .shadows(Vec::new());
        col()
            .padding(8.0)
            .gap(8.0)
            .child(
                FindBar::new(q)
                    .key("variant-bar")
                    .close_variant(IconButtonVariant::GhostDanger)
                    .build(&k),
            )
            .child(
                FindBar::new(q)
                    .key("skin-bar")
                    .close_skin_with(|s| s.fill(ALT_FILL).icon(ALT_ICON))
                    .close_skin(fixed_skin.clone())
                    .build(&k),
            )
            .child(
                FindBar::new(q)
                    .key("skin-with-bar")
                    .close_skin(fixed_skin)
                    .close_skin_with(|s| s.fill(ALT_FILL).icon(ALT_ICON))
                    .build(&k),
            )
    }

    let mut rt = Runtime::new(TextEdit::new("q"), view, (420.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let k = Kit::neutral(true);
    let els = rt.elements();

    // `GhostDanger` renders muted ink at rest and switches to danger ink/fill on hover,
    // without altering Previous/Next (`GhostMuted`).
    let close_rest = find_path(&els, "variant-bar/close");
    assert_eq!(close_rest.fill, Color::TRANSPARENT);
    assert_eq!(find_path(&els, "variant-bar/close/icon").text_color, Some(k.c.icon_muted));
    assert_eq!(find_path(&els, "variant-bar/prev/icon").text_color, Some(k.c.icon_muted));
    assert_eq!(find_path(&els, "variant-bar/next/icon").text_color, Some(k.c.icon_muted));

    let cr = close_rest.rect;
    rt.pointer_move(cr[0] + cr[2] * 0.5, cr[1] + cr[3] * 0.5);
    rt.frame(0.016);
    rt.settle_all();
    rt.frame(0.032);
    let hovered = rt.elements();
    let close_hover = find_path(&hovered, "variant-bar/close");
    assert_eq!(close_hover.hover, 1.0);
    assert!(
        close_hover.effective_fill.is_some_and(|c| color_close(c, k.c.danger.bg)),
        "expected {:?}, got {:?}",
        k.c.danger.bg,
        close_hover.effective_fill,
    );
    assert_eq!(find_path(&hovered, "variant-bar/close/icon").text_color, Some(k.c.danger.fg));
    assert_eq!(find_path(&hovered, "variant-bar/prev/icon").text_color, Some(k.c.icon_muted));

    // `close_skin` after `close_skin_with` takes precedence and leaves Previous/Next untouched.
    assert_eq!(find_path(&els, "skin-bar/close").fill, CUSTOM_FILL);
    assert_eq!(find_path(&els, "skin-bar/close/icon").text_color, Some(CUSTOM_ICON));
    assert_eq!(find_path(&els, "skin-bar/prev").fill, Color::TRANSPARENT);

    // `close_skin_with` after `close_skin` takes precedence.
    assert_eq!(find_path(&els, "skin-with-bar/close").fill, ALT_FILL);
    assert_eq!(find_path(&els, "skin-with-bar/close/icon").text_color, Some(ALT_ICON));
}

#[test]
fn status_placement_inside_input_plain_boxed_a11y_and_colors() {
    assert_eq!(FindBarStatusPlacement::default(), FindBarStatusPlacement::Beside);

    struct App {
        query: TextEdit,
        active: Option<usize>,
        total: usize,
        forced: Option<Color>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut k = Kit::neutral(true);
        k.forced = s.forced;
        col()
            .padding(8.0)
            .gap(8.0)
            .child(FindBar::new(&s.query).key("beside").matches(s.active, s.total).build(&k))
            .child(
                FindBar::new(&s.query)
                    .key("plain")
                    .status_placement(FindBarStatusPlacement::InsideInput)
                    .matches(s.active, s.total)
                    .on_edit(|s: &mut App| &mut s.query)
                    .build(&k),
            )
            .child(
                FindBar::new(&s.query)
                    .key("boxed")
                    .boxed_input(true)
                    .status_placement(FindBarStatusPlacement::InsideInput)
                    .matches(s.active, s.total)
                    .on_edit(|s: &mut App| &mut s.query)
                    .build(&k),
            )
    }

    let mut rt = Runtime::new(
        App { query: TextEdit::new("rust"), active: Some(2), total: 12, forced: None },
        view,
        (480.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let k = Kit::neutral(true);
    let els = rt.elements();
    let tree = rt.accessibility_json();
    assert!(has_path(&els, "beside/status"));
    assert!(!has_path(&els, "beside/query/trailing/status"));

    for id in ["plain", "boxed"] {
        assert!(!has_path(&els, &format!("{id}/status")), "{id} must omit sibling status");
        let query = find_path(&els, &format!("{id}/query"));
        let status = find_path(&els, &format!("{id}/query/trailing/status"));
        let label = find_path(&els, &format!("{id}/query/trailing/status/label"));
        assert!(rect_inside(status.rect, query.rect), "{id} status sits inside query rect");
        assert_eq!(status.role, "status");
        assert_eq!(label.text_color, Some(k.c.text_muted));
        let bar_a11y = find_a11y(&tree, id).expect("find bar a11y");
        let status_a11y = find_a11y(bar_a11y, "status").expect("inside status a11y");
        assert_eq!(status_a11y["role"], "status");
        assert_eq!(status_a11y["name"], "3 of 12");
        assert!(has_state(status_a11y, "live-polite"));
    }

    // Zero matches uses danger.fg; forced colors overrides to text_base.
    rt.update(|s, tx| {
        s.active = None;
        s.total = 0;
        tx.instant();
    });
    rt.frame(0.0);
    let els = rt.elements();
    let tree = rt.accessibility_json();
    for id in ["plain", "boxed"] {
        assert_eq!(
            find_path(&els, &format!("{id}/query/trailing/status/label")).text_color,
            Some(k.c.danger.fg),
        );
        let status_a11y = find_a11y(find_a11y(&tree, id).unwrap(), "status").unwrap();
        assert_eq!(status_a11y["name"], "No matches");
    }

    rt.update(|s, tx| {
        s.forced = Some(Color { r: 1.0, g: 1.0, b: 0.0, a: 1.0 });
        tx.instant();
    });
    rt.frame(0.0);
    let els = rt.elements();
    for id in ["plain", "boxed"] {
        assert_eq!(
            find_path(&els, &format!("{id}/query/trailing/status/label")).text_color,
            Some(k.c.text_base),
        );
    }
}

#[test]
fn status_placement_inside_input_order_path_stability_and_click_focus() {
    struct App {
        query: TextEdit,
        active: Option<usize>,
        total: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let case_btn = IconButton::new(k.glyph.check)
            .variant(IconButtonVariant::GhostMuted)
            .control_size(ControlSize::Regular)
            .label("Match case")
            .build(&k)
            .key("case");
        let clear_btn = IconButton::new(k.glyph.clear)
            .variant(IconButtonVariant::GhostMuted)
            .control_size(ControlSize::Regular)
            .label("Clear search")
            .build(&k)
            .key("clear");
        col().padding(8.0).child(
            FindBar::new(&s.query)
                .key("find")
                .width(Some(500.0))
                .status_placement(FindBarStatusPlacement::InsideInput)
                .status_key("count")
                .matches(s.active, s.total)
                .option(case_btn)
                .input_trailing(clear_btn)
                .on_edit(|s: &mut App| &mut s.query)
                .on_change(|s: &mut App, _| {
                    s.total = usize::from(!s.query.text.is_empty());
                    s.active = (s.total > 0).then_some(0);
                })
                .build(&k),
        )
    }

    let mut rt = Runtime::new(
        App { query: TextEdit::new("rust"), active: Some(1), total: 4 },
        view,
        (540.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let els = rt.elements();
    assert!(!has_path(&els, "find/count"));
    let query = find_path(&els, "find/query").rect;
    let input = find_path(&els, "find/query/value/input").rect;
    let count = find_path(&els, "find/query/trailing/count").rect;
    let clear_el = find_path(&els, "find/query/trailing/clear");
    let clear = clear_el.rect;
    let options = find_path(&els, "find/options").rect;
    let divider = find_path(&els, "find/divider").rect;
    let prev = find_path(&els, "find/prev").rect;
    let next = find_path(&els, "find/next").rect;
    let close = find_path(&els, "find/close").rect;

    assert!(rect_inside(count, query));
    assert!(rect_inside(clear, query));
    assert!(input[0] + input[2] < count[0], "input sits left of count");
    assert!(count[0] + count[2] < clear[0], "count sits left of clear");
    assert!(clear[0] + clear[2] < options[0], "clear sits left of options");
    assert!(options[0] + options[2] < divider[0], "options sits left of divider");
    assert!(divider[0] + divider[2] < prev[0], "divider sits left of prev");
    assert!(prev[0] + prev[2] < next[0], "prev sits left of next");
    assert!(next[0] + next[2] < close[0], "next sits left of close");

    let clear_path = clear_el.path.clone();
    assert!(!clear_path.contains("/#"), "no unkeyed wrapper churn in {clear_path}");

    // Clicking the status readout inside the textbox focuses the inner query editor.
    assert!(!find_path(&els, "find/query/value/input").focused);
    click_path(&mut rt, "find/query/trailing/count");
    assert!(find_path(&rt.elements(), "find/query/value/input").focused);

    // Clearing the query (status -> None) and retyping (status -> Some) keeps clear's exact path.
    rt.update(|s, tx| {
        s.query.replace_text("");
        s.active = None;
        s.total = 0;
        tx.instant();
    });
    rt.frame(0.0);
    let empty_els = rt.elements();
    assert!(!has_path(&empty_els, "find/query/trailing/count"));
    assert_eq!(find_path(&empty_els, "find/query/trailing/clear").path, clear_path);

    rt.key(KeyEvent { key: Key::Text("a".into()), mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.query.text, "a");
    let retyped_els = rt.elements();
    assert!(has_path(&retyped_els, "find/query/trailing/count"));
    assert_eq!(find_path(&retyped_els, "find/query/trailing/clear").path, clear_path);
}

#[test]
fn status_placement_inside_input_disabled_matches_beside_opacity() {
    fn view(q: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        let k = Kit::neutral(true);
        col()
            .padding(8.0)
            .gap(8.0)
            .child(FindBar::new(q).key("beside").matches(Some(0), 2).disabled(true).build(&k))
            .child(
                FindBar::new(q)
                    .key("inside-plain")
                    .status_placement(FindBarStatusPlacement::InsideInput)
                    .matches(Some(0), 2)
                    .disabled(true)
                    .build(&k),
            )
            .child(
                FindBar::new(q)
                    .key("inside-boxed")
                    .boxed_input(true)
                    .status_placement(FindBarStatusPlacement::InsideInput)
                    .matches(Some(0), 2)
                    .disabled(true)
                    .build(&k),
            )
    }

    let mut rt = Runtime::new(TextEdit::new("q"), view, (420.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let els = rt.elements();

    let beside = find_path(&els, "beside/status");
    let beside_label = find_path(&els, "beside/status/label");
    assert!((beside.layer_opacity - 0.5).abs() < 1e-4);

    for id in ["inside-plain", "inside-boxed"] {
        let status = find_path(&els, &format!("{id}/query/trailing/status"));
        let label = find_path(&els, &format!("{id}/query/trailing/status/label"));
        assert!((status.layer_opacity - beside.layer_opacity).abs() < 1e-4, "{id} must not double-dim status");
        assert!((status.opacity - beside.opacity).abs() < 1e-4);
        assert!((label.layer_opacity - beside_label.layer_opacity).abs() < 1e-4);
    }
}

#[test]
fn find_bar_action_tooltips_close_hover_ink_and_autofill() {
    struct App {
        q1: TextEdit,
        q2: TextEdit,
    }
    const RED_HOVER: Color = Color { r: 0.74, g: 0.05, b: 0.11, a: 1.0 };

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(false);
        col().gap(8.0)
            .child(
                FindBar::new(&s.q1)
                    .key("def")
                    .previous_label("Previous match")
                    .next_label("Next match")
                    .close_label("Close search")
                    .close_skin_with(|skin| skin.fill(Color::TRANSPARENT).hover(RED_HOVER).icon_hover(Color::WHITE))
                    .on_edit(|a: &mut App| &mut a.q1)
                    .build(&k),
            )
            .child(
                FindBar::new(&s.q2)
                    .key("custom")
                    .previous_help("Jump backward")
                    .previous_shortcut("shift+enter")
                    .next_help("")
                    .close_help("Hide bar")
                    .autofill(Autofill::Username)
                    .on_edit(|a: &mut App| &mut a.q2)
                    .build(&k),
            )
    }

    let mut rt = Runtime::new(
        App { q1: TextEdit::new("a"), q2: TextEdit::new("b") },
        view, (480.0, 180.0), Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let els = rt.elements();

    // Without shortcuts, action buttons default hover tooltips to their resolved labels without
    // duplicating the label as an accessibility description.
    assert_eq!(find_path(&els, "def/prev").help.as_deref(), Some("Previous match"));
    assert_eq!(find_path(&els, "def/next").help.as_deref(), Some("Next match"));
    assert_eq!(find_path(&els, "def/close").help.as_deref(), Some("Close search"));
    assert_eq!(find_path(&els, "def/close").label.as_deref(), Some("Close search"));
    assert_eq!(find_path(&els, "def/close").description, None);

    // Explicit `*_help` overrides tooltip (joining shortcut when present); empty suppresses it.
    let prev_custom_help = find_path(&els, "custom/prev").help.as_deref().unwrap();
    assert!(prev_custom_help.starts_with("Jump backward  "), "got {prev_custom_help:?}");
    assert_eq!(find_path(&els, "custom/next").help, None);
    assert_eq!(find_path(&els, "custom/close").help.as_deref(), Some("Hide bar"));
    assert_eq!(find_path(&els, "custom/close").description.as_deref(), Some("Hide bar"));

    // Light-theme close button keeps resting muted ink and switches to white on hover.
    let light = Kit::neutral(false);
    assert_eq!(find_path(&els, "def/close/icon").text_color, Some(light.c.icon_muted));
    let cr = find_path(&els, "def/close").rect;
    rt.pointer_move(cr[0] + cr[2] * 0.5, cr[1] + cr[3] * 0.5);
    rt.frame(0.016);
    rt.settle_all();
    rt.frame(0.032);
    assert_eq!(find_path(&rt.elements(), "def/close/icon").text_color, Some(Color::WHITE));

    // Query input defaults to `Autofill::Off` and honors explicit `.autofill(...)`.
    rt.update(|_, tx| tx.focus("def", false));
    rt.frame(0.0);
    assert_eq!(rt.core().focused_editable_autofill(), Some(Autofill::Off));
    rt.update(|_, tx| tx.focus("custom", false));
    rt.frame(0.0);
    assert_eq!(rt.core().focused_editable_autofill(), Some(Autofill::Username));
}
