use rune::{Color, Cx, El, Env, Key, KeyEvent, Mods, Runtime, TextEdit, col};

use super::{FindBar, FindBarAppearance};
use crate::{ButtonSkin, ButtonVariant, IconButton, IconButtonVariant, Kit};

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
    assert_eq!(close_hover.effective_fill, Some(k.c.danger.bg));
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