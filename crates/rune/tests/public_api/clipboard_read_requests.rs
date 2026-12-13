//! Public-API tests for custom/headless general clipboard read completion
//! (`ClipboardReadKind`, `ClipboardReadRequest`, `Runtime::take_clipboard_read_requests`,
//! `Runtime::complete_clipboard_read`, `Runtime::complete_clipboard_formats`,
//! `Runtime::complete_clipboard_format_read`, `Runtime::complete_primary_selection_read`, and
//! `Runtime::complete_clipboard_read_empty`).

use rune::{
    ClipboardContent, ClipboardOffer, ClipboardReadKind, ClipboardReadRequest, Cx, El, Env,
    Runtime, el,
};

#[derive(Default)]
struct State {
    contents: Vec<ClipboardContent>,
    formats: Vec<Vec<String>>,
    format_bytes: Vec<(&'static str, Option<Vec<u8>>)>,
    primary_texts: Vec<Option<String>>,
    order: Vec<&'static str>,
}

fn view(_: &State, _: &mut Cx<State>) -> El {
    el()
}

fn runtime() -> Runtime<State> {
    let mut rt = Runtime::new(State::default(), view, (120.0, 80.0), Env::default());
    rt.frame(0.0);
    rt
}

#[test]
fn read_clipboard_and_erased_sanitize_html_and_fire_once() {
    let mut rt = runtime();
    assert!(rt.take_clipboard_read_requests().is_empty());

    rt.update(|_, tx| {
        tx.read_clipboard(|s: &mut State, content, _| {
            s.order.push("typed");
            s.contents.push(content.clone());
        });
        tx.read_clipboard_erased(|s, content, _| {
            let s = s.downcast::<State>();
            s.order.push("erased");
            s.contents.push(content.clone());
        });
    });

    let reqs: Vec<ClipboardReadRequest> = rt.take_clipboard_read_requests();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].kind, ClipboardReadKind::Content);
    assert_eq!(reqs[1].kind, ClipboardReadKind::Content);
    assert!(reqs[0].id > 0 && reqs[1].id > reqs[0].id);
    assert!(
        rt.take_clipboard_read_requests().is_empty(),
        "second drain must be empty"
    );

    // Advancing a frame before completion leaves both callbacks unsettled.
    rt.frame(0.0);
    assert!(rt.state.contents.is_empty());

    let dirty = ClipboardContent::new("hello")
        .with_html("<script>alert(1)</script><a href=\"javascript:alert(1)\">link</a><b>hi</b>");
    assert!(rt.complete_clipboard_read(reqs[0].id, dirty));
    assert!(rt.has_pending_input());
    // Pre-frame duplicate completion is a safe no-op.
    assert!(!rt.complete_clipboard_read(reqs[0].id, ClipboardContent::new("dup")));

    let dirty_erased = ClipboardContent::new("erased")
        .with_html("<p>ok<script>evil()</script></p><a href='javascript:x'>a</a>");
    assert!(rt.complete_clipboard_read(reqs[1].id, dirty_erased));

    rt.frame(0.0);
    assert_eq!(rt.state.order, vec!["typed", "erased"]);
    assert_eq!(rt.state.contents.len(), 2);
    assert_eq!(rt.state.contents[0].text(), "hello");
    assert_eq!(rt.state.contents[0].html(), Some("<a>link</a><b>hi</b>"));
    assert_eq!(rt.state.contents[1].text(), "erased");
    assert_eq!(rt.state.contents[1].html(), Some("<p>ok</p><a>a</a>"));

    // Post-frame duplicate completion is a safe no-op and queues no frame work.
    assert!(!rt.complete_clipboard_read(reqs[0].id, ClipboardContent::new("late")));
    assert!(!rt.complete_clipboard_read(reqs[1].id, ClipboardContent::new("late2")));
    assert!(!rt.has_pending_input());
}

