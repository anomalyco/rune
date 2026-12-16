use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use super::*;
use crate::open_url::incoming::{Glue, Inbox};
use crate::{App, AppSpec, Cx, Env, Runtime, el};

const SAMPLE_PNG: [u8; 16] = [
    0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D', b'R',
];

#[test]
fn spotlight_item_defaults_and_normalization() {
    let basic = SpotlightItem::new("  note:1\0  ", "  Quarterly\0 Plan  ");
    assert_eq!(basic.id(), "note:1");
    assert_eq!(basic.title(), "Quarterly Plan");
    assert_eq!(basic.domain_id(), None);
    assert_eq!(basic.description_text(), None);
    assert!(basic.keyword_list().is_empty());
    assert_eq!(basic.content_type_id(), DEFAULT_CONTENT_TYPE);
    assert_eq!(SPOTLIGHT_ACTION_TYPE, "com.apple.corespotlightitem");
    assert_eq!(SPOTLIGHT_ACTIVITY_ID_KEY, "kCSSearchableItemActivityIdentifier");
    assert_eq!(basic.thumbnail_png_bytes(), None);
    assert_eq!(basic.thumbnail_url_str(), None);
    assert_eq!(basic.expiration_unix_secs(), None);
    assert_eq!(basic.validate(), Ok(()));

    let rich = SpotlightItem::new("doc-42", "Architecture Notes")
        .domain("  com.example.docs  ")
        .description("  CoreSpotlight design summary  ")
        .keyword("  search ")
        .keywords(["spotlight", "", "   ", "search", "macos\0", "spotlight"])
        .content_type("  public.text  ")
        .thumbnail_png(SAMPLE_PNG.to_vec())
        .thumbnail_url("  file:///tmp/thumb.png  ")
        .expiration(UNIX_EPOCH + Duration::from_secs(1_800_000_000));
    assert_eq!(rich.domain_id(), Some("com.example.docs"));
    assert_eq!(rich.description_text(), Some("CoreSpotlight design summary"));
    assert_eq!(rich.keyword_list(), &["search", "spotlight", "macos"]);
    assert_eq!(rich.content_type_id(), "public.text");
    assert_eq!(rich.thumbnail_png_bytes(), Some(SAMPLE_PNG.as_slice()));
    assert_eq!(rich.thumbnail_url_str(), Some("file:///tmp/thumb.png"));
    assert_eq!(rich.expiration_unix_secs(), Some(1_800_000_000));
    assert_eq!(rich.validate(), Ok(()));

    // Clearing optional fields and resetting content_type to default on empty input.
    let cleared = rich
        .domain("   ")
        .description("")
        .content_type("  ")
        .thumbnail_png(Vec::<u8>::new())
        .thumbnail_url("")
        .expiration(UNIX_EPOCH - Duration::from_secs(60));
    assert_eq!(cleared.domain_id(), None);
    assert_eq!(cleared.description_text(), None);
    assert_eq!(cleared.content_type_id(), DEFAULT_CONTENT_TYPE);
    assert_eq!(cleared.thumbnail_png_bytes(), None);
    assert_eq!(cleared.thumbnail_url_str(), None);
    assert_eq!(cleared.expiration_unix_secs(), Some(-60));
    assert_eq!(cleared.validate(), Ok(()));
}

#[test]
fn spotlight_item_validation_rejects_invalid_fields() {
    assert!(matches!(
        SpotlightItem::new("", "Title").validate(),
        Err(SpotlightError::Invalid(_))
    ));
    assert!(matches!(
        SpotlightItem::new("   \0 ", "Title").validate(),
        Err(SpotlightError::Invalid(_))
    ));
    assert!(matches!(
        SpotlightItem::new("id-1", "   ").validate(),
        Err(SpotlightError::Invalid(_))
    ));
    assert!(matches!(
        SpotlightItem::new("id-1", "Title").content_type("public.text extra").validate(),
        Err(SpotlightError::Invalid(_))
    ));
    assert!(matches!(
        SpotlightItem::new("id-1", "Title").thumbnail_png(b"not-a-png".to_vec()).validate(),
        Err(SpotlightError::Invalid(_))
    ));
    assert!(matches!(
        SpotlightItem::new("id-1", "Title").thumbnail_url("https://example.com/a.png").validate(),
        Err(SpotlightError::Invalid(_))
    ));
    assert!(matches!(
        SpotlightItem::new("id-1", "Title").thumbnail_url("relative/thumb.png").validate(),
        Err(SpotlightError::Invalid(_))
    ));
    assert!(matches!(
        SpotlightItem::new("id-1", "Title").thumbnail_url("file://").validate(),
        Err(SpotlightError::Invalid(_))
    ));
    assert!(matches!(
        SpotlightItem::new("id-1", "Title").thumbnail_url("/").validate(),
        Err(SpotlightError::Invalid(_))
    ));
    assert_eq!(
        SpotlightItem::new("id-1", "Title").thumbnail_url("/tmp/icon.png").validate(),
        Ok(())
    );
    assert_eq!(
        SpotlightItem::new("id-1", "Title").thumbnail_url("file://localhost/tmp/icon.png").validate(),
        Ok(())
    );
}

