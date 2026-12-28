use super::*;
use crate::el::{col, row};
use crate::runtime::Runtime;
use crate::{Color, Cx, El, Env, ScrollSpec, Tx};

/// Forty 20-point rows in a 200-point viewport keyed `scroll`, each watched by `watch`.
fn rows(watch: impl Fn(El, usize) -> El) -> El {
    let list = col().key("rows").w_full().children((0..40).map(|k| watch(row().key(format!("r{k}")).w_full().h(20.0).fill(Color::WHITE), k)));
    col().size(200.0, 200.0).child(col().key("scroll").size(200.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(list))
}

fn runtime<S: 'static>(state: S, view: fn(&S, &mut Cx<S>) -> El) -> Runtime<S> {
    let mut rt = Runtime::new(state, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 120.0);
    rt
}

/// Wheels the viewport 4 points a frame for `frames` frames.
fn scroll<S: 'static>(rt: &mut Runtime<S>, frames: usize) {
    for _ in 0..frames {
        rt.wheel(100.0, 100.0, -4.0);
        rt.frame(1.0 / 120.0);
    }
}

#[test]
fn a_poll_that_commits_every_scroll_frame_warns_once_naming_poll() {
    take_log();
    fn view(_: &u32, _: &mut Cx<u32>) -> El { rows(|r, _| r) }
    let mut rt = runtime(0u32, view);
    rt.poll = Some(|n, _, _| { *n += 1; true });
    scroll(&mut rt, 20);
    let log: Vec<_> = take_log().into_iter().filter(|l| l.contains("of a scroll")).collect();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].starts_with("rune: `poll` returned true and committed the view on 6 of "), "{}", log[0]);
}

#[test]
fn an_on_layout_tx_that_commits_through_a_scroll_names_its_element_and_where_it_was_set() {
    take_log();
    fn view(_: &u32, _: &mut Cx<u32>) -> El {
        rows(|r, k| if k == 3 { r.on_layout_tx(|n: &mut u32, _, _: &mut Tx| *n += 1) } else { r })
    }
    let mut rt = runtime(0u32, view);
    scroll(&mut rt, 20);
    let log: Vec<_> = take_log().into_iter().filter(|l| l.contains("of a scroll")).collect();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].contains("`on_layout_tx` on ") && log[0].contains("r3") && log[0].contains("commits_tests.rs:")
        && log[0].contains("say `Tx::live_only`"), "{}", log[0]);
}

#[test]
fn a_live_only_on_layout_tx_stays_quiet_through_a_scroll() {
    take_log();
    fn view(_: &u32, _: &mut Cx<u32>) -> El {
        rows(|r, k| if k == 4 { r.on_layout_tx(|n: &mut u32, _, tx: &mut Tx| { *n += 1; tx.live_only(); }) } else { r })
    }
    let mut rt = runtime(0u32, view);
    scroll(&mut rt, 20);
    let log: Vec<_> = take_log().into_iter().filter(|l| l.contains("of a scroll")).collect();
    assert_eq!(log, Vec::<String>::new());
}

#[test]
fn a_window_layout_read_through_a_scroll_names_the_read() {
    take_log();
    fn view(_: &u32, cx: &mut Cx<u32>) -> El {
        let _ = cx.window_layout("r5");
        rows(|r, _| r)
    }
    let mut rt = runtime(0u32, view);
    scroll(&mut rt, 20);
    let log: Vec<_> = take_log().into_iter().filter(|l| l.contains("of a scroll")).collect();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].contains("`Cx::window_layout` read of \"r5\" at ") && log[0].contains("commits_tests.rs:") && log[0].contains("`Cx::layout_size`"), "{}", log[0]);
}

#[test]
fn hover_kept_in_state_on_many_rows_warns_once_with_where_it_was_set() {
    take_log();
    fn view(_: &Option<usize>, _: &mut Cx<Option<usize>>) -> El {
        rows(|r, k| r.on_hover_change(move |s: &mut Option<usize>, inside, _: &mut Tx| *s = inside.then_some(k)))
    }
    let mut rt = runtime(None, view);
    for y in 0..10 {
        rt.pointer_move(100.0, 10.0 + 20.0 * y as f32);
        rt.frame(1.0 / 120.0);
    }
    let log: Vec<_> = take_log().into_iter().filter(|l| l.contains("for 8 elements")).collect();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].contains("`on_hover_change` set at ") && log[0].contains("commits_tests.rs:") && log[0].contains("`El::hover`"), "{}", log[0]);
}

