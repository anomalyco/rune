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

    let (_, flush_body) = CLIPBOARD
        .split_once("pub fn flush_memory(")
        .expect("expected `flush_memory` in clipboard.rs");
    let flush_head = flush_body.split("pub fn flush_memory_impl(").next().unwrap_or("");
    assert!(
        flush_head.contains("target_arch = \"wasm32\"")
            && flush_head.contains("CLIPBOARD_HOOK.get()"),
        "`clipboard::flush_memory` must read `CLIPBOARD_HOOK.get()` directly on wasm32",
    );
}

#[test]
fn lean_wasm_gates_native_a11y_hooks_while_keeping_web_mirror_hooks() {
    const SRC: &str = include_str!("../../../rune-runtime-a11y/src/lib.rs");

    let (_, boot) = SRC
        .split_once("mod a11y_bootstrap {")
        .expect("expected `mod a11y_bootstrap` in rune-runtime-a11y/src/lib.rs");
    let (edit_body, after_edit) = boot
        .split_once("fn install_grid_a11y_hooks()")
        .expect("expected `install_grid_a11y_hooks`");
    let (_, a11y_body) = after_edit
        .split_once("let mut hooks = A11yHooks {")
        .expect("expected `A11yHooks` initializer");
    let (base_literal, gated_tail) = a11y_body
        .split_once("..DEFAULT_A11Y")
        .expect("expected `..DEFAULT_A11Y` update");

    assert!(
        edit_body.contains("a11y_edit_set_value: crate::a11y::actions::edit_set_value")
            && edit_body.contains("..DEFAULT_EDIT_A11Y")
            && edit_body.contains("hooks.a11y_long_field_build_lines_box"),
        "`install_edit_a11y_hooks` must keep only `a11y_edit_set_value` in the base literal",
    );

    let boot_lines: Vec<&str> = boot.lines().collect();
    let grid_attrs = preceding_attrs_compact(&boot_lines, line_index(&boot_lines, "fn install_grid_a11y_hooks()"));
    assert!(
        grid_attrs.contains("not(target_arch=\"wasm32\")"),
        "`install_grid_a11y_hooks` must be gated off lean wasm32: {grid_attrs}",
    );

    for kept in [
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
        "help_description:",
        "virtual_set_pos:",
        "caret_active_descendant:",
        "with_accessible_name_lookup:",
        "inline_link_accessible_name:",
    ] {
        assert!(
            base_literal.contains(kept),
            "web DOM mirror hook `{kept}` must remain in lean wasm32 `A11yHooks`",
        );
    }

    for gated in [
        "activate:",
        "sync_in_place:",
        "update_with_revision:",
        "accessibility_tree:",
        "accessibility_json:",
        "audit:",
        "accessibility_action:",
        "text_lines:",
        "text_piece_lines:",
        "text_geometry_lines:",
        "covered_step:",
    ] {
        assert!(
            !base_literal.contains(gated),
            "native-only hook `{gated}` must not be populated unconditionally in lean wasm32 `A11yHooks`",
        );
    }

    let tail_lines: Vec<&str> = gated_tail.lines().collect();
    let json_idx = line_index(&tail_lines, "hooks.accessibility_json = crate::a11y::tree::accessibility_json;");
    let json_attrs = preceding_attrs_compact(&tail_lines, json_idx - 1);
    assert!(
        json_attrs.contains("feature=\"json\"") && !json_attrs.contains("target_arch=\"wasm32\""),
        "`accessibility_json` must be gated on `feature = \"json\"` rather than `target_arch = \"wasm32\"`: {json_attrs}",
    );
}