#[test]
fn all_five_read_kinds_and_erased_drain_in_fifo_order_and_settle_out_of_order() {
    let mut rt = runtime();

    // Queue mixed read kinds across separate updates to verify unified FIFO order and monotonic ids.
    rt.update(|_, tx| {
        tx.read_primary_selection(|s: &mut State, text, _| {
            s.order.push("primary");
            s.primary_texts.push(text);
        });
    });
    rt.update(|_, tx| {
        tx.read_clipboard_format("application/x-custom", |s: &mut State, data, _| {
            s.order.push("format");
            s.format_bytes.push(("format", data));
        });
    });
    rt.update(|_, tx| {
        tx.clipboard_formats(|s: &mut State, fmts, _| {
            s.order.push("formats");
            s.formats.push(fmts);
        });
    });
    rt.update(|_, tx| {
        tx.read_primary_selection_format("text/plain;charset=utf-8", |s: &mut State, data, _| {
            s.order.push("primary_format");
            s.format_bytes.push(("primary_format", data));
        });
    });
    rt.update(|_, tx| {
        tx.read_clipboard(|s: &mut State, content, _| {
            s.order.push("content");
            s.contents.push(content.clone());
        });
    });
    // Also queue erased variants for all 5 kinds in reverse order.
    rt.update(|_, tx| {
        tx.read_primary_selection_format_erased("application/x-p-erased", |s, data, _| {
            let s = s.downcast::<State>();
            s.order.push("primary_format_erased");
            s.format_bytes.push(("primary_format_erased", data));
        });
    });
    rt.update(|_, tx| {
        tx.read_primary_selection_erased(|s, text, _| {
            let s = s.downcast::<State>();
            s.order.push("primary_erased");
            s.primary_texts.push(text);
        });
    });
    rt.update(|_, tx| {
        tx.read_clipboard_format_erased("application/x-f-erased", |s, data, _| {
            let s = s.downcast::<State>();
            s.order.push("format_erased");
            s.format_bytes.push(("format_erased", data));
        });
    });
    rt.update(|_, tx| {
        tx.clipboard_formats_erased(|s, fmts, _| {
            let s = s.downcast::<State>();
            s.order.push("formats_erased");
            s.formats.push(fmts);
        });
    });
    rt.update(|_, tx| {
        tx.read_clipboard_erased(|s, content, _| {
            let s = s.downcast::<State>();
            s.order.push("content_erased");
            s.contents.push(content.clone());
        });
    });

    let reqs = rt.take_clipboard_read_requests();
    assert_eq!(reqs.len(), 10);
    assert!(rt.take_clipboard_read_requests().is_empty());

    // Strict monotonic ids and exact FIFO order across all kinds.
    for pair in reqs.windows(2) {
        assert!(pair[1].id > pair[0].id, "ids must strictly increase in FIFO order");
    }
    let kinds: Vec<&ClipboardReadKind> = reqs.iter().map(|r| &r.kind).collect();
    assert_eq!(
        kinds,
        vec![
            &ClipboardReadKind::PrimarySelection,
            &ClipboardReadKind::Format { mime: "application/x-custom".into() },
            &ClipboardReadKind::Formats,
            &ClipboardReadKind::PrimarySelectionFormat { mime: "text/plain;charset=utf-8".into() },
            &ClipboardReadKind::Content,
            &ClipboardReadKind::PrimarySelectionFormat { mime: "application/x-p-erased".into() },
            &ClipboardReadKind::PrimarySelection,
            &ClipboardReadKind::Format { mime: "application/x-f-erased".into() },
            &ClipboardReadKind::Formats,
            &ClipboardReadKind::Content,
        ],
    );

    // Settle out of order (last-to-first / interleaved).
    assert!(rt.complete_clipboard_read(reqs[9].id, ClipboardContent::new("c-erased")));
    assert!(rt.complete_clipboard_formats(reqs[2].id, vec!["text/plain".into(), "image/png".into()]));
    assert!(rt.complete_clipboard_format_read(reqs[5].id, Some(b"pe".to_vec())));
    assert!(rt.complete_primary_selection_read(reqs[0].id, Some("prim".into())));
    assert!(rt.complete_clipboard_format_read(reqs[1].id, Some(b"custom".to_vec())));
    assert!(rt.complete_clipboard_read(reqs[4].id, ClipboardContent::new("c-typed")));
    assert!(rt.complete_primary_selection_read(reqs[6].id, Some("prim-erased".into())));
    assert!(rt.complete_clipboard_format_read(reqs[3].id, Some(b"p-utf8".to_vec())));
    assert!(rt.complete_clipboard_formats(reqs[8].id, vec!["application/json".into()]));
    assert!(rt.complete_clipboard_format_read(reqs[7].id, None));

    rt.frame(0.0);
    assert_eq!(
        rt.state.order,
        vec![
            "content_erased",
            "formats",
            "primary_format_erased",
            "primary",
            "format",
            "content",
            "primary_erased",
            "primary_format",
            "formats_erased",
            "format_erased",
        ],
    );
    assert_eq!(
        rt.state.contents.iter().map(ClipboardContent::text).collect::<Vec<_>>(),
        vec!["c-erased", "c-typed"],
    );
    assert_eq!(
        rt.state.formats,
        vec![
            vec!["text/plain".to_owned(), "image/png".to_owned()],
            vec!["application/json".to_owned()],
        ],
    );
    assert_eq!(
        rt.state.format_bytes,
        vec![
            ("primary_format_erased", Some(b"pe".to_vec())),
            ("format", Some(b"custom".to_vec())),
            ("primary_format", Some(b"p-utf8".to_vec())),
            ("format_erased", None),
        ],
    );
    assert_eq!(
        rt.state.primary_texts,
        vec![Some("prim".to_owned()), Some("prim-erased".to_owned())],
    );
    assert!(!rt.has_pending_input());
}

