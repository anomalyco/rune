//! Cross-platform unit tests for [`MacCertificate`] and [`MacTeamPolicy`] (wire JSON compatibility,
//! validation, designated requirement generation, `-R=` argument assembly, `team_of` membership,
//! and Gatekeeper default resolution), plus macOS real-`codesign` verification checks.

#![forbid(unsafe_code)]

use crate::trust::{
    MacCertificate, MacTeamPolicy, SignatureMode, TrustPolicy, build_certificate_requirement,
};
use crate::{MacCertificate as RootMacCertificate, MacTeamPolicy as RootMacTeamPolicy};

#[test]
fn crate_root_reexports_match_trust_types() {
    let cert: RootMacCertificate = MacCertificate::AppleDevelopment;
    let policy: RootMacTeamPolicy = MacTeamPolicy::apple_development("5NZ4Q7NXJ4");
    assert_eq!(
        policy,
        MacTeamPolicy::WithCertificate {
            teams: vec!["5NZ4Q7NXJ4".to_owned()],
            certificate: cert,
        }
    );
}

#[test]
fn json_preserves_legacy_wire_format_and_roundtrips_new_variants() {
    // Legacy variants must preserve their exact wire JSON shapes.
    assert_eq!(
        crate::json::to_string(&MacTeamPolicy::Disabled).unwrap(),
        "\"Disabled\""
    );
    assert_eq!(
        crate::json::from_str::<MacTeamPolicy>("\"Disabled\"").unwrap(),
        MacTeamPolicy::Disabled
    );

    let team_id = MacTeamPolicy::TeamId("5NZ4Q7NXJ4".to_owned());
    assert_eq!(
        crate::json::to_string(&team_id).unwrap(),
        "{\"TeamId\":\"5NZ4Q7NXJ4\"}"
    );
    assert_eq!(
        crate::json::from_str::<MacTeamPolicy>("{\"TeamId\":\"5NZ4Q7NXJ4\"}").unwrap(),
        team_id
    );

    let any_of = MacTeamPolicy::AnyOf(vec!["5NZ4Q7NXJ4".to_owned(), "9BNSXJN65R".to_owned()]);
    assert_eq!(
        crate::json::to_string(&any_of).unwrap(),
        "{\"AnyOf\":[\"5NZ4Q7NXJ4\",\"9BNSXJN65R\"]}"
    );
    assert_eq!(
        crate::json::from_str::<MacTeamPolicy>("{\"AnyOf\":[\"5NZ4Q7NXJ4\",\"9BNSXJN65R\"]}")
            .unwrap(),
        any_of
    );

    // MacCertificate kebab-case wire format and default.
    assert_eq!(MacCertificate::default(), MacCertificate::DeveloperId);
    for (variant, expected) in [
        (MacCertificate::DeveloperId, "\"developer-id\""),
        (MacCertificate::AppleDevelopment, "\"apple-development\""),
        (MacCertificate::AnyApple, "\"any-apple\""),
    ] {
        assert_eq!(crate::json::to_string(&variant).unwrap(), expected);
        assert_eq!(
            crate::json::from_str::<MacCertificate>(expected).unwrap(),
            variant
        );
    }

    // WithCertificate round-trip and default certificate fallback.
    let dev = MacTeamPolicy::apple_development("5NZ4Q7NXJ4");
    let dev_json = crate::json::to_string(&dev).unwrap();
    assert_eq!(
        dev_json,
        "{\"WithCertificate\":{\"teams\":[\"5NZ4Q7NXJ4\"],\"certificate\":\"apple-development\"}}"
    );
    assert_eq!(
        crate::json::from_str::<MacTeamPolicy>(&dev_json).unwrap(),
        dev
    );

    let defaulted: MacTeamPolicy =
        crate::json::from_str("{\"WithCertificate\":{\"teams\":[\"5NZ4Q7NXJ4\"]}}").unwrap();
    assert_eq!(
        defaulted,
        MacTeamPolicy::with_certificate(["5NZ4Q7NXJ4"], MacCertificate::DeveloperId)
    );

    // Requirement round-trip inside TrustPolicy.
    let trust = TrustPolicy {
        signature_mode: SignatureMode::Required,
        mac_team: MacTeamPolicy::requirement(
            ["5NZ4Q7NXJ4", "9BNSXJN65R"],
            "anchor apple generic and identifier \"com.example.app\"",
        ),
        ..TrustPolicy::default()
    };
    let trust_json = crate::json::to_string(&trust).unwrap();
    assert_eq!(
        crate::json::from_str::<TrustPolicy>(&trust_json).unwrap(),
        trust
    );
}

