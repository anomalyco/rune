use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use super::mime::{MIME_PNG, MIME_TEXT_PLAIN, MIME_TEXT_UTF8};
use crate::{El, Env, Runtime, el};

#[test]
fn tx_copy_formats_available_formats_typed_read_and_on_lost_end_to_end() {
    #[derive(Default)]
    struct State {
        copy_results: Vec<Result<(), CopyError>>,
        formats: Vec<String>,
        custom_read: Option<Vec<u8>>,
        missing_read: Option<Option<Vec<u8>>>,
    }
    fn view(_: &State, _: &mut crate::Cx<State>) -> El { el() }

    let board = memory();
    let mut rt = Runtime::new(State::default(), view, (200.0, 200.0), Env::default());
    rt.use_clipboard(&board);
    rt.frame(0.0);

    let lost_count = Arc::new(AtomicUsize::new(0));
    let lost_cl = Arc::clone(&lost_count);
    let lazy_hits = Arc::new(AtomicUsize::new(0));
    let lazy_cl = Arc::clone(&lazy_hits);

    rt.update(|_, tx| {
        let offer = ClipboardOffer::new()
            .mime("x-special/gnome-copied-files", b"cut\nfile:///a".to_vec())
            .mime_lazy("application/x-custom", move || {
                lazy_cl.fetch_add(1, Ordering::SeqCst);
                Some(b"lazy-bytes".to_vec())
            })
            .text("fallback")
            .on_lost(move || {
                lost_cl.fetch_add(1, Ordering::SeqCst);
            });
        tx.copy_formats_then(offer, |s: &mut State, res, _| s.copy_results.push(res));
    });
    rt.frame(0.0);

    assert_eq!(rt.state.copy_results, vec![Ok(())]);
    assert_eq!(lost_count.load(Ordering::SeqCst), 0, "offer still owns clipboard");
    assert_eq!(board.available_formats(), vec!["x-special/gnome-copied-files", "application/x-custom", MIME_TEXT_UTF8, MIME_TEXT_PLAIN]);

    // Inspect formats and read typed MIME through Tx.
    rt.update(|_, tx| {
        tx.clipboard_formats(|s: &mut State, fmts, _| s.formats = fmts);
        tx.read_clipboard_format("x-special/gnome-copied-files", |s: &mut State, data, _| s.custom_read = data);
        tx.read_clipboard_format("application/does-not-exist", |s: &mut State, data, _| s.missing_read = Some(data));
    });
    rt.frame(0.0);

    assert_eq!(rt.state.formats, vec!["x-special/gnome-copied-files", "application/x-custom", MIME_TEXT_UTF8, MIME_TEXT_PLAIN]);
    assert_eq!(rt.state.custom_read.as_deref(), Some(&b"cut\nfile:///a"[..]));
    assert_eq!(rt.state.missing_read, Some(None));
    assert_eq!(board.read_format("application/x-custom").as_deref(), Some(&b"lazy-bytes"[..]));
    assert!(lazy_hits.load(Ordering::SeqCst) >= 1);

    // Another application claims the clipboard -> on_lost fires exactly once.
    board.set_text("taken by another app");
    assert_eq!(lost_count.load(Ordering::SeqCst), 1);
    board.set_text("taken again");
    assert_eq!(lost_count.load(Ordering::SeqCst), 1, "on_lost must fire at most once");
}


