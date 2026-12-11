use super::*;

struct Dir(PathBuf);
impl Dir {
    fn new(name: &str) -> Dir {
        let dir = std::env::temp_dir().join(format!("rune-prefs-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        Dir(dir)
    }
}
impl Drop for Dir { fn drop(&mut self) { std::fs::remove_dir_all(&self.0).ok(); } }

#[test]
fn values_round_trip_through_the_file() {
    let dir = Dir::new("roundtrip");
    let path = dir.0.join("app").join(FILE);
    let mut prefs = Prefs::at(&path);
    assert_eq!(prefs.get::<f32>("text_size"), None);
    prefs.set("text_size", &15.5f32).unwrap();
    prefs.set("window", &(800u32, 600u32)).unwrap();
    prefs.set("recent", &["a", "b"]).unwrap();
    let again = Prefs::at(&path);
    assert_eq!(again.get::<f32>("text_size"), Some(15.5));
    assert_eq!(again.get("window"), Some((800u32, 600u32)));
    assert_eq!(again.get::<Vec<String>>("recent"), Some(vec!["a".into(), "b".into()]));
    assert_eq!(again.get::<String>("text_size"), None, "a value of another type reads as unset");
    let mut prefs = again;
    prefs.remove("text_size").unwrap();
    assert!(!Prefs::at(&path).contains("text_size"));
    assert!(!path.with_file_name("prefs.json.tmp").exists(), "no temporary file is left behind");
}

#[test]
fn a_corrupt_file_starts_empty_and_is_kept_as_bad() {
    let dir = Dir::new("corrupt");
    std::fs::create_dir_all(&dir.0).unwrap();
    let path = dir.0.join(FILE);
    std::fs::write(&path, b"{ not json").unwrap();
    let mut prefs = Prefs::at(&path);
    assert!(!prefs.contains("anything"));
    assert_eq!(std::fs::read(dir.0.join("prefs.json.bad")).unwrap(), b"{ not json");
    prefs.set("k", &1u8).unwrap();
    assert_eq!(Prefs::at(&path).get::<u8>("k"), Some(1));

    std::fs::write(&path, b"[1, 2]").unwrap();
    assert!(!Prefs::at(&path).contains("k"), "a file that isn't an object is corrupt too");
    assert_eq!(std::fs::read(dir.0.join("prefs.json.bad")).unwrap(), b"[1, 2]");
}

#[test]
fn memory_stores_touch_no_file() {
    let mut prefs = Prefs::memory();
    prefs.set("k", "v").unwrap();
    assert_eq!(prefs.get::<String>("k").as_deref(), Some("v"));
    assert!(!prefs.is_persistent() && prefs.path().is_none());
}

#[test]
fn app_ids_stay_inside_the_config_directory() {
    assert_eq!(sanitize("com.example.notes"), "com.example.notes");
    assert_eq!(sanitize("../evil/id"), ".._evil_id");
    assert_eq!(sanitize(".."), "app");
    assert_eq!(sanitize("..."), "app");
    assert_eq!(sanitize("com.example."), "com.example");
    assert_eq!(sanitize(""), "app");
}

#[test]
fn concurrent_writers_do_not_clobber_temp_files() {
    let dir = Dir::new("concurrent");
    let path = dir.0.join(FILE);
    std::thread::scope(|s| {
        for t in 0..4u32 {
            let path = &path;
            s.spawn(move || {
                let mut prefs = Prefs::at(path);
                for i in 0..20u32 {
                    prefs.set(&format!("k_{t}"), &(t * 100 + i)).unwrap();
                }
            });
        }
    });
    let final_prefs = Prefs::at(&path);
    assert!(final_prefs.is_persistent());
    assert!(!dir.0.join("prefs.json.bad").exists());
    for t in 0..4u32 {
        assert_eq!(
            final_prefs.get::<u32>(&format!("k_{t}")),
            Some(t * 100 + 19),
            "concurrent writer {t}'s key should survive sibling writes",
        );
    }
}

#[test]
fn the_config_directory_follows_the_platform_and_the_override() {
    let env = |pairs: &'static [(&str, &str)]| move |k: &str| pairs.iter().find(|p| p.0 == k).map(|p| p.1.into());
    assert_eq!(config_dir(env(&[("RUNE_PREFS_DIR", "/scratch"), ("HOME", "/home/x")])), Some(PathBuf::from("/scratch")));
    assert_eq!(config_dir(env(&[])), None);
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    assert_eq!(config_dir(env(&[("HOME", "/h")])), Some(PathBuf::from("/h/Library/Application Support")));
    #[cfg(target_os = "windows")]
    assert_eq!(config_dir(env(&[("APPDATA", "C:\\Roaming")])), Some(PathBuf::from("C:\\Roaming")));
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios"))))]
    {
        assert_eq!(config_dir(env(&[("HOME", "/h")])), Some(PathBuf::from("/h/.config")));
        assert_eq!(config_dir(env(&[("HOME", "/h"), ("XDG_CONFIG_HOME", "/xdg")])), Some(PathBuf::from("/xdg")));
        assert_eq!(config_dir(env(&[("HOME", "/h"), ("XDG_CONFIG_HOME", "rel")])), Some(PathBuf::from("/h/.config")));
        assert_eq!(config_dir(env(&[("XDG_CONFIG_HOME", "/xdg")])), Some(PathBuf::from("/xdg")));
        assert_eq!(config_dir(env(&[("XDG_CONFIG_HOME", "rel")])), None);
        assert_eq!(config_dir(env(&[("XDG_CONFIG_HOME", "")])), None);
        assert_eq!(config_dir(env(&[("RUNE_DIRS_ROOT", "/root"), ("XDG_CONFIG_HOME", "/xdg")])), Some(PathBuf::from("/root/config")));
    }
}

#[test]
fn xdg_config_home_fallback_requires_a_non_empty_absolute_path() {
    let env = |pairs: &'static [(&str, &str)]| move |k: &str| pairs.iter().find(|p| p.0 == k).map(|p| p.1.into());
    const ABS: &str = if cfg!(windows) { "C:\\xdg" } else { "/xdg" };
    assert_eq!(crate::dirs::xdg_config_home(&env(&[("XDG_CONFIG_HOME", ABS)])), Some(PathBuf::from(ABS)));
    assert_eq!(crate::dirs::xdg_config_home(&env(&[("XDG_CONFIG_HOME", "rel")])), None);
    assert_eq!(crate::dirs::xdg_config_home(&env(&[("XDG_CONFIG_HOME", "")])), None);
    assert_eq!(crate::dirs::xdg_config_home(&env(&[])), None);
}

/// A stand-in for the web's `localStorage`: shared entries, and switches to refuse reads or
/// writes as a browser can.
#[derive(Clone, Default)]
struct MemStore {
    entries: std::sync::Arc<std::sync::Mutex<BTreeMap<String, String>>>,
    refuse_reads: bool,
    refuse_writes: bool,
    refuse_sets: bool,
    fail_reads: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    fail_writes: std::sync::Arc<std::sync::Mutex<Option<String>>>,
}

impl MemStore {
    fn raw(&self, key: &str) -> Option<String> { self.entries.lock().unwrap().get(key).cloned() }
    fn put(&self, key: &str, value: &str) { self.entries.lock().unwrap().insert(key.into(), value.into()); }
    fn set_read_failure(&self, msg: Option<&str>) {
        *self.fail_reads.lock().unwrap() = msg.map(str::to_owned);
    }
    fn set_write_failure(&self, msg: Option<&str>) {
        *self.fail_writes.lock().unwrap() = msg.map(str::to_owned);
    }
    fn open(&self, app_id: &str) -> Prefs { Prefs::in_store(Box::new(self.clone()), app_id) }
}

impl StringStore for MemStore {
    fn get(&self, key: &str) -> Result<Option<String>, PrefsError> {
        if let Some(why) = self.fail_reads.lock().unwrap().as_deref() {
            return Err(store::classify_storage_message(why));
        }
        if self.refuse_reads {
            return Err(store::classify_storage_message("SecurityError"));
        }
        Ok(self.raw(key))
    }
    fn set(&self, key: &str, value: &str) -> Result<(), PrefsError> {
        if let Some(why) = self.fail_writes.lock().unwrap().as_deref() {
            return Err(store::classify_storage_message(why));
        }
        if self.refuse_writes || self.refuse_sets {
            return Err(store::classify_storage_message("QuotaExceededError"));
        }
        self.put(key, value);
        Ok(())
    }
    fn remove(&self, key: &str) -> Result<(), PrefsError> {
        if let Some(why) = self.fail_writes.lock().unwrap().as_deref() {
            return Err(store::classify_storage_message(why));
        }
        if self.refuse_writes {
            return Err(store::classify_storage_message("QuotaExceededError"));
        }
        self.entries.lock().unwrap().remove(key);
        Ok(())
    }
}

#[test]
fn values_round_trip_through_a_string_store() {
    let store = MemStore::default();
    let mut prefs = store.open("com.example/notes");
    assert!(prefs.is_persistent());
    assert!(prefs.path().is_none(), "a store-backed prefs has no file");
    assert_eq!(prefs.get::<f32>("text_size"), None);
    prefs.set("text_size", &15.5f32).unwrap();
    prefs.set("recent", &["a", "b"]).unwrap();
    assert_eq!(store.raw("rune.prefs.com.example_notes").as_deref(), Some(r#"{"recent":["a","b"],"text_size":15.5}"#));
    let mut again = store.open("com.example/notes");
    assert_eq!(again.get::<f32>("text_size"), Some(15.5));
    assert_eq!(again.get::<Vec<String>>("recent"), Some(vec!["a".into(), "b".into()]));
    again.remove("text_size").unwrap();
    assert!(!store.open("com.example/notes").contains("text_size"));
    assert!(store.open("com.example/notes").contains("recent"));
    assert!(!store.open("com.example.other").contains("recent"), "each app keeps its own entry");
}

#[test]
fn a_corrupt_store_entry_starts_empty_and_is_kept_as_bad() {
    let store = MemStore::default();
    let key = store::key("app");
    store.put(&key, "{ not json");
    let mut prefs = store.open("app");
    assert!(!prefs.contains("anything"));
    assert_eq!(store.raw(&format!("{key}.bad")).as_deref(), Some("{ not json"));
    assert_eq!(store.raw(&key), None, "the corrupt entry is removed");
    prefs.set("k", &1u8).unwrap();
    assert_eq!(store.open("app").get::<u8>("k"), Some(1));

    store.put(&key, "[1, 2]");
    assert!(!store.open("app").contains("k"), "an entry that isn't an object is corrupt too");
    assert_eq!(store.raw(&format!("{key}.bad")).as_deref(), Some("[1, 2]"));
}

#[test]
fn a_store_that_refuses_keeps_values_for_this_run() {
    let unreadable = MemStore { refuse_reads: true, ..MemStore::default() };
    unreadable.put(&store::key("app"), r#"{"k":1}"#);
    let unreadable_prefs = unreadable.open("app");
    assert!(!unreadable_prefs.contains("k"), "an unreadable store starts empty");
    assert!(!unreadable_prefs.is_persistent(), "blocked storage reports non-persistent");
    assert!(!unreadable_prefs.last_save_ok(), "initial blocked storage reports last_save_ok == false");
    assert_eq!(unreadable.raw(&store::key("app")).as_deref(), Some(r#"{"k":1}"#), "and leaves the entry alone");

    let full = MemStore { refuse_writes: true, ..MemStore::default() };
    let mut prefs = full.open("app");
    assert!(matches!(prefs.set("k", &2u8), Err(PrefsError::QuotaExceeded(_))));
    assert_eq!(prefs.get::<u8>("k"), Some(2), "the value is still set in memory");
}

#[test]
fn store_keys_follow_the_sanitized_app_id() {
    assert_eq!(store::key("com.example.notes"), "rune.prefs.com.example.notes");
    assert_eq!(store::key("../evil/id"), "rune.prefs..._evil_id");
    assert_eq!(store::key(""), "rune.prefs.app");
}

#[test]
fn concurrent_file_handles_merge_sibling_keys_on_write() {
    let dir = Dir::new("merge-file");
    let path = dir.0.join("app").join(FILE);
    Prefs::at(&path).set("old", &1u8).unwrap();

    let mut a = Prefs::at(&path);
    let mut b = Prefs::at(&path);
    assert_eq!(a.get::<u8>("old"), Some(1));
    assert_eq!(b.get::<u8>("old"), Some(1));

    a.set("sidebar_width", &280u32).unwrap();
    b.set("text_size", &16u32).unwrap();
    assert_eq!(b.get::<u32>("sidebar_width"), Some(280));
    assert_eq!(b.get::<u32>("text_size"), Some(16));
    assert_eq!(b.get::<u8>("old"), Some(1));

    a.remove("old").unwrap();
    assert_eq!(a.get::<u32>("sidebar_width"), Some(280));
    assert_eq!(a.get::<u32>("text_size"), Some(16));
    assert!(!a.contains("old"));

    assert!(b.reload(), "reload should report external removal");
    assert_eq!(b.get::<u32>("sidebar_width"), Some(280));
    assert_eq!(b.get::<u32>("text_size"), Some(16));
    assert!(!b.contains("old"));
    assert!(!b.reload(), "second reload with no changes reports false");

    // Removing a key written only by handle B still removes it from disk.
    b.set("ephemeral", &true).unwrap();
    a.remove("ephemeral").unwrap();
    let fresh = Prefs::at(&path);
    assert_eq!(fresh.get::<u32>("sidebar_width"), Some(280));
    assert_eq!(fresh.get::<u32>("text_size"), Some(16));
    assert!(!fresh.contains("old"));
    assert!(!fresh.contains("ephemeral"));

    // Explicit clear removes every persisted key across handles.
    a.clear().unwrap();
    assert!(!a.contains("sidebar_width"));
    assert!(!a.contains("text_size"));
    assert!(b.reload());
    assert!(!b.contains("sidebar_width"));
    assert!(!b.contains("text_size"));
    assert!(!Prefs::at(&path).contains("sidebar_width"));
    assert!(!Prefs::at(&path).contains("text_size"));
}

#[test]
fn concurrent_store_handles_merge_sibling_keys_on_write() {
    let store = MemStore::default();
    store.open("com.example.notes").set("old", &1u8).unwrap();

    let mut a = store.open("com.example.notes");
    let mut b = store.open("com.example.notes");
    assert_eq!(a.get::<u8>("old"), Some(1));
    assert_eq!(b.get::<u8>("old"), Some(1));

    a.set("sidebar_width", &280u32).unwrap();
    b.set("text_size", &16u32).unwrap();
    assert_eq!(b.get::<u32>("sidebar_width"), Some(280));
    assert_eq!(b.get::<u32>("text_size"), Some(16));
    assert_eq!(b.get::<u8>("old"), Some(1));

    a.remove("old").unwrap();
    assert_eq!(a.get::<u32>("sidebar_width"), Some(280));
    assert_eq!(a.get::<u32>("text_size"), Some(16));
    assert!(!a.contains("old"));

    assert!(b.reload(), "reload should report external removal");
    assert_eq!(b.get::<u32>("sidebar_width"), Some(280));
    assert_eq!(b.get::<u32>("text_size"), Some(16));
    assert!(!b.contains("old"));
    assert!(!b.reload(), "second reload with no changes reports false");

    // Removing a key written only by handle B still removes it from storage.
    b.set("ephemeral", &true).unwrap();
    a.remove("ephemeral").unwrap();
    let fresh = store.open("com.example.notes");
    assert_eq!(fresh.get::<u32>("sidebar_width"), Some(280));
    assert_eq!(fresh.get::<u32>("text_size"), Some(16));
    assert!(!fresh.contains("old"));
    assert!(!fresh.contains("ephemeral"));

    // Explicit clear removes every persisted key across handles.
    a.clear().unwrap();
    assert!(!a.contains("sidebar_width"));
    assert!(!a.contains("text_size"));
    assert!(b.reload());
    assert!(!b.contains("sidebar_width"));
    assert!(!b.contains("text_size"));
    assert!(!store.open("com.example.notes").contains("sidebar_width"));
    assert!(!store.open("com.example.notes").contains("text_size"));
}

#[test]
fn failed_reads_or_writes_do_not_clobber_store_or_memory_state() {
    let unreadable = MemStore { refuse_reads: true, ..MemStore::default() };
    let key = store::key("app");
    unreadable.put(&key, r#"{"k":1}"#);
    let mut prefs = unreadable.open("app");
    assert!(matches!(prefs.set("other", &2u8), Err(PrefsError::StorageBlocked(_))));
    assert_eq!(prefs.get::<u8>("other"), Some(2));
    assert_eq!(
        unreadable.raw(&key).as_deref(),
        Some(r#"{"k":1}"#),
        "an unreadable store entry must not be overwritten on set",
    );
    assert!(!prefs.reload());
    assert_eq!(prefs.get::<u8>("other"), Some(2));

    let full = MemStore { refuse_writes: true, ..MemStore::default() };
    let mut prefs = full.open("app");
    assert!(matches!(prefs.set("a", &1u8), Err(PrefsError::QuotaExceeded(_))));
    assert!(matches!(prefs.set("b", &2u8), Err(PrefsError::QuotaExceeded(_))));
    assert_eq!(prefs.get::<u8>("a"), Some(1));
    assert_eq!(prefs.get::<u8>("b"), Some(2));
    assert!(matches!(prefs.clear(), Err(PrefsError::QuotaExceeded(_))));
    assert!(!prefs.contains("a"));
    assert!(!prefs.contains("b"));
}

#[test]
fn noop_remove_and_clear_on_missing_file_create_nothing() {
    let dir = Dir::new("noop-missing");
    let path = dir.0.join("nested").join(FILE);
    let mut prefs = Prefs::at(&path);
    prefs.remove("absent").unwrap();
    prefs.clear().unwrap();
    assert!(!prefs.reload());
    assert!(!dir.0.exists(), "no directory or lockfile should be created for no-op ops");

    let mut mem = Prefs::memory();
    mem.set("k", &1u8).unwrap();
    assert!(!mem.reload());
    mem.clear().unwrap();
    assert!(!mem.contains("k"));
}

#[test]
fn native_write_lock_failure_fails_closed_without_overwriting() {
    let dir = Dir::new("lock-fail");
    let path = dir.0.join("app").join(FILE);
    Prefs::at(&path).set("keep", &1u8).unwrap();
    let before = std::fs::read(&path).unwrap();

    let mut prefs = Prefs::at(&path);
    let lock_path = dir.0.join("app").join("prefs.json.lock");
    std::fs::remove_file(&lock_path).unwrap();
    // A directory at the lockfile path forces write-open to fail on Unix and Windows.
    std::fs::create_dir(&lock_path).unwrap();

    assert!(matches!(prefs.set("new", &2u8), Err(PrefsError::Io(_))));
    assert_eq!(prefs.get::<u8>("new"), Some(2), "failed set still updates in-memory state");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "file on disk must remain untouched when write lock fails",
    );

    assert!(matches!(prefs.remove("keep"), Err(PrefsError::Io(_))));
    assert!(!prefs.contains("keep"), "failed remove still updates in-memory state");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "file on disk must remain untouched when remove cannot lock",
    );

    assert!(matches!(prefs.clear(), Err(PrefsError::Io(_))));
    assert!(!prefs.contains("new"), "failed clear still empties in-memory state");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "file on disk must remain untouched when clear cannot lock",
    );
}

#[test]
fn native_corrupt_backup_failure_preserves_original_file() {
    let dir = Dir::new("corrupt-backup-fail");
    std::fs::create_dir_all(&dir.0).unwrap();
    let path = dir.0.join(FILE);
    let bad_path = dir.0.join("prefs.json.bad");
    std::fs::write(&path, b"{ corrupt").unwrap();
    // Blocking `.bad` with a directory makes both rename and atomic fallback fail everywhere.
    std::fs::create_dir(&bad_path).unwrap();

    let mut prefs = Prefs::at(&path);
    assert!(!prefs.contains("k"));
    assert_eq!(
        std::fs::read(&path).unwrap(),
        b"{ corrupt",
        "corrupt file must be preserved when .bad backup cannot be written on load",
    );

    assert!(matches!(prefs.set("k", &1u8), Err(PrefsError::Io(_))));
    assert_eq!(prefs.get::<u8>("k"), Some(1));
    assert_eq!(
        std::fs::read(&path).unwrap(),
        b"{ corrupt",
        "corrupt file must not be overwritten when .bad backup fails on set",
    );
    assert!(!prefs.reload(), "reload must fail cleanly when .bad backup cannot be written");
    assert_eq!(std::fs::read(&path).unwrap(), b"{ corrupt");
}

#[test]
fn corrupt_store_entry_is_preserved_when_bad_backup_fails() {
    let store = MemStore { refuse_sets: true, ..MemStore::default() };
    let key = store::key("app");
    store.put(&key, "{ corrupt");

    let mut prefs = store.open("app");
    assert!(!prefs.contains("k"));
    assert_eq!(
        store.raw(&key).as_deref(),
        Some("{ corrupt"),
        "corrupt entry must not be removed when saving .bad fails",
    );
    assert_eq!(store.raw(&format!("{key}.bad")), None);

    assert!(matches!(prefs.set("k", &1u8), Err(PrefsError::QuotaExceeded(_))));
    assert_eq!(prefs.get::<u8>("k"), Some(1));
    assert_eq!(
        store.raw(&key).as_deref(),
        Some("{ corrupt"),
        "corrupt entry must not be overwritten when saving .bad fails on set",
    );
    assert!(!prefs.reload());
    assert_eq!(store.raw(&key).as_deref(), Some("{ corrupt"));
}

#[test]
fn remove_clears_stale_siblings_when_backing_store_disappears() {
    let dir = Dir::new("remove-missing-file");
    let path = dir.0.join("app").join(FILE);
    let mut a = Prefs::at(&path);
    a.set("keep", &1u8).unwrap();
    a.set("drop", &2u8).unwrap();
    let mut b = Prefs::at(&path);

    std::fs::remove_file(&path).unwrap();
    a.remove("drop").unwrap();
    assert!(!a.contains("drop"));
    assert!(!a.contains("keep"), "stale sibling must be cleared when backing file disappeared");
    assert!(!path.exists(), "remove on missing file must not recreate it");

    b.remove("absent").unwrap();
    assert!(!b.contains("keep"), "absent-key remove must also clear stale siblings");
    assert!(!b.contains("drop"));
    assert!(!path.exists());

    let store = MemStore::default();
    let key = store::key("app");
    let mut sa = store.open("app");
    sa.set("keep", &1u8).unwrap();
    sa.set("drop", &2u8).unwrap();
    let mut sb = store.open("app");

    store.entries.lock().unwrap().remove(&key);
    sa.remove("drop").unwrap();
    assert!(!sa.contains("drop"));
    assert!(!sa.contains("keep"), "stale sibling must be cleared when store entry disappeared");
    assert_eq!(store.raw(&key), None);

    sb.remove("absent").unwrap();
    assert!(!sb.contains("keep"), "absent-key remove must also clear stale siblings");
    assert!(!sb.contains("drop"));
    assert_eq!(store.raw(&key), None);
}

#[test]
fn clear_quarantines_corrupt_file_before_overwriting() {
    let dir = Dir::new("clear-corrupt-file");
    let path = dir.0.join("app").join(FILE);
    let bad_path = dir.0.join("app").join("prefs.json.bad");
    let mut prefs = Prefs::at(&path);
    prefs.set("k", &1u8).unwrap();

    // Backing file becomes corrupt after opening the handle.
    std::fs::write(&path, b"{ corrupt").unwrap();
    prefs.clear().unwrap();
    assert!(!prefs.contains("k"));
    assert_eq!(std::fs::read(&bad_path).unwrap(), b"{ corrupt");
    assert_eq!(std::fs::read_to_string(&path).unwrap().trim(), "{}");
    assert!(!Prefs::at(&path).contains("k"));

    // Non-object JSON is also corrupt and backed up before clearing.
    std::fs::write(&path, b"[1, 2]").unwrap();
    prefs.clear().unwrap();
    assert_eq!(std::fs::read(&bad_path).unwrap(), b"[1, 2]");
    assert_eq!(std::fs::read_to_string(&path).unwrap().trim(), "{}");

    // When .bad cannot be written, clear() fails closed without overwriting the corrupt file.
    let fail_dir = Dir::new("clear-corrupt-file-backup-fail");
    std::fs::create_dir_all(&fail_dir.0).unwrap();
    let fail_path = fail_dir.0.join(FILE);
    let mut prefs = Prefs::at(&fail_path);
    prefs.set("k", &1u8).unwrap();
    std::fs::write(&fail_path, b"{ corrupt").unwrap();
    std::fs::create_dir(fail_dir.0.join("prefs.json.bad")).unwrap();

    assert!(matches!(prefs.clear(), Err(PrefsError::Io(_))));
    assert!(!prefs.contains("k"), "failed clear still empties in-memory state");
    assert_eq!(
        std::fs::read(&fail_path).unwrap(),
        b"{ corrupt",
        "corrupt file must not be overwritten when .bad backup fails on clear",
    );
}

#[test]
fn clear_quarantines_corrupt_store_entry_before_overwriting() {
    let store = MemStore::default();
    let key = store::key("app");
    let bad_key = format!("{key}.bad");
    let mut prefs = store.open("app");
    prefs.set("k", &1u8).unwrap();

    // Backing entry becomes corrupt after opening the handle.
    store.put(&key, "{ corrupt");
    prefs.clear().unwrap();
    assert!(!prefs.contains("k"));
    assert_eq!(store.raw(&bad_key).as_deref(), Some("{ corrupt"));
    assert_eq!(store.raw(&key).as_deref(), Some("{}"));
    assert!(!store.open("app").contains("k"));

    // Non-object JSON is also corrupt and backed up before clearing.
    store.put(&key, "[1, 2]");
    prefs.clear().unwrap();
    assert_eq!(store.raw(&bad_key).as_deref(), Some("[1, 2]"));
    assert_eq!(store.raw(&key).as_deref(), Some("{}"));

    // When .bad cannot be written, clear() fails closed without overwriting the corrupt entry.
    let locked = MemStore { refuse_sets: true, ..MemStore::default() };
    locked.put(&key, "{ corrupt");
    let mut prefs = locked.open("app");
    assert!(matches!(prefs.clear(), Err(PrefsError::QuotaExceeded(_))));
    assert!(!prefs.contains("k"));
    assert_eq!(
        locked.raw(&key).as_deref(),
        Some("{ corrupt"),
        "corrupt entry must not be overwritten when .bad backup fails on clear",
    );
    assert_eq!(locked.raw(&bad_key), None);

    // When reads are refused, clear() fails closed without overwriting the existing entry.
    let unreadable = MemStore { refuse_reads: true, ..MemStore::default() };
    unreadable.put(&key, r#"{"k":1}"#);
    let mut prefs = unreadable.open("app");
    assert!(matches!(prefs.clear(), Err(PrefsError::StorageBlocked(_))));
    assert_eq!(
        unreadable.raw(&key).as_deref(),
        Some(r#"{"k":1}"#),
        "unreadable store entry must not be overwritten on clear",
    );
}

#[test]
fn js_storage_errors_classify_quota_blocked_and_other() {
    use std::error::Error as _;

    assert!(matches!(
        store::classify_js_storage_error(Some("QuotaExceededError"), Some(22), "quota full"),
        PrefsError::QuotaExceeded(ref msg) if msg == "quota full"
    ));
    assert!(matches!(
        store::classify_js_storage_error(Some("NS_ERROR_DOM_QUOTA_REACHED"), Some(1014), "ff quota"),
        PrefsError::QuotaExceeded(ref msg) if msg == "ff quota"
    ));
    assert!(matches!(
        store::classify_js_storage_error(None, Some(22), "DOM Exception 22"),
        PrefsError::QuotaExceeded(_)
    ));
    assert!(matches!(
        store::classify_js_storage_error(None, Some(1014), "legacy ff"),
        PrefsError::QuotaExceeded(_)
    ));
    assert!(matches!(
        store::classify_storage_message("DOMException: QuotaExceededError: exceeded"),
        PrefsError::QuotaExceeded(_)
    ));

    assert!(matches!(
        store::classify_js_storage_error(Some("SecurityError"), Some(18), "operation insecure"),
        PrefsError::StorageBlocked(ref msg) if msg == "operation insecure"
    ));
    assert!(matches!(
        store::classify_js_storage_error(None, Some(18), "DOM Exception 18"),
        PrefsError::StorageBlocked(_)
    ));
    for blocked in [
        "SecurityError",
        "no window",
        "no localStorage",
        "Storage is disabled in private browsing",
        "Failed to read 'localStorage': Access is denied for this document.",
    ] {
        assert!(
            matches!(store::classify_storage_message(blocked), PrefsError::StorageBlocked(_)),
            "expected StorageBlocked for {blocked:?}",
        );
    }

    let other = store::classify_js_storage_error(Some("TypeError"), None, "bad argument");
    assert!(matches!(other, PrefsError::Io(_)));
    assert!(other.source().is_some());

    let quota = PrefsError::QuotaExceeded("full".into());
    assert!(quota.to_string().contains("quota"));
    assert!(quota.source().is_none());
    let blocked = PrefsError::StorageBlocked("denied".into());
    assert!(blocked.to_string().contains("blocked"));
    assert!(blocked.source().is_none());
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn native_disk_full_io_errors_classify_as_quota_exceeded() {
    assert!(matches!(
        classify_io_error(io::Error::from(io::ErrorKind::StorageFull)),
        PrefsError::QuotaExceeded(_)
    ));
    #[cfg(unix)]
    assert!(matches!(
        classify_io_error(io::Error::from_raw_os_error(libc::EDQUOT)),
        PrefsError::QuotaExceeded(_)
    ));
    assert!(matches!(
        classify_io_error(io::Error::from(io::ErrorKind::PermissionDenied)),
        PrefsError::Io(_)
    ));
    assert!(matches!(classify_io_error(io::Error::other("boom")), PrefsError::Io(_)));
}

#[test]
fn is_persistent_flips_on_blocked_storage_but_not_on_quota_failure() {
    let store = MemStore::default();
    let mut prefs = store.open("com.example.live");
    assert!(prefs.is_persistent());
    assert!(prefs.last_save_ok());

    prefs.set("theme", &"dark").unwrap();
    assert!(prefs.is_persistent());
    assert!(prefs.last_save_ok());

    // Quota exhaustion keeps is_persistent() true (freeing space lets future saves succeed)
    // while flipping last_save_ok() to false.
    store.set_write_failure(Some("QuotaExceededError"));
    assert!(matches!(prefs.set("blob", &"large"), Err(PrefsError::QuotaExceeded(_))));
    assert!(prefs.is_persistent(), "quota failure must not mark storage permanently blocked");
    assert!(!prefs.last_save_ok());
    assert_eq!(prefs.get::<String>("blob").as_deref(), Some("large"));

    store.set_write_failure(Some("NS_ERROR_DOM_QUOTA_REACHED"));
    assert!(matches!(prefs.set("blob2", &"large"), Err(PrefsError::QuotaExceeded(_))));
    assert!(prefs.is_persistent());
    assert!(!prefs.last_save_ok());

    store.set_write_failure(None);
    prefs.set("small", &1u8).unwrap();
    assert!(prefs.is_persistent());
    assert!(prefs.last_save_ok());

    // Blocked storage dynamically flips is_persistent() to false and recovers once unblocked.
    store.set_write_failure(Some("SecurityError"));
    assert!(matches!(prefs.set("next", &2u8), Err(PrefsError::StorageBlocked(_))));
    assert!(!prefs.is_persistent(), "SecurityError must flip is_persistent() to false");
    assert!(!prefs.last_save_ok());
    assert_eq!(prefs.get::<u8>("next"), Some(2));

    store.set_write_failure(None);
    prefs.set("next", &3u8).unwrap();
    assert!(prefs.is_persistent(), "a subsequent successful save restores is_persistent()");
    assert!(prefs.last_save_ok());

    // Blocked reload also flips is_persistent() dynamically.
    store.set_read_failure(Some("SecurityError"));
    assert!(!prefs.reload());
    assert!(!prefs.is_persistent());
    store.set_read_failure(None);
    assert!(!prefs.reload());
    assert!(prefs.is_persistent());

    // Unclassified I/O errors flip last_save_ok() without marking storage permanently blocked.
    store.set_write_failure(Some("transient backend error"));
    assert!(matches!(prefs.set("io", &4u8), Err(PrefsError::Io(_))));
    assert!(prefs.is_persistent());
    assert!(!prefs.last_save_ok());
}

#[test]
fn open_time_storage_blocked_retains_store_surfaces_errors_and_recovers() {
    let store = MemStore::default();
    store.set_read_failure(Some("SecurityError"));
    store.set_write_failure(Some("SecurityError"));

    // Initial storage denial must retain the keyed store backend rather than falling back to
    // Memory, starting with is_persistent() == false and last_save_ok() == false.
    let mut prefs = store.open("com.example.denied");
    assert!(!prefs.is_persistent());
    assert!(!prefs.last_save_ok());
    assert!(prefs.path().is_none());

    // Subsequent writes still hit the store and surface StorageBlocked honestly while preserving
    // in-memory values for the current run.
    assert!(matches!(prefs.set("theme", &"dark"), Err(PrefsError::StorageBlocked(_))));
    assert!(!prefs.is_persistent());
    assert!(!prefs.last_save_ok());
    assert_eq!(prefs.get::<String>("theme").as_deref(), Some("dark"));

    assert!(matches!(prefs.remove("theme"), Err(PrefsError::StorageBlocked(_))));
    assert!(!prefs.is_persistent());
    assert!(!prefs.last_save_ok());
    assert!(!prefs.contains("theme"));

    assert!(matches!(prefs.clear(), Err(PrefsError::StorageBlocked(_))));
    assert!(!prefs.is_persistent());
    assert!(!prefs.last_save_ok());

    // Once storage becomes available, writes persist and restore is_persistent() and last_save_ok().
    store.set_read_failure(None);
    store.set_write_failure(None);
    prefs.set("theme", &"light").unwrap();
    assert!(prefs.is_persistent());
    assert!(prefs.last_save_ok());
    assert_eq!(store.open("com.example.denied").get::<String>("theme").as_deref(), Some("light"));

    // Open-time denial with "no localStorage" also retains the store and recovers via reload().
    let disabled = MemStore::default();
    disabled.set_read_failure(Some("no localStorage"));
    disabled.set_write_failure(Some("no localStorage"));
    let mut prefs = disabled.open("com.example.disabled");
    assert!(!prefs.is_persistent());
    assert!(!prefs.last_save_ok());
    assert!(matches!(prefs.set("k", &1u8), Err(PrefsError::StorageBlocked(_))));

    disabled.put(&store::key("com.example.disabled"), r#"{"k":9}"#);
    disabled.set_read_failure(None);
    disabled.set_write_failure(None);
    assert!(prefs.reload());
    assert!(prefs.is_persistent());
    assert_eq!(prefs.get::<u8>("k"), Some(9));
    prefs.set("k", &10u8).unwrap();
    assert!(prefs.is_persistent());
    assert!(prefs.last_save_ok());
    assert_eq!(disabled.open("com.example.disabled").get::<u8>("k"), Some(10));
}

#[test]
fn storage_estimate_parses_valid_and_rejects_malformed_counts() {
    let full = storage::parse_storage_estimate(Some(1_024.0), Some(10_485_760.0)).unwrap();
    assert_eq!(full, StorageEstimate { usage: Some(1_024), quota: Some(10_485_760) });
    assert_eq!(full.remaining(), Some(10_484_736));

    let over = storage::parse_storage_estimate(Some(500.0), Some(200.0)).unwrap();
    assert_eq!(over.remaining(), Some(0));

    let usage_only = storage::parse_storage_estimate(Some(128.9), None).unwrap();
    assert_eq!(usage_only, StorageEstimate { usage: Some(128), quota: None });
    assert_eq!(usage_only.remaining(), None);

    let quota_only = storage::parse_storage_estimate(Some(-5.0), Some(4_096.0)).unwrap();
    assert_eq!(quota_only, StorageEstimate { usage: None, quota: Some(4_096) });
    assert_eq!(quota_only.remaining(), None);

    let zero = storage::parse_storage_estimate(Some(-0.0), Some(0.0)).unwrap();
    assert_eq!(zero, StorageEstimate { usage: Some(0), quota: Some(0) });
    assert_eq!(zero.remaining(), Some(0));

    assert_eq!(storage::parse_storage_estimate(None, None), None);
    assert_eq!(storage::parse_storage_estimate(Some(f64::NAN), Some(f64::INFINITY)), None);
    assert_eq!(storage::parse_storage_estimate(Some(-1.0), Some(f64::NEG_INFINITY)), None);
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn durable_storage_helpers_return_none_on_non_browser_targets() {
    fn poll_ready<F: std::future::Future>(fut: F) -> F::Output {
        let mut fut = std::pin::pin!(fut);
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        match std::future::Future::poll(fut.as_mut(), &mut cx) {
            std::task::Poll::Ready(out) => out,
            std::task::Poll::Pending => panic!("expected immediately-ready future"),
        }
    }

    assert_eq!(poll_ready(storage_persist()), None);
    assert_eq!(poll_ready(storage_persisted()), None);
    assert_eq!(poll_ready(storage_estimate()), None);
}

#[test]
fn prefs_cross_threads() {
    fn send_sync<T: Send + Sync>() {}
    send_sync::<Prefs>();
}
