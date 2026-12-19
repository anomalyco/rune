//! Cross-OS unit tests for Windows MSIX `--appinstaller-url` parsing, validation, and
//! `.appinstaller` XML generation (including identity parity and XML attribute escaping).

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::args::{Command, help_text, parse, parse_os_with_extras};
use crate::bundle::cli::{parse_bundle_with_appimage, parse_bundle_with_extras};
use crate::bundle::config::{BundleEnv, resolve_bundle_config_with_env};
use crate::bundle::linux::AppImageOptions;
use crate::bundle::pipeline::execute_bundle_for_host_with_extras;
use crate::bundle::windows::{
    planned_appinstaller_path, planned_output_path, render_appinstaller, render_appx_manifest,
    validate_appinstaller_url, write_appinstaller,
};
use crate::bundle::{BundleArgs, BundleFormat, BundleTargetOs, MsixArgs};

static MSIX_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = MSIX_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-cli-msix-test-{tag}-{}-{id}",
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

fn osvec(items: &[&str]) -> Vec<OsString> {
    items.iter().map(OsString::from).collect()
}

fn write_project(root: &Path, name: &str, version: &str) {
    fs::create_dir_all(root.join("src")).expect("create src");
    fs::write(
        root.join("Cargo.toml"),
        format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\nedition = \"2024\"\n"),
    )
    .expect("write Cargo.toml");
    fs::write(root.join("src/main.rs"), "fn main() {}\n").expect("write main.rs");
}

#[test]
fn cli_parses_appinstaller_url_and_documents_flag() {
    let help = help_text(Some("bundle"));
    assert!(help.contains("--appinstaller-url"));

    match parse_os_with_extras(&osvec(&[
        "rune",
        "bundle",
        "--format",
        "msix",
        "--appinstaller-url",
        "https://releases.example.test/stable",
    ]))
    .expect("parse separated --appinstaller-url")
    {
        (Command::Bundle(_), _, msix) => {
            assert_eq!(
                msix,
                MsixArgs {
                    appinstaller_url: Some("https://releases.example.test/stable".to_string()),
                }
            );
        }
        other => panic!("expected Command::Bundle, got {other:?}"),
    }

    match parse_bundle_with_extras(&svec(&[
        "--appinstaller-url=https://releases.example.test/stable/app.appinstaller",
    ]))
    .expect("parse inline --appinstaller-url")
    {
        (Command::Bundle(_), _, msix) => {
            assert_eq!(
                msix.appinstaller_url.as_deref(),
                Some("https://releases.example.test/stable/app.appinstaller")
            );
        }
        other => panic!("expected Command::Bundle, got {other:?}"),
    }

    assert!(matches!(
        parse_bundle_with_appimage(&svec(&[
            "--appinstaller-url=https://releases.example.test/stable",
        ]))
        .expect("parse_bundle_with_appimage compat"),
        (Command::Bundle(_), _)
    ));
    assert!(matches!(
        parse(&svec(&[
            "rune",
            "bundle",
            "--appinstaller-url=https://releases.example.test/stable",
        ]))
        .expect("parse compat"),
        Command::Bundle(_)
    ));

    assert!(parse(&svec(&["rune", "bundle", "--appinstaller-url", ""])).is_err());
    assert!(parse(&svec(&["rune", "bundle", "--appinstaller-url", "   "])).is_err());
    assert!(parse(&svec(&["rune", "bundle", "--appinstaller-url"])).is_err());
}

