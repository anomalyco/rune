use rune::{Color, Cx, Env, Key, KeyEvent, Mods, Runtime, col};

use super::*;

#[derive(Default)]
struct App {
    open: bool,
    shown: bool,
    variant: Option<IconButtonVariant>,
    disabled: bool,
    label: Option<&'static str>,
}

fn view(s: &App, _: &mut Cx<App>) -> El {
    let k = Kit::neutral(true);
    let mut layer = Vec::new();
    let mut dlg = Dialog::new("d", "Delete “Notes”?")
        .open(s.open)
        .close_button(s.shown)
        .close_disabled(s.disabled)
        .on_close(|s: &mut App| s.open = false)
        .child(col().w(200.0).h(40.0));
    if let Some(variant) = s.variant {
        dlg = dlg.close_variant(variant);
    }
    if let Some(label) = s.label {
        dlg = dlg.close_label(label);
    }
    dlg.build(&k, &mut layer);
    crate::root(col().w_full().h_full(), layer)
}

fn close_button_shown(rt: &Runtime<App>) -> bool {
    rt.elements().into_iter().any(|e| e.key.as_deref() == Some("close"))
}

#[test]
fn close_button_false_leaves_out_the_x_and_escape_still_closes() {
    let mut rt = Runtime::new(App { open: true, shown: true, ..App::default() }, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(close_button_shown(&rt), "the default shows it");

    let mut rt = Runtime::new(App { open: true, shown: false, ..App::default() }, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(!close_button_shown(&rt), "close_button(false) leaves it out");
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0);
    assert!(!rt.state.open, "Escape still requests dismissal");
}

#[test]
fn close_variant_defaults_to_ghost_and_supports_danger_with_label_and_disabled() {
    let k = Kit::neutral(true);

    // Default (no close_variant call): Ghost look is unchanged.
    let mut rt = Runtime::new(App { open: true, shown: true, ..App::default() }, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    let els = rt.elements();
    let close = els.iter().find(|e| e.key.as_deref() == Some("close")).expect("close button");
    let icon = els.iter().find(|e| e.path == format!("{}/icon", close.path)).expect("close icon");
    assert_eq!(close.fill, Color::TRANSPARENT, "default close button stays Ghost (transparent)");
    assert_eq!(icon.text_color, Some(k.c.text_base));
    assert!(rt.presented_pose(&close.path).unwrap().shadows().is_empty());

    // Danger variant with custom close_label paints danger tokens and closes on click.
    let mut rt = Runtime::new(
        App { open: true, shown: true, variant: Some(IconButtonVariant::Danger), disabled: false, label: Some("Discard") },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    let els = rt.elements();
    let close = els.iter().find(|e| e.key.as_deref() == Some("close")).expect("danger close button");
    let icon = els.iter().find(|e| e.path == format!("{}/icon", close.path)).expect("danger close icon");
    let pose = rt.presented_pose(&close.path).unwrap();
    let shadows = pose.shadows();
    assert_eq!(close.fill, k.c.danger.bg);
    assert_eq!(icon.text_color, Some(k.c.danger.fg));
    assert_eq!(close.label.as_deref(), Some("Discard"));
    assert_eq!(close.layer_opacity, 1.0);
    assert!(close.focusable);
    assert_eq!(shadows.len(), 1);
    assert!(shadows[0].inset && shadows[0].spread == 1.0 && shadows[0].color == k.c.danger.border);

    let (cx, cy) = rt.find("close").unwrap();
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(0.016);
    assert!(!rt.state.open, "danger close button still invokes on_close");

    // close_disabled(true) keeps the danger styling dimmed and blocks dismissal.
    let mut rt = Runtime::new(
        App { open: true, shown: true, variant: Some(IconButtonVariant::Danger), disabled: true, label: Some("Discard") },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    let els = rt.elements();
    let close = els.iter().find(|e| e.key.as_deref() == Some("close")).expect("disabled danger close button");
    assert_eq!(close.fill, k.c.danger.bg);
    assert_eq!(close.layer_opacity, 0.5);
    assert!(!close.focusable);
    let (cx, cy) = rt.find("close").unwrap();
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(0.016);
    assert!(rt.state.open, "disabled danger close button does not close");

    // close_button(false) still omits the button even when close_variant is set.
    let mut rt = Runtime::new(
        App { open: true, shown: false, variant: Some(IconButtonVariant::Danger), disabled: false, label: None },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(!close_button_shown(&rt));
}