#[test]
fn an_app_stepping_its_own_glide_with_instant_scrolls_warns() {
    take_log();
    fn view(_: &f32, _: &mut Cx<f32>) -> El { rows(|r, _| r) }
    let mut rt = runtime(0.0f32, view);
    rt.poll = Some(|y, _, tx| {
        if *y < 300.0 {
            *y += 10.0;
            tx.scroll_to_instant("scroll", 0.0, *y);
            tx.wake_after(std::time::Duration::ZERO);
            return true;
        }
        false
    });
    for _ in 0..12 { rt.frame(1.0 / 120.0); }
    let log: Vec<_> = take_log().into_iter().filter(|l| l.contains("an instant scroll")).collect();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].contains("\"scroll\"") && log[0].contains("scroll_to_with"), "{}", log[0]);
}

#[test]
fn instant_scrolls_with_no_commit_stay_quiet() {
    take_log();
    fn view(_: &f32, _: &mut Cx<f32>) -> El { rows(|r, _| r) }
    let mut rt = runtime(0.0f32, view);
    rt.poll = Some(|y, _, tx| {
        if *y < 300.0 {
            *y += 10.0;
            tx.scroll_to_instant("scroll", 0.0, *y);
            tx.wake_after(std::time::Duration::ZERO);
        }
        false
    });
    for _ in 0..12 { rt.frame(1.0 / 120.0); }
    let log: Vec<_> = take_log().into_iter().filter(|l| l.contains("an instant scroll")).collect();
    assert_eq!(log, Vec::<String>::new());
}

struct VirtualState {
    viewport: &'static str,
    commit_on_visible: bool,
    views: std::cell::Cell<u32>,
    seen: Option<std::ops::Range<usize>>,
}

