//! Tests for `El::key_layer` and `El::key_layer_up`: keyboard layers for open popups.

use super::*;
use crate::{
    Cx, El, Env, Ime, Key, KeyEvent, Mods, ScrollSpec, TextEdit, TextStyle, Transition, col, el, memo, text, text_input,
};

fn style() -> TextStyle { TextStyle::new(14.0, 400.0) }

fn scroll_offset<S: 'static>(rt: &Runtime<S>, key: &str) -> f64 {
    let id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some(key)).unwrap().id;
    rt.scroll.scrolls.get(&id).map_or(0.0, |s| s.offset)
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn press<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(0.0);
}

fn release<S: 'static>(rt: &mut Runtime<S>, key: Key) -> bool {
    let took = rt.key_up(KeyEvent { key, mods: Mods::default() });
    rt.frame(0.0);
    took
}

#[test]
fn autocomplete_popup_claims_nav_keys_while_focused_input_keeps_typing() {
    #[derive(Default)]
    struct S {
        edit: TextEdit,
        open: bool,
        selected: usize,
        picked: Option<usize>,
        submits: u32,
        previews: Vec<Key>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col()
            .key("root")
            .size(300.0, 200.0)
            .on_key_preview(|s: &mut S, ev, _| {
                s.previews.push(ev.key.clone());
                false
            })
            .child(
                text_input(&s.edit, style())
                    .key("query")
                    .size(200.0, 32.0)
                    .single_line()
                    .on_edit(|s: &mut S| &mut s.edit)
                    .on_submit(|s: &mut S, _| s.submits += 1),
            );
        if s.open {
            root = root.child(
                col()
                    .key("popup")
                    .absolute(0.0, 36.0)
                    .size(200.0, 80.0)
                    .key_layer(|s: &mut S, ev, _| match ev.key {
                        Key::Down => {
                            s.selected = (s.selected + 1).min(2);
                            true
                        }
                        Key::Up => {
                            s.selected = s.selected.saturating_sub(1);
                            true
                        }
                        Key::Enter => {
                            s.picked = Some(s.selected);
                            s.open = false;
                            true
                        }
                        Key::Escape => {
                            s.open = false;
                            true
                        }
                        _ => false,
                    }),
            );
        }
        root
    }

    let mut rt = Runtime::new(S { open: true, ..S::default() }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("query", true));
    rt.frame(0.0);

    // key_layer does not make the popup focusable.
    let popup = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("popup")).unwrap();
    assert!(!popup.focusable, "key_layer must not make an element focusable");
    assert!(!rt.wants_key_up(), "key_layer alone must not opt into key-up routing");

    // Typing falls through to the focused text field while popup stays open.
    press(&mut rt, Key::Text("a".into()));
    press(&mut rt, Key::Text("b".into()));
    assert_eq!(rt.state.edit.text, "ab");
    assert_eq!(focused_key(&rt).as_deref(), Some("query"));
    assert_eq!(rt.state.previews, [Key::Text("a".into()), Key::Text("b".into())]);

    // Navigation keys are claimed by the popup before preview and field editing.
    press(&mut rt, Key::Down);
    press(&mut rt, Key::Down);
    press(&mut rt, Key::Up);
    assert_eq!(rt.state.selected, 1);
    assert_eq!(rt.state.edit.text, "ab");
    assert_eq!(focused_key(&rt).as_deref(), Some("query"));
    assert_eq!(rt.state.previews.len(), 2, "claimed keys must not reach background on_key_preview");

    // Escape closes the popup without blurring the focused text field.
    press(&mut rt, Key::Escape);
    assert!(!rt.state.open);
    assert_eq!(focused_key(&rt).as_deref(), Some("query"), "Escape claimed by key_layer must not blur input");

    // Reopen and press Enter: popup claims Enter without firing field on_submit.
    rt.update(|s, _| s.open = true);
    rt.frame(0.0);
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.picked, Some(1));
    assert_eq!(rt.state.submits, 0, "claimed Enter must not submit background text field");
    assert_eq!(focused_key(&rt).as_deref(), Some("query"));
}

