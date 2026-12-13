//! Unit tests for external `rune-<name>` subcommand discovery, validation, and workspace context.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::args::{
    Command, help_text, is_builtin_topic, parse_os_with_dirs, parse_with_dirs,
    render_help_with_dirs, render_list_with_dirs,
};
use crate::{CliError, exit_code_for_error};
use crate::external::{
    BUILTIN_COMMANDS, ExternalArgs, MAX_RECURSION_DEPTH, check_recursion_depth,
    discover_workspace_context, find_in_dirs, is_builtin_command, is_valid_external_name,
    list_in_dirs, pathext_extensions, search_dirs_from,
};
use crate::pins::{RUNE_PIN_FILE, RunePin};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-cli-ext-unit-{tag}-{}-{id}",
            std::process::id()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

fn svec(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

fn make_exec(dir: &Path, name: &str) -> PathBuf {
    #[cfg(windows)]
    {
        let p = dir.join(format!("{name}.exe"));
        fs::write(&p, b"fake").expect("write exe");
        p
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join(name);
        fs::write(&p, b"#!/bin/sh\n").expect("write exec");
        let mut perms = fs::metadata(&p).expect("meta").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&p, perms).expect("chmod");
        p
    }
}

#[test]
fn validates_external_command_names_strictly() {
    for valid in ["ui", "a", "0", "ui-add", "ui_add_2", "MyTool9"] {
        assert!(is_valid_external_name(valid), "expected valid: {valid}");
    }
    for invalid in [
        "",
        "-ui",
        "--list",
        "_ui",
        "../ui",
        "a/b",
        r"a\b",
        "a.b",
        "a:b",
        "a b",
        "ui\n",
        "ui\0",
        "café",
    ] {
        assert!(!is_valid_external_name(invalid), "expected invalid: {invalid:?}");
    }
}

#[test]
fn rejects_empty_path_segments_and_deduplicates_search_dirs() {
    let sep = if cfg!(windows) { ";" } else { ":" };
    let dir_a = PathBuf::from(if cfg!(windows) { r"C:\tools\a" } else { "/tools/a" });
    let dir_b = PathBuf::from(if cfg!(windows) { r"C:\tools\b" } else { "/tools/b" });
    let cargo_home = PathBuf::from(if cfg!(windows) { r"C:\cargo" } else { "/cargo" });
    let home = PathBuf::from(if cfg!(windows) { r"C:\home\dev" } else { "/home/dev" });

    let raw_path = OsString::from(format!(
        "{sep}{}{sep}{sep}{}{sep}{}{sep}",
        dir_a.display(),
        dir_b.display(),
        dir_a.display(),
    ));
    let dirs = search_dirs_from(
        Some(raw_path.as_os_str()),
        Some(cargo_home.as_os_str()),
        Some(&home),
    );
    assert_eq!(
        dirs,
        vec![
            dir_a.clone(),
            dir_b,
            cargo_home.join("bin"),
            home.join(".cargo").join("bin"),
        ]
    );
    assert!(dirs.iter().all(|d| !d.as_os_str().is_empty()));

    // Duplicate CARGO_HOME/bin already present in PATH is not appended twice.
    let dup_path = OsString::from(cargo_home.join("bin"));
    let deduped = search_dirs_from(
        Some(dup_path.as_os_str()),
        Some(cargo_home.as_os_str()),
        None,
    );
    assert_eq!(deduped, vec![cargo_home.join("bin")]);
}

