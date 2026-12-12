//! APK alignment (`zipalign -P 16 4`) and signing (`keytool` / `apksigner`) helpers.

use std::ffi::OsString;
use std::path::Path;

use crate::CliError;
use crate::android::config::SigningConfig;
use crate::args::error_fmt;

pub const DEBUG_KEYSTORE_PASS: &str = "android";
pub const DEBUG_KEY_ALIAS: &str = "androiddebugkey";
pub const DEBUG_KEY_DNAME: &str = "CN=Rune Debug,O=Rune,C=US";
pub const APKSIGNER_KS_PASS_ENV: &str = "RUNE_APKSIGNER_KS_PASS";
pub const APKSIGNER_KEY_PASS_ENV: &str = "RUNE_APKSIGNER_KEY_PASS";

/// Arguments for `zipalign` enforcing 16 KiB page alignment for uncompressed `.so` files
/// and 4-byte alignment for other uncompressed entries (`resources.arsc`, `classes*.dex`).
pub fn zipalign_args(input_apk: &Path, output_apk: &Path) -> Vec<OsString> {
    vec![
        OsString::from("-f"),
        OsString::from("-P"),
        OsString::from("16"),
        OsString::from("4"),
        input_apk.as_os_str().to_os_string(),
        output_apk.as_os_str().to_os_string(),
    ]
}

/// Produces an actionable diagnostic when `zipalign -P 16 4` fails, explicitly flagging older
/// Android SDK Build-Tools that do not support `-P 16` page-size alignment.
pub fn diagnose_zipalign_failure(
    stderr: &str,
    stdout: &str,
    build_tools_version: &str,
) -> CliError {
    let combined = format!("{stderr}\n{stdout}");
    let lower = combined.to_ascii_lowercase();
    let lacks_page_flag = lower.contains("unknown option")
        || lower.contains("invalid option")
        || lower.contains("unrecognized option")
        || (lower.contains("zip alignment utility") && !combined.contains("-P <pagesize"));

    if lacks_page_flag {
        return error_fmt(format_args!(
            "Android SDK build-tools {build_tools_version} `zipalign` does not support `-P 16` (16 KiB page alignment required for Android 15+ devices). Install Android SDK Build-Tools 35.0.0 or newer (e.g. `sdkmanager \"build-tools;35.0.0\"`)."
        ));
    }

    let detail = if !stderr.trim().is_empty() {
        stderr.trim()
    } else if !stdout.trim().is_empty() {
        stdout.trim()
    } else {
        "non-zero exit status"
    };
    error_fmt(format_args!("zipalign failed: {detail}"))
}

/// Arguments for `keytool` to create a deterministic debug signing keystore.
pub fn keytool_debug_keystore_args(keystore: &Path) -> Vec<OsString> {
    vec![
        OsString::from("-genkeypair"),
        OsString::from("-noprompt"),
        OsString::from("-keystore"),
        keystore.as_os_str().to_os_string(),
        OsString::from("-storepass"),
        OsString::from(DEBUG_KEYSTORE_PASS),
        OsString::from("-keypass"),
        OsString::from(DEBUG_KEYSTORE_PASS),
        OsString::from("-alias"),
        OsString::from(DEBUG_KEY_ALIAS),
        OsString::from("-keyalg"),
        OsString::from("RSA"),
        OsString::from("-keysize"),
        OsString::from("2048"),
        OsString::from("-validity"),
        OsString::from("10000"),
        OsString::from("-dname"),
        OsString::from(DEBUG_KEY_DNAME),
    ]
}

/// Arguments and child-process environment variables for `apksigner sign`.
///
/// Secrets are passed exclusively via `env:<VAR>` so passwords never appear in argv or process lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApksignerInvocation {
    pub args: Vec<OsString>,
    pub env: Vec<(&'static str, String)>,
}

/// Builds the `apksigner sign` invocation for debug or release signing.
pub fn build_apksigner_invocation(
    signing: &SigningConfig,
    aligned_apk: &Path,
    output_apk: &Path,
) -> ApksignerInvocation {
    let (keystore, alias, store_pass, key_pass) = match signing {
        SigningConfig::Debug { keystore } => (
            keystore.as_path(),
            DEBUG_KEY_ALIAS,
            DEBUG_KEYSTORE_PASS.to_string(),
            DEBUG_KEYSTORE_PASS.to_string(),
        ),
        SigningConfig::Release {
            keystore,
            store_pass,
            key_alias,
            key_pass,
        } => (
            keystore.as_path(),
            key_alias.as_str(),
            store_pass.clone(),
            key_pass.clone(),
        ),
    };

    let args = vec![
        OsString::from("sign"),
        OsString::from("--ks"),
        keystore.as_os_str().to_os_string(),
        OsString::from("--ks-key-alias"),
        OsString::from(alias),
        OsString::from("--ks-pass"),
        OsString::from(format!("env:{APKSIGNER_KS_PASS_ENV}")),
        OsString::from("--key-pass"),
        OsString::from(format!("env:{APKSIGNER_KEY_PASS_ENV}")),
        OsString::from("--out"),
        output_apk.as_os_str().to_os_string(),
        aligned_apk.as_os_str().to_os_string(),
    ];

    let env = vec![
        (APKSIGNER_KS_PASS_ENV, store_pass),
        (APKSIGNER_KEY_PASS_ENV, key_pass),
    ];

    ApksignerInvocation { args, env }
}