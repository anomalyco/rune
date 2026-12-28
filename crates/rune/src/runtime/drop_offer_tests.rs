//! Tests for external MIME-offer drop targets (`El::on_drop_offer`, `DropInfo::mimes`,
//! `Tx::read_drop_format`, `Tx::cancel_drop_read`, and `Tx::finish_drop`).

use crate::drag_out::{DragOperation, DragOperations};
use crate::el::{DropFeedback, DropReadError, FileDragId};
use crate::window::{FileDrop, FileStep};
use crate::{Cx, El, Env, Mods, Runtime, el, row};

#[derive(Default)]
struct OfferApp {
    over: bool,
    seen_mimes: Vec<String>,
    dropped_id: Option<FileDragId>,
    results: Vec<(String, Result<Vec<u8>, DropReadError>)>,
    texts: Vec<String>,
    retry_text_on_err: bool,
    with_text_on_same: bool,
    require_png: bool,
    auto_finish: bool,
}

fn view(s: &OfferApp, _: &mut Cx<OfferApp>) -> El {
    let mut pane = el()
        .key("offer-pane")
        .size(100.0, 100.0)
        .on_drop_hover(|s: &mut OfferApp, over, _| s.over = over)
        .drop_feedback(|s: &OfferApp, info| {
            if s.require_png && !info.mimes().iter().any(|m| m == "image/png") {
                return DropFeedback::none();
            }
            DropFeedback::copy()
        })
        .on_drop_offer(|s: &mut OfferApp, offer, tx| {
            let id = offer.id();
            s.dropped_id = Some(id);
            s.seen_mimes = offer.mimes().to_vec();
            let first = if offer.has_mime("image/png") {
                "image/png"
            } else if offer.has_mime("text/uri-list") {
                "text/uri-list"
            } else {
                "text/plain"
            };
            let first_owned = first.to_owned();
            tx.read_drop_format(id, first, 16, move |s: &mut OfferApp, res, tx| {
                let failed = res.is_err();
                s.results.push((first_owned, res));
                if failed && s.retry_text_on_err {
                    tx.read_drop_format(id, "text/plain", 64, move |s: &mut OfferApp, res2, tx| {
                        let ok = res2.is_ok();
                        s.results.push(("text/plain".to_owned(), res2));
                        if s.auto_finish {
                            tx.finish_drop(id, ok.then_some(DragOperation::Copy));
                        }
                    });
                } else if s.auto_finish {
                    tx.finish_drop(id, (!failed).then_some(DragOperation::Copy));
                }
            });
        });
    if s.with_text_on_same {
        pane = pane.on_drop_text(|s: &mut OfferApp, text, _| s.texts.push(text.to_owned()));
    }
    let text_sibling = el()
        .key("text-pane")
        .size(100.0, 100.0)
        .on_drop_text(|s: &mut OfferApp, text, _| s.texts.push(text.to_owned()));
    row().size(200.0, 100.0).child(pane).child(text_sibling)
}