#[test]
fn builtin_shadowing_is_rejected_everywhere() {
    let tmp = TempDir::new("shadow");
    for builtin in BUILTIN_COMMANDS {
        assert!(is_builtin_command(builtin));
        assert!(is_builtin_topic(builtin));
        make_exec(tmp.path(), &format!("rune-{builtin}"));
    }
    assert!(is_builtin_command("DEV"));
    assert!(!is_builtin_command("ui"));
    assert!(!is_builtin_topic("ui"));

    let ui_bin = make_exec(tmp.path(), "rune-ui");
    let dirs = vec![PathBuf::new(), tmp.path().to_path_buf()];

    for builtin in BUILTIN_COMMANDS {
        assert_eq!(find_in_dirs(builtin, &dirs), None, "shadowed {builtin}");
    }
    assert_eq!(find_in_dirs("ui", &dirs), Some(ui_bin.clone()));

    let listed = list_in_dirs(&dirs);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, "ui");
    assert_eq!(listed[0].program, ui_bin);
}

#[test]
fn discovery_respects_dir_order_sorting_and_executability() {
    let first = TempDir::new("first");
    let second = TempDir::new("second");

    let ui_first = make_exec(first.path(), "rune-ui");
    let _ui_second = make_exec(second.path(), "rune-ui");
    let alpha = make_exec(second.path(), "rune-alpha");

    // Directories named `rune-dir` must never match.
    fs::create_dir_all(first.path().join("rune-dir")).expect("mkdir");
    // Invalid name suffix must be skipped.
    make_exec(first.path(), "rune--bad");

    #[cfg(unix)]
    {
        // Non-executable regular file on Unix must be skipped.
        use std::os::unix::fs::PermissionsExt;
        let non_exec = first.path().join("rune-noexec");
        fs::write(&non_exec, b"#!/bin/sh\n").expect("write non-exec");
        let mut perms = fs::metadata(&non_exec).expect("meta").permissions();
        perms.set_mode(0o644);
        fs::set_permissions(&non_exec, perms).expect("chmod 644");
        assert_eq!(find_in_dirs("noexec", &[first.path().to_path_buf()]), None);
    }

    #[cfg(windows)]
    {
        // Non-PATHEXT files like .txt or .pdb must be skipped; .exe wins over .cmd in same dir.
        fs::write(first.path().join("rune-notes.txt"), b"hello").expect("write txt");
        fs::write(first.path().join("rune-ui.cmd"), b"@echo off\r\n").expect("write cmd");
        let cmd_only = first.path().join("rune-battool.cmd");
        fs::write(&cmd_only, b"@echo off\r\n").expect("write battool.cmd");
        assert_eq!(find_in_dirs("notes", &[first.path().to_path_buf()]), None);
        assert_eq!(find_in_dirs("battool", &[first.path().to_path_buf()]), Some(cmd_only));
    }

    let dirs = vec![first.path().to_path_buf(), second.path().to_path_buf()];
    assert_eq!(find_in_dirs("ui", &dirs), Some(ui_first.clone()));
    assert_eq!(find_in_dirs("alpha", &dirs), Some(alpha.clone()));

    let listed = list_in_dirs(&dirs);
    let names: Vec<&str> = listed.iter().map(|c| c.name.as_str()).collect();
    assert!(names.windows(2).all(|w| w[0] < w[1]), "not sorted: {names:?}");
    assert_eq!(
        listed.iter().find(|c| c.name == "ui").map(|c| &c.program),
        Some(&ui_first)
    );
    assert_eq!(
        listed.iter().find(|c| c.name == "alpha").map(|c| &c.program),
        Some(&alpha)
    );
    assert!(!names.contains(&"dir"));
    assert!(!names.contains(&"-bad"));
}

#[test]
fn pathext_always_prioritizes_exe_first() {
    assert_eq!(
        pathext_extensions(None),
        vec![".exe", ".com", ".bat", ".cmd"]
    );
    assert_eq!(
        pathext_extensions(Some(".COM;.BAT;.EXE;.CMD;.PS1;bad;;.")),
        vec![".exe", ".com", ".bat", ".cmd", ".ps1"]
    );
}

