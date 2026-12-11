use super::*;

const ABS_FILES: &str = if cfg!(windows) {
    "C:\\data\\user\\0\\com.example\\files"
} else {
    "/data/user/0/com.example/files"
};
const ABS_CACHE: &str = if cfg!(windows) {
    "C:\\data\\user\\0\\com.example\\cache"
} else {
    "/data/user/0/com.example/cache"
};
const ABS_OTHER_FILES: &str = if cfg!(windows) {
    "C:\\custom\\host\\files"
} else {
    "/custom/host/files"
};
const ABS_OTHER_CACHE: &str = if cfg!(windows) {
    "C:\\custom\\host\\cache"
} else {
    "/custom/host/cache"
};
const ABS_ROOT: &str = if cfg!(windows) {
    "C:\\scratch\\root"
} else {
    "/scratch/root"
};

struct ClearGuard;
impl Drop for ClearGuard {
    fn drop(&mut self) {
        clear_android_dirs();
    }
}

fn env_map(pairs: &'static [(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
    move |k: &str| pairs.iter().find(|p| p.0 == k).map(|p| OsString::from(p.1))
}

#[test]
fn validate_android_dir_rejects_empty_nul_and_relative_paths() {
    assert_eq!(validate_android_dir(""), None);
    assert_eq!(validate_android_dir("\0"), None);
    assert_eq!(validate_android_dir(format!("{ABS_FILES}\0tail")), None);
    assert_eq!(validate_android_dir("files"), None);
    assert_eq!(validate_android_dir("./files"), None);
    assert_eq!(validate_android_dir("../files"), None);
    assert_eq!(validate_android_dir("relative/nested/dir"), None);

    assert_eq!(
        validate_android_dir(ABS_FILES),
        Some(PathBuf::from(ABS_FILES)),
    );
    assert_eq!(
        validate_android_dir(PathBuf::from(ABS_CACHE)),
        Some(PathBuf::from(ABS_CACHE)),
    );
}

#[test]
fn android_dir_store_round_trips_and_rejects_invalid_overrides() {
    let _lock = ANDROID_DIRS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_android_dirs();
    let _clear = ClearGuard;

    assert_eq!(android_files_dir(), None);
    assert_eq!(android_cache_dir(), None);
    assert_eq!(android_dirs_snapshot(), (None, None));

    assert!(!set_android_files_dir(""));
    assert!(!set_android_files_dir("relative/files"));
    assert!(!set_android_files_dir(format!("{ABS_FILES}\0bad")));
    assert!(!set_android_cache_dir(""));
    assert!(!set_android_cache_dir("relative/cache"));
    assert!(!set_android_cache_dir(format!("{ABS_CACHE}\0bad")));
    assert!(!set_android_dirs("", ABS_CACHE));
    assert!(!set_android_dirs(ABS_FILES, "relative"));
    assert_eq!(android_dirs_snapshot(), (None, None));

    assert!(set_android_files_dir(ABS_FILES));
    assert_eq!(android_files_dir(), Some(PathBuf::from(ABS_FILES)));
    assert_eq!(android_cache_dir(), None);

    // Invalid overrides must not clobber previously stored paths.
    assert!(!set_android_files_dir("relative"));
    assert!(!set_android_files_dir(format!("{ABS_OTHER_FILES}\0nul")));
    assert_eq!(android_files_dir(), Some(PathBuf::from(ABS_FILES)));

    assert!(set_android_files_dir(ABS_OTHER_FILES));
    assert_eq!(android_files_dir(), Some(PathBuf::from(ABS_OTHER_FILES)));

    assert!(set_android_cache_dir(ABS_CACHE));
    assert_eq!(android_cache_dir(), Some(PathBuf::from(ABS_CACHE)));

    // Atomic pair setter leaves both slots untouched if either path is invalid.
    assert!(!set_android_dirs(ABS_FILES, "relative/cache"));
    assert!(!set_android_dirs(format!("{ABS_FILES}\0bad"), ABS_OTHER_CACHE));
    assert_eq!(android_files_dir(), Some(PathBuf::from(ABS_OTHER_FILES)));
    assert_eq!(android_cache_dir(), Some(PathBuf::from(ABS_CACHE)));

    assert!(set_android_dirs(ABS_FILES, ABS_OTHER_CACHE));
    assert_eq!(android_files_dir(), Some(PathBuf::from(ABS_FILES)));
    assert_eq!(android_cache_dir(), Some(PathBuf::from(ABS_OTHER_CACHE)));
}