#[test]
fn guards_reject_unknown_untaken_wrong_kind_and_duplicate_ids() {
    let mut rt = runtime();

    // Unknown ids are rejected by every completion method with zero queued actions.
    for bogus in [0, 999_999] {
        assert!(!rt.complete_clipboard_read(bogus, ClipboardContent::new("nope")));
        assert!(!rt.complete_clipboard_formats(bogus, vec!["text/plain".into()]));
        assert!(!rt.complete_clipboard_format_read(bogus, Some(b"x".to_vec())));
        assert!(!rt.complete_primary_selection_read(bogus, Some("x".into())));
        assert!(!rt.complete_clipboard_read_empty(bogus));
    }
    assert!(!rt.has_pending_input());

    // Queue all 5 kinds without draining yet; guessing ids 1..=5 before take must fail safely.
    rt.update(|_, tx| {
        tx.read_clipboard(|s: &mut State, c, _| s.contents.push(c.clone()));
        tx.clipboard_formats(|s: &mut State, f, _| s.formats.push(f));
        tx.read_clipboard_format("application/x-a", |s: &mut State, d, _| {
            s.format_bytes.push(("a", d));
        });
        tx.read_primary_selection(|s: &mut State, t, _| s.primary_texts.push(t));
        tx.read_primary_selection_format("application/x-b", |s: &mut State, d, _| {
            s.format_bytes.push(("b", d));
        });
    });

    for guessed in 1..=5 {
        assert!(!rt.complete_clipboard_read(guessed, ClipboardContent::new("early")));
        assert!(!rt.complete_clipboard_formats(guessed, vec!["early".into()]));
        assert!(!rt.complete_clipboard_format_read(guessed, Some(b"early".to_vec())));
        assert!(!rt.complete_primary_selection_read(guessed, Some("early".into())));
        assert!(!rt.complete_clipboard_read_empty(guessed));
    }
    assert!(!rt.has_pending_input());

    // Drain all 5 requests; untaken rejection left them completely intact.
    let reqs = rt.take_clipboard_read_requests();
    assert_eq!(reqs.len(), 5);
    let (id_content, id_formats, id_format, id_primary, id_primary_format) =
        (reqs[0].id, reqs[1].id, reqs[2].id, reqs[3].id, reqs[4].id);

    // Wrong-kind completions must be rejected without mutating the pending callback or queueing work.
    assert!(!rt.complete_clipboard_formats(id_content, vec!["wrong".into()]));
    assert!(!rt.complete_clipboard_format_read(id_content, Some(b"wrong".to_vec())));
    assert!(!rt.complete_primary_selection_read(id_content, Some("wrong".into())));

    assert!(!rt.complete_clipboard_read(id_formats, ClipboardContent::new("wrong")));
    assert!(!rt.complete_clipboard_format_read(id_formats, Some(b"wrong".to_vec())));
    assert!(!rt.complete_primary_selection_read(id_formats, Some("wrong".into())));

    assert!(!rt.complete_clipboard_read(id_format, ClipboardContent::new("wrong")));
    assert!(!rt.complete_clipboard_formats(id_format, vec!["wrong".into()]));
    assert!(!rt.complete_primary_selection_read(id_format, Some("wrong".into())));

    assert!(!rt.complete_clipboard_read(id_primary, ClipboardContent::new("wrong")));
    assert!(!rt.complete_clipboard_formats(id_primary, vec!["wrong".into()]));
    assert!(!rt.complete_clipboard_format_read(id_primary, Some(b"wrong".to_vec())));

    assert!(!rt.complete_clipboard_read(id_primary_format, ClipboardContent::new("wrong")));
    assert!(!rt.complete_clipboard_formats(id_primary_format, vec!["wrong".into()]));
    assert!(!rt.complete_primary_selection_read(id_primary_format, Some("wrong".into())));
    assert!(!rt.has_pending_input());

    // Now settle every id with its matching method; pre-frame duplicates must return false.
    assert!(rt.complete_clipboard_read(id_content, ClipboardContent::new("ok")));
    assert!(!rt.complete_clipboard_read(id_content, ClipboardContent::new("dup")));
    assert!(!rt.complete_clipboard_read_empty(id_content));

    assert!(rt.complete_clipboard_formats(id_formats, vec!["text/plain".into()]));
    assert!(!rt.complete_clipboard_formats(id_formats, vec!["dup".into()]));
    assert!(!rt.complete_clipboard_read_empty(id_formats));

    assert!(rt.complete_clipboard_format_read(id_format, Some(b"a-bytes".to_vec())));
    assert!(!rt.complete_clipboard_format_read(id_format, None));
    assert!(!rt.complete_clipboard_read_empty(id_format));

    assert!(rt.complete_primary_selection_read(id_primary, Some("p-text".into())));
    assert!(!rt.complete_primary_selection_read(id_primary, None));
    assert!(!rt.complete_clipboard_read_empty(id_primary));

    assert!(rt.complete_clipboard_format_read(id_primary_format, Some(b"b-bytes".to_vec())));
    assert!(!rt.complete_clipboard_format_read(id_primary_format, None));
    assert!(!rt.complete_clipboard_read_empty(id_primary_format));

    rt.frame(0.0);
    assert_eq!(rt.state.contents.len(), 1);
    assert_eq!(rt.state.contents[0].text(), "ok");
    assert_eq!(rt.state.formats, vec![vec!["text/plain".to_owned()]]);
    assert_eq!(
        rt.state.format_bytes,
        vec![("a", Some(b"a-bytes".to_vec())), ("b", Some(b"b-bytes".to_vec()))],
    );
    assert_eq!(rt.state.primary_texts, vec![Some("p-text".to_owned())]);

    // Post-frame duplicates must all return false and queue zero work.
    assert!(!rt.complete_clipboard_read(id_content, ClipboardContent::new("late")));
    assert!(!rt.complete_clipboard_formats(id_formats, vec!["late".into()]));
    assert!(!rt.complete_clipboard_format_read(id_format, Some(b"late".to_vec())));
    assert!(!rt.complete_primary_selection_read(id_primary, Some("late".into())));
    assert!(!rt.complete_clipboard_format_read(id_primary_format, Some(b"late".to_vec())));
    for id in [id_content, id_formats, id_format, id_primary, id_primary_format] {
        assert!(!rt.complete_clipboard_read_empty(id));
    }
    assert!(!rt.has_pending_input());
}

