#![cfg(feature = "code-editor")]
#![forbid(unsafe_code)]
//! Counting-allocator & gauge regression test for `CodeEditor` gutter superblock reuse,
//! `WrapRowsScratch` pooling, `SYNTAX_GAUGE` / `WRAP_ROWS_BUDGET` (`512 KiB`),
//! `GutterPlanCache <= 256 KiB`, and post-`rest()` zeroing across `Ime::Commit("x")`,
//! `Enter`, and `Backspace` (#7683).

#[global_allocator]
static ALLOC: procwatch::alloc::Counting = procwatch::alloc::Counting::system();

use std::sync::Mutex;

use rune::{Cx, El, Env, Ime, Key, KeyEvent, Mods, Runtime, TextEdit, col, el, text};
use rune_kit_core::{CodeEditor, Kit};

const WRAP_ROWS_BUDGET: i64 = 512 * 1024;
const PLAN_CACHE_BUDGET: i64 = 256 * 1024;

static SERIAL: Mutex<()> = Mutex::new(());

fn heap() -> procwatch::alloc::Heap {
    procwatch::alloc::heap().unwrap_or_default()
}

fn syntax_gauge_bytes() -> i64 {
    procwatch::gauges()
        .into_iter()
        .find(|&(name, _)| name == "rune.kit.syntax")
        .map_or(0, |(_, bytes)| bytes)
}

struct AppState {
    code: Option<TextEdit>,
}

fn view(s: &AppState, cx: &mut Cx<AppState>) -> El {
    let k = Kit::neutral(cx.system_dark());
    match &s.code {
        Some(edit) => col().key("editor-host").w_full().h_full().child(
            CodeEditor::new(edit)
                .label("Code")
                .line_numbers(true)
                .wrap(false)
                .auto_indent(false)
                .caret_blink(false)
                .width(Some(720.0))
                .height(500.0)
                .on_edit_opt(|s: &mut AppState| s.code.as_mut())
                .build(&k)
                .key("ed"),
        ),
        None => col()
            .key("empty-host")
            .w_full()
            .h_full()
            .center()
            .child(text("Closed").key("title"))
            .child(el().key("hint").child(text("Idle"))),
    }
}

fn settle(rt: &mut Runtime<AppState>) {
    for _ in 0..120 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
}

fn focus_editor_at(rt: &mut Runtime<AppState>, caret_byte: usize) {
    let input_rect = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("input"))
        .expect("code editor input element")
        .rect;
    rt.pointer_down(input_rect[0] + 4.0, input_rect[1] + 4.0);
    rt.pointer_up(input_rect[0] + 4.0, input_rect[1] + 4.0);
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| {
        if let Some(ed) = s.code.as_mut() {
            ed.set_caret(caret_byte);
        }
    });
    rt.frame(1.0 / 60.0);
    settle(rt);
}

fn uniform_gutter_bytes(lines: usize) -> usize {
    let mut total = 0usize;
    let mut cur = 1usize;
    let mut digits = 1usize;
    let mut tier_end = 10usize;
    while cur <= lines {
        let end = lines.min(tier_end - 1);
        total += (end - cur + 1) * (digits + 1);
        cur = end + 1;
        digits += 1;
        tier_end = tier_end.saturating_mul(10);
    }
    total.saturating_sub(1)
}

fn make_doc(lines: usize) -> String {
    let mut s = String::with_capacity(lines * 56 + 256);
    for i in 0..lines {
        s.push_str("let entry_");
        s.push_str(&i.to_string());
        s.push_str(": usize = compute_gutter_row_value(alpha, beta);");
        if i + 1 < lines {
            s.push('\n');
        }
    }
    // Headroom so test edits never trigger whole-document String reallocation.
    s.reserve(256);
    s
}

