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