#[test]
fn complete_clipboard_read_empty_settles_every_kind_and_respects_guards() {
    let mut rt = runtime();
    assert!(!rt.complete_clipboard_read_empty(0));
    assert!(!rt.complete_clipboard_read_empty(42));

    rt.update(|_, tx| {
        tx.read_clipboard(|s: &mut State, c, _| s.contents.push(c.clone()));
        tx.clipboard_formats(|s: &mut State, f, _| s.formats.push(f));
        tx.read_clipboard_format("application/x-fmt", |s: &mut State, d, _| {
            s.format_bytes.push(("fmt", d));
        });
        tx.read_primary_selection(|s: &mut State, t, _| s.primary_texts.push(t));
        tx.read_primary_selection_format("application/x-pfmt", |s: &mut State, d, _| {
            s.format_bytes.push(("pfmt", d));
        });
    });

    // Untaken ids cannot be settled via complete_clipboard_read_empty.
    for guessed in 1..=5 {
        assert!(!rt.complete_clipboard_read_empty(guessed));
    }
    assert!(!rt.has_pending_input());

    let reqs = rt.take_clipboard_read_requests();
    assert_eq!(reqs.len(), 5);
    for req in &reqs {
        assert!(rt.complete_clipboard_read_empty(req.id));
        // Pre-frame duplicates (both empty and typed) must return false.
        assert!(!rt.complete_clipboard_read_empty(req.id));
    }
    assert!(!rt.complete_clipboard_read(reqs[0].id, ClipboardContent::new("dup")));
    assert!(!rt.complete_clipboard_formats(reqs[1].id, vec!["dup".into()]));
    assert!(!rt.complete_clipboard_format_read(reqs[2].id, Some(b"dup".to_vec())));
    assert!(!rt.complete_primary_selection_read(reqs[3].id, Some("dup".into())));
    assert!(!rt.complete_clipboard_format_read(reqs[4].id, Some(b"dup".to_vec())));

    rt.frame(0.0);
    assert_eq!(rt.state.contents, vec![ClipboardContent::default()]);
    assert_eq!(rt.state.formats, vec![Vec::<String>::new()]);
    assert_eq!(rt.state.format_bytes, vec![("fmt", None), ("pfmt", None)]);
    assert_eq!(rt.state.primary_texts, vec![None]);

    // Post-frame duplicates must return false without queueing work.
    for req in &reqs {
        assert!(!rt.complete_clipboard_read_empty(req.id));
    }
    assert!(!rt.has_pending_input());
}

