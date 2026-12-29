//! Source-invariant guards keeping pre-main constructor sections valid across all Windows PE/COFF
//! toolchains (`windows-msvc`, `windows-gnu`, and `windows-gnullvm`).
//!
//! MinGW-w64's CRT runs `.CRT$XCU` initializers (via `_initterm(__xc_a, __xc_z)`), not ELF
//! `.init_array`. Placing non-MSVC Windows constructors in `.init_array` compiles and links cleanly
//! while silently skipping registration before `main`.

/// Returns the whitespace-stripped attribute block immediately preceding each
/// `#[unsafe(link_section = "<section>")]` attribute in `src` (excluding `//` comment lines).
fn link_section_attrs(src: &str, section: &str) -> Vec<String> {
    let needle = format!("#[unsafe(link_section = \"{section}\")]");
    let lines: Vec<&str> = src.lines().collect();
    let mut blocks = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        if line.trim() != needle {
            continue;
        }
        let mut start = idx;
        while start > 0 {
            let prev = lines[start - 1].trim();
            if prev.starts_with("//") {
                start -= 1;
                continue;
            }
            if prev.is_empty() || prev.ends_with(';') || prev.ends_with('}') {
                break;
            }
            start -= 1;
        }
        let mut compact = String::new();
        for attr_line in &lines[start..=idx] {
            let trimmed = attr_line.trim();
            if trimmed.starts_with("//") {
                continue;
            }
            compact.extend(trimmed.chars().filter(|ch| !ch.is_whitespace()));
        }
        blocks.push(compact);
    }
    blocks
}

#[test]
fn windows_host_hooks_bootstrap_uses_crt_xcu_not_init_array() {
    const SRC: &str = include_str!("host_hooks_bootstrap.rs");

    let crt = link_section_attrs(SRC, ".CRT$XCU");
    assert_eq!(crt.len(), 1, "expected exactly one `.CRT$XCU` bootstrap constructor");
    assert!(
        crt[0].contains("#[cfg(target_os=\"windows\")]"),
        "`.CRT$XCU` constructor must cover all Windows targets (including windows-gnu): {}",
        crt[0],
    );
    assert!(
        !crt[0].contains("target_env"),
        "`.CRT$XCU` constructor must not be gated on `target_env`: {}",
        crt[0],
    );
    assert!(crt[0].contains("#[used]"), "`.CRT$XCU` constructor must carry `#[used]`");

    let init = link_section_attrs(SRC, ".init_array");
    assert_eq!(init.len(), 1, "expected exactly one `.init_array` bootstrap constructor");
    assert!(
        !init[0].contains("windows"),
        "`.init_array` constructor must exclude Windows (MinGW runs `.CRT$XCU`, not `.init_array`): {}",
        init[0],
    );
    assert!(
        init[0].contains("target_os=\"linux\"") && init[0].contains("target_os=\"android\""),
        "`.init_array` constructor must keep Linux and Android: {}",
        init[0],
    );
    assert!(init[0].contains("#[used]"), "`.init_array` constructor must carry `#[used]`");

    let macho = link_section_attrs(SRC, "__DATA,__mod_init_func");
    assert_eq!(macho.len(), 1, "expected exactly one Mach-O `__mod_init_func` bootstrap constructor");
    assert!(
        macho[0].contains("target_os=\"macos\"") && macho[0].contains("target_os=\"ios\""),
        "`__DATA,__mod_init_func` constructor must keep macOS and iOS: {}",
        macho[0],
    );
    assert!(
        !macho[0].contains("windows"),
        "`__DATA,__mod_init_func` constructor must exclude Windows: {}",
        macho[0],
    );
    assert!(macho[0].contains("#[used]"), "Mach-O constructor must carry `#[used]`");
}

