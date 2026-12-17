use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col, el};

use super::{CLOSE_KEY, ImageZoom, KEY, Preview, PreviewFrame};
use crate::{Button, Kit};

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::ElementInfo> {
    rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some(key))
}

fn focused_info<S: 'static>(rt: &Runtime<S>) -> Option<rune::ElementInfo> {
    rt.elements().into_iter().find(|e| !e.exiting && e.focused)
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    focused_info(rt).and_then(|e| e.key)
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

fn send_key<S: 'static>(rt: &mut Runtime<S>, key: Key, shift: bool) {
    rt.key(KeyEvent { key, mods: Mods { shift, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
}

fn click_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let r = find_el(rt, key).unwrap_or_else(|| panic!("missing element {key}")).rect;
    let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

#[test]
fn preview_exposes_dialog_role_label_autofocus_modal_trap_and_focus_return() {
    struct App {
        zoom: ImageZoom,
        open: bool,
        web_focus: bool,
        label: Option<String>,
        focus_return: Option<String>,
    }

    fn view(s: &App, cx: &mut Cx<App>) -> El {
        if s.web_focus {
            cx.web_focus();
        }
        let k = Kit::neutral(true);
        let bg = col()
            .w_full()
            .h_full()
            .gap(8.0)
            .child(
                Button::new("Open preview")
                    .on_press(|s: &mut App| s.open = true)
                    .build(&k)
                    .key("bg-trigger"),
            )
            .child(Button::new("Other").build(&k).key("bg-other"))
            .child(Button::new("Return target").build(&k).key("return-target"));
        let mut root = el().w_full().h_full().child(bg);
        if s.open {
            let mut preview = Preview::new(|s: &mut App| &mut s.zoom, [600.0, 400.0], el().key("pic"))
                .on_close(|s: &mut App, _| s.open = false);
            if let Some(label) = &s.label {
                preview = preview.label(label.clone());
            }
            if let Some(ret) = &s.focus_return {
                preview = preview.focus_return(ret.clone());
            }
            root = root.child(preview.build(&s.zoom, &k, [900.0, 640.0], true));
        }
        root
    }

    for (web_focus, custom_label, expected_label) in [
        (false, None, "Preview"),
        (false, Some("   "), "Preview"),
        (false, Some("Architecture diagram"), "Architecture diagram"),
        (true, Some("Photo.png"), "Photo.png"),
    ] {
        let mut rt = Runtime::new(
            App {
                zoom: ImageZoom::new(),
                open: false,
                web_focus,
                label: custom_label.map(str::to_owned),
                focus_return: Some("return-target".to_owned()),
            },
            view,
            (900.0, 640.0),
            Env::new(true, 1.0),
        );
        rt.set_full_keyboard_access(true);
        rt.frame(0.0);

        // Focus a different background control so restoring to `return-target` proves `focus_return` wins.
        rt.update(|_, tx| tx.focus("bg-other", true));
        rt.frame(1.0 / 60.0);
        assert_eq!(focused_key(&rt).as_deref(), Some("bg-other"));

        // Open Preview: close button receives autofocus immediately.
        rt.update(|s, _| s.open = true);
        rt.frame(1.0 / 60.0);
        assert_eq!(
            focused_key(&rt).as_deref(),
            Some(CLOSE_KEY),
            "web_focus={web_focus}: Preview open must autofocus close button",
        );

        // AccessKit tree reports dialog role, accessible name, modal state, and hides background.
        let tree = rt.accessibility_json();
        let dlg = find_a11y(&tree, KEY).expect("Preview root must appear in AccessKit tree");
        assert_eq!(dlg["role"], "dialog");
        assert_eq!(dlg["name"], expected_label);
        assert!(has_state(dlg, "modal"), "Preview dialog must report modal state: {dlg}");
        assert!(find_a11y(&tree, "bg-trigger").is_none(), "background hidden while modal Preview is open");
        assert!(find_a11y(&tree, "bg-other").is_none(), "background hidden while modal Preview is open");

        // Tab and Shift+Tab stay trapped inside the Preview dialog and cycle its controls.
        let mut visited = Vec::new();
        for shift in [false, true] {
            for _ in 0..8 {
                send_key(&mut rt, Key::Tab, shift);
                let info = focused_info(&rt).expect("Tab inside Preview must keep focus inside modal");
                assert!(
                    info.path.contains(KEY),
                    "web_focus={web_focus} shift={shift}: focus escaped Preview to {}",
                    info.path,
                );
                assert!(
                    !matches!(info.key.as_deref(), Some("bg-trigger" | "bg-other" | "return-target")),
                    "focus must never escape to background: {info:?}",
                );
                if let Some(k) = info.key {
                    visited.push(k);
                }
            }
        }
        for control in ["image-preview-zoom-out", "image-preview-zoom-level", "image-preview-zoom-in", CLOSE_KEY] {
            assert!(
                visited.iter().any(|k| k == control),
                "web_focus={web_focus}: Tab cycle inside Preview must reach {control}, saw {visited:?}",
            );
        }

        // Escape dismisses Preview and focus_return restores focus to `return-target`.
        send_key(&mut rt, Key::Escape, false);
        assert!(!rt.state.open, "Escape must close unzoomed Preview");
        assert_eq!(
            focused_key(&rt).as_deref(),
            Some("return-target"),
            "web_focus={web_focus}: Escape must return focus via focus_return",
        );

        // Reopen and activate autofocused close button via Space: focus_return restores focus.
        rt.update(|_, tx| tx.focus("bg-other", true));
        rt.frame(1.0 / 60.0);
        rt.update(|s, _| s.open = true);
        rt.frame(1.0 / 60.0);
        assert_eq!(focused_key(&rt).as_deref(), Some(CLOSE_KEY));
        send_key(&mut rt, Key::Text(" ".into()), false);
        assert!(!rt.state.open, "Space on autofocused close button must close Preview");
        assert_eq!(
            focused_key(&rt).as_deref(),
            Some("return-target"),
            "web_focus={web_focus}: closing via Space on close button must return focus",
        );

        // Reopen and click close button with pointer: focus_return restores focus.
        rt.update(|_, tx| tx.focus("bg-other", true));
        rt.frame(1.0 / 60.0);
        rt.update(|s, _| s.open = true);
        rt.frame(1.0 / 60.0);
        assert_eq!(focused_key(&rt).as_deref(), Some(CLOSE_KEY));
        click_key(&mut rt, CLOSE_KEY);
        assert!(!rt.state.open, "clicking close button must close Preview");
        assert_eq!(
            focused_key(&rt).as_deref(),
            Some("return-target"),
            "web_focus={web_focus}: clicking close button must return focus",
        );
    }
}

#[test]
fn preview_frame_exposes_dialog_role_label_autofocus_modal_trap_and_focus_return() {
    struct App {
        open: bool,
        web_focus: bool,
        label: Option<String>,
        focus_return: Option<String>,
    }

    fn view(s: &App, cx: &mut Cx<App>) -> El {
        if s.web_focus {
            cx.web_focus();
        }
        let k = Kit::neutral(true);
        let bg = col()
            .w_full()
            .h_full()
            .gap(8.0)
            .child(
                Button::new("Open document")
                    .on_press(|s: &mut App| s.open = true)
                    .build(&k)
                    .key("bg-trigger"),
            )
            .child(Button::new("Other").build(&k).key("bg-other"))
            .child(Button::new("Return target").build(&k).key("return-target"));
        let mut root = el().w_full().h_full().child(bg);
        if s.open {
            let content = col()
                .key("doc-card")
                .size(360.0, 240.0)
                .fill(k.c.bg_base)
                .child(Button::new("Download").build(&k).key("inner-action"));
            let mut frame = PreviewFrame::new(content).on_close(|s: &mut App, _| s.open = false);
            if let Some(label) = &s.label {
                frame = frame.label(label.clone());
            }
            if let Some(ret) = &s.focus_return {
                frame = frame.focus_return(ret.clone());
            }
            root = root.child(frame.build(&k));
        }
        root
    }

    for (web_focus, custom_label, expected_label) in [
        (false, None, "Preview"),
        (false, Some("  "), "Preview"),
        (false, Some("Invoice.pdf"), "Invoice.pdf"),
        (true, Some("README.md"), "README.md"),
    ] {
        let mut rt = Runtime::new(
            App {
                open: false,
                web_focus,
                label: custom_label.map(str::to_owned),
                focus_return: Some("return-target".to_owned()),
            },
            view,
            (900.0, 640.0),
            Env::new(true, 1.0),
        );
        rt.set_full_keyboard_access(true);
        rt.frame(0.0);

        rt.update(|_, tx| tx.focus("bg-other", true));
        rt.frame(1.0 / 60.0);
        assert_eq!(focused_key(&rt).as_deref(), Some("bg-other"));

        // Open PreviewFrame: close button receives autofocus even when content has an earlier button.
        rt.update(|s, _| s.open = true);
        rt.frame(1.0 / 60.0);
        assert_eq!(
            focused_key(&rt).as_deref(),
            Some(CLOSE_KEY),
            "web_focus={web_focus}: PreviewFrame open must autofocus close button",
        );

        let tree = rt.accessibility_json();
        let dlg = find_a11y(&tree, KEY).expect("PreviewFrame root must appear in AccessKit tree");
        assert_eq!(dlg["role"], "dialog");
        assert_eq!(dlg["name"], expected_label);
        assert!(has_state(dlg, "modal"), "PreviewFrame dialog must report modal state: {dlg}");
        assert!(find_a11y(&tree, "bg-trigger").is_none(), "background hidden while modal PreviewFrame is open");

        // Tab and Shift+Tab remain trapped inside PreviewFrame.
        let mut visited = Vec::new();
        for shift in [false, true] {
            for _ in 0..6 {
                send_key(&mut rt, Key::Tab, shift);
                let info = focused_info(&rt).expect("Tab inside PreviewFrame must keep focus inside modal");
                assert!(
                    info.path.contains(KEY),
                    "web_focus={web_focus} shift={shift}: focus escaped PreviewFrame to {}",
                    info.path,
                );
                assert!(
                    !matches!(info.key.as_deref(), Some("bg-trigger" | "bg-other" | "return-target")),
                    "focus must never escape to background: {info:?}",
                );
                if let Some(k) = info.key {
                    visited.push(k);
                }
            }
        }
        assert!(visited.iter().any(|k| k == "inner-action"), "Tab must reach inner-action: {visited:?}");
        assert!(visited.iter().any(|k| k == CLOSE_KEY), "Tab must reach close button: {visited:?}");

        // Escape closes PreviewFrame and returns focus to `return-target`.
        send_key(&mut rt, Key::Escape, false);
        assert!(!rt.state.open, "Escape must close PreviewFrame");
        assert_eq!(
            focused_key(&rt).as_deref(),
            Some("return-target"),
            "web_focus={web_focus}: Escape must return focus via focus_return",
        );

        // Reopen and close via pointer click on close button: focus_return still restores focus.
        rt.update(|_, tx| tx.focus("bg-other", true));
        rt.frame(1.0 / 60.0);
        rt.update(|s, _| s.open = true);
        rt.frame(1.0 / 60.0);
        assert_eq!(focused_key(&rt).as_deref(), Some(CLOSE_KEY));
        click_key(&mut rt, CLOSE_KEY);
        assert!(!rt.state.open, "clicking close button must close PreviewFrame");
        assert_eq!(
            focused_key(&rt).as_deref(),
            Some("return-target"),
            "web_focus={web_focus}: clicking close button must return focus",
        );
    }
}

#[test]
fn preview_and_frame_modal_outside_click_dismisses_bounded_lightbox() {
    struct App {
        zoom: ImageZoom,
        open: bool,
        use_frame: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut root = el().w_full().h_full();
        if s.open {
            let overlay = if s.use_frame {
                PreviewFrame::new(el().key("doc").size(200.0, 150.0).fill(k.c.bg_base))
                    .on_close(|s: &mut App, _| s.open = false)
                    .build(&k)
            } else {
                Preview::new(|s: &mut App| &mut s.zoom, [200.0, 150.0], el().key("pic"))
                    .on_close(|s: &mut App, _| s.open = false)
                    .build(&s.zoom, &k, [600.0, 400.0], true)
            };
            root = root.child(el().key("bounded-host").absolute(0.0, 0.0).size(600.0, 400.0).child(overlay));
        }
        root
    }

    for use_frame in [false, true] {
        let mut rt = Runtime::new(
            App { zoom: ImageZoom::new(), open: true, use_frame },
            view,
            (900.0, 600.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        assert!(rt.state.open);

        // Press outside the bounded 600x400 host dismisses via modal_tx(true, ...).
        rt.pointer_move(820.0, 520.0);
        rt.pointer_down(820.0, 520.0);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(820.0, 520.0);
        rt.frame(1.0 / 60.0);
        assert!(
            !rt.state.open,
            "use_frame={use_frame}: outside click must dismiss modal Preview/PreviewFrame",
        );
    }
}
