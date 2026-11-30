use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn permission_callback_catches_panic_and_survives_poisoned_mutex() {
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = calls.clone();
    let slot: Mutex<Option<PermissionCallback>> = Mutex::new(Some(Box::new(move |perm| {
        assert_eq!(perm, MicPermission::Granted);
        calls_ref.fetch_add(1, Ordering::SeqCst);
        panic!("permission callback panic");
    })));
    // Must not unwind across the ObjC completion-handler boundary.
    invoke_permission_callback(&slot, true);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    // Repeated invocation is a no-op.
    invoke_permission_callback(&slot, false);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Poisoned mutex still delivers cleanly once.
    let delivered = Arc::new(Mutex::new(None));
    let delivered_ref = delivered.clone();
    let poisoned: Arc<Mutex<Option<PermissionCallback>>> =
        Arc::new(Mutex::new(Some(Box::new(move |p| *delivered_ref.lock().unwrap() = Some(p)))));
    let p2 = poisoned.clone();
    std::thread::spawn(move || {
        let _g = p2.lock().unwrap();
        panic!("poison");
    })
    .join()
    .ok();
    invoke_permission_callback(&poisoned, false);
    assert_eq!(*delivered.lock().unwrap(), Some(MicPermission::Denied));
}