#[test]
fn workspace_pre_main_ctors_keep_windows_on_crt_xcu() {
    const SOURCES: &[(&str, &str)] = &[
        (
            "crates/rune-shell/src/open_url/instance.rs",
            include_str!("../../../rune-shell/src/open_url/instance.rs"),
        ),
        (
            "crates/rune-shell/src/system_material/windows.rs",
            include_str!("../../../rune-shell/src/system_material/windows.rs"),
        ),
        (
            "crates/rune-host/src/platform/process_age.rs",
            include_str!("../../../rune-host/src/platform/process_age.rs"),
        ),
        (
            "crates/rune-devtools/src/tooling/perf_warn/launch.rs",
            include_str!("../../../rune-devtools/src/tooling/perf_warn/launch.rs"),
        ),
    ];

    for &(label, src) in SOURCES {
        for attrs in link_section_attrs(src, ".init_array") {
            assert!(
                !attrs.contains("windows"),
                "{label}: `.init_array` constructor must exclude Windows: {attrs}",
            );
        }
        for attrs in link_section_attrs(src, ".CRT$XCU") {
            assert!(
                attrs.contains("target_os=\"windows\""),
                "{label}: `.CRT$XCU` constructor must target Windows: {attrs}",
            );
            assert!(
                !attrs.contains("target_env"),
                "{label}: `.CRT$XCU` constructor must not gate on `target_env`: {attrs}",
            );
            assert!(
                attrs.contains("#[used]"),
                "{label}: `.CRT$XCU` constructor must carry `#[used]`: {attrs}",
            );
        }
    }

    const WIN32_EVENT_LOOP: &str = include_str!("../../../rune-window/src/win32/event_loop.rs");
    let win32_crt = link_section_attrs(WIN32_EVENT_LOOP, ".CRT$XCU");
    assert_eq!(win32_crt.len(), 1, "expected one `.CRT$XCU` ctor in win32/event_loop.rs");
    assert!(
        !win32_crt[0].contains("target_env"),
        "win32/event_loop.rs `.CRT$XCU` constructor must not gate on `target_env`: {}",
        win32_crt[0],
    );
    assert!(
        win32_crt[0].contains("#[used]"),
        "win32/event_loop.rs `.CRT$XCU` constructor must carry `#[used]`",
    );
}

/// Returns the whitespace-stripped `#[...]` attribute lines immediately preceding the statement or
/// field at line `idx` in `lines` (ignoring `//` comment lines).
fn preceding_attrs_compact(lines: &[&str], idx: usize) -> String {
    let mut start = idx;
    let mut bracket_depth: i32 = 0;
    while start > 0 {
        let prev = lines[start - 1].trim();
        if prev.starts_with("//") {
            start -= 1;
            continue;
        }
        if bracket_depth == 0 && !prev.ends_with(']') {
            break;
        }
        for ch in prev.chars().rev() {
            match ch {
                ']' => bracket_depth += 1,
                '[' => bracket_depth -= 1,
                _ => {}
            }
        }
        start -= 1;
    }
    lines[start..idx]
        .iter()
        .map(|l| l.trim())
        .filter(|l| !l.starts_with("//"))
        .flat_map(|l| l.chars().filter(|ch| !ch.is_whitespace()))
        .collect()
}

fn line_index(lines: &[&str], needle: &str) -> usize {
    lines
        .iter()
        .position(|line| line.contains(needle))
        .unwrap_or_else(|| panic!("expected `{needle}` in source"))
}

