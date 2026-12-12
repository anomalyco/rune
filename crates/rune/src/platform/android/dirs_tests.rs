use std::path::PathBuf;
use std::sync::Mutex;

use super::dirs::{
    apply_captured, cache_dir, files_dir, set_app_dirs, set_cache_dir, set_files_dir,
};

static TEST_LOCK: Mutex<()> = Mutex::new(());

const ABS_FILES: &str = if cfg!(windows) {
    "C:\\data\\user\\0\\com.example.app\\files"
} else {
    "/data/user/0/com.example.app/files"
};
const ABS_CACHE: &str = if cfg!(windows) {
    "C:\\data\\user\\0\\com.example.app\\cache"
} else {
    "/data/user/0/com.example.app/cache"
};
const ABS_CUSTOM_FILES: &str = if cfg!(windows) {
    "C:\\custom\\layer_host\\files"
} else {
    "/custom/layer_host/files"
};
const ABS_CUSTOM_CACHE: &str = if cfg!(windows) {
    "C:\\custom\\layer_host\\cache"
} else {
    "/custom/layer_host/cache"
};

struct ClearGuard;
impl Drop for ClearGuard {
    fn drop(&mut self) {
        rune_core::dirs::clear_android_dirs();
    }
}

#[test]
fn android_raw_accessors_and_custom_host_setters_round_trip() {
    let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    rune_core::dirs::clear_android_dirs();
    let _clear = ClearGuard;

    assert_eq!(files_dir(), None);
    assert_eq!(cache_dir(), None);

    // Reject empty, embedded NUL, and relative paths.
    assert!(!set_files_dir(""));
    assert!(!set_files_dir("relative/files"));
    assert!(!set_files_dir(format!("{ABS_FILES}\0injected")));
    assert!(!set_cache_dir(""));
    assert!(!set_cache_dir("./cache"));
    assert!(!set_cache_dir(format!("{ABS_CACHE}\0injected")));
    assert!(!set_app_dirs("", ABS_CACHE));
    assert!(!set_app_dirs(ABS_FILES, "relative/cache"));
    assert_eq!(files_dir(), None);
    assert_eq!(cache_dir(), None);

    // Individual setters round-trip and allow overriding by custom LayerHost hosts.
    assert!(set_files_dir(ABS_FILES));
    assert_eq!(files_dir(), Some(PathBuf::from(ABS_FILES)));
    assert_eq!(cache_dir(), None);

    assert!(set_cache_dir(ABS_CACHE));
    assert_eq!(cache_dir(), Some(PathBuf::from(ABS_CACHE)));

    // Atomic pair setter rejects partial invalidity without mutating existing paths.
    assert!(!set_app_dirs(ABS_CUSTOM_FILES, "relative"));
    assert!(!set_app_dirs(format!("{ABS_CUSTOM_FILES}\0nul"), ABS_CUSTOM_CACHE));
    assert_eq!(files_dir(), Some(PathBuf::from(ABS_FILES)));
    assert_eq!(cache_dir(), Some(PathBuf::from(ABS_CACHE)));

    assert!(set_app_dirs(ABS_CUSTOM_FILES, ABS_CUSTOM_CACHE));
    assert_eq!(files_dir(), Some(PathBuf::from(ABS_CUSTOM_FILES)));
    assert_eq!(cache_dir(), Some(PathBuf::from(ABS_CUSTOM_CACHE)));
}

#[test]
fn captured_dirs_validate_raw_paths_and_preserve_custom_host_overrides() {
    let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    rune_core::dirs::clear_android_dirs();
    let _clear = ClearGuard;

    apply_captured(Some(""), Some("relative/cache"));
    assert_eq!(files_dir(), None);
    assert_eq!(cache_dir(), None);

    // Valid filesDir succeeds even when cacheDir is invalid (or JNI returned null).
    apply_captured(Some(ABS_FILES), Some("bad\0cache"));
    assert_eq!(files_dir(), Some(PathBuf::from(ABS_FILES)));
    assert_eq!(cache_dir(), None);

    // Subsequent capture fills only the still-unset cacheDir slot.
    apply_captured(Some(ABS_CUSTOM_FILES), Some(ABS_CACHE));
    assert_eq!(files_dir(), Some(PathBuf::from(ABS_FILES)));
    assert_eq!(cache_dir(), Some(PathBuf::from(ABS_CACHE)));

    // Reattach capture preserves existing directories.
    apply_captured(Some(ABS_CUSTOM_FILES), Some(ABS_CUSTOM_CACHE));
    assert_eq!(files_dir(), Some(PathBuf::from(ABS_FILES)));
    assert_eq!(cache_dir(), Some(PathBuf::from(ABS_CACHE)));

    // Explicit custom host override replaces both slots.
    assert!(set_app_dirs(ABS_CUSTOM_FILES, ABS_CUSTOM_CACHE));
    assert_eq!(files_dir(), Some(PathBuf::from(ABS_CUSTOM_FILES)));
    assert_eq!(cache_dir(), Some(PathBuf::from(ABS_CUSTOM_CACHE)));
}

#[cfg(target_os = "android")]
#[test]
fn public_rune_android_exports_back_app_dirs_and_prefs() {
    let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    rune_core::dirs::clear_android_dirs();
    let _clear = ClearGuard;

    assert!(crate::android::set_app_dirs(ABS_FILES, ABS_CACHE));
    assert_eq!(crate::android::files_dir(), Some(PathBuf::from(ABS_FILES)));
    assert_eq!(crate::android::cache_dir(), Some(PathBuf::from(ABS_CACHE)));

    let dirs = crate::dirs::AppDirs::from_env("com.example.notes", |_| None)
        .expect("AppDirs resolves on Android once rune::android dirs are set");
    assert_eq!(dirs.config(), PathBuf::from(ABS_FILES).join("config").join("com.example.notes"));
    assert_eq!(dirs.data(), PathBuf::from(ABS_FILES).join("data").join("com.example.notes"));
    assert_eq!(dirs.state(), PathBuf::from(ABS_FILES).join("state").join("com.example.notes"));
    assert_eq!(dirs.logs(), PathBuf::from(ABS_FILES).join("logs").join("com.example.notes"));
    assert_eq!(dirs.cache(), PathBuf::from(ABS_CACHE).join("com.example.notes"));

    assert!(crate::android::set_files_dir(ABS_CUSTOM_FILES));
    assert!(crate::android::set_cache_dir(ABS_CUSTOM_CACHE));
    assert_eq!(crate::android::files_dir(), Some(PathBuf::from(ABS_CUSTOM_FILES)));
    assert_eq!(crate::android::cache_dir(), Some(PathBuf::from(ABS_CUSTOM_CACHE)));
}
