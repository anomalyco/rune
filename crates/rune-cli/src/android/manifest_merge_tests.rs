use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::android::libraries::stage_effective_manifest;
use crate::android::manifest::{
    ExtractNativeLibsPatch, ensure_extract_native_libs_true, parse_android_manifest,
};
use crate::android::manifest_merge::{merge_android_manifests, parse_aar_manifest_package};
use crate::config::strip_windows_verbatim;

static MERGE_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = MERGE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-cli-android-merge-{tag}-{}-{id}",
            std::process::id()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(strip_windows_verbatim(fs::canonicalize(&dir).unwrap_or(dir)))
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

#[test]
fn manifest_merge_merges_permissions_components_providers_queries_placeholders_and_tools() {
    let app_manifest = r#"<?xml version="1.0" encoding="utf-8"?>
<manifest xmlns:android="http://schemas.android.com/apk/res/android"
    xmlns:tools="http://schemas.android.com/tools"
    package="dev.example.hello">
    <uses-sdk android:minSdkVersion="26" />
    <uses-permission android:name="android.permission.INTERNET" />
    <uses-permission android:name="android.permission.UNWANTED" tools:node="remove" />
    <application android:label="Hello">
        <activity android:name="dev.rune.RuneActivity" android:exported="true">
            <intent-filter>
                <action android:name="android.intent.action.MAIN" />
                <category android:name="android.intent.category.LAUNCHER" />
            </intent-filter>
        </activity>
        <provider
            android:name="dev.rune.RuneClipboardProvider"
            android:authorities="${applicationId}.rune.clipboard"
            android:exported="false" />
        <meta-data android:name="com.vendor.api_key" android:value="app-override" />
    </application>
</manifest>"#;

    let lib1_manifest = r#"<?xml version="1.0" encoding="utf-8"?>
<manifest xmlns:android="http://schemas.android.com/apk/res/android"
    xmlns:tools="http://schemas.android.com/tools"
    package="androidx.browser">
    <uses-sdk android:minSdkVersion="19" />
    <uses-permission android:name="android.permission.INTERNET" />
    <uses-permission android:name="android.permission.ACCESS_NETWORK_STATE" />
    <uses-permission android:name="android.permission.UNWANTED" />
    <queries>
        <intent>
            <action android:name="android.support.customtabs.action.CustomTabsService" />
        </intent>
    </queries>
    <application android:debuggable="true" android:extractNativeLibs="false">
        <provider
            android:name="androidx.startup.InitializationProvider"
            android:authorities="${applicationId}.androidx-startup"
            android:exported="false"
            tools:node="merge">
            <meta-data android:name="androidx.browser.BrowserInit" android:value="androidx.startup" />
        </provider>
    </application>
</manifest>"#;

    let lib2_manifest = r#"<?xml version="1.0" encoding="utf-8"?>
<manifest xmlns:android="http://schemas.android.com/apk/res/android"
    xmlns:tools="http://schemas.android.com/tools"
    package="com.vendor.kit">
    <uses-sdk android:minSdkVersion="21" />
    <permission
        android:name="${applicationId}.DYNAMIC_RECEIVER_NOT_EXPORTED_PERMISSION"
        android:protectionLevel="signature" />
    <queries>
        <intent>
            <action android:name="android.support.customtabs.action.CustomTabsService" />
        </intent>
        <package android:name="com.vendor.helper" />
    </queries>
    <application>
        <activity android:name=".AuthActivity" android:exported="false" />
        <service android:name="PushService" android:exported="false" />
        <provider
            android:name="androidx.startup.InitializationProvider"
            android:authorities="${applicationId}.androidx-startup"
            android:exported="false"
            tools:node="merge">
            <meta-data android:name="com.vendor.kit.KitInit" android:value="androidx.startup" />
        </provider>
        <meta-data android:name="com.vendor.api_key" android:value="lib-default" />
        <meta-data android:name="com.vendor.version" android:value="3" />
    </application>
</manifest>"#;

    assert_eq!(
        parse_aar_manifest_package(lib2_manifest).unwrap().as_deref(),
        Some("com.vendor.kit")
    );

    let merged = merge_android_manifests(
        app_manifest,
        "dev.example.hello",
        26,
        &[
            ("browser.aar".to_string(), lib1_manifest.to_string()),
            ("kit.aar".to_string(), lib2_manifest.to_string()),
        ],
    )
    .unwrap();

    // Resulting manifest remains valid for Rune's manifest parser and extractNativeLibs patcher.
    let parsed = parse_android_manifest(&merged).unwrap();
    assert_eq!(parsed.package, "dev.example.hello");
    assert_eq!(parsed.min_sdk, Some(26));
    assert_eq!(
        parsed.launcher_activity.as_deref(),
        Some("dev.rune.RuneActivity")
    );

    // Permissions merged & deduplicated; tools:node="remove" honored; tools:* stripped.
    assert_eq!(merged.matches("android.permission.INTERNET").count(), 1);
    assert!(merged.contains("android.permission.ACCESS_NETWORK_STATE"));
    assert!(!merged.contains("android.permission.UNWANTED"));
    assert!(!merged.contains("tools:node"));
    assert!(!merged.contains("xmlns:tools"));
    assert!(!merged.contains("android:debuggable"));

    // Placeholders expanded in both app and library entries.
    assert!(merged.contains("android:authorities=\"dev.example.hello.rune.clipboard\""));
    assert!(merged.contains("android:authorities=\"dev.example.hello.androidx-startup\""));
    assert!(
        merged.contains("android:name=\"dev.example.hello.DYNAMIC_RECEIVER_NOT_EXPORTED_PERMISSION\"")
    );

    // Relative component class names qualified against library package.
    assert!(merged.contains("android:name=\"com.vendor.kit.AuthActivity\""));
    assert!(merged.contains("android:name=\"com.vendor.kit.PushService\""));

    // androidx.startup.InitializationProvider merged once with BOTH meta-data initializers.
    assert_eq!(
        merged.matches("androidx.startup.InitializationProvider").count(),
        1
    );
    assert!(merged.contains("androidx.browser.BrowserInit"));
    assert!(merged.contains("com.vendor.kit.KitInit"));

    // App meta-data value wins over library; unique library meta-data added.
    assert!(merged.contains("android:value=\"app-override\""));
    assert!(!merged.contains("android:value=\"lib-default\""));
    assert!(merged.contains("android:name=\"com.vendor.version\""));

    // Queries merged and duplicate CustomTabs intent deduplicated.
    assert_eq!(
        merged.matches("android.support.customtabs.action.CustomTabsService").count(),
        1
    );
    assert!(merged.contains("com.vendor.helper"));

    // Library's ignored `extractNativeLibs="false"` must not block `--compress-native-libs`.
    let patched = ensure_extract_native_libs_true(&merged).unwrap();
    assert!(matches!(patched, ExtractNativeLibsPatch::Patched(_)));

    // Library minSdkVersion > app min_sdk fails unless overridden with tools:overrideLibrary.
    let high_sdk_lib = r#"<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="com.future.sdk">
        <uses-sdk android:minSdkVersion="31" />
    </manifest>"#;
    let err = merge_android_manifests(
        app_manifest,
        "dev.example.hello",
        26,
        &[("future.aar".to_string(), high_sdk_lib.to_string())],
    )
    .unwrap_err();
    assert!(
        err.message.contains("minSdkVersion=31") && err.message.contains("tools:overrideLibrary"),
        "{}",
        err.message
    );

    let app_with_override = app_manifest.replace(
        "<uses-sdk android:minSdkVersion=\"26\" />",
        "<uses-sdk android:minSdkVersion=\"26\" tools:overrideLibrary=\"com.future.sdk\" />",
    );
    merge_android_manifests(
        &app_with_override,
        "dev.example.hello",
        26,
        &[("future.aar".to_string(), high_sdk_lib.to_string())],
    )
    .unwrap();
}