#[test]
fn spotlight_functions_validate_arguments_before_platform_dispatch() {
    let invalid = SpotlightItem::new("", "Missing ID");
    assert!(matches!(spotlight_index(&[invalid]), Err(SpotlightError::Invalid(_))));
    assert!(matches!(spotlight_delete(["valid", "   "]), Err(SpotlightError::Invalid(_))));
    assert!(matches!(spotlight_delete_domain("   \0"), Err(SpotlightError::Invalid(_))));
}

#[cfg(not(target_os = "macos"))]
#[test]
fn non_macos_spotlight_is_unsupported_noop() {
    assert!(!spotlight_available());
    let item = SpotlightItem::new("doc:1", "Hello").domain("com.example.docs");
    assert_eq!(spotlight_index(&[item]), Err(SpotlightError::Unsupported));
    assert_eq!(spotlight_index(&[]), Err(SpotlightError::Unsupported));
    assert_eq!(spotlight_delete(["doc:1"]), Err(SpotlightError::Unsupported));
    assert_eq!(spotlight_delete::<[&str; 0], &str>([]), Err(SpotlightError::Unsupported));
    assert_eq!(spotlight_delete_domain("com.example.docs"), Err(SpotlightError::Unsupported));
    assert_eq!(spotlight_delete_all(), Err(SpotlightError::Unsupported));
}

#[test]
fn spotlight_replace_domain_validates_arguments_before_dispatch_without_invoking_callback() {
    let called = Arc::new(AtomicUsize::new(0));
    let item = SpotlightItem::new("doc:1", "Title").domain("com.example.docs");
    let invalid_item = SpotlightItem::new("", "Missing ID");

    assert!(matches!(
        spotlight_replace_domain("   \0", std::slice::from_ref(&item)),
        Err(SpotlightError::Invalid(_))
    ));
    assert!(matches!(
        spotlight_replace_domain("com.example.docs", std::slice::from_ref(&invalid_item)),
        Err(SpotlightError::Invalid(_))
    ));

    let c = called.clone();
    assert!(matches!(
        spotlight_replace_domain_then("   \0", std::slice::from_ref(&item), move |_| {
            c.fetch_add(1, Ordering::SeqCst);
        }),
        Err(SpotlightError::Invalid(_))
    ));
    let c = called.clone();
    assert!(matches!(
        spotlight_replace_domain_then("com.example.docs", &[invalid_item], move |_| {
            c.fetch_add(1, Ordering::SeqCst);
        }),
        Err(SpotlightError::Invalid(_))
    ));
    assert_eq!(called.load(Ordering::SeqCst), 0);
}

#[cfg(not(target_os = "macos"))]
#[test]
fn non_macos_spotlight_replace_domain_is_unsupported_without_invoking_callback() {
    let called = Arc::new(AtomicUsize::new(0));
    let item = SpotlightItem::new("doc:1", "Hello").domain("com.example.docs");
    let owned_domain = String::from("com.example.docs");

    assert_eq!(
        spotlight_replace_domain("com.example.docs", std::slice::from_ref(&item)),
        Err(SpotlightError::Unsupported)
    );
    assert_eq!(
        spotlight_replace_domain(owned_domain.clone(), &[]),
        Err(SpotlightError::Unsupported)
    );
    assert_eq!(
        spotlight_replace_domain(&owned_domain, std::slice::from_ref(&item)),
        Err(SpotlightError::Unsupported)
    );

    let c = called.clone();
    assert_eq!(
        spotlight_replace_domain_then("com.example.docs", &[item], move |_| {
            c.fetch_add(1, Ordering::SeqCst);
        }),
        Err(SpotlightError::Unsupported)
    );
    let c = called.clone();
    assert_eq!(
        spotlight_replace_domain_then(owned_domain, &[], move |_| {
            c.fetch_add(1, Ordering::SeqCst);
        }),
        Err(SpotlightError::Unsupported)
    );
    assert_eq!(called.load(Ordering::SeqCst), 0);
}