#[test]
fn lean_wasm_gates_native_menu_session_lock_and_headless_hooks() {
    const BOOT: &str = include_str!("host_hooks_bootstrap.rs");
    const SESSION_LOCK: &str = include_str!("../../../rune-shell/src/session_lock.rs");
    const CLIPBOARD: &str = include_str!("../../../rune-shell/src/clipboard.rs");
    let boot_lines: Vec<&str> = BOOT.lines().collect();

    for needle in [
        "register_clipboard: crate::clipboard::register_clipboard,",
        "url_scheme_dispatch_headless: crate::open_url::scheme::dispatch_headless,",
    ] {
        let attrs = preceding_attrs_compact(&boot_lines, line_index(&boot_lines, needle));
        assert!(
            attrs.contains("not(target_arch=\"wasm32\")") && attrs.contains("feature=\"headless\""),
            "`{needle}` must stay gated off lean wasm32: {attrs}",
        );
    }

    for (needle, back) in [
        ("native_menu::ensure_dispatch_hooks", 0usize),
        ("session_lock::ensure_app_shell_hooks", 0usize),
        ("native_menu::register_native_menu", 1usize),
    ] {
        let idx = line_index(&boot_lines, needle) - back;
        let attrs = preceding_attrs_compact(&boot_lines, idx);
        assert!(
            attrs.contains("not(target_arch=\"wasm32\")")
                && attrs.contains("feature=\"headless\"")
                && attrs.contains("feature=\"desktop-shell\""),
            "`{needle}` must stay gated off lean wasm32: {attrs}",
        );
    }

    let lean_idx = line_index(&boot_lines, "session_lock::ensure_lean_web_app_shell_hooks") - 1;
    let lean_attrs = preceding_attrs_compact(&boot_lines, lean_idx);
    assert!(
        lean_attrs.contains("target_arch=\"wasm32\"")
            && lean_attrs.contains("not(any(feature=\"headless\",feature=\"desktop-shell\",test))"),
        "lean wasm32 must register `ensure_lean_web_app_shell_hooks`: {lean_attrs}",
    );

    assert!(
        !BOOT.contains("url_scheme_dispatch_headless: |_, _| {},"),
        "lean wasm32 `url_scheme_dispatch_headless` must not silently drop requests without replying",
    );
    assert!(
        BOOT.contains("crate::open_url::scheme::dispatch_unsupported(request)"),
        "lean wasm32 `url_scheme_dispatch_headless` must reply via `dispatch_unsupported`",
    );

    let (_, lean_mod) = SESSION_LOCK
        .split_once("mod lean_web {")
        .expect("expected `mod lean_web` in session_lock.rs");
    let lean_code: String = lean_mod
        .lines()
        .filter(|l| !l.trim().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !lean_code.contains("crate::native_menu") && !lean_code.contains("crate::shortcuts"),
        "`lean_web` app-shell bootstrap must not reference `crate::native_menu` or `crate::shortcuts`",
    );
    assert!(
        lean_code.contains("shortcut_pending: lean_shortcuts::pending,")
            && lean_code.contains("shortcut_errors: lean_shortcuts::errors,")
            && lean_code.contains("shortcut_attach: lean_shortcuts::attach,"),
        "`lean_web` must delegate startup shortcut tracking to `lean_shortcuts`",
    );

    const API_CLIPBOARD: &str =
        include_str!("../../../rune-runtime/src/runtime/api/clipboard.rs");
    const CARET: &str = include_str!("../../../rune-runtime/src/runtime/selection/caret.rs");
    const STUB_RT: &str =
        include_str!("../../../rune-runtime/src/runtime/selection/stub/runtime.rs");
    let (_, flush_body) = CLIPBOARD
        .split_once("pub fn flush_memory(")
        .expect("expected `flush_memory` in clipboard.rs");
    let flush_head = flush_body.split('}').next().unwrap_or("");
    assert!(
        flush_head.contains("crate::runtime::api::clipboard::memory::flush(rt)")
            && !flush_head.contains("clipboard_hooks("),
        "`clipboard::flush_memory` must delegate to `api::clipboard::memory::flush` without rooting native clipboard hooks: {flush_head}",
    );
    let (_, mem_flush_body) = API_CLIPBOARD
        .split_once("pub fn flush(rt: &mut RuntimeCore)")
        .expect("expected `memory::flush` in api/clipboard.rs");
    let mem_flush_head = mem_flush_body.split("pub fn paste_purpose(").next().unwrap_or("");
    assert!(
        mem_flush_head.contains("FLUSH_HOOK.get()"),
        "`api::clipboard::memory::flush` must read `FLUSH_HOOK.get()` directly",
    );
    for (name, src) in [("caret.rs", CARET), ("stub/runtime.rs", STUB_RT)] {
        let (_, use_clip) = src
            .split_once("pub fn use_clipboard(")
            .unwrap_or_else(|| panic!("expected `use_clipboard` in {name}"));
        let use_clip_body = use_clip.split('}').next().unwrap_or("");
        assert!(
            use_clip_body.contains("crate::runtime::api::clipboard::memory::register();"),
            "`RuntimeCore::use_clipboard` in {name} must register the memory-clipboard flush hook",
        );
    }
}