#[test]
fn renders_appinstaller_uris_and_matches_appx_identity() {
    let td = TempDir::new("uris");
    write_project(td.path(), "orbit", "2.1.0-rc.3");
    let cfg = resolve_bundle_config_with_env(
        &BundleArgs {
            target: Some("aarch64-pc-windows-msvc".to_string()),
            name: Some("Orbit Studio".to_string()),
            id: Some("com.example.orbit".to_string()),
            build_version: Some("210".to_string()),
            publisher: Some("CN=Example Corp".to_string()),
            out_dir: Some(td.path().join("out")),
            formats: vec![BundleFormat::Msix],
            ..BundleArgs::default()
        },
        td.path(),
        &BundleEnv::default(),
    )
    .expect("resolve config");

    let appx = render_appx_manifest(&cfg).expect("render appx");
    let expected_identity = "Name=\"com.example.orbit\" Publisher=\"CN=Example Corp\" Version=\"2.1.0.210\" ProcessorArchitecture=\"arm64\"";
    assert!(appx.contains(expected_identity));

    // Base directory URL (with and without trailing slash).
    for base in [
        "https://releases.example.test/stable",
        "https://releases.example.test/stable/",
    ] {
        let xml = render_appinstaller(&cfg, base).expect("render from base url");
        assert!(xml.starts_with("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n"));
        assert!(xml.contains("xmlns=\"http://schemas.microsoft.com/appx/appinstaller/2018\""));
        assert!(xml.contains("Version=\"2.1.0.210\""));
        assert!(xml.contains(
            "Uri=\"https://releases.example.test/stable/orbit-windows-aarch64.appinstaller\">"
        ));
        assert!(xml.contains(&format!(
            "<MainPackage {expected_identity} Uri=\"https://releases.example.test/stable/orbit-windows-aarch64.msix\" />"
        )));
        assert!(xml.contains("<OnLaunch HoursBetweenUpdateChecks=\"0\" />"));
        assert!(xml.ends_with("</AppInstaller>\n"));
    }

    // Explicit .appinstaller URL preserves feed URI and resolves sibling .msix.
    let from_feed = render_appinstaller(
        &cfg,
        "https://releases.example.test/stable/custom.APPINSTALLER",
    )
    .expect("render from feed url");
    assert!(
        from_feed.contains("Uri=\"https://releases.example.test/stable/custom.APPINSTALLER\">")
    );
    assert!(
        from_feed
            .contains("Uri=\"https://releases.example.test/stable/orbit-windows-aarch64.msix\" />")
    );

    // Explicit .msix URL preserves package URI and resolves sibling .appinstaller.
    let from_msix = render_appinstaller(
        &cfg,
        "https://releases.example.test/stable/orbit-signed.MSIX",
    )
    .expect("render from msix url");
    assert!(from_msix.contains(
        "Uri=\"https://releases.example.test/stable/orbit-windows-aarch64.appinstaller\">"
    ));
    assert!(
        from_msix.contains("Uri=\"https://releases.example.test/stable/orbit-signed.MSIX\" />")
    );

    // Bare origin ending in .appinstaller must not be treated as a filename segment.
    let from_origin =
        render_appinstaller(&cfg, "https://updates.example.appinstaller").expect("bare origin");
    assert!(from_origin.contains(
        "Uri=\"https://updates.example.appinstaller/orbit-windows-aarch64.appinstaller\">"
    ));
    assert!(
        from_origin
            .contains("Uri=\"https://updates.example.appinstaller/orbit-windows-aarch64.msix\" />")
    );

    // Non-ASCII UTF-8 path segments longer than `.appinstaller` never panic on slice boundaries.
    let utf8_xml = render_appinstaller(&cfg, "https://releases.example.test/éééééééé")
        .expect("utf8 path segment");
    assert!(
        utf8_xml.contains(
            "Uri=\"https://releases.example.test/éééééééé/orbit-windows-aarch64.msix\" />"
        )
    );
}

#[test]
fn escapes_xml_special_chars_and_rejects_invalid_appinstaller_urls() {
    let td = TempDir::new("escape");
    write_project(td.path(), "notes", "1.2.3");
    let cfg = resolve_bundle_config_with_env(
        &BundleArgs {
            target: Some("x86_64-pc-windows-msvc".to_string()),
            name: Some("Notes & Docs <Pro>".to_string()),
            id: Some("com.example.notes".to_string()),
            publisher: Some("CN=Acme & Co <Tools>, O=\"Acme's\"".to_string()),
            out_dir: Some(td.path().join("out")),
            formats: vec![BundleFormat::Msix],
            ..BundleArgs::default()
        },
        td.path(),
        &BundleEnv::default(),
    )
    .expect("resolve config");

    let raw_url = "https://releases.example.test/feed/notes.appinstaller?a=1&b='two'&c=\"3\"&d=<x>";
    let xml = render_appinstaller(&cfg, raw_url).expect("render escaped xml");
    assert!(xml.contains("Version=\"1.2.3.65535\""));
    assert!(xml.contains("ProcessorArchitecture=\"x64\""));
    assert!(
        xml.contains("Publisher=\"CN=Acme &amp; Co &lt;Tools&gt;, O=&quot;Acme&apos;s&quot;\"")
    );
    assert!(xml.contains(
        "Uri=\"https://releases.example.test/feed/notes.appinstaller?a=1&amp;b=&apos;two&apos;&amp;c=&quot;3&quot;&amp;d=&lt;x&gt;\">"
    ));
    assert!(xml.contains(
        "Uri=\"https://releases.example.test/feed/notes-windows-x86_64.msix?a=1&amp;b=&apos;two&apos;&amp;c=&quot;3&quot;&amp;d=&lt;x&gt;\" />"
    ));
    assert!(!xml.contains("Acme & Co"));
    assert!(!xml.contains("O=\"Acme's\""));
    assert!(!xml.contains("?a=1&b="));

    for bad in [
        "",
        "   ",
        "releases.example.test/stable",
        "ftp://releases.example.test/stable",
        "javascript:alert(1)",
        "https://",
        "http://",
        "https:///missing-host",
        "https://?query=only",
        "https://:8443/no-host",
        "https://releases.example.test/has space",
        "https://releases.example.test/has\ttab",
        "https://releases.example.test/line\nbreak",
        "https://releases.example.test/cr\rbreak",
        "https://releases.example.test/nul\0byte",
        "https://releases.example.test/ctrl\x01char",
        "https://releases.example.test/del\x7fchar",
        "\thttps://example.com/app.appinstaller",
        "https://example.com/app.appinstaller\t",
        "\nhttps://example.com/app.appinstaller",
        "\rhttps://example.com/app.appinstaller",
        "\x1fhttps://example.com/app.appinstaller",
        "\x7fhttps://example.com/app.appinstaller",
        "https://@/feed",
        "https://@example.com/feed",
        "https://user@/feed",
        "https://user@example.com/feed",
        "https://host:invalid/feed",
        "https://host:/feed",
        "https://host:0/feed",
        "https://host:65536/feed",
        "https://host:+443/feed",
        "https://host:80:443/feed",
        "https://[broken/feed",
        "https://[]/feed",
        "https://[not-ipv6]/feed",
        "https://[::1]extra/feed",
        "https://[::1]:0/feed",
        "https://host]/feed",
        "https://2001:db8::1/feed",
        "https://./feed",
        "https://example..com/feed",
    ] {
        assert!(
            validate_appinstaller_url(bad).is_err(),
            "expected invalid URL rejection for {bad:?}"
        );
    }

    assert_eq!(
        validate_appinstaller_url("  http://127.0.0.1:8080/rel  ").expect("trimmed http url"),
        "http://127.0.0.1:8080/rel"
    );
    assert_eq!(
        validate_appinstaller_url("https://[::1]/feed").expect("ipv6 url"),
        "https://[::1]/feed"
    );
    assert_eq!(
        validate_appinstaller_url("https://[::1]:8443/feed").expect("ipv6 port url"),
        "https://[::1]:8443/feed"
    );
    assert_eq!(
        validate_appinstaller_url("https://releases.example.test:65535/stable")
            .expect("max port url"),
        "https://releases.example.test:65535/stable"
    );
}

