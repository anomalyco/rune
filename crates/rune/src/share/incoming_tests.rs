#[cfg(not(target_arch = "wasm32"))]
use std::cell::Cell;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicUsize, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex};

#[cfg(not(target_arch = "wasm32"))]
use crate::open_url::incoming::{Glue, Inbox};
#[cfg(target_pointer_width = "64")]
use crate::runtime::Node;
#[cfg(not(target_arch = "wasm32"))]
use crate::tooling::{AppSpec, ScriptEvent, try_parse_script};
#[cfg(target_pointer_width = "64")]
use crate::El;
use crate::{FileHandle, SharedContent};
#[cfg(not(target_arch = "wasm32"))]
use crate::{App, Cx, Env, Runtime, el, text};

#[cfg(not(target_arch = "wasm32"))]
use super::listen_with_inbox;

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct FakeGlue {
    installs: Cell<usize>,
    removes: Cell<usize>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Glue for FakeGlue {
    fn handled_elsewhere(&self) -> bool {
        false
    }

    fn install(&self) -> bool {
        self.installs.set(self.installs.get() + 1);
        true
    }

    fn remove(&self) {
        self.removes.set(self.removes.get() + 1);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn fresh_inbox() -> &'static Inbox<SharedContent> {
    Box::leak(Box::new(Inbox::new()))
}

#[test]
fn shared_content_builder_normalizes_empty_fields_and_tracks_is_empty() {
    let empty = SharedContent::new();
    assert!(empty.is_empty());

    let mime_only = SharedContent::new()
        .with_text("")
        .with_subject("")
        .with_html("")
        .with_mime("text/plain");
    assert!(mime_only.is_empty());
    assert_eq!(mime_only.text, None);
    assert_eq!(mime_only.subject, None);
    assert_eq!(mime_only.html, None);
    assert_eq!(mime_only.mime.as_deref(), Some("text/plain"));

    let with_text = SharedContent::new()
        .with_text("hi")
        .with_subject("Greeting")
        .with_html("<b>hi</b>")
        .with_mime("text/plain");
    assert!(!with_text.is_empty());
    assert_eq!(with_text.text.as_deref(), Some("hi"));
    assert_eq!(with_text.subject.as_deref(), Some("Greeting"));
    assert_eq!(with_text.html.as_deref(), Some("<b>hi</b>"));

    let with_file = SharedContent::new().with_file(FileHandle::from_bytes("a.txt", b"ok".to_vec()));
    assert!(!with_file.is_empty());
    assert_eq!(with_file.files.len(), 1);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn startup_share_buffers_before_listen_wakes_live_and_hands_off_on_drop() {
    let inbox = fresh_inbox();
    let glue = FakeGlue::default();

    let make_app = || {
        let spec = AppSpec::new(
            "share-test",
            (200.0, 200.0),
            Vec::<SharedContent>::new,
            |_: &Vec<SharedContent>, _: &mut Cx<Vec<SharedContent>>| el(),
        );
        App::new(spec).on_share(|seen, content, _| seen.push(content))
    };

    let first = make_app();
    let second = make_app();

    // Cold-launch share arriving before prepare().
    let pre_prepare = SharedContent::new()
        .with_text("cold-before-prepare")
        .with_mime("text/plain");
    assert!(inbox.try_receive(pre_prepare));

    inbox.prepare(&glue);
    assert_eq!(glue.installs.get(), 1);

    // Cold-launch share arriving after prepare() and before any handler registers.
    let post_prepare = SharedContent::new()
        .with_subject("Photo")
        .with_mime("image/png")
        .with_file(FileHandle::from_bytes("photo.png", vec![137, 80, 78, 71]).with_mime("image/png"));
    assert!(inbox.try_receive(post_prepare));

    let first_guard = listen_with_inbox(inbox, &first, &glue).expect("first listens");
    let second_guard = listen_with_inbox(inbox, &second, &glue).expect("second listens");
    inbox.settle(&glue);
    assert_eq!(glue.removes.get(), 0);

    let wakes = Arc::new(AtomicUsize::new(0));
    let w = Arc::clone(&wakes);
    first.shared.connect(Arc::new(move || {
        w.fetch_add(1, Ordering::SeqCst);
    }));
    let before = wakes.load(Ordering::SeqCst);

    // Live share wakes the active listener immediately.
    let live = SharedContent::new().with_text("warm-live").with_mime("text/plain");
    assert!(inbox.try_receive(live));
    assert_eq!(wakes.load(Ordering::SeqCst), before + 1);
    assert!(first.shared.has_updates());

    // Dropping the first listener hands subsequent live shares off to the second listener.
    drop(first_guard);
    let after_drop = SharedContent::new().with_text("handed-off").with_mime("text/plain");
    assert!(inbox.try_receive(after_drop));

    let mut rt1 = Runtime::new(
        Vec::<SharedContent>::new(),
        |_: &Vec<SharedContent>, _: &mut Cx<Vec<SharedContent>>| el(),
        (200.0, 200.0),
        Env::default(),
    );
    let mut rt2 = Runtime::new(
        Vec::<SharedContent>::new(),
        |_: &Vec<SharedContent>, _: &mut Cx<Vec<SharedContent>>| el(),
        (200.0, 200.0),
        Env::default(),
    );

    let req1 = first
        .shared
        .drain_window_with_share(&mut rt1, first.on_share.as_ref(), |_| {});
    drop(req1);
    let req2 = second
        .shared
        .drain_window_with_share(&mut rt2, second.on_share.as_ref(), |_| {});
    drop(req2);

    assert_eq!(rt1.state.len(), 3);
    assert_eq!(rt1.state[0].text.as_deref(), Some("cold-before-prepare"));
    assert_eq!(rt1.state[1].subject.as_deref(), Some("Photo"));
    assert_eq!(rt1.state[1].files.len(), 1);
    assert_eq!(rt1.state[1].files[0].name(), "photo.png");
    assert_eq!(rt1.state[1].files[0].mime(), Some("image/png"));
    assert_eq!(
        rt1.state[1].files[0].read_bytes().expect("readable file"),
        vec![137, 80, 78, 71]
    );
    assert_eq!(rt1.state[2].text.as_deref(), Some("warm-live"));

    assert_eq!(rt2.state.len(), 1);
    assert_eq!(rt2.state[0].text.as_deref(), Some("handed-off"));
    drop(second_guard);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn settled_share_inbox_without_listener_returns_false_and_drops() {
    let inbox = fresh_inbox();
    let glue = FakeGlue::default();
    let plain = App::new(AppSpec::new(
        "plain",
        (100.0, 100.0),
        || (),
        |_: &(), _: &mut Cx<()>| el(),
    ));

    inbox.prepare(&glue);
    assert!(inbox.try_receive(SharedContent::new().with_text("dropped-on-settle")));
    assert!(listen_with_inbox(inbox, &plain, &glue).is_none());
    inbox.settle(&glue);
    assert_eq!(glue.removes.get(), 1);
    assert!(
        !inbox.try_receive(SharedContent::new().with_text("after-settle")),
        "settled inbox without an on_share listener must report unhandled"
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn headless_script_delivers_text_subject_html_mime_and_files_to_on_share() {
    let seen = Arc::new(Mutex::new(Vec::<SharedContent>::new()));
    let seen_cb = Arc::clone(&seen);

    let script = serde_json::json!([
        {"t": 0.0, "share": "hi"},
        {
            "t": 0.05,
            "share": {
                "text": "Check these out",
                "subject": "Album",
                "html": "<p>Check these out</p>",
                "mime": "image/*",
                "files": [
                    {"name": "photo.png", "bytes": [137, 80, 78, 71], "mime": "image/png"},
                    {"name": "caption.txt", "text": "sunset", "mime": "text/plain"}
                ]
            }
        }
    ]);
    let dir = std::env::temp_dir().join(format!("rune-share-script-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let script_path = dir.join("events.json");
    let tree_path = dir.join("tree.json");
    std::fs::write(&script_path, script.to_string()).expect("write script");

    let spec = AppSpec::new("share-headless", (200.0, 120.0), || 0usize, |count, _| {
        el().w_full()
            .h_full()
            .child(text(format!("shares={count}")).key("share-count"))
    });
    let report = App::new(spec)
        .on_share(move |count, content, tx| {
            *count += 1;
            tx.set_title("shared");
            seen_cb.lock().unwrap().push(content);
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
        .expect("headless run produces report");

    let dump = std::fs::read_to_string(&tree_path).expect("tree dump written");
    drop(std::fs::remove_dir_all(&dir));
    assert!(dump.contains("shares=2"), "expected updated state in tree dump: {dump}");

    let captured = seen.lock().unwrap();
    assert_eq!(captured.len(), 2);
    assert_eq!(captured[0].text.as_deref(), Some("hi"));
    assert!(captured[0].files.is_empty());

    assert_eq!(captured[1].text.as_deref(), Some("Check these out"));
    assert_eq!(captured[1].subject.as_deref(), Some("Album"));
    assert_eq!(captured[1].html.as_deref(), Some("<p>Check these out</p>"));
    assert_eq!(captured[1].mime.as_deref(), Some("image/*"));
    assert_eq!(captured[1].files.len(), 2);
    assert_eq!(captured[1].files[0].name(), "photo.png");
    assert_eq!(captured[1].files[0].mime(), Some("image/png"));
    assert_eq!(
        captured[1].files[0].read_bytes().expect("read png bytes"),
        vec![137, 80, 78, 71]
    );
    assert_eq!(captured[1].files[1].name(), "caption.txt");
    assert_eq!(captured[1].files[1].mime(), Some("text/plain"));
    assert_eq!(
        captured[1].files[1].read_bytes().expect("read caption bytes"),
        b"sunset".to_vec()
    );

    assert!(
        report.events().iter().any(|ev| matches!(
            &ev.event,
            ScriptEvent::Share(content) if content.subject.as_deref() == Some("Album")
        )),
        "HeadlessRun report exposes ScriptEvent::Share"
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn headless_script_share_parser_rejects_empty_and_invalid_payloads() {
    assert!(try_parse_script(serde_json::json!([{"share": ""}])).is_err());
    assert!(try_parse_script(serde_json::json!([{"share": {}}])).is_err());
    assert!(try_parse_script(serde_json::json!([{"share": {"mime": "text/plain"}}])).is_err());
    assert!(try_parse_script(serde_json::json!([{"share": {"bogus": 1}}])).is_err());
    assert!(try_parse_script(serde_json::json!([{"share": {"files": [{"name": "a", "bytes": [1], "text": "x"}]}}])).is_err());
    assert!(try_parse_script(serde_json::json!([{"share": {"files": [{"name": ""}]}}])).is_err());
    assert!(try_parse_script(serde_json::json!([{"share": {"files": [""]}}])).is_err());
}

#[cfg(target_pointer_width = "64")]
#[test]
fn el_and_node_64bit_sizes_remain_untouched() {
    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
    assert_eq!(std::mem::size_of::<Node>(), 144, "Node must remain 144 bytes");
}
