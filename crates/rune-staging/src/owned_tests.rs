use super::*;
use std::cell::RefCell;
use std::rc::Rc;

struct FakeHandle {
    id: u32,
    destroyed: Rc<RefCell<Vec<u32>>>,
}

impl FakeHandle {
    fn destroy(self) {
        self.destroyed.borrow_mut().push(self.id);
    }
}

struct FakeOwned {
    inner: Option<FakeHandle>,
    reg: Rc<RefCell<DeferRegistry<FakeHandle>>>,
}

impl FakeOwned {
    fn new(id: u32, destroyed: Rc<RefCell<Vec<u32>>>, reg: Rc<RefCell<DeferRegistry<FakeHandle>>>) -> Self {
        Self { inner: Some(FakeHandle { id, destroyed }), reg }
    }

    fn into_inner(mut self) -> FakeHandle {
        self.inner.take().expect("already consumed")
    }
}

impl Drop for FakeOwned {
    fn drop(&mut self) {
        if let Some(handle) = self.inner.take() {
            let immediate = self.reg.borrow_mut().retire(handle);
            if let Some(h) = immediate {
                h.destroy();
            }
        }
    }
}

struct FakeGuardedEncoder {
    key: u64,
    reg: Rc<RefCell<DeferRegistry<FakeHandle>>>,
}

impl FakeGuardedEncoder {
    fn new(key: u64, reg: Rc<RefCell<DeferRegistry<FakeHandle>>>) -> Self {
        assert!(reg.borrow_mut().begin_guarded_encoder(key));
        Self { key, reg }
    }

    fn submit(self) {
        // Explicit submit drops `self`, settling retired resources synchronously.
        drop(self);
    }
}

impl Drop for FakeGuardedEncoder {
    fn drop(&mut self) {
        let ready = self.reg.borrow_mut().finish_encoder(self.key);
        for h in ready {
            h.destroy();
        }
    }
}

#[test]
fn owned_wrappers_match_raw_wgpu_handle_sizes() {
    assert_eq!(std::mem::size_of::<OwnedTexture>(), std::mem::size_of::<rune_gpu::Texture>());
    #[cfg(any(target_pointer_width = "64", target_arch = "wasm32"))]
    assert_eq!(std::mem::size_of::<OwnedBuffer>(), std::mem::size_of::<rune_gpu::Buffer>());
}

#[test]
fn immediate_retirement_with_zero_active_encoders() {
    let destroyed = Rc::new(RefCell::new(Vec::new()));
    let reg = Rc::new(RefCell::new(DeferRegistry::<FakeHandle>::default()));

    {
        let _a = FakeOwned::new(1, Rc::clone(&destroyed), Rc::clone(&reg));
        let _b = FakeOwned::new(2, Rc::clone(&destroyed), Rc::clone(&reg));
        assert!(destroyed.borrow().is_empty());
    }

    assert_eq!(*destroyed.borrow(), vec![2, 1]);
    assert_eq!(reg.borrow().active_encoders(), 0);
    assert_eq!(reg.borrow().retired_len(), 0);
}

#[test]
fn into_inner_suppresses_retirement() {
    let destroyed = Rc::new(RefCell::new(Vec::new()));
    let reg = Rc::new(RefCell::new(DeferRegistry::<FakeHandle>::default()));

    let owned = FakeOwned::new(7, Rc::clone(&destroyed), Rc::clone(&reg));
    let raw = owned.into_inner();
    assert_eq!(raw.id, 7);
    assert!(destroyed.borrow().is_empty());
    assert_eq!(reg.borrow().retired_len(), 0);
    drop(raw);
    assert!(destroyed.borrow().is_empty());
}

#[test]
fn guarded_encoder_retire_and_submit_settles_synchronously_with_zero_callbacks() {
    let destroyed = Rc::new(RefCell::new(Vec::new()));
    let reg = Rc::new(RefCell::new(DeferRegistry::<FakeHandle>::default()));

    let enc = FakeGuardedEncoder::new(55, Rc::clone(&reg));
    assert!(!reg.borrow_mut().begin_guarded_encoder(55), "duplicate guarded registration deduplicates");
    // Subsequent `track_encoder` calls on a guarded encoder arm zero callbacks.
    assert!(reg.borrow_mut().begin_external_encoder(55).is_none());
    assert_eq!(reg.borrow().active_encoders(), 1);
    assert_eq!(reg.borrow().armed_callbacks(), 0);

    drop(FakeOwned::new(501, Rc::clone(&destroyed), Rc::clone(&reg)));
    drop(FakeOwned::new(502, Rc::clone(&destroyed), Rc::clone(&reg)));
    assert!(destroyed.borrow().is_empty(), "must defer destruction while guarded encoder is open");
    assert_eq!(reg.borrow().retired_len(), 2);
    assert_eq!(reg.borrow().armed_callbacks(), 0, "guarded encoder never attaches on_submitted_work_done");

    enc.submit();
    let mut got = destroyed.borrow().clone();
    got.sort_unstable();
    assert_eq!(got, vec![501, 502]);
    assert_eq!(reg.borrow().active_encoders(), 0);
    assert_eq!(reg.borrow().retired_len(), 0);
}

