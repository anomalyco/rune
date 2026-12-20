//! Verifies that `rune::credentials` is publicly exported under `full-runtime` without requiring
//! `desktop-shell`, so Android Keystore, Apple Keychain, and other platform backends stay
//! accessible in lean builds. Run the lean path with:
//! `cargo test -p rune --no-default-features --features full-runtime --test credentials_full_runtime`

#![forbid(unsafe_code)]

use std::path::Path;

use rune::credentials::{Credential, CredentialError, Credentials, MEMORY_ENV};

fn preceding_attrs<'a>(src: &'a str, needle: &str) -> Vec<&'a str> {
    let mut attrs = Vec::new();
    let mut attr_depth = 0usize;
    for line in src.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("//") {
            continue;
        }
        if trimmed.starts_with(needle) {
            return attrs;
        }
        if attr_depth > 0 || trimmed.starts_with("#[") {
            attrs.push(trimmed);
            for ch in trimmed.chars() {
                match ch {
                    '[' => attr_depth += 1,
                    ']' => attr_depth = attr_depth.saturating_sub(1),
                    _ => {}
                }
            }
        } else {
            attrs.clear();
        }
    }
    panic!("missing expected line starting with `{needle}`");
}

#[test]
fn credentials_public_api_is_exported_under_full_runtime() {
    assert_eq!(MEMORY_ENV, "RUNE_CREDENTIALS");
    let _system: fn() -> Credentials = Credentials::system;

    let store = Credentials::memory();
    assert!(!store.is_persistent());
    store
        .write("com.example.auth", "refresh", b"token")
        .expect("write credential to memory store");
    let stored: Credential = store
        .read("com.example.auth")
        .expect("read credential from memory store")
        .expect("stored credential present");
    assert_eq!((stored.account(), stored.secret()), ("refresh", &b"token"[..]));
    assert_eq!(store.write("", "refresh", b"token"), Err(CredentialError::Empty));
    assert_eq!(
        store.write("com.example.auth", "bad\0acct", b"token"),
        Err(CredentialError::Invalid)
    );
}

#[test]
fn credentials_module_and_android_hooks_have_no_desktop_shell_gate() {
    let rune_shell_lib =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../rune-shell/src/lib.rs"))
            .expect("read crates/rune-shell/src/lib.rs");
    let shell_matches = rune_shell_lib
        .lines()
        .filter(|line| line.trim() == "pub mod credentials;")
        .count();
    assert_eq!(shell_matches, 1, "rune-shell must declare a single unconditional pub mod credentials");
    let shell_attrs = preceding_attrs(&rune_shell_lib, "pub mod credentials;");
    assert!(
        !shell_attrs.iter().any(|attr| attr.contains("desktop-shell")),
        "rune-shell::credentials must not be gated behind desktop-shell: {shell_attrs:?}"
    );
    assert!(
        !rune_shell_lib.contains("desktop_shell_stubs/credentials.rs"),
        "rune-shell must not reference removed desktop_shell_stubs/credentials.rs"
    );

    let stub_path = Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../rune-shell/src/desktop_shell_stubs/credentials.rs"
    ));
    assert!(!stub_path.exists(), "desktop_shell_stubs/credentials.rs should stay deleted");

    let rune_lib = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/lib.rs"))
        .expect("read crates/rune/src/lib.rs");
    let rune_matches = rune_lib
        .lines()
        .filter(|line| line.trim() == "pub mod credentials;")
        .count();
    assert_eq!(rune_matches, 1, "rune must declare a single pub mod credentials");
    let rune_attrs = preceding_attrs(&rune_lib, "pub mod credentials;");
    assert!(
        rune_attrs.iter().any(|attr| attr.contains("full-runtime")),
        "rune::credentials must remain gated behind full-runtime: {rune_attrs:?}"
    );
    assert!(
        !rune_attrs.iter().any(|attr| attr.contains("desktop-shell")),
        "rune::credentials must not be gated behind desktop-shell: {rune_attrs:?}"
    );
    assert!(
        !rune_lib.contains("pub(crate) use rune_shell::credentials;"),
        "rune must not keep a crate-private credentials fallback"
    );

    let android_rs =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/platform/android.rs"))
            .expect("read crates/rune/src/platform/android.rs");
    let hook_needle = "crate::credentials::android::register_hooks(";
    let hook_matches = android_rs
        .lines()
        .filter(|line| line.trim().starts_with(hook_needle))
        .count();
    assert_eq!(hook_matches, 1, "android.rs must register Android credential hooks once");
    let hook_attrs = preceding_attrs(&android_rs, hook_needle);
    assert!(
        !hook_attrs.iter().any(|attr| attr.contains("desktop-shell")),
        "Android credential hook registration must not be gated behind desktop-shell: {hook_attrs:?}"
    );
}