#[test]
fn designated_requirement_generation_covers_all_certificate_variants() {
    let dev_id_single = build_certificate_requirement(
        "com.example.app",
        &["5NZ4Q7NXJ4"],
        MacCertificate::DeveloperId,
        false,
    );
    assert_eq!(
        dev_id_single,
        "anchor apple generic and identifier \"com.example.app\" and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = \"5NZ4Q7NXJ4\""
    );

    let dev_id_notarized = build_certificate_requirement(
        "com.example.app",
        &["5NZ4Q7NXJ4", "9BNSXJN65R"],
        MacCertificate::DeveloperId,
        true,
    );
    assert_eq!(
        dev_id_notarized,
        "anchor apple generic and identifier \"com.example.app\" and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and (certificate leaf[subject.OU] = \"5NZ4Q7NXJ4\" or certificate leaf[subject.OU] = \"9BNSXJN65R\") and notarized"
    );

    let apple_dev_single = build_certificate_requirement(
        "com.example.dev",
        &["5NZ4Q7NXJ4"],
        MacCertificate::AppleDevelopment,
        false,
    );
    assert_eq!(
        apple_dev_single,
        "anchor apple generic and identifier \"com.example.dev\" and certificate 1[field.1.2.840.113635.100.6.2.1] exists and certificate leaf[field.1.2.840.113635.100.6.1.12] exists and certificate leaf[subject.OU] = \"5NZ4Q7NXJ4\""
    );

    let apple_dev_multi = build_certificate_requirement(
        "com.example.dev",
        &["5NZ4Q7NXJ4", "9BNSXJN65R"],
        MacCertificate::AppleDevelopment,
        false,
    );
    assert_eq!(
        apple_dev_multi,
        "anchor apple generic and identifier \"com.example.dev\" and certificate 1[field.1.2.840.113635.100.6.2.1] exists and certificate leaf[field.1.2.840.113635.100.6.1.12] exists and (certificate leaf[subject.OU] = \"5NZ4Q7NXJ4\" or certificate leaf[subject.OU] = \"9BNSXJN65R\")"
    );

    let any_apple_single = build_certificate_requirement(
        "com.example.any",
        &["5NZ4Q7NXJ4"],
        MacCertificate::AnyApple,
        false,
    );
    assert_eq!(
        any_apple_single,
        "anchor apple generic and identifier \"com.example.any\" and certificate leaf[subject.OU] = \"5NZ4Q7NXJ4\""
    );

    let any_apple_notarized = build_certificate_requirement(
        "com.example.any",
        &["5NZ4Q7NXJ4", "9BNSXJN65R"],
        MacCertificate::AnyApple,
        true,
    );
    assert_eq!(
        any_apple_notarized,
        "anchor apple generic and identifier \"com.example.any\" and (certificate leaf[subject.OU] = \"5NZ4Q7NXJ4\" or certificate leaf[subject.OU] = \"9BNSXJN65R\") and notarized"
    );

    // Legacy TeamId and AnyOf map identically to DeveloperId.
    let legacy_single_policy = MacTeamPolicy::TeamId("5NZ4Q7NXJ4".to_owned());
    let legacy_single = legacy_single_policy
        .codesign_plan("com.example.app", false)
        .unwrap();
    let cert_single_policy =
        MacTeamPolicy::with_certificate(["5NZ4Q7NXJ4"], MacCertificate::DeveloperId);
    let cert_single = cert_single_policy
        .codesign_plan("com.example.app", false)
        .unwrap();
    assert_eq!(legacy_single, cert_single);

    let legacy_multi_policy =
        MacTeamPolicy::AnyOf(vec!["5NZ4Q7NXJ4".to_owned(), "9BNSXJN65R".to_owned()]);
    let legacy_multi = legacy_multi_policy
        .codesign_plan("com.example.app", true)
        .unwrap();
    let cert_multi_policy =
        MacTeamPolicy::with_certificate(["5NZ4Q7NXJ4", "9BNSXJN65R"], MacCertificate::DeveloperId);
    let cert_multi = cert_multi_policy
        .codesign_plan("com.example.app", true)
        .unwrap();
    assert_eq!(legacy_multi, cert_multi);
}

