use std::sync::Barrier;

use super::{CredentialError, Credentials};

#[test]
fn memory_exact_account_crud_keeps_sibling_accounts_isolated() {
    let store = Credentials::memory();
    assert_eq!(store.read_account("com.example.api", "alice"), Ok(None));

    store.write_account("com.example.api", "alice", b"alpha").unwrap();
    store.write_account("com.example.api", "bob", b"beta").unwrap();
    store.write_account("com.example.api", "Alice", b"upper").unwrap();
    store.write_account("com.example.other", "alice", b"other").unwrap();

    let alice = store.read_account("com.example.api", "alice").unwrap().unwrap();
    let bob = store.read_account("com.example.api", "bob").unwrap().unwrap();
    let upper = store.read_account("com.example.api", "Alice").unwrap().unwrap();
    let other = store.read_account("com.example.other", "alice").unwrap().unwrap();
    assert_eq!((alice.account(), alice.secret()), ("alice", &b"alpha"[..]));
    assert_eq!((bob.account(), bob.secret()), ("bob", &b"beta"[..]));
    assert_eq!((upper.account(), upper.secret()), ("Alice", &b"upper"[..]));
    assert_eq!((other.account(), other.secret()), ("alice", &b"other"[..]));
    assert_eq!(store.read_account("com.example.api", "carol"), Ok(None));

    // Overwriting one account replaces only that entry.
    store.write_account("com.example.api", "alice", b"alpha-v2").unwrap();
    assert_eq!(store.read_account("com.example.api", "alice").unwrap().unwrap().secret(), b"alpha-v2");
    assert_eq!(store.read_account("com.example.api", "bob").unwrap().unwrap().secret(), b"beta");

    // Deleting one account leaves siblings intact and is idempotent.
    assert_eq!(store.delete_account("com.example.api", "alice"), Ok(true));
    assert_eq!(store.delete_account("com.example.api", "alice"), Ok(false));
    assert_eq!(store.read_account("com.example.api", "alice"), Ok(None));
    assert_eq!(store.read_account("com.example.api", "bob").unwrap().unwrap().secret(), b"beta");
    assert_eq!(store.read_account("com.example.api", "Alice").unwrap().unwrap().secret(), b"upper");

    // Deleting the remaining accounts cleans up the service entry so `delete(service)` reports false.
    assert_eq!(store.delete_account("com.example.api", "bob"), Ok(true));
    assert_eq!(store.delete_account("com.example.api", "Alice"), Ok(true));
    assert_eq!(store.read("com.example.api"), Ok(None));
    assert_eq!(store.delete("com.example.api"), Ok(false));
    assert_eq!(store.read_account("com.example.other", "alice").unwrap().unwrap().secret(), b"other");
}

#[test]
fn memory_exact_account_validation_and_redaction() {
    let store = Credentials::memory();
    store.write_account("svc", "alice", b"super-secret-token").unwrap();

    // Empty service or account is rejected with `Empty`.
    assert_eq!(store.read_account("", "alice"), Err(CredentialError::Empty));
    assert_eq!(store.write_account("", "alice", b"x"), Err(CredentialError::Empty));
    assert_eq!(store.delete_account("", "alice"), Err(CredentialError::Empty));
    assert_eq!(store.read_account("svc", ""), Err(CredentialError::Empty));
    assert_eq!(store.write_account("svc", "", b"x"), Err(CredentialError::Empty));
    assert_eq!(store.delete_account("svc", ""), Err(CredentialError::Empty));

    // Embedded NUL in either component is rejected with `Invalid`.
    assert_eq!(store.read_account("s\0", "alice"), Err(CredentialError::Invalid));
    assert_eq!(store.write_account("s\0", "alice", b"x"), Err(CredentialError::Invalid));
    assert_eq!(store.delete_account("s\0", "alice"), Err(CredentialError::Invalid));
    assert_eq!(store.read_account("svc", "a\0"), Err(CredentialError::Invalid));
    assert_eq!(store.write_account("svc", "a\0", b"x"), Err(CredentialError::Invalid));
    assert_eq!(store.delete_account("svc", "a\0"), Err(CredentialError::Invalid));

    // Failed writes leave existing credentials intact.
    assert_eq!(store.read_account("svc", "alice").unwrap().unwrap().secret(), b"super-secret-token");

    // Backward compatibility: service-only `write` still allows an empty account.
    store.write("svc-anon", "", b"anon-secret").unwrap();
    let anon = store.read("svc-anon").unwrap().unwrap();
    assert_eq!((anon.account(), anon.secret()), ("", &b"anon-secret"[..]));

    // Debug and Display never expose secrets.
    let shown = format!("{:?}", store.read_account("svc", "alice").unwrap());
    assert!(shown.contains("alice") && shown.contains("<redacted>") && !shown.contains("super-secret"), "{shown}");
    let err_msg = CredentialError::Empty.to_string();
    assert!(err_msg.contains("service") && err_msg.contains("account"), "{err_msg}");
}