#[test]
fn blocking_menu_layer_blocks_background_button_tab_preview_default_and_scroll() {
    #[derive(Default)]
    struct S {
        open: bool,
        menu_keys: Vec<Key>,
        opener_presses: u32,
        default_presses: u32,
        preview_hits: u32,
        on_key_hits: u32,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut scroller = col()
            .key("scroller")
            .size(200.0, 80.0)
            .scroll(ScrollSpec { stick_bottom: false });
        for i in 0..10 {
            scroller = scroller.child(text(format!("row {i}")).h(30.0));
        }
        let mut root = col()
            .key("root")
            .size(300.0, 240.0)
            .on_key_preview(|s: &mut S, _, _| {
                s.preview_hits += 1;
                false
            })
            .on_key(|s: &mut S, _, _| {
                s.on_key_hits += 1;
                false
            })
            .child(
                el().key("opener")
                    .size(100.0, 30.0)
                    .role("button")
                    .focusable(true)
                    .press_on_return()
                    .on_press(|s: &mut S| s.opener_presses += 1),
            )
            .child(
                el().key("other")
                    .size(100.0, 30.0)
                    .role("button")
                    .focusable(true)
                    .default_button()
                    .on_press(|s: &mut S| s.default_presses += 1),
            )
            .child(scroller);
        if s.open {
            root = root.child(
                col()
                    .key("menu")
                    .absolute(0.0, 36.0)
                    .size(160.0, 100.0)
                    .key_layer(|s: &mut S, ev, _| {
                        s.menu_keys.push(ev.key.clone());
                        if ev.key == Key::Escape {
                            s.open = false;
                        }
                        true
                    }),
            );
        }
        root
    }

    let mut rt = Runtime::new(S { open: true, ..S::default() }, view, (300.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("opener", true));
    rt.frame(0.0);

    for k in [Key::Down, Key::Text(" ".into()), Key::Enter, Key::Tab, Key::PageDown, Key::Escape] {
        press(&mut rt, k);
    }

    assert_eq!(
        rt.state.menu_keys,
        [Key::Down, Key::Text(" ".into()), Key::Enter, Key::Tab, Key::PageDown, Key::Escape]
    );
    assert!(!rt.state.open);
    assert_eq!(rt.state.opener_presses, 0, "blocking layer must prevent Space/Return on focused button");
    assert_eq!(rt.state.default_presses, 0, "blocking layer must prevent default_button activation");
    assert_eq!(rt.state.preview_hits, 0, "blocking layer must run before on_key_preview");
    assert_eq!(rt.state.on_key_hits, 0, "blocking layer must run before on_key");
    assert_eq!(focused_key(&rt).as_deref(), Some("opener"), "blocking layer must block Tab focus movement");
    assert_eq!(scroll_offset(&rt, "scroller"), 0.0, "blocking layer must block PageDown scroll");
}

#[test]
fn stacked_popups_last_mounted_wins_and_falls_back_when_closed() {
    #[derive(Default)]
    struct S {
        second_open: bool,
        second_claims: bool,
        log: Vec<&'static str>,
        edit: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col()
            .size(300.0, 200.0)
            .child(
                text_input(&s.edit, style())
                    .key("field")
                    .size(160.0, 30.0)
                    .single_line()
                    .on_edit(|s: &mut S| &mut s.edit),
            )
            .child(
                col()
                    .key("first")
                    .size(120.0, 40.0)
                    .key_layer(|s: &mut S, _, _| {
                        s.log.push("first");
                        true
                    }),
            );
        if s.second_open {
            root = root.child(
                col()
                    .key("second")
                    .size(120.0, 40.0)
                    .key_layer(|s: &mut S, _, _| {
                        s.log.push("second");
                        s.second_claims
                    }),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        S { second_open: true, second_claims: true, ..S::default() },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("field", true));
    rt.frame(0.0);

    // Topmost (last in tree order) layer wins.
    press(&mut rt, Key::Down);
    assert_eq!(rt.state.log, ["second"]);

    // Even when the active layer declines (returns false), the underlying layer does NOT run;
    // at most one layer is active, so the key falls through to the focused field.
    rt.update(|s, _| s.second_claims = false);
    rt.frame(0.0);
    press(&mut rt, Key::Text("z".into()));
    assert_eq!(rt.state.log, ["second", "second"]);
    assert_eq!(rt.state.edit.text, "z");

    // Once the top layer unmounts, the first layer becomes active.
    rt.update(|s, _| s.second_open = false);
    rt.frame(0.0);
    press(&mut rt, Key::Down);
    assert_eq!(rt.state.log, ["second", "second", "first"]);
}

#[test]
fn exiting_inert_and_behind_modal_layers_are_ignored() {
    #[derive(Default)]
    struct S {
        show_exiting: bool,
        inert_layer: bool,
        modal_open: bool,
        modal_inner_layer: bool,
        log: Vec<&'static str>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().key("root").size(300.0, 200.0).child(
            el().key("base")
                .size(100.0, 30.0)
                .focusable(true)
                .on_key(|s: &mut S, _, _| {
                    s.log.push("base");
                    true
                }),
        );
        let mut bg_layer = col()
            .key("bg-layer")
            .size(100.0, 40.0)
            .key_layer(|s: &mut S, _, _| {
                s.log.push("bg-layer");
                true
            });
        if s.inert_layer {
            bg_layer = bg_layer.inert();
        }
        root = root.child(bg_layer);
        if s.show_exiting {
            root = root.child(
                col()
                    .key("exiting-layer")
                    .size(100.0, 40.0)
                    .transition(Transition::opacity())
                    .key_layer(|s: &mut S, _, _| {
                        s.log.push("exiting-layer");
                        true
                    }),
            );
        }
        if s.modal_open {
            let mut modal = col()
                .key("modal")
                .absolute(40.0, 40.0)
                .size(180.0, 120.0)
                .modal(true, |s: &mut S| {
                    s.log.push("modal-dismiss");
                    s.modal_open = false;
                })
                .child(
                    el().key("modal-btn")
                        .size(80.0, 30.0)
                        .focusable(true)
                        .on_key(|s: &mut S, ev, _| {
                            if ev.key == Key::Down {
                                s.log.push("modal-btn");
                                return true;
                            }
                            false
                        }),
                );
            if s.modal_inner_layer {
                modal = modal.child(
                    col()
                        .key("modal-layer")
                        .size(100.0, 40.0)
                        .key_layer(|s: &mut S, ev, _| {
                            s.log.push("modal-layer");
                            if ev.key == Key::Escape {
                                s.modal_inner_layer = false;
                            }
                            true
                        }),
                );
            }
            root = root.child(modal);
        }
        root
    }

    let mut rt = Runtime::new(S { show_exiting: true, ..S::default() }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("base", true));
    rt.frame(0.0);

    // Mounted exiting-layer is active initially.
    press(&mut rt, Key::Down);
    assert_eq!(rt.state.log, ["exiting-layer"]);

    // Begin exit transition: exiting-layer is still in tree mid-fade, must be ignored so bg-layer wins.
    rt.update(|s, _| s.show_exiting = false);
    rt.frame(0.016);
    assert!(
        rt.elements().iter().any(|e| e.key.as_deref() == Some("exiting-layer") && e.exiting),
        "exiting-layer should still be fading out"
    );
    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    rt.frame(0.032);
    assert_eq!(rt.state.log, ["exiting-layer", "bg-layer"]);

    // Inert layer is ignored: key falls through to focused base element.
    rt.update(|s, _| s.inert_layer = true);
    rt.frame(1.0);
    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    rt.frame(1.0);
    assert_eq!(rt.state.log, ["exiting-layer", "bg-layer", "base"]);

    // Re-enable bg-layer and open a modal: bg-layer is behind modal_scope, so modal-btn hears Down.
    rt.update(|s, _| {
        s.inert_layer = false;
        s.modal_open = true;
    });
    rt.frame(1.0);
    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    rt.frame(1.0);
    assert_eq!(rt.state.log.last(), Some(&"modal-btn"), "layer behind modal_scope must be inactive");

    // A key_layer INSIDE the modal IS active; its Escape closes the inner popup without dismissing the modal.
    rt.update(|s, _| s.modal_inner_layer = true);
    rt.frame(1.0);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0);
    assert_eq!(rt.state.log.last(), Some(&"modal-layer"));
    assert!(rt.state.modal_open, "inner key_layer Escape must not dismiss enclosing modal");
    assert!(!rt.state.modal_inner_layer);
}

#[test]
fn focus_inside_layer_runs_inner_routing_with_key_layer_at_boundary() {
    #[derive(Default)]
    struct S {
        edit: TextEdit,
        layer_default: bool,
        decline_f2: bool,
        log: Vec<&'static str>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut inner = col()
            .key("popup")
            .size(220.0, 140.0)
            .key_layer(|s: &mut S, ev, _| {
                if ev.key == Key::Function(2) && s.decline_f2 {
                    s.log.push("layer-declined-f2");
                    return false;
                }
                s.log.push("layer");
                true
            })
            .on_key_preview(|s: &mut S, _, _| {
                s.log.push("inner-preview");
                false
            })
            .on_key(|s: &mut S, _, _| {
                s.log.push("inner-on-key");
                false
            })
            .child(
                text_input(&s.edit, style())
                    .key("popup-input")
                    .size(180.0, 30.0)
                    .single_line()
                    .on_edit(|s: &mut S| &mut s.edit),
            )
            .child(
                el().key("popup-btn")
                    .size(100.0, 30.0)
                    .role("button")
                    .focusable(true)
                    .on_press(|s: &mut S| s.log.push("popup-btn-press")),
            );
        if s.layer_default {
            inner = inner.child(
                el().key("popup-default")
                    .size(80.0, 30.0)
                    .role("button")
                    .focusable(true)
                    .default_button()
                    .on_press(|s: &mut S| s.log.push("popup-default")),
            );
        }
        col()
            .key("outer")
            .size(320.0, 240.0)
            .on_key_preview(|s: &mut S, _, _| {
                s.log.push("outer-preview");
                false
            })
            .on_key(|s: &mut S, _, _| {
                s.log.push("outer-on-key");
                true
            })
            .on_escape(|s: &mut S, _| s.log.push("outer-escape"))
            .child(
                el().key("bg-default")
                    .size(80.0, 30.0)
                    .role("button")
                    .focusable(true)
                    .default_button()
                    .on_press(|s: &mut S| s.log.push("bg-default")),
            )
            .child(inner)
    }

    let mut rt = Runtime::new(S::default(), view, (320.0, 240.0), Env::new(true, 1.0));
    rt.on_key = Some(|s, ev, _| {
        if ev.key == Key::Function(2) {
            s.log.push("app-on-key-f2");
            return true;
        }
        false
    });
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("popup-input", true));
    rt.frame(0.0);

    // 1. Typing goes to focused text input inside layer; inner preview runs, outer preview does NOT.
    press(&mut rt, Key::Text("x".into()));
    assert_eq!(rt.state.edit.text, "x");
    assert_eq!(rt.state.log, ["inner-preview"]);

    // 2. Key left by text field (PageDown) goes to key_layer at boundary.
    rt.state.log.clear();
    press(&mut rt, Key::PageDown);
    assert_eq!(rt.state.log, ["inner-preview", "layer"]);

    // 3. Enter with no on_submit and no default_button inside layer does NOT fire bg-default; reaches key_layer.
    rt.state.log.clear();
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.log, ["inner-preview", "layer"]);

    // 4. Escape in focused text input inside layer reaches key_layer without blurring field or firing outer-escape.
    rt.state.log.clear();
    press(&mut rt, Key::Escape);
    assert_eq!(rt.state.log, ["inner-preview", "layer"]);
    assert_eq!(focused_key(&rt).as_deref(), Some("popup-input"), "Escape taken by key_layer must not blur inner input");

    // 5. Tab stays inside layer (cycles between popup-input and popup-btn, never jumping to bg-default).
    rt.state.log.clear();
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("popup-btn"));
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("popup-input"));

    // 6. Focused button inside layer: Space activates button; Down bubbles inner-on-key -> layer (never outer-on-key).
    rt.update(|_, tx| tx.focus("popup-btn", true));
    rt.frame(0.0);
    rt.state.log.clear();
    press(&mut rt, Key::Text(" ".into()));
    assert_eq!(rt.state.log, ["inner-preview", "inner-on-key", "popup-btn-press"]);

    rt.state.log.clear();
    press(&mut rt, Key::Down);
    assert_eq!(rt.state.log, ["inner-preview", "inner-on-key", "layer"]);

    // 7. When layer has its own default_button, Enter activates it; bg-default is never activated.
    rt.update(|s, _| s.layer_default = true);
    rt.frame(0.0);
    rt.state.log.clear();
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.log, ["inner-preview", "inner-on-key", "popup-default"]);

    // 8. When key_layer declines a key (returns false), window on_key can handle it without hitting outer-on-key.
    rt.update(|s, _| s.decline_f2 = true);
    rt.frame(0.0);
    rt.state.log.clear();
    press(&mut rt, Key::Function(2));
    assert_eq!(rt.state.log, ["inner-preview", "inner-on-key", "layer-declined-f2", "app-on-key-f2"]);
}