fn virtual_view(s: &VirtualState, _: &mut Cx<VirtualState>) -> El {
    s.views.set(s.views.get() + 1);
    col().size(200.0, 200.0).child(
        col().key(s.viewport).size(200.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(
            col().key("list").w_full().growth(crate::GrowthSpec::default())
                .virtual_rows(
                    1000,
                    20.0,
                    |_: &VirtualState, i| std::borrow::Cow::Owned(format!("r{i}")),
                    |_: &VirtualState, _| row().w_full().h(20.0),
                )
                .on_visible_rows(|s: &mut VirtualState, range| {
                    let changed = s.seen.as_ref() != Some(&range);
                    s.seen = Some(range);
                    s.commit_on_visible && changed
                }),
        ),
    )
}

fn virtual_list_runtime(viewport: &'static str, commit_on_visible: bool) -> Runtime<VirtualState> {
    let mut rt = Runtime::new(
        VirtualState { viewport, commit_on_visible, views: std::cell::Cell::new(0), seen: None },
        virtual_view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    for _ in 0..10 { rt.frame(1.0 / 120.0); }
    rt
}

#[test]
fn instant_scrolls_that_only_remount_virtual_rows_stay_quiet() {
    take_log();
    let mut rt = virtual_list_runtime("vp-virtual-quiet", false);
    let (commits0, views0) = (rt.stats.commits, rt.state.views.get());
    for i in 0..10 {
        rt.update_if(|_, tx| {
            tx.scroll_to_instant("vp-virtual-quiet", 0.0, 1250.0 * (i + 1) as f32);
            false
        });
        rt.frame(1.0 / 120.0);
    }
    assert_eq!(rt.stats.commits - commits0, 10, "each jump remounted virtual rows once");
    assert_eq!(rt.state.views.get() - views0, 0, "virtual remounts must not run the view");
    assert!(rt.state.seen.is_some());
    let log: Vec<_> = take_log()
        .into_iter()
        .filter(|l| l.contains("an instant scroll") || l.contains("of a scroll"))
        .collect();
    assert_eq!(log, Vec::<String>::new());
}

#[test]
fn instant_scrolls_whose_visible_rows_handler_commits_still_warn() {
    take_log();
    let mut rt = virtual_list_runtime("vp-virtual-commit", true);
    let views0 = rt.state.views.get();
    for i in 0..10 {
        rt.update_if(|_, tx| {
            tx.scroll_to_instant("vp-virtual-commit", 0.0, 1250.0 * (i + 1) as f32);
            false
        });
        rt.frame(1.0 / 120.0);
    }
    assert_eq!(rt.state.views.get() - views0, 10, "returning true from on_visible_rows ran the view each frame");
    let log = take_log();
    let instant: Vec<_> = log.iter().filter(|l| l.contains("an instant scroll")).collect();
    assert_eq!(instant.len(), 1, "{log:?}");
    assert!(instant[0].contains("\"vp-virtual-commit\"") && instant[0].contains("scroll_to_with"), "{}", instant[0]);
    let visible: Vec<_> = log.iter().filter(|l| l.contains("of a scroll") && l.contains("on_visible_rows")).collect();
    assert_eq!(visible.len(), 1, "{log:?}");
}

#[test]
fn a_budget_line_names_the_phase_that_took_most_and_why_the_frame_committed() {
    let times = [9.0, 14.0, 3.0, 1.0, 0.0, 1.5];
    let line = budget::report(14.2, 8.0, times, crate::runtime::CommitWhy::POLL, 3);
    assert_eq!(line, "rune: commit took 14.2 ms, over RUNE_COMMIT_BUDGET_MS=8: view 9.0, layout 3.0 (text 1.0), apply 1.5 ms; \
        most in the view (63%); committed for poll (3 more over budget since the last line)");
}
#[test]
fn live_only_hover_verification_commits_stay_quiet() {
    take_log();
    fn view(_: &u32, _: &mut Cx<u32>) -> El {
        let list = col().key("rows").w_full().children((0..10).map(|k| {
            row()
                .key(format!("r{k}"))
                .w_full()
                .h(20.0)
                .fill(Color::WHITE)
                .on_hover_change(|_: &mut u32, _, tx: &mut Tx| tx.live_only())
        }));
        col().size(200.0, 200.0).child(list)
    }
    let mut rt = runtime(0u32, view);
    let commits0 = rt.stats.commits;
    for y in 0..10 {
        rt.frame(0.3);
        rt.pointer_move(100.0, 10.0 + 20.0 * y as f32);
        rt.frame(1.0 / 120.0);
    }
    assert!(
        rt.stats.commits - commits0 >= 10,
        "expected debug live_only verification commits across all 10 rows, got {}",
        rt.stats.commits - commits0
    );
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());
    let log: Vec<_> = take_log().into_iter().filter(|l| l.contains("for 8 elements")).collect();
    assert_eq!(log, Vec::<String>::new());
}

#[test]
fn bind_path_live_only_hover_change_any_verification_commits_stay_quiet() {
    take_log();
    fn view(_: &u32, _: &mut Cx<u32>) -> El {
        let list = col().key("areas").w_full().children((0..10).map(|k| {
            row()
                .key(format!("a{k}-scroll-area"))
                .w_full()
                .h(20.0)
                .fill(Color::WHITE)
                .bind_path(|_, patch| {
                    patch.on_hover_change_any(|_, tx| {
                        tx.live_only();
                    });
                })
        }));
        col().size(200.0, 200.0).child(list)
    }
    let mut rt = runtime(0u32, view);
    let commits0 = rt.stats.commits;
    for y in 0..10 {
        rt.frame(0.3);
        rt.pointer_move(100.0, 10.0 + 20.0 * y as f32);
        rt.frame(1.0 / 120.0);
    }
    assert!(
        rt.stats.commits - commits0 >= 10,
        "expected debug live_only verification commits across all 10 scroll areas, got {}",
        rt.stats.commits - commits0
    );
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());
    let log: Vec<_> = take_log().into_iter().filter(|l| l.contains("for 8 elements")).collect();
    assert_eq!(log, Vec::<String>::new());
}