#[test]
fn guarded_encoder_drop_unsubmitted_settles_deterministically_with_zero_callbacks() {
    let destroyed = Rc::new(RefCell::new(Vec::new()));
    let reg = Rc::new(RefCell::new(DeferRegistry::<FakeHandle>::default()));

    {
        let _enc = FakeGuardedEncoder::new(66, Rc::clone(&reg));
        assert!(reg.borrow_mut().begin_external_encoder(66).is_none());
        drop(FakeOwned::new(601, Rc::clone(&destroyed), Rc::clone(&reg)));
        assert!(destroyed.borrow().is_empty());
        assert_eq!(reg.borrow().armed_callbacks(), 0);
        // `_enc` drops unsubmitted at end of scope.
    }

    assert_eq!(*destroyed.borrow(), vec![601]);
    assert_eq!(reg.borrow().active_encoders(), 0);
    assert_eq!(reg.borrow().retired_len(), 0);
}

#[test]
fn external_encoder_arms_callback_eagerly_and_never_leaks_on_submit_or_drop() {
    let destroyed = Rc::new(RefCell::new(Vec::new()));
    let reg = Rc::new(RefCell::new(DeferRegistry::<FakeHandle>::default()));

    // 1. External encoder with zero retired resources still arms eagerly so unsubmitted drop
    //    cannot leak a stale active entry.
    let key_empty = 99u64;
    let tok_empty = reg
        .borrow_mut()
        .begin_external_encoder(key_empty)
        .expect("external encoder must arm eagerly on first registration");
    assert_eq!(reg.borrow().active_encoders(), 1);
    assert_eq!(reg.borrow().armed_callbacks(), 1);
    assert!(reg.borrow_mut().end_encoder_token(key_empty, &tok_empty).is_empty());
    assert_eq!(reg.borrow().active_encoders(), 0, "unsubmitted external encoder must not leak");

    // 2. External encoder with retired resources settles synchronously on submit and ignores
    //    late callback invocation.
    let key_a = 101u64;
    let tok_a = reg
        .borrow_mut()
        .begin_external_encoder(key_a)
        .expect("first registration returns token");
    assert!(
        reg.borrow_mut().begin_external_encoder(key_a).is_none(),
        "duplicate track_encoder on same encoder deduplicates",
    );
    assert_eq!(reg.borrow().active_encoders(), 1);
    assert_eq!(reg.borrow().armed_callbacks(), 1);

    drop(FakeOwned::new(10, Rc::clone(&destroyed), Rc::clone(&reg)));
    drop(FakeOwned::new(11, Rc::clone(&destroyed), Rc::clone(&reg)));
    assert!(destroyed.borrow().is_empty(), "must not destroy while encoder is open");
    assert_eq!(reg.borrow().retired_len(), 2);

    // Synchronous per-encoder flush right after `Queue::submit`.
    for h in reg.borrow_mut().finish_encoder(key_a) {
        h.destroy();
    }
    let mut got = destroyed.borrow().clone();
    got.sort_unstable();
    assert_eq!(got, vec![10, 11]);
    assert_eq!(reg.borrow().active_encoders(), 0);
    assert_eq!(reg.borrow().retired_len(), 0);

    // Late `on_submitted_work_done` callback / guard drop is a clean no-op.
    assert!(reg.borrow_mut().end_encoder_token(key_a, &tok_a).is_empty());
    assert_eq!(reg.borrow().active_encoders(), 0);

    // Subsequent drops outside any encoder destroy immediately again.
    drop(FakeOwned::new(12, Rc::clone(&destroyed), Rc::clone(&reg)));
    assert!(destroyed.borrow().contains(&12));
}

