//! Cross-OS unit tests for `[bundle.linux].files` explicit FHS file staging (#14007).

use std::fs;
use std::path::{Path, PathBuf};

use crate::args::help_text;
use crate::bundle::archive::gunzip_bytes;
use crate::bundle::archive_tests::{parse_ar_members, parse_tar_entries};
use crate::bundle::config::{BundleEnv, ResourceEntry, resolve_bundle_config_with_env};
use crate::bundle::linux::{
    AppImageOptions, appimage_linux_files_warning, assemble_linux_dir, build_linux_deb,
    parse_linux_file_spec, stage_appdir, validate_linux_files,
};
use crate::bundle::pipeline::execute_bundle_for_host_with_options;
use crate::bundle::{BundleArgs, BundleFormat, BundleTargetOs};
use crate::fs_safe::PrivateTempDir;

fn temp_dir(tag: &str) -> PrivateTempDir {
    PrivateTempDir::new(&format!("rune-cli-linux-files-{tag}")).expect("create private temp dir")
}

fn write_minimal_crate(dir: &Path) {
    fs::create_dir_all(dir.join("src")).expect("mkdir src");
    fs::write(dir.join("src/main.rs"), "fn main() {}\n").expect("write main.rs");
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"1.2.3\"\nedition = \"2024\"\n",
    )
    .expect("write Cargo.toml");
}

#[test]
fn linux_files_config_precedence_windows_paths_and_help() {
    let help = help_text(Some("bundle"));
    assert!(
        help.contains("files = [\"<src>:<dst>\", ...]"),
        "help should document [bundle.linux].files"
    );

    let base = Path::new("project");
    let win_drive = parse_linux_file_spec(
        "C:\\packaging\\70-demo.rules:usr/lib/udev/rules.d/70-demo.rules",
        base,
    )
    .expect("windows drive src");
    assert_eq!(win_drive.src, PathBuf::from("C:\\packaging\\70-demo.rules"));
    assert_eq!(win_drive.dst, "usr/lib/udev/rules.d/70-demo.rules");

    let win_unc = parse_linux_file_spec(
        "\\\\server\\share\\70-demo.rules:usr/lib/udev/rules.d/./70-demo.rules",
        base,
    )
    .expect("windows UNC src");
    assert_eq!(win_unc.src, PathBuf::from("\\\\server\\share\\70-demo.rules"));
    assert_eq!(win_unc.dst, "usr/lib/udev/rules.d/70-demo.rules");

    let colon_in_src = parse_linux_file_spec(
        "packaging/v1:2/70.rules:usr/lib/udev/rules.d/70.rules",
        base,
    )
    .expect("colon in src splits at last colon");
    assert_eq!(colon_in_src.src, base.join("packaging/v1:2/70.rules"));
    assert_eq!(colon_in_src.dst, "usr/lib/udev/rules.d/70.rules");

    let td = temp_dir("precedence");
    write_minimal_crate(td.path());
    fs::write(
        td.path().join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"1.2.3\"\nedition = \"2024\"\n\
         [package.metadata.rune.bundle.linux]\n\
         icons = [\"assets/icon.svg\"]\n\
         files = [\"packaging/70-demo.rules:usr/lib/udev/rules.d/70-demo.rules\"]\n",
    )
    .expect("write Cargo.toml");

    let args = BundleArgs {
        target: Some("x86_64-unknown-linux-gnu".to_string()),
        formats: vec![BundleFormat::LinuxDir],
        ..BundleArgs::default()
    };
    let cargo_cfg =
        resolve_bundle_config_with_env(&args, td.path(), &BundleEnv::default()).expect("cargo cfg");
    assert_eq!(cargo_cfg.linux.icons, vec![cargo_cfg.crate_dir.join("assets/icon.svg")]);
    assert_eq!(
        cargo_cfg.linux.files,
        vec![ResourceEntry {
            src: cargo_cfg.crate_dir.join("packaging/70-demo.rules"),
            dst: "usr/lib/udev/rules.d/70-demo.rules".to_string(),
        }]
    );

    // rune.toml overrides files only while keeping Cargo.toml icons.
    fs::write(
        td.path().join("rune.toml"),
        "[bundle.linux]\nfiles = [\"packaging/copyright:usr/share/doc/demo/copyright\"]\n",
    )
    .expect("write rune.toml");
    let overlay_cfg = resolve_bundle_config_with_env(&args, td.path(), &BundleEnv::default())
        .expect("overlay cfg");
    assert_eq!(overlay_cfg.linux.icons, vec![overlay_cfg.crate_dir.join("assets/icon.svg")]);
    assert_eq!(
        overlay_cfg.linux.files,
        vec![ResourceEntry {
            src: overlay_cfg.crate_dir.join("packaging/copyright"),
            dst: "usr/share/doc/demo/copyright".to_string(),
        }]
    );

    // Setting files = [] in rune.toml clears Cargo.toml files.
    fs::write(td.path().join("rune.toml"), "[bundle.linux]\nfiles = []\n")
        .expect("write empty files rune.toml");
    let cleared_cfg = resolve_bundle_config_with_env(&args, td.path(), &BundleEnv::default())
        .expect("cleared cfg");
    assert!(cleared_cfg.linux.files.is_empty());
    assert_eq!(cleared_cfg.linux.icons.len(), 1);
}

