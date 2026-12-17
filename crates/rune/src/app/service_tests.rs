use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;
use std::sync::Mutex;

use super::service::{
    MAX_SERVICE_MESSAGE_LEN, ServiceGlue, ServiceInbox, ServiceInput, ServiceRequest,
    is_valid_service_message,
};
use crate::el::el;
use crate::runtime::{Env, Runtime};
use crate::{App, AppSpec};

#[derive(Default)]
struct FakeGlue {
    elsewhere: AtomicBool,
    can_install: AtomicBool,
    installed: Mutex<Vec<Vec<String>>>,
    removes: AtomicUsize,
}

impl FakeGlue {
    fn ready() -> Self {
        Self {
            elsewhere: AtomicBool::new(false),
            can_install: AtomicBool::new(true),
            installed: Mutex::new(Vec::new()),
            removes: AtomicUsize::new(0),
        }
    }
}

impl ServiceGlue for FakeGlue {
    fn handled_elsewhere(&self) -> bool {
        self.elsewhere.load(Ordering::Relaxed)
    }

    fn install(&self, messages: &[String]) -> bool {
        if !self.can_install.load(Ordering::Relaxed) {
            return false;
        }
        self.installed.lock().unwrap().push(messages.to_vec());
        true
    }

    fn remove(&self) {
        self.removes.fetch_add(1, Ordering::Relaxed);
    }
}

fn sample_req(message: &str, text: &str) -> ServiceRequest {
    ServiceRequest {
        message: message.to_owned(),
        input: {
            let mut input = ServiceInput::default();
            input.text = Some(text.to_owned());
            input.urls = vec![format!("https://example.com/{message}")];
            input.files = vec![PathBuf::from(format!("/tmp/{message}.txt"))];
            input.image = Some(vec![0x89, b'P', b'N', b'G']);
            input.user_data = Some("from-test".to_owned());
            input
        },
    }
}

#[test]
fn service_message_validation_accepts_safe_objc_identifiers_and_rejects_unsafe() {
    for valid in ["a", "catchFromService", "read_selection_2", "_privateService", "A1_b2"] {
        assert!(is_valid_service_message(valid), "expected valid: {valid:?}");
    }
    let max_len = "a".repeat(MAX_SERVICE_MESSAGE_LEN);
    assert!(is_valid_service_message(&max_len));

    let too_long = "a".repeat(MAX_SERVICE_MESSAGE_LEN + 1);
    for invalid in [
        "",
        "catch:userData:error:",
        "has:colon",
        "has space",
        " leading",
        "trailing ",
        "has\ttab",
        "has\nnewline",
        "has\0nul",
        "ctrl\x01char",
        "del\x7fchar",
        "1startsWithDigit",
        "has-hyphen",
        "has.dot",
        "has/slash",
        "café",
        &too_long,
    ] {
        assert!(!is_valid_service_message(invalid), "expected invalid: {invalid:?}");
    }
}