#[test]
fn set_android_dirs_if_unset_populates_only_empty_slots() {
    let _lock = ANDROID_DIRS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_android_dirs();
    let _clear = ClearGuard;

    assert_eq!(
        set_android_dirs_if_unset(Some(PathBuf::from("")), Some(PathBuf::from("rel"))),
        None,
    );
    assert_eq!(android_dirs_snapshot(), (None, None));

    assert_eq!(
        set_android_dirs_if_unset(
            Some(PathBuf::from(ABS_FILES)),
            Some(PathBuf::from(ABS_CACHE)),
        ),
        Some(PathBuf::from(ABS_CACHE)),
    );
    assert_eq!(android_files_dir(), Some(PathBuf::from(ABS_FILES)));
    assert_eq!(android_cache_dir(), Some(PathBuf::from(ABS_CACHE)));

    // Subsequent calls (such as RuneView reattach) preserve existing values.
    assert_eq!(
        set_android_dirs_if_unset(
            Some(PathBuf::from(ABS_OTHER_FILES)),
            Some(PathBuf::from(ABS_OTHER_CACHE)),
        ),
        None,
    );
    assert_eq!(android_files_dir(), Some(PathBuf::from(ABS_FILES)));
    assert_eq!(android_cache_dir(), Some(PathBuf::from(ABS_CACHE)));

    // Pre-configured files_dir is preserved while an unset cache_dir is still filled.
    clear_android_dirs();
    assert!(set_android_files_dir(ABS_OTHER_FILES));
    assert_eq!(
        set_android_dirs_if_unset(
            Some(PathBuf::from(ABS_FILES)),
            Some(PathBuf::from(ABS_CACHE)),
        ),
        Some(PathBuf::from(ABS_CACHE)),
    );
    assert_eq!(android_files_dir(), Some(PathBuf::from(ABS_OTHER_FILES)));
    assert_eq!(android_cache_dir(), Some(PathBuf::from(ABS_CACHE)));
}

#[test]
fn android_bases_place_config_data_state_logs_under_files_dir_and_cache_under_cache_dir() {
    let files = PathBuf::from(ABS_FILES);
    let cache = PathBuf::from(ABS_CACHE);

    assert_eq!(Bases::android(None, Some(cache.clone()), None), None);
    assert_eq!(Bases::android(Some(files.clone()), None, None), None);

    let bases = Bases::android(Some(files.clone()), Some(cache.clone()), None)
        .expect("android bases with both filesDir and cacheDir");
    let dirs = bases.app("com.example.notes");
    assert_eq!(dirs.id(), "com.example.notes");
    assert_eq!(dirs.config(), files.join("config").join("com.example.notes"));
    assert_eq!(dirs.data(), files.join("data").join("com.example.notes"));
    assert_eq!(dirs.state(), files.join("state").join("com.example.notes"));
    assert_eq!(dirs.logs(), files.join("logs").join("com.example.notes"));
    assert_eq!(dirs.cache(), cache.join("com.example.notes"));
    assert_eq!(dirs.downloads(), None);
    assert_eq!(dirs.home(), None);
    assert!(!dirs.is_rooted());

    let sibling = dirs.sibling("com.example/other");
    assert_eq!(sibling.id(), "com.example_other");
    assert_eq!(sibling.config(), files.join("config").join("com.example_other"));
    assert_eq!(sibling.data(), files.join("data").join("com.example_other"));
    assert_eq!(sibling.cache(), cache.join("com.example_other"));
    assert_eq!(sibling.state(), files.join("state").join("com.example_other"));
    assert_eq!(sibling.logs(), files.join("logs").join("com.example_other"));
}