#[test]
fn linux_files_stage_into_dir_tar_gz_and_deb_and_warn_for_appimage() {
    let td = temp_dir("stage-all");
    write_minimal_crate(td.path());

    let pkg_dir = td.path().join("packaging");
    let extra_dir = pkg_dir.join("docs");
    fs::create_dir_all(&extra_dir).expect("mkdir packaging/docs");

    let udev = b"SUBSYSTEM==\"hidraw\", ATTRS{idVendor}==\"1234\", MODE=\"0660\", TAG+=\"uaccess\"\n";
    let copyright = b"MIT License\n";
    let appstream = b"<component type=\"desktop-application\"><id>com.example.demo</id></component>\n";
    let unit = b"[Unit]\nDescription=Demo helper\n";
    let extra_readme = b"Extra documentation\n";
    let helper_script = b"#!/bin/sh\necho ok\n";

    fs::write(pkg_dir.join("70-demo.rules"), udev).expect("write udev");
    fs::write(pkg_dir.join("copyright"), copyright).expect("write copyright");
    fs::write(pkg_dir.join("com.example.demo.metainfo.xml"), appstream).expect("write appstream");
    fs::write(pkg_dir.join("demo.service"), unit).expect("write unit");
    fs::write(extra_dir.join("README.txt"), extra_readme).expect("write extra readme");
    let helper_path = pkg_dir.join("demo-helper");
    fs::write(&helper_path, helper_script).expect("write helper");
    crate::bundle::archive::set_executable_permissions(&helper_path).expect("chmod helper");

    let fake_bin = td.path().join("demo-bin");
    fs::write(&fake_bin, b"\x7fELF-fake").expect("write fake bin");

    fs::write(
        td.path().join("rune.toml"),
        "[bundle]\n\
         id = \"com.example.demo\"\n\
         [bundle.linux]\n\
         files = [\n\
           \"packaging/70-demo.rules:usr/lib/udev/rules.d/70-demo.rules\",\n\
           \"packaging/copyright:usr/share/doc/demo/copyright\",\n\
           \"packaging/com.example.demo.metainfo.xml:usr/share/metainfo/com.example.demo.metainfo.xml\",\n\
           \"packaging/demo.service:usr/lib/systemd/user/demo.service\",\n\
           \"packaging/docs:usr/share/doc/demo/extra\",\n\
           \"packaging/demo-helper:usr/libexec/demo/demo-helper\",\n\
         ]\n",
    )
    .expect("write rune.toml");

    let out_dir = td.path().join("out");
    let args = BundleArgs {
        target: Some("x86_64-unknown-linux-gnu".to_string()),
        bin_path: Some(fake_bin.clone()),
        out_dir: Some(out_dir.clone()),
        formats: vec![BundleFormat::LinuxDir, BundleFormat::TarGz, BundleFormat::Deb],
        ..BundleArgs::default()
    };
    let cfg = resolve_bundle_config_with_env(&args, td.path(), &BundleEnv::default()).expect("cfg");
    assert_eq!(appimage_linux_files_warning(&cfg), None);

    let outcome = execute_bundle_for_host_with_options(
        &cfg,
        BundleTargetOs::Linux,
        &AppImageOptions::default(),
    )
    .expect("bundle linux");

    let expected: &[(&str, &[u8])] = &[
        ("usr/lib/udev/rules.d/70-demo.rules", udev),
        ("usr/share/doc/demo/copyright", copyright),
        ("usr/share/metainfo/com.example.demo.metainfo.xml", appstream),
        ("usr/lib/systemd/user/demo.service", unit),
        ("usr/share/doc/demo/extra/README.txt", extra_readme),
        ("usr/libexec/demo/demo-helper", helper_script),
    ];

    // 1. linux-dir contains every file at its explicit FHS destination.
    let linux_dir = out_dir.join("demo-bin-linux-x86_64");
    for (rel, bytes) in expected {
        assert_eq!(
            fs::read(linux_dir.join(rel)).expect("read linux-dir file"),
            *bytes,
            "linux-dir mismatch for {rel}"
        );
    }

    // 2. .tar.gz contains every file at <prefix>/<dst> and preserves executable mode on Unix.
    let tgz_art = outcome
        .receipt
        .artifacts
        .iter()
        .find(|a| a.format == BundleFormat::TarGz)
        .expect("tar.gz artifact");
    let tgz_entries =
        parse_tar_entries(&gunzip_bytes(&fs::read(&tgz_art.path).unwrap()).unwrap());
    for (rel, bytes) in expected {
        let want = format!("demo-bin-linux-x86_64/{rel}");
        let found = tgz_entries
            .iter()
            .find(|e| e.0 == want)
            .unwrap_or_else(|| panic!("tar.gz missing {want}"));
        assert_eq!(found.7.as_slice(), *bytes, "tar.gz bytes mismatch for {want}");
        #[cfg(unix)]
        if *rel == "usr/libexec/demo/demo-helper" {
            assert_eq!(found.1, 0o755, "tar.gz executable mode for {want}");
        } else {
            assert_eq!(found.1, 0o644, "tar.gz regular mode for {want}");
        }
    }

    // 3. .deb data.tar.gz contains every file at ./<dst> with preserved mode, and omits conffiles
    // when no etc/ files are staged.
    let deb_art = outcome
        .receipt
        .artifacts
        .iter()
        .find(|a| a.format == BundleFormat::Deb)
        .expect("deb artifact");
    let members = parse_ar_members(&fs::read(&deb_art.path).unwrap());
    let ctrl_member = members
        .iter()
        .find(|(name, _, _)| name == "control.tar.gz")
        .expect("control.tar.gz");
    let ctrl_entries = parse_tar_entries(&gunzip_bytes(&ctrl_member.2).unwrap());
    assert!(
        !ctrl_entries
            .iter()
            .any(|e| e.0.trim_start_matches("./") == "conffiles"),
        "deb without etc/ files should not emit conffiles"
    );
    let data_member = members
        .iter()
        .find(|(name, _, _)| name == "data.tar.gz")
        .expect("data.tar.gz");
    let deb_entries = parse_tar_entries(&gunzip_bytes(&data_member.2).unwrap());
    for (rel, bytes) in expected {
        let found = deb_entries
            .iter()
            .find(|e| e.0.trim_start_matches("./") == *rel)
            .unwrap_or_else(|| panic!("deb missing {rel}"));
        assert_eq!(found.7.as_slice(), *bytes, "deb bytes mismatch for {rel}");
        #[cfg(unix)]
        if *rel == "usr/libexec/demo/demo-helper" {
            assert_eq!(found.1, 0o755, "deb executable mode for {rel}");
        } else {
            assert_eq!(found.1, 0o644, "deb regular mode for {rel}");
        }
    }

    // 3b. Staging files under etc/ emits a sorted Debian conffiles member in control.tar.gz.
    fs::write(
        td.path().join("rune.toml"),
        "[bundle]\n\
         id = \"com.example.demo\"\n\
         [bundle.linux]\n\
         files = [\n\
           \"packaging/70-demo.rules:etc/udev/rules.d/70-demo.rules\",\n\
           \"packaging/copyright:etc/demo/demo.conf\",\n\
           \"packaging/demo.service:usr/lib/systemd/user/demo.service\",\n\
         ]\n",
    )
    .expect("write etc rune.toml");
    let etc_args = BundleArgs {
        out_dir: Some(td.path().join("out-etc")),
        formats: vec![BundleFormat::Deb],
        ..args.clone()
    };
    let etc_cfg =
        resolve_bundle_config_with_env(&etc_args, td.path(), &BundleEnv::default()).expect("etc");
    let etc_outcome = execute_bundle_for_host_with_options(
        &etc_cfg,
        BundleTargetOs::Linux,
        &AppImageOptions::default(),
    )
    .expect("bundle etc deb");
    let etc_members = parse_ar_members(&fs::read(&etc_outcome.receipt.artifacts[0].path).unwrap());
    let etc_ctrl = etc_members
        .iter()
        .find(|(name, _, _)| name == "control.tar.gz")
        .expect("etc control.tar.gz");
    let etc_ctrl_entries = parse_tar_entries(&gunzip_bytes(&etc_ctrl.2).unwrap());
    let conffiles = etc_ctrl_entries
        .iter()
        .find(|e| e.0.trim_start_matches("./") == "conffiles")
        .expect("deb with etc/ files must emit conffiles");
    assert_eq!(conffiles.1, 0o644);
    assert_eq!(
        String::from_utf8(conffiles.7.clone()).expect("utf8 conffiles"),
        "/etc/demo/demo.conf\n/etc/udev/rules.d/70-demo.rules\n"
    );

    // Restore full 6-entry rune.toml for the AppImage warning assertions below.
    fs::write(
        td.path().join("rune.toml"),
        "[bundle]\n\
         id = \"com.example.demo\"\n\
         [bundle.linux]\n\
         files = [\n\
           \"packaging/70-demo.rules:usr/lib/udev/rules.d/70-demo.rules\",\n\
           \"packaging/copyright:usr/share/doc/demo/copyright\",\n\
           \"packaging/com.example.demo.metainfo.xml:usr/share/metainfo/com.example.demo.metainfo.xml\",\n\
           \"packaging/demo.service:usr/lib/systemd/user/demo.service\",\n\
           \"packaging/docs:usr/share/doc/demo/extra\",\n\
           \"packaging/demo-helper:usr/libexec/demo/demo-helper\",\n\
         ]\n",
    )
    .expect("restore rune.toml");

    // 4. AppImage warns clearly when [bundle.linux].files is configured, and AppDir stays valid.
    let ai_args = BundleArgs {
        formats: vec![BundleFormat::AppImage],
        ..args.clone()
    };
    let ai_cfg =
        resolve_bundle_config_with_env(&ai_args, td.path(), &BundleEnv::default()).expect("ai cfg");
    let warn = appimage_linux_files_warning(&ai_cfg).expect("expected AppImage warning");
    assert!(warn.contains("6 entries"), "got: {warn}");
    assert!(warn.contains("usr/lib/udev/rules.d/70-demo.rules"), "got: {warn}");
    assert!(warn.contains("(+3 more)"), "got: {warn}");
    assert!(warn.contains("AppImage cannot install system files"), "got: {warn}");

    let appdir = td.path().join("demo.AppDir");
    stage_appdir(&ai_cfg, &linux_dir, &appdir).expect("stage appdir");
    assert!(appdir.join("AppRun").is_file());
    assert!(appdir.join("usr/share/metainfo/com.example.demo.metainfo.xml").is_file());

    // Singular entry wording omits the `(+N more)` suffix, and non-Linux targets do not warn.
    fs::write(
        td.path().join("rune.toml"),
        "[bundle.linux]\nfiles = [\"packaging/70-demo.rules:usr/lib/udev/rules.d/70-demo.rules\"]\n",
    )
    .expect("write single file rune.toml");
    let one_ai_cfg =
        resolve_bundle_config_with_env(&ai_args, td.path(), &BundleEnv::default()).expect("one ai");
    let one_warn = appimage_linux_files_warning(&one_ai_cfg).expect("single AppImage warning");
    assert!(one_warn.contains("1 entry (usr/lib/udev/rules.d/70-demo.rules)"), "got: {one_warn}");
    assert!(!one_warn.contains("more)"), "got: {one_warn}");

    let mac_args = BundleArgs {
        target: Some("aarch64-apple-darwin".to_string()),
        formats: vec![BundleFormat::App],
        dry_run: true,
        ..BundleArgs::default()
    };
    let mac_cfg =
        resolve_bundle_config_with_env(&mac_args, td.path(), &BundleEnv::default()).expect("mac");
    assert_eq!(appimage_linux_files_warning(&mac_cfg), None);

    // 5. Default bundle without [bundle.linux].files emits no AppImage warning and no extra files.
    fs::remove_file(td.path().join("rune.toml")).expect("remove rune.toml");
    let plain_ai =
        resolve_bundle_config_with_env(&ai_args, td.path(), &BundleEnv::default()).expect("plain");
    assert_eq!(appimage_linux_files_warning(&plain_ai), None);
    let plain_dir_args = BundleArgs {
        out_dir: Some(td.path().join("out-plain")),
        formats: vec![BundleFormat::LinuxDir],
        ..args
    };
    let plain_cfg = resolve_bundle_config_with_env(&plain_dir_args, td.path(), &BundleEnv::default())
        .expect("plain dir cfg");
    let plain_dir = assemble_linux_dir(&plain_cfg, &fake_bin).expect("assemble plain");
    assert!(!plain_dir.join("usr/lib").exists());
}

