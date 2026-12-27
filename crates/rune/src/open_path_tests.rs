use super::*;
use crate::{Cx, Env, OpenUrlError, Runtime, Tx, el::{El, el}};

#[test]
fn validates_path_syntax_without_touching_filesystem() {
    // Nonexistent paths are accepted syntactically (no stat on the UI thread).
    assert_eq!(
        check_for_platform(Path::new("/definitely/does/not/exist/file.txt"), true),
        Ok(PathBuf::from("/definitely/does/not/exist/file.txt")),
    );
    assert_eq!(check_for_platform(Path::new("relative/file.txt"), true), Ok(PathBuf::from("relative/file.txt")));
    assert_eq!(check_for_platform(Path::new(" "), true), Ok(PathBuf::from(" ")));
    assert_eq!(check_for_platform(Path::new("-leading-dash.txt"), true), Ok(PathBuf::from("-leading-dash.txt")));
    assert_eq!(check_for_platform(Path::new("café/日本語.png"), true), Ok(PathBuf::from("café/日本語.png")));

    assert_eq!(check_for_platform(Path::new(""), true), Err(OpenPathError::Empty));
    assert_eq!(check_for_platform(Path::new("a\0b"), true), Err(OpenPathError::Invalid));
    assert_eq!(check_for_platform(Path::new("\0"), true), Err(OpenPathError::Invalid));

    // Unsupported platforms (wasm32, mobile) refuse every path up front.
    assert_eq!(check_for_platform(Path::new("/tmp/a.txt"), false), Err(OpenPathError::Unsupported));
    assert_eq!(check_for_platform(Path::new(""), false), Err(OpenPathError::Unsupported));
}

#[test]
fn error_display_messages_are_clear() {
    assert_eq!(OpenPathError::Empty.to_string(), "empty path");
    assert_eq!(OpenPathError::Invalid.to_string(), "not a valid path");
    assert!(OpenPathError::Unsupported.to_string().contains("not supported"));
    assert_eq!(OpenPathError::Failed("boom".into()).to_string(), "couldn't open the path: boom");
}

#[test]
fn file_uri_encoding_handles_reserved_chars_unicode_and_raw_bytes() {
    assert_eq!(
        file_uri_from_bytes(b"/home/me/notes.txt").as_deref(),
        Some("file:///home/me/notes.txt"),
    );
    assert_eq!(
        file_uri_from_bytes(b"/home/me/My File #1 (100%)?a=b[0].txt").as_deref(),
        Some("file:///home/me/My%20File%20%231%20%28100%25%29%3Fa%3Db%5B0%5D.txt"),
    );
    assert_eq!(
        file_uri_from_bytes("/home/me/café.txt".as_bytes()).as_deref(),
        Some("file:///home/me/caf%C3%A9.txt"),
    );
    assert_eq!(
        file_uri_from_bytes(b"/tmp/\xff\xfe").as_deref(),
        Some("file:///tmp/%FF%FE"),
    );
    assert_eq!(file_uri_from_bytes(b""), None);
    assert_eq!(file_uri_from_bytes(b"relative/path"), None);
    assert_eq!(file_uri_from_bytes(b"/tmp/a\0b"), None);
}

#[test]
fn reveal_fallback_and_xdg_open_arg_guard_edges() {
    assert_eq!(reveal_fallback_target(Path::new("/home/me/doc.pdf")), PathBuf::from("/home/me"));
    assert_eq!(reveal_fallback_target(Path::new("/home/me")), PathBuf::from("/home"));
    assert_eq!(reveal_fallback_target(Path::new("/")), PathBuf::from("/"));
    assert_eq!(reveal_fallback_target(Path::new("notes.txt")), PathBuf::from("."));

    assert_eq!(xdg_open_arg(Path::new("-flag.txt")), OsString::from("./-flag.txt"));
    assert_eq!(xdg_open_arg(Path::new("/tmp/-flag.txt")), OsString::from("/tmp/-flag.txt"));
    assert_eq!(xdg_open_arg(Path::new("notes.txt")), OsString::from("notes.txt"));
}

#[test]
fn windows_shell_wide_strips_verbatim_prefixes_and_normalizes_slashes() {
    let to_units = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
    let from_wide = |w: Vec<u16>| {
        assert_eq!(w.last(), Some(&0), "must be NUL-terminated");
        String::from_utf16(&w[..w.len() - 1]).unwrap()
    };

    assert_eq!(from_wide(windows_shell_wide_from_units(&to_units("C:/dir/sub/a.txt"))), r"C:\dir\sub\a.txt");
    assert_eq!(from_wide(windows_shell_wide_from_units(&to_units(r"\\?\C:\dir\a.txt"))), r"C:\dir\a.txt");
    assert_eq!(from_wide(windows_shell_wide_from_units(&to_units(r"\\?\C:/dir/a.txt"))), r"C:\dir\a.txt");
    assert_eq!(
        from_wide(windows_shell_wide_from_units(&to_units(r"\\?\UNC\server\share/a.txt"))),
        r"\\server\share\a.txt",
    );
    assert_eq!(
        from_wide(windows_shell_wide_from_units(&to_units(r"\\?\Volume{1234}\a.txt"))),
        r"\\?\Volume{1234}\a.txt",
    );
}

#[test]
fn headless_runtime_records_open_and_reveal_requests_and_keeps_open_url_strict() {
    fn view(_: &Vec<&'static str>, _: &mut Cx<Vec<&'static str>>) -> El {
        crate::row().key("row").size(40.0, 20.0)
            .child(el().key("open").size(20.0, 20.0).on_press(|seen: &mut Vec<&'static str>, tx: &mut Tx| {
                seen.push("open");
                tx.open_path("/nonexistent/clicked.txt").unwrap();
            }))
            .child(el().key("reveal").size(20.0, 20.0).on_press(|seen: &mut Vec<&'static str>, tx: &mut Tx| {
                seen.push("reveal");
                tx.reveal_path("/nonexistent/folder").unwrap();
            }))
    }

    let mut rt = Runtime::new(Vec::new(), view, (80.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let mut results = Vec::new();
    let mut file_url_result = None;
    rt.update(|_, tx| {
        results.push(tx.open_path("/nonexistent/docs"));
        results.push(tx.open_path(""));
        results.push(tx.reveal_path("bad\0path"));
        results.push(tx.reveal_path("relative/report.pdf"));
        file_url_result = Some(tx.open_url("file:///etc/hosts"));
    });

    assert_eq!(results, [Ok(()), Err(OpenPathError::Empty), Err(OpenPathError::Invalid), Ok(())]);
    assert_eq!(file_url_result, Some(Err(OpenUrlError::UnsupportedScheme("file".into()))));

    let open_at = rt.find("open").expect("open button");
    rt.pointer_down(open_at.0, open_at.1);
    rt.pointer_up(open_at.0, open_at.1);
    let reveal_at = rt.find("reveal").expect("reveal button");
    rt.pointer_down(reveal_at.0, reveal_at.1);
    rt.pointer_up(reveal_at.0, reveal_at.1);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state, ["open", "reveal"]);
    assert_eq!(
        rt.take_path_requests(),
        [
            PathRequest { path: PathBuf::from("/nonexistent/docs"), action: PathAction::Open },
            PathRequest { path: PathBuf::from("relative/report.pdf"), action: PathAction::Reveal },
            PathRequest { path: PathBuf::from("/nonexistent/clicked.txt"), action: PathAction::Open },
            PathRequest { path: PathBuf::from("/nonexistent/folder"), action: PathAction::Reveal },
        ],
    );
    assert!(rt.take_path_requests().is_empty());
    assert!(rt.take_url_requests().is_empty());
}