#[test]
fn tx_read_clipboard_format_with_reports_too_large_unavailable_and_cancelled() {
    use std::time::Duration;

    #[derive(Default)]
    struct State {
        probe: Option<Result<Vec<u8>, ClipboardReadError>>,
        full: Option<Result<Vec<u8>, ClipboardReadError>>,
        missing: Option<Result<Vec<u8>, ClipboardReadError>>,
        cancelled: Option<Result<Vec<u8>, ClipboardReadError>>,
    }
    fn view(_: &State, _: &mut crate::Cx<State>) -> El { el() }

    let board = memory();
    let mut rt = Runtime::new(State::default(), view, (200.0, 200.0), Env::default());
    rt.use_clipboard(&board);
    rt.frame(0.0);

    let payload = vec![0xABu8; 128];
    let payload_copy = payload.clone();
    rt.update(move |_, tx| {
        tx.copy_formats(ClipboardOffer::new().mime("application/x-probe", payload_copy));
    });
    rt.frame(0.0);

    let cancel = ClipboardReadCancel::new();
    cancel.cancel();
    rt.update(move |_, tx| {
        tx.read_clipboard_format_with(
            "application/x-probe",
            ClipboardReadOptions::new().max_bytes(64).idle_timeout(Duration::from_secs(2)),
            |s: &mut State, res, _| s.probe = Some(res),
        );
        tx.read_clipboard_format_with(
            "application/x-probe",
            ClipboardReadOptions::new().max_bytes(256),
            |s: &mut State, res, _| s.full = Some(res),
        );
        tx.read_clipboard_format_with(
            "application/x-missing",
            ClipboardReadOptions::new().max_bytes(64),
            |s: &mut State, res, _| s.missing = Some(res),
        );
        tx.read_clipboard_format_with(
            "application/x-probe",
            ClipboardReadOptions::new().cancel_token(cancel),
            |s: &mut State, res, _| s.cancelled = Some(res),
        );
    });
    rt.frame(0.0);

    assert_eq!(rt.state.probe, Some(Err(ClipboardReadError::TooLarge)));
    assert_eq!(rt.state.full, Some(Ok(payload)));
    assert_eq!(rt.state.missing, Some(Err(ClipboardReadError::Unavailable)));
    assert_eq!(rt.state.cancelled, Some(Err(ClipboardReadError::Cancelled)));
}

#[test]
fn on_lost_fires_on_superseded_or_failed_copy() {
    let board = memory();
    let mut rt = Runtime::new((), |_, _| el(), (200.0, 200.0), Env::default());
    rt.use_clipboard(&board);
    rt.frame(0.0);

    let lost_first = Arc::new(AtomicUsize::new(0));
    let lost_first_cl = Arc::clone(&lost_first);
    let lost_second = Arc::new(AtomicUsize::new(0));
    let lost_second_cl = Arc::clone(&lost_second);

    // Two copy_formats in the same handler: the first is superseded immediately.
    rt.update(|_, tx| {
        tx.copy_formats(ClipboardOffer::new().text("one").on_lost(move || {
            lost_first_cl.fetch_add(1, Ordering::SeqCst);
        }));
        tx.copy_formats(ClipboardOffer::new().text("two").on_lost(move || {
            lost_second_cl.fetch_add(1, Ordering::SeqCst);
        }));
    });
    rt.frame(0.0);
    assert_eq!(lost_first.load(Ordering::SeqCst), 1);
    assert_eq!(lost_second.load(Ordering::SeqCst), 0);

    // A failed write fires on_lost on the failing offer.
    board.fail_writes(Some("denied"));
    let lost_failed = Arc::new(AtomicUsize::new(0));
    let lost_failed_cl = Arc::clone(&lost_failed);
    rt.update(|_, tx| {
        tx.copy_formats(ClipboardOffer::new().text("three").on_lost(move || {
            lost_failed_cl.fetch_add(1, Ordering::SeqCst);
        }));
    });
    rt.frame(0.0);
    assert_eq!(lost_failed.load(Ordering::SeqCst), 1);
}

