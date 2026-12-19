//! Host-independent unit tests for Android outgoing share planning (`Tx::share`),
//! `RuneShareProvider` token-store semantics, JNI decoding, `PageStack` lifecycle, and
//! Kotlin/manifest wiring parity.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::frame::clock::FrameClock;
use crate::platform::embed_frame::step_and_flush;
use crate::{
    App, AppSpec, Cx, El, Env, Runtime, Share, ShareError, ShareResult, Tx, WindowSpec, col, el,
    open_window,
};

use super::share::{
    MAX_SHARED_FILES, MAX_TOKEN_STORE_ENTRIES, QueryValue, REQUEST_CODE_SHARE,
    REQUEST_CODE_SHARE_COUNT, STATUS_BUSY, STATUS_CHOSEN, STATUS_DISMISSED, STATUS_FAILED,
    ShareIntentAction, ShareStep, TokenOpenError, TokenStore, ValidatedFile, decode_share_result,
    plan_share_with, resolve_intent_mime, sanitize_display_name, take_share,
};
use super::stack::{BackOutcome, PageStack};

fn ok_inspector(path: &Path) -> Result<ValidatedFile, String> {
    Ok(ValidatedFile {
        canonical_path: format!("/canonical/{}", path.display()),
        canonical_name: path.file_name().map(|n| n.to_string_lossy().into_owned()),
    })
}

fn make_stack() -> (PageStack, Arc<AtomicUsize>) {
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    let mut stack = PageStack::new(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::Relaxed);
    }));
    stack.set_host_visible(true);
    stack.set_host_focused(true);
    stack.set_viewport((360.0, 800.0), 3.0);
    (stack, wakes)
}

#[derive(Default)]
struct RtState {
    heard: Vec<ShareResult>,
}

fn make_rt(share_sheets: bool) -> Runtime<RtState> {
    let view = |_: &RtState, _: &mut Cx<RtState>| -> El { el() };
    let mut rt = Runtime::new(RtState::default(), view, (360.0, 800.0), Env::default());
    rt.core_mut().host.share_sheets = share_sheets;
    rt
}

#[test]
fn plan_combines_non_empty_text_url_and_title() {
    let share = Share::new()
        .title("Release notes")
        .text("Check this out")
        .url("https://example.com/v1");
    let plan = plan_share_with(&share, ok_inspector).unwrap();
    assert_eq!(plan.title.as_deref(), Some("Release notes"));
    assert_eq!(
        plan.extra_text.as_deref(),
        Some("Check this out\nhttps://example.com/v1")
    );
    assert!(plan.files.is_empty());

    let url_only = Share::new().title("").text("").url("https://example.com/");
    let plan = plan_share_with(&url_only, ok_inspector).unwrap();
    assert_eq!(plan.title, None);
    assert_eq!(plan.extra_text.as_deref(), Some("https://example.com/"));

    let text_only = Share::new().text("hello").url("");
    let plan = plan_share_with(&text_only, ok_inspector).unwrap();
    assert_eq!(plan.extra_text.as_deref(), Some("hello"));
}

#[test]
fn plan_rejects_empty_and_nul_and_excess_files() {
    assert!(plan_share_with(&Share::new(), ok_inspector).is_err());
    assert!(plan_share_with(&Share::new().title("Only title"), ok_inspector).is_err());
    assert!(plan_share_with(&Share::new().title("bad\0title").text("ok"), ok_inspector).is_err());
    assert!(plan_share_with(&Share::new().text("bad\0text"), ok_inspector).is_err());
    assert!(plan_share_with(&Share::new().url("https://ex.com/\0a"), ok_inspector).is_err());
    assert!(plan_share_with(&Share::new().file(""), ok_inspector).is_err());
    assert!(plan_share_with(&Share::new().file("a\0b.png"), ok_inspector).is_err());

    let too_many = (0..=MAX_SHARED_FILES).fold(Share::new(), |s, i| s.file(format!("f{i}.txt")));
    let err = plan_share_with(&too_many, ok_inspector).unwrap_err();
    assert!(err.contains(&MAX_SHARED_FILES.to_string()), "got: {err}");

    let exact_max = (0..MAX_SHARED_FILES).fold(Share::new(), |s, i| s.file(format!("f{i}.txt")));
    assert_eq!(
        plan_share_with(&exact_max, ok_inspector)
            .unwrap()
            .files
            .len(),
        MAX_SHARED_FILES
    );
}