#[test]
fn lean_wasm_gates_native_a11y_hooks_while_keeping_a11y_tree_and_web_mirror_hooks() {
    const SRC: &str = include_str!("../../../rune-runtime-a11y/src/lib.rs");
    let src_lines: Vec<&str> = SRC.lines().collect();
    let mod_attrs = preceding_attrs_compact(&src_lines, line_index(&src_lines, "mod a11y_bootstrap {"));
    assert!(
        mod_attrs.contains("any(feature=\"a11y-tree\",test)"),
        "`mod a11y_bootstrap` must be enabled whenever `a11y-tree` (or `test`) is enabled: {mod_attrs}",
    );

    let (_, boot) = SRC
        .split_once("mod a11y_bootstrap {")
        .expect("expected `mod a11y_bootstrap` in rune-runtime-a11y/src/lib.rs");
    let (edit_body, after_edit) = boot
        .split_once("fn install_grid_a11y_hooks()")
        .expect("expected `install_grid_a11y_hooks`");
    let (edit_base, edit_tail) = edit_body
        .split_once("..DEFAULT_EDIT_A11Y")
        .expect("expected `..DEFAULT_EDIT_A11Y` update");
    let (_, a11y_body) = after_edit
        .split_once("let mut hooks = A11yHooks {")
        .expect("expected `A11yHooks` initializer");
    let (base_literal, gated_tail) = a11y_body
        .split_once("..DEFAULT_A11Y")
        .expect("expected `..DEFAULT_A11Y` update");

    for kept_edit in [
        "a11y_edit_set_value:",
        "a11y_edit_replace:",
        "a11y_edit_select:",
        "a11y_field_select_bytes:",
        "a11y_input_props:",
        "a11y_long_field_build_lines_box:",
    ] {
        assert!(
            edit_base.contains(kept_edit),
            "`install_edit_a11y_hooks` must keep `{kept_edit}` active whenever `a11y-tree` is enabled",
        );
    }
    for gated_edit in [
        "hooks.a11y_hash_input_node_print",
        "hooks.a11y_hash_input_text",
        "hooks.a11y_long_field_lines_box_print",
        "hooks.a11y_hash_input_line_cache",
        "hooks.a11y_focused_input_hash",
        "hooks.a11y_input_focus_hash",
    ] {
        assert!(
            !edit_base.contains(gated_edit) && edit_tail.contains(gated_edit),
            "incremental-sync hook `{gated_edit}` must remain gated off lean wasm32",
        );
    }

    let boot_lines: Vec<&str> = boot.lines().collect();
    let grid_attrs = preceding_attrs_compact(&boot_lines, line_index(&boot_lines, "fn install_grid_a11y_hooks()"));
    assert!(
        !grid_attrs.contains("not(target_arch=\"wasm32\")"),
        "`install_grid_a11y_hooks` must remain active whenever `a11y-tree` is enabled: {grid_attrs}",
    );

    for kept in [
        "accessibility_tree:",
        "accessibility_json:",
        "audit:",
        "audit_redacted:",
        "action:",
        "action_fenced:",
        "set_scroll_offset_fenced:",
        "accessibility_action:",
        "verify_queued_fence:",
        "action_ancestor:",
        "queue_delegate:",
        "run_action:",
        "role:",
        "role_description:",
        "active_descendant:",
        "related_target:",
        "portal_owned:",
        "modal_mask:",
        "in_tree_visible:",
        "keyed:",
        "words:",
        "help_name:",
        "help_description:",
        "virtual_set_pos:",
        "caret_active_descendant:",
        "with_accessible_name_lookup:",
        "inline_link_accessible_name:",
    ] {
        assert!(
            base_literal.contains(kept),
            "`a11y-tree` / web DOM mirror hook `{kept}` must remain active whenever `a11y-tree` is enabled",
        );
    }

    let base_lines: Vec<&str> = base_literal.lines().collect();
    let json_idx = line_index(&base_lines, "accessibility_json: crate::a11y::tree::accessibility_json,");
    let json_attrs = preceding_attrs_compact(&base_lines, json_idx);
    assert!(
        json_attrs.contains("feature=\"json\"") && !json_attrs.contains("target_arch=\"wasm32\""),
        "`accessibility_json` must be gated on `feature = \"json\"` alongside `a11y-tree` (not `target_arch = \"wasm32\"`): {json_attrs}",
    );

    for gated in [
        "hooks.activate =",
        "hooks.sync_in_place =",
        "hooks.update_with_revision =",
        "hooks.prepare_batch =",
        "hooks.paced_bounds_mode =",
        "hooks.text_lines =",
        "hooks.text_piece_lines =",
        "hooks.text_geometry_lines =",
        "hooks.resolve_target_node_id =",
        "hooks.covered_step =",
    ] {
        assert!(
            gated_tail.contains(gated),
            "native-only OS-adapter/sync hook `{gated}` must stay in the gated tail",
        );
    }
    let tail_lines: Vec<&str> = gated_tail.lines().collect();
    let first_native_idx = line_index(&tail_lines, "hooks.activate = crate::a11y::tree::activate;");
    let native_attrs = preceding_attrs_compact(&tail_lines, first_native_idx - 1);
    assert!(
        native_attrs.contains("not(all(target_arch=\"wasm32\",target_os=\"unknown\"))")
            && native_attrs.contains("feature=\"test-helpers\"")
            && !native_attrs.contains("feature=\"accessibility\"")
            && !native_attrs.contains("feature=\"headless\"")
            && !native_attrs.contains("feature=\"devtools\"")
            && !native_attrs.contains("feature=\"tooling\""),
        "native-only OS-adapter/sync hooks must stay gated off browser wasm32: {native_attrs}",
    );
}

