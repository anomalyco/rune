#![cfg(feature = "syntax")]

use std::rc::Rc;

use rune::{Color, ColorSpan, Cx, El, Env, Ime, PaintCommand, Runtime, SharedSpans, Span, TextEdit, col};

use super::highlight::session_cache::{
    editor_syntax_cache_stats, peek_editor_spans, resolve_editor_spans, rest_editor_syntax_cache,
    trim_editor_syntax_cache,
};
use super::*;
use crate::Kit;
use crate::syntax::{SYNTAX_GAUGE, Syntax, SyntaxSession, SyntaxTheme};

fn make_large_tex(lines: usize) -> String {
    let mut s = String::with_capacity(lines * 64);
    for i in 0..lines {
        match i % 5 {
            0 => s.push_str(&format!("\\section{{Chapter {i}: Incremental Analysis}} % heading note {i}\n")),
            1 => s.push_str(&format!("\\textbf{{Bold paragraph {i}}} with $x_{{{i}}} = \\alpha + {i}$\n")),
            2 => s.push_str(&format!("\\begin{{equation}} y_{{{i}}} = {i} \\cdot \\beta \\end{{equation}}\n")),
            3 => s.push_str(&format!("% explanatory comment line number {i} referencing \\command\n")),
            _ => s.push_str(&format!("\\emph{{Itemized entry {i}}} with cross reference \\ref{{eq:{i}}}.\n")),
        }
    }
    s
}

fn cold_session_color_spans(lang: &str, src: &str, theme: &SyntaxTheme) -> Vec<ColorSpan> {
    let mut session = SyntaxSession::new(Some(lang), src);
    session.flush();
    let mut out = Vec::new();
    let mut line_hl = Vec::new();
    let mut byte_off = 0usize;
    for line in 0..session.line_count() {
        if session.line_highlights_into(line, &mut line_hl) == Some(crate::syntax::LineStatus::Ready)
            && !line_hl.is_empty()
        {
            theme.append_color_spans(&line_hl, byte_off, &mut out);
        }
        let len = session.line_text(line).map_or(0, str::len);
        let term = session.line_ending(line).map_or(0, crate::syntax::LineEnding::len_bytes);
        byte_off += len + term;
    }
    out
}

fn cold_session_weighted_spans(lang: &str, src: &str, theme: &SyntaxTheme) -> Vec<Span> {
    let mut session = SyntaxSession::new(Some(lang), src);
    session.flush();
    let mut out = rune::text::CertifiedSpans::new();
    let mut line_hl = Vec::new();
    let mut byte_off = 0usize;
    for line in 0..session.line_count() {
        if session.line_highlights_into(line, &mut line_hl) == Some(crate::syntax::LineStatus::Ready)
            && !line_hl.is_empty()
        {
            theme.append_certified_spans(&line_hl, byte_off, &mut out);
        }
        let len = session.line_text(line).map_or(0, str::len);
        let term = session.line_ending(line).map_or(0, crate::syntax::LineEnding::len_bytes);
        byte_off += len + term;
    }
    out.into_vec()
}

fn resolve_until_settled(edit: &TextEdit, lang: &str, theme: &SyntaxTheme, active_line: usize) -> (SharedSpans, usize) {
    let mut ticks = 0usize;
    loop {
        let (spans, pending) = resolve_editor_spans(edit, lang, theme, active_line);
        ticks += 1;
        if pending.is_none() {
            return (spans, ticks);
        }
        assert!(ticks < 64, "incremental highlighting must converge in bounded ticks");
    }
}

