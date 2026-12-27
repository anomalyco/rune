//! Cross-OS `v1 <-> v2` compatibility bridge tests (`R-02`, `R-03`, `R-04`, `R-10`, `R-17`):
//! - Frozen `v1` `--apply-update` CLI argv vectors for Windows, macOS, and Linux (+ unknown flag skipping).
//! - `desktop-thin` `link_staged` simulator verifying companion `.dll` resolution before `--`.
//! - Dual delta magic `OCPTCH01` (`ocpatch-v1`) & `RNPATCH1` (`rnpatch-v1`) compatibility.
//! - `beta` build-channel vs `dev` feed-channel split + `rune-update-probe` self-stamping check.

#![cfg(feature = "in-app")]
#![forbid(unsafe_code)]

mod support;

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use rune_update::apply::{
    LinuxApplyArgs, MacosApplyArgs, WindowsApplyArgs, build_linux_apply_argv,
    build_macos_apply_argv, build_windows_apply_argv, parse_linux_apply_argv,
    parse_macos_apply_argv, parse_windows_apply_argv,
};
use rune_update::model::BuildChannel;
use rune_update::schedule::{READY_REFRESH_DEV, READY_REFRESH_RELEASE, ready_refresh_interval};

#[test]
fn frozen_v1_windows_apply_argv_roundtrip_and_unknown_skip() {
    let args = WindowsApplyArgs {
        wait: 4242,
        root: PathBuf::from("C:\\Users\\demo\\AppData\\Local\\OpenCode"),
        staged: PathBuf::from("C:\\Users\\demo\\AppData\\Local\\OpenCode\\updates\\ready-1"),
        exe: "opencode-desktop.exe".to_owned(),
        version: "1.2.3-beta.4".to_owned(),
        sha256: "a".repeat(64),
        updates: PathBuf::from("C:\\Users\\demo\\AppData\\Local\\OpenCode\\updates"),
        cwd: PathBuf::from("C:\\Users\\demo"),
        relaunch: true,
        rest: vec![OsString::from("--profile"), OsString::from("work")],
    };

    // Verbatim frozen v1 Windows CLI argv vector (features/updater/src/windows.rs:477-498).
    let sha = "a".repeat(64);
    let frozen_v1: Vec<OsString> = [
        "--apply-update",
        "--wait",
        "4242",
        "--root",
        "C:\\Users\\demo\\AppData\\Local\\OpenCode",
        "--staged",
        "C:\\Users\\demo\\AppData\\Local\\OpenCode\\updates\\ready-1",
        "--exe",
        "opencode-desktop.exe",
        "--version",
        "1.2.3-beta.4",
        "--sha256",
        sha.as_str(),
        "--updates",
        "C:\\Users\\demo\\AppData\\Local\\OpenCode\\updates",
        "--cwd",
        "C:\\Users\\demo",
        "--relaunch",
        "--",
        "--profile",
        "work",
    ]
    .into_iter()
    .map(OsString::from)
    .collect();

    let argv = build_windows_apply_argv(&args);
    assert_eq!(argv, frozen_v1);
    let dash_pos = argv.iter().position(|a| a == "--").expect("separator");
    let staged_pos = argv[..dash_pos]
        .iter()
        .position(|a| a == "--staged")
        .expect("--staged before --");
    assert_eq!(argv[staged_pos + 1], args.staged.as_os_str());
    assert_eq!(parse_windows_apply_argv(&frozen_v1), Some(args.clone()));

    // Forward-compat R-02: unknown `--flag` and `--key val` before `--` are skipped cleanly.
    let mut with_future = argv[..dash_pos].to_vec();
    with_future.push(OsString::from("--future-bool-flag"));
    with_future.push(OsString::from("--future-kv"));
    with_future.push(OsString::from("future-val"));
    with_future.extend_from_slice(&argv[dash_pos..]);
    assert_eq!(parse_windows_apply_argv(&with_future), Some(args));
}

