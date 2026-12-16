#[cfg(target_os = "android")]
use super::bridge::thread_name::encode_modified_utf8_thread_name;
#[cfg(not(target_os = "android"))]
use super::bridge_thread_name::encode_modified_utf8_thread_name;

fn comm_from_bytes(src: &[u8]) -> [u8; 16] {
    let mut buf = [0u8; 16];
    let n = src.len().min(buf.len());
    buf[..n].copy_from_slice(&src[..n]);
    buf
}

fn encode_bytes(raw: &[u8; 16]) -> Option<Vec<u8>> {
    let mut out = [0xAAu8; 32];
    let ptr = encode_modified_utf8_thread_name(raw, &mut out)?;
    assert_eq!(ptr, out.as_mut_ptr().cast());
    let nul = out
        .iter()
        .position(|&b| b == 0)
        .expect("encoded thread name must be NUL-terminated");
    Some(out[..nul].to_vec())
}

#[test]
fn thread_name_ascii_max_empty_and_non_nul_clamp() {
    assert_eq!(
        encode_bytes(&comm_from_bytes(b"tokio-worker")),
        Some(b"tokio-worker".to_vec())
    );
    assert_eq!(
        encode_bytes(&comm_from_bytes(b"0123456789abcde")),
        Some(b"0123456789abcde".to_vec())
    );
    assert_eq!(encode_bytes(&[0u8; 16]), None);
    assert_eq!(encode_bytes(&[b'x'; 16]), Some(vec![b'x'; 15]));
}

#[test]
fn thread_name_strips_incomplete_trailing_utf8_at_byte_15() {
    // Mid-2-byte (`é` = 0xC3 0xA9) truncated after leading 0xC3 at byte 14.
    let mut mid2 = [0u8; 16];
    mid2[..14].copy_from_slice(b"worker-thread-");
    mid2[14] = 0xC3;
    assert_eq!(encode_bytes(&mid2), Some(b"worker-thread-".to_vec()));

    // Mid-3-byte (`—` = 0xE2 0x80 0x94) truncated after 0xE2 0x80 at bytes 13..15.
    let mut mid3 = [0u8; 16];
    mid3[..13].copy_from_slice(b"render-frame-");
    mid3[13] = 0xE2;
    mid3[14] = 0x80;
    assert_eq!(encode_bytes(&mid3), Some(b"render-frame-".to_vec()));

    // Mid-4-byte (`🦀` = 0xF0 0x9F 0xA6 0x80) truncated after 3 bytes at bytes 12..15.
    let mut mid4 = [0u8; 16];
    mid4[..12].copy_from_slice(b"rune-worker-");
    mid4[12..15].copy_from_slice(&[0xF0, 0x9F, 0xA6]);
    assert_eq!(encode_bytes(&mid4), Some(b"rune-worker-".to_vec()));

    // Truncated single multi-byte sequence at index 0 yields `None`.
    assert_eq!(encode_bytes(&comm_from_bytes(&[0xF0, 0x9F, 0xA6])), None);
}

#[test]
fn thread_name_encodes_supplementary_emoji_as_cesu8_surrogate_pairs() {
    // `🦀` (U+1F980) -> UTF-16 surrogates 0xD83E 0xDD80 -> CESU-8 ED A0 BE ED B6 80.
    const CRAB_CESU8: [u8; 6] = [0xED, 0xA0, 0xBE, 0xED, 0xB6, 0x80];

    let encoded = encode_bytes(&comm_from_bytes("🦀-worker".as_bytes()))
        .expect("emoji thread name should encode");
    let mut expected = CRAB_CESU8.to_vec();
    expected.extend_from_slice(b"-worker");
    assert_eq!(encoded, expected);
    assert!(
        !encoded.iter().any(|&b| b >= 0xF0),
        "Modified UTF-8 must not contain 4-byte 0xF0.. sequences"
    );

    // Three 4-byte emojis (12 UTF-8 bytes) expand to 18 CESU-8 bytes + NUL inside `[u8; 32]`.
    let three = encode_bytes(&comm_from_bytes("🦀🦀🦀".as_bytes()))
        .expect("three emojis should fit in 32-byte buffer");
    assert_eq!(three.len(), 18);
    assert_eq!(three, [CRAB_CESU8, CRAB_CESU8, CRAB_CESU8].concat());
    assert!(!three.iter().any(|&b| b >= 0xF0));
}