fn run_typing_enter_backspace_cycle(label: &str, lines: usize, caret_at: usize, expect_plan_cached: bool) {
    let doc = make_doc(lines);
    let initial_len = doc.len();

    let mut rt = Runtime::new(AppState { code: None }, view, (900.0, 640.0), Env::new(true, 1.0));
    rt.frame(0.0);
    settle(&mut rt);
    rt.rest();
    let baseline_live = heap().live;
    if procwatch::gauges_enabled() {
        assert_eq!(syntax_gauge_bytes(), 0, "{label}: baseline SYNTAX_GAUGE must start at 0");
    }

    rt.update(|s, _| s.code = Some(TextEdit::new(doc)));
    rt.frame(1.0 / 60.0);
    focus_editor_at(&mut rt, caret_at);

    if procwatch::gauges_enabled() {
        let open_gauge = syntax_gauge_bytes();
        assert!(
            open_gauge > 0 && open_gauge <= WRAP_ROWS_BUDGET,
            "{label}: open SYNTAX_GAUGE {open_gauge} must be in (0, {WRAP_ROWS_BUDGET}]",
        );
    }

    // Warm one edit and settle so WrapRowsScratch and caret-follow TEXT_FILL finish first.
    rt.ime(Ime::Commit("x".into()));
    rt.frame(1.0 / 60.0);
    settle(&mut rt);
    let steady_live = heap().live;

    for step in 0..5 {
        rt.ime(Ime::Commit("x".into()));
        rt.frame(1.0 / 60.0);
        if procwatch::gauges_enabled() {
            let g = syntax_gauge_bytes();
            assert!(
                g > 0 && g <= WRAP_ROWS_BUDGET,
                "{label}: commit step {step} SYNTAX_GAUGE {g} exceeded WRAP_ROWS_BUDGET ({WRAP_ROWS_BUDGET})",
            );
        }
    }
    let after_commits_live = heap().live;
    let commit_growth = after_commits_live - steady_live;
    let growth_cap = if expect_plan_cached { PLAN_CACHE_BUDGET + 512 * 1024 } else { 512 * 1024 };
    assert!(
        commit_growth <= growth_cap,
        "{label}: repeated Ime::Commit grew live heap by {commit_growth} B (> {growth_cap} B)",
    );

    // Enter (+1 newline) then Backspace (-1 newline).
    let before_enter_len = rt.state.code.as_ref().expect("open editor").text.len();
    assert_eq!(before_enter_len, initial_len + 6);

    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    let after_enter_len = rt.state.code.as_ref().expect("open editor").text.len();
    assert_eq!(after_enter_len, before_enter_len + 1, "{label}: Enter must insert one newline");
    if procwatch::gauges_enabled() {
        let g = syntax_gauge_bytes();
        assert!(g > 0 && g <= WRAP_ROWS_BUDGET, "{label}: Enter SYNTAX_GAUGE {g} exceeded budget");
    }

    rt.key(KeyEvent { key: Key::Backspace, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    let after_bs_len = rt.state.code.as_ref().expect("open editor").text.len();
    assert_eq!(after_bs_len, before_enter_len, "{label}: Backspace must delete the newline");
    if procwatch::gauges_enabled() {
        let g = syntax_gauge_bytes();
        assert!(g > 0 && g <= WRAP_ROWS_BUDGET, "{label}: Backspace SYNTAX_GAUGE {g} exceeded budget");
    }

    // Close editor, settle, and rest: SYNTAX_GAUGE and pooled scratch must zero cleanly.
    rt.update(|s, _| s.code = None);
    rt.frame(1.0 / 60.0);
    settle(&mut rt);
    rt.rest();
    if procwatch::gauges_enabled() {
        assert_eq!(syntax_gauge_bytes(), 0, "{label}: post-rest() SYNTAX_GAUGE must be 0");
    }
    let rested_delta = heap().live - baseline_live;
    assert!(
        rested_delta <= 4 * 1024 * 1024,
        "{label}: post-rest() live delta {rested_delta} B exceeded 4 MiB",
    );
}

#[test]
fn code_editor_gutter_typing_reuses_scratch_respects_budgets_and_zeroes_on_rest() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());

    // 1. Tier 2 large document (50,000 lines > 21,845 Tier 2 cutoff; uniform gutter text = 288,893 B > 256 KiB).
    assert!(
        uniform_gutter_bytes(50_000) > PLAN_CACHE_BUDGET as usize,
        "50,000-line uniform gutter must exceed 256 KiB plan cache cap",
    );
    run_typing_enter_backspace_cycle("tier2_50k_start_251", 50_000, 251, false);
    run_typing_enter_backspace_cycle("tier2_50k_middle", 50_000, 50_000 * 28, false);

    // 2. Tier 1 cacheable GutterPlanCache document (2,000 lines; plan <= 256 KiB).
    assert!(uniform_gutter_bytes(2_000) < PLAN_CACHE_BUDGET as usize);
    run_typing_enter_backspace_cycle("tier1_2k_plan_cache", 2_000, 128, true);
}
