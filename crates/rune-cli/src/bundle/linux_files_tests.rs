//! Unit tests for `[bundle.linux].files` staging, `.tar.gz`/`.deb` packaging, path validation,
//! collision rejection, and AppImage warning behavior (#14007).

use std::fs;
use std::path::Path;

use crate::bundle::archive::gunzip_bytes;
use crate::bundle::archive_tests::{parse_ar_members, parse_tar_entries};
use crate::bundle::config::{BundleEnv, resolve_bundle_config_with_env};
use crate::bundle::linux::{
    AppImageOptions, LinuxFileEntry, appimage_linux_files_warning, assemble_linux_dir,
    parse_linux_file_spec, resolve_linux_files, stage_appdir, validate_linux_file_dst,
};
use crate::bundle::pipeline::execute_bundle_for_host_with_options;
use crate::bundle::{BundleArgs, BundleFormat, BundleTargetOs};
use crate::fs_safe::PrivateTempDir;

fn write_minimal_crate(dir: &Path) {
    fs::create_dir_all(dir.join("src")).expect("mkdir src");
    fs::write(dir.join("src/main.rs"), "fn main() {}\n").expect("write main.rs");
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"1.2.3\"\nedition = \"2024\"\n\
         [package.metadata.rune.bundle]\nid = \"com.example.demo\"\n",
    )
    .expect("write Cargo.toml");
}