#[test]
fn manifest_merge_fails_on_unresolved_placeholders_naming_library_and_placeholder() {
    let app_manifest = r#"<?xml version="1.0" encoding="utf-8"?>
<manifest xmlns:android="http://schemas.android.com/apk/res/android"
    xmlns:tools="http://schemas.android.com/tools"
    package="dev.example.hello">
    <application android:label="Hello" />
</manifest>"#;

    let appauth_manifest = r#"<?xml version="1.0" encoding="utf-8"?>
<manifest xmlns:android="http://schemas.android.com/apk/res/android"
    package="net.openid.appauth">
    <application>
        <activity
            android:name="net.openid.appauth.RedirectUriReceiverActivity"
            android:exported="true">
            <intent-filter>
                <action android:name="android.intent.action.VIEW" />
                <category android:name="android.intent.category.DEFAULT" />
                <category android:name="android.intent.category.BROWSABLE" />
                <data android:scheme="${appAuthRedirectScheme}" />
            </intent-filter>
        </activity>
    </application>
</manifest>"#;

    let err = merge_android_manifests(
        app_manifest,
        "dev.example.hello",
        26,
        &[("libs/appauth.aar".to_string(), appauth_manifest.to_string())],
    )
    .unwrap_err();
    assert!(
        err.message.contains("libs/appauth.aar")
            && err.message.contains("${appAuthRedirectScheme}"),
        "expected error naming library and placeholder, got: {}",
        err.message
    );

    // If the app explicitly removes the activity with tools:node="remove", the unused
    // placeholder does not block the merge.
    let app_suppressing = r#"<?xml version="1.0" encoding="utf-8"?>
<manifest xmlns:android="http://schemas.android.com/apk/res/android"
    xmlns:tools="http://schemas.android.com/tools"
    package="dev.example.hello">
    <application android:label="Hello">
        <activity
            android:name="net.openid.appauth.RedirectUriReceiverActivity"
            tools:node="remove" />
    </application>
</manifest>"#;
    let merged = merge_android_manifests(
        app_suppressing,
        "dev.example.hello",
        26,
        &[("libs/appauth.aar".to_string(), appauth_manifest.to_string())],
    )
    .unwrap();
    assert!(!merged.contains("RedirectUriReceiverActivity"));
    assert!(!merged.contains("${appAuthRedirectScheme}"));

    // Unresolved placeholder in the app's own manifest also fails closed.
    let app_with_unknown = r#"<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="dev.example.hello">
    <application android:label="${customAppLabel}" />
</manifest>"#;
    let err = merge_android_manifests(app_with_unknown, "dev.example.hello", 26, &[]).unwrap_err();
    assert!(
        err.message.contains("app AndroidManifest.xml")
            && err.message.contains("${customAppLabel}"),
        "unexpected error: {}",
        err.message
    );
}