#[test]
fn linux_files_reject_bad_specs_duplicates_collisions_and_symlinks() {
    let base = Path::new("project");
    for bad in [
        "",
        "   ",
        "packaging/70-demo.rules",
        "C:\\packaging\\70-demo.rules",
        ":usr/lib/udev/rules.d/70-demo.rules",
        "   :usr/lib/udev/rules.d/70-demo.rules",
        "packaging/70-demo.rules:",
        "packaging/70-demo.rules:   ",
        "packaging/70-demo.rules:/usr/lib/udev/rules.d/70-demo.rules",
        "packaging/70-demo.rules:\\usr\\lib\\udev\\rules.d\\70-demo.rules",
        "packaging/70-demo.rules:../../lib/udev/rules.d/70-demo.rules",
        "packaging/70-demo.rules:usr/lib/../../etc/passwd",
        "packaging/70-demo.rules:C:\\etc\\passwd",
        "packaging/70-demo.rules:C:/etc/passwd",
        "packaging/70-demo.rules:usr/lib/foo\nbar",
        "packaging/70-demo.rules:usr/lib/foo\0bar",
        "packaging/70-demo.rules:.",
    ] {
        assert!(
            parse_linux_file_spec(bad, base).is_err(),
            "expected rejection for linux.files spec {bad:?}"
        );
    }

    assert!(
        validate_linux_files(&[ResourceEntry {
            src: PathBuf::from("a.rules"),
            dst: "C:foo".to_string(),
        }])
        .is_err()
    );

    // Duplicate normalized destinations (including `./` and `\` spelling variants) are rejected.
    let dup = vec![
        ResourceEntry {
            src: PathBuf::from("a.rules"),
            dst: "usr/lib/udev/rules.d/70-demo.rules".to_string(),
        },
        ResourceEntry {
            src: PathBuf::from("b.rules"),
            dst: "usr\\lib\\udev\\rules.d\\.\\70-demo.rules".to_string(),
        },
    ];
    assert!(validate_linux_files(&dup).is_err());

    let td = temp_dir("reject-stage");
    write_minimal_crate(td.path());
    let fake_bin = td.path().join("demo");
    fs::write(&fake_bin, b"\x7fELF-fake").expect("write fake bin");
    let src_file = td.path().join("payload.txt");
    fs::write(&src_file, b"payload").expect("write payload");

    let args = BundleArgs {
        target: Some("x86_64-unknown-linux-gnu".to_string()),
        bin_path: Some(fake_bin.clone()),
        out_dir: Some(td.path().join("out")),
        formats: vec![BundleFormat::LinuxDir],
        ..BundleArgs::default()
    };

    // Direct mutation of ResolvedBundleConfig still cannot traverse outside linux_dir,
    // including in `--dry-run`.
    let mut mutated =
        resolve_bundle_config_with_env(&args, td.path(), &BundleEnv::default()).expect("cfg");
    mutated.linux.files.push(ResourceEntry {
        src: src_file.clone(),
        dst: "../escape.txt".to_string(),
    });
    assert!(assemble_linux_dir(&mutated, &fake_bin).is_err());
    let mut mutated_dry = mutated.clone();
    mutated_dry.dry_run = true;
    assert!(
        execute_bundle_for_host_with_options(
            &mutated_dry,
            BundleTargetOs::Linux,
            &AppImageOptions::default(),
        )
        .is_err()
    );

    // Colliding with usr/bin/<bin>, the generated .desktop file, or a staged resource is rejected.
    let res_args = BundleArgs {
        resources: vec![format!("{}:data/info.txt", src_file.display())],
        ..args.clone()
    };
    for collision in [
        "usr/bin/demo",
        "usr/bin/demo/extra",
        "usr/share/applications/dev.rune.demo.desktop",
        "usr/share/demo/data/info.txt",
    ] {
        let mut cfg =
            resolve_bundle_config_with_env(&res_args, td.path(), &BundleEnv::default())
                .expect("cfg");
        cfg.linux.files.push(ResourceEntry {
            src: src_file.clone(),
            dst: collision.to_string(),
        });
        let err = assemble_linux_dir(&cfg, &fake_bin).unwrap_err();
        assert_eq!(err.exit_code, 2, "expected usage error for {collision}");
        assert!(
            err.message.contains("conflicts"),
            "expected conflict error for {collision}, got: {}",
            err.message
        );
    }

    // Parent/child file-vs-directory conflicts report CliError::usage in both entry orderings.
    for pair in [
        ["usr/share/doc/demo", "usr/share/doc/demo/copyright"],
        ["usr/share/doc/demo/copyright", "usr/share/doc/demo"],
    ] {
        let mut cfg =
            resolve_bundle_config_with_env(&args, td.path(), &BundleEnv::default()).expect("cfg");
        for dst in pair {
            cfg.linux.files.push(ResourceEntry {
                src: src_file.clone(),
                dst: dst.to_string(),
            });
        }
        let err = assemble_linux_dir(&cfg, &fake_bin).unwrap_err();
        assert_eq!(err.exit_code, 2, "expected usage error for {pair:?}");
        assert!(
            err.message.contains("conflicts"),
            "expected conflict error for {pair:?}, got: {}",
            err.message
        );
    }

    // Colliding with a directory entry whose child or ancestor hits an existing bundled file is rejected.
    let dir_src = td.path().join("bin-override");
    fs::create_dir_all(&dir_src).expect("mkdir bin-override");
    fs::write(dir_src.join("demo"), b"evil").expect("write evil demo");
    let mut dir_collision_cfg =
        resolve_bundle_config_with_env(&args, td.path(), &BundleEnv::default()).expect("cfg");
    dir_collision_cfg.linux.files.push(ResourceEntry {
        src: dir_src.clone(),
        dst: "usr/bin".to_string(),
    });
    let dir_err = assemble_linux_dir(&dir_collision_cfg, &fake_bin).unwrap_err();
    assert_eq!(dir_err.exit_code, 2);
    assert!(dir_err.message.contains("conflicts"), "got: {}", dir_err.message);

    let mut dir_ancestor_cfg =
        resolve_bundle_config_with_env(&args, td.path(), &BundleEnv::default()).expect("cfg");
    dir_ancestor_cfg.linux.files.push(ResourceEntry {
        src: dir_src,
        dst: "usr/bin/demo/sub".to_string(),
    });
    let anc_err = assemble_linux_dir(&dir_ancestor_cfg, &fake_bin).unwrap_err();
    assert_eq!(anc_err.exit_code, 2);
    assert!(anc_err.message.contains("conflicts"), "got: {}", anc_err.message);

    let sub_dir_src = td.path().join("bin-subdir-override");
    fs::create_dir_all(sub_dir_src.join("demo")).expect("mkdir demo subdir");
    let mut sub_dir_cfg =
        resolve_bundle_config_with_env(&args, td.path(), &BundleEnv::default()).expect("cfg");
    sub_dir_cfg.linux.files.push(ResourceEntry {
        src: sub_dir_src,
        dst: "usr/bin".to_string(),
    });
    let sub_err = assemble_linux_dir(&sub_dir_cfg, &fake_bin).unwrap_err();
    assert_eq!(sub_err.exit_code, 2);
    assert!(sub_err.message.contains("conflicts"), "got: {}", sub_err.message);

    // Missing source file is rejected.
    let mut missing_cfg =
        resolve_bundle_config_with_env(&args, td.path(), &BundleEnv::default()).expect("cfg");
    missing_cfg.linux.files.push(ResourceEntry {
        src: td.path().join("does-not-exist.rules"),
        dst: "usr/lib/udev/rules.d/70-demo.rules".to_string(),
    });
    assert!(assemble_linux_dir(&missing_cfg, &fake_bin).is_err());

    // Symlink source files and unsafe Unix directory child names are rejected.
    #[cfg(unix)]
    {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt as _;

        let link = td.path().join("link.rules");
        std::os::unix::fs::symlink(&src_file, &link).expect("symlink");
        let mut link_cfg =
            resolve_bundle_config_with_env(&args, td.path(), &BundleEnv::default()).expect("cfg");
        link_cfg.linux.files.push(ResourceEntry {
            src: link,
            dst: "usr/lib/udev/rules.d/70-demo.rules".to_string(),
        });
        assert!(assemble_linux_dir(&link_cfg, &fake_bin).is_err());

        // Directory child containing newline cannot inject extra Debian conffiles lines.
        let nl_dir = td.path().join("nl-etc");
        fs::create_dir_all(&nl_dir).expect("mkdir nl-etc");
        fs::write(nl_dir.join("foo\netc_passwd"), b"x").expect("write nl file");
        let mut nl_cfg =
            resolve_bundle_config_with_env(&args, td.path(), &BundleEnv::default()).expect("cfg");
        nl_cfg.linux.files.push(ResourceEntry {
            src: nl_dir,
            dst: "etc/demo".to_string(),
        });
        assert!(assemble_linux_dir(&nl_cfg, &fake_bin).is_err());

        // Direct build_linux_deb also rejects newline paths in etc/ before writing conffiles.
        let crafted_linux_dir = td.path().join("crafted-linux-dir");
        fs::create_dir_all(crafted_linux_dir.join("usr/bin")).expect("mkdir usr/bin");
        fs::create_dir_all(crafted_linux_dir.join("etc/demo")).expect("mkdir etc/demo");
        fs::write(crafted_linux_dir.join("usr/bin/demo"), b"\x7fELF").expect("write bin");
        fs::write(crafted_linux_dir.join("etc/demo/foo\netc_passwd"), b"x").expect("write nl etc");
        let deb_args = BundleArgs {
            out_dir: Some(td.path().join("out-crafted-deb")),
            formats: vec![BundleFormat::Deb],
            ..args.clone()
        };
        let deb_cfg =
            resolve_bundle_config_with_env(&deb_args, td.path(), &BundleEnv::default())
                .expect("deb cfg");
        fs::create_dir_all(&deb_cfg.out_dir).expect("mkdir deb out");
        assert!(build_linux_deb(&deb_cfg, &crafted_linux_dir).is_err());

        // Directory child containing literal `\` cannot spoof a POSIX path separator in archives.
        let bs_dir = td.path().join("bs-dir");
        fs::create_dir_all(&bs_dir).expect("mkdir bs-dir");
        fs::write(bs_dir.join("bin\\demo"), b"evil").expect("write backslash file");
        let mut bs_cfg =
            resolve_bundle_config_with_env(&args, td.path(), &BundleEnv::default()).expect("cfg");
        bs_cfg.linux.files.push(ResourceEntry {
            src: bs_dir,
            dst: "usr".to_string(),
        });
        let bs_err = assemble_linux_dir(&bs_cfg, &fake_bin).unwrap_err();
        assert_eq!(bs_err.exit_code, 2);

        // Directory child with non-UTF-8 bytes is rejected.
        let raw_dir = td.path().join("non-utf8-dir");
        fs::create_dir_all(&raw_dir).expect("mkdir non-utf8-dir");
        fs::write(raw_dir.join(OsString::from_vec(vec![b'b', 0xff, b'd'])), b"x")
            .expect("write non-utf8 file");
        let mut raw_cfg =
            resolve_bundle_config_with_env(&args, td.path(), &BundleEnv::default()).expect("cfg");
        raw_cfg.linux.files.push(ResourceEntry {
            src: raw_dir,
            dst: "usr/share/doc/demo".to_string(),
        });
        let raw_err = assemble_linux_dir(&raw_cfg, &fake_bin).unwrap_err();
        assert_eq!(raw_err.exit_code, 2);
    }
}