#[test]
fn codesign_args_assemble_custom_requirement_verbatim_and_omit_for_disabled() {
    let disabled_policy = MacTeamPolicy::Disabled;
    let disabled = disabled_policy
        .codesign_plan("com.example.app", false)
        .unwrap();
    assert_eq!(
        disabled.codesign_verify_args(),
        vec!["--verify", "--strict", "--deep"]
    );

    let raw_req = "(anchor apple generic and identifier \"com.example.custom\") or certificate leaf[subject.CN] = \"Internal\"";
    let custom = MacTeamPolicy::requirement([" 5NZ4Q7NXJ4 "], raw_req);

    // Verbatim even when notarized/check_gatekeeper is true.
    for notarized in [false, true] {
        let plan = custom.codesign_plan("com.example.app", notarized).unwrap();
        assert_eq!(plan.allowed_teams, vec!["5NZ4Q7NXJ4"]);
        assert_eq!(
            plan.codesign_verify_args(),
            vec![
                "--verify".to_owned(),
                "--strict".to_owned(),
                "--deep".to_owned(),
                format!("-R={raw_req}"),
            ]
        );
    }

    let dev_policy = MacTeamPolicy::apple_development(" 5NZ4Q7NXJ4 ");
    let dev = dev_policy.codesign_plan("com.example.dev", false).unwrap();
    assert_eq!(dev.allowed_teams, vec!["5NZ4Q7NXJ4"]);
    assert_eq!(
        dev.codesign_verify_args(),
        vec![
            "--verify".to_owned(),
            "--strict".to_owned(),
            "--deep".to_owned(),
            "-R=anchor apple generic and identifier \"com.example.dev\" and certificate 1[field.1.2.840.113635.100.6.2.1] exists and certificate leaf[field.1.2.840.113635.100.6.1.12] exists and certificate leaf[subject.OU] = \"5NZ4Q7NXJ4\"".to_owned(),
        ]
    );
}

#[test]
fn rejects_empty_teams_whitespace_teams_and_empty_requirements() {
    let invalid_policies = [
        MacTeamPolicy::TeamId(String::new()),
        MacTeamPolicy::TeamId("   \t ".to_owned()),
        MacTeamPolicy::AnyOf(Vec::new()),
        MacTeamPolicy::AnyOf(vec!["5NZ4Q7NXJ4".to_owned(), "  ".to_owned()]),
        MacTeamPolicy::with_certificate(Vec::<String>::new(), MacCertificate::DeveloperId),
        MacTeamPolicy::with_certificate(Vec::<String>::new(), MacCertificate::AppleDevelopment),
        MacTeamPolicy::with_certificate([""], MacCertificate::AnyApple),
        MacTeamPolicy::with_certificate(["5NZ4Q7NXJ4", " \n "], MacCertificate::AppleDevelopment),
        MacTeamPolicy::requirement(Vec::<String>::new(), "anchor apple generic"),
        MacTeamPolicy::requirement(["   "], "anchor apple generic"),
        MacTeamPolicy::requirement(["5NZ4Q7NXJ4", ""], "anchor apple generic"),
        MacTeamPolicy::requirement(["5NZ4Q7NXJ4"], ""),
        MacTeamPolicy::requirement(["5NZ4Q7NXJ4"], "   \t\n  "),
    ];

    for policy in &invalid_policies {
        assert!(
            policy.validate().is_err(),
            "validate() must reject invalid policy {policy:?}"
        );
        assert!(
            policy.codesign_plan("com.example.app", false).is_err(),
            "codesign_plan() must reject invalid policy {policy:?}"
        );
    }

    let valid_policies = [
        MacTeamPolicy::Disabled,
        MacTeamPolicy::TeamId(" 5NZ4Q7NXJ4 ".to_owned()),
        MacTeamPolicy::AnyOf(vec!["5NZ4Q7NXJ4".to_owned()]),
        MacTeamPolicy::apple_development("5NZ4Q7NXJ4"),
        MacTeamPolicy::with_certificate(["5NZ4Q7NXJ4", "9BNSXJN65R"], MacCertificate::AnyApple),
        MacTeamPolicy::requirement(["5NZ4Q7NXJ4"], "anchor apple generic"),
    ];
    for policy in &valid_policies {
        assert!(
            policy.validate().is_ok(),
            "validate() should accept valid policy {policy:?}"
        );
    }
}