#[test]
fn idle_app_without_path_requests_stays_idle_and_empty() {
    fn view(_: &(), _: &mut Cx<()>) -> El { el().size(20.0, 20.0) }
    let mut rt = Runtime::new((), view, (20.0, 20.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(!rt.frame(1.0 / 60.0), "idle runtime should not request frames");
    assert!(rt.take_path_requests().is_empty());
}

#[test]
fn native_dispatch_seam_routes_requests_to_launcher_without_recording() {
    let mut rt = Runtime::new((), |_, _| el().size(20.0, 20.0), (100.0, 100.0), Env::new(true, 1.0));
    rt.host.open_urls_natively = true;

    let mut launched = Vec::new();
    let requests = vec![
        PathRequest { path: PathBuf::from("/a/first.txt"), action: PathAction::Open },
        PathRequest { path: PathBuf::from("/a/second.txt"), action: PathAction::Reveal },
    ];
    rt.host.dispatch_paths(requests.clone(), |req| {
        let fail = req.action == PathAction::Reveal;
        launched.push(req);
        if fail { Err(OpenPathError::Failed("simulated failure".into())) } else { Ok(()) }
    });

    assert_eq!(launched, requests);
    assert!(rt.take_path_requests().is_empty(), "native dispatch must not queue into headless buffer");
}

#[test]
fn standalone_open_and_reveal_validate_and_noop_when_headless() {
    if SUPPORTED_PLATFORM {
        assert_eq!(crate::open_path(""), Err(OpenPathError::Empty));
        assert_eq!(crate::open_path("bad\0path"), Err(OpenPathError::Invalid));
        assert_eq!(crate::reveal_path(""), Err(OpenPathError::Empty));
        assert_eq!(crate::reveal_path("bad\0path"), Err(OpenPathError::Invalid));
        // Under `cfg!(test)`, standalone helpers run headless and never launch external apps.
        assert_eq!(crate::open_path("/nonexistent/report.pdf"), Ok(()));
        assert_eq!(crate::reveal_path("/nonexistent/folder"), Ok(()));
    } else {
        assert_eq!(crate::open_path("/nonexistent/report.pdf"), Err(OpenPathError::Unsupported));
        assert_eq!(crate::reveal_path("/nonexistent/folder"), Err(OpenPathError::Unsupported));
    }
}

#[test]
fn dispatch_path_for_platform_routes_live_and_suppresses_headless() {
    let mut launched = Vec::new();
    // Validation errors fail even when headless.
    assert_eq!(
        dispatch_path_for_platform(Path::new(""), PathAction::Open, true, true, |req| {
            launched.push(req);
            Ok(())
        }),
        Err(OpenPathError::Empty),
    );
    assert_eq!(
        dispatch_path_for_platform(Path::new("a\0b"), PathAction::Reveal, true, true, |req| {
            launched.push(req);
            Ok(())
        }),
        Err(OpenPathError::Invalid),
    );
    assert_eq!(
        dispatch_path_for_platform(Path::new("/tmp/a.txt"), PathAction::Open, false, true, |req| {
            launched.push(req);
            Ok(())
        }),
        Err(OpenPathError::Unsupported),
    );
    // Valid headless calls succeed without invoking the OS launcher.
    assert_eq!(
        dispatch_path_for_platform(Path::new("/tmp/a.txt"), PathAction::Open, true, true, |req| {
            launched.push(req);
            Ok(())
        }),
        Ok(()),
    );
    assert!(launched.is_empty());

    // Live calls route both actions to the launcher and surface dispatch errors.
    assert_eq!(
        dispatch_path_for_platform(Path::new("/tmp/a.txt"), PathAction::Open, true, false, |req| {
            launched.push(req);
            Ok(())
        }),
        Ok(()),
    );
    assert_eq!(
        dispatch_path_for_platform(
            Path::new("/tmp/b.txt"),
            PathAction::Reveal,
            true,
            false,
            |req| {
                launched.push(req);
                Err(OpenPathError::Failed("worker stopped".into()))
            },
        ),
        Err(OpenPathError::Failed("worker stopped".into())),
    );
    assert_eq!(
        launched,
        [
            PathRequest { path: PathBuf::from("/tmp/a.txt"), action: PathAction::Open },
            PathRequest { path: PathBuf::from("/tmp/b.txt"), action: PathAction::Reveal },
        ],
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn scoped_headless_guard_suppresses_worker_threads_without_leaking_thread_local() {
    let _guard = crate::credentials::HeadlessRuntimeGuard::enter();
    let seen = std::thread::spawn(|| {
        (
            crate::credentials::any_scoped_headless_active(),
            crate::credentials::headless_runtime_noted(),
        )
    })
    .join();
    assert_eq!(seen.ok(), Some((true, false)));
}

#[test]
fn windows_open_verb_is_explicit_open() {
    assert_eq!(WINDOWS_OPEN_VERB.last(), Some(&0));
    assert_eq!(
        String::from_utf16(&WINDOWS_OPEN_VERB[..WINDOWS_OPEN_VERB.len() - 1]).ok().as_deref(),
        Some("open"),
    );
}

#[cfg(target_os = "windows")]
#[test]
fn windows_shell_execute_info_uses_explicit_open_and_no_ui() {
    use rune_win32::Win32::UI::Shell::{SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW};
    use rune_win32::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let wide: Vec<u16> = "C:\\docs\\report.pdf".encode_utf16().chain([0]).collect();
    let info = build_shell_execute_info(&wide);
    let (cb_size, f_mask, lp_verb, lp_file, n_show) =
        (info.cbSize, info.fMask, info.lpVerb, info.lpFile, info.nShow);
    assert_eq!(cb_size, std::mem::size_of::<SHELLEXECUTEINFOW>() as u32);
    assert_eq!(f_mask, SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC);
    assert!(!lp_verb.is_null(), "must pass explicit \"open\" verb, never NULL");
    assert_eq!(lp_verb, WINDOWS_OPEN_VERB.as_ptr());
    assert_eq!(lp_file, wide.as_ptr());
    assert_eq!(n_show, SW_SHOWNORMAL);
}

#[cfg(target_os = "macos")]
#[test]
fn macos_file_url_sets_directory_flag_without_stat() {
    rune_objc::autoreleasepool(|| {
        let file = build_macos_file_url("/nonexistent/path/with space/file.txt", false)
            .expect("file URL");
        assert_eq!(
            file.absolute_string().expect("absoluteString").to_string_utf8(),
            "file:///nonexistent/path/with%20space/file.txt",
        );
        let dir = build_macos_file_url("/nonexistent/path/folder", true).expect("dir URL");
        assert_eq!(
            dir.absolute_string().expect("absoluteString").to_string_utf8(),
            "file:///nonexistent/path/folder/",
        );
        assert!(build_macos_file_url("", false).is_none());
    });
}

#[test]
fn validates_open_paths_with_syntax_without_touching_filesystem() {
    let check = |app: &str, paths: &[&str], supported: bool| {
        let mut iter = paths.iter().copied().map(PathBuf::from);
        let mut next = || iter.next();
        make_open_with_request(OsStr::new(app), &mut next, supported)
    };

    // Nonexistent apps and paths are accepted syntactically (no stat on the UI thread).
    assert_eq!(
        check(
            "/nonexistent/editor",
            &["/nonexistent/a.txt", "relative/b.txt", " ", "-flag.txt", "café/日本語.png"],
            true,
        ),
        Ok(OpenWithRequest::new(
            "/nonexistent/editor",
            ["/nonexistent/a.txt", "relative/b.txt", " ", "-flag.txt", "café/日本語.png"],
        )),
    );
    assert_eq!(
        check("/Applications/Visual Studio Code.app", &["/tmp/project"], true),
        Ok(OpenWithRequest::new("/Applications/Visual Studio Code.app", ["/tmp/project"])),
    );

    // Empty application, empty path list, or any empty path element returns Empty.
    assert_eq!(check("", &["/tmp/a.txt"], true), Err(OpenPathError::Empty));
    assert_eq!(check("/usr/bin/code", &[], true), Err(OpenPathError::Empty));
    assert_eq!(check("/usr/bin/code", &[""], true), Err(OpenPathError::Empty));
    assert_eq!(check("/usr/bin/code", &["/tmp/a.txt", ""], true), Err(OpenPathError::Empty));
    assert_eq!(check("/usr/bin/code", &["", "/tmp/a.txt"], true), Err(OpenPathError::Empty));

    // Embedded NUL in application or any path element returns Invalid.
    assert_eq!(check("bad\0app", &["/tmp/a.txt"], true), Err(OpenPathError::Invalid));
    assert_eq!(check("\0", &["/tmp/a.txt"], true), Err(OpenPathError::Invalid));
    assert_eq!(check("/usr/bin/code", &["bad\0path"], true), Err(OpenPathError::Invalid));
    assert_eq!(
        check("/usr/bin/code", &["/tmp/ok.txt", "bad\0path"], true),
        Err(OpenPathError::Invalid),
    );

    // Unsupported platforms refuse everything up front.
    assert_eq!(check("/usr/bin/code", &["/tmp/a.txt"], false), Err(OpenPathError::Unsupported));
    assert_eq!(check("", &[], false), Err(OpenPathError::Unsupported));
}

#[test]
fn resolve_application_path_preserves_bare_names_and_resolves_relative_paths() {
    // Bare executable names keep no directory prefix so `Command::new` can resolve them on PATH.
    assert_eq!(resolve_application_path(Path::new("code")), PathBuf::from("code"));
    assert_eq!(resolve_application_path(Path::new("notepad.exe")), PathBuf::from("notepad.exe"));

    #[cfg(not(target_arch = "wasm32"))]
    {
        let rel = resolve_application_path(Path::new("./bin/editor"));
        assert!(rel.is_absolute(), "relative path with separator should resolve: {rel:?}");
    }
}

#[test]
fn macos_app_bundle_extension_matches_only_app_bundles() {
    assert!(is_macos_app_bundle_extension(Path::new("/Applications/TextEdit.app")));
    assert!(is_macos_app_bundle_extension(Path::new("/Applications/TextEdit.app/")));
    assert!(is_macos_app_bundle_extension(Path::new("/Applications/CUSTOM.APP")));
    assert!(!is_macos_app_bundle_extension(Path::new("TextEdit")));
    assert!(!is_macos_app_bundle_extension(Path::new("/usr/bin/code")));
    assert!(!is_macos_app_bundle_extension(Path::new("/usr/bin/app")));
    assert!(!is_macos_app_bundle_extension(Path::new("/Applications/Visual Studio Code")));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn macos_app_bundle_dir_routes_only_existing_app_directories() {
    let uniq = std::process::id();
    let root = std::env::temp_dir().join(format!("rune-open-with-bundle-test-{uniq}"));
    std::fs::remove_dir_all(&root).ok();
    let bundle_dir = root.join("Editor.app");
    let plain_dir = root.join("PlainFolder");
    let regular_app_file = root.join("script.app");
    std::fs::create_dir_all(&bundle_dir).expect("create .app dir");
    std::fs::create_dir_all(&plain_dir).expect("create plain dir");
    std::fs::write(&regular_app_file, b"#!/bin/sh\n").expect("create .app file");

    assert_eq!(macos_app_bundle_dir(&bundle_dir), Some(resolve_path(&bundle_dir)));
    assert_eq!(macos_app_bundle_dir(&regular_app_file), None);
    assert_eq!(macos_app_bundle_dir(&plain_dir), None);
    // Bare `.app`-suffixed name that is not a local bundle dir falls through to `Command::new`.
    assert_eq!(macos_app_bundle_dir(Path::new("nonexistent-cli-tool.app")), None);
    assert_eq!(macos_app_bundle_dir(&root.join("Missing.app")), None);

    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn headless_runtime_records_open_with_requests_fifo_and_keeps_path_requests_unchanged() {
    fn view(_: &Vec<&'static str>, _: &mut Cx<Vec<&'static str>>) -> El {
        crate::row().key("row").size(40.0, 20.0)
            .child(el().key("open_with").size(20.0, 20.0).on_press(|seen: &mut Vec<&'static str>, tx: &mut Tx| {
                seen.push("open_with");
                let res = tx.open_paths_with(
                    "/Applications/Visual Studio Code.app",
                    ["/nonexistent/a.rs", "/nonexistent/b.rs"],
                );
                if SUPPORTED_PLATFORM {
                    assert_eq!(res, Ok(()));
                } else {
                    assert_eq!(res, Err(OpenPathError::Unsupported));
                }
            }))
            .child(el().key("open_default").size(20.0, 20.0).on_press(|seen: &mut Vec<&'static str>, tx: &mut Tx| {
                seen.push("open_default");
                let res = tx.open_path("/nonexistent/default.txt");
                if SUPPORTED_PLATFORM {
                    assert_eq!(res, Ok(()));
                } else {
                    assert_eq!(res, Err(OpenPathError::Unsupported));
                }
            }))
    }

    let mut rt = Runtime::new(Vec::new(), view, (80.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let mut results = Vec::new();
    rt.update(|_, tx| {
        results.push(tx.open_paths_with("/usr/bin/code", ["/nonexistent/first.txt"]));
        results.push(tx.open_paths_with("", ["/nonexistent/first.txt"]));
        results.push(tx.open_paths_with("/usr/bin/code", std::iter::empty::<&str>()));
        results.push(tx.open_paths_with("/usr/bin/code", ["/nonexistent/ok.txt", ""]));
        results.push(tx.open_paths_with("bad\0app", ["/nonexistent/first.txt"]));
        results.push(tx.open_paths_with("/usr/bin/code", ["bad\0path"]));
        results.push(tx.open_paths_with("subl", ["relative/one.txt", "relative/two.txt"]));
    });

    if SUPPORTED_PLATFORM {
        assert_eq!(
            results,
            [
                Ok(()),
                Err(OpenPathError::Empty),
                Err(OpenPathError::Empty),
                Err(OpenPathError::Empty),
                Err(OpenPathError::Invalid),
                Err(OpenPathError::Invalid),
                Ok(()),
            ],
        );
    } else {
        assert_eq!(results, vec![Err(OpenPathError::Unsupported); 7]);
    }

    let open_with_at = rt.find("open_with").expect("open_with button");
    rt.pointer_down(open_with_at.0, open_with_at.1);
    rt.pointer_up(open_with_at.0, open_with_at.1);
    let default_at = rt.find("open_default").expect("open_default button");
    rt.pointer_down(default_at.0, default_at.1);
    rt.pointer_up(default_at.0, default_at.1);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state, ["open_with", "open_default"]);
    if SUPPORTED_PLATFORM {
        assert_eq!(
            rt.take_open_with_requests(),
            [
                OpenWithRequest::new("/usr/bin/code", ["/nonexistent/first.txt"]),
                OpenWithRequest::new("subl", ["relative/one.txt", "relative/two.txt"]),
                OpenWithRequest::new(
                    "/Applications/Visual Studio Code.app",
                    ["/nonexistent/a.rs", "/nonexistent/b.rs"],
                ),
            ],
        );
        assert!(rt.take_open_with_requests().is_empty());

        // `PathRequest` and `PathAction` remain completely untouched and independent.
        assert_eq!(
            rt.take_path_requests(),
            [PathRequest { path: PathBuf::from("/nonexistent/default.txt"), action: PathAction::Open }],
        );
        assert!(rt.take_path_requests().is_empty());
    } else {
        assert!(rt.take_open_with_requests().is_empty());
        assert!(rt.take_path_requests().is_empty());
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn offscreen_dialog_suppression_drops_open_with_requests() {
    let mut rt = Runtime::new((), |_, _| el().size(20.0, 20.0), (40.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    {
        let _guard = crate::compose::suppress_offscreen_dialogs();
        let mut res = None;
        rt.update(|_, tx| {
            res = Some(tx.open_paths_with("/usr/bin/code", ["/nonexistent/suppressed.txt"]));
        });
        if SUPPORTED_PLATFORM {
            assert_eq!(res, Some(Ok(())));
        } else {
            assert_eq!(res, Some(Err(OpenPathError::Unsupported)));
        }
        assert!(rt.take_open_with_requests().is_empty());
    }
}

#[test]
fn native_open_with_dispatch_seam_routes_requests_to_launcher_without_recording() {
    let mut rt = Runtime::new((), |_, _| el().size(20.0, 20.0), (100.0, 100.0), Env::new(true, 1.0));
    rt.host.open_urls_natively = true;

    let mut launched = Vec::new();
    let requests = vec![
        OpenWithRequest::new("/usr/bin/code", ["/a/first.txt"]),
        OpenWithRequest::new("/usr/bin/zed", ["/a/second.txt", "/a/third.txt"]),
    ];
    let calls: Vec<OpenWithCall> =
        requests.iter().cloned().map(|request| OpenWithCall { request, on_result: None }).collect();
    rt.core_mut().dispatch_open_with(calls, |req, _| {
        let fail = req.application == Path::new("/usr/bin/zed");
        launched.push(req);
        if fail { Err(OpenPathError::Failed("simulated failure".into())) } else { Ok(()) }
    });

    assert_eq!(launched, requests);
    assert!(
        rt.take_open_with_requests().is_empty(),
        "native dispatch must not queue into headless buffer",
    );
}

#[test]
fn standalone_open_paths_with_validates_and_noops_when_headless() {
    if SUPPORTED_PLATFORM {
        assert_eq!(crate::open_paths_with("", ["/tmp/a.txt"]), Err(OpenPathError::Empty));
        assert_eq!(
            crate::open_paths_with("/usr/bin/code", std::iter::empty::<&str>()),
            Err(OpenPathError::Empty),
        );
        assert_eq!(
            crate::open_paths_with("/usr/bin/code", ["/tmp/a.txt", ""]),
            Err(OpenPathError::Empty),
        );
        assert_eq!(
            crate::open_paths_with("bad\0app", ["/tmp/a.txt"]),
            Err(OpenPathError::Invalid),
        );
        assert_eq!(
            crate::open_paths_with("/usr/bin/code", ["bad\0path"]),
            Err(OpenPathError::Invalid),
        );
        // Under `cfg!(test)`, standalone helpers run headless and never launch external apps.
        assert_eq!(
            crate::open_paths_with("/usr/bin/code", ["/nonexistent/a.txt", "/nonexistent/b.txt"]),
            Ok(()),
        );
    } else {
        assert_eq!(
            crate::open_paths_with("/usr/bin/code", ["/nonexistent/a.txt"]),
            Err(OpenPathError::Unsupported),
        );
    }
}

#[test]
fn dispatch_open_with_for_platform_routes_live_and_suppresses_headless() {
    let run = |app: &str,
               paths: &[&str],
               supported: bool,
               is_headless: bool,
               launched: &mut Vec<OpenWithRequest>,
               fail: bool| {
        let mut iter = paths.iter().copied().map(PathBuf::from);
        let mut next = || iter.next();
        dispatch_open_with_for_platform(OsStr::new(app), &mut next, supported, is_headless, |req| {
            launched.push(req);
            if fail { Err(OpenPathError::Failed("worker stopped".into())) } else { Ok(()) }
        })
    };

    let mut launched = Vec::new();
    // Validation errors fail even when headless.
    assert_eq!(run("", &["/tmp/a.txt"], true, true, &mut launched, false), Err(OpenPathError::Empty));
    assert_eq!(run("/usr/bin/code", &[], true, true, &mut launched, false), Err(OpenPathError::Empty));
    assert_eq!(
        run("/usr/bin/code", &["a\0b"], true, true, &mut launched, false),
        Err(OpenPathError::Invalid),
    );
    assert_eq!(
        run("/usr/bin/code", &["/tmp/a.txt"], false, true, &mut launched, false),
        Err(OpenPathError::Unsupported),
    );
    // Valid headless calls succeed without invoking the OS launcher.
    assert_eq!(run("/usr/bin/code", &["/tmp/a.txt"], true, true, &mut launched, false), Ok(()));
    assert!(launched.is_empty());

    // Live calls route requests to the launcher and surface dispatch errors.
    assert_eq!(
        run("/usr/bin/code", &["/tmp/a.txt", "/tmp/b.txt"], true, false, &mut launched, false),
        Ok(()),
    );
    assert_eq!(
        run("/usr/bin/zed", &["/tmp/c.txt"], true, false, &mut launched, true),
        Err(OpenPathError::Failed("worker stopped".into())),
    );
    assert_eq!(
        launched,
        [
            OpenWithRequest::new("/usr/bin/code", ["/tmp/a.txt", "/tmp/b.txt"]),
            OpenWithRequest::new("/usr/bin/zed", ["/tmp/c.txt"]),
        ],
    );
}

#[test]
fn open_with_request_args_validation_and_argv_order() {
    let req = OpenWithRequest::new("/usr/bin/code", ["/nonexistent/a.txt", "/nonexistent/b.txt"])
        .arg("--reuse-window")
        .args_before(["--label", ""])
        .arg_after("--")
        .args_after(["--wait"]);
    let validated = validate_open_with_request(req.clone(), true).expect("empty string arg is valid");
    assert_eq!(validated, req);

    // Embedded NUL in args_before or args_after returns Invalid.
    let bad_before = OpenWithRequest::new("/usr/bin/code", ["/tmp/a.txt"]).arg_before("bad\0arg");
    assert_eq!(validate_open_with_request(bad_before, true), Err(OpenPathError::Invalid));
    let bad_after = OpenWithRequest::new("/usr/bin/code", ["/tmp/a.txt"]).arg_after("bad\0arg");
    assert_eq!(validate_open_with_request(bad_after, true), Err(OpenPathError::Invalid));
    assert_eq!(validate_open_with_request(req.clone(), false), Err(OpenPathError::Unsupported));

    // Direct-executable argv preserves args_before, resolved paths, then args_after.
    let argv = build_open_with_argv(&req);
    assert_eq!(
        argv,
        vec![
            OsString::from("--reuse-window"),
            OsString::from("--label"),
            OsString::from(""),
            resolve_path(Path::new("/nonexistent/a.txt")).into_os_string(),
            resolve_path(Path::new("/nonexistent/b.txt")).into_os_string(),
            OsString::from("--"),
            OsString::from("--wait"),
        ],
    );
}

#[test]
fn open_paths_with_then_and_open_with_headless_callbacks_and_simulated_failure() {
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

    let mut rt = Runtime::new(
        Vec::<Result<(), OpenPathError>>::new(),
        |_, _| el().size(20.0, 20.0),
        (40.0, 40.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Synchronous validation errors return Err immediately without invoking on_result.
    let called = Arc::new(AtomicUsize::new(0));
    let called_bad = Arc::clone(&called);
    let mut bad_res = None;
    rt.update(|_, tx| {
        bad_res = Some(tx.open_paths_with_then(
            "",
            ["/tmp/a.txt"],
            move |_: &mut Vec<Result<(), OpenPathError>>, _, _| {
                called_bad.fetch_add(1, Ordering::SeqCst);
            },
        ));
    });
    rt.frame(1.0 / 60.0);
    if SUPPORTED_PLATFORM {
        assert_eq!(bad_res, Some(Err(OpenPathError::Empty)));
    } else {
        assert_eq!(bad_res, Some(Err(OpenPathError::Unsupported)));
        assert_eq!(called.load(Ordering::SeqCst), 0);
        return;
    }
    assert_eq!(called.load(Ordering::SeqCst), 0);
    assert!(rt.take_open_with_requests().is_empty());

    // Headless default records requests with args in FIFO order and delivers Ok(()) on next frame.
    let req_with_args = OpenWithRequest::new("code", ["/tmp/b.txt"]).arg("--goto").arg_after("--wait");
    let req_clone = req_with_args.clone();
    rt.update(move |_, tx| {
        tx.open_paths_with("subl", ["/tmp/a.txt"]).unwrap();
        tx.open_paths_with_then(
            "zed",
            ["/tmp/z.txt"],
            |s: &mut Vec<Result<(), OpenPathError>>, res, _| s.push(res),
        )
        .unwrap();
        tx.open_with(req_clone, |s: &mut Vec<Result<(), OpenPathError>>, res, _| s.push(res))
            .unwrap();
    });
    assert_eq!(
        rt.take_open_with_requests(),
        [
            OpenWithRequest::new("subl", ["/tmp/a.txt"]),
            OpenWithRequest::new("zed", ["/tmp/z.txt"]),
            req_with_args,
        ],
    );
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state, vec![Ok(()), Ok(())]);

    // Simulated headless failure records the request and delivers Err on the next frame.
    rt.set_headless_open_with_error(Some(OpenPathError::Failed("not found".into())));
    rt.update(|_, tx| {
        tx.open_paths_with_then(
            "missing-editor",
            ["/tmp/c.txt"],
            |s: &mut Vec<Result<(), OpenPathError>>, res, _| s.push(res),
        )
        .unwrap();
    });
    assert_eq!(rt.take_open_with_requests(), [OpenWithRequest::new("missing-editor", ["/tmp/c.txt"])]);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.last(), Some(&Err(OpenPathError::Failed("not found".into()))));

    // Clearing the override restores Ok(()).
    rt.set_headless_open_with_error(None);
    rt.update(|_, tx| {
        tx.open_paths_with_then(
            "ok-editor",
            ["/tmp/d.txt"],
            |s: &mut Vec<Result<(), OpenPathError>>, res, _| s.push(res),
        )
        .unwrap();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.last(), Some(&Ok(())));
    assert_eq!(rt.take_open_with_requests().len(), 1);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn native_open_with_async_reply_wakes_and_delivers_and_sync_err_reports() {
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

    let mut rt = Runtime::new(
        Vec::<(&'static str, Result<(), OpenPathError>)>::new(),
        |_, _| el().size(20.0, 20.0),
        (40.0, 40.0),
        Env::new(true, 1.0),
    );
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    rt.host.open_urls_natively = true;
    rt.host.set_open_with_waker(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::SeqCst);
    }));
    rt.frame(0.0);

    let mut replies = Vec::new();
    let calls = vec![
        OpenWithCall {
            request: OpenWithRequest::new("async-ok", ["/a.txt"]),
            on_result: Some(open_with_callback(
                |s: &mut Vec<(&'static str, Result<(), OpenPathError>)>, res, _| {
                    s.push(("async-ok", res));
                },
            )),
        },
        OpenWithCall {
            request: OpenWithRequest::new("async-err", ["/b.txt"]),
            on_result: Some(open_with_callback(
                |s: &mut Vec<(&'static str, Result<(), OpenPathError>)>, res, _| {
                    s.push(("async-err", res));
                },
            )),
        },
        OpenWithCall {
            request: OpenWithRequest::new("sync-err", ["/c.txt"]),
            on_result: Some(open_with_callback(
                |s: &mut Vec<(&'static str, Result<(), OpenPathError>)>, res, _| {
                    s.push(("sync-err", res));
                },
            )),
        },
    ];
    rt.core_mut().dispatch_open_with(calls, |req, on_done| {
        if req.application == Path::new("sync-err") {
            return Err(OpenPathError::Failed("worker stopped".into()));
        }
        replies.push((req.application, on_done.expect("callback registered")));
        Ok(())
    });

    assert_eq!(replies.len(), 2);
    assert!(rt.take_open_with_requests().is_empty());
    assert!(!rt.core().has_open_with_results());
    let wakes_before_async = wakes.load(Ordering::SeqCst);

    let handle = std::thread::spawn(move || {
        for (app, reply) in replies {
            if app == Path::new("async-ok") {
                reply.send(Ok(()));
            } else {
                reply.send(Err(OpenPathError::Failed("spawn enoent".into())));
            }
        }
    });
    handle.join().unwrap();

    assert_eq!(wakes.load(Ordering::SeqCst), wakes_before_async + 2);
    assert!(rt.core().has_open_with_results());
    rt.frame(1.0 / 60.0);
    assert!(!rt.core().has_open_with_results());
    assert_eq!(rt.state.len(), 3);
    assert!(rt.state.contains(&("sync-err", Err(OpenPathError::Failed("worker stopped".into())))));
    assert!(rt.state.contains(&("async-ok", Ok(()))));
    assert!(rt.state.contains(&("async-err", Err(OpenPathError::Failed("spawn enoent".into())))));

    // Dropping a reply without calling `send()` delivers cancelled and wakes once; a cloned
    // `OpenWithCallback` and a `launch` that calls `reply.send()` AND returns `Err` each fire once.
    let wakes_before = wakes.load(Ordering::SeqCst);
    let mut dropped_reply = None;
    let shared_cb = open_with_callback(
        |s: &mut Vec<(&'static str, Result<(), OpenPathError>)>, res, _| s.push(("cloned", res)),
    );
    let extra_calls = vec![
        OpenWithCall {
            request: OpenWithRequest::new("drop-me", ["/d.txt"]),
            on_result: Some(open_with_callback(
                |s: &mut Vec<(&'static str, Result<(), OpenPathError>)>, res, _| {
                    s.push(("drop-me", res));
                },
            )),
        },
        OpenWithCall {
            request: OpenWithRequest::new("cloned-1", ["/e.txt"]),
            on_result: Some(shared_cb.clone()),
        },
        OpenWithCall {
            request: OpenWithRequest::new("cloned-2", ["/f.txt"]),
            on_result: Some(shared_cb),
        },
        OpenWithCall {
            request: OpenWithRequest::new("send-and-err", ["/g.txt"]),
            on_result: Some(open_with_callback(
                |s: &mut Vec<(&'static str, Result<(), OpenPathError>)>, res, _| {
                    s.push(("send-and-err", res));
                },
            )),
        },
    ];
    rt.core_mut().dispatch_open_with(extra_calls, |req, on_done| {
        if req.application == Path::new("drop-me") {
            dropped_reply = on_done;
            Ok(())
        } else if req.application == Path::new("cloned-1") {
            on_done.expect("first clone keeps callback").send(Ok(()));
            Ok(())
        } else if req.application == Path::new("cloned-2") {
            assert!(on_done.is_none(), "second clone must not receive a callback");
            Ok(())
        } else {
            on_done.expect("send-and-err callback").send(Err(OpenPathError::Failed("early".into())));
            Err(OpenPathError::Failed("late".into()))
        }
    });
    let wakes_after_dispatch = wakes.load(Ordering::SeqCst);
    assert!(wakes_after_dispatch > wakes_before);
    drop(dropped_reply);
    assert_eq!(wakes.load(Ordering::SeqCst), wakes_after_dispatch + 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.iter().filter(|(k, _)| *k == "drop-me").count(),
        1,
    );
    assert!(rt.state.contains(&("drop-me", Err(OpenPathError::Failed("open request cancelled".into())))));
    assert_eq!(rt.state.iter().filter(|(k, _)| *k == "cloned").count(), 1);
    assert_eq!(
        rt.state.iter().filter(|(k, _)| *k == "send-and-err").collect::<Vec<_>>(),
        vec![&("send-and-err", Err(OpenPathError::Failed("late".into())))],
    );

    // Offscreen suppression drops callback-bearing requests and delivers Failed on the next frame.
    let _guard = crate::compose::suppress_offscreen_dialogs();
    rt.host.open_urls_natively = false;
    let mut suppressed_res = None;
    rt.update(|_, tx| {
        suppressed_res = Some(tx.open_paths_with_then(
            "suppressed",
            ["/h.txt"],
            |s: &mut Vec<(&'static str, Result<(), OpenPathError>)>, res, _| {
                s.push(("suppressed", res));
            },
        ));
    });
    assert!(rt.take_open_with_requests().is_empty());
    rt.frame(1.0 / 60.0);
    if SUPPORTED_PLATFORM {
        assert_eq!(suppressed_res, Some(Ok(())));
        assert!(rt.state.iter().any(|(k, r)| *k == "suppressed" && matches!(r, Err(OpenPathError::Failed(_)))));
    } else {
        assert_eq!(suppressed_res, Some(Err(OpenPathError::Unsupported)));
    }
}

#[test]
fn validates_trash_paths_syntax_and_display() {
    let check = |items: &[&str], supported: bool| {
        let mut iter = items.iter().copied().map(PathBuf::from);
        let mut next = || iter.next();
        make_trash_paths(&mut next, supported)
    };
    assert_eq!(check(&[], true), Err(TrashError::Empty));
    assert_eq!(check(&[""], true), Err(TrashError::Empty));
    assert_eq!(check(&["/tmp/a.txt", ""], true), Err(TrashError::Empty));
    assert_eq!(check(&["a\0b"], true), Err(TrashError::Invalid));
    assert_eq!(check(&["/tmp/a.txt"], false), Err(TrashError::Unsupported));
    assert_eq!(
        check(&["/tmp/a.jpg", "relative/b.xmp"], true),
        Ok(vec![PathBuf::from("/tmp/a.jpg"), PathBuf::from("relative/b.xmp")]),
    );
    assert_eq!(TrashError::Empty.to_string(), "empty path");
    assert_eq!(TrashError::Invalid.to_string(), "not a valid path");
    assert!(TrashError::Unsupported.to_string().contains("not supported"));
    assert_eq!(
        TrashError::Failed("boom".into()).to_string(),
        "couldn't move path to the Trash or Recycle Bin: boom",
    );
    let single = TrashError::Batch {
        succeeded: Vec::new(),
        failed: vec![TrashFailure { path: PathBuf::from("a.jpg"), reason: "missing".into() }],
    };
    assert_eq!(single.to_string(), "couldn't move a.jpg to the Trash or Recycle Bin: missing");
    let partial = TrashError::Batch {
        succeeded: vec![PathBuf::from("ok.jpg")],
        failed: vec![TrashFailure { path: PathBuf::from("bad.jpg"), reason: "denied".into() }],
    };
    assert!(partial.to_string().contains("1 of 2"));
}

#[test]
fn trash_paths_headless_manual_settlement_and_fencing() {
    let mut rt = Runtime::new(
        Vec::<Result<(), TrashError>>::new(),
        |_, _| el(),
        (40.0, 40.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    type Outcomes = Vec<Result<(), TrashError>>;
    let mut sync_results = Vec::new();
    rt.update(|_, tx| {
        sync_results.push(tx.trash_paths(std::iter::empty::<&str>(), |s: &mut Outcomes, r, _| {
            s.push(r);
        }));
        sync_results.push(tx.trash_paths(["bad\0path"], |s: &mut Outcomes, r, _| s.push(r)));
        sync_results.push(tx.trash_paths(
            ["/tmp/a.jpg", "/tmp/a.xmp"],
            |s: &mut Outcomes, r, _| s.push(r),
        ));
        sync_results.push(tx.trash_paths(["/tmp/b.jpg"], |s: &mut Outcomes, r, _| s.push(r)));
    });
    if !SUPPORTED_PLATFORM {
        assert!(sync_results.iter().all(|r| *r == Err(TrashError::Unsupported)));
        return;
    }
    assert_eq!(sync_results, [Err(TrashError::Empty), Err(TrashError::Invalid), Ok(()), Ok(())]);
    // Untaken and unknown ids cannot be settled yet.
    assert!(!rt.complete_trash(0, Ok(())));
    assert!(!rt.complete_trash(1, Ok(())));
    assert!(rt.state.is_empty());

    let reqs = rt.take_trash_requests();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].paths, [PathBuf::from("/tmp/a.jpg"), PathBuf::from("/tmp/a.xmp")]);
    assert_eq!(reqs[1].paths, [PathBuf::from("/tmp/b.jpg")]);
    assert_ne!(reqs[0].id, reqs[1].id);
    assert!(rt.take_trash_requests().is_empty());
    // Dropping the unused native reply handle must not auto-settle headless requests.
    rt.frame(0.016);
    assert!(rt.state.is_empty());

    let batch_err = TrashError::Batch {
        succeeded: Vec::new(),
        failed: vec![TrashFailure {
            path: PathBuf::from("/tmp/b.jpg"),
            reason: "locked".into(),
        }],
    };
    assert!(rt.complete_trash(reqs[0].id, Ok(())));
    assert!(!rt.complete_trash(reqs[0].id, Ok(())));
    assert!(rt.complete_trash(reqs[1].id, Err(batch_err.clone())));
    rt.frame(0.016);
    assert_eq!(rt.state, [Ok(()), Err(batch_err)]);
}

#[test]
fn trash_batch_dispatch_and_platform_helpers() {
    let mut iter = ["a.txt", "b.txt"].into_iter().map(PathBuf::from);
    let mut next = || iter.next();
    let mut seen = Vec::new();
    assert_eq!(
        trash::dispatch_trash_for_platform(&mut next, true, true, |p| {
            seen = p;
            Ok(())
        }),
        Ok(()),
    );
    assert!(seen.is_empty());

    let outcome = trash::run_batch(
        vec![PathBuf::from("one"), PathBuf::from("two"), PathBuf::from("three")],
        |p| {
            if p == Path::new("two") {
                Err("locked".into())
            } else {
                Ok(())
            }
        },
    );
    assert_eq!(
        outcome,
        Err(TrashError::Batch {
            succeeded: vec![PathBuf::from("one"), PathBuf::from("three")],
            failed: vec![TrashFailure { path: PathBuf::from("two"), reason: "locked".into() }],
        }),
    );

    let info = trash::format_trashinfo(b"/home/me/My Photo #1%.jpg", 1_700_000_000_000, Some(0));
    assert_eq!(
        info,
        "[Trash Info]\nPath=/home/me/My%20Photo%20%231%25.jpg\nDeletionDate=2023-11-14T22:13:20\n",
    );

    #[cfg(target_os = "windows")]
    {
        let flags = trash::windows::WINDOWS_TRASH_FLAGS;
        assert_ne!(flags & 0x0008_0000, 0, "FOFX_RECYCLEONDELETE");
        assert_ne!(flags & 0x2000_0000, 0, "FOFX_ADDUNDORECORD");
        assert_ne!(flags & 0x0040, 0, "FOF_ALLOWUNDO");
        assert_eq!(flags & 0x0614, 0x0614, "FOF_NO_UI");
    }

    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
    {
        let base = std::env::temp_dir().join(format!("rune-trash-test-{}", std::process::id()));
        std::fs::remove_dir_all(&base).ok();
        let trash_dir = base.join("Trash");
        let f1 = base.join("note.txt");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(&f1, b"first").unwrap();
        #[cfg(target_os = "linux")]
        {
            let f2 = base.join("note.txt");
            trash::freedesktop::trash_into_dir(&f1, &trash_dir, b"/note.txt", 1_700_000_000_000, Some(0)).unwrap();
            assert!(!f1.exists());
            assert_eq!(std::fs::read(trash_dir.join("files/note.txt")).unwrap(), b"first");
            assert!(trash_dir.join("info/note.txt.trashinfo").is_file());
            std::fs::write(&f2, b"second").unwrap();
            trash::freedesktop::trash_into_dir(&f2, &trash_dir, b"/note.txt", 1_700_000_000_000, Some(0)).unwrap();
            assert_eq!(std::fs::read(trash_dir.join("files/note.txt.2")).unwrap(), b"second");
            assert!(trash_dir.join("info/note.txt.2.trashinfo").is_file());
            // Pre-existing destination without .trashinfo is never overwritten; symlinks and dangling
            // symlinks move without following their targets.
            let orphan = trash_dir.join("files/collide.txt");
            std::fs::write(&orphan, b"keep-me").unwrap();
            let src_c = base.join("collide.txt");
            std::fs::write(&src_c, b"incoming").unwrap();
            trash::freedesktop::trash_into_dir(&src_c, &trash_dir, b"/collide.txt", 1_700_000_000_000, Some(0)).unwrap();
            assert_eq!(std::fs::read(&orphan).unwrap(), b"keep-me");
            assert_eq!(std::fs::read(trash_dir.join("files/collide.txt.2")).unwrap(), b"incoming");

            let target = base.join("real.txt");
            std::fs::write(&target, b"stay").unwrap();
            let link = base.join("sym.txt");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            trash::freedesktop::trash_into_dir(&link, &trash_dir, b"/sym.txt", 1_700_000_000_000, Some(0)).unwrap();
            assert!(std::fs::symlink_metadata(&link).is_err());
            assert_eq!(std::fs::read(&target).unwrap(), b"stay");
            assert!(std::fs::symlink_metadata(trash_dir.join("files/sym.txt")).unwrap().file_type().is_symlink());

            let dangling = base.join("dangling.txt");
            std::os::unix::fs::symlink(base.join("missing.txt"), &dangling).unwrap();
            trash::freedesktop::trash_into_dir(&dangling, &trash_dir, b"/dangling.txt", 1_700_000_000_000, Some(0)).unwrap();
            assert!(std::fs::symlink_metadata(&dangling).is_err());
            assert!(std::fs::symlink_metadata(trash_dir.join("files/dangling.txt")).unwrap().file_type().is_symlink());

            let dir_src = base.join("folder");
            std::fs::create_dir(&dir_src).unwrap();
            std::fs::write(dir_src.join("in.txt"), b"x").unwrap();
            let dir_trailing = PathBuf::from(format!("{}/", dir_src.display()));
            trash::freedesktop::trash_into_dir(&dir_trailing, &trash_dir, b"/folder/", 1_700_000_000_000, Some(0)).unwrap();
            assert!(trash_dir.join("files/folder/in.txt").is_file());
        }
        #[cfg(not(target_os = "linux"))]
        {
            assert_eq!(
                trash::freedesktop::trash_into_dir(&f1, &trash_dir, b"/note.txt", 1_700_000_000_000, Some(0)).unwrap_err(),
                "atomic non-replacing rename unavailable on this platform",
            );
            assert_eq!(std::fs::read(&f1).unwrap(), b"first");
            assert!(!trash_dir.join("files/note.txt").exists());
            assert!(!trash_dir.join("info/note.txt.trashinfo").exists());
            let dir_src = base.join("folder");
            std::fs::create_dir(&dir_src).unwrap();
            let dir_trailing = PathBuf::from(format!("{}/", dir_src.display()));
            assert!(trash::freedesktop::trash_into_dir(&dir_trailing, &trash_dir, b"/folder/", 1_700_000_000_000, Some(0)).is_err());
            assert!(dir_src.is_dir());
        }

        // Unsafe trash directories (symlink, wrong mode, non-dir, wrong uid) are rejected.
        use std::os::unix::fs::PermissionsExt;
        let f_bad = base.join("victim.txt");
        std::fs::write(&f_bad, b"safe").unwrap();
        let sym_trash = base.join("SymTrash");
        std::os::unix::fs::symlink(&trash_dir, &sym_trash).unwrap();
        assert!(trash::freedesktop::trash_into_dir(&f_bad, &sym_trash, b"/victim.txt", 1_700_000_000_000, Some(0)).is_err());
        let world_trash = base.join("WorldTrash");
        std::fs::create_dir_all(world_trash.join("files")).unwrap();
        std::fs::create_dir_all(world_trash.join("info")).unwrap();
        std::fs::set_permissions(&world_trash, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(trash::freedesktop::trash_into_dir(&f_bad, &world_trash, b"/victim.txt", 1_700_000_000_000, Some(0)).is_err());
        std::fs::set_permissions(&world_trash, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(world_trash.join("files"), std::fs::Permissions::from_mode(0o775)).unwrap();
        assert!(trash::freedesktop::trash_into_dir(&f_bad, &world_trash, b"/victim.txt", 1_700_000_000_000, Some(0)).is_err());
        assert!(f_bad.exists());
        assert!(trash::freedesktop::validate_dir_metadata(false, true, 1000, 1000, 0o700, true).is_ok());
        assert!(trash::freedesktop::validate_dir_metadata(false, true, 1000, 1000, 0o755, true).is_err());
        assert!(trash::freedesktop::validate_dir_metadata(false, true, 1000, 1000, 0o755, false).is_ok());
        assert!(trash::freedesktop::validate_dir_metadata(false, true, 1000, 1000, 0o720, false).is_err());
        assert!(trash::freedesktop::validate_dir_metadata(false, true, 1001, 1000, 0o700, false).is_err());
        assert!(trash::freedesktop::validate_dir_metadata(true, true, 1000, 1000, 0o700, false).is_err());
        assert!(trash::freedesktop::validate_dir_metadata(false, false, 1000, 1000, 0o700, false).is_err());
        std::fs::remove_dir_all(&base).ok();
    }
}

#[test]
fn trash_paths_rejects_roots_and_dot_segments_and_allows_trailing_file_separators() {
    let check = |p: &str| {
        let mut iter = std::iter::once(PathBuf::from(p));
        let mut next = || iter.next();
        make_trash_paths(&mut next, true)
    };
    for bad in [
        "/", "///", ".", "./", ".\\", "..", "../", "..\\", "/.", "/..", "foo/.", "foo/..",
        "C:", "C:\\", "C:/", "C:\\\\\\", "C:///", "C:\\.", "C:\\..", "C:.", "C:..",
        "\\\\", "\\\\server", "\\\\server\\share", "\\\\server\\share\\",
        "\\\\?\\C:\\", "\\\\?\\UNC\\server\\share",
    ] {
        assert_eq!(check(bad), Err(TrashError::Invalid), "expected Invalid for {bad:?}");
    }
    for ok in [
        "/tmp/dir/", "/tmp/dir///", "/tmp/.hidden", "/tmp/..hidden",
        "C:\\Users\\me\\a.txt", "\\\\server\\share\\file.txt", "\\\\?\\C:\\file.txt",
    ] {
        assert_eq!(check(ok), Ok(vec![PathBuf::from(ok)]), "expected Ok for {ok:?}");
    }
    #[cfg(target_os = "windows")]
    {
        assert!(trash::windows::check_operations_aborted(rune_core::com::HResult::S_OK, 0).is_ok());
        assert!(trash::windows::check_operations_aborted(rune_core::com::HResult::S_OK, 1).is_err());
        assert!(trash::windows::check_operations_aborted(rune_core::com::HResult(0x8000_4005_u32 as i32), 0).is_err());
        assert!(trash::windows::check_operations_aborted(rune_core::com::HResult(0x8000_4005_u32 as i32), 1).is_err());
    }
}

#[test]
fn trash_reply_drop_guard_and_duplicate_send_are_exactly_once() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let mut q = rune_el::open_path::TrashQueue::default();
    let wakes = Arc::new(AtomicUsize::new(0));
    q.connect({
        let w = Arc::clone(&wakes);
        Arc::new(move || { w.fetch_add(1, Ordering::AcqRel); })
    });
    let (id1, r1) = q.alloc(Box::new(|_, _, _| {}));
    let r2 = r1.clone();
    drop(r1);
    assert!(!q.has_answers());
    assert_eq!(wakes.load(Ordering::Acquire), 0);
    drop(r2);
    assert!(q.has_answers());
    assert_eq!(wakes.load(Ordering::Acquire), 1);
    let mut got = Vec::new();
    assert!(q.take_answers(|_, res| got.push(res)));
    assert_eq!(got.len(), 1);
    assert!(matches!(got[0], Err(TrashError::Failed(_))));
    assert!(q.complete(id1).is_none());

    let (_, s1) = q.alloc(Box::new(|_, _, _| {}));
    let s2 = s1.clone();
    s1.send(Ok(()));
    s1.send(Err(TrashError::Failed("dup1".into())));
    s2.send(Err(TrashError::Failed("dup2".into())));
    drop((s1, s2));
    assert_eq!(wakes.load(Ordering::Acquire), 2);
    got.clear();
    assert!(q.take_answers(|_, res| got.push(res)));
    assert_eq!(got, [Ok(())]);

    let (id3, h) = q.alloc(Box::new(|_, _, _| {}));
    h.disarm();
    q.push_pending(id3, vec![PathBuf::from("/tmp/x")]);
    drop(h);
    assert!(!q.has_answers());
    assert_eq!(wakes.load(Ordering::Acquire), 2);
    assert_eq!(q.take_requests().len(), 1);
    assert!(q.complete(id3).is_some());
}