#[test]
fn a11y_tree_snapshots_json_audits_and_actions_work() {
    use rune_a11y::Action as Ak;

    use crate::{A11yAuditRule, Cx, Env, Runtime, col, el};

    let mut rt = Runtime::new(
        0usize,
        |_: &usize, _: &mut Cx<usize>| {
            col()
                .size(200.0, 100.0)
                .child(
                    el().key("save")
                        .role("button")
                        .label("Save")
                        .size(80.0, 32.0)
                        .on_press(|count: &mut usize| *count += 1),
                )
                .child(
                    el().key("unnamed")
                        .role("button")
                        .size(80.0, 32.0)
                        .focusable(true)
                        .on_press(|_: &mut usize| {}),
                )
        },
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let tree = rt.accessibility_tree();
    let (_, save_node) = tree
        .nodes
        .iter()
        .find(|(_, node)| node.author_id() == Some("save"))
        .expect("`accessibility_tree` must include keyed `save` button");
    assert!(save_node.supports_action(Ak::Click));
    assert!(
        rt.accessibility_json().to_string().contains("Save"),
        "`accessibility_json` must serialize the `save` button label",
    );
    let issues = rt.a11y_audit();
    assert!(
        issues
            .iter()
            .any(|issue| issue.key.as_deref() == Some("unnamed")
                && issue.rule == A11yAuditRule::UnnamedControl),
        "`a11y_audit` must report the unnamed button: {issues:?}",
    );

    assert!(rt.accessibility_action("save", Ak::Click, None));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state, 1);
}