#[test]
fn read_primary_selection_reads_primary_separately_from_clipboard() {
    #[derive(Default)]
    struct State {
        primary_reads: Vec<Option<String>>,
        primary_raw: Vec<Option<Vec<u8>>>,
        clip_text: Option<String>,
    }
    fn view(_: &State, _: &mut crate::Cx<State>) -> El { el().w_full().h_full() }

    let board = memory();
    board.set_text("C");
    board.set_primary_offer(
        ClipboardOffer::new()
            .text("P")
            .mime("application/x-term", b"term-bytes".to_vec()),
    );

    let mut rt = Runtime::new(State::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.use_clipboard(&board);
    rt.frame(0.0);

    rt.update(|_, tx| {
        tx.read_primary_selection(|s: &mut State, text, _| s.primary_reads.push(text));
        tx.read_primary_selection_format(MIME_TEXT_UTF8, |s: &mut State, data, _| s.primary_raw.push(data));
        tx.read_primary_selection_format("application/x-term", |s: &mut State, data, _| s.primary_raw.push(data));
        tx.read_primary_selection_format("bad mime", |s: &mut State, data, _| s.primary_raw.push(data));
        tx.read_clipboard(|s: &mut State, content, _| s.clip_text = Some(content.text().to_owned()));
    });
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.primary_reads, vec![Some("P".to_owned())]);
    assert_eq!(
        rt.state.primary_raw,
        vec![Some(b"P".to_vec()), Some(b"term-bytes".to_vec()), None]
    );
    assert_eq!(rt.state.clip_text.as_deref(), Some("C"));

    // Empty PRIMARY delivers None once.
    board.set_primary_text("");
    rt.update(|_, tx| {
        tx.read_primary_selection(|s: &mut State, text, _| s.primary_reads.push(text));
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.primary_reads, vec![Some("P".to_owned()), None]);
}

#[test]
fn read_primary_selection_uses_in_process_owned_primary_until_lost() {
    #[derive(Default)]
    struct State {
        owned: String,
        reads: Vec<Option<String>>,
        raw_utf8: Option<Option<Vec<u8>>>,
        raw_custom: Option<Option<Vec<u8>>>,
    }
    fn view(_: &State, _: &mut crate::Cx<State>) -> El { el().w_full().h_full() }

    let board = memory();
    board.set_primary_text("external-P");
    board.set_text("external-C");

    let mut rt = Runtime::new(
        State { owned: "in-process-P".into(), ..State::default() },
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.use_clipboard(&board);
    rt.frame(0.0);

    // App offers its own PRIMARY and reads it back before/while owning PRIMARY.
    rt.update(|_, tx| {
        tx.offer_primary_selection(|s: &State| s.owned.clone());
        tx.read_primary_selection(|s: &mut State, text, _| s.reads.push(text));
        tx.read_primary_selection_format(MIME_TEXT_UTF8, |s: &mut State, data, _| s.raw_utf8 = Some(data));
        tx.read_primary_selection_format("image/png", |s: &mut State, data, _| s.raw_custom = Some(data));
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.reads, vec![Some("in-process-P".to_owned())]);
    assert_eq!(rt.state.raw_utf8, Some(Some(b"in-process-P".to_vec())));
    assert_eq!(rt.state.raw_custom, Some(None));

    // Once ownership is lost to another client, reading falls back to the backend's PRIMARY.
    rt.core_mut().primary_selection_lost();
    rt.update(|_, tx| {
        tx.read_primary_selection(|s: &mut State, text, _| s.reads.push(text));
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.reads,
        vec![Some("in-process-P".to_owned()), Some("external-P".to_owned())]
    );
}

#[cfg(not(target_os = "linux"))]
#[test]
fn non_linux_primary_reads_are_clean_noops() {
    #[derive(Default)]
    struct State {
        got_text: Option<Option<String>>,
        got_fmt: Option<Option<Vec<u8>>>,
    }
    fn view(_: &State, _: &mut crate::Cx<State>) -> El { el().w_full().h_full() }

    assert_eq!(clipboard_read_primary(), None);
    assert_eq!(clipboard_read_primary_format(MIME_TEXT_UTF8), None);

    let mut rt = Runtime::new(State::default(), view, (100.0, 100.0), Env::new(true, 1.0));
    let client = Client::default();
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.read_primary_selection(|s: &mut State, text, _| s.got_text = Some(text));
        tx.read_primary_selection_format(MIME_TEXT_UTF8, |s: &mut State, data, _| s.got_fmt = Some(data));
    });
    client.flush_core(rt.core_mut());
    assert!(client.receive_core(rt.core_mut()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.got_text, Some(None));
    assert_eq!(rt.state.got_fmt, Some(None));
}

#[test]
fn find_pasteboard_round_trips_in_memory_separately_from_clipboard() {
    #[derive(Default)]
    struct State {
        reads: Vec<Option<String>>,
    }
    fn view(_: &State, _: &mut crate::Cx<State>) -> El { el() }

    let board = memory();
    board.set_text("standard");
    let rev = board.revision();
    assert_eq!(board.find_text(), None);

    let mut rt = Runtime::new(State::default(), view, (100.0, 100.0), Env::default());
    rt.use_clipboard(&board);
    rt.frame(0.0);

    rt.update(|_, tx| {
        tx.copy_find("needle");
        tx.read_find(|s: &mut State, text, _| s.reads.push(text));
        tx.read_find_erased(|s, text, _| {
            if let Some(s) = s.cast::<State>() { s.reads.push(text); }
        });
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(board.find_text().as_deref(), Some("needle"));
    assert_eq!(board.text().as_deref().map(String::as_str), Some("standard"));
    assert_eq!(board.revision(), rev);
    assert_eq!(rt.state.reads, vec![Some("needle".to_owned()), Some("needle".to_owned())]);

    board.set_find_text("");
    assert_eq!(board.find_text(), None);
}

#[cfg(not(target_os = "macos"))]
#[test]
fn non_macos_find_pasteboard_is_clean_noop() {
    #[derive(Default)]
    struct State {
        got: Option<Option<String>>,
    }
    fn view(_: &State, _: &mut crate::Cx<State>) -> El { el().w_full().h_full() }

    clipboard_write_find("ignored");
    assert_eq!(clipboard_read_find(), None);

    let mut rt = Runtime::new(State::default(), view, (100.0, 100.0), Env::new(true, 1.0));
    let client = Client::default();
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.copy_find("ignored");
        tx.read_find(|s: &mut State, text, _| s.got = Some(text));
    });
    client.flush_core(rt.core_mut());
    assert!(client.receive_core(rt.core_mut()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.got, Some(None));
}

#[test]
fn offered_only_clipboard_read_and_declined_paste_hook_preserve_selection() {
    struct State {
        edit: crate::TextEdit,
        reads: Vec<(bool, Vec<String>)>,
        hook_offered: Vec<Vec<String>>,
        plain_pastes: Vec<String>,
    }
    fn view(s: &State, _: &mut crate::Cx<State>) -> El {
        let field = crate::text_input(&s.edit, crate::TextStyle::new(14.0, 400.0))
            .key("field")
            .size(160.0, 32.0)
            .on_edit(|s: &mut State| &mut s.edit)
            .on_input_paste(|s: &mut State, content, _| {
                s.hook_offered.push(content.offered_types().to_vec());
                false
            });
        el().size(200.0, 60.0)
            .on_paste(|s: &mut State, text, _| s.plain_pastes.push(text.to_owned()))
            .child(field)
    }

    let mut edit = crate::TextEdit::new("keep");
    edit.anchor = 0;
    edit.focus = edit.text.len();
    edit.focused = true;
    let board = memory();
    let mut rt = Runtime::new(
        State { edit, reads: Vec::new(), hook_offered: Vec::new(), plain_pastes: Vec::new() },
        view,
        (200.0, 60.0),
        Env::default(),
    );
    rt.use_clipboard(&board);
    rt.frame(0.0);

    board.set_offer(ClipboardOffer::new().mime(MIME_PNG, b"not-a-png".to_vec()));
    assert!(board.text().is_none(), "undecoded PNG offer has no plain text");

    rt.update(|_, tx| {
        tx.read_clipboard(|s: &mut State, content, _| {
            s.reads.push((content.is_empty(), content.offered_types().to_vec()));
        });
        tx.request_paste();
    });
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.reads, vec![(true, vec![MIME_PNG.to_owned()])]);
    assert_eq!(rt.state.hook_offered, vec![vec![MIME_PNG.to_owned()]]);
    assert_eq!(rt.state.edit.text, "keep", "declined hook must not overwrite selection with empty text");
    assert_eq!((rt.state.edit.anchor, rt.state.edit.focus), (0, 4));
    assert!(rt.state.plain_pastes.is_empty());

    // Lazy custom format returning None also remains offered-only with no fabricated plain text.
    board.set_offer(ClipboardOffer::new().mime_lazy("image/webp", || None));
    assert!(board.text().is_none());
    rt.update(|s, _| s.edit.focused = false);
    rt.frame(2.0 / 60.0);
    rt.update(|_, tx| {
        tx.read_clipboard(|s: &mut State, content, _| {
            s.reads.push((content.is_empty(), content.offered_types().to_vec()));
        });
        tx.request_paste();
    });
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.state.reads.last(), Some(&(true, vec!["image/webp".to_owned()])));
    assert!(rt.state.plain_pastes.is_empty(), "plain root on_paste must not fire for offered-only content");
}

#[test]
fn tx_clear_clipboard_offer_if_distinguishes_offers_across_windows() {
    #[derive(Default)]
    struct State {
        token: Option<ClipboardOfferToken>,
        results: Vec<Result<(), CopyError>>,
    }
    fn view(_: &State, _: &mut crate::Cx<State>) -> El { el() }

    let board = memory();
    let mut win_a = Runtime::new(State::default(), view, (200.0, 200.0), Env::default());
    let mut win_b = Runtime::new(State::default(), view, (200.0, 200.0), Env::default());
    win_a.use_clipboard(&board);
    win_b.use_clipboard(&board);
    win_a.frame(0.0);
    win_b.frame(0.0);

    // Window A cuts file A; Window B then copies file B with identical MIME types.
    win_a.update(|s, tx| {
        let offer = ClipboardOffer::new()
            .mime("text/uri-list", b"file:///a\r\n".to_vec())
            .text("/a");
        s.token = Some(tx.copy_formats_then_with_token(offer, |s: &mut State, r, _| s.results.push(r)));
    });
    win_a.frame(0.0);
    let token_a = win_a.state.token.expect("token A");
    assert_eq!(win_a.state.results, vec![Ok(())]);

    win_b.update(|s, tx| {
        let offer = ClipboardOffer::new()
            .mime("text/uri-list", b"file:///b\r\n".to_vec())
            .text("/b");
        s.token = Some(tx.copy_formats_with_token(offer));
    });
    win_b.frame(0.0);
    let token_b = win_b.state.token.expect("token B");

    // Window A's async move completes and withdraws A: B must stay intact.
    win_a.update(|_, tx| tx.clear_clipboard_offer_if(token_a));
    win_a.frame(0.0);
    assert_eq!(board.text().as_deref().map(String::as_str), Some("/b"));

    // Same-handler copy C followed by stale clear B keeps C; clearing C withdraws C.
    win_b.update(|s, tx| {
        let token_c = tx.copy_formats_with_token(ClipboardOffer::new().text("/c"));
        tx.clear_clipboard_offer_if(token_b);
        s.token = Some(token_c);
    });
    win_b.frame(0.0);
    let token_c = win_b.state.token.expect("token C");
    assert_eq!(board.text().as_deref().map(String::as_str), Some("/c"));

    win_b.update(|_, tx| tx.clear_clipboard_offer_if(token_c));
    win_b.frame(0.0);
    assert!(board.content().is_none());

    // External replacement prevents a later token withdrawal from clearing peer data.
    win_a.update(|s, tx| {
        s.token = Some(tx.copy_formats_with_token(ClipboardOffer::new().text("/d")));
    });
    win_a.frame(0.0);
    let token_d = win_a.state.token.expect("token D");
    board.set_text("peer");
    win_a.update(|_, tx| tx.clear_clipboard_offer_if(token_d));
    win_a.frame(0.0);
    assert_eq!(board.text().as_deref().map(String::as_str), Some("peer"));
}

#[test]
fn tx_offer_primary_selection_formats_publishes_multiple_mimes_without_touching_clipboard() {
    #[derive(Default)]
    struct State {
        uris: Option<Result<Vec<u8>, ClipboardReadError>>,
        plain: Option<Result<Vec<u8>, ClipboardReadError>>,
    }
    fn view(_: &State, _: &mut crate::Cx<State>) -> El { el() }

    let board = memory();
    let mut rt = Runtime::new(State::default(), view, (200.0, 200.0), Env::default());
    rt.use_clipboard(&board);
    rt.frame(0.0);

    rt.update(|_, tx| tx.copy("ordinary clipboard"));
    rt.frame(0.0);
    let rev_before = board.revision();

    let lost = Arc::new(AtomicUsize::new(0));
    let lost_cb = Arc::clone(&lost);
    rt.update(|_, tx| {
        tx.offer_primary_selection_formats(
            ClipboardOffer::new()
                .mime("text/uri-list", b"file:///tmp/a.txt\r\n".to_vec())
                .text("/tmp/a.txt")
                .on_lost(move || { lost_cb.fetch_add(1, Ordering::SeqCst); }),
        );
    });
    rt.frame(0.0);

    assert_eq!(board.text().as_deref().map(String::as_str), Some("ordinary clipboard"));
    assert_eq!(board.revision(), rev_before);

    rt.update(|_, tx| {
        tx.read_primary_selection_format_with(
            "text/uri-list",
            ClipboardReadOptions::new(),
            |s: &mut State, r, _| s.uris = Some(r),
        );
        tx.read_primary_selection_format_with(
            MIME_TEXT_UTF8,
            ClipboardReadOptions::new(),
            |s: &mut State, r, _| s.plain = Some(r),
        );
    });
    rt.frame(0.0);

    assert_eq!(rt.state.uris, Some(Ok(b"file:///tmp/a.txt\r\n".to_vec())));
    assert_eq!(rt.state.plain, Some(Ok(b"/tmp/a.txt".to_vec())));

    // Replacing PRIMARY fires `on_lost` and still leaves CLIPBOARD untouched.
    rt.update(|_, tx| {
        tx.offer_primary_selection_formats(ClipboardOffer::new().text("/tmp/b.txt"));
    });
    rt.frame(0.0);
    assert_eq!(lost.load(Ordering::SeqCst), 1);
    assert_eq!(board.primary_text().as_deref(), Some("/tmp/b.txt"));
    assert_eq!(board.text().as_deref().map(String::as_str), Some("ordinary clipboard"));
}

#[test]
fn clipboard_handoff_timeout_defaults_to_200ms_and_updates() {
    use std::time::Duration;

    struct Restore(Duration);
    impl Drop for Restore {
        fn drop(&mut self) {
            set_handoff_timeout(self.0);
        }
    }

    let initial = handoff_timeout();
    let _restore = Restore(initial);
    assert_eq!(initial, DEFAULT_HANDOFF_TIMEOUT);
    assert_eq!(initial, Duration::from_millis(200));

    let make_spec = || crate::AppSpec::new("handoff", (100.0, 100.0), || (), |_, _| el());
    let _app = crate::App::new(make_spec()).clipboard_handoff_timeout(Duration::from_millis(750));
    assert_eq!(handoff_timeout(), Duration::from_millis(750));

    let _app = crate::App::new(make_spec()).clipboard_handoff_timeout(Duration::ZERO);
    assert_eq!(handoff_timeout(), Duration::ZERO);
    assert_eq!(save_targets(Duration::ZERO), ClipboardHandoffOutcome::Skipped);
    assert_eq!(save_targets(Duration::from_millis(50)), ClipboardHandoffOutcome::Skipped);
}