#[test]
fn hover_does_not_read_and_drop_supports_fallback_mime_before_finish() {
    let mut rt = Runtime::new(
        OfferApp { retry_text_on_err: true, auto_finish: true, require_png: true, with_text_on_same: true, ..Default::default() },
        view,
        (200.0, 100.0),
        Env::default(),
    );
    rt.frame(0.0);
    assert_eq!(rt.core().drop_target_kinds_all(), (false, true, true));
    assert!(rt.core().has_drop_targets());

    let mimes = vec!["image/png".to_owned(), "text/plain".to_owned()];
    rt.drag_offer(mimes.clone(), Some((20.0, 20.0)));
    rt.frame(0.0);
    assert!(rt.state.over);
    assert_eq!(rt.drop_feedback().and_then(DropFeedback::operation), Some(DragOperation::Copy));
    assert!(rt.take_drop_read_requests().is_empty(), "hover must not start any payload read");

    rt.drop_offer(mimes.clone(), Some((20.0, 20.0)));
    rt.frame(0.0);
    assert!(!rt.state.over);
    assert!(rt.state.texts.is_empty(), "on_drop_offer must beat on_drop_text on the same element");
    assert_eq!(rt.state.seen_mimes, mimes);
    let drag_id = rt.state.dropped_id.expect("offer delivered");

    let reqs = rt.take_drop_read_requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].drag_id, drag_id);
    assert_eq!(reqs[0].mime, "image/png");
    assert_eq!(reqs[0].max_bytes, 16);
    assert!(rt.core().has_pending_drop_finish());
    assert!(rt.core_mut().take_drop_finishes().is_empty());

    // First format exceeds byte cap -> callback retries text/plain on the same open offer.
    assert!(rt.complete_drop_read(reqs[0].read_id, Err(DropReadError::TooLarge)));
    assert!(!rt.complete_drop_read(reqs[0].read_id, Ok(b"dup".to_vec())));
    rt.frame(0.0);
    let retry = rt.take_drop_read_requests();
    assert_eq!(retry.len(), 1);
    assert_eq!(retry[0].drag_id, drag_id);
    assert_eq!(retry[0].mime, "text/plain");
    assert!(rt.core_mut().take_drop_finishes().is_empty());

    assert!(rt.complete_drop_read(retry[0].read_id, Ok(b"hello".to_vec())));
    rt.frame(0.0);
    assert_eq!(
        rt.state.results,
        vec![
            ("image/png".to_owned(), Err(DropReadError::TooLarge)),
            ("text/plain".to_owned(), Ok(b"hello".to_vec())),
        ]
    );
    assert_eq!(rt.core_mut().take_drop_finishes(), vec![(drag_id, Some(DragOperation::Copy))]);
    assert!(!rt.core().has_pending_drop_finish());

    // Stale read after finish_drop yields Unavailable immediately without calling the host.
    rt.update(|_, tx| {
        tx.read_drop_format(drag_id, "text/plain", 64, |s: &mut OfferApp, res, _| {
            s.results.push(("stale".to_owned(), res));
        });
    });
    assert!(rt.take_drop_read_requests().is_empty());
    rt.frame(0.0);
    assert_eq!(rt.state.results.last(), Some(&("stale".to_owned(), Err(DropReadError::Unavailable))));
}

#[test]
fn rejected_feedback_and_cancel_and_supersede_never_deliver_payload() {
    let mut rt = Runtime::new(
        OfferApp { require_png: true, ..Default::default() },
        view,
        (200.0, 100.0),
        Env::default(),
    );
    rt.frame(0.0);

    // Unsupported MIME rejected by drop_feedback on hover and drop.
    let bad = vec!["application/x-unknown".to_owned()];
    rt.drag_offer(bad.clone(), Some((20.0, 20.0)));
    rt.frame(0.0);
    assert_eq!(rt.drop_feedback().and_then(DropFeedback::operation), None);
    rt.drop_offer_with(bad, Some((20.0, 20.0)), Mods::default(), DragOperations::COPY, Some(DragOperation::Copy));
    rt.frame(0.0);
    assert!(rt.state.dropped_id.is_none());
    assert!(rt.take_drop_read_requests().is_empty());
    let finishes = rt.core_mut().take_drop_finishes();
    assert_eq!(finishes.len(), 1);
    assert_eq!(finishes[0].1, None);

    // Cancel an in-flight read while keeping the offer open for a retry, then supersede with a new drag.
    let mimes = vec!["image/png".to_owned(), "text/uri-list".to_owned()];
    rt.drop_offer(mimes, Some((20.0, 20.0)));
    rt.frame(0.0);
    let id = rt.state.dropped_id.expect("offer delivered");
    let req1 = rt.take_drop_read_requests().pop().expect("first read");

    rt.update(|_, tx| tx.cancel_drop_read(id));
    assert_eq!(rt.take_drop_read_cancels(), vec![id]);
    assert!(!rt.complete_drop_read(req1.read_id, Ok(b"late".to_vec())));
    rt.frame(0.0);
    assert_eq!(rt.state.results, vec![("image/png".to_owned(), Err(DropReadError::Cancelled))]);
    assert!(rt.core().has_pending_drop_finish(), "offer remains open after cancel_drop_read");

    // Request raw text/uri-list (e.g. non-local sftp:// URI) on the same offer, then finish(None).
    rt.update(|_, tx| {
        tx.read_drop_format(id, "text/uri-list", 128, |s: &mut OfferApp, res, _| {
            s.results.push(("text/uri-list".to_owned(), res));
        });
    });
    let req2 = rt.take_drop_read_requests().pop().expect("second read");
    assert_eq!(req2.mime, "text/uri-list");
    rt.drag_offer(vec!["image/png".to_owned()], Some((20.0, 20.0)));
    assert_eq!(rt.take_drop_read_cancels(), vec![id]);
    assert_eq!(rt.core_mut().take_drop_finishes(), vec![(id, None)]);
    rt.frame(0.0);
    assert_eq!(rt.state.results.last(), Some(&("text/uri-list".to_owned(), Err(DropReadError::Cancelled))));
}