#[test]
fn frozen_v1_macos_apply_argv_roundtrip_and_unknown_skip() {
    let args = MacosApplyArgs {
        wait: 9001,
        dest: PathBuf::from("/Applications/OpenCode.app"),
        staged: PathBuf::from("/Users/demo/Library/Caches/updates/ready-1/OpenCode.app"),
        ready_dir: PathBuf::from("/Users/demo/Library/Caches/updates/ready-1"),
        exe_rel: PathBuf::from("Contents/MacOS/opencode-desktop"),
        version: "2.0.0-dev.12".to_owned(),
        sha256: "b".repeat(64),
        updates: PathBuf::from("/Users/demo/Library/Caches/updates"),
        relaunch: true,
        no_activate: true,
        rest: vec![OsString::from("--dirs-root"), OsString::from("/tmp/x")],
    };
    // Verbatim frozen v1 macOS CLI argv vector (features/updater/src/mac.rs:240-264).
    let sha = "b".repeat(64);
    let frozen_v1: Vec<OsString> = [
        "--apply-update",
        "--wait",
        "9001",
        "--dest",
        "/Applications/OpenCode.app",
        "--staged",
        "/Users/demo/Library/Caches/updates/ready-1/OpenCode.app",
        "--ready-dir",
        "/Users/demo/Library/Caches/updates/ready-1",
        "--exe-rel",
        "Contents/MacOS/opencode-desktop",
        "--version",
        "2.0.0-dev.12",
        "--sha256",
        sha.as_str(),
        "--updates",
        "/Users/demo/Library/Caches/updates",
        "--relaunch",
        "--no-activate",
        "--",
        "--dirs-root",
        "/tmp/x",
    ]
    .into_iter()
    .map(OsString::from)
    .collect();

    let argv = build_macos_apply_argv(&args);
    assert_eq!(argv, frozen_v1);
    assert_eq!(parse_macos_apply_argv(&frozen_v1), Some(args.clone()));

    let dash_pos = argv.iter().position(|a| a == "--").expect("separator");
    let mut with_future = argv[..dash_pos].to_vec();
    with_future.push(OsString::from("--v3-extra"));
    with_future.push(OsString::from("42"));
    with_future.extend_from_slice(&argv[dash_pos..]);
    assert_eq!(parse_macos_apply_argv(&with_future), Some(args));
}

#[test]
fn frozen_v1_linux_apply_argv_roundtrip_and_unknown_skip() {
    let args = LinuxApplyArgs {
        wait: 777,
        dest: PathBuf::from("/home/demo/.local/bin/OpenCode.AppImage"),
        ready_dir: PathBuf::from("/home/demo/.local/bin/.opencode.updates-1000/ready-1"),
        staged_name: "OpenCode.AppImage".to_owned(),
        parent_dev: 2049,
        parent_ino: 12345,
        staged_dev: 2049,
        staged_ino: 67890,
        staged_size: 88_000_000,
        staged_ctime: 1_734_000_000,
        version: "1.9.0".to_owned(),
        sha256: "c".repeat(64),
        updates: PathBuf::from("/home/demo/.local/share/opencode/updates"),
        cwd: PathBuf::from("/home/demo"),
        ctrl_fd: 5,
        relaunch: true,
        extract_and_run: false,
        unpacked: true,
        bin_name: "opencode-desktop".to_owned(),
        rest: vec![OsString::from("--open"), OsString::from("/tmp/proj")],
    };
    // Verbatim frozen v1 Linux CLI argv vector (features/updater/src/linux/handoff/spawn.rs:644-668).
    let sha = "c".repeat(64);
    let frozen_v1: Vec<OsString> = [
        "--apply-update",
        "--wait",
        "777",
        "--dest",
        "/home/demo/.local/bin/OpenCode.AppImage",
        "--ready-dir",
        "/home/demo/.local/bin/.opencode.updates-1000/ready-1",
        "--staged-name",
        "OpenCode.AppImage",
        "--parent-dev",
        "2049",
        "--parent-ino",
        "12345",
        "--staged-dev",
        "2049",
        "--staged-ino",
        "67890",
        "--staged-size",
        "88000000",
        "--staged-ctime",
        "1734000000",
        "--version",
        "1.9.0",
        "--sha256",
        sha.as_str(),
        "--updates",
        "/home/demo/.local/share/opencode/updates",
        "--cwd",
        "/home/demo",
        "--relaunch",
        "--ctrl-fd",
        "5",
        "--unpacked",
        "--bin-name",
        "opencode-desktop",
        "--",
        "--open",
        "/tmp/proj",
    ]
    .into_iter()
    .map(OsString::from)
    .collect();

    let argv = build_linux_apply_argv(&args);
    assert_eq!(argv, frozen_v1);
    assert_eq!(parse_linux_apply_argv(&frozen_v1), Some(args.clone()));

    let dash_pos = argv.iter().position(|a| a == "--").expect("separator");
    let mut with_future = argv[..dash_pos].to_vec();
    with_future.push(OsString::from("--future-toggle"));
    with_future.extend_from_slice(&argv[dash_pos..]);
    assert_eq!(parse_linux_apply_argv(&with_future), Some(args));
}

