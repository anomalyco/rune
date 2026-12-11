use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::{Cx, El, Env, Runtime, col, memo, text};

#[derive(Default)]
struct Capture {
    runs: Cell<usize>,
    memo_builds: Cell<usize>,
    languages: RefCell<Vec<String>>,
    locale: RefCell<Option<String>>,
    retyped_locale: RefCell<Option<String>>,
}

fn capture_view(s: &Rc<Capture>, cx: &mut Cx<Rc<Capture>>) -> El {
    s.runs.set(s.runs.get() + 1);
    *s.languages.borrow_mut() = cx.system_languages().to_vec();
    *s.locale.borrow_mut() = cx.locale().map(str::to_owned);
    let sub: Cx<()> = cx.retype();
    *s.retyped_locale.borrow_mut() = sub.locale().map(str::to_owned);
    let label = memo("lang-label", 1u32, || {
        s.memo_builds.set(s.memo_builds.get() + 1);
        text(cx.locale().unwrap_or("none").to_owned())
    });
    col().size(200.0, 80.0).child(label)
}

#[test]
fn set_languages_updates_cx_accessors_retype_and_memos_without_dirtying_identical_sets() {
    let cap = Rc::new(Capture::default());
    let mut rt = Runtime::new(cap.clone(), capture_view, (200.0, 80.0), Env::default());
    rt.set_languages(["  ar-EG ", "", "en-US", "ar-EG", "   "]);
    rt.frame(0.0);

    assert_eq!(*cap.languages.borrow(), vec!["ar-EG", "en-US"]);
    assert_eq!(cap.locale.borrow().as_deref(), Some("ar-EG"));
    assert_eq!(cap.retyped_locale.borrow().as_deref(), Some("ar-EG"));
    assert_eq!(cap.runs.get(), 1);
    assert_eq!(cap.memo_builds.get(), 1);

    // Re-applying the same normalized language list must not dirty an idle runtime.
    rt.set_languages(["ar-EG", "en-US"]);
    assert!(!rt.needs_commit(), "identical set_languages must not dirty an idle runtime");
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(cap.runs.get(), 1);
    assert_eq!(cap.memo_builds.get(), 1);

    // Switching languages dirties the view and rebuilds memos.
    rt.set_languages(["he-IL", "en-GB"]);
    assert!(rt.needs_commit(), "changed set_languages must schedule a commit");
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(*cap.languages.borrow(), vec!["he-IL", "en-GB"]);
    assert_eq!(cap.locale.borrow().as_deref(), Some("he-IL"));
    assert_eq!(cap.runs.get(), 2);
    assert_eq!(cap.memo_builds.get(), 2);

    // Setting an empty (or whitespace-only) list yields empty slice and None locale.
    rt.set_languages(["", "  "]);
    assert!(rt.needs_commit());
    assert!(!rt.frame(1.0 / 60.0));
    assert!(cap.languages.borrow().is_empty());
    assert_eq!(*cap.locale.borrow(), None);
    assert_eq!(cap.runs.get(), 3);
    assert_eq!(cap.memo_builds.get(), 3);

    // Repeating an empty list keeps the runtime idle.
    rt.set_languages(std::iter::empty::<&str>());
    assert!(!rt.needs_commit());
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(cap.runs.get(), 3);
}

#[test]
fn unset_languages_lazily_reads_platform_languages_and_unused_views_stay_idle() {
    let seen_runs = Rc::new(Cell::new(0usize));
    let mut unused = Runtime::new(
        seen_runs.clone(),
        |runs: &Rc<Cell<usize>>, _: &mut Cx<Rc<Cell<usize>>>| {
            runs.set(runs.get() + 1);
            col().size(120.0, 40.0).child(text("plain"))
        },
        (120.0, 40.0),
        Env::default(),
    );
    unused.frame(0.0);
    assert_eq!(seen_runs.get(), 1);
    assert!(!unused.frame(1.0 / 60.0), "view that ignores locale stays idle");
    assert_eq!(seen_runs.get(), 1);

    let cap = Rc::new(Capture::default());
    let mut rt = Runtime::new(cap.clone(), capture_view, (200.0, 80.0), Env::default());
    rt.frame(0.0);
    assert_eq!(cap.locale.borrow().as_deref(), cap.languages.borrow().first().map(String::as_str));
    for tag in cap.languages.borrow().iter() {
        assert!(!tag.is_empty());
        assert_eq!(tag.trim(), tag);
    }
}

