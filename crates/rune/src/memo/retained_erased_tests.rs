use std::borrow::Cow;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::{
    Cx, El, Env, IntoMemoKey, Provided, RetainedRegion, Runtime, StateRef, TxHandler, col, row,
    text,
};

fn find_el<'a>(els: &'a [crate::ElementInfo], key: &str) -> Option<&'a crate::ElementInfo> {
    els.iter().find(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

/// Non-generic component helper proving zero `<S: 'static>` threading is required to mount a
/// [`RetainedRegion`] via [`RetainedRegion::view_erased`].
fn erased_island_panel(
    region: &RetainedRegion,
    key: impl IntoMemoKey,
    build: impl Fn(StateRef<'_>, &mut Cx<()>) -> El + 'static,
) -> El {
    region.view_erased(key, build).size(220.0, 32.0)
}

/// Non-generic component helper mounting a [`RetainedRegion`] on a custom container via
/// [`El::retained_erased`].
fn erased_row_host(
    region: &RetainedRegion,
    key: impl IntoMemoKey,
    build: impl Fn(StateRef<'_>, &mut Cx<()>) -> El + 'static,
) -> El {
    row().key(key).size(220.0, 32.0).retained_erased(region, build)
}

#[test]
fn view_erased_splices_without_root_view_and_supports_into_memo_key() {
    struct OtherState;
    struct State {
        label: String,
        region_str: RetainedRegion,
        region_rc: RetainedRegion,
        region_cow: RetainedRegion,
        root_views: Arc<AtomicUsize>,
        region_builds: Arc<AtomicUsize>,
    }

    fn view(s: &State, _cx: &mut Cx<State>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        let builds = Arc::clone(&s.region_builds);
        let a = erased_island_panel(&s.region_str, "island-str", move |st, _| {
            builds.fetch_add(1, Ordering::Relaxed);
            assert!(st.cast::<OtherState>().is_none());
            let state = st.downcast::<State>();
            text(format!("str:{}", state.label)).key("str-txt").size(220.0, 32.0)
        });
        let rc_key: Rc<str> = Rc::from("island-rc");
        let b = erased_island_panel(&s.region_rc, &rc_key, |st, _| {
            let state = st.cast::<State>().expect("active state must match");
            text(format!("rc:{}", state.label)).key("rc-txt").size(220.0, 32.0)
        });
        let cow_key: Cow<'static, str> = Cow::Borrowed("island-cow");
        let c = erased_island_panel(&s.region_cow, cow_key, |st, _| {
            let state = st.downcast::<State>();
            text(format!("cow:{}", state.label)).key("cow-txt").size(220.0, 32.0)
        });
        col().key("root").size(220.0, 96.0).child(a).child(b).child(c)
    }

    let root_views = Arc::new(AtomicUsize::new(0));
    let region_builds = Arc::new(AtomicUsize::new(0));
    let mut rt = Runtime::new(
        State {
            label: "v1".into(),
            region_str: RetainedRegion::new(),
            region_rc: RetainedRegion::new(),
            region_cow: RetainedRegion::new(),
            root_views: Arc::clone(&root_views),
            region_builds: Arc::clone(&region_builds),
        },
        view,
        (220.0, 96.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    assert_eq!(root_views.load(Ordering::Relaxed), 1);
    assert_eq!(region_builds.load(Ordering::Relaxed), 1);
    assert!(rt.state.region_str.is_mounted());
    assert!(rt.state.region_rc.is_mounted());
    assert!(rt.state.region_cow.is_mounted());
    assert_eq!(
        find_el(&rt.elements(), "str-txt").and_then(|e| e.text.as_deref()),
        Some("str:v1")
    );
    assert_eq!(
        find_el(&rt.elements(), "rc-txt").and_then(|e| e.text.as_deref()),
        Some("rc:v1")
    );
    assert_eq!(
        find_el(&rt.elements(), "cow-txt").and_then(|e| e.text.as_deref()),
        Some("cow:v1")
    );

    // Mutate state and invalidate only `region_str`: root `view()` and sibling regions must stay untouched.
    rt.update_retained(|s, tx| {
        s.label = "v2".into();
        tx.instant();
        s.region_str.invalidate();
    });
    rt.frame(1.0 / 60.0);

    let stats = rt.retained_stats();
    assert_eq!(root_views.load(Ordering::Relaxed), 1, "isolated splice must skip root view()");
    assert_eq!(region_builds.load(Ordering::Relaxed), 2);
    assert_eq!(stats.splices, 1);
    assert_eq!(stats.fallbacks, 0);
    assert_eq!(stats.regions_rebuilt, 1);
    assert_eq!(
        find_el(&rt.elements(), "str-txt").and_then(|e| e.text.as_deref()),
        Some("str:v2")
    );
    assert_eq!(
        find_el(&rt.elements(), "rc-txt").and_then(|e| e.text.as_deref()),
        Some("rc:v1")
    );
}

#[test]
fn retained_erased_preserves_cx_queries_provided_scope_and_erased_tx_handler() {
    #[derive(Clone, Debug, PartialEq, Eq)]
    struct ThemeTag(&'static str);

    struct State {
        count: u32,
        region: RetainedRegion,
        root_views: Arc<AtomicUsize>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        let token = s.region.token();
        let on_press = TxHandler::from_erased(move |state, tx| {
            let st = state.downcast::<State>();
            st.count += 1;
            tx.instant();
            tx.retained_only(token.clone());
        });
        let tag = Provided::new(ThemeTag(if cx.env().system_dark { "dark" } else { "light" }));
        let host = cx.provide(&tag, |_| {
            erased_row_host(&s.region, "erased-host", move |st, rcx| {
                let state = st.downcast::<State>();
                let provided = rcx
                    .provided::<ThemeTag>()
                    .map(|p: Provided<ThemeTag>| p.0)
                    .unwrap_or("missing");
                let a11y = rcx.a11y_active();
                text(format!("{}:{}:{}", provided, a11y, state.count))
                    .key("erased-btn")
                    .size(220.0, 32.0)
                    .on_press(on_press.clone())
            })
        });
        col().key("root").size(220.0, 32.0).child(host)
    }

    let root_views = Arc::new(AtomicUsize::new(0));
    let mut rt = Runtime::new(
        State { count: 0, region: RetainedRegion::new(), root_views: Arc::clone(&root_views) },
        view,
        (220.0, 32.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let label = |rt: &Runtime<State>| {
        find_el(&rt.elements(), "erased-btn")
            .and_then(|e| e.text.as_deref())
            .map(str::to_owned)
    };
    assert_eq!(root_views.load(Ordering::Relaxed), 1);
    assert_eq!(label(&rt).as_deref(), Some("dark:false:0"));

    let click_btn = |rt: &mut Runtime<State>| {
        let (x, y) = rt.find("erased-btn").expect("erased-btn must be laid out");
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
    };

    // Pressing the erased `TxHandler` inside the island calls `tx.retained_only(token)` and
    // splices without calling root `view()`, preserving both `Provided` and `Cx<()>` reads.
    click_btn(&mut rt);
    rt.frame(1.0 / 60.0);
    assert_eq!(root_views.load(Ordering::Relaxed), 1);
    assert_eq!(rt.retained_stats().splices, 1);
    assert_eq!(rt.retained_stats().fallbacks, 0);
    assert_eq!(label(&rt).as_deref(), Some("dark:false:1"));

    // Activating a11y invalidates through `Cx<()>::a11y_active()` tracking and rebuilds.
    rt.core_mut().a11y_activate("Window");
    rt.frame(1.0 / 60.0);
    assert_eq!(root_views.load(Ordering::Relaxed), 2);
    assert_eq!(label(&rt).as_deref(), Some("dark:true:1"));

    // Subsequent click splices cleanly again with `a11y == true`.
    click_btn(&mut rt);
    rt.frame(1.0 / 60.0);
    assert_eq!(root_views.load(Ordering::Relaxed), 2);
    assert_eq!(rt.retained_stats().splices, 2);
    assert_eq!(rt.retained_stats().fallbacks, 0);
    assert_eq!(label(&rt).as_deref(), Some("dark:true:2"));

    // Switching dark -> light triggers full rebuild and updates the captured `Provided<ThemeTag>`.
    rt.set_system_dark(false);
    rt.frame(1.0 / 60.0);
    assert_eq!(root_views.load(Ordering::Relaxed), 3);
    assert_eq!(label(&rt).as_deref(), Some("light:true:2"));
}

#[test]
fn view_erased_tracks_caller_location_for_key_diagnostics() {
    let region = RetainedRegion::new();
    let el = region.view_erased("tracked-key", |_, _| crate::el());
    #[cfg(debug_assertions)]
    assert!(
        el.key_location().contains("retained_erased_tests.rs"),
        "expected caller file in key_location, got {}",
        el.key_location()
    );
    assert_eq!(el.key_ref(), Some("tracked-key"));
}
