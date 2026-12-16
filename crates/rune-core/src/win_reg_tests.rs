use super::{CURRENT_USER, LOCAL_MACHINE};
use core::sync::atomic::{AtomicU64, Ordering};
use windows_sys::Win32::System::Registry::{REG_BINARY, REG_MULTI_SZ};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempRegKey {
    path: String,
}

impl TempRegKey {
    fn new(tag: &str) -> Self {
        let pid = std::process::id();
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = format!(r"Software\RuneCoreWinRegTest\{tag}-{pid}-{seq}");
        CURRENT_USER.delete_tree(&path).ok();
        Self { path }
    }
}

impl Drop for TempRegKey {
    fn drop(&mut self) {
        CURRENT_USER.delete_tree(&self.path).ok();
    }
}

#[test]
fn read_windows_current_version_from_hklm() {
    let key = LOCAL_MACHINE
        .open_read(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
        .expect("HKLM CurrentVersion must be readable");
    let product = key.get_string("ProductName").expect("ProductName string");
    assert!(!product.is_empty(), "ProductName must not be empty");
    let build = key.get_string("CurrentBuild").expect("CurrentBuild string");
    assert!(!build.is_empty(), "CurrentBuild must not be empty");
}

#[test]
fn missing_key_returns_hresult_file_not_found() {
    let err = CURRENT_USER
        .open_read(r"Software\RuneCoreWinRegTest\DefinitelyDoesNotExist-999999")
        .err()
        .expect("missing key must fail");
    assert_eq!(err.code(), 0x8007_0002_u32 as i32);
}

#[test]
fn hkcu_round_trip_strings_u32_bytes_multi_sz_and_delete() {
    let guard = TempRegKey::new("crud");
    let key = CURRENT_USER.create_write(&guard.path).expect("create temp key");
    assert!(key.is_empty().expect("new key is empty"));

    // String (including Unicode) & default value ("").
    key.set_string("", "default-val").expect("set default");
    key.set_string("Greeting", "Hello — 日本語").expect("set unicode string");
    assert_eq!(key.get_string("").unwrap(), "default-val");
    assert_eq!(key.get_string("Greeting").unwrap(), "Hello — 日本語");

    // u32 (REG_DWORD).
    key.set_u32("Answer", 42).expect("set u32");
    assert_eq!(key.get_u32("Answer").unwrap(), 42);
    assert!(key.get_string("Answer").is_err(), "type mismatch must error");

    // Raw bytes (REG_BINARY).
    let payload = [0xDEu8, 0xAD, 0xBE, 0xEF];
    key.set_bytes("Blob", REG_BINARY, &payload).expect("set bytes");
    let raw_val = key.get_value("Blob").expect("get_value");
    assert_eq!(raw_val.ty(), REG_BINARY);
    assert_eq!(raw_val.as_bytes(), &payload);
    assert_eq!(key.get_bytes("Blob").unwrap(), payload);

    // Zero-length REG_BINARY round-trip.
    key.set_bytes("EmptyBlob", REG_BINARY, &[]).expect("set empty bytes");
    assert!(key.get_bytes("EmptyBlob").unwrap().is_empty());
    key.delete_value("EmptyBlob").expect("delete EmptyBlob");

    // REG_MULTI_SZ round-trip.
    let mut multi_bytes = Vec::new();
    for s in ["en-US", "ja-JP"] {
        for u in s.encode_utf16() {
            multi_bytes.extend_from_slice(&u.to_le_bytes());
        }
        multi_bytes.extend_from_slice(&0u16.to_le_bytes());
    }
    multi_bytes.extend_from_slice(&0u16.to_le_bytes());
    key.set_bytes("Languages", REG_MULTI_SZ, &multi_bytes).expect("set multi_sz");
    assert_eq!(
        key.get_multi_string("Languages").unwrap(),
        vec!["en-US".to_owned(), "ja-JP".to_owned()]
    );

    // Subkeys & enumeration.
    let child = key.create_write("ChildA").expect("create ChildA");
    child.set_string("K", "V").expect("set child value");
    drop(child);

    assert!(!key.is_empty().unwrap());
    let subkeys = key.subkey_names().expect("subkey_names");
    assert_eq!(subkeys, vec!["ChildA".to_owned()]);
    let mut vals = key.value_names().expect("value_names");
    vals.sort();
    assert_eq!(vals, vec!["", "Answer", "Blob", "Greeting", "Languages"]);

    // Delete value & tree.
    key.delete_value("Answer").expect("delete Answer");
    assert!(key.get_u32("Answer").is_err());

    key.delete_tree("ChildA").expect("delete ChildA tree");
    assert!(key.open_read("ChildA").is_err());

    drop(key);
    CURRENT_USER.delete_tree(&guard.path).expect("delete root temp tree");
    assert!(CURRENT_USER.open_read(&guard.path).is_err());
}

#[test]
fn rejects_interior_nul_in_paths_and_names() {
    assert!(CURRENT_USER.open_read("Software\\Bad\0Key").is_err());
    let guard = TempRegKey::new("nul");
    let key = CURRENT_USER.create_write(&guard.path).expect("create key");
    assert!(key.set_string("bad\0name", "v").is_err());
    assert!(key.set_string("good", "bad\0val").is_err());
}

#[test]
fn open_empty_subkey_on_predefined_hive_stays_valid_after_drop() {
    let reopened = CURRENT_USER.open_read("").expect("open HKCU root with empty subkey");
    drop(reopened);
    // Predefined hive must still be usable after dropping the empty-subkey handle.
    let software = CURRENT_USER.open_read("Software").expect("HKCU\\Software still readable");
    drop(software);
}