#[test]
fn conditional_live_only_hover_counts_only_non_verification_commits() {
    take_log();
    fn view(_: &Option<usize>, _: &mut Cx<Option<usize>>) -> El {
        let list = col().key("rows").w_full().children((0..18).map(|k| {
            row()
                .key(format!("r{k}"))
                .w_full()
                .h(10.0)
                .fill(Color::WHITE)
                .on_hover_change(move |s: &mut Option<usize>, inside, tx: &mut Tx| {
                    if k < 8 {
                        tx.live_only();
                    } else {
                        *s = inside.then_some(k);
                    }
                })
        }));
        col().size(200.0, 200.0).child(list)
    }
    let mut rt = runtime(None, view);
    let commits0 = rt.stats.commits;
    // First 8 rows call tx.live_only() with dt >= 0.25s so debug verification commits run on each.
    for y in 0..8 {
        rt.frame(0.3);
        rt.pointer_move(100.0, 5.0 + 10.0 * y as f32);
        rt.frame(1.0 / 120.0);
    }
    assert!(
        rt.stats.commits - commits0 >= 8,
        "expected 8 live_only verification commits, got {}",
        rt.stats.commits - commits0
    );
    assert_eq!(
        take_log().into_iter().filter(|l| l.contains("for 8 elements")).collect::<Vec<_>>(),
        Vec::<String>::new()
    );
    // Next 7 rows commit for real (starting with a same-frame live_only leave on r7 + real enter on r8).
    for y in 8..15 {
        rt.frame(0.3);
        rt.pointer_move(100.0, 5.0 + 10.0 * y as f32);
        rt.frame(1.0 / 120.0);
    }
    assert_eq!(
        take_log().into_iter().filter(|l| l.contains("for 8 elements")).collect::<Vec<_>>(),
        Vec::<String>::new(),
        "earlier live_only verification commits must not pre-populate hover_rows"
    );
    // The 8th real committing row crosses HOVER_ROWS and warns once.
    rt.pointer_move(100.0, 5.0 + 10.0 * 15.0);
    rt.frame(1.0 / 120.0);
    let log: Vec<_> = take_log().into_iter().filter(|l| l.contains("for 8 elements")).collect();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(
        log[0].contains("`on_hover_change` set at ") && log[0].contains("commits_tests.rs:"),
        "{}",
        log[0]
    );
}

#[test]
fn chained_non_live_only_hover_with_live_only_bind_path_still_warns() {
    take_log();
    fn view(_: &Option<usize>, _: &mut Cx<Option<usize>>) -> El {
        let list = col().key("rows").w_full().children((0..10).map(|k| {
            row()
                .key(format!("r{k}"))
                .w_full()
                .h(20.0)
                .fill(Color::WHITE)
                .on_hover_change(move |s: &mut Option<usize>, inside, _: &mut Tx| {
                    *s = inside.then_some(k);
                })
                .bind_path(|_, patch| {
                    patch.on_hover_change_any(|_, tx| tx.live_only());
                })
        }));
        col().size(200.0, 200.0).child(list)
    }
    let mut rt = runtime(None, view);
    for y in 0..10 {
        rt.pointer_move(100.0, 10.0 + 20.0 * y as f32);
        rt.frame(1.0 / 120.0);
    }
    let log: Vec<_> = take_log().into_iter().filter(|l| l.contains("for 8 elements")).collect();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].contains("`on_hover_change` set at "), "{}", log[0]);
}

#[test]
fn live_only_hover_that_changes_view_still_emits_stale_view_warning_without_hover_row_warning() {
    take_log();
    fn view(hovered: &Option<usize>, _: &mut Cx<Option<usize>>) -> El {
        let list = col().key("rows").w_full().children((0..10).map(|k| {
            row()
                .key(format!("r{k}"))
                .w_full()
                .h(20.0)
                .fill(if *hovered == Some(k) { Color::BLACK } else { Color::WHITE })
                .on_hover_change(move |s: &mut Option<usize>, inside, tx: &mut Tx| {
                    *s = inside.then_some(k);
                    tx.live_only();
                })
        }));
        col().size(200.0, 200.0).child(list)
    }
    let mut rt = runtime(None, view);
    for y in 0..10 {
        rt.frame(0.3);
        rt.pointer_move(100.0, 10.0 + 20.0 * y as f32);
        rt.frame(1.0 / 120.0);
    }
    assert!(
        !rt.live_only_warnings().is_empty(),
        "stale-view live_only check must still fire when view output changes"
    );
    let log: Vec<_> = take_log().into_iter().filter(|l| l.contains("for 8 elements")).collect();
    assert_eq!(log, Vec::<String>::new());
}