#[test]
fn sibling_text_target_receives_fallback_and_file_step_dispatch_routes_offers() {
    let mut rt = Runtime::new(OfferApp::default(), view, (200.0, 100.0), Env::default());
    rt.frame(0.0);

    let mut fd = FileDrop::default();
    let queued = fd.dispatch_steps(
        rt.core_mut(),
        vec![
            FileStep::EnterOfferWith {
                mimes: vec!["image/png".to_owned(), "text/plain;charset=utf-8".to_owned()],
                at: (150.0, 20.0),
                mods: Mods::default(),
                allowed: DragOperations::COPY,
                operation: Some(DragOperation::Copy),
            },
            FileStep::DropOfferWith {
                mimes: vec!["image/png".to_owned(), "text/plain;charset=utf-8".to_owned()],
                at: (150.0, 20.0),
                mods: Mods::default(),
                allowed: DragOperations::COPY,
                operation: Some(DragOperation::Copy),
            },
        ],
        |_| None,
        |_| None,
    );
    assert!(queued);
    rt.frame(0.0);
    let req = rt.take_drop_read_requests().pop().expect("text fallback read");
    assert_eq!(req.mime, "text/plain;charset=utf-8");

    assert!(fd.dispatch_steps(
        rt.core_mut(),
        vec![FileStep::DropReadResult { read_id: req.read_id, result: Ok(b"notes".to_vec()) }],
        |_| None,
        |_| None,
    ));
    rt.frame(0.0);
    assert_eq!(rt.state.texts, vec!["notes".to_owned()]);
    assert_eq!(rt.core_mut().take_drop_finishes(), vec![(req.drag_id, Some(DragOperation::Copy))]);
}
#[derive(Default)]
struct PreviewApp {
    preview_cap: usize,
    hover_events: Vec<bool>,
    move_ops: Vec<Option<DragOperation>>,
    dropped_op: Option<Option<DragOperation>>,
    dropped_id: Option<FileDragId>,
    read_results: Vec<(String, Result<Vec<u8>, DropReadError>)>,
    read_cap: usize,
}

fn preview_view(s: &PreviewApp, _: &mut Cx<PreviewApp>) -> El {
    let cap = s.preview_cap;
    let opt_in = el()
        .key("preview-pane")
        .size(100.0, 100.0)
        .preview_drop_uris(cap)
        .on_drop_hover(|s: &mut PreviewApp, over, _| s.hover_events.push(over))
        .on_drop_move(|s: &mut PreviewApp, _, tx| s.move_ops.push(tx.drop_operation()))
        .drop_feedback(|_: &PreviewApp, info| {
            let Some(raw) = info.uri_list() else {
                // Provisional feedback while preview is pending/unavailable/oversized/timed out.
                return DropFeedback::copy();
            };
            assert!(!raw.is_empty());
            let uris: Vec<&str> = info.uris().collect();
            if uris.iter().any(|u| *u == "file:///parent%20dir") {
                // Dragging a folder onto its own descendant: reject.
                DropFeedback::none()
            } else if uris.iter().any(|u| u.starts_with("sftp://") || u.starts_with("smb://")) {
                DropFeedback::copy()
            } else {
                DropFeedback::move_files()
            }
        })
        .on_drop_offer(|s: &mut PreviewApp, offer, tx| {
            let id = offer.id();
            s.dropped_id = Some(id);
            s.dropped_op = Some(offer.operation());
            let read_cap = if s.read_cap == 0 { 256 } else { s.read_cap };
            tx.read_drop_format(id, "text/uri-list", read_cap, move |s: &mut PreviewApp, res, tx| {
                s.read_results.push(("text/uri-list".to_owned(), res));
                tx.read_drop_format(id, "text/plain", 64, move |s: &mut PreviewApp, res2, tx| {
                    s.read_results.push(("text/plain".to_owned(), res2));
                    tx.finish_drop(id, Some(DragOperation::Move));
                });
            });
        });
    let plain = el()
        .key("plain-pane")
        .size(100.0, 100.0)
        .drop_feedback(|_: &PreviewApp, info| {
            assert!(info.uri_list().is_none(), "non-opt-in target must not receive preview bytes");
            DropFeedback::copy()
        })
        .on_drop_offer(|_: &mut PreviewApp, _, _| {});
    row().size(200.0, 100.0).child(opt_in).child(plain)
}