#[test]
fn memory_exact_account_interoperates_with_service_methods_and_clones() {
    let store = Credentials::memory();
    store.write("svc", "alice", b"from-service-write").unwrap();
    assert_eq!(store.read_account("svc", "alice").unwrap().unwrap().secret(), b"from-service-write");

    store.clone().write_account("svc", "bob", b"from-account-write").unwrap();
    assert_eq!(store.read_account("svc", "alice").unwrap().unwrap().secret(), b"from-service-write");
    assert_eq!(store.read_account("svc", "bob").unwrap().unwrap().secret(), b"from-account-write");
    assert_eq!(Credentials::memory().read_account("svc", "bob"), Ok(None));

    // Service-only `delete` clears every account under the service.
    assert_eq!(store.delete("svc"), Ok(true));
    assert_eq!(store.read_account("svc", "alice"), Ok(None));
    assert_eq!(store.read_account("svc", "bob"), Ok(None));
    assert_eq!(store.delete("svc"), Ok(false));

    // Service-only `write` after multi-account entries replaces the whole service.
    store.write_account("svc", "a", b"1").unwrap();
    store.write_account("svc", "b", b"2").unwrap();
    store.write("svc", "only", b"3").unwrap();
    assert_eq!(store.read_account("svc", "a"), Ok(None));
    assert_eq!(store.read_account("svc", "b"), Ok(None));
    assert_eq!(store.read_account("svc", "only").unwrap().unwrap().secret(), b"3");
}

#[test]
fn memory_concurrent_delete_account_reports_true_once_and_preserves_siblings() {
    const THREADS: usize = 8;
    let store = Credentials::memory();
    store.write_account("svc", "target", b"bye").unwrap();
    store.write_account("svc", "sibling", b"keep").unwrap();
    let barrier = Barrier::new(THREADS);

    let (removed, absent) = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..THREADS)
            .map(|_| {
                let s = store.clone();
                let b = &barrier;
                scope.spawn(move || {
                    b.wait();
                    s.delete_account("svc", "target")
                })
            })
            .collect();
        let (mut r, mut a) = (0, 0);
        for handle in handles {
            match handle.join() {
                Ok(Ok(true)) => r += 1,
                Ok(Ok(false)) => a += 1,
                other => panic!("unexpected concurrent delete_account result: {other:?}"),
            }
        }
        (r, a)
    });

    assert_eq!((removed, absent), (1, THREADS - 1));
    assert_eq!(store.read_account("svc", "target"), Ok(None));
    assert_eq!(store.read_account("svc", "sibling").unwrap().unwrap().secret(), b"keep");
}

