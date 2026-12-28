//! End-to-end headless `Runtime` tests verifying incremental paragraph-layout retirement across
//! route switches, exit transitions, quiet `IdleBuildSkip::Skipped` pacing, mid-exit/mid-drain
//! return, shared-view pinning, and `time_scale == 0.0`.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use crate::runtime::paint::PaintSlotExt as _;
use std::rc::Rc;
use std::time::Duration;

use super::*;
use crate::{
    Cx, El, Env, Runtime, ScrollSpec, TextEdit, TextStyle, Transition, col, text, text_input,
};

const INTER: &[u8] = include_bytes!("../../assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../assets/IBMPlexMono-Regular.ttf");

fn pinned_text() -> crate::text::TextSystem {
    let mut text = crate::text::TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    text.set_respect_user_font_smoothing(false);
    text
}

fn make_editor_doc(lines: usize) -> String {
    (0..lines)
        .map(|i| format!("line {i:04} incremental paragraph retirement body"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn make_short_editor_doc(lines: usize) -> String {
    (0..lines).map(|i| format!("l{i:05}")).collect::<Vec<_>>().join("\n")
}

fn settle_all_text<S: 'static>(rt: &mut Runtime<S>) {
    let _ = rt
        .core_mut()
        .fill_text_within(Duration::MAX, None, TextFillScope::All);
}

fn editor_layout<S: 'static>(rt: &Runtime<S>, key: &str) -> Rc<crate::text::ParagraphLayout> {
    let node = rt
        .core()
        .tree
        .iter_nodes()
        .find(|n| n.named(key))
        .unwrap_or_else(|| panic!("missing editor node `{key}`"));
    let Some(crate::text::TextLayout::Paragraphs(p)) = node.text_layout() else {
        panic!("expected ParagraphLayout on `{key}`");
    };
    Rc::clone(p)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Route {
    Editor,
    Home,
}

struct SwitchState {
    route: Route,
    edit: TextEdit,
    animate_exit: bool,
    time_scale: Option<f32>,
}

fn switch_view(s: &SwitchState, cx: &mut Cx<SwitchState>) -> El {
    if let Some(scale) = s.time_scale {
        cx.time_scale(scale);
    }
    let body = match s.route {
        Route::Editor => {
            let mut pane = col()
                .key("editor-pane")
                .size(380.0, 240.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    text_input(&s.edit, TextStyle::new(13.0, 400.0).mono().lh(18.0))
                        .key("editor")
                        .w(360.0)
                        .wrap()
                        .viewport_text_fill(false)
                        .on_edit(|st: &mut SwitchState| &mut st.edit),
                );
            pane = pane.transition(if s.animate_exit {
                Transition::opacity()
            } else {
                Transition::none()
            });
            pane
        }
        Route::Home => col()
            .key("home-pane")
            .size(380.0, 240.0)
            .transition(Transition::none())
            .mount_whole()
            .child(text("Home").key("home-title").font(TextStyle::new(14.0, 400.0))),
    };
    col().key("root").size(400.0, 260.0).child(body)
}

fn setup_settled_editor(lines: usize, animate_exit: bool) -> Runtime<SwitchState> {
    setup_settled_editor_doc(make_editor_doc(lines), lines, animate_exit)
}

fn setup_settled_editor_doc(doc: String, lines: usize, animate_exit: bool) -> Runtime<SwitchState> {
    let mut rt = Runtime::with_text(
        SwitchState {
            route: Route::Editor,
            edit: TextEdit::new(doc),
            animate_exit,
            time_scale: None,
        },
        switch_view,
        (400.0, 260.0),
        Env::new(true, 1.0),
        pinned_text(),
    );
    rt.set_system_reduced_motion(false);
    // Exercise live-window wall-clock retirement slicing while keeping `wall_start` unset so
    // virtual-clock timer sub-stepping stays active.
    rt.core_mut().set_force_wall_clock_budgets(true);
    rt.frame(0.0);
    settle_all_text(&mut rt);
    // Advance text cache generation past the fill commit while the editor remains mounted
    // (pinned) so switching away immediately makes the settled layout eligible for eviction.
    rt.core_mut().text.end_commit();
    let pl = editor_layout(&rt, "editor");
    assert!(!pl.waiting(), "editor layout must be fully settled");
    assert_eq!(pl.paragraphs.len(), lines);
    rt
}

#[test]
fn settled_editor_switch_to_home_enqueues_on_exit_and_drains_via_idle_build_skips() {
    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let mut rt = setup_settled_editor(12_000, true);

    // Switch away from the settled editor to static "Home".
    rt.update(|s, _| s.route = Route::Home);
    rt.frame(1.0 / 60.0);
    assert!(
        !rt.core().text.has_retired_paragraphs(),
        "exiting editor keeps layout pinned until exit finishes"
    );

    // Advance exit frames until `prune_exited` drops the editor node and enqueues retirement.
    let mut exit_frames = 1usize;
    while !rt.core().text.has_retired_paragraphs() {
        assert!(exit_frames < 180, "editor exit transition must settle promptly");
        rt.frame(1.0 / 60.0);
        exit_frames += 1;
    }
    assert!(exit_frames > 5, "exit animation should run multiple frames before pruning");
    assert!(
        rt.core().text.retired_paragraph_records() > 0,
        "exit-prune frame must enqueue without draining the entire 12,000-line layout"
    );
    assert!(
        rt.core().text.recycled_layout_bytes() > 0,
        "enqueue must warm BrokenParagraphPool"
    );
    assert!(rt.animating(), "pending retirement must keep frame loop alive");
    assert!(
        rt.text_fill_only_animating(),
        "retirement on settled Home must report text_fill_only_animating"
    );

    // Subsequent drain frames must reuse the cached `IdlePaintStamp` via `IdleBuildSkip::Skipped`
    // (`paint_count` flat, `idle_build_skips` incrementing) until completely settled.
    let mut drain_frames = 0usize;
    let mut prev_records = rt.core().text.retired_paragraph_records();
    while rt.core().text.has_retired_paragraphs() {
        let paint_before = rt.core().paint_count();
        let skips_before = rt.core().paint.fast.or_init().idle_build_skips;
        rt.frame(1.0 / 60.0);
        drain_frames += 1;
        assert_eq!(
            rt.core().paint_count(),
            paint_before,
            "drain frame {drain_frames} must not rebuild the Home view"
        );
        assert_eq!(
            rt.core().paint.fast.or_init().idle_build_skips,
            skips_before + 1,
            "drain frame {drain_frames} must take IdleBuildSkip::Skipped"
        );
        let cur_records = rt.core().text.retired_paragraph_records();
        assert!(cur_records < prev_records || cur_records == 0);
        prev_records = cur_records;
        if rt.core().text.has_retired_paragraphs() {
            assert!(rt.animating());
            assert!(rt.text_fill_only_animating());
        }
        assert!(drain_frames < 2_000, "retirement must converge cleanly");
    }
    assert!(drain_frames >= 1);
    assert!(!rt.core().text.has_retired_paragraphs());
    assert_eq!(rt.core().text.retired_paragraph_records(), 0);
    assert!(!rt.animating());
}

#[test]
fn switch_and_return_mid_exit_hits_cache_and_mid_drain_reuses_pool_strict() {
    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));

    // 1. Switch to Home and return mid-exit (~Frame 10): cached layout is still pinned -> 0 shaped.
    let mut rt_mid = setup_settled_editor(1_500, true);
    rt_mid.set_paint_keep_strict(true);
    rt_mid.update(|s, _| s.route = Route::Home);
    for _ in 0..10 {
        rt_mid.frame(1.0 / 60.0);
    }
    assert!(
        !rt_mid.core().text.has_retired_paragraphs(),
        "mid-exit editor layout must still be pinned in cache"
    );
    rt_mid.update(|s, _| s.route = Route::Editor);
    rt_mid.frame(1.0 / 60.0);
    assert_eq!(
        rt_mid.core().stats.shaped,
        0,
        "returning to Editor mid-exit must hit the pinned ParagraphLayout with 0 shaping"
    );
    assert!(!editor_layout(&rt_mid, "editor").waiting());

    // 2. Switch to Home, wait until exit finishes + 1 quiet drain frame (mid-drain), then return
    //    to Editor with `set_paint_keep_strict(true)`.
    let mut rt_drain = setup_settled_editor(12_000, true);
    rt_drain.set_paint_keep_strict(true);
    rt_drain.update(|s, _| s.route = Route::Home);
    let mut frames = 0usize;
    while !rt_drain.core().text.has_retired_paragraphs() {
        assert!(frames < 180);
        rt_drain.frame(1.0 / 60.0);
        frames += 1;
    }
    // Run one quiet skip frame mid-drain.
    rt_drain.frame(1.0 / 60.0);
    assert!(
        rt_drain.core().text.recycled_layout_bytes() > 0,
        "recycled pool must be warm mid-drain for rapid return"
    );
    let pooled_before_return = rt_drain.core().text.recycled_layout_bytes();

    rt_drain.update(|s, _| s.route = Route::Editor);
    rt_drain.frame(1.0 / 60.0);
    assert!(
        rt_drain.core().text.recycled_layout_bytes() < pooled_before_return,
        "returning to Editor mid-drain must consume warmed BrokenParagraphPool buffers"
    );
    let mut settle_steps = 0usize;
    while rt_drain.core().text.has_retired_paragraphs() {
        rt_drain.frame(1.0 / 60.0);
        settle_steps += 1;
        assert!(settle_steps < 2_000);
    }
    assert!(!rt_drain.core().text.has_retired_paragraphs());
}