#[test]
fn chained_read_queued_inside_completion_callback_latches_fresh_id() {
    let mut rt = runtime();

    rt.update(|_, tx| {
        tx.clipboard_formats(|s: &mut State, fmts, tx| {
            s.order.push("outer_formats");
            s.formats.push(fmts.clone());
            if let Some(mime) = fmts.first().cloned() {
                tx.read_clipboard_format(mime, |s: &mut State, data, tx| {
                    s.order.push("middle_format");
                    s.format_bytes.push(("chained", data));
                    tx.read_clipboard(|s: &mut State, content, _| {
                        s.order.push("inner_content");
                        s.contents.push(content.clone());
                    });
                });
            }
        });
    });

    let outer = rt.take_clipboard_read_requests();
    assert_eq!(outer.len(), 1);
    assert_eq!(outer[0].kind, ClipboardReadKind::Formats);
    assert!(rt.complete_clipboard_formats(outer[0].id, vec!["application/x-chain".into()]));
    rt.frame(0.0);

    let middle = rt.take_clipboard_read_requests();
    assert_eq!(middle.len(), 1);
    assert_eq!(
        middle[0].kind,
        ClipboardReadKind::Format { mime: "application/x-chain".into() }
    );
    assert!(middle[0].id > outer[0].id);
    assert!(rt.complete_clipboard_format_read(middle[0].id, Some(b"payload".to_vec())));
    rt.frame(0.0);

    let inner = rt.take_clipboard_read_requests();
    assert_eq!(inner.len(), 1);
    assert_eq!(inner[0].kind, ClipboardReadKind::Content);
    assert!(inner[0].id > middle[0].id);
    assert!(rt.complete_clipboard_read(inner[0].id, ClipboardContent::new("final")));
    rt.frame(0.0);

    assert!(rt.take_clipboard_read_requests().is_empty());
    assert_eq!(
        rt.state.order,
        vec!["outer_formats", "middle_format", "inner_content"],
    );
    assert_eq!(rt.state.formats, vec![vec!["application/x-chain".to_owned()]]);
    assert_eq!(rt.state.format_bytes, vec![("chained", Some(b"payload".to_vec()))]);
    assert_eq!(rt.state.contents.len(), 1);
    assert_eq!(rt.state.contents[0].text(), "final");
}