#[test]
fn key_layer_up_routes_outside_and_inside_layer_and_sets_wants_key_up() {
    #[derive(Default)]
    struct S {
        open: bool,
        layer_claims_up: bool,
        inner_claims_up: bool,
        log: Vec<&'static str>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col()
            .key("root")
            .size(300.0, 200.0)
            .on_key_up(|s: &mut S, _, _| {
                s.log.push("root-up");
                true
            })
            .child(
                el().key("bg")
                    .size(100.0, 30.0)
                    .focusable(true)
                    .on_key_up(|s: &mut S, _, _| {
                        s.log.push("bg-up");
                        true
                    }),
            );
        if s.open {
            root = root.child(
                col()
                    .key("popup")
                    .size(160.0, 80.0)
                    .key_layer_up(|s: &mut S, _, _| {
                        s.log.push("layer-up");
                        s.layer_claims_up
                    })
                    .child(
                        el().key("inner")
                            .size(100.0, 30.0)
                            .focusable(true)
                            .on_key_up(|s: &mut S, _, _| {
                                s.log.push("inner-up");
                                s.inner_claims_up
                            }),
                    ),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        S { open: true, layer_claims_up: true, inner_claims_up: false, ..S::default() },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.wants_key_up(), "key_layer_up must opt into key-up routing");

    // Focus outside layer: key_layer_up runs FIRST and blocks background on_key_up when returning true.
    rt.update(|_, tx| tx.focus("bg", true));
    rt.frame(0.0);
    assert!(release(&mut rt, Key::Down));
    assert_eq!(rt.state.log, ["layer-up"]);

    // Returning false from key_layer_up falls through to focused background on_key_up.
    rt.update(|s, _| {
        s.layer_claims_up = false;
        s.log.clear();
    });
    rt.frame(0.0);
    assert!(release(&mut rt, Key::Text("a".into())));
    assert_eq!(rt.state.log, ["layer-up", "bg-up"]);

    // Focus inside layer: inner on_key_up runs first; when it declines, key_layer_up runs at boundary
    // and outer root-up never runs.
    rt.update(|s, tx| {
        s.layer_claims_up = true;
        s.inner_claims_up = false;
        s.log.clear();
        tx.focus("inner", true);
    });
    rt.frame(0.0);
    assert!(release(&mut rt, Key::Down));
    assert_eq!(rt.state.log, ["inner-up", "layer-up"]);

    // When inner on_key_up consumes it, key_layer_up does not run.
    rt.update(|s, _| {
        s.inner_claims_up = true;
        s.log.clear();
    });
    rt.frame(0.0);
    assert!(release(&mut rt, Key::Down));
    assert_eq!(rt.state.log, ["inner-up"]);

    // When inner and key_layer_up both decline while focus is inside layer, outer root-up still
    // does not run and the unconsumed release triggers no commit.
    rt.update(|s, _| {
        s.inner_claims_up = false;
        s.layer_claims_up = false;
        s.log.clear();
    });
    rt.frame(0.0);
    let commits_before = rt.stats.commits;
    assert!(release(&mut rt, Key::Down));
    assert_eq!(rt.state.log, ["inner-up", "layer-up"]);
    assert_eq!(rt.stats.commits, commits_before, "unconsumed key-up must not trigger a commit");
}

#[test]
fn ime_composition_shields_key_layer_and_memo_root_keeps_handlers() {
    #[derive(Default)]
    struct S {
        edit: TextEdit,
        down_hits: u32,
        up_hits: u32,
        count: u32,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let popup = memo("popup-memo", (), || col().key("popup-memo").size(140.0, 60.0))
            .key_layer(|s: &mut S, ev, tx| {
                s.down_hits += 1;
                if ev.key == Key::Escape {
                    return true;
                }
                tx.live_only();
                false
            })
            .key_layer_up(|s: &mut S, _, _| {
                s.up_hits += 1;
                true
            });
        col()
            .size(260.0, 160.0)
            .child(
                text_input(&s.edit, style())
                    .key("ime-field")
                    .size(180.0, 30.0)
                    .single_line()
                    .on_edit(|s: &mut S| &mut s.edit),
            )
            .child(popup)
            .child(text(s.count.to_string()).key("cnt"))
    }

    let mut rt = Runtime::new(S::default(), view, (260.0, 160.0), Env::new(true, 1.0));
    rt.check_live_only(false);
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("ime-field", true));
    rt.frame(0.0);

    // IME composition shields Enter and Escape from key_layer.
    rt.ime(Ime::Preedit("ni".into(), Some((0, 2)), Vec::new()));
    rt.frame(0.0);
    press(&mut rt, Key::Enter);
    press(&mut rt, Key::Escape);
    assert_eq!(rt.state.down_hits, 0, "IME preedit must keep Enter and Escape from key_layer");

    rt.ime(Ime::Commit("你".into()));
    rt.frame(0.0);

    // Memo root keeps both key_layer and key_layer_up across commits, and declined live_only does
    // not suppress the focused text field's commit.
    let commits_before = rt.stats.commits;
    press(&mut rt, Key::Text("a".into()));
    assert_eq!(rt.state.down_hits, 1, "key_layer attached to memo root must run");
    assert_eq!(rt.state.edit.text, "你a");
    assert_eq!(rt.stats.commits, commits_before + 1, "declined key_layer live_only must not suppress edit commit");

    assert!(rt.wants_key_up(), "key_layer_up attached to memo root must set wants_key_up");
    assert!(release(&mut rt, Key::Escape));
    assert_eq!(rt.state.up_hits, 1, "key_layer_up attached to memo root must run");
}
