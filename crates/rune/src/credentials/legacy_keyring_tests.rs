//! Tests for opt-in Windows legacy `keyring` migration (`{account}.{service}` + UTF-16LE).

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use super::windows::{
    CredOps, MAX_CREDENTIAL_BLOB_SIZE, MAX_USERNAME_LENGTH, account_target_name,
    decode_utf16le_password, legacy_keyring_target_name, migrate_legacy_keyring_with,
    read_account_with, read_with, write_account_with, write_with,
};
use super::{Credential, CredentialError, Credentials};

fn encode_utf16le(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

fn decode_wide(slice: &[u16]) -> String {
    let len = slice.iter().position(|&u| u == 0).unwrap_or(slice.len());
    String::from_utf16_lossy(&slice[..len])
}

#[derive(Default)]
struct FakeCredManager {
    entries: RefCell<BTreeMap<String, (String, Vec<u8>)>>,
    fail_write: Cell<bool>,
    fail_delete: Cell<bool>,
    write_calls: Cell<usize>,
    delete_calls: Cell<usize>,
}

impl CredOps for FakeCredManager {
    fn cred_write(
        &self,
        target: &mut [u16],
        user: &mut [u16],
        secret: &[u8],
    ) -> Result<(), CredentialError> {
        self.write_calls.set(self.write_calls.get() + 1);
        if self.fail_write.get() {
            return Err(CredentialError::Denied);
        }
        let key = decode_wide(target).to_lowercase();
        let account = decode_wide(user);
        self.entries
            .borrow_mut()
            .insert(key, (account, secret.to_vec()));
        Ok(())
    }

    fn cred_read(&self, target: &[u16]) -> Result<Option<Credential>, CredentialError> {
        let key = decode_wide(target).to_lowercase();
        Ok(self
            .entries
            .borrow()
            .get(&key)
            .map(|(account, secret)| Credential::new(account.clone(), secret.clone())))
    }

    fn cred_delete(&self, target: &[u16]) -> Result<bool, CredentialError> {
        self.delete_calls.set(self.delete_calls.get() + 1);
        if self.fail_delete.get() {
            return Err(CredentialError::Denied);
        }
        let key = decode_wide(target).to_lowercase();
        Ok(self.entries.borrow_mut().remove(&key).is_some())
    }
}

#[test]
fn legacy_keyring_target_name_formats_account_dot_service() {
    assert_eq!(
        legacy_keyring_target_name("com.example.app", "session"),
        "session.com.example.app"
    );
    assert_eq!(legacy_keyring_target_name("svc", "alice"), "alice.svc");
    assert_ne!(
        legacy_keyring_target_name("svc", "alice"),
        account_target_name("svc", "alice")
    );
    // Legacy format is non-injective across `.`, while Rune's composite target stays distinct.
    assert_eq!(
        legacy_keyring_target_name("a.b", "c"),
        legacy_keyring_target_name("b", "c.a")
    );
    assert_ne!(
        account_target_name("a.b", "c"),
        account_target_name("b", "c.a")
    );
}

#[test]
fn decode_utf16le_password_handles_valid_and_rejects_invalid_blobs() {
    assert_eq!(decode_utf16le_password(b"").unwrap().as_slice(), b"");
    assert_eq!(
        decode_utf16le_password(&encode_utf16le("s3cr3t!"))
            .unwrap()
            .as_slice(),
        b"s3cr3t!"
    );
    assert_eq!(
        decode_utf16le_password(&encode_utf16le("a\0b"))
            .unwrap()
            .as_slice(),
        b"a\0b"
    );
    let bmp = "café-日本語";
    assert_eq!(
        decode_utf16le_password(&encode_utf16le(bmp))
            .unwrap()
            .as_slice(),
        bmp.as_bytes()
    );
    let emoji = "🔑token🚀";
    assert_eq!(
        decode_utf16le_password(&encode_utf16le(emoji))
            .unwrap()
            .as_slice(),
        emoji.as_bytes()
    );

    // Odd byte counts and unpaired surrogates fail with Invalid.
    for bad in [
        [0x61u8].as_slice(),
        b"abc".as_slice(),
        [0x00, 0xD8].as_slice(),
        [0x00, 0xDC].as_slice(),
        [0x00, 0xD8, b'a', 0x00].as_slice(),
        [b'o', 0x00, b'k', 0x00, 0x00, 0xD8].as_slice(),
    ] {
        assert_eq!(
            decode_utf16le_password(bad).err(),
            Some(CredentialError::Invalid),
            "expected Invalid for {bad:02x?}"
        );
    }

    // 2-byte UTF-16LE BMP chars expand to 3-byte UTF-8 and respect MAX_CREDENTIAL_BLOB_SIZE.
    let fits = "中".repeat(MAX_CREDENTIAL_BLOB_SIZE / 3);
    assert_eq!(
        decode_utf16le_password(&encode_utf16le(&fits))
            .unwrap()
            .as_slice(),
        fits.as_bytes()
    );
    let too_big = "中".repeat(MAX_CREDENTIAL_BLOB_SIZE / 3 + 1);
    assert_eq!(
        decode_utf16le_password(&encode_utf16le(&too_big)).err(),
        Some(CredentialError::Invalid)
    );
}

#[test]
fn windows_migrate_legacy_keyring_password_secret_and_failure_safety() {
    let fake = FakeCredManager::default();

    // Missing legacy entry is a no-op with zero writes or deletes.
    assert_eq!(
        migrate_legacy_keyring_with(&fake, "com.example.app", "alice", true),
        Ok(false)
    );
    assert_eq!(fake.write_calls.get(), 0);
    assert_eq!(fake.delete_calls.get(), 0);

    // UTF-16LE password migration decodes to UTF-8, writes the new slot, and deletes legacy.
    write_with(
        &fake,
        "alice.com.example.app",
        "alice",
        &encode_utf16le("p@ss🔑"),
    )
    .unwrap();
    assert_eq!(
        migrate_legacy_keyring_with(&fake, "com.example.app", "alice", true),
        Ok(true)
    );
    let migrated = read_account_with(&fake, "com.example.app", "alice")
        .unwrap()
        .expect("migrated entry");
    assert_eq!(migrated.account(), "alice");
    assert_eq!(migrated.secret(), "p@ss🔑".as_bytes());
    assert_eq!(read_with(&fake, "alice.com.example.app"), Ok(None));
    assert_eq!(
        migrate_legacy_keyring_with(&fake, "com.example.app", "alice", true),
        Ok(false)
    );

    // Raw secret migration preserves bytes verbatim; password mode rejects invalid UTF-16LE.
    let raw_bytes = [0xFFu8, 0xFE, 0x00, 0xD8, 0x42, 0x99];
    write_with(&fake, "raw.com.example.app", "raw", &raw_bytes).unwrap();
    assert_eq!(
        migrate_legacy_keyring_with(&fake, "com.example.app", "raw", true),
        Err(CredentialError::Invalid)
    );
    assert_eq!(
        read_with(&fake, "raw.com.example.app")
            .unwrap()
            .unwrap()
            .secret(),
        &raw_bytes
    );
    assert_eq!(
        migrate_legacy_keyring_with(&fake, "com.example.app", "raw", false),
        Ok(true)
    );
    assert_eq!(
        read_account_with(&fake, "com.example.app", "raw")
            .unwrap()
            .unwrap()
            .secret(),
        &raw_bytes
    );
    assert_eq!(read_with(&fake, "raw.com.example.app"), Ok(None));

    // Even-length UTF-8 bytes under secret mode are not reinterpreted as UTF-16LE.
    write_with(&fake, "utf8.svc", "utf8", b"abcdef").unwrap();
    assert_eq!(
        migrate_legacy_keyring_with(&fake, "svc", "utf8", false),
        Ok(true)
    );
    assert_eq!(
        read_account_with(&fake, "svc", "utf8")
            .unwrap()
            .unwrap()
            .secret(),
        b"abcdef"
    );

    // Write failure must leave the legacy entry intact and never call delete.
    write_with(&fake, "keep.svc", "keep", &encode_utf16le("secret")).unwrap();
    let deletes_before = fake.delete_calls.get();
    fake.fail_write.set(true);
    assert_eq!(
        migrate_legacy_keyring_with(&fake, "svc", "keep", true),
        Err(CredentialError::Denied)
    );
    fake.fail_write.set(false);
    assert_eq!(fake.delete_calls.get(), deletes_before);
    assert_eq!(
        read_with(&fake, "keep.svc").unwrap().unwrap().secret(),
        encode_utf16le("secret").as_slice()
    );
    assert_eq!(read_account_with(&fake, "svc", "keep"), Ok(None));

    // Delete failure keeps the newly written entry and surfaces the error.
    fake.fail_delete.set(true);
    assert_eq!(
        migrate_legacy_keyring_with(&fake, "svc", "keep", true),
        Err(CredentialError::Denied)
    );
    fake.fail_delete.set(false);
    assert_eq!(
        read_account_with(&fake, "svc", "keep")
            .unwrap()
            .unwrap()
            .secret(),
        b"secret"
    );

    // Existing Rune entry is never overwritten and its legacy entry is left untouched.
    write_account_with(&fake, "svc", "keep", b"fresh").unwrap();
    assert_eq!(
        migrate_legacy_keyring_with(&fake, "svc", "keep", true),
        Ok(false)
    );
    assert_eq!(
        read_account_with(&fake, "svc", "keep")
            .unwrap()
            .unwrap()
            .secret(),
        b"fresh"
    );
    assert!(read_with(&fake, "keep.svc").unwrap().is_some());

    // Mismatched `UserName` (dot collision or casing) is neither copied nor deleted.
    write_with(&fake, "c.a.b", "c.a", &encode_utf16le("owner-ca")).unwrap();
    assert_eq!(
        migrate_legacy_keyring_with(&fake, "a.b", "c", true),
        Ok(false)
    );
    assert_eq!(read_account_with(&fake, "a.b", "c"), Ok(None));
    assert!(read_with(&fake, "c.a.b").unwrap().is_some());
    assert_eq!(
        migrate_legacy_keyring_with(&fake, "b", "c.a", true),
        Ok(true)
    );
    assert_eq!(
        read_account_with(&fake, "b", "c.a")
            .unwrap()
            .unwrap()
            .secret(),
        b"owner-ca"
    );

    write_with(&fake, "Alice.case", "Alice", &encode_utf16le("upper")).unwrap();
    assert_eq!(
        migrate_legacy_keyring_with(&fake, "case", "alice", true),
        Ok(false)
    );
    assert_eq!(
        migrate_legacy_keyring_with(&fake, "case", "Alice", true),
        Ok(true)
    );

    // Empty `UserName` legacy entries still migrate cleanly.
    write_with(&fake, "nouser.svc", "", &encode_utf16le("ok")).unwrap();
    assert_eq!(
        migrate_legacy_keyring_with(&fake, "svc", "nouser", true),
        Ok(true)
    );
    assert_eq!(
        read_account_with(&fake, "svc", "nouser")
            .unwrap()
            .unwrap()
            .secret(),
        b"ok"
    );

    // Oversized account names fail validation before touching CredOps.
    let over = "u".repeat(MAX_USERNAME_LENGTH);
    assert_eq!(
        migrate_legacy_keyring_with(&fake, "svc", &over, true),
        Err(CredentialError::Invalid)
    );
}

#[test]
fn credentials_migrate_legacy_keyring_validates_and_is_noop_on_memory_and_non_windows() {
    let mem = Credentials::memory();
    for (svc, acct, err) in [
        ("", "a", CredentialError::Empty),
        ("s", "", CredentialError::Empty),
        ("s\0v", "a", CredentialError::Invalid),
        ("s", "a\0b", CredentialError::Invalid),
    ] {
        assert_eq!(
            mem.migrate_legacy_keyring_password(svc, acct),
            Err(err.clone())
        );
        assert_eq!(mem.migrate_legacy_keyring_secret(svc, acct), Err(err));
    }
    mem.write_account("svc", "acct", b"live").unwrap();
    assert_eq!(
        mem.migrate_legacy_keyring_password("svc", "acct"),
        Ok(false)
    );
    assert_eq!(mem.migrate_legacy_keyring_secret("svc", "acct"), Ok(false));
    assert_eq!(
        mem.read_account("svc", "acct").unwrap().unwrap().secret(),
        b"live"
    );

    #[cfg(not(target_os = "windows"))]
    {
        let sys = Credentials {
            store: super::Store::System,
        };
        assert_eq!(
            sys.migrate_legacy_keyring_password("svc", "acct"),
            Ok(false)
        );
        assert_eq!(sys.migrate_legacy_keyring_secret("svc", "acct"), Ok(false));
    }
}