#[test]
fn shared_second_view_keeps_layout_pinned_until_last_viewer_closes() {
    struct DualState {
        show_a: bool,
        show_b: bool,
        edit: TextEdit,
    }

    fn dual_view(s: &DualState, _: &mut Cx<DualState>) -> El {
        let mut root = col().key("root").size(400.0, 320.0);
        if s.show_a {
            root = root.child(
                col()
                    .key("pane-a")
                    .size(380.0, 140.0)
                    .transition(Transition::none())
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        text_input(&s.edit, TextStyle::new(13.0, 400.0).mono().lh(18.0))
                            .key("editor-a")
                            .w(360.0)
                            .wrap()
                            .viewport_text_fill(false)
                            .on_edit(|st: &mut DualState| &mut st.edit),
                    ),
            );
        }
        if s.show_b {
            root = root.child(
                col()
                    .key("pane-b")
                    .size(380.0, 140.0)
                    .transition(Transition::none())
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        text_input(&s.edit, TextStyle::new(13.0, 400.0).mono().lh(18.0))
                            .key("editor-b")
                            .w(360.0)
                            .wrap()
                            .viewport_text_fill(false)
                            .on_edit(|st: &mut DualState| &mut st.edit),
                    ),
            );
        }
        root
    }

    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let mut rt = Runtime::with_text(
        DualState {
            show_a: true,
            show_b: false,
            edit: TextEdit::new(make_editor_doc(2_500)),
        },
        dual_view,
        (400.0, 320.0),
        Env::new(true, 1.0),
        pinned_text(),
    );
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    settle_all_text(&mut rt);
    rt.update(|s, _| s.show_b = true);
    rt.frame(1.0 / 60.0);
    let pl_a = editor_layout(&rt, "editor-a");
    let pl_b = editor_layout(&rt, "editor-b");
    assert!(Rc::ptr_eq(&pl_a, &pl_b), "both views must share the settled ParagraphLayout");
    drop((pl_a, pl_b));

    // Close view A while view B remains mounted: layout stays pinned (no retirement).
    rt.update(|s, tx| {
        s.show_a = false;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    rt.core_mut().trim_after_view_close();
    assert!(
        !rt.core().text.has_retired_paragraphs(),
        "second mounted view must keep shared ParagraphLayout pinned"
    );

    // Close view B and trigger post-close cold trim: now unpinned -> retires incrementally.
    rt.update(|s, tx| {
        s.show_b = false;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    rt.core_mut().trim_after_view_close();
    assert!(
        rt.core().text.has_retired_paragraphs(),
        "closing the final viewer must enqueue incremental retirement"
    );
    let mut steps = 0usize;
    while rt.core().text.has_retired_paragraphs() {
        rt.frame(1.0 / 60.0);
        steps += 1;
        assert!(steps < 2_000);
    }
    assert!(!rt.core().text.has_retired_paragraphs());
}

#[test]
fn time_scale_zero_preserves_text_fill_and_drains_retired_paragraphs() {
    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let mut rt = setup_settled_editor(12_000, false);

    // Freeze animation time (`time_scale == 0.0`) and switch immediately to Home.
    rt.update(|s, tx| {
        s.time_scale = Some(0.0);
        s.route = Route::Home;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.time_scale(), 0.0);
    assert!(
        rt.core().text.has_retired_paragraphs(),
        "immediate unmount at time_scale == 0.0 must enqueue incremental retirement"
    );
    assert!(
        rt.animating(),
        "time_scale == 0.0 must keep animating true while retired paragraphs remain"
    );
    assert!(
        rt.text_fill_only_animating(),
        "time_scale == 0.0 must preserve AnimSource::TEXT_FILL for retirement pacing"
    );

    let mut steps = 0usize;
    while rt.core().text.has_retired_paragraphs() {
        rt.frame(1.0 / 60.0);
        steps += 1;
        assert_eq!(rt.time_scale(), 0.0);
        assert!(steps < 2_000);
    }
    assert!(!rt.core().text.has_retired_paragraphs());
    assert!(!rt.animating());
}

#[test]
fn post_frame_cold_trim_enqueuing_retirement_arms_quiet_wakeup_without_dirtying_view() {
    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let mut rt = setup_settled_editor(2_500, false);
    // Touch the editor layout in a second commit so it promotes into protected SLRU (`< 16 MiB`),
    // surviving ordinary `end_commit` when switching to Home and only evicting on `ColdTrim`.
    rt.update(|s, _| s.time_scale = Some(1.0));
    rt.frame(1.0 / 60.0);

    // Switch to Home and request post-frame cold trim; commit finishes settled (`!animating`).
    rt.update(|s, tx| {
        s.route = Route::Home;
        tx.instant();
        tx.request_cold_trim();
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.core().text.has_retired_paragraphs(), "promoted layout stays until post-frame ColdTrim");
    assert!(!rt.animating(), "Home frame settled before post-frame ColdTrim");

    let commits_before = rt.stats.commits;
    assert!(rt.core_mut().apply_pending_cold_trim());
    assert!(
        rt.core().text.has_retired_paragraphs(),
        "post-frame ColdTrim must enqueue evicted large promoted ParagraphLayout"
    );
    assert!(
        rt.animating(),
        "post-frame ColdTrim must wake the frame loop when retirement is enqueued"
    );
    assert!(
        rt.text_fill_only_animating(),
        "post-frame ColdTrim wakeup must report text_fill_only_animating"
    );
    assert!(
        !rt.core().commit.dirty,
        "post-frame ColdTrim wakeup must not mark the view dirty"
    );
    #[cfg(not(target_arch = "wasm32"))]
    assert!(
        rt.core().has_immediate_wake_pending(),
        "post-frame ColdTrim must schedule an immediate wake deadline"
    );

    // Following woken frames drain via `IdleBuildSkip::Skipped` with zero commits or rebuilds.
    let mut drain_frames = 0usize;
    while rt.core().text.has_retired_paragraphs() {
        let paint_before = rt.core().paint_count();
        let skips_before = rt.core().paint.fast.or_init().idle_build_skips;
        rt.frame(1.0 / 60.0);
        drain_frames += 1;
        assert_eq!(rt.stats.commits, commits_before);
        assert_eq!(rt.core().paint_count(), paint_before);
        assert!(
            rt.core().paint.fast.or_init().idle_build_skips > skips_before,
            "woken drain frame {drain_frames} must take IdleBuildSkip::Skipped"
        );
        assert!(drain_frames < 2_000);
    }
    assert!(drain_frames >= 1);
    assert!(!rt.animating());
}

#[test]
fn runtime_frame_with_commit_and_timer_substep_runs_single_retirement_slice_with_zero_fallback() {
    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    // Use 8,000 short unique paragraphs: stays well under the 16 MiB protected SLRU cap while
    // keeping enough records that a single 500 µs active slice cannot drain them all at once.
    let mut rt = setup_settled_editor_doc(make_short_editor_doc(8_000), 8_000, false);
    // Promote into protected SLRU so post-frame ColdTrim enqueues with `stepped_in_frame == false`.
    rt.update(|s, _| s.time_scale = Some(1.0));
    rt.frame(1.0 / 60.0);

    rt.update(|s, tx| {
        s.route = Route::Home;
        tx.instant();
        tx.request_cold_trim();
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.core_mut().apply_pending_cold_trim());
    assert!(rt.core().text.has_retired_paragraphs());
    assert_eq!(rt.core().text.retired_slice_counts(), (0, 0));

    // Trigger a view commit (running `end_commit` inside `Runtime::frame`) while an immediate
    // post-trim timer wake ALSO causes `frame_split` to execute a timer sub-step + final step.
    // `Runtime::frame()` must activate `begin_outer_frame_scope()` so `end_commit()` runs 0
    // fallback slices and the entire outer frame executes strictly 1 retirement slice.
    let commits_before = rt.stats.commits;
    rt.update(|s, _| s.animate_exit = !s.animate_exit);
    rt.frame(1.0 / 60.0);
    assert!(rt.stats.commits > commits_before, "frame must have committed and called end_commit");
    assert!(
        rt.core().text.has_retired_paragraphs(),
        "single active slice must leave remaining records of 8,000-line layout queued"
    );
    assert_eq!(
        rt.core().text.retired_slice_counts(),
        (1, 0),
        "Runtime::frame() with commit + timer sub-step must run exactly 1 frame slice and 0 end_commit fallback slices"
    );

    let mut steps = 0usize;
    while rt.core().text.has_retired_paragraphs() {
        rt.frame(1.0 / 60.0);
        steps += 1;
        if rt.core().text.has_retired_paragraphs() {
            let (frame_slices, fallback_slices) = rt.core().text.retired_slice_counts();
            assert_eq!(fallback_slices, 0, "Runtime::frame() must never run end_commit fallback");
            assert_eq!(frame_slices as usize, 1 + steps);
        }
        assert!(steps < 2_000);
    }
    assert!(!rt.core().text.has_retired_paragraphs());
}

#[test]
fn headless_default_flushes_retired_paragraphs_and_fill_in_one_frame() {
    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let lines = 4_000;
    let mut rt = Runtime::with_text(
        SwitchState {
            route: Route::Editor,
            edit: TextEdit::new(make_editor_doc(lines)),
            animate_exit: false,
            time_scale: None,
        },
        switch_view,
        (400.0, 260.0),
        Env::new(true, 1.0),
        pinned_text(),
    );
    rt.set_system_reduced_motion(false);
    assert!(!rt.core().uses_wall_clock_budgets(), "headless Runtime must disable wall-clock slicing");

    // Frame 0 paints the initial visible band; frame 1 must drain all remaining waiting
    // paragraphs in a single deterministic step regardless of CPU speed.
    rt.frame(0.0);
    let fill_busy = rt.frame(1.0 / 60.0);
    assert!(
        !editor_layout(&rt, "editor").waiting(),
        "headless fill_text must finish all waiting in-reach paragraphs in one frame",
    );
    assert!(
        !fill_busy && rt.animating_reasons().is_empty(),
        "headless fill_text must settle in one frame, got reasons={:?}",
        rt.animating_reasons(),
    );

    // Unmounting the large layout must also flush retired paragraphs in a single frame.
    rt.core_mut().text.end_commit();
    rt.update(|s, tx| {
        s.route = Route::Home;
        tx.instant();
    });
    let swap_busy = rt.frame(1.0 / 60.0);
    assert!(
        !rt.core().text.has_retired_paragraphs(),
        "headless Runtime must not leave retired paragraphs queued across frames",
    );
    assert!(
        !swap_busy && rt.animating_reasons().is_empty(),
        "headless swap away from large layout must settle in one frame, got reasons={:?}",
        rt.animating_reasons(),
    );

    // Live hosts set `wall_start` and keep interactive wall-clock slicing enabled.
    rt.core_mut().wall_start = Some(crate::time::now());
    assert!(rt.core().uses_wall_clock_budgets());
}

#[test]
fn headless_pinned_virtual_list_swap_and_background_rows_settle_in_one_frame() {
    use std::borrow::Cow;
    use crate::{App, AppSpec, el::VirtualFill};

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Which {
        A,
        B,
        C,
    }

    struct ListState {
        which: Which,
        a: Vec<String>,
        b: Vec<String>,
        c: Vec<String>,
        fill: VirtualFill,
    }

    impl ListState {
        fn active(&self) -> (&'static str, &[String]) {
            match self.which {
                Which::A => ("list-a", &self.a),
                Which::B => ("list-b", &self.b),
                Which::C => ("list-c", &self.c),
            }
        }
    }

    fn list_view(s: &ListState, _: &mut Cx<ListState>) -> El {
        let (key, rows) = s.active();
        let list = col()
            .key(key)
            .w(440.0)
            .transition(Transition::none())
            .virtual_rows(
                rows.len(),
                24.0,
                |st: &ListState, i| {
                    let (tag, _) = st.active();
                    Cow::Owned(format!("{tag}-row-{i}"))
                },
                |st: &ListState, i| {
                    let (_, items) = st.active();
                    col()
                        .h(24.0)
                        .w(440.0)
                        .child(text(items[i].as_str()).font(TextStyle::new(13.0, 400.0).lh(18.0)))
                },
            )
            .virtual_fill(s.fill);
        col()
            .key("root")
            .size(480.0, 320.0)
            .child(
                col()
                    .key("swap-b")
                    .size(120.0, 28.0)
                    .on_press(|st: &mut ListState| st.which = Which::B),
            )
            .child(
                col()
                    .key("scroller")
                    .size(460.0, 280.0)
                    .scroll(ScrollSpec { stick_bottom: true })
                    .child(list),
            )
    }

    fn make_rows(tag: &str, n: usize) -> Vec<String> {
        (0..n).map(|i| format!("{tag} message {i:04} pinned to end")).collect()
    }
    fn init_state(fill: VirtualFill) -> ListState {
        ListState {
            which: Which::A,
            a: make_rows("alpha", 200),
            b: make_rows("beta", 200),
            c: Vec::new(),
            fill,
        }
    }
    fn init_eager() -> ListState { init_state(VirtualFill::Eager) }
    fn init_lazy() -> ListState { init_state(VirtualFill::Lazy) }
    fn init_budgeted() -> ListState { init_state(VirtualFill::Budgeted) }

    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    for (fill, init_fn) in [
        (VirtualFill::Eager, init_eager as fn() -> ListState),
        (VirtualFill::Lazy, init_lazy as fn() -> ListState),
        (VirtualFill::Budgeted, init_budgeted as fn() -> ListState),
    ] {
        let app = App::new(AppSpec::new("pinned-list-swap", (480.0, 320.0), init_fn, list_view));
        let handle = app.handle();
        let mut rt = app.headless_runtime((480.0, 320.0), Env::new(true, 1.0));
        assert!(!rt.core().uses_wall_clock_budgets());

        // Settle list A, then swap to list B.
        rt.frame(0.0);
        for _ in 0..16 {
            if !rt.frame(1.0 / 60.0) {
                break;
            }
        }
        assert!(!rt.animating(), "fill={fill:?} initial A: {:?}", rt.animating_reasons());

        let assert_settles = |rt: &mut Runtime<ListState>, label: &str| {
            let mut busy = rt.frame(1.0 / 60.0);
            if fill != VirtualFill::Budgeted {
                assert!(
                    !busy && rt.animating_reasons().is_empty(),
                    "fill={fill:?} {label} must settle in 1 frame, got busy={busy} reasons={:?}",
                    rt.animating_reasons(),
                );
                return;
            }
            // `VirtualFill::Budgeted` intentionally mounts offscreen overscan across deterministic
            // point-budgeted frames; it must never stay busy on wall-clock `text-fill`.
            let mut extra = 0usize;
            while busy {
                assert_eq!(
                    rt.animating_reasons(),
                    vec!["virtual-fill"],
                    "fill={fill:?} {label} unexpected animating reason",
                );
                extra += 1;
                assert!(extra <= 12, "fill={fill:?} {label} did not settle within 12 frames");
                busy = rt.frame(1.0 / 60.0);
            }
            assert!(rt.animating_reasons().is_empty());
        };

        rt.update(|s, tx| {
            s.which = Which::B;
            tx.instant();
        });
        assert_settles(&mut rt, "swap A->B");

        // Swap to empty list C, then deliver rows from a background handle with no input.
        rt.update(|s, tx| {
            s.which = Which::C;
            tx.instant();
        });
        let busy_c_empty = rt.frame(1.0 / 60.0);
        assert!(
            !busy_c_empty && rt.animating_reasons().is_empty(),
            "fill={fill:?} swap B->C(empty) must settle in 1 frame, got busy={busy_c_empty} reasons={:?}",
            rt.animating_reasons(),
        );

        let bg_rows: Vec<String> = (0..200)
            .map(|i| format!("gamma message {i:04} delivered in background"))
            .collect();
        handle.update(move |s, _| {
            s.c = bg_rows;
        });
        assert_settles(&mut rt, "background delivery into pinned list C");
    }
}