/// Simulates `apps/desktop-thin/src/main.rs` `link_staged`: given argv starting at `argv[1]`,
/// locates `--staged <dir>` before `--` and links/copies `<staged>/<dll_name>` beside `<helper>`.
fn simulate_desktop_thin_link_staged(
    argv: &[OsString],
    helper_dll: &Path,
    dll_name: &str,
) -> Option<()> {
    let mut it = argv.iter();
    if it.next()? != "--apply-update" {
        return None;
    }
    let mut own = it.take_while(|a| *a != "--");
    own.find(|a| *a == "--staged")?;
    let staged = PathBuf::from(own.next()?).join(dll_name);
    std::fs::remove_file(helper_dll).ok();
    std::fs::hard_link(&staged, helper_dll)
        .or_else(|_| std::fs::copy(&staged, helper_dll).map(|_| ()))
        .ok()
}

#[test]
fn desktop_thin_link_staged_simulator_links_companion_dll_from_v2_argv() {
    let sandbox = support::unique_sandbox("thin-sim");
    let staged_dir = sandbox.join("updates").join("ready-1");
    std::fs::create_dir_all(&staged_dir).unwrap();
    let dll_name = "opencode-desktop.dll";
    std::fs::write(staged_dir.join(dll_name), b"MZ-new-v2-dll-payload").unwrap();

    let helper_dll = sandbox
        .join("updates")
        .join("opencode-update-helper-4242.dll");
    // Pre-seed stale v1 dll to prove `link_staged` replaces it cleanly.
    std::fs::write(&helper_dll, b"MZ-stale-v1-dll").unwrap();

    let argv = build_windows_apply_argv(&WindowsApplyArgs {
        wait: 4242,
        root: sandbox.join("install"),
        staged: staged_dir.clone(),
        exe: "opencode-desktop.exe".to_owned(),
        version: "2.0.0".to_owned(),
        sha256: "d".repeat(64),
        updates: sandbox.join("updates"),
        cwd: sandbox.clone(),
        relaunch: true,
        rest: vec![
            OsString::from("--staged"),
            OsString::from("/decoy/after/sep"),
        ],
    });

    assert_eq!(
        simulate_desktop_thin_link_staged(&argv, &helper_dll, dll_name),
        Some(())
    );
    assert_eq!(
        std::fs::read(&helper_dll).unwrap(),
        b"MZ-new-v2-dll-payload"
    );
    std::fs::remove_dir_all(&sandbox).ok();
}

#[cfg(all(
    feature = "diff",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