#[test]
fn linux_files_stage_into_dir_targz_and_deb_and_respect_overlay() {
    let td = PrivateTempDir::new("rune-linux-files-stage").expect("temp dir");
    write_minimal_crate(td.path());
    let pkg = td.path().join("packaging");
    fs::create_dir_all(&pkg).expect("mkdir packaging");

    let udev_rule = b"SUBSYSTEM==\"hidraw\", TAG+=\"uaccess\"\n";
    let metainfo = b"<component type=\"desktop-application\"/>\n";
    let conf = b"enabled = true\n";
    let copyright = b"MIT\n";
    let helper = b"#!/bin/sh\nexit 0\n";

    let udev_src = pkg.join("70-demo.rules");
    let helper_src = pkg.join("demo-helper");
    fs::write(&udev_src, udev_rule).expect("write udev");
    fs::write(pkg.join("demo.metainfo.xml"), metainfo).expect("write metainfo");
    fs::write(pkg.join("demo.conf"), conf).expect("write conf");
    fs::write(td.path().join("a"), copyright).expect("write 1-char src");
    fs::write(&helper_src, helper).expect("write helper");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&udev_src, fs::Permissions::from_mode(0o600)).expect("chmod udev");
        fs::set_permissions(&helper_src, fs::Permissions::from_mode(0o700)).expect("chmod helper");
    }

    let fake_bin = td.path().join("demo-bin");
    fs::write(&fake_bin, b"\x7fELF-fake").expect("write fake bin");

    fs::write(
        td.path().join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"1.2.3\"\nedition = \"2024\"\n\
         [package.metadata.rune.bundle]\n\
         id = \"com.example.demo\"\n\
         [package.metadata.rune.bundle.linux]\n\
         files = [\n\
           \"packaging/70-demo.rules:usr/lib/udev/rules.d/70-demo.rules\",\n\
           \"packaging/demo.metainfo.xml:/usr/share/metainfo/com.example.demo.metainfo.xml\",\n\
           \"packaging/demo.conf:/etc/demo/demo.conf\",\n\
           \"a:usr/share/doc/demo/copyright\",\n\
           \"packaging/demo-helper:/usr/libexec/demo/helper\",\n\
         ]\n",
    )
    .expect("write Cargo.toml");

    let out_dir = td.path().join("out");
    let args = BundleArgs {
        target: Some("x86_64-unknown-linux-gnu".to_string()),
        bin_path: Some(fake_bin),
        out_dir: Some(out_dir.clone()),
        formats: vec![BundleFormat::LinuxDir, BundleFormat::TarGz, BundleFormat::Deb],
        ..BundleArgs::default()
    };
    let cfg = resolve_bundle_config_with_env(&args, td.path(), &BundleEnv::default()).expect("cfg");
    assert_eq!(cfg.linux.files.len(), 5);
    assert!(
        cfg.linux.files.iter().all(|f| !f.dst.starts_with('/')),
        "all resolved destinations must strip leading `/`"
    );

    let outcome = execute_bundle_for_host_with_options(
        &cfg,
        BundleTargetOs::Linux,
        &AppImageOptions::default(),
    )
    .expect("bundle");

    let linux_dir = out_dir.join("demo-bin-linux-x86_64");
    let expected_helper_mode = if cfg!(unix) { 0o755 } else { 0o644 };
    let expected: [(&str, &[u8], u32); 5] = [
        ("usr/lib/udev/rules.d/70-demo.rules", udev_rule, 0o644),
        (
            "usr/share/metainfo/com.example.demo.metainfo.xml",
            metainfo,
            0o644,
        ),
        ("etc/demo/demo.conf", conf, 0o644),
        ("usr/share/doc/demo/copyright", copyright, 0o644),
        ("usr/libexec/demo/helper", helper, expected_helper_mode),
    ];

    for (rel, bytes, _mode) in expected {
        let staged = linux_dir.join(rel);
        assert_eq!(fs::read(&staged).expect("read staged"), bytes, "staged {rel}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let got = fs::metadata(&staged).expect("stat staged").permissions().mode() & 0o777;
            assert_eq!(got, _mode, "staged mode for {rel}");
        }
    }

    let tgz_art = outcome
        .receipt
        .artifacts
        .iter()
        .find(|a| a.format == BundleFormat::TarGz)
        .expect("tar.gz artifact");
    let tgz_entries =
        parse_tar_entries(&gunzip_bytes(&fs::read(&tgz_art.path).expect("read tgz")).expect("gz"));
    for (rel, bytes, mode) in expected {
        let want = format!("demo-bin-linux-x86_64/{rel}");
        let entry = tgz_entries
            .iter()
            .find(|e| e.0 == want)
            .unwrap_or_else(|| panic!("tar.gz missing {want}"));
        assert_eq!(entry.7.as_slice(), bytes, "tar.gz bytes for {want}");
        assert_eq!(entry.1, mode, "tar.gz mode for {want}");
    }

    let deb_art = outcome
        .receipt
        .artifacts
        .iter()
        .find(|a| a.format == BundleFormat::Deb)
        .expect("deb artifact");
    let members = parse_ar_members(&fs::read(&deb_art.path).expect("read deb"));
    let data_member = members
        .iter()
        .find(|(name, _, _)| name == "data.tar.gz")
        .expect("data.tar.gz");
    let deb_entries = parse_tar_entries(&gunzip_bytes(&data_member.2).expect("gunzip data"));
    for (rel, bytes, mode) in expected {
        let entry = deb_entries
            .iter()
            .find(|e| e.0.trim_start_matches("./") == rel)
            .unwrap_or_else(|| panic!("deb missing {rel}"));
        assert_eq!(entry.7.as_slice(), bytes, "deb bytes for {rel}");
        assert_eq!(entry.1, mode, "deb mode for {rel}");
    }
    let control_member = members
        .iter()
        .find(|(name, _, _)| name == "control.tar.gz")
        .expect("control.tar.gz");
    let control_entries =
        parse_tar_entries(&gunzip_bytes(&control_member.2).expect("gunzip control"));
    assert_eq!(control_entries.len(), 1);
    assert_eq!(control_entries[0].0.trim_start_matches("./"), "control");

    // rune.toml [bundle.linux].files overrides Cargo.toml [package.metadata.rune.bundle.linux].files.
    fs::write(
        td.path().join("rune.toml"),
        "[bundle.linux]\nfiles = [\"packaging/70-demo.rules:usr/lib/udev/rules.d/70-demo.rules\"]\n",
    )
    .expect("write rune.toml");
    let overridden =
        resolve_bundle_config_with_env(&args, td.path(), &BundleEnv::default()).expect("override");
    assert_eq!(overridden.linux.files.len(), 1);
    assert_eq!(
        overridden.linux.files[0].dst,
        "usr/lib/udev/rules.d/70-demo.rules"
    );
}