#[test]
fn recursion_depth_caps_cleanly_at_limit() {
    assert_eq!(check_recursion_depth("ui", None).unwrap(), 1);
    assert_eq!(check_recursion_depth("ui", Some(OsStr::new(""))).unwrap(), 1);
    assert_eq!(check_recursion_depth("ui", Some(OsStr::new("0"))).unwrap(), 1);
    assert_eq!(
        check_recursion_depth("ui", Some(OsStr::new("15"))).unwrap(),
        MAX_RECURSION_DEPTH
    );
    let err = check_recursion_depth("ui", Some(OsStr::new("16"))).unwrap_err();
    assert!(err.message.contains("recursion limit"));
    assert!(check_recursion_depth("ui", Some(OsStr::new("999999999999999999999"))).is_err());
}

#[test]
fn parse_with_dirs_and_help_rendering() {
    let tmp = TempDir::new("parse");
    let ui_bin = make_exec(tmp.path(), "rune-ui");
    let dirs = vec![tmp.path().to_path_buf()];

    let parsed = parse_with_dirs(
        &svec(&["rune", "ui", "add", "dialog", "--dry-run"]),
        &dirs,
    )
    .unwrap();
    assert_eq!(
        parsed,
        Command::External(ExternalArgs {
            name: "ui".to_string(),
            program: ui_bin.clone(),
            args: ["add", "dialog", "--dry-run"]
                .into_iter()
                .map(OsString::from)
                .collect(),
        })
    );

    assert_eq!(parse_with_dirs(&svec(&["rune", "--list"]), &dirs).unwrap(), Command::List);

    let err = parse_with_dirs(&svec(&["rune", "missing"]), &dirs).unwrap_err();
    assert_eq!(err.exit_code, 2);
    assert_eq!(
        err.message,
        "unknown command 'missing'. Run `rune --help` to see available commands."
    );

    assert!(help_text(None).contains("--list"));
    let root_with_ext = render_help_with_dirs(None, &dirs);
    assert!(root_with_ext.contains("External commands:"));
    assert!(root_with_ext.contains("ui"));
    assert!(root_with_ext.contains(&ui_bin.display().to_string()));

    let root_without_ext = render_help_with_dirs(None, &[]);
    assert!(!root_without_ext.contains("External commands:"));

    let list_text = render_list_with_dirs(&dirs);
    assert!(list_text.contains("new"));
    assert!(list_text.contains("version"));
    assert!(list_text.contains("ui"));
    assert!(list_text.contains(&format!("(external: {})", ui_bin.display())));
}

