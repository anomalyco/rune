//! Headless shared-window tests for [`Tx::focus_window`], [`Runtime::window_focused`],
//! [`Runtime::focused_window_key`], and [`WindowHandle::focus`].

use std::collections::HashMap;

use crate::runtime::Env;
use crate::{App, AppSpec, Cx, El, Runtime, SharedWindowSpec, Tx, el};

#[derive(Default)]
struct FocusState {
    focus_log: Vec<(Option<String>, bool)>,
    el_focus_log: Vec<(String, bool)>,
    press_count: usize,
    pending_target: String,
    secondary_target: Option<String>,
    close_after_focus: bool,
    on_close_target: Option<String>,
    chain_on_focus: Option<String>,
    ping_pong: bool,
    live_only_focus: bool,
    active_scope: Option<String>,
    scope_log: Vec<(String, &'static str)>,
    scope_nested: bool,
    window_focus_events: HashMap<String, Vec<bool>>,
}

fn new_app(state: FocusState) -> App<FocusState> {
    App::new(AppSpec::new("Main", (200.0, 120.0), FocusState::default, main_view)).init(move || state)
}

fn build_app(state: FocusState) -> App<FocusState> {
    new_app(state).on_focus(|s, focused, tx| {
        s.focus_log.push((tx.window_key().map(str::to_owned), focused));
        if focused {
            if let Some(next) = s.chain_on_focus.take() {
                tx.focus_window(next);
            } else if s.ping_pong {
                tx.focus_window("popout");
            }
        }
    })
}

fn main_view(s: &FocusState, cx: &mut Cx<FocusState>) -> El {
    let key = cx.window_key().unwrap_or("none").to_owned();
    let el_key = key.clone();
    el().key(format!("root-{key}"))
        .size(200.0, 120.0)
        .on_window_focus(move |st: &mut FocusState, focused, _| st.el_focus_log.push((el_key.clone(), focused)))
        .child(
            el().key(format!("focus-btn-{key}"))
                .size(80.0, 40.0)
                .on_press(|st: &mut FocusState, tx: &mut Tx| {
                    st.press_count += 1;
                    if st.live_only_focus {
                        tx.live_only();
                    }
                    tx.focus_window(st.pending_target.clone());
                    if let Some(second) = st.secondary_target.clone() {
                        tx.focus_window(second);
                    }
                    if st.close_after_focus {
                        tx.close_window();
                    }
                }),
        )
        .child(el().key(format!("count-{}", s.press_count)).size(10.0, 10.0))
}

fn sibling_view(_: &FocusState, _: &mut Cx<FocusState>) -> El {
    el().key("sib").size(40.0, 20.0)
}

fn popout_spec(key: &str) -> SharedWindowSpec<FocusState> {
    SharedWindowSpec::new(key, key, (180.0, 100.0), main_view)
        .on_focus(|s, focused, tx| {
            s.focus_log.push((tx.window_key().map(str::to_owned), focused));
            if focused && s.ping_pong {
                tx.focus_window("main");
            }
        })
        .on_close(|s, tx| {
            if let Some(target) = s.on_close_target.take() {
                tx.focus_window(target);
            }
        })
}

fn click_key(rt: &mut Runtime<FocusState>, key: &str) {
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing element {key:?}"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

#[test]
fn popout_tx_focus_window_moves_focus_back_to_main_and_fires_hooks() {
    let mut app = build_app(FocusState { pending_target: "main".into(), ..Default::default() });
    app.shared_window(popout_spec("popout"));
    let mut rt = app.headless_runtime((200.0, 120.0), Env::default());

    assert!(!rt.window_focused());
    assert_eq!(rt.focused_window_key(), None);

    rt.frame(0.0);
    rt.window_focus(true);
    assert!(rt.window_focused());
    assert_eq!(rt.focused_window_key(), Some("main"));

    // Focusing pop-out automatically blurs main.
    rt.with_window("popout", |w| {
        w.frame(0.0);
        w.window_focus(true);
    })
    .expect("popout open");
    assert!(!rt.window_focused());
    assert_eq!(rt.focused_window_key(), Some("popout"));
    assert_eq!(rt.with_window("popout", |w| w.window_focused()), Some(true));

    rt.state.focus_log.clear();
    rt.state.el_focus_log.clear();

    // Pop-out button handler calls `tx.focus_window("main")`.
    rt.with_window("popout", |w| click_key(w, "focus-btn-popout")).expect("popout open");

    assert!(rt.window_focused(), "main must gain focus");
    assert_eq!(rt.focused_window_key(), Some("main"));
    assert_eq!(rt.with_window("popout", |w| w.window_focused()), Some(false), "popout must lose focus");
    assert_eq!(
        rt.state.focus_log,
        vec![(Some("popout".into()), false), (Some("main".into()), true)],
        "old window blurs before target gains focus",
    );

    // Queued `El::on_window_focus` actions run on each window's next frame.
    rt.frame(0.0);
    rt.with_window("popout", |w| w.frame(0.0));
    assert!(rt.state.el_focus_log.contains(&("main".into(), true)));
    assert!(rt.state.el_focus_log.contains(&("popout".into(), false)));
}

#[test]
fn tx_focus_window_switches_between_popouts_and_handles_self() {
    let mut app = build_app(FocusState::default());
    app.shared_window(popout_spec("panel-a"));
    app.shared_window(popout_spec("panel-b"));
    let mut rt = app.headless_runtime((200.0, 120.0), Env::default());
    rt.window_focus(true);
    rt.state.focus_log.clear();

    // main -> panel-a
    rt.update(|_, tx| tx.focus_window("panel-a"));
    assert_eq!(rt.focused_window_key(), Some("panel-a"));
    assert!(!rt.window_focused());
    assert_eq!(rt.with_window("panel-a", |w| w.window_focused()), Some(true));
    assert_eq!(rt.with_window("panel-b", |w| w.window_focused()), Some(false));
    assert_eq!(rt.state.focus_log, vec![(Some("main".into()), false), (Some("panel-a".into()), true)]);

    // panel-a focuses self while already focused -> clean no-op, no duplicate callback.
    rt.state.focus_log.clear();
    rt.with_window("panel-a", |w| w.update(|_, tx| tx.focus_window("panel-a")));
    assert_eq!(rt.focused_window_key(), Some("panel-a"));
    assert!(rt.state.focus_log.is_empty());

    // panel-a -> panel-b
    rt.with_window("panel-a", |w| w.update(|_, tx| tx.focus_window("panel-b")));
    assert_eq!(rt.focused_window_key(), Some("panel-b"));
    assert_eq!(rt.with_window("panel-a", |w| w.window_focused()), Some(false));
    assert_eq!(rt.with_window("panel-b", |w| w.window_focused()), Some(true));
    assert_eq!(rt.state.focus_log, vec![(Some("panel-a".into()), false), (Some("panel-b".into()), true)]);

    // Unfocused panel-a focuses self -> blurs panel-b and focuses panel-a.
    rt.state.focus_log.clear();
    rt.with_window("panel-a", |w| w.update(|_, tx| tx.focus_window("panel-a")));
    assert_eq!(rt.focused_window_key(), Some("panel-a"));
    assert_eq!(rt.state.focus_log, vec![(Some("panel-b".into()), false), (Some("panel-a".into()), true)]);
}

#[test]
fn tx_focus_window_ignores_unknown_empty_hidden_and_closed_targets() {
    let mut app = build_app(FocusState::default());
    let hidden_handle = app.shared_window(popout_spec("hidden").options({ let mut __o: crate::WindowOptions = Default::default(); __o.visible = false; __o }));
    let kept_handle = app.shared_window(popout_spec("kept").keep_running());
    app.shared_window(popout_spec("ephemeral"));
    let mut rt = app.headless_runtime((200.0, 120.0), Env::default());
    rt.window_focus(true);
    rt.state.focus_log.clear();

    // Unknown, empty, and initially-hidden keys are no-ops.
    rt.update(|_, tx| tx.focus_window("does-not-exist"));
    rt.update(|_, tx| tx.focus_window(""));
    rt.update(|_, tx| tx.focus_window("hidden"));
    assert_eq!(rt.focused_window_key(), Some("main"));
    assert!(rt.window_focused());
    assert!(rt.state.focus_log.is_empty());

    // Hidden keep_running window ignores focus until reopened.
    assert!(rt.request_close_window("kept"));
    rt.update(|_, tx| tx.focus_window("kept"));
    assert_eq!(rt.focused_window_key(), Some("main"));
    assert!(rt.state.focus_log.is_empty());

    // Closed ephemeral window ignores focus.
    assert!(rt.request_close_window("ephemeral"));
    rt.update(|_, tx| tx.focus_window("ephemeral"));
    assert_eq!(rt.focused_window_key(), Some("main"));
    assert!(rt.state.focus_log.is_empty());

    // Showing the hidden window makes it focusable (and WindowHandle::focus works while shown).
    hidden_handle.focus();
    rt.frame(0.0);
    assert_eq!(rt.focused_window_key(), Some("main"), "WindowHandle::focus ignores hidden windows");

    hidden_handle.show();
    rt.frame(0.0);
    hidden_handle.focus();
    rt.frame(0.0);
    assert_eq!(rt.focused_window_key(), Some("hidden"));

    // Hiding the focused window clears focus cleanly.
    hidden_handle.hide();
    rt.frame(0.0);
    assert_eq!(rt.focused_window_key(), None);

    // Reopening kept and closing main: focusing closed "main" is a safe no-op.
    kept_handle.open();
    rt.frame(0.0);
    rt.with_window("kept", |w| w.window_focus(true));
    assert_eq!(rt.focused_window_key(), Some("kept"));
    assert_eq!(rt.request_close(), crate::CloseResponse::Close);
    rt.state.focus_log.clear();
    rt.with_window("kept", |w| w.update(|_, tx| tx.focus_window("main")));
    assert_eq!(rt.focused_window_key(), Some("kept"));
    assert!(rt.state.focus_log.is_empty());
}

#[test]
fn multiple_requests_honor_last_call_and_survive_close_and_same_turn_open() {
    let mut app = build_app(FocusState {
        pending_target: "panel-a".into(),
        secondary_target: Some("panel-b".into()),
        ..Default::default()
    });
    app.shared_window(popout_spec("panel-a"));
    app.shared_window(popout_spec("panel-b"));
    let mut rt = app.headless_runtime((200.0, 120.0), Env::default());
    rt.frame(0.0);
    rt.window_focus(true);

    // Two calls in one handler: last request ("panel-b") wins.
    click_key(&mut rt, "focus-btn-main");
    assert_eq!(rt.focused_window_key(), Some("panel-b"));

    // Valid call followed by unknown key: last request ("missing") wins as a no-op.
    rt.update(|_, tx| {
        tx.focus_window("main");
        tx.focus_window("missing");
    });
    assert_eq!(rt.focused_window_key(), Some("panel-b"));

    // Merged Tx values preserve later call.
    let mut first = Tx::default();
    first.focus_window("panel-a");
    let mut second = Tx::default();
    second.focus_window("main");
    crate::runtime::action::merge(&mut first, second);
    assert_eq!(
        first.take_cold(|c| &mut c.focus_window).map(|(_, k)| k),
        Some("main".into()),
    );

    // Pop-out calls `tx.focus_window("main"); tx.close_window();` -> main is focused after close.
    rt.state.pending_target = "main".into();
    rt.state.secondary_target = None;
    rt.state.close_after_focus = true;
    rt.with_window("panel-b", |w| {
        w.frame(0.0);
        click_key(w, "focus-btn-panel-b");
    });
    assert_eq!(rt.shared_window_keys(), ["panel-a"]);
    assert_eq!(rt.focused_window_key(), Some("main"));
    assert!(rt.window_focused());

    // Closing pop-out whose `on_close` overrides an earlier `tx.focus_window`: later `on_close` wins.
    rt.state.pending_target = "main".into();
    rt.state.on_close_target = Some("fresh".into());
    rt.update(|_, tx| {
        tx.open_shared_window(popout_spec("fresh"));
        tx.focus_window("panel-a");
    });
    assert_eq!(rt.focused_window_key(), Some("panel-a"));
    rt.with_window("panel-a", |w| {
        w.frame(0.0);
        click_key(w, "focus-btn-panel-a");
    });
    assert_eq!(rt.shared_window_keys(), ["fresh"]);
    assert_eq!(rt.focused_window_key(), Some("fresh"));

    // Same-turn `open_shared_window` + `focus_window` for the newly opened window.
    rt.update(|_, tx| {
        tx.open_shared_window(popout_spec("brand-new"));
        tx.focus_window("brand-new");
    });
    assert_eq!(rt.focused_window_key(), Some("brand-new"));
}

#[test]
fn live_only_focus_window_does_not_dirty_unrelated_sibling_view() {
    let mut app = new_app(FocusState { live_only_focus: true, pending_target: "main".into(), ..Default::default() });
    app.shared_window(SharedWindowSpec::new("popout", "Popout", (180.0, 100.0), main_view));
    app.shared_window(SharedWindowSpec::new("sibling", "Sibling", (180.0, 100.0), sibling_view));
    let mut rt = app.headless_runtime((200.0, 120.0), Env::default());
    rt.frame(0.0);
    rt.with_window("popout", |w| {
        w.frame(0.0);
        w.window_focus(true);
    });
    rt.with_window("sibling", |w| {
        w.frame(0.0);
        assert!(!w.needs_commit());
    });

    rt.with_window("popout", |w| {
        w.update(|_, tx| {
            tx.live_only();
            tx.focus_window("main");
        });
    });
    assert_eq!(rt.focused_window_key(), Some("main"));
    assert_eq!(
        rt.with_window("sibling", |w| w.needs_commit()),
        Some(false),
        "live_only focus_window must not bump shared revision",
    );
}

#[test]
fn chained_and_ping_pong_focus_window_in_on_focus_settles_bounded() {
    let mut app = build_app(FocusState { chain_on_focus: Some("panel-b".into()), ..Default::default() });
    app.shared_window(popout_spec("panel-a"));
    app.shared_window(popout_spec("panel-b"));
    let mut rt = app.headless_runtime((200.0, 120.0), Env::default());
    rt.with_window("panel-a", |w| w.window_focus(true));
    rt.with_window("panel-a", |w| w.update(|_, tx| tx.focus_window("main")));
    assert_eq!(rt.focused_window_key(), Some("panel-b"));

    // Ping-pong inside `on_focus` terminates cleanly via `MAX_DRAIN_PASSES`.
    let mut pp = build_app(FocusState { ping_pong: true, ..Default::default() });
    pp.shared_window(popout_spec("popout"));
    let mut rt_pp = pp.headless_runtime((200.0, 120.0), Env::default());
    rt_pp.update(|_, tx| tx.focus_window("main"));
    assert!(rt_pp.focused_window_key().is_some());
    assert!(!rt_pp.state.focus_log.is_empty());
}

#[test]
fn turn_scope_with_key_wraps_blur_and_focus_without_nesting() {
    fn enter(s: &mut FocusState, key: Option<&str>) {
        if s.active_scope.is_some() {
            s.scope_nested = true;
        }
        let k = key.unwrap_or("none").to_owned();
        s.scope_log.push((k.clone(), "enter"));
        s.active_scope = Some(k);
    }
    fn leave(s: &mut FocusState, key: Option<&str>) {
        let k = key.unwrap_or("none").to_owned();
        assert_eq!(s.active_scope.as_deref(), Some(k.as_str()));
        s.active_scope = None;
        s.scope_log.push((k, "leave"));
    }

    let mut app = new_app(FocusState::default())
        .on_focus(|s, focused, tx| {
            let k = tx.window_key().unwrap_or("none").to_owned();
            assert_eq!(s.active_scope.as_deref(), Some(k.as_str()));
            s.window_focus_events.entry(k).or_default().push(focused);
        })
        .turn_scope_with_key(enter, leave);
    app.shared_window(SharedWindowSpec::new("popout", "Popout", (180.0, 100.0), main_view).on_focus(|s, focused, tx| {
        let k = tx.window_key().unwrap_or("none").to_owned();
        assert_eq!(s.active_scope.as_deref(), Some(k.as_str()));
        s.window_focus_events.entry(k).or_default().push(focused);
    }));
    let mut rt = app.headless_runtime((200.0, 120.0), Env::default());
    rt.with_window("popout", |w| w.window_focus(true));
    rt.state.scope_log.clear();

    rt.with_window("popout", |w| w.update(|_, tx| tx.focus_window("main")));
    assert!(!rt.state.scope_nested);
    assert_eq!(rt.state.active_scope, None);
    assert_eq!(rt.state.window_focus_events.get("popout").map(Vec::as_slice), Some(&[true, false][..]));
    assert_eq!(rt.state.window_focus_events.get("main").map(Vec::as_slice), Some(&[true][..]));
}

#[test]
fn standalone_runtime_and_size_invariants_hold() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);
    assert!(Tx::default().cold().is_none());

    let mut rt = Runtime::new((), |_, _| el().size(40.0, 20.0), (80.0, 40.0), Env::default());
    assert!(!rt.window_focused());
    assert_eq!(rt.focused_window_key(), None);
    rt.set_window_key(Some("solo"));
    rt.window_focus(true);
    assert!(rt.window_focused());
    assert_eq!(rt.focused_window_key(), Some("solo"));
    rt.update(|_, tx| tx.focus_window("main"));
    assert_eq!(rt.focused_window_key(), Some("solo"));
}