#[test]
fn linux_files_reject_unsafe_paths_and_debian_control_collisions() {
    let td = PrivateTempDir::new("rune-linux-files-unsafe").expect("temp dir");
    write_minimal_crate(td.path());

    for bad_spec in [
        "",
        "   ",
        "packaging/70-demo.rules",
        ":usr/lib/udev/rules.d/70-demo.rules",
        "packaging/70-demo.rules:",
        "../escape.rules:usr/lib/udev/rules.d/70-demo.rules",
        "packaging/../../escape.rules:usr/lib/udev/rules.d/70-demo.rules",
        "/etc/passwd:usr/share/demo/passwd",
        "C:\\escape.rules:usr/lib/udev/rules.d/70-demo.rules",
        "C:\\escape.rules",
        "\\\\server\\share\\a.rules:usr/lib/udev/rules.d/70-demo.rules",
        "packaging/a\0.rules:usr/lib/udev/rules.d/70-demo.rules",
        "packaging/a.rules:usr/lib/udev/rules.d/70\0.rules",
        "packaging/a.rules:usr/lib/udev/rules.d/70\n.rules",
        "packaging/a.rules:usr/lib/udev/rules.d/70\t.rules",
        "packaging/a.rules:C:\\Windows\\System32\\x",
        "packaging/a.rules:/C:/Windows/x",
    ] {
        assert!(
            parse_linux_file_spec(bad_spec, td.path()).is_err(),
            "expected rejection for spec {bad_spec:?}"
        );
    }

    for bad_dst in [
        "",
        "   ",
        "/",
        ".",
        "./.",
        "//etc/demo.conf",
        "\\etc\\demo.conf",
        "usr/lib/udev/rules.d/",
        "/usr/lib/udev/rules.d/",
        "usr/lib/udev/rules.d\\",
        "../etc/demo.conf",
        "/../etc/demo.conf",
        "usr/lib/../../etc/demo.conf",
        "usr/lib\\..\\..\\etc/demo.conf",
        "DEBIAN",
        "/DEBIAN",
        "DEBIAN/control",
        "/DEBIAN/postinst",
        "./DEBIAN/prerm",
        "debian/control",
        "Debian/conffiles",
    ] {
        assert!(
            validate_linux_file_dst(bad_dst).is_err(),
            "expected rejection for destination {bad_dst:?}"
        );
    }

    // Non-top-level `debian` directory segments remain valid.
    assert_eq!(
        validate_linux_file_dst("/usr/share/doc/debian/README").expect("valid"),
        "usr/share/doc/debian/README"
    );

    // Direct Rust callers constructing unvalidated LinuxFileEntry values cannot escape staging.
    let src = td.path().join("rule");
    fs::write(&src, b"rule\n").expect("write rule");
    let fake_bin = td.path().join("demo-bin");
    fs::write(&fake_bin, b"\x7fELF-fake").expect("write bin");
    let args = BundleArgs {
        target: Some("x86_64-unknown-linux-gnu".to_string()),
        bin_path: Some(fake_bin.clone()),
        out_dir: Some(td.path().join("out")),
        formats: vec![BundleFormat::LinuxDir],
        ..BundleArgs::default()
    };
    let mut cfg =
        resolve_bundle_config_with_env(&args, td.path(), &BundleEnv::default()).expect("cfg");
    for bad in ["../escaped", "DEBIAN/postinst", "//etc/nope", "usr/lib/a\0b"] {
        cfg.linux.files = vec![LinuxFileEntry {
            src: src.clone(),
            dst: bad.to_string(),
        }];
        assert!(
            assemble_linux_dir(&cfg, &fake_bin).is_err(),
            "assemble_linux_dir must reject {bad:?}"
        );
    }
    assert!(!td.path().join("out/escaped").exists());

    // A direct caller passing a leading `/` is still stripped into the staging directory.
    cfg.linux.files = vec![LinuxFileEntry {
        src,
        dst: "/usr/lib/udev/rules.d/70-demo.rules".to_string(),
    }];
    let staged_dir = assemble_linux_dir(&cfg, &fake_bin).expect("assemble stripped");
    assert_eq!(
        fs::read(staged_dir.join("usr/lib/udev/rules.d/70-demo.rules")).expect("read"),
        b"rule\n"
    );
}