#[test]
fn app_on_service_ignores_invalid_messages_and_replaces_duplicates() {
    let spec = AppSpec::new("svc", (120.0, 80.0), Vec::<String>::new, |_, _| el());
    let mut app = App::new(spec)
        .on_service("", |s, _, _| s.push("empty".into()))
        .on_service("bad:sel", |s, _, _| s.push("colon".into()))
        .on_service("bad\0nul", |s, _, _| s.push("nul".into()))
        .on_service("msgA", |s, _, _| s.push("first".into()))
        .on_service("msgB", |s, input, _| s.push(format!("B:{}", input.text.as_deref().unwrap_or(""))))
        .on_service("msgA", |s, input, _| s.push(format!("second:{}", input.text.as_deref().unwrap_or(""))));

    assert_eq!(app.on_services.messages(), vec!["msgA", "msgB"]);

    let mut handlers = std::mem::take(&mut app.on_services);
    let (spec, state, _, _) = app.into_parts(None);
    let mut rt = Runtime::new(*state, spec.view, spec.size, Env::default());
    let mut input = ServiceInput::default();
    input.text = Some("hi".into());
    rt.update(|s, tx| {
        handlers.dispatch("msgA", s, &input, tx);
        handlers.dispatch("msgB", s, &input, tx);
        handlers.dispatch("unknown", s, &input, tx);
    });
    assert_eq!(rt.state, vec!["second:hi", "B:hi"]);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn cold_launch_buffers_preserves_order_and_routes_multiple_messages_with_fnmut() {
    let inbox: &'static ServiceInbox = Box::leak(Box::new(ServiceInbox::new()));
    let glue = FakeGlue::ready();

    inbox.prepare(&["msgA".into(), "msgB".into()], &glue);
    assert_eq!(glue.installed.lock().unwrap().as_slice(), &[vec!["msgA".to_owned(), "msgB".to_owned()]]);

    // Cold-launch invocations arrive before any window starts listening.
    assert!(inbox.try_receive(sample_req("msgA", "one")));
    assert!(inbox.try_receive(sample_req("msgB", "two")));
    assert!(inbox.try_receive(sample_req("msgA", "three")));
    assert!(inbox.try_receive(sample_req("unhandled", "drop-on-settle")));
    assert!(!inbox.try_receive(sample_req("bad:msg", "rejected")));

    let mut counter = 0usize;
    let spec = AppSpec::new("svc", (120.0, 80.0), Vec::<String>::new, |_, _| el());
    let mut app = App::new(spec)
        .on_service("msgA", move |log, input, tx| {
            counter += 1;
            log.push(format!("A#{counter}:{}", input.text.as_deref().unwrap_or("")));
            tx.set_title("got-a");
        })
        .on_service("msgB", |log, input, _| {
            log.push(format!(
                "B:{}:{}:{}",
                input.text.as_deref().unwrap_or(""),
                input.urls.len(),
                input.user_data.as_deref().unwrap_or("")
            ));
        });

    let _guard = inbox.listen(&app, &glue).expect("listener attached");
    inbox.settle(&glue);
    assert_eq!(glue.removes.load(Ordering::Relaxed), 0);

    // Live warm invocation after settle.
    assert!(inbox.try_receive(sample_req("msgA", "four")));
    assert!(!inbox.try_receive(sample_req("unhandled", "dropped")));

    let mut handlers = std::mem::take(&mut app.on_services);
    let (spec, state, shared, _) = app.into_parts(None);
    let mut rt = Runtime::new(*state, spec.view, spec.size, Env::default());
    let _ = shared.drain_window_with_services(&mut rt, None, None, Some(&mut handlers), |_| {});

    assert_eq!(
        rt.state,
        vec!["A#1:one", "B:two:1:from-test", "A#2:three", "A#3:four"]
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn multi_window_disjoint_messages_and_failover_on_drop() {
    let inbox: &'static ServiceInbox = Box::leak(Box::new(ServiceInbox::new()));
    let glue = FakeGlue::ready();

    inbox.prepare(&["msgA".into(), "msgB".into()], &glue);
    assert!(inbox.try_receive(sample_req("msgB", "for-second-window")));
    assert!(inbox.try_receive(sample_req("msgA", "for-first-window")));

    let make = |msg: &'static str| {
        let spec = AppSpec::new(msg, (100.0, 80.0), Vec::<String>::new, |_, _| el());
        App::new(spec).on_service(msg, |log, input, _| {
            log.push(input.text.clone().unwrap_or_default());
        })
    };

    let mut win_a1 = make("msgA");
    let mut win_a2 = make("msgA");
    let mut win_b = make("msgB");

    let guard_a1 = inbox.listen(&win_a1, &glue).expect("a1");
    let _guard_a2 = inbox.listen(&win_a2, &glue).expect("a2");
    // Before settle, `msgB` stays buffered until `win_b` attaches.
    let _guard_b = inbox.listen(&win_b, &glue).expect("b");
    inbox.settle(&glue);

    assert!(inbox.try_receive(sample_req("msgA", "live-a1")));
    drop(guard_a1);
    assert!(inbox.try_receive(sample_req("msgA", "failover-a2")));

    let drain = |app: &mut App<Vec<String>>| {
        let mut handlers = std::mem::take(&mut app.on_services);
        let shared = Arc::clone(&app.shared);
        let mut rt = Runtime::new(Vec::<String>::new(), |_: &Vec<String>, _: &mut crate::runtime::Cx<Vec<String>>| el(), (100.0, 80.0), Env::default());
        let _ = shared.drain_window_with_services(&mut rt, None, None, Some(&mut handlers), |_| {});
        rt.state
    };

    assert_eq!(drain(&mut win_a1), vec!["for-first-window", "live-a1"]);
    assert_eq!(drain(&mut win_a2), vec!["failover-a2"]);
    assert_eq!(drain(&mut win_b), vec!["for-second-window"]);
}

#[test]
fn settle_without_listener_removes_provider_and_respects_handled_elsewhere() {
    let inbox: &'static ServiceInbox = Box::leak(Box::new(ServiceInbox::new()));
    let glue = FakeGlue::ready();
    glue.elsewhere.store(true, Ordering::Relaxed);

    inbox.prepare(&["msgA".into()], &glue);
    assert!(glue.installed.lock().unwrap().is_empty(), "foreign provider preserved on prepare");

    glue.elsewhere.store(false, Ordering::Relaxed);
    inbox.prepare(&["msgA".into()], &glue);
    assert_eq!(glue.installed.lock().unwrap().len(), 1);
    assert!(inbox.try_receive(sample_req("msgA", "never-consumed")));

    inbox.settle(&glue);
    assert_eq!(glue.removes.load(Ordering::Relaxed), 1);
    assert!(!inbox.try_receive(sample_req("msgA", "after-close")));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn window_spec_forwards_on_service_and_collect_service_messages_includes_secondary() {
    let primary_spec = AppSpec::new("primary", (100.0, 80.0), || (), |_, _| el());
    let secondary = crate::WindowSpec::new("aux", AppSpec::new("aux", (100.0, 80.0), || (), |_, _| el()))
        .on_service("msgB", |_, _, _| {})
        .on_service("msgA", |_, _, _| {});
    let mut app = App::new(primary_spec).on_service("msgA", |_, _, _| {});
    let _handles = app.window(secondary);
    assert_eq!(app.collect_service_messages(), vec!["msgA", "msgB"]);
}

#[cfg(all(not(target_arch = "wasm32"), not(target_os = "android"), not(target_os = "ios")))]
#[test]
fn headless_script_service_event_dispatches_multiple_messages_into_state_and_tx() {
    let seen = Arc::new(Mutex::new(Vec::<(String, ServiceInput)>::new()));
    let seen_a = Arc::clone(&seen);
    let seen_b = Arc::clone(&seen);

    let script = rune_json::json!([
        {
            "t": 0.0,
            "service": {
                "message": "catchFromService",
                "text": "hello world",
                "urls": ["https://rune.dev", "https://example.com"],
                "files": ["/tmp/a.md", "/tmp/b.png"],
                "image": [137, 80, 78, 71],
                "user_data": "quick-note"
            }
        },
        {
            "t": 0.02,
            "service": {
                "message": "summarizeSelection",
                "text": "second message"
            }
        },
        {
            "t": 0.04,
            "service": {
                "message": "unregisteredMessage",
                "text": "ignored"
            }
        }
    ]);
    let dir = std::env::temp_dir().join(format!("rune-svc-script-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let script_path = dir.join("events.json");
    let tree_path = dir.join("tree.json");
    std::fs::write(&script_path, script.to_string()).unwrap();

    let spec = AppSpec::new("svc-headless", (200.0, 120.0), || 0usize, |count, _| {
        el().w_full().h_full().child(crate::text(format!("count={count}")).key("svc-count"))
    });
    let report = App::new(spec)
        .on_service("catchFromService", move |count, input, tx| {
            *count += 1;
            tx.set_title("captured");
            seen_a.lock().unwrap().push(("catchFromService".into(), input.clone()));
        })
        .on_service("summarizeSelection", move |count, input, _| {
            *count += 10;
            seen_b.lock().unwrap().push(("summarizeSelection".into(), input.clone()));
        })
        .args([
            "--tree".to_owned(),
            tree_path.to_string_lossy().into_owned(),
            "--script".to_owned(),
            script_path.to_string_lossy().into_owned(),
            "--frames".to_owned(),
            "6".to_owned(),
        ])
        .try_run_report()
        .expect("headless run succeeds")
        .expect("headless run produced report");

    let dump = std::fs::read_to_string(&tree_path).expect("tree dump written");
    std::fs::remove_dir_all(&dir).ok();
    assert!(dump.contains("count=11"), "expected updated state in tree dump: {dump}");

    let captured = seen.lock().unwrap();
    assert_eq!(captured.len(), 2, "unregistered service message must be ignored");
    assert_eq!(captured[0].0, "catchFromService");
    assert_eq!(captured[0].1.text.as_deref(), Some("hello world"));
    assert_eq!(captured[0].1.urls, vec!["https://rune.dev", "https://example.com"]);
    assert_eq!(
        captured[0].1.files,
        vec![PathBuf::from("/tmp/a.md"), PathBuf::from("/tmp/b.png")]
    );
    assert_eq!(captured[0].1.image.as_deref(), Some(&[137u8, 80, 78, 71][..]));
    assert_eq!(captured[0].1.user_data.as_deref(), Some("quick-note"));

    assert_eq!(captured[1].0, "summarizeSelection");
    assert_eq!(captured[1].1.text.as_deref(), Some("second message"));
    assert!(captured[1].1.urls.is_empty());
    assert!(captured[1].1.files.is_empty());
    assert!(captured[1].1.image.is_none());
    assert!(captured[1].1.user_data.is_none());

    assert!(
        report.events().iter().any(|e| matches!(
            &e.event,
            crate::app::ScriptEvent::Service { message, .. } if message == "catchFromService"
        )),
        "HeadlessRun report exposes ScriptEvent::Service"
    );
}