mod apple_account_seam_tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::ffi::c_void;

    use super::super::apple::{
        CFDataRef, CFDictionaryRef, CFIndex, CFStringRef, CFTypeRef, Constants,
        ERR_SEC_AUTH_FAILED, ERR_SEC_DUPLICATE_ITEM, ERR_SEC_INTERACTION_NOT_ALLOWED,
        ERR_SEC_ITEM_NOT_FOUND, ERR_SEC_USER_CANCELED, KeychainOps, OSStatus, delete_account_with,
        delete_with, read_account_with, read_with, write_account_with, write_with,
    };
    use super::CredentialError;

    const K_BOOL_TRUE: CFTypeRef = 1usize as CFTypeRef;
    const K_CLASS: CFStringRef = 2usize as CFStringRef;
    const K_CLASS_GENERIC: CFStringRef = 3usize as CFStringRef;
    const K_ATTR_SERVICE: CFStringRef = 4usize as CFStringRef;
    const K_ATTR_ACCOUNT: CFStringRef = 5usize as CFStringRef;
    const K_VALUE_DATA: CFStringRef = 6usize as CFStringRef;
    const K_RETURN_DATA: CFStringRef = 7usize as CFStringRef;
    const K_RETURN_ATTRS: CFStringRef = 8usize as CFStringRef;
    const K_MATCH_LIMIT: CFStringRef = 9usize as CFStringRef;
    const K_MATCH_LIMIT_ONE: CFStringRef = 10usize as CFStringRef;
    const K_MATCH_LIMIT_ALL: CFStringRef = 11usize as CFStringRef;
    const ERR_SEC_PARAM: OSStatus = -50;

    #[derive(Clone)]
    enum Obj {
        Str(String),
        Data(Vec<u8>),
        Dict(BTreeMap<usize, usize>),
        ResultDict {
            map: BTreeMap<usize, usize>,
            owned_children: Vec<usize>,
        },
    }

    #[derive(Default)]
    struct State {
        next_handle: usize,
        objects: BTreeMap<usize, Obj>,
        items: Vec<(String, String, Vec<u8>)>,
        fail_string_on: Option<usize>,
        string_calls: usize,
        fail_data: bool,
        fail_dict_on: Option<usize>,
        dict_calls: usize,
        sec_calls: usize,
        copy_matching_calls: usize,
        last_delete_match_limit: Option<usize>,
        forced_status: Option<OSStatus>,
    }

    struct AccountKeychain {
        macos_mode: bool,
        state: RefCell<State>,
    }

    impl AccountKeychain {
        fn new(macos_mode: bool) -> Self {
            Self {
                macos_mode,
                state: RefCell::new(State { next_handle: 100, ..State::default() }),
            }
        }

        fn alloc(&self, obj: Obj) -> CFTypeRef {
            let mut st = self.state.borrow_mut();
            let id = st.next_handle;
            st.next_handle += 1;
            st.objects.insert(id, obj);
            id as *const c_void
        }

        fn live_refs(&self) -> usize {
            self.state.borrow().objects.len()
        }

        fn get_str(&self, ptr: CFTypeRef) -> Option<String> {
            match self.state.borrow().objects.get(&(ptr as usize)) {
                Some(Obj::Str(s)) => Some(s.clone()),
                _ => None,
            }
        }

        fn get_data(&self, ptr: CFTypeRef) -> Option<Vec<u8>> {
            match self.state.borrow().objects.get(&(ptr as usize)) {
                Some(Obj::Data(d)) => Some(d.clone()),
                _ => None,
            }
        }

        fn get_dict(&self, ptr: CFTypeRef) -> BTreeMap<usize, usize> {
            match self.state.borrow().objects.get(&(ptr as usize)) {
                Some(Obj::Dict(m)) | Some(Obj::ResultDict { map: m, .. }) => m.clone(),
                _ => panic!("expected fake CFDictionary"),
            }
        }
    }

    impl KeychainOps for AccountKeychain {
        fn constants(&self) -> Constants {
            Constants {
                k_bool_true: K_BOOL_TRUE,
                k_class: K_CLASS,
                k_class_generic_password: K_CLASS_GENERIC,
                k_attr_service: K_ATTR_SERVICE,
                k_attr_account: K_ATTR_ACCOUNT,
                k_value_data: K_VALUE_DATA,
                k_return_data: K_RETURN_DATA,
                k_return_attributes: K_RETURN_ATTRS,
                k_match_limit: K_MATCH_LIMIT,
                k_match_limit_one: K_MATCH_LIMIT_ONE,
                k_match_limit_all: self.macos_mode.then_some(K_MATCH_LIMIT_ALL),
            }
        }

        fn cf_release(&self, cf: CFTypeRef) {
            let mut st = self.state.borrow_mut();
            let removed = st.objects.remove(&(cf as usize));
            assert!(removed.is_some(), "double or unknown CFRelease");
            if let Some(Obj::ResultDict { owned_children, .. }) = removed {
                for child in owned_children {
                    st.objects.remove(&child);
                }
            }
        }

        fn cf_string_create(&self, bytes: &[u8]) -> CFStringRef {
            let mut st = self.state.borrow_mut();
            st.string_calls += 1;
            if st.fail_string_on == Some(st.string_calls) {
                return std::ptr::null();
            }
            drop(st);
            self.alloc(Obj::Str(String::from_utf8_lossy(bytes).into_owned()))
        }

        fn cf_data_create(&self, bytes: &[u8]) -> CFDataRef {
            if self.state.borrow().fail_data {
                return std::ptr::null();
            }
            self.alloc(Obj::Data(bytes.to_vec()))
        }

        fn cf_dictionary_create(&self, keys: &[CFTypeRef], values: &[CFTypeRef]) -> CFDictionaryRef {
            let mut st = self.state.borrow_mut();
            assert!(!keys.iter().any(|p| p.is_null()) && !values.iter().any(|p| p.is_null()));
            st.dict_calls += 1;
            if st.fail_dict_on == Some(st.dict_calls) {
                return std::ptr::null();
            }
            let mut map = BTreeMap::new();
            for (&k, &v) in keys.iter().zip(values.iter()) {
                map.insert(k as usize, v as usize);
            }
            drop(st);
            self.alloc(Obj::Dict(map))
        }

        fn cf_dictionary_get_value(&self, dict: CFDictionaryRef, key: CFTypeRef) -> CFTypeRef {
            self.get_dict(dict).get(&(key as usize)).copied().unwrap_or(0) as CFTypeRef
        }

        fn cf_string_to_rust(&self, s: CFStringRef) -> String {
            self.get_str(s).unwrap_or_default()
        }

        fn cf_data_length(&self, d: CFDataRef) -> CFIndex {
            self.get_data(d).map_or(0, |b| b.len() as CFIndex)
        }

        fn cf_data_copy_bytes(&self, d: CFDataRef, len: usize) -> Vec<u8> {
            let bytes = self.get_data(d).unwrap_or_default();
            bytes[..len.min(bytes.len())].to_vec()
        }

        fn sec_item_update(&self, query: CFDictionaryRef, changes: CFDictionaryRef) -> OSStatus {
            self.state.borrow_mut().sec_calls += 1;
            if let Some(code) = self.state.borrow().forced_status {
                return code;
            }
            let q = self.get_dict(query);
            let ch = self.get_dict(changes);
            let svc = self.get_str(q[&(K_ATTR_SERVICE as usize)] as CFTypeRef).unwrap();
            let q_acct = q.get(&(K_ATTR_ACCOUNT as usize)).and_then(|&p| self.get_str(p as CFTypeRef));
            let ch_acct = ch.get(&(K_ATTR_ACCOUNT as usize)).and_then(|&p| self.get_str(p as CFTypeRef));
            let data = self.get_data(ch[&(K_VALUE_DATA as usize)] as CFTypeRef).unwrap();
            let mut st = self.state.borrow_mut();
            let matches: Vec<usize> = st
                .items
                .iter()
                .enumerate()
                .filter(|(_, (s, a, _))| s == &svc && q_acct.as_ref().is_none_or(|want| a == want))
                .map(|(i, _)| i)
                .collect();
            if matches.is_empty() {
                return ERR_SEC_ITEM_NOT_FOUND;
            }
            if matches.len() > 1 {
                return ERR_SEC_DUPLICATE_ITEM;
            }
            let idx = matches[0];
            let next_acct = ch_acct.unwrap_or_else(|| st.items[idx].1.clone());
            st.items[idx] = (svc, next_acct, data);
            0
        }

        fn sec_item_add(&self, attributes: CFDictionaryRef) -> OSStatus {
            self.state.borrow_mut().sec_calls += 1;
            if let Some(code) = self.state.borrow().forced_status {
                return code;
            }
            let a = self.get_dict(attributes);
            let svc = self.get_str(a[&(K_ATTR_SERVICE as usize)] as CFTypeRef).unwrap();
            let acct = self.get_str(a[&(K_ATTR_ACCOUNT as usize)] as CFTypeRef).unwrap();
            let data = self.get_data(a[&(K_VALUE_DATA as usize)] as CFTypeRef).unwrap();
            let mut st = self.state.borrow_mut();
            if st.items.iter().any(|(s, u, _)| s == &svc && u == &acct) {
                return ERR_SEC_DUPLICATE_ITEM;
            }
            st.items.push((svc, acct, data));
            0
        }

        fn sec_item_copy_matching(&self, query: CFDictionaryRef) -> (OSStatus, CFTypeRef) {
            {
                let mut st = self.state.borrow_mut();
                st.sec_calls += 1;
                st.copy_matching_calls += 1;
                if let Some(code) = st.forced_status {
                    return (code, std::ptr::null());
                }
            }
            let q = self.get_dict(query);
            let svc = self.get_str(q[&(K_ATTR_SERVICE as usize)] as CFTypeRef).unwrap();
            let q_acct = q.get(&(K_ATTR_ACCOUNT as usize)).and_then(|&p| self.get_str(p as CFTypeRef));
            let found = self
                .state
                .borrow()
                .items
                .iter()
                .find(|(s, a, _)| s == &svc && q_acct.as_ref().is_none_or(|want| a == want))
                .cloned();
            let Some((_, acct, data)) = found else {
                return (ERR_SEC_ITEM_NOT_FOUND, std::ptr::null());
            };
            let acct_ref = self.alloc(Obj::Str(acct));
            let data_ref = self.alloc(Obj::Data(data));
            let mut map = BTreeMap::new();
            map.insert(K_ATTR_ACCOUNT as usize, acct_ref as usize);
            map.insert(K_VALUE_DATA as usize, data_ref as usize);
            (0, self.alloc(Obj::ResultDict { map, owned_children: vec![acct_ref as usize, data_ref as usize] }))
        }

        fn sec_item_delete(&self, query: CFDictionaryRef) -> OSStatus {
            self.state.borrow_mut().sec_calls += 1;
            if let Some(code) = self.state.borrow().forced_status {
                return code;
            }
            let q = self.get_dict(query);
            let svc = self.get_str(q[&(K_ATTR_SERVICE as usize)] as CFTypeRef).unwrap();
            let q_acct = q.get(&(K_ATTR_ACCOUNT as usize)).and_then(|&p| self.get_str(p as CFTypeRef));
            let match_limit = q.get(&(K_MATCH_LIMIT as usize)).copied();
            self.state.borrow_mut().last_delete_match_limit = match_limit;
            if !self.macos_mode && match_limit.is_some() {
                return ERR_SEC_PARAM;
            }
            let delete_all = !self.macos_mode || match_limit == Some(K_MATCH_LIMIT_ALL as usize);
            let mut st = self.state.borrow_mut();
            let before = st.items.len();
            if delete_all {
                st.items.retain(|(s, a, _)| !(s == &svc && q_acct.as_ref().is_none_or(|want| a == want)));
            } else if let Some(pos) = st
                .items
                .iter()
                .position(|(s, a, _)| s == &svc && q_acct.as_ref().is_none_or(|want| a == want))
            {
                st.items.remove(pos);
            }
            if st.items.len() == before { ERR_SEC_ITEM_NOT_FOUND } else { 0 }
        }
    }

    #[test]
    fn apple_exact_account_crud_isolates_siblings_on_macos_and_ios() {
        for macos_mode in [true, false] {
            let fake = AccountKeychain::new(macos_mode);

            write_account_with(&fake, "svc", "alice", b"a1").unwrap();
            write_account_with(&fake, "svc", "bob", b"b1").unwrap();
            assert_eq!(fake.live_refs(), 0);

            // Exact reads return the requested account; missing account returns None.
            let a = read_account_with(&fake, "svc", "alice").unwrap().unwrap();
            let b = read_account_with(&fake, "svc", "bob").unwrap().unwrap();
            assert_eq!((a.account(), a.secret()), ("alice", &b"a1"[..]));
            assert_eq!((b.account(), b.secret()), ("bob", &b"b1"[..]));
            assert_eq!(read_account_with(&fake, "svc", "carol"), Ok(None));

            // Updating alice updates in place without errSecDuplicateItem or touching bob.
            write_account_with(&fake, "svc", "alice", b"a2").unwrap();
            assert_eq!(read_account_with(&fake, "svc", "alice").unwrap().unwrap().secret(), b"a2");
            assert_eq!(read_account_with(&fake, "svc", "bob").unwrap().unwrap().secret(), b"b1");

            // delete_account_with omits kSecMatchLimit, never reads secrets, and preserves bob.
            let reads_before = fake.state.borrow().copy_matching_calls;
            assert_eq!(delete_account_with(&fake, "svc", "alice"), Ok(true));
            assert_eq!(fake.state.borrow().last_delete_match_limit, None);
            assert_eq!(fake.state.borrow().copy_matching_calls, reads_before);
            assert_eq!(delete_account_with(&fake, "svc", "alice"), Ok(false));
            assert_eq!(read_account_with(&fake, "svc", "alice"), Ok(None));
            assert_eq!(read_account_with(&fake, "svc", "bob").unwrap().unwrap().secret(), b"b1");

            // Interop: service-wide delete clears remaining accounts; service write is visible to read_account.
            write_account_with(&fake, "svc", "carol", b"c1").unwrap();
            assert_eq!(delete_with(&fake, "svc"), Ok(true));
            assert!(fake.state.borrow().items.is_empty());

            write_with(&fake, "svc", "legacy", b"l1").unwrap();
            assert_eq!(read_account_with(&fake, "svc", "legacy").unwrap().unwrap().secret(), b"l1");
            assert_eq!(read_with(&fake, "svc").unwrap().unwrap().secret(), b"l1");
            assert_eq!(fake.live_refs(), 0);
        }
    }

    #[test]
    fn apple_exact_account_null_cf_and_denied_fail_cleanly() {
        for call in [1, 2] {
            let fake = AccountKeychain::new(true);
            fake.state.borrow_mut().fail_string_on = Some(call);
            assert!(matches!(write_account_with(&fake, "svc", "acct", b"s"), Err(CredentialError::Failed(_))));
            assert_eq!(fake.state.borrow().sec_calls, 0);
            assert_eq!(fake.live_refs(), 0);

            let fake = AccountKeychain::new(true);
            fake.state.borrow_mut().fail_string_on = Some(call);
            assert!(matches!(read_account_with(&fake, "svc", "acct"), Err(CredentialError::Failed(_))));
            assert_eq!(fake.state.borrow().sec_calls, 0);
            assert_eq!(fake.live_refs(), 0);

            let fake = AccountKeychain::new(true);
            fake.state.borrow_mut().fail_string_on = Some(call);
            assert!(matches!(delete_account_with(&fake, "svc", "acct"), Err(CredentialError::Failed(_))));
            assert_eq!(fake.state.borrow().sec_calls, 0);
            assert_eq!(fake.live_refs(), 0);
        }

        let fake = AccountKeychain::new(true);
        fake.state.borrow_mut().fail_data = true;
        assert!(matches!(write_account_with(&fake, "svc", "acct", b"s"), Err(CredentialError::Failed(_))));
        assert_eq!(fake.state.borrow().sec_calls, 0);
        assert_eq!(fake.live_refs(), 0);

        for code in [ERR_SEC_USER_CANCELED, ERR_SEC_AUTH_FAILED, ERR_SEC_INTERACTION_NOT_ALLOWED] {
            let fake = AccountKeychain::new(true);
            write_account_with(&fake, "svc", "alice", b"keep").unwrap();
            fake.state.borrow_mut().forced_status = Some(code);
            assert_eq!(write_account_with(&fake, "svc", "alice", b"new"), Err(CredentialError::Denied));
            assert_eq!(read_account_with(&fake, "svc", "alice"), Err(CredentialError::Denied));
            assert_eq!(delete_account_with(&fake, "svc", "alice"), Err(CredentialError::Denied));
            fake.state.borrow_mut().forced_status = None;
            assert_eq!(read_account_with(&fake, "svc", "alice").unwrap().unwrap().secret(), b"keep");
            assert_eq!(fake.live_refs(), 0);
        }
    }
}