#[test]
fn team_membership_enforced_for_all_active_policies() {
    let disabled_policy = MacTeamPolicy::Disabled;
    let disabled = disabled_policy
        .codesign_plan("com.example.app", false)
        .unwrap();
    assert!(disabled.check_team_membership(None).is_ok());
    assert!(disabled.check_team_membership(Some("ANYTEAM123")).is_ok());

    for policy in [
        MacTeamPolicy::TeamId(" 5NZ4Q7NXJ4 ".to_owned()),
        MacTeamPolicy::apple_development(" 5NZ4Q7NXJ4 "),
        MacTeamPolicy::with_certificate(["5NZ4Q7NXJ4"], MacCertificate::AnyApple),
        MacTeamPolicy::requirement(["5NZ4Q7NXJ4"], "anchor apple generic"),
    ] {
        let plan = policy.codesign_plan("com.example.app", false).unwrap();
        assert!(plan.check_team_membership(Some("5NZ4Q7NXJ4")).is_ok());
        assert!(plan.check_team_membership(Some("9BNSXJN65R")).is_err());
        assert!(plan.check_team_membership(None).is_err());
    }

    let multi_policy =
        MacTeamPolicy::requirement([" 5NZ4Q7NXJ4 ", "9BNSXJN65R"], "anchor apple generic");
    let multi = multi_policy
        .codesign_plan("com.example.app", false)
        .unwrap();
    assert!(multi.check_team_membership(Some("5NZ4Q7NXJ4")).is_ok());
    assert!(multi.check_team_membership(Some("9BNSXJN65R")).is_ok());
    assert!(multi.check_team_membership(Some("WRONGTEAM0")).is_err());
    assert!(multi.check_team_membership(None).is_err());
}

#[test]
fn gatekeeper_defaults_and_explicit_overrides() {
    let dev_id_policies = [
        MacTeamPolicy::TeamId("5NZ4Q7NXJ4".to_owned()),
        MacTeamPolicy::AnyOf(vec!["5NZ4Q7NXJ4".to_owned()]),
        MacTeamPolicy::with_certificate(["5NZ4Q7NXJ4"], MacCertificate::DeveloperId),
    ];
    for policy in &dev_id_policies {
        assert!(policy.enforces_gatekeeper_by_default());
        assert!(policy.should_check_gatekeeper(None, false));
        assert!(!policy.should_check_gatekeeper(None, true));
        assert!(!policy.should_check_gatekeeper(Some(false), false));
        assert!(policy.should_check_gatekeeper(Some(true), true));
    }

    let non_gatekeeper_by_default = [
        MacTeamPolicy::Disabled,
        MacTeamPolicy::apple_development("5NZ4Q7NXJ4"),
        MacTeamPolicy::with_certificate(["5NZ4Q7NXJ4"], MacCertificate::AnyApple),
        MacTeamPolicy::requirement(["5NZ4Q7NXJ4"], "anchor apple generic"),
    ];
    for policy in &non_gatekeeper_by_default {
        assert!(!policy.enforces_gatekeeper_by_default());
        assert!(!policy.should_check_gatekeeper(None, false));
        assert!(!policy.should_check_gatekeeper(None, true));
        assert!(!policy.should_check_gatekeeper(Some(false), false));
        assert!(policy.should_check_gatekeeper(Some(true), false));
        assert!(policy.should_check_gatekeeper(Some(true), true));
    }
}