#[test]
fn linux_files_reject_duplicates_conflicts_dirs_and_symlinks() {
    let td = PrivateTempDir::new("rune-linux-files-conflicts").expect("temp dir");
    write_minimal_crate(td.path());
    let a = td.path().join("a.txt");
    let b = td.path().join("b.txt");
    let dir_src = td.path().join("subdir");
    fs::write(&a, b"a").expect("write a");
    fs::write(&b, b"b").expect("write b");
    fs::create_dir_all(&dir_src).expect("mkdir subdir");

    // Duplicate destinations after normalization (leading `/` and `.` segments).
    assert!(
        resolve_linux_files(&[
            LinuxFileEntry {
                src: a.clone(),
                dst: "usr/lib/udev/rules.d/70-demo.rules".to_string(),
            },
            LinuxFileEntry {
                src: b.clone(),
                dst: "/usr/lib/./udev/rules.d/70-demo.rules".to_string(),
            },
        ])
        .is_err()
    );

    // File vs parent-directory conflict in both orders.
    assert!(
        resolve_linux_files(&[
            LinuxFileEntry {
                src: a.clone(),
                dst: "usr/lib/foo".to_string(),
            },
            LinuxFileEntry {
                src: b.clone(),
                dst: "usr/lib/foo/bar".to_string(),
            },
        ])
        .is_err()
    );
    assert!(
        resolve_linux_files(&[
            LinuxFileEntry {
                src: a.clone(),
                dst: "usr/lib/foo/bar".to_string(),
            },
            LinuxFileEntry {
                src: b.clone(),
                dst: "usr/lib/foo".to_string(),
            },
        ])
        .is_err()
    );

    // Directory and missing file sources are rejected.
    assert!(
        resolve_linux_files(&[LinuxFileEntry {
            src: dir_src,
            dst: "usr/share/demo-extra/dir".to_string(),
        }])
        .is_err()
    );
    assert!(
        resolve_linux_files(&[LinuxFileEntry {
            src: td.path().join("missing.txt"),
            dst: "usr/share/demo-extra/missing.txt".to_string(),
        }])
        .is_err()
    );

    #[cfg(unix)]
    {
        let link = td.path().join("link.txt");
        std::os::unix::fs::symlink(&a, &link).expect("symlink");
        assert!(
            resolve_linux_files(&[LinuxFileEntry {
                src: link,
                dst: "usr/share/demo-extra/link.txt".to_string(),
            }])
            .is_err()
        );
    }

    // Collisions with already-staged binary, .desktop, resource, and file-as-ancestor paths.
    let fake_bin = td.path().join("demo-bin");
    fs::write(&fake_bin, b"\x7fELF-fake").expect("write bin");
    let args = BundleArgs {
        target: Some("x86_64-unknown-linux-gnu".to_string()),
        bin_path: Some(fake_bin.clone()),
        out_dir: Some(td.path().join("out")),
        resources: vec!["a.txt:data.txt".to_string()],
        formats: vec![BundleFormat::LinuxDir],
        ..BundleArgs::default()
    };
    let mut cfg =
        resolve_bundle_config_with_env(&args, td.path(), &BundleEnv::default()).expect("cfg");
    for colliding in [
        "usr/bin/demo-bin",
        "usr/bin/demo-bin/nested",
        "usr/share/applications/com.example.demo.desktop",
        "usr/share/demo/data.txt",
    ] {
        cfg.linux.files = vec![LinuxFileEntry {
            src: b.clone(),
            dst: colliding.to_string(),
        }];
        let err = assemble_linux_dir(&cfg, &fake_bin)
            .expect_err("expected collision with existing bundled path");
        assert!(
            err.message.contains("conflicts"),
            "unexpected error for {colliding}: {}",
            err.message
        );
    }
}

#[test]
fn appimage_linux_files_warning_is_honest_and_appdir_stages() {
    let td = PrivateTempDir::new("rune-linux-files-appimage").expect("temp dir");
    write_minimal_crate(td.path());
    let rule = td.path().join("70-demo.rules");
    fs::write(&rule, b"SUBSYSTEM==\"usb\"\n").expect("write rule");
    let fake_bin = td.path().join("demo-bin");
    fs::write(&fake_bin, b"\x7fELF-fake").expect("write bin");

    let one = vec![LinuxFileEntry {
        src: rule.clone(),
        dst: "usr/lib/udev/rules.d/70-demo.rules".to_string(),
    }];
    let warn_one = appimage_linux_files_warning(&one);
    assert!(warn_one.contains("1 `[bundle.linux].files` entry"), "{warn_one}");
    assert!(warn_one.contains("AppImage cannot install system-wide files"), "{warn_one}");
    assert!(warn_one.contains("/etc") && warn_one.contains("/usr/lib/udev"), "{warn_one}");
    assert!(warn_one.contains(".deb"), "{warn_one}");

    let mut two = one.clone();
    two.push(LinuxFileEntry {
        src: rule,
        dst: "etc/demo.conf".to_string(),
    });
    let warn_two = appimage_linux_files_warning(&two);
    assert!(warn_two.contains("2 `[bundle.linux].files` entries"), "{warn_two}");

    let args = BundleArgs {
        target: Some("x86_64-unknown-linux-gnu".to_string()),
        bin_path: Some(fake_bin.clone()),
        out_dir: Some(td.path().join("out")),
        formats: vec![BundleFormat::LinuxDir],
        ..BundleArgs::default()
    };
    let mut cfg =
        resolve_bundle_config_with_env(&args, td.path(), &BundleEnv::default()).expect("cfg");
    cfg.linux.files = one;
    let linux_dir = assemble_linux_dir(&cfg, &fake_bin).expect("assemble");
    let appdir = td.path().join("demo.AppDir");
    stage_appdir(&cfg, &linux_dir, &appdir).expect("stage appdir");
    assert_eq!(
        fs::read(appdir.join("usr/lib/udev/rules.d/70-demo.rules")).expect("appdir rule"),
        b"SUBSYSTEM==\"usb\"\n"
    );
}