#[test]
fn stage_effective_manifest_merges_aars_and_applies_compress_native_libs() {
    let tmp = TempDir::new("stage-manifest");
    let root = tmp.path();
    let app_manifest = root.join("AndroidManifest.xml");
    fs::write(
        &app_manifest,
        r#"<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="dev.example.app">
    <application android:label="App" />
</manifest>"#,
    )
    .unwrap();

    // Without AARs and without compress_native_libs, returns original path untouched.
    let unchanged = stage_effective_manifest(
        &app_manifest,
        "dev.example.app",
        26,
        false,
        None,
        &[],
        root,
    )
    .unwrap();
    assert_eq!(unchanged, app_manifest);

    // With AAR manifest + compress_native_libs, stages merged manifest with extractNativeLibs="true".
    let work = root.join("work");
    fs::create_dir_all(&work).unwrap();
    let aar_xml = r#"<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="com.kit">
    <uses-permission android:name="android.permission.CAMERA" />
</manifest>"#;
    let staged = stage_effective_manifest(
        &app_manifest,
        "dev.example.app",
        26,
        true,
        None,
        &[("kit.aar".to_string(), aar_xml.to_string())],
        &work,
    )
    .unwrap();
    assert_eq!(staged, work.join("AndroidManifest.xml"));
    let text = fs::read_to_string(&staged).unwrap();
    assert!(text.contains("android.permission.CAMERA"));
    assert!(text.contains("android:extractNativeLibs=\"true\""));
}