#[test]
fn large_tex_full_range_coloring_and_bulk_delete_undo_redo_cycle() {
    std::thread::spawn(|| {
        rest_editor_syntax_cache();
        let src = make_large_tex(8_500);
        assert!(src.len() > 410_000, "8.5k line .tex fixture must comfortably exceed 410 KB");
        let theme = SyntaxTheme::neutral(true);
        let mut edit = TextEdit::new(&src);

        // Initial load bounds work per build and settles across continuation ticks.
        let (first_spans, first_pending) = resolve_editor_spans(&edit, "tex", &theme, 0);
        assert!(first_spans.is_color_shared(), "unweighted theme must emit compact ColorShared");
        assert!(first_pending.is_some(), "8.5k lines at line 0 must yield continuation tick");
        assert!(
            edit.line_range(0).any(|b| first_spans.color_at(b).is_some()),
            "line 0 must be colored on the first frame"
        );

        let (settled, extra_ticks) = resolve_until_settled(&edit, "tex", &theme, 0);
        assert!(extra_ticks >= 1);
        assert!(settled.is_color_shared());
        let last_line = edit.line_range(8_495);
        assert!(
            last_line.clone().any(|b| settled.color_at(b).is_some()),
            "lines far beyond 128 KiB must be colored once settled"
        );
        let settled_rc = Rc::clone(settled.as_color_shared().expect("ColorShared"));

        // SelectAll -> Delete -> Undo -> Redo -> Undo preserves exact Rc<[ColorSpan]> in O(1).
        edit.set_selection(0, edit.text.len());
        edit.insert("");
        assert!(edit.text.is_empty());
        let (empty_spans, empty_pending) = resolve_editor_spans(&edit, "tex", &theme, 0);
        assert!(empty_spans.is_empty() && empty_pending.is_none());

        edit.undo();
        assert_eq!(edit.text.len(), src.len());
        let (undone, undone_pending) = resolve_editor_spans(&edit, "tex", &theme, 0);
        assert!(undone_pending.is_none(), "Undo bulk restore must settle immediately");
        assert!(
            Rc::ptr_eq(undone.as_color_shared().expect("ColorShared"), &settled_rc),
            "Ctrl+A -> Delete -> Ctrl+Z must swap back cached ColorShared in O(1)"
        );

        edit.redo();
        let (redone, redone_pending) = resolve_editor_spans(&edit, "tex", &theme, 0);
        assert!(redone.is_empty() && redone_pending.is_none());

        edit.undo();
        let (undone2, undone2_pending) = resolve_editor_spans(&edit, "tex", &theme, 0);
        assert!(undone2_pending.is_none());
        assert!(
            Rc::ptr_eq(undone2.as_color_shared().expect("ColorShared"), &settled_rc),
            "repeated Redo -> Undo must still reuse cached ColorShared zero-copy"
        );

        // Runtime continuation ticks settle a live CodeEditor without stalling or leaking wakes.
        struct S {
            code: TextEdit,
        }
        fn view(s: &S, _: &mut Cx<S>) -> El {
            let k = Kit::neutral(true);
            CodeEditor::new(&s.code)
                .language("tex")
                .width(Some(420.0))
                .height(240.0)
                .on_edit(|s: &mut S| &mut s.code)
                .build(&k)
        }
        rest_editor_syntax_cache();
        let mut rt = Runtime::new(S { code: TextEdit::new(&src) }, view, (460.0, 280.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let mut frames = 0usize;
        let mut needs_more = true;
        let mut settled_spans = None;
        while needs_more && frames < 8 {
            needs_more = rt.frame(1.0 / 60.0);
            frames += 1;
            if let Some((spans, true)) = peek_editor_spans(&rt.state.code, "tex", &theme) {
                settled_spans = Some(spans);
                break;
            }
        }
        let final_spans = settled_spans
            .or_else(|| peek_editor_spans(&rt.state.code, "tex", &theme).and_then(|(s, ok)| ok.then_some(s)))
            .expect("runtime continuation ticks must finish full document within 8 frames");
        assert!(last_line.clone().any(|b| final_spans.color_at(b).is_some()));
        // Background `TEXT_FILL` shaping is wall-clock budgeted (1.5 ms/frame), so debug builds
        // may take more frames after syntax highlighting has settled to reach full idle, while
        // no unrelated animation source may remain active.
        while needs_more && frames < 512 {
            assert!(
                rt.text_fill_only_animating(),
                "only AnimSource::TEXT_FILL may keep CodeEditor animating after syntax settles",
            );
            needs_more = rt.frame(1.0 / 60.0);
            frames += 1;
        }
        assert!(!needs_more, "CodeEditor continuation and shaping ticks must settle to idle cleanly");
        assert!(rt.wake_deadline().is_none(), "settled CodeEditor must not leak pending wake deadlines");

        // Rapid back-to-back edits while a large file has pending lines must preserve trailing suffix colors.
        let mut rapid = TextEdit::new(&src);
        let _ = resolve_until_settled(&rapid, "tex", &theme, 0);
        rapid.set_caret(0);
        rapid.insert("\\begin{verbatim}\n");
        let (mid1, pend1) = resolve_editor_spans(&rapid, "tex", &theme, 0);
        assert!(pend1.is_some(), "unclosed verbatim at top of 8.5k lines stays pending after first step");
        assert!(
            rapid.line_range(8_496).any(|b| mid1.color_at(b).is_some()),
            "trailing suffix must retain shifted colors while pending"
        );
        rapid.set_caret(rapid.line_range(1).start);
        rapid.insert("x");
        let (mid2, pend2) = resolve_editor_spans(&rapid, "tex", &theme, 0);
        assert!(pend2.is_some(), "editing inside open verbatim remains pending");
        assert!(
            rapid.line_range(8_496).any(|b| mid2.color_at(b).is_some()),
            "back-to-back edit while pending must preserve trailing suffix colors"
        );
        rapid.set_caret(0);
        rapid.insert("% ");
        let (mid3, _) = resolve_editor_spans(&rapid, "tex", &theme, 0);
        assert!(
            rapid.line_range(8_496).any(|b| mid3.color_at(b).is_some()),
            "early convergence after commenting out verbatim must preserve trailing suffix colors"
        );

        rest_editor_syntax_cache();
    })
    .join()
    .unwrap();
}

#[test]
fn caret_move_reuses_color_shared_and_fallbacks_preserve_colors() {
    std::thread::spawn(|| {
        rest_editor_syntax_cache();
        let theme = SyntaxTheme::neutral(true);
        let mut edit = TextEdit::new("\\section{Intro}\n% comment\n\\textbf{Body}\n\\emph{Tail}");

        let (s0, p0) = resolve_editor_spans(&edit, "latex", &theme, 0);
        assert!(p0.is_none());
        assert!(s0.is_color_shared());

        // Caret moves across lines return the exact same Rc<[ColorSpan]> zero-copy.
        edit.set_caret(edit.line_range(2).start + 3);
        let (s1, p1) = resolve_editor_spans(&edit, "tex", &theme, 2);
        assert!(p1.is_none());
        assert!(
            s1.ptr_eq(&s0),
            "caret move and canonical alias (latex/tex) must share ColorShared zero-copy"
        );

        // Direct out-of-band same-length mutation to `pub TextEdit.text` must invalidate stale spans.
        let mut mutated = edit.clone();
        let orig_len = mutated.text.len();
        mutated.text = "% ".to_owned() + &"a".repeat(orig_len - 2);
        assert_eq!(mutated.text.len(), orig_len);
        assert_eq!(mutated.content_revision(), edit.content_revision());
        let (s_mut, p_mut) = resolve_editor_spans(&mutated, "tex", &theme, 0);
        assert!(p_mut.is_none());
        assert!(!s_mut.ptr_eq(&s0), "direct same-length TextEdit.text overwrite must not reuse stale spans");

        // Verify CodeEditor paints syntax colors across plain direct-display, concealed folds,
        // active IME preedit, and merged extra_spans.
        struct S {
            code: TextEdit,
            extra: Vec<Span>,
        }
        let line2 = edit.line_range(2);
        let kw_color = s0
            .as_color_spans()
            .expect("ColorShared")
            .iter()
            .find(|sp| (sp.start as usize) >= line2.start && (sp.end as usize) <= line2.end)
            .expect("line 2 must have a syntax color span")
            .color;
        let extra_color = Color::p3(0.95, 0.3, 0.15);
        fn view(s: &S, _: &mut Cx<S>) -> El {
            let k = Kit::neutral(true);
            let mut ed = CodeEditor::new(&s.code)
                .language("tex")
                .syntax_theme(SyntaxTheme::neutral(true))
                .width(Some(360.0))
                .height(180.0)
                .on_edit(|s: &mut S| &mut s.code);
            if !s.extra.is_empty() {
                ed = ed.spans(s.extra.clone());
            }
            ed.build(&k)
        }
        let has_color = |snap: &rune::FrameSnapshot, target: Color| {
            snap.commands.iter().any(|cmd| matches!(cmd, PaintCommand::Text(run) if run.color == target))
        };

        let mut rt = Runtime::new(
            S { code: edit.clone(), extra: Vec::new() },
            view,
            (400.0, 220.0),
            Env::new(true, 1.0),
        );
        let snap_plain = rt.frame_snapshot(0.0).snapshot;
        assert!(has_color(&snap_plain, kw_color), "plain direct-display CodeEditor must paint syntax color");

        // Concealed range (fold fallback) still maps ColorShared spans through DisplayMap.
        let hide = rt.state.code.line_range(1).start..rt.state.code.line_range(2).start;
        rt.update(|s, _| s.code.set_concealed([hide]));
        let snap_fold = rt.frame_snapshot(1.0 / 60.0).snapshot;
        assert!(has_color(&snap_fold, kw_color), "folded CodeEditor must preserve syntax colors");

        // Active IME preedit still maps ColorShared spans cleanly.
        rt.update(|s, _| {
            s.code.clear_concealed();
            s.code.set_caret(0);
        });
        rt.frame(1.0 / 60.0);
        let input_rect = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("input")).unwrap().rect;
        rt.pointer_down(input_rect[0] + 4.0, input_rect[1] + 4.0);
        rt.pointer_up(input_rect[0] + 4.0, input_rect[1] + 4.0);
        rt.frame(1.0 / 60.0);
        rt.ime(Ime::Preedit("pre".into(), Some((3, 3)), Vec::new()));
        let snap_ime = rt.frame_snapshot(1.0 / 60.0).snapshot;
        assert!(has_color(&snap_ime, kw_color), "IME preedit fallback must preserve syntax colors");
        rt.ime(Ime::Commit(String::new()));

        // Extra spans merge cleanly with ColorShared syntax spans.
        rt.update(|s, _| s.extra = vec![Span::new(0, 4).color(extra_color)]);
        let snap_extra = rt.frame_snapshot(1.0 / 60.0).snapshot;
        assert!(has_color(&snap_extra, extra_color), "extra_spans override must paint on top of syntax");

        rest_editor_syntax_cache();
    })
    .join()
    .unwrap();
}

#[test]
fn incremental_interior_edits_match_cold_session_for_unweighted_and_weighted_themes() {
    std::thread::spawn(|| {
        rest_editor_syntax_cache();
        let unweighted = SyntaxTheme::neutral(true);
        let weighted = SyntaxTheme::neutral(true).with_weight(Syntax::Keyword, 700.0);
        let initial = make_large_tex(120);

        let check_parity = |edit: &TextEdit, theme: &SyntaxTheme, label: &str| {
            let line = edit.line_of_byte(edit.focus);
            let (got, _) = resolve_until_settled(edit, "tex", theme, line);
            if !theme.has_weights() {
                let want = cold_session_color_spans("tex", &edit.text, theme);
                let got_slice = got.as_color_spans().unwrap_or(&[]);
                assert_eq!(got_slice, want.as_slice(), "ColorSpan parity mismatch after {label}");
            } else {
                let want = cold_session_weighted_spans("tex", &edit.text, theme);
                assert_eq!(got.as_slice(), want.as_slice(), "weighted Span parity mismatch after {label}");
            }
        };

        for (theme, mode) in [(&unweighted, "color"), (&weighted, "weighted")] {
            let mut edit = TextEdit::new(&initial);
            check_parity(&edit, theme, &format!("{mode}: initial"));

            // 1. Single-char edit in interior line 50.
            let l50 = edit.line_range(50);
            edit.set_caret(l50.start + 4);
            edit.insert("X");
            check_parity(&edit, theme, &format!("{mode}: single-char"));

            // 2. Multiline newline insert and join-delete.
            let l60 = edit.line_range(60);
            edit.set_caret(l60.start + 5);
            edit.insert("\n\\emph{split}\n");
            check_parity(&edit, theme, &format!("{mode}: multiline-insert"));

            let del_start = edit.line_range(60).end;
            let del_end = edit.line_range(62).start;
            edit.set_selection(del_start, del_end);
            edit.insert("");
            check_parity(&edit, theme, &format!("{mode}: multiline-delete"));

            // 3. Comment delimiter `%` toggle on line 40.
            let l40_start = edit.line_range(40).start;
            edit.set_caret(l40_start);
            edit.insert("% ");
            check_parity(&edit, theme, &format!("{mode}: comment-open"));
            edit.set_selection(l40_start, l40_start + 2);
            edit.insert("");
            check_parity(&edit, theme, &format!("{mode}: comment-close"));

            // 4. Multi-line `\begin{verbatim}` / `\end{verbatim}` delimiter open & close.
            let l36_start = edit.line_range(36).start;
            edit.set_caret(l36_start);
            edit.insert("\\end{verbatim}\n");
            check_parity(&edit, theme, &format!("{mode}: verbatim-end-inserted"));
            let l30_start = edit.line_range(30).start;
            edit.set_caret(l30_start);
            edit.insert("\\begin{verbatim}\n");
            check_parity(&edit, theme, &format!("{mode}: verbatim-open"));
            let open_end = edit.line_range(30).end + 1;
            edit.set_selection(l30_start, open_end);
            edit.insert("");
            check_parity(&edit, theme, &format!("{mode}: verbatim-close"));
        }

        rest_editor_syntax_cache();
    })
    .join()
    .unwrap();
}

#[test]
fn syntax_gauge_returns_to_zero_on_rest_and_drops_prev_on_trim() {
    std::thread::spawn(|| {
        crate::syntax::rest_syntax_cache();
        super::highlight::rest_span_cache();
        rest_editor_syntax_cache();
        assert_eq!(editor_syntax_cache_stats(), (0, 0, 0, 0));

        let theme = SyntaxTheme::neutral(true);
        let mut e1 = TextEdit::new(&make_large_tex(300));
        let mut e2 = TextEdit::new(&make_large_tex(200));

        let _ = resolve_until_settled(&e1, "tex", &theme, 0);
        // Trigger a bulk delete so `prev` snapshot is populated for e1.
        e1.set_selection(0, e1.text.len());
        e1.insert("");
        let _ = resolve_editor_spans(&e1, "tex", &theme, 0);
        let _ = resolve_until_settled(&e2, "tex", &theme, 0);

        let (count, pool_bytes, meta_bytes, prev_count) = editor_syntax_cache_stats();
        assert_eq!(count, 2, "two distinct models pooled");
        assert!(pool_bytes > 0 && meta_bytes > 0);
        assert_eq!(prev_count, 1, "e1 must hold its 1-slot prev undo snapshot");
        assert!(
            SYNTAX_GAUGE.get() >= (pool_bytes + meta_bytes) as i64,
            "SYNTAX_GAUGE must cover both pool sessions and disjoint meta snapshots"
        );

        // Soft trim freezes non-MRU session and drops idle `prev` undo snapshots.
        trim_editor_syntax_cache();
        let (count_after_trim, pool_after_trim, meta_after_trim, prev_after_trim) = editor_syntax_cache_stats();
        assert_eq!(count_after_trim, 2);
        assert_eq!(prev_after_trim, 0, "trim must drop idle prev snapshots");
        assert!(meta_after_trim < meta_bytes, "dropping prev must reduce meta_gauge bytes");
        assert!(pool_after_trim <= pool_bytes, "trim must freeze/shrink pooled sessions");

        // Full rest clears all pooled sessions and sidecar snapshots cleanly to 0.
        rest_editor_syntax_cache();
        assert_eq!(editor_syntax_cache_stats(), (0, 0, 0, 0));
    })
    .join()
    .unwrap();
}

#[test]
fn crlf_widening_edits_and_pending_theme_switch_keep_exact_parity() {
    std::thread::spawn(|| {
        rest_editor_syntax_cache();
        let dark = SyntaxTheme::neutral(true);
        let light = SyntaxTheme::neutral(false);
        let weighted = SyntaxTheme::neutral(true).with_weight(Syntax::Keyword, 700.0);

        let check_parity = |edit: &TextEdit, theme: &SyntaxTheme, label: &str| {
            let line = edit.line_of_byte(edit.focus);
            let (got, _) = resolve_until_settled(edit, "tex", theme, line);
            if !theme.has_weights() {
                let want = cold_session_color_spans("tex", &edit.text, theme);
                assert_eq!(got.as_color_spans().unwrap_or(&[]), want.as_slice(), "CRLF ColorSpan mismatch: {label}");
            } else {
                let want = cold_session_weighted_spans("tex", &edit.text, theme);
                assert_eq!(got.as_slice(), want.as_slice(), "CRLF weighted Span mismatch: {label}");
            }
        };

        // 1. CRLF (\r\n) document: interior edit, mid-CRLF `\n` deletion (widening to prev line),
        //    re-inserting `\n` after standalone `\r` (after_cr && starts_lf widening), and CRLF split.
        let crlf_doc = "\\section{Alpha}\r\n\\textbf{Beta}\r\n% note line\r\n\\emph{Gamma}\r\n";
        for (theme, mode) in [(&dark, "color"), (&weighted, "weighted")] {
            let mut edit = TextEdit::new(crlf_doc);
            check_parity(&edit, theme, &format!("{mode}: crlf-initial"));

            // Edit inside line 1.
            let line1_off = edit.text.find("\\textbf").unwrap();
            edit.set_caret(line1_off + 9);
            edit.insert("Z");
            check_parity(&edit, theme, &format!("{mode}: crlf-interior"));

            // Delete `\n` out of line 0's `\r\n` (triggers MidCrlf widening to line 0).
            let lf_pos = edit.text.find("\r\n").unwrap() + 1;
            edit.set_selection(lf_pos, lf_pos + 1);
            edit.insert("");
            check_parity(&edit, theme, &format!("{mode}: mid-crlf-delete-lf"));

            // Re-insert `\n` right after the standalone `\r` (triggers after_cr && starts_lf widening).
            edit.set_caret(lf_pos);
            edit.insert("\n");
            check_parity(&edit, theme, &format!("{mode}: after-cr-insert-lf"));

            // Insert a CRLF split inside line 2 and delete across CRLF boundary.
            let gamma_pos = edit.text.find("\\emph").unwrap();
            edit.set_caret(gamma_pos + 5);
            edit.insert("\r\n\\section{Mid}\r\n");
            check_parity(&edit, theme, &format!("{mode}: crlf-multiline-insert"));
        }

        // 2. Switching theme while a large file has pending continuation ticks must preserve all
        //    trailing highlights and match a cold session after early-convergence continuation.
        let big = make_large_tex(8_500);
        let mut edit = TextEdit::new(&big);
        let close_at = edit.line_range(4_800).start;
        edit.set_caret(close_at);
        edit.insert("\\end{verbatim}\n");
        let _ = resolve_until_settled(&edit, "tex", &dark, 0);
        edit.set_caret(0);
        edit.insert("\\begin{verbatim}\n");
        let (_, pend) = resolve_editor_spans(&edit, "tex", &dark, 0);
        assert!(pend.is_some());

        // Switch theme mid-pending -> trailing lines immediately re-theme, then finish via early convergence.
        let (rethemed, pend_light) = resolve_editor_spans(&edit, "tex", &light, 0);
        assert!(pend_light.is_some());
        assert!(
            edit.line_range(8_497).any(|b| rethemed.color_at(b).is_some()),
            "theme switch while pending must keep trailing suffix colored"
        );
        let (settled_light, _) = resolve_until_settled(&edit, "tex", &light, 0);
        assert!(
            edit.line_range(8_497).any(|b| settled_light.color_at(b).is_some()),
            "settling after mid-pending theme switch must keep full-document colors"
        );
        let cold_light = cold_session_color_spans("tex", &edit.text, &light);
        assert_eq!(
            settled_light.as_color_spans().unwrap_or(&[]),
            cold_light.as_slice(),
            "settled spans after mid-pending theme switch and early convergence must match cold session"
        );

        // 3. Unshared equal-span-count localized edits mutate the backing `Rc<[ColorSpan]>` and
        //    `Rc<[Span]>` directly in place (zero reallocation, same pointer), while shared handles
        //    CoW-clone without mutating the retained snapshot.
        let mut ip_color = TextEdit::new("\\section{HelloWorld}\n\\textbf{Body}\n% trailing comment\n");
        let (c0, _) = resolve_until_settled(&ip_color, "tex", &dark, 0);
        let c0_ptr = Rc::as_ptr(c0.as_color_shared().expect("ColorShared")) as *const ColorSpan as usize;
        drop(c0);
        let pos_w = ip_color.text.find("World").unwrap();
        ip_color.set_caret(pos_w);
        ip_color.insert("X");
        let (c1, _) = resolve_until_settled(&ip_color, "tex", &dark, 0);
        let c1_ptr = Rc::as_ptr(c1.as_color_shared().expect("ColorShared")) as *const ColorSpan as usize;
        assert_eq!(c0_ptr, c1_ptr, "unshared equal-span-count ColorSpan edit must mutate in place with zero reallocation");
        assert_eq!(c1.as_color_spans().unwrap_or(&[]), cold_session_color_spans("tex", &ip_color.text, &dark).as_slice());

        // Keep `c1` alive so it is shared (`strong_count >= 2`): next edit must CoW without mutating `c1`.
        let c1_snap = c1.as_color_spans().unwrap().to_vec();
        ip_color.set_caret(pos_w);
        ip_color.insert("Y");
        let (c2, _) = resolve_until_settled(&ip_color, "tex", &dark, 0);
        assert!(!c2.ptr_eq(&c1), "shared ColorShared edit must CoW-allocate rather than mutating held handle");
        assert_eq!(c1.as_color_spans().unwrap(), c1_snap.as_slice(), "held ColorShared snapshot must stay immutable");
        assert_eq!(c2.as_color_spans().unwrap_or(&[]), cold_session_color_spans("tex", &ip_color.text, &dark).as_slice());

        let mut ip_weighted = TextEdit::new("\\section{HelloWorld}\n\\textbf{Body}\n% trailing comment\n");
        let (w0, _) = resolve_until_settled(&ip_weighted, "tex", &weighted, 0);
        let w0_ptr = Rc::as_ptr(w0.as_certified_rc().expect("SharedCertifiedVec")) as usize;
        let w0_len = w0.len();
        drop(w0);
        let wpos = ip_weighted.text.find("World").unwrap();
        ip_weighted.set_caret(wpos);
        ip_weighted.insert("X");
        let (w1, _) = resolve_until_settled(&ip_weighted, "tex", &weighted, 0);
        let w1_ptr = Rc::as_ptr(w1.as_certified_rc().expect("SharedCertifiedVec")) as usize;
        assert_eq!(w0_ptr, w1_ptr, "unshared equal-span-count weighted edit must mutate Rc<CertifiedSpans> in place");
        assert_eq!(w1.as_slice(), cold_session_weighted_spans("tex", &ip_weighted.text, &weighted).as_slice());

        // Unshared weighted edit that ADDS and REMOVES spans (changing total span count) must
        // STILL mutate the same Rc<CertifiedSpans> in place without cloning the collection!
        drop(w1);
        let add_pos = ip_weighted.line_range(1).end;
        ip_weighted.set_caret(add_pos);
        ip_weighted.insert(" \\emph{added}");
        let (w2, _) = resolve_until_settled(&ip_weighted, "tex", &weighted, 1);
        let w2_ptr = Rc::as_ptr(w2.as_certified_rc().expect("SharedCertifiedVec")) as usize;
        assert!(w2.len() > w0_len, "inserting \\emph{{added}} must increase total span count");
        assert_eq!(w0_ptr, w2_ptr, "unshared span-growing weighted edit must reuse the same Rc<CertifiedSpans>");
        assert_eq!(w2.as_slice(), cold_session_weighted_spans("tex", &ip_weighted.text, &weighted).as_slice());
        drop(w2);
        ip_weighted.set_selection(add_pos, add_pos + " \\emph{added}".len());
        ip_weighted.insert("");
        let (w3, _) = resolve_until_settled(&ip_weighted, "tex", &weighted, 1);
        let w3_ptr = Rc::as_ptr(w3.as_certified_rc().expect("SharedCertifiedVec")) as usize;
        assert_eq!(w3.len(), w0_len, "deleting \\emph{{added}} must restore span count");
        assert_eq!(w0_ptr, w3_ptr, "unshared span-shrinking weighted edit must reuse the same Rc<CertifiedSpans>");
        assert_eq!(w3.as_slice(), cold_session_weighted_spans("tex", &ip_weighted.text, &weighted).as_slice());

        // Keep `w3` alive (shared): next weighted edit must CoW without mutating `w3`.
        let w3_snap = w3.as_slice().to_vec();
        ip_weighted.set_caret(add_pos);
        ip_weighted.insert(" \\emph{cow}");
        let (w4, _) = resolve_until_settled(&ip_weighted, "tex", &weighted, 1);
        assert!(!w4.ptr_eq(&w3), "shared weighted edit must CoW rather than mutating held handle");
        assert_eq!(w3.as_slice(), w3_snap.as_slice(), "held weighted snapshot must stay immutable");
        assert_eq!(w4.as_slice(), cold_session_weighted_spans("tex", &ip_weighted.text, &weighted).as_slice());

        rest_editor_syntax_cache();
    })
    .join()
    .unwrap();
}