#[test]
fn interleaved_encoders_submit_a_keeps_shared_resource_alive_until_b_finishes() {
    let destroyed = Rc::new(RefCell::new(Vec::new()));
    let reg = Rc::new(RefCell::new(DeferRegistry::<FakeHandle>::default()));

    let key_a = 1u64;
    let key_b = 2u64;

    // Open encoder A (guarded) and drop resource 100 (only A is active).
    assert!(reg.borrow_mut().begin_guarded_encoder(key_a));
    drop(FakeOwned::new(100, Rc::clone(&destroyed), Rc::clone(&reg)));

    // Open encoder B (external) while A is still unsubmitted, then drop resource 200 (both active).
    let tok_b = reg.borrow_mut().begin_external_encoder(key_b).expect("track B");
    drop(FakeOwned::new(200, Rc::clone(&destroyed), Rc::clone(&reg)));
    assert!(destroyed.borrow().is_empty());
    assert_eq!(reg.borrow().active_encoders(), 2);
    assert_eq!(reg.borrow().armed_callbacks(), 1);
    assert_eq!(reg.borrow().retired_len(), 2);

    // Submit encoder A while encoder B is STILL open and unsubmitted:
    // - Resource 100 (dropped when only A was open) IS destroyed now.
    // - Resource 200 (dropped while B was also open) MUST NOT be destroyed yet!
    for h in reg.borrow_mut().finish_encoder(key_a) {
        h.destroy();
    }
    assert_eq!(*destroyed.borrow(), vec![100]);
    assert_eq!(reg.borrow().active_encoders(), 1);
    assert_eq!(reg.borrow().retired_len(), 1);

    // Drop resource 300 while only B is open: stays parked on B.
    drop(FakeOwned::new(300, Rc::clone(&destroyed), Rc::clone(&reg)));
    assert_eq!(*destroyed.borrow(), vec![100]);
    assert_eq!(reg.borrow().retired_len(), 2);

    // External B settles via its callback token: both 200 and 300 destroy now.
    for h in reg.borrow_mut().end_encoder_token(key_b, &tok_b) {
        h.destroy();
    }
    let mut got = destroyed.borrow().clone();
    got.sort_unstable();
    assert_eq!(got, vec![100, 200, 300]);
    assert_eq!(reg.borrow().active_encoders(), 0);
    assert_eq!(reg.borrow().retired_len(), 0);

    // Late callback on B is a clean no-op.
    assert!(reg.borrow_mut().end_encoder_token(key_b, &tok_b).is_empty());
}

#[test]
fn deferred_retirement_waits_for_unsubmitted_encoder_guard_drops() {
    let destroyed = Rc::new(RefCell::new(Vec::new()));
    let reg = Rc::new(RefCell::new(DeferRegistry::<FakeHandle>::default()));

    let enc_a = reg.borrow_mut().begin_external_encoder(11).expect("track A");
    let enc_b = reg.borrow_mut().begin_external_encoder(22).expect("track B");

    drop(FakeOwned::new(20, Rc::clone(&destroyed), Rc::clone(&reg)));
    assert!(destroyed.borrow().is_empty());

    // Encoder A drops unsubmitted while B is still open: stays parked.
    assert!(reg.borrow_mut().end_encoder_token(11, &enc_a).is_empty());
    assert_eq!(reg.borrow().active_encoders(), 1);
    assert_eq!(reg.borrow().retired_len(), 1);

    // Duplicate guard settle on A is idempotent.
    assert!(reg.borrow_mut().end_encoder_token(11, &enc_a).is_empty());
    assert_eq!(reg.borrow().active_encoders(), 1);

    // Encoder B drops unsubmitted: parked handle destroys now.
    for h in reg.borrow_mut().end_encoder_token(22, &enc_b) {
        h.destroy();
    }
    assert_eq!(*destroyed.borrow(), vec![20]);
    assert_eq!(reg.borrow().active_encoders(), 0);
    assert_eq!(reg.borrow().retired_len(), 0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn owned_gpu_texture_and_buffer_lifecycle_and_into_inner() {
    let Some((device, queue)) = crate::tests::gpu() else { return };
    let tex = OwnedTexture::from(device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("owned test tex"),
        size: rune_gpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: rune_gpu::TextureFormat::Rgba8Unorm,
        usage: rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::COPY_DST,
        view_formats: &[],
    }));
    assert_eq!(tex.width(), 4);
    assert_eq!(tex.as_ref().height(), 4);
    let cloned = tex.clone_handle();
    assert_eq!(tex, cloned);
    let raw = tex.into_inner();
    assert_eq!(raw, cloned);

    let buf = OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("owned test buf"),
        size: 64,
        usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    }));
    assert_eq!(buf.size(), 64);
    let mut encoder = device.create_command_encoder(&Default::default());
    let key = encoder_key(&encoder);
    let key_after_move = {
        let moved = encoder;
        let k = encoder_key(&moved);
        encoder = moved;
        k
    };
    assert_eq!(key, key_after_move, "encoder_key must be invariant across stack moves");
    track_encoder(&mut encoder);
    queue.submit([encoder.finish()]);
    flush_retired_for_encoder(key);

    // OwnedEncoder submits and drops unsubmitted cleanly.
    let mut guarded = OwnedEncoder::new(device.create_command_encoder(&Default::default()));
    let _ = guarded.encoder_mut();
    guarded.submit(&queue);
    let unsubmitted = OwnedEncoder::new(device.create_command_encoder(&Default::default()));
    drop(unsubmitted);

    drop(buf);
    drop(raw);
}
