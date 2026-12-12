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

#[test]
fn owned_wrappers_match_raw_wgpu_handle_sizes() {
    assert_eq!(std::mem::size_of::<OwnedTexture>(), std::mem::size_of::<wgpu::Texture>());
    assert_eq!(std::mem::size_of::<OwnedBuffer>(), std::mem::size_of::<wgpu::Buffer>());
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
fn steady_frame_external_encoder_registers_zero_submit_callbacks_when_nothing_parks() {
    let reg = Rc::new(RefCell::new(DeferRegistry::<FakeHandle>::default()));

    for key in 1u64..=10 {
        assert!(
            reg.borrow_mut().track_external_encoder(key).is_none(),
            "first track with empty parked set must not arm on_submitted_work_done",
        );
        assert!(
            reg.borrow_mut().track_external_encoder(key).is_none(),
            "repeat track with empty parked set must still arm zero callbacks",
        );
        assert_eq!(reg.borrow().active_encoders(), 1);
        assert_eq!(reg.borrow().armed_callbacks(), 0);
        assert_eq!(reg.borrow().pending_callbacks(), 0);
        assert!(reg.borrow_mut().finish_encoder(key).is_empty());
        assert_eq!(reg.borrow().active_encoders(), 0);
    }
}

#[test]
fn guarded_encoder_never_arms_callback_even_when_resources_park_and_settles_synchronously() {
    let destroyed = Rc::new(RefCell::new(Vec::new()));
    let reg = Rc::new(RefCell::new(DeferRegistry::<FakeHandle>::default()));

    let key = 55u64;
    assert!(reg.borrow_mut().begin_guarded_encoder(key));
    assert!(!reg.borrow_mut().begin_guarded_encoder(key), "duplicate guarded registration deduplicates");

    drop(FakeOwned::new(501, Rc::clone(&destroyed), Rc::clone(&reg)));
    assert!(destroyed.borrow().is_empty());
    assert_eq!(reg.borrow().retired_len(), 1);
    assert_eq!(reg.borrow().pending_callbacks(), 0, "guarded encoders never request submit callbacks");
    assert_eq!(reg.borrow().armed_callbacks(), 0);
    assert!(
        reg.borrow_mut().track_external_encoder(key).is_none(),
        "external track on an already-guarded encoder must not arm on_submitted_work_done",
    );

    for h in reg.borrow_mut().finish_encoder(key) {
        h.destroy();
    }
    assert_eq!(*destroyed.borrow(), vec![501]);
    assert_eq!(reg.borrow().active_encoders(), 0);
    assert_eq!(reg.borrow().retired_len(), 0);

    // An external encoder upgraded to guarded before its callback arms also stays callback-free.
    let key2 = 56u64;
    assert!(reg.borrow_mut().track_external_encoder(key2).is_none());
    drop(FakeOwned::new(502, Rc::clone(&destroyed), Rc::clone(&reg)));
    assert_eq!(reg.borrow().pending_callbacks(), 1);
    assert!(!reg.borrow_mut().begin_guarded_encoder(key2));
    assert_eq!(reg.borrow().pending_callbacks(), 0);
    assert!(reg.borrow_mut().track_external_encoder(key2).is_none());
    for h in reg.borrow_mut().finish_encoder(key2) {
        h.destroy();
    }
    assert_eq!(*destroyed.borrow(), vec![501, 502]);
}

#[test]
fn deferred_retirement_arms_callback_lazily_on_park_and_flushes_synchronously_after_submit() {
    let destroyed = Rc::new(RefCell::new(Vec::new()));
    let reg = Rc::new(RefCell::new(DeferRegistry::<FakeHandle>::default()));

    let key_a = 101u64;
    assert!(
        reg.borrow_mut().track_external_encoder(key_a).is_none(),
        "initial track with zero parked resources skips on_submitted_work_done",
    );
    assert!(
        reg.borrow_mut().track_external_encoder(key_a).is_none(),
        "duplicate track_encoder on same encoder deduplicates",
    );
    assert_eq!(reg.borrow().active_encoders(), 1);
    assert_eq!(reg.borrow().armed_callbacks(), 0);

    drop(FakeOwned::new(10, Rc::clone(&destroyed), Rc::clone(&reg)));
    drop(FakeOwned::new(11, Rc::clone(&destroyed), Rc::clone(&reg)));
    assert!(destroyed.borrow().is_empty(), "must not destroy while encoder is open");
    assert_eq!(reg.borrow().retired_len(), 2);
    assert_eq!(reg.borrow().pending_callbacks(), 1);

    let tok_a = reg
        .borrow_mut()
        .track_external_encoder(key_a)
        .expect("lazy callback arms once resources have parked");
    assert_eq!(reg.borrow().armed_callbacks(), 1);
    assert_eq!(reg.borrow().pending_callbacks(), 0);
    assert!(
        reg.borrow_mut().track_external_encoder(key_a).is_none(),
        "already-armed encoder must not attach a second callback",
    );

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

    // Open encoder A and drop resource 100 (only A is active).
    assert!(reg.borrow_mut().track_external_encoder(key_a).is_none());
    drop(FakeOwned::new(100, Rc::clone(&destroyed), Rc::clone(&reg)));
    let tok_a = reg.borrow_mut().track_external_encoder(key_a).expect("lazy arm A");

    // Open encoder B while A is still unsubmitted, then drop resource 200 (both A & B active).
    assert!(reg.borrow_mut().track_external_encoder(key_b).is_none());
    drop(FakeOwned::new(200, Rc::clone(&destroyed), Rc::clone(&reg)));
    let tok_b = reg.borrow_mut().track_external_encoder(key_b).expect("lazy arm B");
    assert!(destroyed.borrow().is_empty());
    assert_eq!(reg.borrow().active_encoders(), 2);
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

    // Submit (or drop unsubmitted) encoder B: both 200 and 300 destroy now.
    for h in reg.borrow_mut().finish_encoder(key_b) {
        h.destroy();
    }
    let mut got = destroyed.borrow().clone();
    got.sort_unstable();
    assert_eq!(got, vec![100, 200, 300]);
    assert_eq!(reg.borrow().active_encoders(), 0);
    assert_eq!(reg.borrow().retired_len(), 0);

    // Late callbacks for both encoders are clean no-ops.
    assert!(reg.borrow_mut().end_encoder_token(key_a, &tok_a).is_empty());
    assert!(reg.borrow_mut().end_encoder_token(key_b, &tok_b).is_empty());
}

#[test]
fn deferred_retirement_waits_for_unsubmitted_encoder_guard_drops() {
    let destroyed = Rc::new(RefCell::new(Vec::new()));
    let reg = Rc::new(RefCell::new(DeferRegistry::<FakeHandle>::default()));

    assert!(reg.borrow_mut().track_external_encoder(11).is_none());
    assert!(reg.borrow_mut().track_external_encoder(22).is_none());

    drop(FakeOwned::new(20, Rc::clone(&destroyed), Rc::clone(&reg)));
    assert!(destroyed.borrow().is_empty());
    assert_eq!(reg.borrow().pending_callbacks(), 2);

    let enc_a = reg.borrow_mut().track_external_encoder(11).expect("lazy arm A");
    let enc_b = reg.borrow_mut().track_external_encoder(22).expect("lazy arm B");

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
    let tex = OwnedTexture::from(device.create_texture(&wgpu::TextureDescriptor {
        label: Some("owned test tex"),
        size: wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    }));
    assert_eq!(tex.width(), 4);
    assert_eq!(tex.as_ref().height(), 4);
    let cloned = tex.clone_handle();
    assert_eq!(tex, cloned);
    let raw = tex.into_inner();
    assert_eq!(raw, cloned);

    let buf = OwnedBuffer::from(device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("owned test buf"),
        size: 64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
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