#[test]
fn sanitize_display_name_strips_controls_separators_and_dots() {
    assert_eq!(
        sanitize_display_name(Some("report.pdf"), None),
        "report.pdf"
    );
    assert_eq!(
        sanitize_display_name(Some("a/b\\c\n\r\t\x1fd.png"), None),
        "abcd.png"
    );
    assert_eq!(
        sanitize_display_name(Some("."), Some("real.txt")),
        "real.txt"
    );
    assert_eq!(
        sanitize_display_name(Some(".."), Some("real.txt")),
        "real.txt"
    );
    assert_eq!(sanitize_display_name(Some("///"), Some("...")), "...");
    assert_eq!(sanitize_display_name(Some("\x07"), Some("..")), "file");
    assert_eq!(sanitize_display_name(None, None), "file");
    assert_eq!(sanitize_display_name(Some("   "), Some(" \n ")), "file");
    assert_eq!(
        sanitize_display_name(Some("my résumé.pdf"), None),
        "my résumé.pdf"
    );
}

#[test]
fn plan_maps_known_and_unknown_extensions_and_symlink_fallback() {
    let share = Share::new()
        .file("photo.PNG")
        .file("archive.unknownext")
        .file(".hidden");
    let plan = plan_share_with(&share, ok_inspector).unwrap();
    assert_eq!(plan.files[0].display_name, "photo.PNG");
    assert_eq!(plan.files[0].mime_hint, "image/png");
    assert_eq!(plan.files[1].mime_hint, "");
    assert_eq!(plan.files[2].mime_hint, "");

    // Extensionless raw path falls back to canonical filename's extension for MIME hint.
    let share = Share::new().file("alias");
    let plan = plan_share_with(&share, |_| {
        Ok(ValidatedFile {
            canonical_path: "/data/target.pdf".into(),
            canonical_name: Some("target.pdf".into()),
        })
    })
    .unwrap();
    assert_eq!(plan.files[0].display_name, "alias");
    assert_eq!(plan.files[0].mime_hint, "application/pdf");

    // Inspector rejecting a path or returning NUL propagates as error.
    assert!(plan_share_with(&Share::new().file("x.bin"), |_| Err("nope".into())).is_err());
    assert!(
        plan_share_with(&Share::new().file("x.bin"), |_| {
            Ok(ValidatedFile {
                canonical_path: "/bad\0path".into(),
                canonical_name: Some("x.bin".into()),
            })
        })
        .is_err()
    );
}