#[test]
fn rooted_and_root_env_override_app_dirs_on_every_platform() {
    let root = PathBuf::from(ABS_ROOT);
    let via_env = AppDirs::from_env("com.example/notes", env_map(&[(ROOT_ENV, ABS_ROOT)]))
        .expect("RUNE_DIRS_ROOT always resolves");
    assert!(via_env.is_rooted());
    assert_eq!(via_env.id(), "com.example_notes");
    assert_eq!(via_env.config(), root.join("config").join("com.example_notes"));
    assert_eq!(via_env.data(), root.join("data").join("com.example_notes"));
    assert_eq!(via_env.cache(), root.join("cache").join("com.example_notes"));
    assert_eq!(via_env.state(), root.join("state").join("com.example_notes"));
    assert_eq!(via_env.logs(), root.join("logs").join("com.example_notes"));
    assert_eq!(via_env.downloads(), Some(root.join("downloads").as_path()));

    let via_rooted = AppDirs::rooted(&root, "com.example/notes");
    assert!(via_rooted.is_rooted());
    assert_eq!(via_rooted.config(), via_env.config());
    assert_eq!(via_rooted.data(), via_env.data());
    assert_eq!(via_rooted.cache(), via_env.cache());
    assert_eq!(via_rooted.state(), via_env.state());
    assert_eq!(via_rooted.logs(), via_env.logs());
    assert_eq!(via_rooted.downloads(), via_env.downloads());
}