#[test]
fn os_language_sync_updates_view_skips_identical_sets_and_respects_explicit_override() {
    let cap = Rc::new(Capture::default());
    let mut rt = Runtime::new(cap.clone(), capture_view, (200.0, 80.0), Env::default());
    rt.frame(0.0);
    let initial = cap.languages.borrow().clone();
    assert_eq!(cap.runs.get(), 1);
    assert_eq!(cap.memo_builds.get(), 1);

    // Re-syncing the same OS language list must not dirty an idle runtime or rebuild memos.
    assert!(!rt.core_mut().sync_os_languages_with(|| initial.clone()));
    assert!(!rt.needs_commit());
    assert_eq!(cap.runs.get(), 1);
    assert_eq!(cap.memo_builds.get(), 1);

    // A live OS language change updates Cx::system_languages / Cx::locale and rebuilds memos.
    assert!(rt.core_mut().sync_os_languages_with(|| vec!["  zh-CN ".into(), "en-US".into()]));
    assert!(rt.needs_commit());
    rt.frame(1.0 / 60.0);
    assert_eq!(*cap.languages.borrow(), vec!["zh-CN", "en-US"]);
    assert_eq!(cap.locale.borrow().as_deref(), Some("zh-CN"));
    assert_eq!(cap.runs.get(), 2);
    assert_eq!(cap.memo_builds.get(), 2);

    // Explicit Runtime::set_languages override is preserved across subsequent OS broadcasts.
    rt.set_languages(["it-IT", "en-GB"]);
    rt.frame(2.0 / 60.0);
    assert_eq!(*cap.languages.borrow(), vec!["it-IT", "en-GB"]);
    let runs_before = cap.runs.get();
    assert!(!rt.core_mut().sync_os_languages_with(|| vec!["fr-FR".into()]));
    assert!(!rt.needs_commit());
    assert_eq!(cap.runs.get(), runs_before);
    assert_eq!(*cap.languages.borrow(), vec!["it-IT", "en-GB"]);
}

#[test]
fn system_hour_cycle_updates_cx_retype_memos_and_respects_explicit_override() {
    use crate::HourCycle;

    #[derive(Default)]
    struct HcCapture {
        runs: Cell<usize>,
        memo_builds: Cell<usize>,
        cycle: Cell<HourCycle>,
        uses_24: Cell<bool>,
        retyped_cycle: Cell<HourCycle>,
    }

    fn hc_view(s: &Rc<HcCapture>, cx: &mut Cx<Rc<HcCapture>>) -> El {
        s.runs.set(s.runs.get() + 1);
        s.cycle.set(cx.system_hour_cycle());
        s.uses_24.set(cx.uses_24_hour_time());
        let sub: Cx<()> = cx.retype();
        s.retyped_cycle.set(sub.system_hour_cycle());
        let label = memo("hc-label", 1u32, || {
            s.memo_builds.set(s.memo_builds.get() + 1);
            text(if cx.uses_24_hour_time() { "24h" } else { "12h" })
        });
        col().size(200.0, 80.0).child(label)
    }

    let cap = Rc::new(HcCapture::default());
    let mut rt = Runtime::new(cap.clone(), hc_view, (200.0, 80.0), Env::default());
    rt.frame(0.0);
    let initial = cap.cycle.get();
    assert_eq!(rt.system_hour_cycle(), initial);
    assert_eq!(cap.uses_24.get(), initial.is_24_hour());
    assert_eq!(cap.retyped_cycle.get(), initial);
    assert_eq!(cap.runs.get(), 1);
    assert_eq!(cap.memo_builds.get(), 1);

    // Re-syncing the same OS hour cycle keeps an idle runtime idle.
    assert!(!rt.core_mut().sync_os_hour_cycle(initial));
    assert!(!rt.needs_commit());
    assert_eq!(cap.runs.get(), 1);

    // Live OS flip updates Cx::system_hour_cycle / Cx::uses_24_hour_time and rebuilds memos.
    let flipped = if initial == HourCycle::H24 { HourCycle::H12 } else { HourCycle::H24 };
    assert!(rt.core_mut().sync_os_hour_cycle(flipped));
    assert!(rt.needs_commit());
    rt.frame(1.0 / 60.0);
    assert_eq!(cap.cycle.get(), flipped);
    assert_eq!(cap.uses_24.get(), flipped.is_24_hour());
    assert_eq!(cap.retyped_cycle.get(), flipped);
    assert_eq!(cap.runs.get(), 2);
    assert_eq!(cap.memo_builds.get(), 2);

    // Explicit Runtime::set_system_hour_cycle overrides OS updates and short-circuits repeats.
    rt.set_system_hour_cycle(HourCycle::H12);
    rt.frame(2.0 / 60.0);
    assert_eq!(cap.cycle.get(), HourCycle::H12);
    assert!(!cap.uses_24.get());
    let runs_after_override = cap.runs.get();

    rt.set_system_hour_cycle(HourCycle::H12);
    assert!(!rt.needs_commit(), "identical set_system_hour_cycle must not dirty an idle runtime");
    assert!(!rt.core_mut().sync_os_hour_cycle(HourCycle::H24));
    assert!(!rt.needs_commit(), "OS sync must not replace explicit set_system_hour_cycle override");
    assert_eq!(cap.runs.get(), runs_after_override);

    rt.set_system_hour_cycle(HourCycle::H24);
    assert!(rt.needs_commit());
    rt.frame(3.0 / 60.0);
    assert_eq!(cap.cycle.get(), HourCycle::H24);
    assert!(cap.uses_24.get());
}