#[test]
fn live_only_on_layout_tx_verification_commits_stay_quiet_through_a_scroll() {
    take_log();
    fn view(_: &u32, _: &mut Cx<u32>) -> El {
        rows(|r, k| if k == 4 { r.on_layout_tx(|n: &mut u32, _, tx: &mut Tx| { *n += 1; tx.live_only(); }) } else { r })
    }
    let mut rt = runtime(0u32, view);
    let commits0 = rt.stats.commits;
    for _ in 0..10 {
        rt.wheel(100.0, 100.0, -4.0);
        rt.frame(0.3);
    }
    assert!(
        rt.stats.commits - commits0 >= 6,
        "expected debug live_only verification commits during scroll, got {}",
        rt.stats.commits - commits0
    );
    let log: Vec<_> = take_log().into_iter().filter(|l| l.contains("of a scroll")).collect();
    assert_eq!(log, Vec::<String>::new());
}

#[test]
fn effective_budget_prefers_env_override_and_marks_stderr_source() {
    assert_eq!(budget::effective_budget(None, None), None);
    assert_eq!(budget::effective_budget(Some(0.0), None), None);
    assert_eq!(budget::effective_budget(Some(f64::NAN), None), None);
    assert_eq!(budget::effective_budget(None, Some(8.0)), Some((8.0, false)));
    assert_eq!(budget::effective_budget(Some(4.0), Some(8.0)), Some((4.0, true)));
    assert_eq!(budget::effective_budget(Some(-1.0), Some(8.0)), Some((8.0, false)));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn commit_budget_emits_diagnostic_without_env_var() {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use crate::{
        App, AppSpec, Diagnostic, DiagnosticCode, DiagnosticSeverity, DiagnosticSubsystem,
        tap_diagnostics,
    };

    static BUDGET_TEST_LOCK: Mutex<()> = Mutex::new(());
    struct ResetBudget;
    impl Drop for ResetBudget {
        fn drop(&mut self) {
            rune_runtime::runtime::watchdog::set_commit_budget(Duration::ZERO);
            budget::reset_for_test();
        }
    }

    let _lock = BUDGET_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = ResetBudget;
    budget::reset_for_test();

    let spec = AppSpec::new("budget", (200.0, 120.0), || (), |_, _| crate::el::el());
    let app = App::new(spec).commit_budget(Duration::from_micros(100));
    assert!(budget::on());

    let tid = std::thread::current().id();
    let seen: Arc<Mutex<Vec<Diagnostic>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let _tap = tap_diagnostics(move |diag| {
        if std::thread::current().id() == tid
            && diag.code() == DiagnosticCode::CommitOverBudget
            && diag.window() == Some("budget-test-win")
        {
            sink.lock().unwrap_or_else(|e| e.into_inner()).push(diag.clone());
        }
    });

    let commit = budget::Commit::start();
    budget::add(crate::frame::profile::Phase::View, 3.0);
    budget::add(crate::frame::profile::Phase::Layout, 1.5);
    std::thread::sleep(Duration::from_millis(2));
    commit.end_for(crate::runtime::CommitWhy::POLL, Some("budget-test-win"));

    let list = seen.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(list.len(), 1, "expected one CommitOverBudget diagnostic: {list:?}");
    let diag = &list[0];
    assert_eq!(diag.subsystem(), DiagnosticSubsystem::Runtime);
    assert_eq!(diag.severity(), DiagnosticSeverity::Degraded);
    assert_eq!(diag.code(), DiagnosticCode::CommitOverBudget);
    assert_eq!(diag.window(), Some("budget-test-win"));
    assert!(diag.message().contains("view 3.0"), "{}", diag.message());
    assert!(diag.message().contains("layout 1.5"), "{}", diag.message());
    assert!(diag.message().contains("poll"), "{}", diag.message());
    drop(list);

    let _disabled = app.commit_budget(Duration::ZERO);
    assert_eq!(rune_runtime::runtime::watchdog::commit_budget_ms(), None);
}

#[test]
fn noop_on_key_up_warns_once_after_eight_unchanged_rebuilds() {
    use crate::edit::{Key, KeyEvent, Mods};
    take_log();
    fn view(_: &u32, _: &mut Cx<u32>) -> El {
        col()
            .key("page")
            .size(200.0, 200.0)
            .on_key_up(|n: &mut u32, _, _| {
                *n += 1;
                true
            })
    }
    let mut rt = runtime(0u32, view);
    for _ in 0..7 {
        rt.key_up(KeyEvent { key: Key::Up, mods: Mods::default() });
        rt.frame(1.0 / 120.0);
    }
    assert!(
        take_log().into_iter().all(|l| !l.contains("nothing changed")),
        "must not warn before 8 unchanged rebuilds"
    );
    for _ in 0..5 {
        rt.key_up(KeyEvent { key: Key::Up, mods: Mods::default() });
        rt.frame(1.0 / 120.0);
    }
    let log: Vec<_> = take_log().into_iter().filter(|l| l.contains("nothing changed")).collect();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(
        log[0].contains("`on_key_up`")
            && log[0].contains("8 times in a row")
            && log[0].contains("tx.live_only()"),
        "{}",
        log[0]
    );
}

#[test]
fn live_only_on_key_up_and_changing_on_key_stay_quiet() {
    use crate::edit::{Key, KeyEvent, Mods};
    take_log();
    fn view(n: &u32, _: &mut Cx<u32>) -> El {
        col()
            .key("page")
            .size(200.0, 200.0)
            .child(crate::el::text(format!("{n}")).key("label"))
            .on_key_up(|_: &mut u32, _, tx: &mut Tx| {
                tx.live_only();
                true
            })
    }
    let mut rt = runtime(0u32, view);
    rt.on_key = Some(|n, ev, _| {
        if ev.key == Key::Right {
            *n += 1;
        }
        true
    });
    for i in 0..12 {
        rt.key_up(KeyEvent { key: Key::Up, mods: Mods::default() });
        rt.frame(1.0 / 120.0);
        // Reset the `on_key` streak every 4th press with a visible change.
        let key = if i % 4 == 3 { Key::Right } else { Key::Left };
        rt.key(KeyEvent { key, mods: Mods::default() });
        rt.frame(1.0 / 120.0);
    }
    let log: Vec<_> = take_log().into_iter().filter(|l| l.contains("nothing changed")).collect();
    assert_eq!(log, Vec::<String>::new());
}

#[test]
fn noop_on_press_warns_once_and_respects_perf_warn_zero() {
    take_log();
    fn view(_: &u32, _: &mut Cx<u32>) -> El {
        col().size(200.0, 200.0).child(
            row()
                .key("noop-btn")
                .size(100.0, 40.0)
                .fill(Color::WHITE)
                .on_press(|n: &mut u32| *n += 1),
        )
    }
    {
        let _off = FakeEnabled::new(false);
        let mut rt = runtime(0u32, view);
        for _ in 0..10 {
            rt.pointer_down(20.0, 20.0);
            rt.pointer_up(20.0, 20.0);
            rt.frame(1.0 / 120.0);
        }
        assert!(take_log().into_iter().all(|l| !l.contains("nothing changed")));
    }
    let mut rt = runtime(0u32, view);
    for _ in 0..10 {
        rt.pointer_down(20.0, 20.0);
        rt.pointer_up(20.0, 20.0);
        rt.frame(1.0 / 120.0);
    }
    let log: Vec<_> = take_log().into_iter().filter(|l| l.contains("nothing changed")).collect();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].contains("`on_press` on ") && log[0].contains("noop-btn"), "{}", log[0]);
}