mod secret_service_account_seam_tests {
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;
    use std::future::Future;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    use super::super::secret_service::{
        DeleteItemOutcome, SecretOps, SecretPayload, delete_account_with, delete_all_with,
        read_account_with, write_account_with, write_with,
    };
    use super::CredentialError;

    fn block_on_ready<F: Future>(future: F) -> F::Output {
        let mut future = pin!(future);
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(out) => out,
            Poll::Pending => panic!("fake SecretOps future unexpectedly returned Pending"),
        }
    }

    #[derive(Clone)]
    struct Item {
        collection: String,
        service: String,
        account: String,
        secret: Vec<u8>,
        modified: u64,
        locked: bool,
    }

    struct State {
        default_collection: String,
        next_id: u64,
        clock: u64,
        items: BTreeMap<String, Item>,
        unlock_calls: Vec<Vec<String>>,
        unknown_method_on: Option<String>,
        remove_on_unknown_method: bool,
    }

    impl Default for State {
        fn default() -> Self {
            Self {
                default_collection: "/org/freedesktop/secrets/collection/login".into(),
                next_id: 1,
                clock: 100,
                items: BTreeMap::new(),
                unlock_calls: Vec::new(),
                unknown_method_on: None,
                remove_on_unknown_method: false,
            }
        }
    }

    struct AccountSecretOps {
        state: RefCell<State>,
        secret_reads: Cell<usize>,
    }

    impl AccountSecretOps {
        fn new(state: State) -> Self {
            Self { state: RefCell::new(state), secret_reads: Cell::new(0) }
        }
    }

    impl SecretOps for AccountSecretOps {
        async fn search_items(
            &self,
            service: &str,
            account: Option<&str>,
        ) -> Result<(Vec<String>, Vec<String>), CredentialError> {
            let st = self.state.borrow();
            let (mut unlocked, mut locked) = (Vec::new(), Vec::new());
            for (path, item) in &st.items {
                if item.service == service && account.is_none_or(|a| item.account == a) {
                    if item.locked {
                        locked.push(path.clone());
                    } else {
                        unlocked.push(path.clone());
                    }
                }
            }
            Ok((unlocked, locked))
        }

        async fn unlock(&self, objects: &[String]) -> Result<(Vec<String>, String), CredentialError> {
            let mut st = self.state.borrow_mut();
            st.unlock_calls.push(objects.to_vec());
            for obj in objects {
                if let Some(item) = st.items.get_mut(obj) {
                    item.locked = false;
                }
            }
            Ok((objects.to_vec(), "/".into()))
        }

        async fn prompt_unlock(&self, _prompt: &str) -> Result<Vec<String>, CredentialError> {
            Ok(Vec::new())
        }

        async fn read_alias(&self, _alias: &str) -> Result<String, CredentialError> {
            Ok(self.state.borrow().default_collection.clone())
        }

        async fn create_collection(&self, _label: &str, _alias: &str) -> Result<(String, String), CredentialError> {
            Ok((self.state.borrow().default_collection.clone(), "/".into()))
        }

        async fn prompt_object_path(&self, _prompt: &str) -> Result<String, CredentialError> {
            Ok("/".into())
        }

        async fn create_item(
            &self,
            collection: &str,
            service: &str,
            account: &str,
            _label: &str,
            secret: &SecretPayload,
        ) -> Result<(String, String), CredentialError> {
            let mut st = self.state.borrow_mut();
            st.clock += 1;
            let modified = st.clock;
            let existing = st
                .items
                .iter()
                .find(|(_, it)| it.collection == collection && it.service == service && it.account == account)
                .map(|(p, _)| p.clone());
            let path = existing.unwrap_or_else(|| {
                let id = st.next_id;
                st.next_id += 1;
                format!("{collection}/{id}")
            });
            st.items.insert(
                path.clone(),
                Item {
                    collection: collection.to_owned(),
                    service: service.to_owned(),
                    account: account.to_owned(),
                    secret: secret.as_slice().to_vec(),
                    modified,
                    locked: false,
                },
            );
            Ok((path, "/".into()))
        }

        async fn item_modified(&self, item: &str) -> Result<u64, CredentialError> {
            self.secret_reads.set(self.secret_reads.get() + 1);
            Ok(self.state.borrow().items[item].modified)
        }

        async fn item_account(&self, item: &str) -> Result<String, CredentialError> {
            self.secret_reads.set(self.secret_reads.get() + 1);
            Ok(self.state.borrow().items[item].account.clone())
        }

        async fn get_secret(&self, item: &str) -> Result<SecretPayload, CredentialError> {
            self.secret_reads.set(self.secret_reads.get() + 1);
            let it = &self.state.borrow().items[item];
            assert!(!it.locked, "GetSecret called on a locked item");
            Ok(SecretPayload::new(it.secret.clone()))
        }

        async fn delete_item(&self, item: &str) -> Result<DeleteItemOutcome, CredentialError> {
            let mut st = self.state.borrow_mut();
            if st.unknown_method_on.as_deref() == Some(item) {
                if st.remove_on_unknown_method {
                    st.items.remove(item);
                }
                return Ok(DeleteItemOutcome::MaybeMissing(CredentialError::Failed("UnknownMethod".into())));
            }
            Ok(if st.items.remove(item).is_some() {
                DeleteItemOutcome::Deleted("/".into())
            } else {
                DeleteItemOutcome::Missing
            })
        }

        async fn prompt_unit(&self, _prompt: &str) -> Result<(), CredentialError> {
            Ok(())
        }
    }

    #[test]
    fn secret_service_exact_account_preserves_siblings_and_skips_unrelated_unlocks() {
        let mut st = State::default();
        let locked_bob = "/org/freedesktop/secrets/collection/other/bob".to_string();
        let stale_alice = "/org/freedesktop/secrets/collection/other/alice-old".to_string();
        st.items.insert(
            locked_bob.clone(),
            Item {
                collection: "/org/freedesktop/secrets/collection/other".into(),
                service: "svc".into(),
                account: "bob".into(),
                secret: b"bob-secret".into(),
                modified: 50,
                locked: true,
            },
        );
        st.items.insert(
            stale_alice.clone(),
            Item {
                collection: "/org/freedesktop/secrets/collection/other".into(),
                service: "svc".into(),
                account: "alice".into(),
                secret: b"alice-stale".into(),
                modified: 40,
                locked: false,
            },
        );
        let ops = AccountSecretOps::new(st);

        // write_account_with removes only the stale unlocked same-account duplicate, leaving bob untouched.
        block_on_ready(write_account_with(&ops, "svc", "alice", b"alice-fresh")).unwrap();
        assert!(!ops.state.borrow().items.contains_key(&stale_alice));
        assert!(ops.state.borrow().items.contains_key(&locked_bob));
        assert!(ops.state.borrow().items[&locked_bob].locked);

        // read_account_with("svc", "alice") must NOT unlock locked_bob.
        let found = block_on_ready(read_account_with(&ops, "svc", "alice")).unwrap().unwrap();
        assert_eq!((found.account(), found.secret()), ("alice", &b"alice-fresh"[..]));
        assert!(ops.state.borrow().unlock_calls.iter().all(|call| !call.contains(&locked_bob)));

        // delete_account_with("svc", "alice") deletes only alice, never reads secrets, leaves bob intact.
        let reads_before = ops.secret_reads.get();
        assert_eq!(block_on_ready(delete_account_with(&ops, "svc", "alice")), Ok(true));
        assert_eq!(ops.secret_reads.get(), reads_before);
        assert_eq!(block_on_ready(delete_account_with(&ops, "svc", "alice")), Ok(false));
        assert!(ops.state.borrow().items.contains_key(&locked_bob));

        // Reading bob unlocks bob and returns its secret.
        let bob = block_on_ready(read_account_with(&ops, "svc", "bob")).unwrap().unwrap();
        assert_eq!((bob.account(), bob.secret()), ("bob", &b"bob-secret"[..]));

        // Interop: service-wide delete clears bob, and service write is visible to read_account.
        assert_eq!(block_on_ready(delete_all_with(&ops, "svc")), Ok(true));
        assert!(ops.state.borrow().items.is_empty());
        block_on_ready(write_with(&ops, "svc", "shared", b"v1")).unwrap();
        assert_eq!(
            block_on_ready(read_account_with(&ops, "svc", "shared")).unwrap().unwrap().secret(),
            b"v1"
        );
    }

    #[test]
    fn secret_service_delete_account_unknown_method_rechecks_exact_account() {
        let alice_path = "/org/freedesktop/secrets/collection/login/1".to_string();
        let bob_path = "/org/freedesktop/secrets/collection/login/2".to_string();

        // Concurrently removed alice while bob remains -> Ok(false), bob untouched.
        let mut st = State::default();
        st.items.insert(
            alice_path.clone(),
            Item {
                collection: "/org/freedesktop/secrets/collection/login".into(),
                service: "svc".into(),
                account: "alice".into(),
                secret: b"a".into(),
                modified: 10,
                locked: false,
            },
        );
        st.items.insert(
            bob_path.clone(),
            Item {
                collection: "/org/freedesktop/secrets/collection/login".into(),
                service: "svc".into(),
                account: "bob".into(),
                secret: b"b".into(),
                modified: 11,
                locked: false,
            },
        );
        st.unknown_method_on = Some(alice_path.clone());
        st.remove_on_unknown_method = true;
        let ops = AccountSecretOps::new(st);

        assert_eq!(block_on_ready(delete_account_with(&ops, "svc", "alice")), Ok(false));
        assert!(ops.state.borrow().items.contains_key(&bob_path));
    }
}