#[test]
fn use_clipboard_auto_drains_and_settles_all_five_read_kinds() {
    let board = rune::clipboard::memory();
    board.set_offer(
        ClipboardOffer::new()
            .text("mem-clip")
            .html("<b>mem</b><script>bad()</script>")
            .mime("application/x-mem", b"mem-bytes".to_vec()),
    );
    board.set_primary_offer(
        ClipboardOffer::new()
            .text("mem-primary")
            .mime("application/x-mem-primary", b"prim-bytes".to_vec()),
    );

    let mut rt = Runtime::new(State::default(), view, (120.0, 80.0), Env::default());
    rt.use_clipboard(&board);
    rt.frame(0.0);

    rt.update(|_, tx| {
        tx.read_clipboard(|s: &mut State, content, _| s.contents.push(content.clone()));
        tx.clipboard_formats(|s: &mut State, fmts, _| s.formats.push(fmts));
        tx.read_clipboard_format("application/x-mem", |s: &mut State, data, _| {
            s.format_bytes.push(("clip", data));
        });
        tx.read_primary_selection(|s: &mut State, text, _| s.primary_texts.push(text));
        tx.read_primary_selection_format("application/x-mem-primary", |s: &mut State, data, _| {
            s.format_bytes.push(("primary", data));
        });
    });

    // Memory clipboard drains and settles requests automatically on latch.
    assert!(rt.take_clipboard_read_requests().is_empty());

    rt.frame(0.0);
    assert_eq!(rt.state.contents.len(), 1);
    assert_eq!(rt.state.contents[0].text(), "mem-clip");
    assert_eq!(rt.state.contents[0].html(), Some("<b>mem</b>"));
    assert_eq!(rt.state.formats.len(), 1);
    assert!(rt.state.formats[0].iter().any(|m| m == "application/x-mem"));
    assert_eq!(
        rt.state.format_bytes,
        vec![
            ("clip", Some(b"mem-bytes".to_vec())),
            ("primary", Some(b"prim-bytes".to_vec())),
        ],
    );
    assert_eq!(rt.state.primary_texts, vec![Some("mem-primary".to_owned())]);
}