#[test]
fn discovers_offline_pinned_rev_from_pin_file_or_cargo_toml() {
    let rev_a = "0123456789abcdef0123456789abcdef01234567";
    let rev_b = "fedcba9876543210fedcba9876543210fedcba98";

    // 1. Outside any Cargo workspace -> None.
    let empty = TempDir::new("empty");
    assert_eq!(discover_workspace_context(empty.path()), None);

    // 2. Non-Rune Cargo project -> None.
    let non_rune = TempDir::new("non-rune");
    fs::write(
        non_rune.path().join("Cargo.toml"),
        "[package]\nname = \"other\"\nversion = \"0.1.0\"\n[dependencies]\nserde = \"1\"\n",
    )
    .expect("write non-rune");
    assert_eq!(discover_workspace_context(non_rune.path()), None);

    // 3. `.rune-pin.json` takes precedence offline.
    let pinned = TempDir::new("pin-file");
    let nested = pinned.path().join("src");
    fs::create_dir_all(&nested).expect("mkdir src");
    fs::write(
        pinned.path().join("Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("write Cargo.toml");
    fs::write(
        pinned.path().join(RUNE_PIN_FILE),
        RunePin::new(rev_a, &["wgpu-hal".to_string()]).render(),
    )
    .expect("write pin");
    let ctx = discover_workspace_context(&nested).expect("pin-file context");
    assert_eq!(ctx.pinned_rev.as_deref(), Some(rev_a));

    // 4. Unambiguous upstream Rune rev in Cargo.toml without `.rune-pin.json`.
    let from_toml = TempDir::new("from-toml");
    fs::write(
        from_toml.path().join("Cargo.toml"),
        format!(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\
             [dependencies]\nrune = {{ git = \"https://github.com/anomalyco/rune\", rev = \"{rev_a}\" }}\n\
             [patch.crates-io]\nwgpu-hal = {{ git = \"https://github.com/anomalyco/rune\", rev = \"{rev_a}\" }}\n"
        ),
    )
    .expect("write Cargo.toml");
    let ctx = discover_workspace_context(from_toml.path()).expect("toml context");
    assert_eq!(ctx.pinned_rev.as_deref(), Some(rev_a));

    // 5. Conflicting upstream Rune revs -> pinned_rev omitted (None), never errors.
    let conflict = TempDir::new("conflict");
    fs::write(
        conflict.path().join("Cargo.toml"),
        format!(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\
             [dependencies]\nrune = {{ git = \"https://github.com/anomalyco/rune\", rev = \"{rev_a}\" }}\n\
             [patch.crates-io]\nwgpu-hal = {{ git = \"https://github.com/anomalyco/rune\", rev = \"{rev_b}\" }}\n"
        ),
    )
    .expect("write Cargo.toml");
    let ctx = discover_workspace_context(conflict.path()).expect("conflict workspace");
    assert_eq!(ctx.pinned_rev, None);

    // 6. Malformed `.rune-pin.json` -> silently omitted (None).
    let broken = TempDir::new("broken-pin");
    fs::write(
        broken.path().join("Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("write Cargo.toml");
    fs::write(broken.path().join(RUNE_PIN_FILE), "{ not json").expect("write broken");
    assert_eq!(discover_workspace_context(broken.path()), None);
}

#[test]
fn exit_code_for_error_preserves_full_i32_codes() {
    assert_eq!(exit_code_for_error(&CliError::with_code("", 3010)), 3010);
    assert_eq!(exit_code_for_error(&CliError::with_code("", 42)), 42);
    assert_eq!(exit_code_for_error(&CliError::with_code("", -1)), -1);
    assert_eq!(exit_code_for_error(&CliError::with_code("", 0)), 1);
}

#[test]
fn parse_os_preserves_non_unicode_external_args_and_rejects_builtin_non_unicode() {
    let tmp = TempDir::new("non-utf8");
    let ui_bin = make_exec(tmp.path(), "rune-ui");
    let dirs = vec![tmp.path().to_path_buf()];

    #[cfg(unix)]
    let non_utf8 = {
        use std::os::unix::ffi::OsStringExt;
        OsString::from_vec(vec![b'f', b'o', b'o', 0xff, b'b', b'a', b'r'])
    };
    #[cfg(windows)]
    let non_utf8 = {
        use std::os::windows::ffi::OsStringExt;
        OsString::from_wide(&[b'f' as u16, 0xD800, b'b' as u16])
    };

    let parsed = parse_os_with_dirs(
        &[
            OsString::from("rune"),
            OsString::from("ui"),
            OsString::from("--raw"),
            non_utf8.clone(),
        ],
        &dirs,
    )
    .unwrap();
    assert_eq!(
        parsed,
        Command::External(ExternalArgs {
            name: "ui".to_string(),
            program: ui_bin,
            args: vec![OsString::from("--raw"), non_utf8.clone()],
        })
    );

    let builtin_err = parse_os_with_dirs(
        &[OsString::from("rune"), OsString::from("dev"), non_utf8.clone()],
        &dirs,
    )
    .unwrap_err();
    assert_eq!(builtin_err.exit_code, 2);
    assert!(builtin_err.message.contains("non-UTF-8"));

    let unknown_err = parse_os_with_dirs(&[OsString::from("rune"), non_utf8], &dirs).unwrap_err();
    assert_eq!(unknown_err.exit_code, 2);
    assert!(unknown_err.message.contains("unknown command"));
}
