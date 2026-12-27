//! Headless runtime and memo tests for [`Cx::input_source`], [`Runtime::set_input_source`],
//! and [`App::on_input_source_change`].

use std::cell::Cell;
use std::rc::Rc;

use crate::{
    App, AppSpec, Cx, El, Env, InputConversionMode, InputSource, Runtime, col, el, memo, region,
    text,
};

#[test]
fn input_source_defaults_to_unknown_and_unread_views_stay_clean() {
    struct State {
        views: Cell<u32>,
    }

    fn view(s: &State, _cx: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        el().size(40.0, 20.0)
    }

    let mut rt = Runtime::new(
        State { views: Cell::new(0) },
        view,
        (120.0, 80.0),
        Env::default(),
    );
    assert_eq!(rt.input_source(), InputSource::UNKNOWN);
    assert!(!rt.core().wants_input_source_watch());
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);
    assert!(!rt.core().wants_input_source_watch());

    // Identical and empty-string-sanitized values are no-ops.
    assert!(!rt.set_input_source(InputSource::UNKNOWN));
    let mut dirty_empty = InputSource::new();
    dirty_empty.source_id = Some(String::new());
    dirty_empty.language = Some(String::new());
    assert!(!rt.set_input_source(dirty_empty));
    assert!(!rt.needs_commit());

    // Real transition updates Runtime::input_source() without dirtying a view that never read it.
    let pinyin = InputSource::new()
        .with_source_id("com.apple.inputmethod.SCIM.ITABC")
        .with_language("zh-Hans")
        .with_ascii_capable(false)
        .with_uses_ime(true)
        .with_conversion_mode(InputConversionMode::Native);
    assert!(rt.set_input_source(pinyin.clone()));
    assert_eq!(rt.input_source(), pinyin);
    assert!(!rt.needs_commit());
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.views.get(),
        1,
        "view that never read cx.input_source() must not rebuild"
    );
}

#[test]
fn cx_input_source_tracks_reads_in_views_memos_and_regions() {
    struct State {
        memo_builds: Rc<Cell<u32>>,
        static_memo_builds: Rc<Cell<u32>>,
        region_builds: Rc<Cell<u32>>,
    }

    fn count_real_build(counter: &Cell<u32>) {
        if !crate::memo::is_verifying() {
            counter.set(counter.get() + 1);
        }
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        let memo_builds = Rc::clone(&s.memo_builds);
        let static_memo_builds = Rc::clone(&s.static_memo_builds);
        let region_builds = Rc::clone(&s.region_builds);
        let m_src = memo("src-memo", 0u32, || {
            count_real_build(&memo_builds);
            let src = cx.input_source();
            text(if src.uses_ime { "ime" } else { "plain" })
        });
        let m_static = memo("src-static", 0u32, || {
            count_real_build(&static_memo_builds);
            text("static")
        });
        let r_src = region("src-region", || {
            count_real_build(&region_builds);
            let src = cx.input_source();
            let key = match src.conversion_mode {
                InputConversionMode::Native => "native",
                InputConversionMode::Alphanumeric => "ascii",
                _ => "unknown",
            };
            col().child(el().key(key).size(20.0, 20.0))
        });
        col().size(200.0, 100.0).child(m_src).child(m_static).child(r_src)
    }

    let memo_builds = Rc::new(Cell::new(0));
    let static_memo_builds = Rc::new(Cell::new(0));
    let region_builds = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        State {
            memo_builds: Rc::clone(&memo_builds),
            static_memo_builds: Rc::clone(&static_memo_builds),
            region_builds: Rc::clone(&region_builds),
        },
        view,
        (200.0, 100.0),
        Env::default(),
    );
    rt.frame(0.0);
    assert!(rt.core().wants_input_source_watch());
    assert_eq!((memo_builds.get(), static_memo_builds.get(), region_builds.get()), (1, 1, 1));
    assert!(rt.find("unknown").is_some());

    let abc = InputSource::new()
        .with_source_id("com.apple.keylayout.ABC")
        .with_language("en")
        .with_ascii_capable(true)
        .with_conversion_mode(InputConversionMode::Alphanumeric);
    assert!(rt.set_input_source(abc));
    assert!(rt.needs_commit());
    rt.frame(1.0 / 60.0);
    assert_eq!(memo_builds.get(), 2);
    assert_eq!(static_memo_builds.get(), 1, "unrelated memo must stay cached");
    assert_eq!(region_builds.get(), 2);
    assert!(rt.find("ascii").is_some());

    let kana = InputSource::new()
        .with_source_id("com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese")
        .with_language("ja")
        .with_ascii_capable(false)
        .with_uses_ime(true)
        .with_conversion_mode(InputConversionMode::Native);
    assert!(rt.set_input_source(kana));
    rt.frame(2.0 / 60.0);
    assert_eq!(memo_builds.get(), 3);
    assert_eq!(static_memo_builds.get(), 1);
    assert_eq!(region_builds.get(), 3);
    assert!(rt.find("native").is_some());
}

#[test]
fn on_input_source_change_fires_only_on_real_transitions_and_dedupes_watch_gen() {
    #[derive(Default)]
    struct State {
        events: Vec<InputSource>,
    }

    fn view(_: &State, _cx: &mut Cx<State>) -> El {
        el().size(40.0, 20.0)
    }

    let spec = AppSpec::new("InputSourceHook", (200.0, 120.0), State::default, view);
    let mut rt = App::new(spec)
        .on_input_source_change(|s, source, tx| {
            s.events.push(source);
            tx.instant();
        })
        .headless_runtime((200.0, 120.0), Env::default());

    assert!(rt.core().wants_input_source_watch());
    rt.frame(0.0);
    assert!(rt.state.events.is_empty());

    assert!(!rt.set_input_source(InputSource::UNKNOWN));
    assert!(rt.state.events.is_empty());

    let us = InputSource::new()
        .with_source_id("0x04090409")
        .with_language("en-US");
    assert!(rt.set_input_source(us.clone()));
    assert!(!rt.set_input_source(us.clone()));
    assert_eq!(rt.state.events, [us.clone()]);

    let zh = InputSource::new()
        .with_source_id("0x08040804")
        .with_language("zh-CN")
        .with_uses_ime(true)
        .with_conversion_mode(InputConversionMode::Native);
    assert!(rt.with_scoped_driver(|core, app| core.apply_input_source_watch_snapshot(app, &zh, 1)));
    assert!(!rt.with_scoped_driver(|core, app| core.apply_input_source_watch_snapshot(app, &zh, 1)));
    // Stale generation is ignored even with a different payload.
    assert!(!rt.with_scoped_driver(|core, app| core.apply_input_source_watch_snapshot(app, &us, 1)));
    // Newer generation with identical payload does not re-fire.
    assert!(!rt.with_scoped_driver(|core, app| core.apply_input_source_watch_snapshot(app, &zh, 2)));
    assert_eq!(rt.state.events, [us, zh]);
}