#[test]
fn headless_spotlight_replace_domain_validates_and_invokes_callback_once() {
    let outcomes = Arc::new(std::sync::Mutex::new(Vec::<Result<(), SpotlightError>>::new()));
    let valid = SpotlightItem::new("doc:1", "Headless Note");
    let invalid = SpotlightItem::new("doc:2", "   ");

    let o = outcomes.clone();
    assert!(matches!(
        replace_domain_with_headless("   ", std::slice::from_ref(&valid), true, move |res| {
            o.lock().unwrap().push(res);
        }),
        Err(SpotlightError::Invalid(_))
    ));
    let o = outcomes.clone();
    assert!(matches!(
        replace_domain_with_headless("com.example.docs", &[invalid], true, move |res| {
            o.lock().unwrap().push(res);
        }),
        Err(SpotlightError::Invalid(_))
    ));
    assert!(outcomes.lock().unwrap().is_empty());

    let o = outcomes.clone();
    assert_eq!(
        replace_domain_with_headless("  com.example.docs  ", &[valid], true, move |res| {
            o.lock().unwrap().push(res);
        }),
        Ok(())
    );
    let o = outcomes.clone();
    assert_eq!(
        replace_domain_with_headless("com.example.docs", &[], true, move |res| {
            o.lock().unwrap().push(res);
        }),
        Ok(())
    );
    assert_eq!(*outcomes.lock().unwrap(), vec![Ok(()), Ok(())]);
}