#[test]
fn dual_delta_magic_ocpatch_and_rnpatch_roundtrip_and_mismatch_rejected() {
    use rune_update::delta::{DiffOptions, apply_patch, create_patch, inspect_patch_with_format};
    use rune_update::model::PatchFormat;

    let sandbox = support::unique_sandbox("dual-delta");
    let old_dir = sandbox.join("old");
    let new_dir = sandbox.join("new");
    std::fs::create_dir_all(&old_dir).unwrap();
    std::fs::create_dir_all(&new_dir).unwrap();
    std::fs::write(old_dir.join("app.bin"), b"hello-v1-bundle-bytes-0001").unwrap();
    std::fs::write(
        new_dir.join("app.bin"),
        b"hello-v2-bundle-bytes-0002-extended",
    )
    .unwrap();

    for fmt in [PatchFormat::OcPatchV1, PatchFormat::RunePatchV1] {
        let patch_path = sandbox.join(format!("{}.patch", fmt.as_str()));
        let out_dir = sandbox.join(format!("out-{}", fmt.as_str()));
        let opts = DiffOptions {
            format: fmt,
            ..DiffOptions::default()
        };
        create_patch(&old_dir, &new_dir, &patch_path, &opts).expect("create_patch");

        let raw = std::fs::read(&patch_path).unwrap();
        assert_eq!(&raw[..8], fmt.magic());

        let (seen_fmt, _manifest) =
            inspect_patch_with_format(&patch_path).expect("inspect_patch_with_format");
        assert_eq!(seen_fmt, fmt);

        apply_patch(&old_dir, &patch_path, &out_dir, None, None, None).expect("apply_patch");
        assert_eq!(
            std::fs::read(out_dir.join("app.bin")).unwrap(),
            b"hello-v2-bundle-bytes-0002-extended"
        );

        // Corrupt magic to the *other* format while keeping header format tag unchanged -> reject!
        let other = match fmt {
            PatchFormat::OcPatchV1 => PatchFormat::RunePatchV1,
            PatchFormat::RunePatchV1 => PatchFormat::OcPatchV1,
        };
        let bad_path = sandbox.join(format!("bad-{}.patch", fmt.as_str()));
        let mut tampered = raw.clone();
        tampered[..8].copy_from_slice(other.magic());
        std::fs::write(&bad_path, &tampered).unwrap();
        assert!(
            inspect_patch_with_format(&bad_path).is_err(),
            "mismatched magic vs header format must be rejected"
        );
    }

    std::fs::remove_dir_all(&sandbox).ok();
}

#[test]
fn beta_build_channel_uses_release_refresh_and_dev_feed_and_probe_version_banner() {
    // R-04 / R-17: beta tracks `dev` feed channel by default, keeps `build_channel = beta` for
    // `--version`, and uses the 1-hour release refresh cadence (not 6-hour dev cooldown).
    let beta = BuildChannel::parse("beta");
    assert_eq!(beta, BuildChannel::Beta);
    assert_eq!(beta.as_str(), "beta");
    assert_eq!(beta.default_feed_channel(), "dev");
    assert_eq!(ready_refresh_interval(beta), READY_REFRESH_RELEASE);
    assert_eq!(ready_refresh_interval(BuildChannel::Dev), READY_REFRESH_DEV);

    // Self-stamping probe smoke check (when compiled with `test-hooks`).
    #[cfg(feature = "test-hooks")]
    {
        let probe_src = PathBuf::from(env!("CARGO_BIN_EXE_rune-update-probe"));
        let sandbox = support::unique_sandbox("probe-beta");
        let stamped = sandbox.join(if cfg!(windows) {
            "opencode-beta.exe"
        } else {
            "opencode-beta"
        });
        support::probe_builder::stamp_probe_binary(
            &probe_src,
            &stamped,
            &support::probe_builder::ProbeSpec {
                app: "opencode-rune",
                version: "1.4.0-beta.2",
                channel: "beta",
                mode: "happy",
                extra_u64: 0,
            },
        )
        .expect("stamp probe");

        let out = support::retry_on_text_busy(|| {
            std::process::Command::new(&stamped)
                .arg("--version")
                .env("RUNE_STAGE_WARM", "1")
                .output()
        })
        .expect("run stamped probe --version");
        assert!(out.status.success());
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "opencode-rune 1.4.0-beta.2 (beta)\n"
        );
        std::fs::remove_dir_all(&sandbox).ok();
    }
}