mod windows_account_seam_tests {
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;

    use super::super::Credential;
    use super::super::windows::{
        CredOps, MAX_CREDENTIAL_BLOB_SIZE, MAX_GENERIC_TARGET_NAME_LENGTH, MAX_USERNAME_LENGTH,
        WIN32_ERROR_ACCESS_DENIED, WIN32_ERROR_NOT_FOUND, account_target_name,
        delete_account_with, delete_result_from_error, delete_with, error_from_code,
        read_account_with, read_with, write_account_with, write_with,
    };
    use super::CredentialError;

    /// Simulates Windows Credential Manager's case-insensitive `TargetName` lookup.
    #[derive(Default)]
    struct FakeCredManager {
        entries: RefCell<BTreeMap<String, (String, Vec<u8>)>>,
        read_calls: Cell<usize>,
    }

    fn decode_wide(slice: &[u16]) -> String {
        let len = slice.iter().position(|&u| u == 0).unwrap_or(slice.len());
        String::from_utf16_lossy(&slice[..len])
    }

    impl CredOps for FakeCredManager {
        fn cred_write(
            &self,
            target: &mut [u16],
            user: &mut [u16],
            secret: &[u8],
        ) -> Result<(), CredentialError> {
            let key = decode_wide(target).to_lowercase();
            let account = decode_wide(user);
            self.entries.borrow_mut().insert(key, (account, secret.to_vec()));
            Ok(())
        }

