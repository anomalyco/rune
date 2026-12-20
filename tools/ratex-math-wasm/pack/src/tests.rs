use std::ffi::OsStr;
use std::path::Path;

use super::{build_cargo_command, encode_wasm_rustflags};

#[test]
fn encode_wasm_rustflags_keeps_spaces_in_paths_as_single_arguments() {
    let repo_root = Path::new("/home/dev user/Rune Projects/rune checkout");
    let cargo_home = "/home/dev user/Cargo Home/cache dir";
    let encoded = encode_wasm_rustflags(repo_root, cargo_home);
    let flags: Vec<&str> = encoded.split('\x1f').collect();
    assert_eq!(
        flags,
        vec![
            "--remap-path-prefix=/home/dev user/Rune Projects/rune checkout=/rune",
            "--remap-path-prefix=/home/dev user/Cargo Home/cache dir=/cargo",
            "-C",
            "link-arg=--max-memory=16777216",
        ]
    );
}

#[test]
fn build_cargo_command_sets_encoded_rustflags_and_removes_rustflags() {
    let repo_root = Path::new("/home/dev user/Rune Projects/rune checkout");
    let guest_dir = repo_root.join("tools/ratex-math-wasm");
    let cargo_home = "/home/dev user/Cargo Home/cache dir";
    let target_dir = guest_dir.join("target-repro");

    let cmd = build_cargo_command(repo_root, &guest_dir, cargo_home, &target_dir);
    let envs: Vec<(&OsStr, Option<&OsStr>)> = cmd.get_envs().collect();

    assert!(
        envs.contains(&(OsStr::new("RUSTFLAGS"), None)),
        "expected RUSTFLAGS to be explicitly removed: {envs:?}"
    );
    let encoded = envs
        .iter()
        .find_map(|(k, v)| (*k == OsStr::new("CARGO_ENCODED_RUSTFLAGS")).then_some(*v))
        .flatten()
        .and_then(OsStr::to_str)
        .expect("CARGO_ENCODED_RUSTFLAGS must be set");
    assert_eq!(
        encoded.split('\x1f').collect::<Vec<_>>(),
        vec![
            "--remap-path-prefix=/home/dev user/Rune Projects/rune checkout=/rune",
            "--remap-path-prefix=/home/dev user/Cargo Home/cache dir=/cargo",
            "-C",
            "link-arg=--max-memory=16777216",
        ]
    );
}