#[cfg(all(target_os = "macos", feature = "in-app"))]
mod macos_verify_tests {
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};

    use crate::macos::bundle::verify_bundle;
    use crate::trust::{MacCertificate, MacTeamPolicy};

    fn tmp_dir(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "rune-upd-mac-cert-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn build_adhoc_app(app_dir: &Path, bundle_id: &str) {
        let macos_dir = app_dir.join("Contents/MacOS");
        std::fs::create_dir_all(&macos_dir).unwrap();
        let plist = format!(
            concat!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
                "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" ",
                "\"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
                "<plist version=\"1.0\"><dict>",
                "<key>CFBundleIdentifier</key><string>{bundle_id}</string>",
                "<key>CFBundleName</key><string>CertProbe</string>",
                "<key>CFBundleExecutable</key><string>CertProbe</string>",
                "<key>CFBundleShortVersionString</key><string>1.0.0</string>",
                "<key>CFBundlePackageType</key><string>APPL</string>",
                "</dict></plist>\n"
            ),
            bundle_id = bundle_id,
        );
        std::fs::write(app_dir.join("Contents/Info.plist"), plist).unwrap();
        let exe = macos_dir.join("CertProbe");
        std::fs::copy("/usr/bin/true", &exe).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let status = Command::new("/usr/bin/codesign")
            .args(["--force", "--deep", "--sign", "-"])
            .arg(app_dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "codesign ad-hoc signing failed");
    }

    #[test]
    fn verify_bundle_enforces_bundle_id_custom_requirement_and_team_membership() {
        let root = tmp_dir("verify");
        let app = root.join("CertProbe.app");
        let bundle_id = "com.example.certprobe";
        build_adhoc_app(&app, bundle_id);

        // Invalid policy fails closed before touching codesign.
        let empty_teams = MacTeamPolicy::requirement(
            Vec::<String>::new(),
            "identifier \"com.example.certprobe\"",
        );
        assert!(verify_bundle(&app, bundle_id, &empty_teams, false).is_err());

        let empty_req = MacTeamPolicy::requirement(["5NZ4Q7NXJ4"], "   ");
        assert!(verify_bundle(&app, bundle_id, &empty_req, false).is_err());

        // Custom requirement matches ad-hoc bundle's identifier so `codesign -R=...` succeeds,
        // proving post-verify `team_of(app)` membership still rejects the unsigned Team ID.
        let custom_matching_req =
            MacTeamPolicy::requirement(["5NZ4Q7NXJ4"], format!("identifier \"{bundle_id}\""));
        let err = verify_bundle(&app, bundle_id, &custom_matching_req, false)
            .expect_err("ad-hoc bundle lacks TeamIdentifier and must fail team_of check");
        assert!(
            err.contains("update signing team"),
            "expected post-verify team_of rejection after codesign passed, got: {err}"
        );

        // Info.plist bundle ID equality is still enforced before codesign.
        let wrong_id_err = verify_bundle(&app, "com.example.other", &custom_matching_req, false)
            .expect_err("bundle ID mismatch must be rejected");
        assert!(
            wrong_id_err.contains("did not match com.example.other"),
            "expected bundle ID mismatch error, got: {wrong_id_err}"
        );

        // Custom requirement mismatch fails at codesign itself.
        let custom_mismatch_req =
            MacTeamPolicy::requirement(["5NZ4Q7NXJ4"], "identifier \"com.example.wrong\"");
        let cs_err = verify_bundle(&app, bundle_id, &custom_mismatch_req, false)
            .expect_err("non-matching custom requirement must fail codesign");
        assert!(
            cs_err.contains("update code signature verification failed"),
            "expected codesign rejection, got: {cs_err}"
        );

        // AppleDevelopment and AnyApple policies reject ad-hoc bundles.
        assert!(
            verify_bundle(
                &app,
                bundle_id,
                &MacTeamPolicy::apple_development("5NZ4Q7NXJ4"),
                false,
            )
            .is_err()
        );
        assert!(
            verify_bundle(
                &app,
                bundle_id,
                &MacTeamPolicy::with_certificate(["5NZ4Q7NXJ4"], MacCertificate::AnyApple),
                false,
            )
            .is_err()
        );

        std::fs::remove_dir_all(&root).ok();
    }
}