#[test]
fn app_dirs_resolves_for_the_current_platform() {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        assert_eq!(AppDirs::from_env("com.example.notes", env_map(&[("HOME", "/h")])), None);
    }

    #[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), any(target_os = "macos", target_os = "ios")))]
    {
        assert_eq!(AppDirs::from_env("com.example.notes", env_map(&[])), None);
        let dirs = AppDirs::from_env("com.example.notes", env_map(&[("HOME", "/h")]))
            .expect("Apple dirs from HOME");
        assert!(!dirs.is_rooted());
        assert_eq!(dirs.config(), Path::new("/h/Library/Application Support/com.example.notes"));
        assert_eq!(dirs.data(), Path::new("/h/Library/Application Support/com.example.notes"));
        assert_eq!(dirs.cache(), Path::new("/h/Library/Caches/com.example.notes"));
        assert_eq!(dirs.state(), Path::new("/h/Library/Application Support/com.example.notes"));
        assert_eq!(dirs.logs(), Path::new("/h/Library/Logs/com.example.notes"));
        assert_eq!(dirs.downloads(), Some(Path::new("/h/Downloads")));
        assert_eq!(dirs.home(), Some(Path::new("/h")));
    }

    #[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), target_os = "windows"))]
    {
        assert_eq!(AppDirs::from_env("com.example.notes", env_map(&[])), None);
        let dirs = AppDirs::from_env(
            "com.example.notes",
            env_map(&[
                ("USERPROFILE", "C:\\Users\\alice"),
                ("APPDATA", "C:\\Roaming"),
                ("LOCALAPPDATA", "C:\\Local"),
            ]),
        )
        .expect("Windows dirs");
        assert!(!dirs.is_rooted());
        assert_eq!(dirs.config(), Path::new("C:\\Roaming\\com.example.notes"));
        assert_eq!(dirs.data(), Path::new("C:\\Roaming\\com.example.notes"));
        assert_eq!(dirs.cache(), Path::new("C:\\Local\\com.example.notes\\Cache"));
        assert_eq!(dirs.state(), Path::new("C:\\Local\\com.example.notes"));
        assert_eq!(dirs.logs(), Path::new("C:\\Local\\com.example.notes\\Logs"));
        assert_eq!(dirs.downloads(), Some(Path::new("C:\\Users\\alice\\Downloads")));
        assert_eq!(dirs.home(), Some(Path::new("C:\\Users\\alice")));

        let fallback = AppDirs::from_env(
            "com.example.notes",
            env_map(&[("USERPROFILE", "C:\\Users\\bob")]),
        )
        .expect("Windows dirs derived from USERPROFILE");
        assert_eq!(fallback.config(), Path::new("C:\\Users\\bob\\AppData\\Roaming\\com.example.notes"));
        assert_eq!(fallback.cache(), Path::new("C:\\Users\\bob\\AppData\\Local\\com.example.notes\\Cache"));
    }

    #[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), target_os = "android"))]
    {
        let _lock = ANDROID_DIRS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_android_dirs();
        let _clear = ClearGuard;

        assert_eq!(
            AppDirs::from_env("com.example.notes", env_map(&[("HOME", "/h")])),
            None,
            "Android must not fall through to XDG HOME before filesDir/cacheDir are set",
        );

        assert!(set_android_files_dir(ABS_FILES));
        assert_eq!(AppDirs::from_env("com.example.notes", env_map(&[])), None);
        assert_eq!(
            config_base(&env_map(&[])),
            Some(PathBuf::from(ABS_FILES).join("config")),
            "Prefs config_base resolves from filesDir even without cacheDir",
        );

        assert!(set_android_cache_dir(ABS_CACHE));
        let dirs = AppDirs::from_env("com.example.notes", env_map(&[]))
            .expect("Android dirs once both filesDir and cacheDir are registered");
        assert!(!dirs.is_rooted());
        assert_eq!(dirs.config(), PathBuf::from(ABS_FILES).join("config").join("com.example.notes"));
        assert_eq!(dirs.data(), PathBuf::from(ABS_FILES).join("data").join("com.example.notes"));
        assert_eq!(dirs.state(), PathBuf::from(ABS_FILES).join("state").join("com.example.notes"));
        assert_eq!(dirs.logs(), PathBuf::from(ABS_FILES).join("logs").join("com.example.notes"));
        assert_eq!(dirs.cache(), PathBuf::from(ABS_CACHE).join("com.example.notes"));
        assert_eq!(dirs.downloads(), None);

        let rooted = AppDirs::from_env("com.example.notes", env_map(&[(ROOT_ENV, ABS_ROOT)]))
            .expect("RUNE_DIRS_ROOT overrides Android dirs");
        assert!(rooted.is_rooted());
        assert_eq!(rooted.config(), PathBuf::from(ABS_ROOT).join("config").join("com.example.notes"));
        assert_eq!(rooted.cache(), PathBuf::from(ABS_ROOT).join("cache").join("com.example.notes"));
    }

    #[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), not(any(target_os = "macos", target_os = "ios", target_os = "windows", target_os = "android"))))]
    {
        assert_eq!(AppDirs::from_env("com.example.notes", env_map(&[])), None);
        let dirs = AppDirs::from_env("com.example.notes", env_map(&[("HOME", "/h")]))
            .expect("XDG dirs from HOME");
        assert!(!dirs.is_rooted());
        assert_eq!(dirs.config(), Path::new("/h/.config/com.example.notes"));
        assert_eq!(dirs.data(), Path::new("/h/.local/share/com.example.notes"));
        assert_eq!(dirs.cache(), Path::new("/h/.cache/com.example.notes"));
        assert_eq!(dirs.state(), Path::new("/h/.local/state/com.example.notes"));
        assert_eq!(dirs.logs(), Path::new("/h/.local/state/com.example.notes/logs"));
        assert_eq!(dirs.downloads(), Some(Path::new("/h/Downloads")));
        assert_eq!(dirs.home(), Some(Path::new("/h")));

        let custom = AppDirs::from_env(
            "com.example.notes",
            env_map(&[
                ("HOME", "/h"),
                ("XDG_CONFIG_HOME", "/xdg/cfg"),
                ("XDG_DATA_HOME", "relative-ignored"),
                ("XDG_CACHE_HOME", "/xdg/cache"),
                ("XDG_STATE_HOME", "/xdg/state"),
                ("XDG_DOWNLOAD_DIR", "/xdg/dl"),
            ]),
        )
        .expect("XDG dirs with explicit overrides");
        assert_eq!(custom.config(), Path::new("/xdg/cfg/com.example.notes"));
        assert_eq!(custom.data(), Path::new("/h/.local/share/com.example.notes"));
        assert_eq!(custom.cache(), Path::new("/xdg/cache/com.example.notes"));
        assert_eq!(custom.state(), Path::new("/xdg/state/com.example.notes"));
        assert_eq!(custom.logs(), Path::new("/xdg/state/com.example.notes/logs"));
        assert_eq!(custom.downloads(), Some(Path::new("/xdg/dl")));
    }
}
