use super::*;
use crate::{Ime, TextEdit, TextStyle, text_input};

#[derive(Default)]
struct OsrHost {
    field: TextEdit,
    show_surface: bool,
    secure_surface: bool,
    log: Vec<String>,
}

fn view(s: &OsrHost, _: &mut Cx<OsrHost>) -> El {
    let mut surface = el()
        .key("web")
        .size(300.0, 160.0)
        .focusable(true)
        .ime_cursor();
    if s.secure_surface {
        surface = surface.secure();
    }
    col().size(300.0, 200.0).children([
        text_input(&s.field, TextStyle::new(14.0, 400.0))
            .key("url")
            .size(200.0, 30.0)
            .on_edit(|s: &mut OsrHost| &mut s.field),
        el().key("other").size(40.0, 10.0).focusable(true),
        if s.show_surface { surface } else { el().key("empty") },
    ])
}

fn host() -> Runtime<OsrHost> {
    let mut rt = Runtime::new(
        OsrHost {
            show_surface: true,
            ..Default::default()
        },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.hooks.on_ime = Some(|s, ev, _| {
        s.log.push(format!("{ev:?}"));
        true
    });
    rt.frame(0.0);
    rt
}

#[test]
fn ime_area_override_refines_ime_cursor_and_scales_to_window_points() {
    let mut rt = host();
    assert_eq!(rt.ime_area(), Some([0.0, 40.0, 300.0, 160.0]));
    assert_eq!(rt.ime_area_override(), None);

    rt.set_ime_area_override(Some([120.0, 85.0, 2.0, 18.0]));
    assert_eq!(rt.ime_area_override(), Some([120.0, 85.0, 2.0, 18.0]));
    assert_eq!(rt.ime_area(), Some([120.0, 85.0, 2.0, 18.0]));
    assert_eq!(rt.window_ime_area(), Some(rt.to_window([120.0, 85.0, 2.0, 18.0])));

    // Subsequent frames keep the override while focus stays put.
    rt.frame(0.0);
    assert_eq!(rt.ime_area(), Some([120.0, 85.0, 2.0, 18.0]));

    // Negative sizes clamp to zero; non-finite values clear the override.
    rt.set_ime_area_override(Some([10.0, 20.0, -4.0, -8.0]));
    assert_eq!(rt.ime_area(), Some([10.0, 20.0, 0.0, 0.0]));
    rt.set_ime_area_override(Some([f32::NAN, 20.0, 2.0, 18.0]));
    assert_eq!(rt.ime_area_override(), None);
    assert_eq!(rt.ime_area(), Some([0.0, 40.0, 300.0, 160.0]));

    // Tx::set_ime_area_override sets and clears via the last call in a turn.
    rt.update(|_, tx| {
        tx.set_ime_area_override(Some([1.0, 2.0, 3.0, 4.0]));
        tx.set_ime_area_override(Some([50.0, 90.0, 2.0, 20.0]));
    });
    rt.frame(0.0);
    assert_eq!(rt.ime_area(), Some([50.0, 90.0, 2.0, 20.0]));

    rt.update(|_, tx| tx.set_ime_area_override(None));
    rt.frame(0.0);
    assert_eq!(rt.ime_area_override(), None);
    assert_eq!(rt.ime_area(), Some([0.0, 40.0, 300.0, 160.0]));
}

#[test]
fn ime_area_override_yields_to_text_input_secure_unmount_and_clears_on_focus_move() {
    let mut rt = host();
    rt.update(|_, tx| tx.focus("web", false));
    rt.frame(0.0);
    rt.set_ime_area_override(Some([120.0, 85.0, 2.0, 18.0]));
    assert_eq!(rt.ime_area(), Some([120.0, 85.0, 2.0, 18.0]));

    // Secure focused element always suppresses IME area, even with an override.
    rt.update(|s, _| s.secure_surface = true);
    rt.frame(0.0);
    assert_eq!(rt.ime_area(), None);
    rt.update(|s, _| s.secure_surface = false);
    rt.frame(0.0);
    assert_eq!(rt.ime_area(), Some([120.0, 85.0, 2.0, 18.0]));

    // Moving focus clears the override automatically.
    rt.update(|_, tx| tx.focus("other", false));
    rt.frame(0.0);
    assert_eq!(rt.ime_area_override(), None);
    assert_eq!(rt.ime_area(), Some([0.0, 40.0, 300.0, 160.0]));

    // A focused built-in text_input wins over an override set while it is focused.
    rt.update(|s, _| s.field.focused = true);
    rt.frame(0.0);
    let field_area = rt.ime_area().expect("focused text_input IME area");
    assert!(field_area[1] < 30.0);
    rt.set_ime_area_override(Some([120.0, 85.0, 2.0, 18.0]));
    assert_eq!(rt.ime_area(), Some(field_area));

    // Unmounting the ime_cursor element turns IME off even if an override is stored.
    rt.update(|s, _| {
        s.field.focused = false;
        s.show_surface = false;
    });
    rt.frame(0.0);
    rt.set_ime_area_override(Some([120.0, 85.0, 2.0, 18.0]));
    assert_eq!(rt.ime_area(), None);
}

#[test]
fn focused_non_edit_ime_cursor_receives_standalone_emoji_commit_and_keeps_area_after_focus_round_trip() {
    let mut rt = host();
    rt.update(|_, tx| tx.focus("web", false));
    rt.frame(0.0);
    assert_eq!(rt.ime_area(), Some([0.0, 40.0, 300.0, 160.0]));

    // Same-turn focus round-trip (web -> other -> web) must still rebuild ime_area.
    {
        let (core, mut app) = rt.split_mut();
        let web_path = core.kbd.focus.owned().expect("web focused");
        core.set_focus(&mut app, None, false);
        core.set_focus(&mut app, Some(web_path), false);
    }
    rt.frame(0.0);
    assert_eq!(rt.ime_area(), Some([0.0, 40.0, 300.0, 160.0]));

    // Standalone Ime::Commit (such as macOS Character Palette) reaches App::on_ime.
    rt.ime(Ime::Commit("😀".into()));
    rt.frame(0.0);
    assert_eq!(rt.state.log, vec!["Commit(\"😀\")"]);
}