#[test]
fn noop_on_focus_change_warns_once_without_blaming_on_key() {
    use crate::edit::{Key, KeyEvent, Mods};
    take_log();
    fn view(_: &u32, _: &mut Cx<u32>) -> El {
        col().size(200.0, 200.0).children((0..2).map(|k| {
            row()
                .key(format!("item-{k}"))
                .size(100.0, 30.0)
                .focusable(true)
                .on_focus_change(|n: &mut u32, _, _| *n += 1)
        }))
    }
    let mut rt = runtime(0u32, view);
    for _ in 0..12 {
        rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
        rt.frame(1.0 / 120.0);
    }
    let log: Vec<_> = take_log().into_iter().filter(|l| l.contains("nothing changed")).collect();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].contains("`on_focus_change`") && !log[0].contains("`on_key`"), "{}", log[0]);
}

#[test]
fn noop_on_window_focus_warns_once() {
    take_log();
    fn view(_: &u32, _: &mut Cx<u32>) -> El {
        col()
            .key("root")
            .size(200.0, 200.0)
            .on_window_focus(|n: &mut u32, _, _| *n += 1)
    }
    let mut rt = runtime(0u32, view);
    for i in 0..10 {
        rt.window_focus(i % 2 == 0);
        rt.frame(1.0 / 120.0);
    }
    let log: Vec<_> = take_log().into_iter().filter(|l| l.contains("nothing changed")).collect();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].contains("`on_window_focus`"), "{}", log[0]);
}