#[test]
fn manifest_merge_handles_scoped_xmlns_nested_remove_library_remove_and_permission_feature_bounds()
{
    // App declares unbounded BLUETOOTH, bounded WRITE_EXTERNAL_STORAGE (28), bounded READ_PHONE (28),
    // unbounded camera feature (implicit required="true"), and suppresses WorkManagerInitializer
    // inside androidx.startup.InitializationProvider using scoped `xmlns:tools` on `<provider>`.
    let app_manifest = r#"<?xml version="1.0" encoding="utf-8"?>
<manifest xmlns:android="http://schemas.android.com/apk/res/android"
    package="dev.example.hello">
    <uses-permission android:name="android.permission.BLUETOOTH" />
    <uses-permission android:name="android.permission.WRITE_EXTERNAL_STORAGE" android:maxSdkVersion="28" />
    <uses-permission android:name="android.permission.READ_PHONE_STATE" android:maxSdkVersion="28" />
    <uses-feature android:name="android.hardware.camera" />
    <application android:label="Hello&#10;World&#9;!">
        <provider
            xmlns:tools="http://schemas.android.com/tools"
            android:name="androidx.startup.InitializationProvider"
            android:authorities="${applicationId}.androidx-startup"
            android:exported="false"
            tools:node="merge">
            <meta-data
                android:name="androidx.work.WorkManagerInitializer"
                tools:node="remove" />
        </provider>
    </application>
</manifest>"#;

    // Higher-priority library declares scoped `xmlns:tools` on `<application>`, lifts a custom
    // `xmlns:custom`, removes `android.permission.LEGACY` and `com.low.LegacyService` for lower
    // libraries, widens WRITE_EXTERNAL_STORAGE to 30, widens READ_PHONE_STATE to unbounded,
    // tries to narrow BLUETOOTH to 30, and tries to downgrade camera feature to required="false".
    let lib_high = r#"<?xml version="1.0" encoding="utf-8"?>
<manifest xmlns:android="http://schemas.android.com/apk/res/android"
    package="com.high.lib">
    <uses-permission android:name="android.permission.BLUETOOTH" android:maxSdkVersion="30" />
    <uses-permission android:name="android.permission.WRITE_EXTERNAL_STORAGE" android:maxSdkVersion="30" />
    <uses-permission android:name="android.permission.READ_PHONE_STATE" />
    <uses-permission xmlns:t="http://schemas.android.com/tools" android:name="android.permission.LEGACY" t:node="remove" />
    <uses-feature android:name="android.hardware.camera" android:required="false" />
    <application xmlns:tools="http://schemas.android.com/tools" xmlns:custom="http://example.com/custom" custom:flag="1">
        <service android:name="com.low.LegacyService" tools:node="remove" />
        <provider
            android:name="androidx.startup.InitializationProvider"
            android:authorities="${applicationId}.androidx-startup"
            android:exported="false"
            tools:node="merge">
            <meta-data android:name="androidx.work.WorkManagerInitializer" android:value="androidx.startup" />
            <meta-data android:name="com.high.KeepInitializer" android:value="androidx.startup" />
        </provider>
    </application>
</manifest>"#;

    // Lower-priority library tries to re-add LEGACY permission and LegacyService.
    let lib_low = r#"<?xml version="1.0" encoding="utf-8"?>
<manifest xmlns:android="http://schemas.android.com/apk/res/android"
    package="com.low">
    <uses-permission android:name="android.permission.LEGACY" />
    <application>
        <service android:name=".LegacyService" android:exported="false" />
    </application>
</manifest>"#;

    let merged = merge_android_manifests(
        app_manifest,
        "dev.example.hello",
        26,
        &[
            ("high.aar".to_string(), lib_high.to_string()),
            ("low.aar".to_string(), lib_low.to_string()),
        ],
    )
    .unwrap();

    // Scoped xmlns:tools stripped everywhere (no unbound `tools:` or `t:` prefixes left behind).
    assert!(!merged.contains("tools:"));
    assert!(!merged.contains("t:node"));
    assert!(!merged.contains("http://schemas.android.com/tools"));

    // Custom namespace from library `<application>` lifted onto `<manifest>` so `custom:flag` stays valid.
    assert!(merged.contains("xmlns:custom=\"http://example.com/custom\""));
    assert!(merged.contains("custom:flag=\"1\""));

    // Nested tools:node="remove" suppressed WorkManagerInitializer while keeping KeepInitializer.
    assert!(!merged.contains("androidx.work.WorkManagerInitializer"));
    assert!(merged.contains("com.high.KeepInitializer"));

    // Higher-priority library tools:node="remove" stopped lower-priority library from re-adding.
    assert!(!merged.contains("android.permission.LEGACY"));
    assert!(!merged.contains("com.low.LegacyService"));

    // Permission maxSdkVersion widened properly:
    // - BLUETOOTH stays unbounded (no maxSdkVersion="30")
    // - WRITE_EXTERNAL_STORAGE widens from 28 to 30
    // - READ_PHONE_STATE widens from 28 to unbounded
    let bt_line = merged
        .lines()
        .find(|l| l.contains("android.permission.BLUETOOTH"))
        .unwrap();
    assert!(!bt_line.contains("maxSdkVersion"), "{bt_line}");
    let write_line = merged
        .lines()
        .find(|l| l.contains("android.permission.WRITE_EXTERNAL_STORAGE"))
        .unwrap();
    assert!(write_line.contains("android:maxSdkVersion=\"30\""), "{write_line}");
    let phone_line = merged
        .lines()
        .find(|l| l.contains("android.permission.READ_PHONE_STATE"))
        .unwrap();
    assert!(!phone_line.contains("maxSdkVersion"), "{phone_line}");

    // Omitted android:required on <uses-feature> stays implicit true (never overwritten with false).
    let cam_line = merged
        .lines()
        .find(|l| l.contains("android.hardware.camera"))
        .unwrap();
    assert!(!cam_line.contains("android:required=\"false\""), "{cam_line}");

    // Attribute newline/tab references preserved in serialized XML.
    assert!(merged.contains("android:label=\"Hello&#10;World&#9;!\""));
}

#[test]
fn xml_parser_enforces_depth_limit_and_rejects_declaration_tags() {
    // 2,500 nested elements must fail cleanly via MAX_XML_DEPTH instead of overflowing the stack.
    let mut deep = String::new();
    for _ in 0..2500 {
        deep.push_str("<a>");
    }
    for _ in 0..2500 {
        deep.push_str("</a>");
    }
    let err = parse_aar_manifest_package(&deep).unwrap_err();
    assert!(err.message.contains("maximum depth"), "{}", err.message);

    // Declaration tags like <!DOCTYPE ...> or <!foo/> are rejected as invalid XML identifiers.
    let err = parse_aar_manifest_package("<!DOCTYPE manifest><manifest package=\"a.b\"/>")
        .unwrap_err();
    assert!(err.message.contains("invalid XML identifier"), "{}", err.message);
    let err = parse_aar_manifest_package("<manifest package=\"a.b\"><!foo/></manifest>")
        .unwrap_err();
    assert!(err.message.contains("invalid XML identifier"), "{}", err.message);
}