        fn cred_read(&self, target: &[u16]) -> Result<Option<Credential>, CredentialError> {
            self.read_calls.set(self.read_calls.get() + 1);
            let key = decode_wide(target).to_lowercase();
            Ok(self
                .entries
                .borrow()
                .get(&key)
                .map(|(account, secret)| Credential::new(account.clone(), secret.clone())))
        }

        fn cred_delete(&self, target: &[u16]) -> Result<bool, CredentialError> {
            let key = decode_wide(target).to_lowercase();
            Ok(self.entries.borrow_mut().remove(&key).is_some())
        }
    }

    #[test]
    fn windows_target_name_is_injective_stable_and_case_distinguishing() {
        let a = account_target_name("a:b", "c");
        let b = account_target_name("a", "b:c");
        assert_ne!(a, b);
        assert_ne!(a.to_lowercase(), b.to_lowercase());
        assert_eq!(a, account_target_name("a:b", "c"));

        assert_ne!(account_target_name("a.b", "c"), account_target_name("a", "b.c"));
        assert_ne!(account_target_name("a#b", "c"), account_target_name("a", "b#c"));

        // Distinct casings must stay distinct even after case folding.
        let lower = account_target_name("com.example.api", "alice");
        let upper = account_target_name("com.example.api", "Alice");
        let svc_upper = account_target_name("COM.EXAMPLE.API", "alice");
        assert_ne!(lower.to_lowercase(), upper.to_lowercase());
        assert_ne!(lower.to_lowercase(), svc_upper.to_lowercase());
        assert!(lower.starts_with("rune:acct:"));
        assert_ne!(lower, "com.example.api");
    }