#[test]
fn uri_preview_is_opt_in_refreshes_stationary_feedback_and_preserves_single_shot_copy() {
    let mut rt = Runtime::new(
        PreviewApp { preview_cap: 256, ..Default::default() },
        preview_view,
        (200.0, 100.0),
        Env::default(),
    );
    rt.frame(0.0);

    let allowed = DragOperations::COPY | DragOperations::MOVE;
    let mimes = vec!["text/uri-list".to_owned(), "text/plain".to_owned()];

    // Non-opt-in sibling reads nothing on hover.
    rt.drag_offer_with(mimes.clone(), Some((150.0, 20.0)), Mods::default(), allowed);
    rt.frame(0.0);
    assert!(rt.take_drop_read_requests().is_empty());

    // Non-uri-list offer on the opt-in target reads nothing on hover.
    rt.drag_offer_with(vec!["image/png".to_owned()], Some((20.0, 20.0)), Mods::default(), allowed);
    rt.frame(0.0);
    assert!(rt.take_drop_read_requests().is_empty());
    rt.drag_files_leave();
    rt.frame(0.0);
    rt.state.hover_events.clear();
    rt.state.move_ops.clear();

    // Opt-in target hovering a text/uri-list offer returns provisional Copy and queues one read.
    rt.drag_offer_with(mimes.clone(), Some((20.0, 20.0)), Mods::default(), allowed);
    rt.frame(0.0);
    assert_eq!(rt.drop_feedback().and_then(DropFeedback::operation), Some(DragOperation::Copy));
    assert_eq!(rt.state.hover_events, vec![true]);
    let req = rt.take_drop_read_requests().pop().expect("uri-list preview request");
    assert_eq!(req.mime, "text/uri-list");
    assert_eq!(req.max_bytes, 256);
    assert!(rt.core_mut().take_drop_finishes().is_empty());

    // Moving within the same target does not queue a duplicate read while pending.
    rt.drag_files_to(Some((25.0, 20.0)));
    rt.frame(0.0);
    assert!(rt.take_drop_read_requests().is_empty());

    // Preview arrives while pointer is stationary -> refreshes feedback to Move and notifies
    // on_drop_move without re-firing on_drop_hover.
    let payload = b"# comment\r\n\r\nfile:///same-vol/a%20b.txt\r\n\0".to_vec();
    assert!(rt.complete_drop_read(req.read_id, Ok(payload.clone())));
    rt.frame(0.0);
    assert_eq!(rt.drop_feedback().and_then(DropFeedback::operation), Some(DragOperation::Move));
    assert_eq!(rt.state.hover_events, vec![true]);
    assert_eq!(rt.state.move_ops.last(), Some(&Some(DragOperation::Move)));

    // Moving to a non-opt-in sibling hides the cached preview from its DropInfo.
    rt.drag_files_to(Some((150.0, 20.0)));
    rt.frame(0.0);
    assert_eq!(rt.drop_feedback().and_then(DropFeedback::operation), Some(DragOperation::Copy));

    // Moving back reuses the cached preview with zero extra reads.
    rt.drag_files_to(Some((25.0, 20.0)));
    rt.frame(0.0);
    assert!(rt.take_drop_read_requests().is_empty());
    assert_eq!(rt.drop_feedback().and_then(DropFeedback::operation), Some(DragOperation::Move));

    // Drop: single-shot source returns Unavailable on re-read -> cached preview is delivered, and
    // a subsequent fallback read for text/plain still works before finish_drop.
    rt.drop_offer_with(mimes, Some((25.0, 20.0)), Mods::default(), allowed, None);
    rt.frame(0.0);
    assert_eq!(rt.state.dropped_op, Some(Some(DragOperation::Move)));
    let id = rt.state.dropped_id.expect("dropped");
    let drop_req = rt.take_drop_read_requests().pop().expect("post-drop uri-list read");
    assert_eq!(drop_req.mime, "text/uri-list");
    assert!(rt.complete_drop_read(drop_req.read_id, Err(DropReadError::Unavailable)));
    rt.frame(0.0);
    let plain_req = rt.take_drop_read_requests().pop().expect("post-drop text/plain read");
    assert_eq!(plain_req.mime, "text/plain");
    assert!(rt.complete_drop_read(plain_req.read_id, Ok(b"fallback".to_vec())));
    rt.frame(0.0);
    assert_eq!(
        rt.state.read_results,
        vec![
            ("text/uri-list".to_owned(), Ok(payload)),
            ("text/plain".to_owned(), Ok(b"fallback".to_vec())),
        ]
    );
    assert_eq!(rt.core_mut().take_drop_finishes(), vec![(id, Some(DragOperation::Move))]);
}