#[test]
fn url_scheme_dispatch_unsupported_resolves_all_request_variants() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll, Wake, Waker};

    use rune_el::open_url::scheme::{Reply, Request, Slot, poll_slot};

    use crate::open_url::scheme::{UrlSchemeError, UrlSchemeStatus, dispatch_unsupported};

    struct CountWaker(AtomicUsize);
    impl Wake for CountWaker {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn run_case<T: std::fmt::Debug>(
        build: impl FnOnce(Reply<T>) -> Request,
    ) -> Result<T, UrlSchemeError> {
        let slot = Arc::new(Mutex::new(Slot::<T>::default()));
        let wakes = Arc::new(CountWaker(AtomicUsize::new(0)));
        let waker = Waker::from(Arc::clone(&wakes));
        let mut cx = Context::from_waker(&waker);
        assert!(matches!(poll_slot(&slot, &mut cx), Poll::Pending));
        dispatch_unsupported(build(Reply(Arc::clone(&slot))));
        assert_eq!(wakes.0.load(Ordering::Relaxed), 1, "dispatch must wake pending future");
        match poll_slot(&slot, &mut cx) {
            Poll::Ready(result) => result,
            Poll::Pending => panic!("URL scheme future stayed pending after dispatch_unsupported"),
        }
    }

    assert!(matches!(
        run_case(|reply| Request::Register { scheme: "myapp".into(), reply }),
        Err(UrlSchemeError::Unsupported(_)),
    ));
    let status: UrlSchemeStatus = run_case(|reply| Request::Status {
        scheme: "myapp".into(),
        reply,
    })
    .expect("status resolves cleanly");
    assert!(status.handler.is_none());
    assert!(!status.can_claim);
    assert!(matches!(
        run_case(|reply| Request::Claim { scheme: "myapp".into(), reply }),
        Err(UrlSchemeError::Unsupported(_)),
    ));
    assert!(matches!(
        run_case(|reply| Request::Restore {
            scheme: "myapp".into(),
            previous: None,
            reply,
        }),
        Err(UrlSchemeError::Unsupported(_)),
    ));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
#[ignore = "invoked in a fresh child process by memory_clipboard_from_rune_transfer_flushes_without_clipboard_hook"]
fn memory_clipboard_from_rune_transfer_flushes_without_clipboard_hook_child() {
    use crate::clipboard::{ClipboardContent, ClipboardWrite};
    use crate::{Cx, Env, Runtime, el};

    assert!(crate::clipboard::CLIPBOARD_HOOK.get().is_none());
    let board = rune_transfer::clipboard::memory();
    assert!(crate::clipboard::CLIPBOARD_HOOK.get().is_none());

    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| el().size(64.0, 32.0),
        (64.0, 32.0),
        Env::new(true, 1.0),
    );
    rt.use_clipboard(&board);
    assert!(
        crate::clipboard::CLIPBOARD_HOOK.get().is_none(),
        "`Runtime::use_clipboard` must not register native `CLIPBOARD_HOOK`",
    );

    rt.update(|_, tx| tx.copy("direct-transfer-memory"));
    rt.frame(0.0);
    assert_eq!(
        board.text().as_deref().map(String::as_str),
        Some("direct-transfer-memory"),
    );
    assert!(
        crate::clipboard::CLIPBOARD_HOOK.get().is_none(),
        "flushing a `rune_transfer::clipboard::memory()` board must not register `CLIPBOARD_HOOK`",
    );

    rt.core_mut().copy_request = Some(ClipboardWrite::new(ClipboardContent::new("second-write")));
    crate::clipboard::flush_memory(rt.core_mut());
    assert_eq!(
        board.text().as_deref().map(String::as_str),
        Some("second-write"),
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn memory_clipboard_from_rune_transfer_flushes_without_clipboard_hook() {
    let exe = std::env::current_exe().expect("test binary path");
    let out = std::process::Command::new(exe)
        .args([
            "--exact",
            "runtime::host_hooks_bootstrap::tests::memory_clipboard_from_rune_transfer_flushes_without_clipboard_hook_child",
            "--ignored",
            "--nocapture",
        ])
        .output()
        .expect("spawn isolated memory clipboard probe");
    assert!(
        out.status.success(),
        "isolated memory clipboard flush check failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}
