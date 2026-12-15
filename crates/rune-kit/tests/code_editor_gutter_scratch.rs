#![allow(unsafe_code)]
//! Counting-allocator regression test for `CodeEditor` gutter measurement on open leaving
//! multi-MiB Parley `LayoutContext` scratch behind to release during subsequent typing (#7672).

#[global_allocator]
static ALLOC: procwatch::alloc::Counting = procwatch::alloc::Counting::system();

use std::sync::Mutex;

use rune::{Cx, El, Env, Ime, Runtime, TextEdit, col, el, text};
use rune_kit::{CodeEditor, Kit};

/// Serialise heap measurements across tests sharing the process-wide counting allocator.
static SERIAL: Mutex<()> = Mutex::new(());

fn heap() -> procwatch::alloc::Heap {
    procwatch::alloc::heap().unwrap_or_default()
}

fn kib(bytes: i64) -> f64 {
    bytes as f64 / 1024.0
}

struct AppState {
    code: Option<TextEdit>,
    wrap: bool,
    width: Option<f32>,
}

fn view(s: &AppState, cx: &mut Cx<AppState>) -> El {
    let k = Kit::neutral(cx.system_dark());
    match &s.code {
        Some(edit) => col().key("editor-host").w_full().h_full().child(
            CodeEditor::new(edit)
                .label("Code")
                .line_numbers(true)
                .wrap(s.wrap)
                .width(s.width)
                .height(500.0)
                .on_edit_opt(|s: &mut AppState| s.code.as_mut())
                .build(&k)
                .key("ed"),
        ),
        None => col()
            .key("start-page")
            .w_full()
            .h_full()
            .center()
            .child(text("No file open").key("title"))
            .child(el().key("hint").child(text("Idle"))),
    }
}

fn settle_exits(rt: &mut Runtime<AppState>) {
    for _ in 0..120 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
}

fn run_open_type_close_check(label: &str, mut doc: String, wrap: bool, width: Option<f32>) {
    // Reserve headroom so 8 single-byte insertions never trigger a whole-document String realloc.
    doc.reserve(64);
    let initial_len = doc.len();

    let mut rt = Runtime::new(AppState { code: None, wrap, width }, view, (900.0, 640.0), Env::new(true, 1.0));
    rt.frame(0.0);
    settle_exits(&mut rt);
    rt.rest();
    let baseline = heap();

    let mut edit = TextEdit::new(doc);
    edit.set_caret(0);
    rt.update(|s, _| s.code = Some(edit));
    rt.frame(1.0 / 60.0);
    if wrap && width.is_none() {
        // Settle the single layout-feedback commit for flex-width wrapped open.
        rt.frame(1.0 / 60.0);
    }

    // Focus the editor input right after open (before any quiet-commit window elapses).
    let input_rect = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("input"))
        .expect("code editor input element")
        .rect;
    rt.pointer_down(input_rect[0] + 4.0, input_rect[1] + 4.0);
    rt.pointer_up(input_rect[0] + 4.0, input_rect[1] + 4.0);
    rt.frame(1.0 / 60.0);
    // Settle idle animation frames (non-commit frames do not advance quiet-commit counters).
    settle_exits(&mut rt);

    let mut prev_live = heap().live;
    let mut max_edit_drop = 0i64;
    for step in 0..8 {
        rt.ime(Ime::Commit("x".into()));
        rt.frame(1.0 / 60.0);
        let now = heap().live;
        let drop_bytes = prev_live.saturating_sub(now);
        max_edit_drop = max_edit_drop.max(drop_bytes);
        assert!(
            drop_bytes <= 256 * 1024,
            "{label}: edit step {step} dropped {:.1} KiB (> 256 KiB), indicating deferred open scratch release",
            kib(drop_bytes),
        );
        prev_live = now;
    }

    let after_len = rt.state.code.as_ref().expect("open editor").text.len();
    assert_eq!(after_len, initial_len + 8, "{label}: all 8 edits must commit");

    // Close editor, settle, and rest cleanly.
    rt.update(|s, _| s.code = None);
    rt.frame(1.0 / 60.0);
    settle_exits(&mut rt);
    rt.rest();
    let rested = heap();
    eprintln!(
        "{label}: baseline={:.1} KiB max_edit_drop={:.1} KiB rested_delta={:+.1} KiB layouts={}",
        kib(baseline.live),
        kib(max_edit_drop),
        kib(rested.live - baseline.live),
        rt.text.cached_layout_count(),
    );
    assert!(
        rested.live - baseline.live <= 8 * 1024 * 1024,
        "{label}: post-close rt.rest() retained {:.1} KiB above baseline",
        kib(rested.live - baseline.live),
    );
}

#[test]
fn code_editor_open_gutter_leaves_no_deferred_scratch_during_typing() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());

    // 1. >= 2 MiB multi-line document.
    let mut multiline = String::with_capacity(2 * 1024 * 1024 + 256);
    for i in 0..34_000 {
        multiline.push_str("let value_");
        multiline.push_str(&i.to_string());
        multiline.push_str(": usize = compute_streaming_gutter_metric(alpha, beta);\n");
    }
    assert!(multiline.len() >= 2 * 1024 * 1024);
    run_open_type_close_check("multiline_2mib", multiline, false, Some(720.0));

    // 2. 512 KiB single-line fixture placed in the middle (outside both the initial viewport/head
    // and ParagraphLayout's eager bottom 24-line tail so editor body shaping stays lazy and
    // isolates gutter open measurement of the 512 KiB single line).
    let mut single_line = String::with_capacity(512 * 1024 + 8192);
    for i in 0..64 {
        single_line.push_str("let header_line_");
        single_line.push_str(&i.to_string());
        single_line.push_str(" = 0usize;\n");
    }
    let line_start = single_line.len();
    while single_line.len() - line_start < 512 * 1024 {
        single_line.push_str("const FIELD_TOKEN_0123456789: u64 = 0xDEAD_BEEF; ");
    }
    single_line.truncate(line_start + 512 * 1024);
    single_line.push('\n');
    for i in 0..64 {
        single_line.push_str("let footer_line_");
        single_line.push_str(&i.to_string());
        single_line.push_str(" = 0usize;\n");
    }
    run_open_type_close_check("single_line_512kib", single_line, false, Some(720.0));
}

#[test]
fn code_editor_flex_wrapped_open_leaves_no_deferred_scratch_during_typing() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());

    // Flex-width wrapped (wrap(true), width(None)) multi-line fixture with long wrapping lines.
    let mut wrapped = String::with_capacity(1_600_000);
    for i in 0..14_000 {
        wrapped.push_str("let wrapped_metric_");
        wrapped.push_str(&i.to_string());
        wrapped.push_str(
            ": usize = compute_flex_wrapped_gutter_alignment(alpha_token, beta_token, gamma_token, delta_token);\n",
        );
    }
    assert!(wrapped.len() >= 1024 * 1024);
    run_open_type_close_check("flex_wrapped_multiline", wrapped, true, None);
}