#[allow(unsafe_code)]
mod jni_attach_tests {
    use std::cell::UnsafeCell;
    use std::ffi::{CStr, c_void};
    use std::ptr;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};

    use rune_core::android_jni::{
        JNI_EDETACHED, JNI_OK, JNI_VERSION_1_6, JniAttachArgs, JniInvokeOps,
        STATE_TLS_TEARING_DOWN, set_tls_state_for_test, with_attached_env,
    };

    const JNI_ERR: i32 = -1;

    /// C-ABI mirror of `rune_core::android_ffi::JNIInvokeInterface_` so vtable attachment, daemon fallback,
    /// thread-exit detachment, and shared teardown guards run on every desktop test target.
    #[repr(C)]
    #[allow(dead_code, non_snake_case)]
    struct MockJniInvokeInterface {
        reserved0: *mut c_void,
        reserved1: *mut c_void,
        reserved2: *mut c_void,
        DestroyJavaVM: Option<unsafe extern "system" fn(vm: *mut MockJavaVm) -> i32>,
        AttachCurrentThread: Option<
            unsafe extern "system" fn(
                vm: *mut MockJavaVm,
                penv: *mut *mut c_void,
                args: *mut c_void,
            ) -> i32,
        >,
        DetachCurrentThread: Option<unsafe extern "system" fn(vm: *mut MockJavaVm) -> i32>,
        GetEnv: Option<
            unsafe extern "system" fn(
                vm: *mut MockJavaVm,
                penv: *mut *mut c_void,
                version: i32,
            ) -> i32,
        >,
        AttachCurrentThreadAsDaemon: Option<
            unsafe extern "system" fn(
                vm: *mut MockJavaVm,
                penv: *mut *mut c_void,
                args: *mut c_void,
            ) -> i32,
        >,
    }

    type MockJavaVm = *const MockJniInvokeInterface;

    #[repr(C)]
    struct SyncVtable(MockJniInvokeInterface);
    // SAFETY: mock vtable stores immutable function pointers for process-lifetime tests.
    unsafe impl Sync for SyncVtable {}

    #[repr(C)]
    struct StaticVm(UnsafeCell<MockJavaVm>);
    // SAFETY: `StaticVm` stores an immutable pointer to `MOCK_VTABLE` for process-lifetime tests.
    unsafe impl Sync for StaticVm {}

    static TEST_LOCK: Mutex<()> = Mutex::new(());
    static ATTACHED: AtomicBool = AtomicBool::new(false);
    static DAEMON_ATTACH_RC: AtomicI32 = AtomicI32::new(JNI_OK);
    static ATTACH_DAEMON_CALLS: AtomicUsize = AtomicUsize::new(0);
    static ATTACH_CALLS: AtomicUsize = AtomicUsize::new(0);
    static DETACH_CALLS: AtomicUsize = AtomicUsize::new(0);
    static LAST_ARGS: Mutex<Option<(i32, Option<String>, bool)>> = Mutex::new(None);
    static FAKE_ENV_SENTINEL: usize = 0x1234;

    fn fake_env_ptr() -> *mut c_void {
        ptr::addr_of!(FAKE_ENV_SENTINEL).cast_mut().cast::<c_void>()
    }

    unsafe fn record_args(args: *mut c_void) {
        if args.is_null() {
            return;
        }
        // SAFETY: `with_attached_env` passes a live `JniAttachArgs` pointer for the call duration.
        let a = unsafe { &*args.cast::<JniAttachArgs>() };
        let name = if a.name.is_null() {
            None
        } else {
            // SAFETY: `with_attached_env` passes a NUL-terminated Modified UTF-8 C string.
            let cstr = unsafe { CStr::from_ptr(a.name.cast_const()) };
            Some(cstr.to_string_lossy().into_owned())
        };
        *LAST_ARGS.lock().unwrap() = Some((a.version, name, a.group.is_null()));
    }

    unsafe extern "system" fn mock_get_env(
        _vm: *mut MockJavaVm,
        penv: *mut *mut c_void,
        version: i32,
    ) -> i32 {
        assert_eq!(version, JNI_VERSION_1_6);
        if ATTACHED.load(Ordering::SeqCst) {
            // SAFETY: `penv` is a valid out-pointer from `with_attached_env`.
            unsafe { *penv = fake_env_ptr() };
            JNI_OK
        } else {
            JNI_EDETACHED
        }
    }

    unsafe extern "system" fn mock_attach_daemon(
        _vm: *mut MockJavaVm,
        penv: *mut *mut c_void,
        args: *mut c_void,
    ) -> i32 {
        ATTACH_DAEMON_CALLS.fetch_add(1, Ordering::SeqCst);
        let rc = DAEMON_ATTACH_RC.load(Ordering::SeqCst);
        if rc != JNI_OK {
            return rc;
        }
        // SAFETY: `args` and `penv` are valid pointers from `with_attached_env`.
        unsafe {
            record_args(args);
            *penv = fake_env_ptr();
        }
        ATTACHED.store(true, Ordering::SeqCst);
        JNI_OK
    }

    unsafe extern "system" fn mock_attach(
        _vm: *mut MockJavaVm,
        penv: *mut *mut c_void,
        args: *mut c_void,
    ) -> i32 {
        ATTACH_CALLS.fetch_add(1, Ordering::SeqCst);
        // SAFETY: `args` and `penv` are valid pointers from `with_attached_env`.
        unsafe {
            record_args(args);
            *penv = fake_env_ptr();
        }
        ATTACHED.store(true, Ordering::SeqCst);
        JNI_OK
    }

    unsafe extern "system" fn mock_detach(_vm: *mut MockJavaVm) -> i32 {
        DETACH_CALLS.fetch_add(1, Ordering::SeqCst);
        ATTACHED.store(false, Ordering::SeqCst);
        JNI_OK
    }

    static MOCK_VTABLE: SyncVtable = SyncVtable(MockJniInvokeInterface {
        reserved0: ptr::null_mut(),
        reserved1: ptr::null_mut(),
        reserved2: ptr::null_mut(),
        DestroyJavaVM: None,
        AttachCurrentThread: Some(mock_attach),
        DetachCurrentThread: Some(mock_detach),
        GetEnv: Some(mock_get_env),
        AttachCurrentThreadAsDaemon: Some(mock_attach_daemon),
    });

    static MOCK_VM: StaticVm = StaticVm(UnsafeCell::new(ptr::addr_of!(MOCK_VTABLE.0)));

    #[derive(Clone, Copy)]
    struct PrimaryMockOps;

    #[derive(Clone, Copy)]
    struct SecondaryCrateMockOps;

    unsafe fn invoke_get_env(vm: *mut c_void, penv: *mut *mut c_void, version: i32) -> Option<i32> {
        let vm = vm.cast::<MockJavaVm>();
        // SAFETY: `vm` points to `MOCK_VM` whose vtable is `'static`.
        unsafe {
            let vtable = (*vm).as_ref()?;
            Some((vtable.GetEnv?)(vm, penv, version))
        }
    }

    unsafe fn invoke_attach_daemon(
        vm: *mut c_void,
        penv: *mut *mut c_void,
        args: &JniAttachArgs,
    ) -> Option<i32> {
        let vm = vm.cast::<MockJavaVm>();
        let mut raw_args = *args;
        // SAFETY: `vm` points to `MOCK_VM` and `raw_args` stays live across the call.
        unsafe {
            let vtable = (*vm).as_ref()?;
            Some((vtable.AttachCurrentThreadAsDaemon?)(
                vm,
                penv,
                ptr::from_mut(&mut raw_args).cast::<c_void>(),
            ))
        }
    }

    unsafe fn invoke_attach(
        vm: *mut c_void,
        penv: *mut *mut c_void,
        args: &JniAttachArgs,
    ) -> Option<i32> {
        let vm = vm.cast::<MockJavaVm>();
        let mut raw_args = *args;
        // SAFETY: `vm` points to `MOCK_VM` and `raw_args` stays live across the call.
        unsafe {
            let vtable = (*vm).as_ref()?;
            Some((vtable.AttachCurrentThread?)(
                vm,
                penv,
                ptr::from_mut(&mut raw_args).cast::<c_void>(),
            ))
        }
    }

    unsafe fn invoke_detach(vm: *mut c_void) {
        let vm = vm.cast::<MockJavaVm>();
        // SAFETY: `vm` points to `MOCK_VM` whose vtable is `'static`.
        unsafe {
            if let Some(detach) = (*vm).as_ref().and_then(|v| v.DetachCurrentThread) {
                let _ = detach(vm);
            }
        }
    }

    // SAFETY: delegates to `'static` `MOCK_VTABLE` following JNI 1.6 contracts.
    unsafe impl JniInvokeOps for PrimaryMockOps {
        unsafe fn get_env(vm: *mut c_void, penv: *mut *mut c_void, version: i32) -> Option<i32> {
            // SAFETY: caller upholds `JniInvokeOps::get_env` contract.
            unsafe { invoke_get_env(vm, penv, version) }
        }
        unsafe fn attach_daemon(
            vm: *mut c_void,
            penv: *mut *mut c_void,
            args: &JniAttachArgs,
        ) -> Option<i32> {
            // SAFETY: caller upholds `JniInvokeOps::attach_daemon` contract.
            unsafe { invoke_attach_daemon(vm, penv, args) }
        }
        unsafe fn attach(
            vm: *mut c_void,
            penv: *mut *mut c_void,
            args: &JniAttachArgs,
        ) -> Option<i32> {
            // SAFETY: caller upholds `JniInvokeOps::attach` contract.
            unsafe { invoke_attach(vm, penv, args) }
        }
        unsafe fn detach(vm: *mut c_void) {
            // SAFETY: caller upholds `JniInvokeOps::detach` contract.
            unsafe { invoke_detach(vm) }
        }
    }

    // SAFETY: second distinct `JniInvokeOps` type simulating `rune-notify` sharing `rune-core`'s
    // single TLS state and teardown guard with `rune`.
    unsafe impl JniInvokeOps for SecondaryCrateMockOps {
        unsafe fn get_env(vm: *mut c_void, penv: *mut *mut c_void, version: i32) -> Option<i32> {
            // SAFETY: caller upholds `JniInvokeOps::get_env` contract.
            unsafe { invoke_get_env(vm, penv, version) }
        }
        unsafe fn attach_daemon(
            vm: *mut c_void,
            penv: *mut *mut c_void,
            args: &JniAttachArgs,
        ) -> Option<i32> {
            // SAFETY: caller upholds `JniInvokeOps::attach_daemon` contract.
            unsafe { invoke_attach_daemon(vm, penv, args) }
        }
        unsafe fn attach(
            vm: *mut c_void,
            penv: *mut *mut c_void,
            args: &JniAttachArgs,
        ) -> Option<i32> {
            // SAFETY: caller upholds `JniInvokeOps::attach` contract.
            unsafe { invoke_attach(vm, penv, args) }
        }
        unsafe fn detach(vm: *mut c_void) {
            // SAFETY: caller upholds `JniInvokeOps::detach` contract.
            unsafe { invoke_detach(vm) }
        }
    }

    fn reset_mock(attached: bool, daemon_rc: i32) {
        ATTACHED.store(attached, Ordering::SeqCst);
        DAEMON_ATTACH_RC.store(daemon_rc, Ordering::SeqCst);
        ATTACH_DAEMON_CALLS.store(0, Ordering::SeqCst);
        ATTACH_CALLS.store(0, Ordering::SeqCst);
        DETACH_CALLS.store(0, Ordering::SeqCst);
        *LAST_ARGS.lock().unwrap() = None;
    }

    #[test]
    fn mock_vm_already_attached_daemon_cache_fallback_and_shared_teardown() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        // 1. Already attached (`JNI_OK`): no attach, no TLS registration, no detach on thread exit.
        reset_mock(true, JNI_OK);
        std::thread::Builder::new()
            .name("rune-attached".into())
            .spawn(|| {
                let vm = MOCK_VM.0.get().cast::<c_void>();
                // SAFETY: `MOCK_VM` lives for the entire process.
                let env = unsafe { with_attached_env::<PrimaryMockOps, _>(vm, |e| e) }
                    .expect("already-attached call must succeed");
                assert_eq!(env, fake_env_ptr());
            })
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(ATTACH_DAEMON_CALLS.load(Ordering::SeqCst), 0);
        assert_eq!(ATTACH_CALLS.load(Ordering::SeqCst), 0);
        assert_eq!(DETACH_CALLS.load(Ordering::SeqCst), 0);

        // 2. Detached (`JNI_EDETACHED`): daemon-attaches once with thread name, stays cached
        // across repeated calls from both crates, then detaches once on thread exit.
        reset_mock(false, JNI_OK);
        std::thread::Builder::new()
            .name("rune-worker".into())
            .spawn(|| {
                let vm = MOCK_VM.0.get().cast::<c_void>();
                // SAFETY: `MOCK_VM` lives for the entire process.
                assert!(unsafe { with_attached_env::<PrimaryMockOps, _>(vm, |e| e) }.is_some());
                assert_eq!(ATTACH_DAEMON_CALLS.load(Ordering::SeqCst), 1);
                assert_eq!(ATTACH_CALLS.load(Ordering::SeqCst), 0);
                assert_eq!(DETACH_CALLS.load(Ordering::SeqCst), 0);
                // SAFETY: `MOCK_VM` lives for the entire process.
                let attached = unsafe { with_attached_env::<SecondaryCrateMockOps, _>(vm, |e| e) };
                assert!(attached.is_some());
                assert_eq!(ATTACH_DAEMON_CALLS.load(Ordering::SeqCst), 1);
                assert_eq!(ATTACH_CALLS.load(Ordering::SeqCst), 0);
                assert_eq!(DETACH_CALLS.load(Ordering::SeqCst), 0);
            })
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(
            *LAST_ARGS.lock().unwrap(),
            Some((JNI_VERSION_1_6, Some("rune-worker".into()), true))
        );
        assert_eq!(DETACH_CALLS.load(Ordering::SeqCst), 1);

        // 3. `AttachCurrentThreadAsDaemon` failure (`JNI_ERR`): falls back cleanly to
        // `AttachCurrentThread` with `JniAttachArgs`, caches across calls, detaches once on exit.
        reset_mock(false, JNI_ERR);
        std::thread::Builder::new()
            .name("rune-fallback".into())
            .spawn(|| {
                let vm = MOCK_VM.0.get().cast::<c_void>();
                // SAFETY: `MOCK_VM` lives for the entire process.
                let env = unsafe { with_attached_env::<PrimaryMockOps, _>(vm, |e| e) }
                    .expect("fallback attach must succeed");
                assert_eq!(env, fake_env_ptr());
                assert_eq!(ATTACH_DAEMON_CALLS.load(Ordering::SeqCst), 1);
                assert_eq!(ATTACH_CALLS.load(Ordering::SeqCst), 1);
                assert_eq!(DETACH_CALLS.load(Ordering::SeqCst), 0);
                // SAFETY: `MOCK_VM` lives for the entire process.
                assert!(unsafe { with_attached_env::<PrimaryMockOps, _>(vm, |e| e) }.is_some());
                assert_eq!(ATTACH_DAEMON_CALLS.load(Ordering::SeqCst), 1);
                assert_eq!(ATTACH_CALLS.load(Ordering::SeqCst), 1);
                assert_eq!(DETACH_CALLS.load(Ordering::SeqCst), 0);
            })
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(
            *LAST_ARGS.lock().unwrap(),
            Some((JNI_VERSION_1_6, Some("rune-fallback".into()), true))
        );
        assert_eq!(DETACH_CALLS.load(Ordering::SeqCst), 1);

        // 4. Shared TLS teardown (`state == 2`): a late call from the secondary crate observes
        // teardown, attaches with thread name, and synchronously detaches without re-caching.
        reset_mock(false, JNI_OK);
        std::thread::Builder::new()
            .name("rune-teardown".into())
            .spawn(|| {
                let vm = MOCK_VM.0.get().cast::<c_void>();
                set_tls_state_for_test(STATE_TLS_TEARING_DOWN);
                // SAFETY: `MOCK_VM` lives for the entire process.
                let attached = unsafe { with_attached_env::<SecondaryCrateMockOps, _>(vm, |e| e) };
                assert!(attached.is_some());
                assert_eq!(ATTACH_DAEMON_CALLS.load(Ordering::SeqCst), 1);
                assert_eq!(DETACH_CALLS.load(Ordering::SeqCst), 1);
            })
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(
            *LAST_ARGS.lock().unwrap(),
            Some((JNI_VERSION_1_6, Some("rune-teardown".into()), true))
        );
        assert_eq!(DETACH_CALLS.load(Ordering::SeqCst), 1);
    }
}