#[test]
fn resolve_intent_mime_matches_android_contract() {
    assert_eq!(
        resolve_intent_mime(&[]),
        (ShareIntentAction::Send, "text/plain".into())
    );
    assert_eq!(
        resolve_intent_mime(&["image/png"]),
        (ShareIntentAction::Send, "image/png".into())
    );
    assert_eq!(
        resolve_intent_mime(&[""]),
        (ShareIntentAction::Send, "application/octet-stream".into())
    );
    assert_eq!(
        resolve_intent_mime(&["image/png", "image/png"]),
        (ShareIntentAction::SendMultiple, "image/png".into())
    );
    assert_eq!(
        resolve_intent_mime(&["image/png", "image/jpeg"]),
        (ShareIntentAction::SendMultiple, "*/*".into())
    );
    assert_eq!(
        resolve_intent_mime(&["image/png", "application/pdf"]),
        (ShareIntentAction::SendMultiple, "*/*".into())
    );
    assert_eq!(
        resolve_intent_mime(&["", "application/octet-stream"]),
        (
            ShareIntentAction::SendMultiple,
            "application/octet-stream".into()
        )
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn plan_share_validates_real_files_and_rejects_dirs_and_missing() {
    use super::share::plan_share;
    use std::path::PathBuf;

    let unique = format!(
        "rune-android-share-test-{}-{}",
        std::process::id(),
        crate::time::system_now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let dir = std::env::temp_dir().join(unique);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("Notes.MD");
    std::fs::write(&file, b"# hello").unwrap();
    let missing = dir.join("does-not-exist.txt");

    let plan = plan_share(&Share::new().file(&file)).unwrap();
    let expected_canon = std::fs::canonicalize(&file).unwrap();
    assert_eq!(PathBuf::from(&plan.files[0].canonical_path), expected_canon);
    assert_eq!(plan.files[0].display_name, "Notes.MD");
    assert_eq!(plan.files[0].mime_hint, "text/markdown");

    let dir_err = plan_share(&Share::new().file(&dir)).unwrap_err();
    assert!(dir_err.contains("regular file"), "got: {dir_err}");

    let missing_err = plan_share(&Share::new().file(&missing)).unwrap_err();
    assert!(missing_err.contains("resolve"), "got: {missing_err}");

    // `take_share` immediately answers `Err(ShareError::Failed)` without returning `Launch`.
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    let mut rt = make_rt(true);
    let bad_path = dir.clone();
    rt.update(move |_, tx| {
        tx.share(
            Share::new().file(bad_path),
            "btn",
            |s: &mut RtState, res, _| {
                s.heard.push(res);
            },
        );
    });
    assert!(matches!(
        take_share(
            rt.core_mut(),
            Arc::new(move || {
                wakes_cb.fetch_add(1, Ordering::Relaxed);
            })
        ),
        ShareStep::Refused
    ));
    assert_eq!(wakes.load(Ordering::Relaxed), 1);
    rt.frame(1.0 / 60.0);
    assert!(matches!(
        rt.state.heard.as_slice(),
        [Err(ShareError::Failed(_))]
    ));

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn token_store_enforces_authority_segments_read_only_projection_and_fifo_bound() {
    let mut store = TokenStore::new("dev.rune.hello");
    assert_eq!(store.authority(), "dev.rune.hello.rune.share");
    let uri = store.register("tok0", "/data/a.png", "a.png", "image/png", 42, true);
    assert_eq!(uri, "content://dev.rune.hello.rune.share/file/tok0/a.png");

    // Authority, segment count, prefix, token, and display name must all match.
    assert!(
        store
            .resolve("dev.rune.other.rune.share", &["file", "tok0", "a.png"])
            .is_none()
    );
    assert!(
        store
            .resolve(store.authority(), &["file", "tok0"])
            .is_none()
    );
    assert!(
        store
            .resolve(store.authority(), &["image", "tok0", "a.png"])
            .is_none()
    );
    assert!(
        store
            .resolve(store.authority(), &["file", "tok0", "b.png"])
            .is_none()
    );
    assert!(
        store
            .resolve(store.authority(), &["file", "wrong", "a.png"])
            .is_none()
    );
    assert!(
        store
            .resolve(store.authority(), &["file", "tok0", "a.png"])
            .is_some()
    );

    // Open enforces strict `"r"` mode.
    assert!(
        store
            .open(store.authority(), &["file", "tok0", "a.png"], "r")
            .is_ok()
    );
    for bad_mode in ["rw", "w", "wt", "rwt", "wa", ""] {
        assert_eq!(
            store.open(store.authority(), &["file", "tok0", "a.png"], bad_mode),
            Err(TokenOpenError::ReadOnly)
        );
    }
    assert_eq!(
        store.open(store.authority(), &["file", "missing", "a.png"], "r"),
        Err(TokenOpenError::NotFound)
    );

    // Non-file entries are not served.
    store.register(
        "tokdir",
        "/data/dir",
        "dir",
        "application/octet-stream",
        0,
        false,
    );
    assert!(
        store
            .resolve(store.authority(), &["file", "tokdir", "dir"])
            .is_none()
    );

    // Query returns only DISPLAY_NAME and SIZE (null for any other column).
    assert_eq!(
        store.query(store.authority(), &["file", "tok0", "a.png"], None),
        Some(vec![QueryValue::Text("a.png".into()), QueryValue::Int(42)])
    );
    assert_eq!(
        store.query(
            store.authority(),
            &["file", "tok0", "a.png"],
            Some(&["_data", "_size", "mime_type", "_display_name"]),
        ),
        Some(vec![
            QueryValue::Null,
            QueryValue::Int(42),
            QueryValue::Null,
            QueryValue::Text("a.png".into()),
        ])
    );

    // Bounded to MAX_TOKEN_STORE_ENTRIES (512), evicting oldest entries.
    for i in 0..MAX_TOKEN_STORE_ENTRIES {
        store.register(format!("t{i}"), "/data/x", "x", "text/plain", 1, true);
    }
    assert_eq!(store.len(), MAX_TOKEN_STORE_ENTRIES);
    assert!(
        store
            .resolve(store.authority(), &["file", "tok0", "a.png"])
            .is_none()
    );
    assert!(
        store
            .resolve(store.authority(), &["file", "t0", "x"])
            .is_some()
    );
    store.register("t_extra", "/data/x", "x", "text/plain", 1, true);
    assert_eq!(store.len(), MAX_TOKEN_STORE_ENTRIES);
    assert!(
        store
            .resolve(store.authority(), &["file", "t0", "x"])
            .is_none()
    );
    assert!(
        store
            .resolve(store.authority(), &["file", "t1", "x"])
            .is_some()
    );
}

#[test]
fn decode_share_result_covers_chosen_dismissed_failed_and_unknown() {
    assert_eq!(
        decode_share_result(STATUS_CHOSEN, Some("com.example/.Share".into())),
        Ok(Some("com.example/.Share".into()))
    );
    assert_eq!(
        decode_share_result(STATUS_CHOSEN, Some(String::new())),
        Ok(None)
    );
    assert_eq!(decode_share_result(STATUS_CHOSEN, None), Ok(None));
    assert_eq!(decode_share_result(STATUS_DISMISSED, None), Ok(None));
    assert_eq!(
        decode_share_result(STATUS_BUSY, None),
        Err(ShareError::Busy)
    );
    assert_eq!(
        decode_share_result(STATUS_DISMISSED, Some("ignored".into())),
        Ok(None)
    );
    assert_eq!(
        decode_share_result(STATUS_FAILED, Some("provider missing".into())),
        Err(ShareError::Failed("provider missing".into()))
    );
    assert!(matches!(
        decode_share_result(STATUS_FAILED, None),
        Err(ShareError::Failed(msg)) if !msg.is_empty()
    ));
    assert!(matches!(
        decode_share_result(99, None),
        Err(ShareError::Failed(msg)) if msg.contains("99")
    ));
}

#[test]
fn embed_frame_keeps_share_pending_when_android_host_opts_in() {
    let start = crate::time::now();
    let mut rt = make_rt(true);
    rt.wall_start = Some(start);
    let mut clock = FrameClock::new(start);
    rt.update(|_, tx| {
        tx.share(
            Share::new().text("hello"),
            "btn",
            |s: &mut RtState, res, _| {
                s.heard.push(res);
            },
        );
    });
    {
        let (core, mut app) = rt.split_mut();
        step_and_flush(&mut clock, core, &mut app, start, false);
    }
    let ShareStep::Launch(plan, reply) = take_share(rt.core_mut(), Arc::new(|| {})) else {
        panic!("expected ShareStep::Launch");
    };
    assert_eq!(plan.extra_text.as_deref(), Some("hello"));
    assert!(matches!(
        take_share(rt.core_mut(), Arc::new(|| {})),
        ShareStep::None
    ));

    // A second share while one is showing is immediately answered with Busy.
    rt.update(|_, tx| {
        tx.share(
            Share::new().text("second"),
            "btn",
            |s: &mut RtState, res, _| {
                s.heard.push(res);
            },
        );
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.heard, [Err(ShareError::Busy)]);

    reply.send(Ok(Some("com.google.android.gm/.ComposeActivity".into())));
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.heard,
        [
            Err(ShareError::Busy),
            Ok(Some("com.google.android.gm/.ComposeActivity".into())),
        ]
    );
}

fn make_share_stack() -> (
    PageStack,
    Arc<Mutex<Vec<ShareResult>>>,
    Arc<Mutex<Vec<ShareResult>>>,
) {
    drop(crate::windows::take_opened());
    let root_heard: Arc<Mutex<Vec<ShareResult>>> = Arc::new(Mutex::new(Vec::new()));
    let child_heard: Arc<Mutex<Vec<ShareResult>>> = Arc::new(Mutex::new(Vec::new()));

    #[derive(Default)]
    struct RootState {
        heard: Arc<Mutex<Vec<ShareResult>>>,
        child_heard: Arc<Mutex<Vec<ShareResult>>>,
    }
    #[derive(Default)]
    struct ChildState {
        heard: Arc<Mutex<Vec<ShareResult>>>,
    }

    let rh = Arc::clone(&root_heard);
    let ch = Arc::clone(&child_heard);
    let root_app = App::new(AppSpec::new(
        "Root",
        (360.0, 800.0),
        RootState::default,
        |_, _| {
            col()
                .w_full()
                .h_full()
                .child(el().key("share_root").size(60.0, 40.0).on_press(
                    |_: &mut RootState, tx: &mut Tx| {
                        tx.share(
                            Share::new().text("from root"),
                            "share_root",
                            |s: &mut RootState, res, _| s.heard.lock().unwrap().push(res),
                        );
                    },
                ))
                .child(
                    el().key("open_child")
                        .size(60.0, 40.0)
                        .on_press(|s: &mut RootState| {
                            let child_buf = Arc::clone(&s.child_heard);
                            let spec = WindowSpec::new(
                                "child",
                                AppSpec::new(
                                    "Child",
                                    (360.0, 800.0),
                                    ChildState::default,
                                    |_, _| {
                                        col().w_full().h_full().child(
                                            el().key("share_child").size(60.0, 40.0).on_press(
                                                |_: &mut ChildState, tx: &mut Tx| {
                                                    tx.share(
                                                        Share::new().text("from child"),
                                                        "share_child",
                                                        |cs: &mut ChildState, res, _| {
                                                            cs.heard.lock().unwrap().push(res);
                                                        },
                                                    );
                                                },
                                            ),
                                        )
                                    },
                                ),
                            )
                            .state(ChildState { heard: child_buf });
                            drop(open_window(spec));
                        }),
                )
        },
    ))
    .init(move || RootState {
        heard: rh,
        child_heard: ch,
    });

    let (mut stack, _) = make_stack();
    stack.set_initial(vec![WindowSpec::from_app("root", root_app).into()]);
    stack.step_top_frame(0.0);
    (stack, root_heard, child_heard)
}

#[test]
fn page_stack_delivers_ignores_duplicates_and_cancels_on_close_and_shutdown() {
    let (mut stack, root_heard, child_heard) = make_share_stack();

    // 1. Happy path + duplicate/unknown reply ignored.
    assert!(stack.tap_top("share_root"));
    let req1 = stack.take_top_share_request().expect("root share request");
    assert!(req1.id >= 1);
    assert_eq!(stack.in_flight_share_count(), 1);
    assert!(!stack.deliver_share_result(req1.id + 99, Ok(None)));
    assert!(stack.deliver_share_result(req1.id, Ok(Some("com.example/.Target".into()))));
    assert_eq!(stack.in_flight_share_count(), 0);
    assert!(!stack.deliver_share_result(req1.id, Ok(None)));
    stack.step_top_frame(1.0 / 60.0);
    assert_eq!(
        *root_heard.lock().unwrap(),
        [Ok(Some("com.example/.Target".into()))]
    );

    // 2. Closing a stacked child page cancels its in-flight share with Ok(None).
    assert!(stack.tap_top("open_child"));
    stack.step_top_frame(1.0 / 60.0);
    assert!(stack.tap_top("share_child"));
    let req2 = stack.take_top_share_request().expect("child share request");
    assert_ne!(req2.id, req1.id);
    assert_eq!(stack.in_flight_share_count(), 1);
    assert_eq!(stack.handle_back(), BackOutcome::Consumed);
    assert_eq!(stack.in_flight_share_count(), 0);
    assert_eq!(*child_heard.lock().unwrap(), [Ok(None)]);
    assert!(!stack.deliver_share_result(req2.id, Ok(Some("late/.Target".into()))));
    assert_eq!(*child_heard.lock().unwrap(), [Ok(None)]);

    // 3. Shutdown cancels any remaining in-flight share on root.
    assert!(stack.tap_top("share_root"));
    let req3 = stack
        .take_top_share_request()
        .expect("root share before shutdown");
    assert_eq!(stack.in_flight_share_count(), 1);
    stack.shutdown();
    assert_eq!(stack.in_flight_share_count(), 0);
    assert!(!stack.deliver_share_result(req3.id, Ok(None)));
    assert_eq!(
        *root_heard.lock().unwrap(),
        [Ok(Some("com.example/.Target".into())), Ok(None)]
    );
}

#[test]
fn page_stack_rejects_overlapping_share_across_pages_with_busy() {
    let (mut stack, root_heard, child_heard) = make_share_stack();

    // Root opens a share and keeps it in flight.
    assert!(stack.tap_top("share_root"));
    let req_root = stack.take_top_share_request().expect("root share");
    assert_eq!(stack.in_flight_share_count(), 1);

    // Stacked child requests a share while root's share is still active -> Busy.
    assert!(stack.tap_top("open_child"));
    stack.step_top_frame(1.0 / 60.0);
    assert!(stack.tap_top("share_child"));
    assert!(stack.take_top_share_request().is_none());
    assert_eq!(stack.in_flight_share_count(), 1);
    stack.step_top_frame(1.0 / 60.0);
    assert_eq!(*child_heard.lock().unwrap(), [Err(ShareError::Busy)]);

    // Root's pending reply remained intact and resolves cleanly.
    assert!(stack.deliver_share_result(req_root.id, Ok(Some("com.example/.Root".into()))));
    assert_eq!(stack.in_flight_share_count(), 0);
    assert_eq!(stack.handle_back(), BackOutcome::Consumed);
    stack.step_top_frame(1.0 / 60.0);
    assert_eq!(
        *root_heard.lock().unwrap(),
        [Ok(Some("com.example/.Root".into()))]
    );
}

#[test]
fn page_stack_ids_are_monotonic_across_replacement_hosts_and_ignore_stale_id() {
    let (mut host1, _r1, _c1) = make_share_stack();
    assert!(host1.tap_top("share_root"));
    let req1 = host1.take_top_share_request().expect("host1 share");

    let (mut host2, root_heard2, _c2) = make_share_stack();
    assert!(host2.tap_top("share_root"));
    let req2 = host2.take_top_share_request().expect("host2 share");

    assert!(req2.id > req1.id, "expected {} > {}", req2.id, req1.id);
    assert!(!host2.deliver_share_result(req1.id, Ok(Some("stale/.Target".into()))));
    assert_eq!(host2.in_flight_share_count(), 1);
    assert!(host2.deliver_share_result(req2.id, Ok(Some("fresh/.Target".into()))));
    assert_eq!(host2.in_flight_share_count(), 0);
    host2.step_top_frame(1.0 / 60.0);
    assert_eq!(
        *root_heard2.lock().unwrap(),
        [Ok(Some("fresh/.Target".into()))]
    );
    host1.shutdown();
    host2.shutdown();
}

#[test]
fn settle_window_rotation_retains_id_buffers_outcome_and_isolates_request_codes() {
    use std::collections::HashMap;

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Outcome {
        Chosen(&'static str),
        Dismissed,
    }
    struct Session {
        view: Option<u32>,
        settling: bool,
        finished: bool,
        buffered: Option<Outcome>,
    }
    struct Coordinator {
        sessions: HashMap<u64, Session>,
        pending_id: Option<u64>,
        codes: HashMap<i32, u64>,
        next_offset: i32,
        delivered: Vec<(u32, u64, Outcome)>,
    }
    impl Coordinator {
        fn new() -> Self {
            Self {
                sessions: HashMap::new(),
                pending_id: None,
                codes: HashMap::new(),
                next_offset: 0,
                delivered: Vec::new(),
            }
        }
        fn launch(&mut self, view: u32, id: u64) -> Option<i32> {
            if self
                .sessions
                .values()
                .any(|s| !s.finished && s.view == Some(view))
            {
                return None;
            }
            if self.pending_id.is_some_and(|p| p != id) {
                return None;
            }
            let code = REQUEST_CODE_SHARE + (self.next_offset % REQUEST_CODE_SHARE_COUNT);
            self.next_offset = (self.next_offset + 1) % REQUEST_CODE_SHARE_COUNT;
            self.sessions.insert(
                id,
                Session {
                    view: Some(view),
                    settling: false,
                    finished: false,
                    buffered: None,
                },
            );
            self.pending_id = Some(id);
            self.codes.insert(code, id);
            Some(code)
        }
        fn on_activity_result(&mut self, code: i32) {
            let Some(id) = self.codes.remove(&code) else {
                return;
            };
            if let Some(s) = self.sessions.get_mut(&id) {
                if !s.finished {
                    s.settling = true;
                }
            }
        }
        fn finish(&mut self, id: u64, outcome: Outcome) {
            let Some(s) = self.sessions.get_mut(&id) else {
                return;
            };
            if s.finished {
                return;
            }
            s.finished = true;
            s.settling = false;
            if let Some(v) = s.view {
                self.sessions.remove(&id);
                if self.pending_id == Some(id) {
                    self.pending_id = None;
                }
                self.codes.retain(|_, v_id| *v_id != id);
                self.delivered.push((v, id, outcome));
            } else {
                s.buffered = Some(outcome);
            }
        }
        fn detach(&mut self, view: u32) -> Option<u64> {
            for s in self.sessions.values_mut() {
                if s.view == Some(view) {
                    s.view = None;
                }
            }
            self.pending_id.take()
        }
        fn rebind(&mut self, new_view: u32, retained: Option<u64>) {
            self.pending_id = retained;
            let Some(id) = retained else { return };
            if let Some(s) = self.sessions.get_mut(&id) {
                s.view = Some(new_view);
                if let Some(outcome) = s.buffered.take() {
                    self.sessions.remove(&id);
                    if self.pending_id == Some(id) {
                        self.pending_id = None;
                    }
                    self.delivered.push((new_view, id, outcome));
                }
            } else {
                self.pending_id = None;
            }
        }
    }

    let mut coord = Coordinator::new();
    // Case A: rotation during 120 ms settle window; chosen broadcast arrives while detached.
    let c1 = coord.launch(1, 10).unwrap();
    assert!(coord.launch(1, 11).is_none(), "overlapping launch rejected");
    coord.on_activity_result(c1);
    assert_eq!(
        coord.pending_id,
        Some(10),
        "ID retained during settle window"
    );
    let retained = coord.detach(1);
    assert_eq!(retained, Some(10));
    coord.finish(10, Outcome::Chosen("com.gm/.Compose"));
    coord.finish(10, Outcome::Dismissed); // settle timeout after chosen is ignored
    assert!(coord.delivered.is_empty());
    coord.rebind(2, retained);
    assert_eq!(coord.pending_id, None);
    assert_eq!(
        coord.delivered,
        [(2, 10, Outcome::Chosen("com.gm/.Compose"))]
    );

    // Case B: settle timer expires while detached -> buffered Dismissed flushes on rebind.
    let c2 = coord.launch(2, 12).unwrap();
    assert_ne!(c2, c1);
    coord.on_activity_result(c2);
    let retained2 = coord.detach(2);
    coord.finish(12, Outcome::Dismissed);
    coord.rebind(3, retained2);
    assert_eq!(coord.pending_id, None);
    assert_eq!(coord.delivered.last(), Some(&(3, 12, Outcome::Dismissed)));

    // Case C: late onActivityResult for old code never arms settle on newer request.
    let c3 = coord.launch(3, 13).unwrap();
    coord.finish(13, Outcome::Chosen("com.ex/.A"));
    let c4 = coord.launch(3, 14).unwrap();
    assert_ne!(c4, c3);
    coord.on_activity_result(c3);
    assert!(!coord.sessions[&14].settling);
    assert_eq!(coord.pending_id, Some(14));
}

#[test]
fn kotlin_and_manifest_share_wiring_matches_rust_contract() {
    let plan_src = include_str!("share/plan.rs");
    let host_jni_src = include_str!("host/jni.rs");
    let activity_src = include_str!("../../../android/src/main/java/dev/rune/RuneActivity.kt");
    let view_src = include_str!("../../../android/src/main/java/dev/rune/RuneView.kt");
    let share_src = include_str!("../../../android/src/main/java/dev/rune/RuneShare.kt");
    let provider_src = include_str!("../../../android/src/main/java/dev/rune/RuneShareProvider.kt");
    let hello_manifest = include_str!("../../../../../examples/android-hello/AndroidManifest.xml");
    let gallery_manifest =
        include_str!("../../../../../examples/android-gallery/AndroidManifest.xml");

    assert!(plan_src.contains("#![forbid(unsafe_code)]"));
    assert!(host_jni_src.contains("host.matches_view(env, view_obj)"));

    assert_eq!(REQUEST_CODE_SHARE, 0x5258);
    assert_eq!(REQUEST_CODE_SHARE_COUNT, 8);
    assert!(activity_src.contains("private const val REQUEST_CODE_SHARE: Int = 0x5258"));
    assert!(activity_src.contains("private const val REQUEST_CODE_SHARE_COUNT: Int = 8"));
    assert!(activity_src.contains("pendingShareRequestId"));
    assert!(activity_src.contains("pendingShareRequestCodes"));
    assert!(activity_src.contains("runeView.onShare ="));
    assert!(activity_src.contains("runeView.onShareFinished ="));
    assert!(activity_src.contains("runeView.onShareActivityResult(requestId)"));
    assert!(activity_src.contains("runeView.rebindPendingShare("));
    let ar_start = activity_src.find("override fun onActivityResult(").unwrap();
    let ar_end = activity_src[ar_start..]
        .find("override fun onRequestPermissionsResult(")
        .unwrap();
    assert!(!activity_src[ar_start..ar_start + ar_end].contains("pendingShareRequestId = null"));

    assert!(view_src.contains("var onShare: ((requestId: Long, intent: Intent) -> Unit)? = null"));
    assert!(view_src.contains("var onShareFinished: ((requestId: Long) -> Unit)? = null"));
    assert!(view_src.contains("fun startShare("));
    assert!(view_src.contains(
        "private external fun nativeShareResult(requestId: Long, status: Int, value: String?)"
    ));
    assert!(view_src.contains("fun deliverShareChosen("));
    assert!(view_src.contains("fun deliverShareDismissed("));
    assert!(view_src.contains("fun deliverShareFailed("));
    assert!(view_src.contains("fun deliverShareBusy("));
    assert!(view_src.contains("RuneShare.detachForView(this)"));
    assert!(view_src.contains("RuneShare.cancelForView(this)"));
    assert!(view_src.contains("RuneShare.cancelAllDetached()"));
    let td_start = view_src
        .find("private fun teardownViewCallbacks()")
        .unwrap();
    let td_end = view_src[td_start..]
        .find("fun detachForConfigChange()")
        .unwrap();
    assert!(!view_src[td_start..td_start + td_end].contains("RuneShare.cancelForView"));

    for needle in [
        "STATUS_BUSY: Int = 3",
        "private object Api31",
        "private object Api33",
        "RECEIVER_NOT_EXPORTED",
        "FLAG_MUTABLE",
        "FLAG_ONE_SHOT",
        "EXTRA_CHOSEN_COMPONENT",
        "FLAG_GRANT_READ_URI_PERMISSION",
        "ACTION_SEND_MULTIPLE",
        "ClipData.Item(",
        "SETTLE_DELAY_MS",
        "hasOtherActiveSessionLocked",
    ] {
        assert!(share_src.contains(needle), "RuneShare.kt missing {needle}");
    }

    for needle in [
        "private object Api33",
        "ComponentInfoFlags.of(0L)",
        "AUTHORITY_SUFFIX = \".rune.share\"",
        "MAX_ENTRIES = 512",
        "if (info.exported)",
        "if (!info.grantUriPermissions)",
        "if (mode != \"r\")",
    ] {
        assert!(
            provider_src.contains(needle),
            "RuneShareProvider.kt missing {needle}"
        );
    }

    for (label, manifest, auth) in [
        ("android-hello", hello_manifest, "dev.rune.hello.rune.share"),
        (
            "android-gallery",
            gallery_manifest,
            "dev.rune.gallery.rune.share",
        ),
    ] {
        assert!(
            manifest.contains("android:name=\"dev.rune.RuneShareProvider\""),
            "{label} missing RuneShareProvider"
        );
        assert!(
            manifest.contains(&format!("android:authorities=\"{auth}\"")),
            "{label} missing authority {auth}"
        );
    }
}