#[test]
fn effective_domain_inherits_target_when_missing_and_preserves_explicit_domains() {
    let bare = SpotlightItem::new("doc:1", "Bare");
    let same = SpotlightItem::new("doc:2", "Same").domain("com.example.app");
    let sub = SpotlightItem::new("doc:3", "Sub").domain("com.example.app.notes");

    assert_eq!(effective_domain(&bare, None), None);
    assert_eq!(effective_domain(&bare, Some("com.example.app")), Some("com.example.app"));
    assert_eq!(effective_domain(&same, Some("com.example.app")), Some("com.example.app"));
    assert_eq!(effective_domain(&sub, Some("com.example.app")), Some("com.example.app.notes"));
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RecordedStep {
    Index(Vec<String>),
    DeleteIds(Vec<String>),
    DeleteDomain(String),
    DeleteAll,
}

struct FakeHarness {
    dispatched: Arc<std::sync::Mutex<Vec<RecordedStep>>>,
    in_flight: Arc<std::sync::Mutex<Option<u64>>>,
    queue: Arc<queue::SerialQueue<Vec<String>>>,
}

impl FakeHarness {
    fn new() -> Self {
        let dispatched = Arc::new(std::sync::Mutex::new(Vec::new()));
        let in_flight = Arc::new(std::sync::Mutex::new(None));
        let d = dispatched.clone();
        let f = in_flight.clone();
        let queue = queue::SerialQueue::new(move |_q, step_id, step| {
            let mut slot = f.lock().unwrap();
            assert!(
                slot.is_none(),
                "serial queue must never dispatch a second step while one is in flight"
            );
            *slot = Some(step_id);
            let rec = match step {
                queue::Step::Index(items) => RecordedStep::Index(items),
                queue::Step::DeleteIds(ids) => RecordedStep::DeleteIds(ids),
                queue::Step::DeleteDomain(domain) => RecordedStep::DeleteDomain(domain),
                queue::Step::DeleteAll => RecordedStep::DeleteAll,
            };
            d.lock().unwrap().push(rec);
        });
        Self { dispatched, in_flight, queue }
    }

    fn complete_active(&self, outcome: Result<(), SpotlightError>) -> u64 {
        let step_id = self
            .in_flight
            .lock()
            .unwrap()
            .take()
            .expect("expected an in-flight Spotlight step");
        self.queue.complete(step_id, outcome);
        step_id
    }

    fn steps(&self) -> Vec<RecordedStep> {
        self.dispatched.lock().unwrap().clone()
    }
}

#[test]
fn serial_queue_replace_domain_deletes_before_indexing_and_reports_completion() {
    let harness = FakeHarness::new();
    let results = Arc::new(std::sync::Mutex::new(Vec::new()));
    let r = results.clone();

    harness.queue.enqueue(queue::Op::ReplaceDomain {
        domain: "com.example.docs".to_owned(),
        items: Some(vec!["doc:1".to_owned(), "doc:2".to_owned()]),
        on_done: Box::new(move |res| r.lock().unwrap().push(res)),
    });

    // Only domain deletion is dispatched first; callback has not fired yet.
    assert_eq!(harness.steps(), vec![RecordedStep::DeleteDomain("com.example.docs".to_owned())]);
    assert!(results.lock().unwrap().is_empty());

    // Completing deletion starts indexing; callback still waits for indexing to finish.
    let delete_id = harness.complete_active(Ok(()));
    assert_eq!(
        harness.steps(),
        vec![
            RecordedStep::DeleteDomain("com.example.docs".to_owned()),
            RecordedStep::Index(vec!["doc:1".to_owned(), "doc:2".to_owned()]),
        ]
    );
    assert!(results.lock().unwrap().is_empty());

    // Stale duplicate completion of the already-finished delete step is ignored.
    harness.queue.complete(delete_id, Err(SpotlightError::Failed("stale".into())));
    assert!(results.lock().unwrap().is_empty());

    // Completing indexing invokes the callback exactly once with Ok(()).
    let index_id = harness.complete_active(Ok(()));
    assert_eq!(*results.lock().unwrap(), vec![Ok(())]);
    assert!(harness.in_flight.lock().unwrap().is_none());

    // Duplicate completion of the index step is also ignored.
    harness.queue.complete(index_id, Ok(()));
    assert_eq!(*results.lock().unwrap(), vec![Ok(())]);
}

#[test]
fn serial_queue_replace_domain_aborts_index_on_delete_error_and_surfaces_index_error() {
    let harness = FakeHarness::new();
    let results = Arc::new(std::sync::Mutex::new(Vec::new()));

    let r1 = results.clone();
    harness.queue.enqueue(queue::Op::ReplaceDomain {
        domain: "com.example.docs".to_owned(),
        items: Some(vec!["doc:stale".to_owned()]),
        on_done: Box::new(move |res| r1.lock().unwrap().push(("first", res))),
    });
    let r2 = results.clone();
    harness.queue.enqueue(queue::Op::ReplaceDomain {
        domain: "com.example.docs".to_owned(),
        items: Some(vec!["doc:fresh".to_owned()]),
        on_done: Box::new(move |res| r2.lock().unwrap().push(("second", res))),
    });

    // Fail first deletion: first index is skipped and second deletion starts immediately.
    harness.complete_active(Err(SpotlightError::Failed("delete failed".into())));
    assert_eq!(
        harness.steps(),
        vec![
            RecordedStep::DeleteDomain("com.example.docs".to_owned()),
            RecordedStep::DeleteDomain("com.example.docs".to_owned()),
        ]
    );
    assert_eq!(
        *results.lock().unwrap(),
        vec![("first", Err(SpotlightError::Failed("delete failed".into())))]
    );

    // Succeed second deletion, then fail second index.
    harness.complete_active(Ok(()));
    assert_eq!(
        harness.steps(),
        vec![
            RecordedStep::DeleteDomain("com.example.docs".to_owned()),
            RecordedStep::DeleteDomain("com.example.docs".to_owned()),
            RecordedStep::Index(vec!["doc:fresh".to_owned()]),
        ]
    );
    harness.complete_active(Err(SpotlightError::Failed("index failed".into())));
    assert_eq!(
        *results.lock().unwrap(),
        vec![
            ("first", Err(SpotlightError::Failed("delete failed".into()))),
            ("second", Err(SpotlightError::Failed("index failed".into()))),
        ]
    );
    assert!(harness.in_flight.lock().unwrap().is_none());
}

#[test]
fn serial_queue_replace_domain_empty_items_skips_index_step() {
    let harness = FakeHarness::new();
    let results = Arc::new(std::sync::Mutex::new(Vec::new()));
    let r = results.clone();

    harness.queue.enqueue(queue::Op::ReplaceDomain {
        domain: "com.example.empty".to_owned(),
        items: None,
        on_done: Box::new(move |res| r.lock().unwrap().push(res)),
    });

    assert_eq!(harness.steps(), vec![RecordedStep::DeleteDomain("com.example.empty".to_owned())]);
    harness.complete_active(Ok(()));
    assert_eq!(harness.steps(), vec![RecordedStep::DeleteDomain("com.example.empty".to_owned())]);
    assert_eq!(*results.lock().unwrap(), vec![Ok(())]);
    assert!(harness.in_flight.lock().unwrap().is_none());
}

#[test]
fn serial_queue_orders_concurrent_replaces_and_mixed_operations_fifo() {
    let harness = FakeHarness::new();
    let done_order = Arc::new(std::sync::Mutex::new(Vec::<&'static str>::new()));

    let d1 = done_order.clone();
    harness.queue.enqueue(queue::Op::ReplaceDomain {
        domain: "com.example.docs".to_owned(),
        items: Some(vec!["v1".to_owned()]),
        on_done: Box::new(move |res| {
            assert_eq!(res, Ok(()));
            d1.lock().unwrap().push("replace_v1");
        }),
    });
    let d2 = done_order.clone();
    harness.queue.enqueue(queue::Op::ReplaceDomain {
        domain: "com.example.docs".to_owned(),
        items: Some(vec!["v2".to_owned()]),
        on_done: Box::new(move |res| {
            assert_eq!(res, Ok(()));
            d2.lock().unwrap().push("replace_v2");
        }),
    });
    let d3 = done_order.clone();
    harness.queue.enqueue(queue::Op::DeleteIds {
        ids: vec!["v2".to_owned()],
        on_done: Box::new(move |res| {
            assert_eq!(res, Ok(()));
            d3.lock().unwrap().push("delete_ids");
        }),
    });
    let d4 = done_order.clone();
    harness.queue.enqueue(queue::Op::Index {
        items: vec!["v3".to_owned()],
        on_done: Box::new(move |res| {
            assert_eq!(res, Ok(()));
            d4.lock().unwrap().push("index");
        }),
    });
    let d5 = done_order.clone();
    harness.queue.enqueue(queue::Op::DeleteDomain {
        domain: "com.example.other".to_owned(),
        on_done: Box::new(move |res| {
            assert_eq!(res, Ok(()));
            d5.lock().unwrap().push("delete_domain");
        }),
    });
    let d6 = done_order.clone();
    harness.queue.enqueue(queue::Op::DeleteAll {
        on_done: Box::new(move |res| {
            assert_eq!(res, Ok(()));
            d6.lock().unwrap().push("delete_all");
        }),
    });

    // Step through every in-flight operation in order:
    // replace_v1 (delete + index), replace_v2 (delete + index), delete_ids, index, delete_domain, delete_all.
    for _ in 0..8 {
        harness.complete_active(Ok(()));
    }
    assert!(harness.in_flight.lock().unwrap().is_none());
    assert_eq!(
        harness.steps(),
        vec![
            RecordedStep::DeleteDomain("com.example.docs".to_owned()),
            RecordedStep::Index(vec!["v1".to_owned()]),
            RecordedStep::DeleteDomain("com.example.docs".to_owned()),
            RecordedStep::Index(vec!["v2".to_owned()]),
            RecordedStep::DeleteIds(vec!["v2".to_owned()]),
            RecordedStep::Index(vec!["v3".to_owned()]),
            RecordedStep::DeleteDomain("com.example.other".to_owned()),
            RecordedStep::DeleteAll,
        ]
    );
    assert_eq!(
        *done_order.lock().unwrap(),
        vec!["replace_v1", "replace_v2", "delete_ids", "index", "delete_domain", "delete_all"]
    );
}

#[test]
fn serial_queue_allows_reentrant_enqueue_and_recovers_from_panicking_callback() {
    let harness = FakeHarness::new();
    let log = Arc::new(std::sync::Mutex::new(Vec::<&'static str>::new()));

    // First op fails and retries re-entrantly from inside its own `on_done` while no other op is pending.
    let q_retry = harness.queue.clone();
    let log_retry = log.clone();
    harness.queue.enqueue(queue::Op::ReplaceDomain {
        domain: "com.example.retry".to_owned(),
        items: Some(vec!["doc:1".to_owned()]),
        on_done: Box::new(move |res| {
            assert!(res.is_err());
            log_retry.lock().unwrap().push("first_failed");
            let log_inner = log_retry.clone();
            q_retry.enqueue(queue::Op::ReplaceDomain {
                domain: "com.example.retry".to_owned(),
                items: None,
                on_done: Box::new(move |retry_res| {
                    assert_eq!(retry_res, Ok(()));
                    log_inner.lock().unwrap().push("retry_ok");
                }),
            });
        }),
    });

    harness.complete_active(Err(SpotlightError::Failed("transient".into())));
    // The re-entrant retry immediately dispatched its DeleteDomain step without deadlocking.
    harness.complete_active(Ok(()));
    assert_eq!(*log.lock().unwrap(), vec!["first_failed", "retry_ok"]);

    // Now test that a panic inside op 1's `on_done` still dispatches queued op 2.
    let log_after_panic = log.clone();
    harness.queue.enqueue(queue::Op::DeleteAll {
        on_done: Box::new(|_| panic!("boom in user callback")),
    });
    harness.queue.enqueue(queue::Op::DeleteDomain {
        domain: "com.example.survivor".to_owned(),
        on_done: Box::new(move |res| {
            assert_eq!(res, Ok(()));
            log_after_panic.lock().unwrap().push("survivor_ok");
        }),
    });

    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        harness.complete_active(Ok(()));
    }));
    assert!(panicked.is_err());
    // Survivor step was already dispatched during unwind and completes cleanly.
    harness.complete_active(Ok(()));
    assert_eq!(*log.lock().unwrap(), vec!["first_failed", "retry_ok", "survivor_ok"]);
}

#[test]
fn serial_queue_handles_synchronous_dispatch_failure_without_deadlock() {
    let outcomes = Arc::new(std::sync::Mutex::new(Vec::<Result<(), SpotlightError>>::new()));
    let queue = queue::SerialQueue::<Vec<String>>::new(|q, step_id, _step| {
        q.complete(step_id, Err(SpotlightError::Unsupported));
    });

    let o1 = outcomes.clone();
    queue.enqueue(queue::Op::ReplaceDomain {
        domain: "com.example.sync".to_owned(),
        items: Some(vec!["doc:1".to_owned()]),
        on_done: Box::new(move |res| o1.lock().unwrap().push(res)),
    });
    let o2 = outcomes.clone();
    queue.enqueue(queue::Op::DeleteAll {
        on_done: Box::new(move |res| o2.lock().unwrap().push(res)),
    });

    assert_eq!(
        *outcomes.lock().unwrap(),
        vec![Err(SpotlightError::Unsupported), Err(SpotlightError::Unsupported)]
    );
}

#[derive(Default)]
struct FakeGlue {
    installed: AtomicBool,
}

impl Glue for FakeGlue {
    fn handled_elsewhere(&self) -> bool { false }
    fn install(&self) -> bool {
        self.installed.store(true, Ordering::SeqCst);
        true
    }
    fn remove(&self) {
        self.installed.store(false, Ordering::SeqCst);
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn on_spotlight_open_buffers_at_launch_wakes_active_window_and_hands_off_on_drop() {
    let inbox: &'static Inbox<String> = Box::leak(Box::new(Inbox::new()));
    let glue = FakeGlue::default();

    let make_app = || {
        let spec = AppSpec::new(
            "spotlight",
            (120.0, 120.0),
            Vec::<String>::new,
            |_: &Vec<String>, _: &mut Cx<Vec<String>>| el(),
        );
        App::new(spec).on_spotlight_open(|opened, id, _| opened.push(id))
    };

    let first = make_app();
    let second = make_app();

    inbox.prepare(&glue);
    assert!(glue.installed.load(Ordering::SeqCst));
    assert!(inbox.try_receive("doc:launch".to_owned()), "buffered before window starts");

    let first_guard = inbox.listen_spotlight(&first, &glue).expect("first listens");
    let _second_guard = inbox.listen_spotlight(&second, &glue).expect("second listens");
    inbox.settle(&glue);
    assert!(glue.installed.load(Ordering::SeqCst));

    let wakes = Arc::new(AtomicUsize::new(0));
    let w = wakes.clone();
    first.shared.connect(Arc::new(move || {
        w.fetch_add(1, Ordering::SeqCst);
    }));
    let before = wakes.load(Ordering::SeqCst);

    assert!(inbox.try_receive("doc:live".to_owned()));
    assert_eq!(wakes.load(Ordering::SeqCst), before + 1);
    assert!(first.shared.has_updates());

    drop(first_guard);
    assert!(inbox.try_receive("doc:handoff".to_owned()));

    let mut rt1 = Runtime::new(
        Vec::<String>::new(),
        |_: &Vec<String>, _: &mut Cx<Vec<String>>| el(),
        (120.0, 120.0),
        Env::default(),
    );
    let mut rt2 = Runtime::new(
        Vec::<String>::new(),
        |_: &Vec<String>, _: &mut Cx<Vec<String>>| el(),
        (120.0, 120.0),
        Env::default(),
    );
    let _ = first.shared.drain_window_with_args(
        &mut rt1,
        None,
        first.on_spotlight_open.as_ref(),
        |_| {},
    );
    let _ = second.shared.drain_window_with_args(
        &mut rt2,
        None,
        second.on_spotlight_open.as_ref(),
        |_| {},
    );
    assert_eq!(rt1.state, vec!["doc:launch", "doc:live"]);
    assert_eq!(rt2.state, vec!["doc:handoff"]);
}

#[test]
fn settled_spotlight_inbox_without_listener_removes_glue_and_returns_false() {
    let inbox: &'static Inbox<String> = Box::leak(Box::new(Inbox::new()));
    let glue = FakeGlue::default();
    let plain = App::new(AppSpec::new("plain", (100.0, 100.0), || (), |_, _| el()));

    inbox.prepare(&glue);
    assert!(glue.installed.load(Ordering::SeqCst));
    assert!(inbox.listen_spotlight(&plain, &glue).is_none());
    inbox.settle(&glue);
    assert!(!glue.installed.load(Ordering::SeqCst));
    assert!(
        !inbox.try_receive("doc:ignored".to_owned()),
        "settled inbox with no on_spotlight_open listener reports unhandled"
    );
}

#[cfg(target_os = "macos")]
#[test]
#[allow(unsafe_code)]
fn macos_continue_user_activity_type_encoding_and_payload_extraction() {
    use rune_objc::foundation::NSNumber;
    use rune_objc::{AnyObject, NSString, Retained, autoreleasepool, class, lookup_class, msg_send};

    // TODO(rune-objc): switch to `rune_objc::{Class, Method, Sel}` (and drop the allow) once
    // `platform/macos/traffic_lights.rs` and `a11y/macos/app.rs` migrate off `objc2`. Matches
    // their exact `extern` signatures on `dev` to avoid `clashing_extern_declarations`.
    #[link(name = "objc", kind = "dylib")]
    #[allow(clashing_extern_declarations)]
    unsafe extern "C" {
        fn class_getInstanceMethod(
            class: *const objc2::runtime::AnyClass,
            selector: objc2::runtime::Sel,
        ) -> *const std::ffi::c_void;
        fn method_getTypeEncoding(method: *const std::ffi::c_void) -> *const std::ffi::c_char;
    }

    if let Some(cls) = lookup_class(c"RuneApplicationDelegate") {
        // SAFETY: `rune_objc::Class` and `objc2::runtime::AnyClass` are both opaque wrappers over
        // `objc_class`; `cls` is a loaded class and the selector is registered by `objc2::sel!`.
        let method = unsafe {
            class_getInstanceMethod(
                std::ptr::from_ref(cls).cast::<objc2::runtime::AnyClass>(),
                objc2::sel!(application:continueUserActivity:restorationHandler:),
            )
        };
        if !method.is_null() {
            // SAFETY: `method` is a live Obj-C `Method` whose type encoding is a static C string.
            let raw = unsafe { method_getTypeEncoding(method) };
            assert!(!raw.is_null());
            // SAFETY: Verified non-null NUL-terminated C string from `method_getTypeEncoding`.
            let actual = unsafe { std::ffi::CStr::from_ptr(raw) };
            let expected = if cfg!(target_arch = "aarch64") { c"B@:@@@?" } else { c"c@:@@@?" };
            assert_eq!(actual, expected);
        }
    }
    assert!(macos::is_spotlight_activity_type(SPOTLIGHT_ACTION_TYPE));
    assert!(!macos::is_spotlight_activity_type("NSUserActivityTypeBrowsingWeb"));

    autoreleasepool(|| {
        // SAFETY: Foundation `NSUserActivity` and `NSDictionary` selectors match their Objective-C signatures.
        unsafe {
            let make_activity = |activity_type: &str| -> Retained<AnyObject> {
                let alloc: *mut AnyObject = msg_send![class!(NSUserActivity), alloc];
                let ns_type = NSString::from_str(activity_type);
                let act: *mut AnyObject =
                    msg_send![alloc, initWithActivityType: ns_type.as_objc_ptr()];
                Retained::from_retained(act).expect("NSUserActivity initWithActivityType:")
            };

            // Matching Spotlight activity with string identifier extracts cleanly.
            let good = make_activity(SPOTLIGHT_ACTION_TYPE);
            let key = NSString::from_str(SPOTLIGHT_ACTIVITY_ID_KEY);
            let val = NSString::from_str("note:42");
            let dict_raw: *mut AnyObject = msg_send![
                class!(NSDictionary),
                dictionaryWithObject: val.as_objc_ptr(),
                forKey: key.as_objc_ptr()
            ];
            let dict = Retained::retain_raw(dict_raw).expect("NSDictionary");
            let _: () = msg_send![good.as_ptr(), setUserInfo: dict.as_ptr()];
            assert_eq!(
                macos::extract_spotlight_id_from_user_activity(&good),
                Some("note:42".to_owned())
            );

            // Non-Spotlight activity (e.g. universal link) is ignored even with matching key.
            let web = make_activity("NSUserActivityTypeBrowsingWeb");
            let _: () = msg_send![web.as_ptr(), setUserInfo: dict.as_ptr()];
            assert_eq!(macos::extract_spotlight_id_from_user_activity(&web), None);

            // Missing userInfo yields None.
            let empty = make_activity(SPOTLIGHT_ACTION_TYPE);
            assert_eq!(macos::extract_spotlight_id_from_user_activity(&empty), None);

            // Non-string value (NSNumber) yields None without crashing.
            let num = NSNumber::new_i32(7);
            let num_dict_raw: *mut AnyObject = msg_send![
                class!(NSDictionary),
                dictionaryWithObject: num.as_ptr(),
                forKey: key.as_objc_ptr()
            ];
            let num_dict = Retained::retain_raw(num_dict_raw).expect("NSDictionary");
            let bad_type = make_activity(SPOTLIGHT_ACTION_TYPE);
            let _: () = msg_send![bad_type.as_ptr(), setUserInfo: num_dict.as_ptr()];
            assert_eq!(macos::extract_spotlight_id_from_user_activity(&bad_type), None);

            // Blank string yields None.
            let blank_val = NSString::from_str("   ");
            let blank_dict_raw: *mut AnyObject = msg_send![
                class!(NSDictionary),
                dictionaryWithObject: blank_val.as_objc_ptr(),
                forKey: key.as_objc_ptr()
            ];
            let blank_dict = Retained::retain_raw(blank_dict_raw).expect("NSDictionary");
            let blank = make_activity(SPOTLIGHT_ACTION_TYPE);
            let _: () = msg_send![blank.as_ptr(), setUserInfo: blank_dict.as_ptr()];
            assert_eq!(macos::extract_spotlight_id_from_user_activity(&blank), None);
        }
    });
}

#[cfg(target_os = "macos")]
#[test]
#[allow(unsafe_code)]
fn macos_corespotlight_builds_searchable_item_attributes() {
    use rune_objc::{AnyObject, NSString, Retained, autoreleasepool, msg_send};

    let Some(cs) = macos::load_for_test() else { return };
    let item = SpotlightItem::new("doc:99", "Release Checklist")
        .domain("com.example.docs")
        .description("Ship steps")
        .keywords(["release", "checklist"])
        .thumbnail_png(SAMPLE_PNG.to_vec());

    autoreleasepool(|| {
        // SAFETY: `cs` holds loaded CoreSpotlight class pointers inside an autoreleasepool.
        unsafe {
            let cs_item = macos::build_searchable_item(cs, &item).expect("CSSearchableItem");
            let uid_raw: *const AnyObject = msg_send![cs_item.as_ptr(), uniqueIdentifier];
            let dom_raw: *const AnyObject = msg_send![cs_item.as_ptr(), domainIdentifier];
            let attrs_raw: *mut AnyObject = msg_send![cs_item.as_ptr(), attributeSet];
            let attrs = Retained::retain_raw(attrs_raw).expect("attributeSet");
            let title_raw: *const AnyObject = msg_send![attrs.as_ptr(), title];
            let desc_raw: *const AnyObject = msg_send![attrs.as_ptr(), contentDescription];
            assert_eq!(
                NSString::retain_ptr(uid_raw).map(|s| s.to_string_utf8()).as_deref(),
                Some("doc:99")
            );
            assert_eq!(
                NSString::retain_ptr(dom_raw).map(|s| s.to_string_utf8()).as_deref(),
                Some("com.example.docs")
            );
            assert_eq!(
                NSString::retain_ptr(title_raw).map(|s| s.to_string_utf8()).as_deref(),
                Some("Release Checklist")
            );
            assert_eq!(
                NSString::retain_ptr(desc_raw).map(|s| s.to_string_utf8()).as_deref(),
                Some("Ship steps")
            );
        }
    });
}

#[cfg(target_os = "macos")]
#[test]
#[allow(unsafe_code)]
fn macos_corespotlight_build_searchable_item_applies_default_domain() {
    use rune_objc::{AnyObject, NSString, autoreleasepool, msg_send};

    let Some(cs) = macos::load_for_test() else { return };
    let bare = SpotlightItem::new("doc:100", "Bare Item");
    let sub = SpotlightItem::new("doc:101", "Subdomain Item").domain("com.example.docs.sub");

    autoreleasepool(|| {
        // SAFETY: `cs` holds loaded CoreSpotlight class pointers inside an autoreleasepool.
        unsafe {
            let cs_bare = macos::build_searchable_item_with_default_domain(
                cs,
                &bare,
                Some("com.example.docs"),
            )
            .expect("CSSearchableItem with default domain");
            let dom_bare_raw: *const AnyObject = msg_send![cs_bare.as_ptr(), domainIdentifier];
            assert_eq!(
                NSString::retain_ptr(dom_bare_raw).map(|s| s.to_string_utf8()).as_deref(),
                Some("com.example.docs")
            );

            let cs_sub = macos::build_searchable_item_with_default_domain(
                cs,
                &sub,
                Some("com.example.docs"),
            )
            .expect("CSSearchableItem with subdomain");
            let dom_sub_raw: *const AnyObject = msg_send![cs_sub.as_ptr(), domainIdentifier];
            assert_eq!(
                NSString::retain_ptr(dom_sub_raw).map(|s| s.to_string_utf8()).as_deref(),
                Some("com.example.docs.sub")
            );
        }
    });
}