#[test]
fn single_update_interleaved_kinds_drain_in_exact_call_order() {
    let mut rt = runtime();

    // Queue mixed read kinds (including repeated kinds in non-grouped order) inside ONE Tx.
    rt.update(|_, tx| {
        tx.read_clipboard(|s: &mut State, c, _| {
            s.order.push("c1");
            s.contents.push(c.clone());
        });
        tx.clipboard_formats(|s: &mut State, fmts, _| {
            s.order.push("f1");
            s.formats.push(fmts);
        });
        tx.read_clipboard_format("application/x-interleaved", |s: &mut State, data, _| {
            s.order.push("fmt1");
            s.format_bytes.push(("fmt1", data));
        });
        tx.read_clipboard(|s: &mut State, c, _| {
            s.order.push("c2");
            s.contents.push(c.clone());
        });
        tx.read_primary_selection(|s: &mut State, text, _| {
            s.order.push("p1");
            s.primary_texts.push(text);
        });
        tx.read_primary_selection_format("text/plain;charset=utf-8", |s: &mut State, data, _| {
            s.order.push("pfmt1");
            s.format_bytes.push(("pfmt1", data));
        });
        tx.clipboard_formats_erased(|s, fmts, _| {
            let s = s.downcast::<State>();
            s.order.push("f2_erased");
            s.formats.push(fmts);
        });
        tx.read_clipboard_erased(|s, c, _| {
            let s = s.downcast::<State>();
            s.order.push("c3_erased");
            s.contents.push(c.clone());
        });
    });

    let reqs = rt.take_clipboard_read_requests();
    assert_eq!(reqs.len(), 8);
    for pair in reqs.windows(2) {
        assert!(pair[1].id > pair[0].id, "ids must strictly increase in single-Tx FIFO order");
    }
    let kinds: Vec<&ClipboardReadKind> = reqs.iter().map(|r| &r.kind).collect();
    assert_eq!(
        kinds,
        vec![
            &ClipboardReadKind::Content,
            &ClipboardReadKind::Formats,
            &ClipboardReadKind::Format { mime: "application/x-interleaved".into() },
            &ClipboardReadKind::Content,
            &ClipboardReadKind::PrimarySelection,
            &ClipboardReadKind::PrimarySelectionFormat { mime: "text/plain;charset=utf-8".into() },
            &ClipboardReadKind::Formats,
            &ClipboardReadKind::Content,
        ],
    );

    assert!(rt.complete_clipboard_read(reqs[0].id, ClipboardContent::new("first")));
    assert!(rt.complete_clipboard_formats(reqs[1].id, vec!["text/plain".into()]));
    assert!(rt.complete_clipboard_format_read(reqs[2].id, Some(b"interleaved".to_vec())));
    assert!(rt.complete_clipboard_read(reqs[3].id, ClipboardContent::new("second")));
    assert!(rt.complete_primary_selection_read(reqs[4].id, Some("prim".into())));
    assert!(rt.complete_clipboard_format_read(reqs[5].id, Some(b"prim-utf8".to_vec())));
    assert!(rt.complete_clipboard_formats(reqs[6].id, vec!["application/json".into()]));
    assert!(rt.complete_clipboard_read(reqs[7].id, ClipboardContent::new("third")));

    rt.frame(0.0);
    assert_eq!(
        rt.state.order,
        vec!["c1", "f1", "fmt1", "c2", "p1", "pfmt1", "f2_erased", "c3_erased"],
    );
    assert_eq!(
        rt.state.contents.iter().map(ClipboardContent::text).collect::<Vec<_>>(),
        vec!["first", "second", "third"],
    );
    assert_eq!(
        rt.state.formats,
        vec![vec!["text/plain".to_owned()], vec!["application/json".to_owned()]],
    );
    assert_eq!(
        rt.state.format_bytes,
        vec![
            ("fmt1", Some(b"interleaved".to_vec())),
            ("pfmt1", Some(b"prim-utf8".to_vec())),
        ],
    );
    assert_eq!(rt.state.primary_texts, vec![Some("prim".to_owned())]);
    assert!(!rt.has_pending_input());
}
