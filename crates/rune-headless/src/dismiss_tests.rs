use std::rc::Rc;

use rune::{Cx, El, Env, Runtime, Transition, col, row, text};

use crate::{
    Combobox, ComboboxEvent, ComboboxOption, ComboboxState, Dismiss, ErasedCombobox, Lens,
    Placement, Popover, Select, SelectOption, content_key, pin_lens, root, scrim_key,
};

fn assert_no_overlay_nodes<S: 'static>(rt: &Runtime<S>, key: &str, label: &str) {
    let content = content_key(key);
    let scrim = scrim_key(key);
    let lingering: Vec<_> = rt
        .elements()
        .into_iter()
        .filter(|e| matches!(e.key.as_deref(), Some(k) if k == content || k == scrim))
        .map(|e| (e.key, e.exiting))
        .collect();
    assert!(
        lingering.is_empty(),
        "{label}: expected zero {content:?}/{scrim:?} elements after close, found {lingering:?}"
    );
}

fn assert_instant_close<S: 'static>(
    init: S,
    view: fn(&S, &mut Cx<S>) -> El,
    set_open: fn(&mut S, bool),
    key: &str,
    reduced_motion: bool,
    label: &str,
) {
    let mut rt = Runtime::new(init, view, (320.0, 240.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(reduced_motion);
    rt.frame(0.0);

    rt.update(|s, tx| {
        set_open(s, true);
        tx.animated();
    });
    rt.frame(1.0 / 60.0);

    let content = content_key(key);
    let scrim = scrim_key(key);
    let open_els = rt.elements();
    assert!(
        open_els.iter().any(|e| e.key.as_deref() == Some(content.as_str()) && !e.exiting),
        "{label}: expected live {content:?} while open"
    );
    assert!(
        open_els.iter().any(|e| e.key.as_deref() == Some(scrim.as_str()) && !e.exiting),
        "{label}: expected live {scrim:?} while open"
    );

    rt.update(|s, tx| {
        set_open(s, false);
        tx.animated();
    });
    let animating = rt.frame(1.0 / 60.0);
    assert_no_overlay_nodes(&rt, key, label);
    assert!(!animating, "{label}: closing with Transition::none must not keep animating");
}

#[test]
fn popover_transition_none_propagates_to_scrim_and_leaves_no_ghost() {
    struct State {
        open: bool,
        modal: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut layer = Vec::new();
        let trigger = Popover::new("pop")
            .open(s.open)
            .modal(s.modal)
            .placement(Placement::BottomStart)
            .trigger(row().size(40.0, 20.0))
            .content(col().size(120.0, 40.0))
            .on_close(|st: &mut State| st.open = false)
            .transition(Transition::none())
            .build(&mut layer);
        root(col().w_full().h_full().child(trigger), layer)
    }

    for modal in [true, false] {
        for reduced_motion in [false, true] {
            let label = format!("popover modal={modal} reduced_motion={reduced_motion}");
            assert_instant_close(
                State { open: false, modal },
                view,
                |s, open| s.open = open,
                "pop",
                reduced_motion,
                &label,
            );
        }
    }
}

#[test]
fn select_combobox_and_erased_combobox_transition_none_leave_no_scrim_ghost() {
    struct SelectSt {
        open: bool,
    }
    fn select_view(s: &SelectSt, _: &mut Cx<SelectSt>) -> El {
        let opts = [SelectOption::new("a", "Alpha")];
        let mut layer = Vec::new();
        let trigger = Select::new("sel")
            .options(&opts)
            .open(s.open)
            .trigger(row().size(40.0, 20.0))
            .surface(col().size(120.0, 40.0))
            .render_option(|o| row().size(100.0, 20.0).child(text(o.label).a11y_hidden()))
            .on_close(|st: &mut SelectSt| st.open = false)
            .transition(Transition::none())
            .build(&mut layer);
        root(col().w_full().h_full().child(trigger), layer)
    }

    struct ComboSt {
        combo: ComboboxState,
        erased: bool,
    }
    fn combo_view(s: &ComboSt, _: &mut Cx<ComboSt>) -> El {
        let opts = [ComboboxOption::new("a", "Alpha")];
        let mut layer = Vec::new();
        let trigger = if s.erased {
            let lens: Lens<ComboboxState> =
                Rc::new(pin_lens(|st| &mut st.downcast::<ComboSt>().combo));
            ErasedCombobox::new("cb", &s.combo, &opts, lens)
                .trigger(row().size(40.0, 20.0))
                .surface(col().size(120.0, 60.0))
                .transition(Transition::none())
                .build(&mut layer)
        } else {
            Combobox::new("cb", &s.combo, &opts, |st: &mut ComboSt| &mut st.combo)
                .trigger(row().size(40.0, 20.0))
                .surface(col().size(120.0, 60.0))
                .transition(Transition::none())
                .build(&mut layer)
        };
        root(col().w_full().h_full().child(trigger), layer)
    }

    for reduced_motion in [false, true] {
        assert_instant_close(
            SelectSt { open: false },
            select_view,
            |s, open| s.open = open,
            "sel",
            reduced_motion,
            &format!("select reduced_motion={reduced_motion}"),
        );
        for erased in [false, true] {
            assert_instant_close(
                ComboSt { combo: ComboboxState::default(), erased },
                combo_view,
                |s, open| {
                    if open {
                        s.combo.step(ComboboxEvent::Toggle { current: None });
                    } else {
                        s.combo.close();
                    }
                },
                "cb",
                reduced_motion,
                &format!("combobox erased={erased} reduced_motion={reduced_motion}"),
            );
        }
    }
}

#[test]
fn spatial_popover_transition_keeps_scrim_full_window_and_dismiss_transition_overrides() {
    struct SpatialState {
        open: bool,
    }
    fn spatial_view(s: &SpatialState, _: &mut Cx<SpatialState>) -> El {
        let mut layer = Vec::new();
        let trigger = Popover::new("pop")
            .open(s.open)
            .placement(Placement::BottomStart)
            .trigger(row().size(40.0, 20.0))
            .content(col().size(120.0, 40.0))
            .on_close(|st: &mut SpatialState| st.open = false)
            .transition(Transition::offset(0.0, -12.0))
            .build(&mut layer);
        root(col().w_full().h_full().child(trigger), layer)
    }

    let mut rt = Runtime::new(SpatialState { open: false }, spatial_view, (320.0, 240.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    rt.update(|s, tx| {
        s.open = true;
        tx.animated();
    });
    rt.frame(1.0 / 60.0);

    let (scrim_rect, scrim_opacity) = rt.presented("pop-scrim").expect("scrim presented");
    assert_eq!(scrim_rect, [0.0, 0.0, 320.0, 240.0], "spatial popover transition must not offset scrim");
    assert!(scrim_opacity < 1.0, "scrim fades in with popover springs, got {scrim_opacity}");
    let (content_rect, _) = rt.presented("pop-content").expect("content presented");
    let content_target = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("pop-content") && !e.exiting)
        .expect("live content")
        .target;
    assert!(content_rect[1] < content_target[1], "content keeps spatial offset: {content_rect:?} vs {content_target:?}");

    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
    rt.update(|s, tx| {
        s.open = false;
        tx.animated();
    });
    rt.frame(1.0 / 60.0);
    let (exit_scrim_rect, _) = rt.presented("pop-scrim").expect("exiting scrim presented");
    assert_eq!(exit_scrim_rect, [0.0, 0.0, 320.0, 240.0], "exiting scrim stays full-window");

    struct OverrideState {
        open: bool,
    }
    fn override_view(s: &OverrideState, _: &mut Cx<OverrideState>) -> El {
        let mut layer = Vec::new();
        let dismiss = Dismiss::modal("pop-scrim", |st: &mut OverrideState| st.open = false)
            .transition(Transition::none());
        let trigger = Popover::new("pop")
            .open(s.open)
            .trigger(row().size(40.0, 20.0))
            .content(col().size(120.0, 40.0))
            .dismiss(dismiss)
            .transition(Transition::opacity())
            .build(&mut layer);
        root(col().w_full().h_full().child(trigger), layer)
    }

    let mut ov = Runtime::new(OverrideState { open: false }, override_view, (320.0, 240.0), Env::new(true, 1.0));
    ov.set_system_reduced_motion(false);
    ov.frame(0.0);
    ov.update(|s, tx| {
        s.open = true;
        tx.animated();
    });
    ov.frame(1.0 / 60.0);

    let (_, ov_scrim_opacity) = ov.presented("pop-scrim").expect("override scrim presented");
    let (_, ov_content_opacity) = ov.presented("pop-content").expect("override content presented");
    assert!((ov_scrim_opacity - 1.0).abs() < 1e-3, "explicit Dismiss::transition(none) opens opaque: {ov_scrim_opacity}");
    assert!(ov_content_opacity < 1.0, "Popover::transition(opacity) still fades content: {ov_content_opacity}");

    for _ in 0..30 {
        ov.frame(1.0 / 60.0);
    }
    ov.update(|s, tx| {
        s.open = false;
        tx.animated();
    });
    let ov_animating = ov.frame(1.0 / 60.0);
    assert!(
        ov.elements().iter().all(|e| e.key.as_deref() != Some("pop-scrim")),
        "explicit Dismiss::transition(none) must override Popover::transition(opacity) on close"
    );
    assert!(
        ov.elements().iter().any(|e| e.key.as_deref() == Some("pop-content") && e.exiting),
        "content must still play Popover::transition(opacity) exit"
    );
    assert!(ov_animating, "exiting content should keep runtime animating");
}

#[test]
fn escape_dismiss_helpers_chain_caller_on_escape() {
    use rune::{Key, KeyEvent, Mods, TxHandler};

    use super::{escape_dismiss, escape_dismiss_handler, escape_dismiss_tx};

    struct App {
        mode: u8,
        log: Vec<&'static str>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let surface = col()
            .key("surf")
            .size(120.0, 60.0)
            .on_escape(|a: &mut App, _| a.log.push("caller"));
        let wrapped = match s.mode {
            0 => escape_dismiss(surface, |a: &mut App| a.log.push("dismiss")),
            1 => escape_dismiss_tx(surface, |a: &mut App, _| a.log.push("dismiss")),
            2 => escape_dismiss_handler(
                surface,
                TxHandler::new(|a: &mut App, _| a.log.push("dismiss")),
            ),
            3 => Dismiss::non_modal_handler(
                "scrim",
                TxHandler::new(|a: &mut App, _| a.log.push("dismiss")),
            )
            .mount(surface, &mut layer),
            _ => Dismiss::escape_only_handler(TxHandler::new(|a: &mut App, _| {
                a.log.push("dismiss");
            }))
            .mount(surface, &mut layer),
        };
        layer.push(wrapped);
        root(col().w_full().h_full(), layer)
    }

    for mode in 0..5u8 {
        let mut rt =
            Runtime::new(App { mode, log: Vec::new() }, view, (200.0, 120.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.log, ["caller", "dismiss"], "mode={mode}");
    }
}

#[test]
fn dismiss_implements_clone_and_debug_across_all_modes() {
    let cases = [
        ("Modal", Dismiss::modal("m-scrim", |_: &mut ()| {})),
        ("NonModal", Dismiss::non_modal("n-scrim", |_: &mut ()| {})),
        ("OutsideOnly", Dismiss::outside_only("o-scrim", |_: &mut ()| {})),
        ("EscapeOnly", Dismiss::escape_only_tx(|_: &mut (), _| {})),
    ];
    for (name, dismiss) in cases {
        let cloned = dismiss.clone();
        let dbg = format!("{cloned:?}");
        assert!(dbg.contains("Dismiss") && dbg.contains(name), "debug={dbg}");
        let mut layer_a = Vec::new();
        let mut layer_b = Vec::new();
        let _ = dismiss.mount(col().key("a"), &mut layer_a);
        let _ = cloned.mount(col().key("b"), &mut layer_b);
        assert_eq!(layer_a.len(), layer_b.len());
    }
}
