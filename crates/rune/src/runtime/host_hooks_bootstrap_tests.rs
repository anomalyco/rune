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