    #[test]
    fn windows_exact_account_crud_and_bounds_on_case_insensitive_store() {
        let fake = FakeCredManager::default();

        // Separate accounts (including differing only by case) coexist under one service.
        write_account_with(&fake, "svc", "alice", b"lower").unwrap();
        write_account_with(&fake, "svc", "Alice", b"upper").unwrap();
        write_account_with(&fake, "svc", "bob", b"beta").unwrap();
        write_with(&fake, "svc", "service-only", b"legacy").unwrap();

        assert_eq!(read_account_with(&fake, "svc", "alice").unwrap().unwrap().secret(), b"lower");
        assert_eq!(read_account_with(&fake, "svc", "Alice").unwrap().unwrap().secret(), b"upper");
        assert_eq!(read_account_with(&fake, "svc", "bob").unwrap().unwrap().secret(), b"beta");
        assert_eq!(read_with(&fake, "svc").unwrap().unwrap().secret(), b"legacy");

        // Update replaces only the targeted account.
        write_account_with(&fake, "svc", "alice", b"lower-v2").unwrap();
        assert_eq!(read_account_with(&fake, "svc", "alice").unwrap().unwrap().secret(), b"lower-v2");
        assert_eq!(read_account_with(&fake, "svc", "Alice").unwrap().unwrap().secret(), b"upper");

        // Delete never reads secrets, is idempotent, and leaves sibling accounts untouched.
        let reads_before = fake.read_calls.get();
        assert_eq!(delete_account_with(&fake, "svc", "alice"), Ok(true));
        assert_eq!(fake.read_calls.get(), reads_before);
        assert_eq!(delete_account_with(&fake, "svc", "alice"), Ok(false));
        assert_eq!(read_account_with(&fake, "svc", "alice"), Ok(None));
        assert_eq!(read_account_with(&fake, "svc", "Alice").unwrap().unwrap().secret(), b"upper");
        assert_eq!(delete_with(&fake, "svc"), Ok(true));
        assert_eq!(delete_with(&fake, "svc"), Ok(false));

        // Secret blob, UserName, and composite TargetName Win32 bounds are enforced.
        let max_blob = [0xABu8; MAX_CREDENTIAL_BLOB_SIZE];
        write_account_with(&fake, "svc", "max", &max_blob).unwrap();
        assert_eq!(read_account_with(&fake, "svc", "max").unwrap().unwrap().secret(), max_blob.as_slice());
        assert_eq!(
            write_account_with(&fake, "svc", "max", &[0u8; MAX_CREDENTIAL_BLOB_SIZE + 1]),
            Err(CredentialError::Invalid)
        );

        let max_user = "u".repeat(MAX_USERNAME_LENGTH - 1);
        let over_user = "u".repeat(MAX_USERNAME_LENGTH);
        write_account_with(&fake, "svc", &max_user, b"ok").unwrap();
        assert_eq!(read_account_with(&fake, "svc", &max_user).unwrap().unwrap().account(), max_user);
        assert_eq!(delete_account_with(&fake, "svc", &max_user), Ok(true));
        assert_eq!(write_account_with(&fake, "svc", &over_user, b"no"), Err(CredentialError::Invalid));
        assert_eq!(read_account_with(&fake, "svc", &over_user), Err(CredentialError::Invalid));
        assert_eq!(delete_account_with(&fake, "svc", &over_user), Err(CredentialError::Invalid));

        let pairs_over = "\u{1F511}".repeat(257);
        assert_eq!(write_account_with(&fake, "svc", &pairs_over, b"no"), Err(CredentialError::Invalid));
        assert_eq!(read_account_with(&fake, "svc", &pairs_over), Err(CredentialError::Invalid));
        assert_eq!(delete_account_with(&fake, "svc", &pairs_over), Err(CredentialError::Invalid));

        let over_service = "s".repeat(MAX_GENERIC_TARGET_NAME_LENGTH);
        assert_eq!(write_account_with(&fake, &over_service, "a", b"no"), Err(CredentialError::Invalid));
        assert_eq!(read_account_with(&fake, &over_service, "a"), Err(CredentialError::Invalid));
        assert_eq!(delete_account_with(&fake, &over_service, "a"), Err(CredentialError::Invalid));

        // Win32 error code mapping never leaks secrets.
        assert_eq!(delete_result_from_error(WIN32_ERROR_NOT_FOUND), Ok(false));
        assert_eq!(delete_result_from_error(WIN32_ERROR_ACCESS_DENIED), Err(CredentialError::Denied));
        assert_eq!(error_from_code("CredReadW", WIN32_ERROR_ACCESS_DENIED), CredentialError::Denied);
    }
}