#[test]
fn uri_preview_retains_provisional_on_error_and_discards_stale_on_leave_or_replace() {
    let mut rt = Runtime::new(
        PreviewApp { preview_cap: usize::MAX, ..Default::default() },
        preview_view,
        (200.0, 100.0),
        Env::default(),
    );
    rt.frame(0.0);

    let allowed = DragOperations::COPY | DragOperations::MOVE;
    let mimes = vec!["text/uri-list".to_owned()];

    // Byte cap is clamped to MAX_DROP_URI_PREVIEW_BYTES (1 MiB); errors keep provisional feedback.
    for err in [DropReadError::Unavailable, DropReadError::TooLarge, DropReadError::TimedOut] {
        rt.drag_offer_with(mimes.clone(), Some((20.0, 20.0)), Mods::default(), allowed);
        rt.frame(0.0);
        let req = rt.take_drop_read_requests().pop().expect("preview request");
        assert_eq!(req.max_bytes, 1024 * 1024);
        assert!(!rt.complete_drop_read(req.read_id, Err(err)));
        rt.drag_files_to(Some((30.0, 20.0)));
        rt.frame(0.0);
        assert_eq!(rt.drop_feedback().and_then(DropFeedback::operation), Some(DragOperation::Copy));
        assert!(rt.take_drop_read_requests().is_empty(), "must not retry failed preview on move");
        rt.drag_files_leave();
        rt.frame(0.0);
    }

    // Leave cancels in-flight preview and discards a late reply.
    rt.drag_offer_with(mimes.clone(), Some((20.0, 20.0)), Mods::default(), allowed);
    rt.frame(0.0);
    let r_leave = rt.take_drop_read_requests().pop().expect("preview before leave");
    rt.drag_files_leave();
    assert_eq!(rt.take_drop_read_cancels(), vec![r_leave.drag_id]);
    assert!(!rt.complete_drop_read(r_leave.read_id, Ok(b"file:///a\r\n".to_vec())));
    rt.frame(0.0);

    // Direct offer replacement (without leave) cancels the old preview and discards its late reply.
    rt.drag_offer_with(mimes.clone(), Some((20.0, 20.0)), Mods::default(), allowed);
    rt.frame(0.0);
    let r_old = rt.take_drop_read_requests().pop().expect("old preview");
    rt.drag_offer_with(mimes.clone(), Some((20.0, 20.0)), Mods::default(), allowed);
    assert_eq!(rt.take_drop_read_cancels(), vec![r_old.drag_id]);
    assert!(!rt.complete_drop_read(r_old.read_id, Ok(b"file:///a\r\n".to_vec())));
    rt.frame(0.0);
    let r_new = rt.take_drop_read_requests().pop().expect("replacement preview");
    assert_ne!(r_new.read_id, r_old.read_id);

    // Mixed raw URIs (including percent-encoded folder) reject descendant drop on hover and drop.
    let mixed = b"sftp://host/x\r\nfile:///parent%20dir\r\nsmb://srv/y\r\n".to_vec();
    assert!(rt.complete_drop_read(r_new.read_id, Ok(mixed)));
    rt.frame(0.0);
    assert_eq!(rt.drop_feedback().and_then(DropFeedback::operation), None);
    rt.drop_offer_with(mimes, Some((20.0, 20.0)), Mods::default(), allowed, Some(DragOperation::Copy));
    rt.frame(0.0);
    assert!(rt.state.dropped_id.is_none(), "preview-rejected target must refuse drop");
    let finishes = rt.core_mut().take_drop_finishes();
    assert_eq!(finishes.len(), 1);
    assert_eq!(finishes[0].1, None);
}