#[test]
fn writes_companion_appinstaller_and_validates_pipeline() {
    let td = TempDir::new("write");
    write_project(td.path(), "orbit", "1.0.0");
    let out_dir = td.path().join("dist");
    fs::create_dir_all(&out_dir).expect("create dist");
    let dummy_bin = td.path().join("orbit.exe");
    fs::write(&dummy_bin, b"MZ").expect("write dummy bin");

    let cfg = resolve_bundle_config_with_env(
        &BundleArgs {
            target: Some("x86_64-pc-windows-msvc".to_string()),
            bin_path: Some(dummy_bin),
            out_dir: Some(out_dir.clone()),
            formats: vec![BundleFormat::Msix],
            dry_run: true,
            ..BundleArgs::default()
        },
        td.path(),
        &BundleEnv::default(),
    )
    .expect("resolve config");

    let msix_path = planned_output_path(&cfg, BundleFormat::Msix);
    let installer_path = planned_appinstaller_path(&cfg);
    assert_eq!(msix_path.parent(), installer_path.parent());
    assert_eq!(
        installer_path.file_name().and_then(|s| s.to_str()),
        Some("orbit-windows-x86_64.appinstaller")
    );

    // Dry-run validates URL without writing files and keeps receipt artifacts restricted to msix.
    let outcome = execute_bundle_for_host_with_extras(
        &cfg,
        BundleTargetOs::Linux,
        &AppImageOptions::default(),
        Some("https://releases.example.test/stable"),
    )
    .expect("dry-run msix with appinstaller url");
    assert_eq!(outcome.receipt.artifacts.len(), 1);
    assert_eq!(outcome.receipt.artifacts[0].format, BundleFormat::Msix);
    assert!(outcome.to_json_pretty().is_ok());
    assert!(!installer_path.exists());

    assert!(
        execute_bundle_for_host_with_extras(
            &cfg,
            BundleTargetOs::Linux,
            &AppImageOptions::default(),
            Some("not-a-valid-url"),
        )
        .is_err()
    );

    // Non-Windows host refuses real MSIX packaging and leaves no stray .appinstaller.
    let mut live_cfg = cfg.clone();
    live_cfg.dry_run = false;
    assert!(
        execute_bundle_for_host_with_extras(
            &live_cfg,
            BundleTargetOs::Linux,
            &AppImageOptions::default(),
            Some("https://releases.example.test/stable"),
        )
        .is_err()
    );
    assert!(!installer_path.exists());

    // write_appinstaller emits the exact rendered XML at the planned sibling path.
    let written = write_appinstaller(&cfg, "https://releases.example.test/stable")
        .expect("write appinstaller");
    assert_eq!(written, installer_path);
    let on_disk = fs::read_to_string(&written).expect("read written appinstaller");
    let expected =
        render_appinstaller(&cfg, "https://releases.example.test/stable").expect("render expected");
    assert_eq!(on_disk, expected);
}
