//! Pure-Rust unit tests for DX12 `RUNEDXC1` pipeline cache envelope validation, aligned backing
//! storage, HRESULT classification, and deterministic PSO key hashing (no GPU required).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{
    AlignedBlob, CacheHeaderError, DX12_PIPELINE_CACHE_FORMAT_VERSION,
    DX12_PIPELINE_CACHE_HEADER_LEN, DX12_PIPELINE_CACHE_MAGIC, Dx12PipelineCache,
    MAX_PIPELINE_CACHE_BYTES, PSO_NAME_LEN, PipelineCacheIdentity, decode_cache_blob,
    encode_cache_blob, format_pso_name, hash_compute_pso, hash_graphics_pso,
    is_library_fatal_or_unsupported, lookup_epoch_counter, parse_epoch_label, parse_epoch_probe,
    register_epoch, unregister_epoch,
};
use crate::types::DeviceKey;
use crate::win_com::HResult;
use crate::win_com::d3d12::{
    D3D12_COMPUTE_PIPELINE_STATE_DESC, D3D12_ERROR_ADAPTER_NOT_FOUND,
    D3D12_ERROR_DRIVER_VERSION_MISMATCH, D3D12_GRAPHICS_PIPELINE_STATE_DESC,
    D3D12_INPUT_ELEMENT_DESC,
};
use crate::win_com::dxgi::{
    DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_UNSUPPORTED, DXGI_FORMAT_B8G8R8A8_UNORM,
    DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R32G32_FLOAT,
};

fn sample_identity() -> PipelineCacheIdentity {
    PipelineCacheIdentity::new(
        0x10DE,
        0x2684,
        0x5101_1462,
        0xA1,
        "32.0.15.7283",
        "NVIDIA GeForce RTX 4090",
    )
}

#[test]
fn header_round_trip_and_aligned_blob() {
    let id = sample_identity();
    for len in [1usize, 15, 16, 17, 255, 4096] {
        let payload: Vec<u8> = (0..len)
            .map(|i| (i.wrapping_mul(31) ^ 0x5A) as u8)
            .collect();
        let encoded = encode_cache_blob(&id, &payload).expect("encode valid payload");
        assert_eq!(encoded.len(), DX12_PIPELINE_CACHE_HEADER_LEN + len);
        assert_eq!(&encoded[..8], &DX12_PIPELINE_CACHE_MAGIC);
        assert_eq!(
            u32::from_le_bytes(encoded[8..12].try_into().unwrap()),
            DX12_PIPELINE_CACHE_FORMAT_VERSION
        );
        let decoded = decode_cache_blob(&encoded, &id).expect("decode valid payload");
        assert_eq!(decoded, payload.as_slice());

        let aligned = AlignedBlob::from_slice(decoded);
        assert_eq!(aligned.as_slice(), payload.as_slice());
        assert_eq!(
            (aligned.as_slice().as_ptr() as usize) % core::mem::align_of::<u128>(),
            0,
            "AlignedBlob must be u128-aligned for len={len}"
        );
    }
    assert!(
        encode_cache_blob(&id, &[]).is_none(),
        "empty payload rejected"
    );
}

#[test]
fn header_rejects_truncation_magic_version_identity_and_corruption() {
    let id = sample_identity();
    let payload = b"serialized-d3d12-pipeline-library-payload";
    let valid = encode_cache_blob(&id, payload).expect("encode");

    assert_eq!(decode_cache_blob(&[], &id), Err(CacheHeaderError::TooShort));
    assert_eq!(
        decode_cache_blob(&valid[..DX12_PIPELINE_CACHE_HEADER_LEN - 1], &id),
        Err(CacheHeaderError::TooShort)
    );

    let mut bad_magic = valid.clone();
    bad_magic[7] = b'2';
    assert_eq!(
        decode_cache_blob(&bad_magic, &id),
        Err(CacheHeaderError::BadMagic)
    );

    let mut bad_ver = valid.clone();
    bad_ver[8..12].copy_from_slice(&(DX12_PIPELINE_CACHE_FORMAT_VERSION + 1).to_le_bytes());
    assert_eq!(
        decode_cache_blob(&bad_ver, &id),
        Err(CacheHeaderError::FormatVersionMismatch)
    );

    let mut wrong_vendor = id;
    wrong_vendor.vendor_id ^= 1;
    assert_eq!(
        decode_cache_blob(&valid, &wrong_vendor),
        Err(CacheHeaderError::VendorMismatch)
    );

    let mut wrong_device = id;
    wrong_device.device_id ^= 1;
    assert_eq!(
        decode_cache_blob(&valid, &wrong_device),
        Err(CacheHeaderError::DeviceMismatch)
    );

    let mut wrong_subsys = id;
    wrong_subsys.sub_sys_id ^= 1;
    assert_eq!(
        decode_cache_blob(&valid, &wrong_subsys),
        Err(CacheHeaderError::SubSysMismatch)
    );

    let mut wrong_rev = id;
    wrong_rev.revision ^= 1;
    assert_eq!(
        decode_cache_blob(&valid, &wrong_rev),
        Err(CacheHeaderError::RevisionMismatch)
    );

    let mut wrong_ptr = id;
    wrong_ptr.ptr_width = 4;
    if wrong_ptr.ptr_width == id.ptr_width {
        wrong_ptr.ptr_width = 8;
    }
    assert_eq!(
        decode_cache_blob(&valid, &wrong_ptr),
        Err(CacheHeaderError::PtrWidthMismatch)
    );

    let wrong_driver = PipelineCacheIdentity::new(
        id.vendor_id,
        id.device_id,
        id.sub_sys_id,
        id.revision,
        "32.0.15.7284",
        "NVIDIA GeForce RTX 4090",
    );
    assert_eq!(
        decode_cache_blob(&valid, &wrong_driver),
        Err(CacheHeaderError::DriverVersionMismatch)
    );

    let wrong_desc = PipelineCacheIdentity::new(
        id.vendor_id,
        id.device_id,
        id.sub_sys_id,
        id.revision,
        "32.0.15.7283",
        "NVIDIA GeForce RTX 4080",
    );
    assert_eq!(
        decode_cache_blob(&valid, &wrong_desc),
        Err(CacheHeaderError::AdapterDescMismatch)
    );

    let mut zero_len = valid[..DX12_PIPELINE_CACHE_HEADER_LEN].to_vec();
    zero_len[96..104].copy_from_slice(&0u64.to_le_bytes());
    assert_eq!(
        decode_cache_blob(&zero_len, &id),
        Err(CacheHeaderError::EmptyPayload)
    );

    let mut huge_len = valid.clone();
    huge_len[96..104].copy_from_slice(&(MAX_PIPELINE_CACHE_BYTES as u64 + 1).to_le_bytes());
    assert_eq!(
        decode_cache_blob(&huge_len, &id),
        Err(CacheHeaderError::PayloadTooLarge)
    );

    assert_eq!(
        decode_cache_blob(&valid[..valid.len() - 1], &id),
        Err(CacheHeaderError::LengthMismatch)
    );
    let mut trailing = valid.clone();
    trailing.push(0);
    assert_eq!(
        decode_cache_blob(&trailing, &id),
        Err(CacheHeaderError::LengthMismatch)
    );

    let mut flipped = valid;
    let last = flipped.len() - 1;
    flipped[last] ^= 0x01;
    assert_eq!(
        decode_cache_blob(&flipped, &id),
        Err(CacheHeaderError::ChecksumMismatch)
    );
}

#[test]
fn hresult_classification_recovers_from_mismatch_and_stops_on_lost_or_unsupported() {
    assert!(!is_library_fatal_or_unsupported(
        D3D12_ERROR_DRIVER_VERSION_MISMATCH
    ));
    assert!(!is_library_fatal_or_unsupported(
        D3D12_ERROR_ADAPTER_NOT_FOUND
    ));
    assert!(!is_library_fatal_or_unsupported(HResult::E_INVALIDARG));
    assert!(!is_library_fatal_or_unsupported(HResult::E_OUTOFMEMORY));

    assert!(is_library_fatal_or_unsupported(DXGI_ERROR_DEVICE_REMOVED));
    assert!(is_library_fatal_or_unsupported(DXGI_ERROR_UNSUPPORTED));
    assert!(is_library_fatal_or_unsupported(HResult::E_NOTIMPL));
}

#[test]
#[allow(unsafe_code)]
fn pso_name_format_and_hashing_are_deterministic_and_sensitive() {
    let mut digest = [0u8; 32];
    for (i, b) in digest.iter_mut().enumerate() {
        *b = i as u8;
    }
    let wide = format_pso_name(&digest);
    assert_eq!(wide.len(), PSO_NAME_LEN);
    assert_eq!(wide[PSO_NAME_LEN - 1], 0);
    let utf8 = String::from_utf16(&wide[..PSO_NAME_LEN - 1]).expect("ASCII wide string");
    assert_eq!(utf8, "rune_000102030405060708090a0b0c0d0e0f");

    let rs_a = [0x11u8; 32];
    let rs_b = [0x22u8; 32];
    let make_desc = || {
        let mut d = D3D12_GRAPHICS_PIPELINE_STATE_DESC::default();
        d.NumRenderTargets = 1;
        d.RTVFormats[0] = DXGI_FORMAT_B8G8R8A8_UNORM;
        d.SampleDesc.Count = 1;
        d.RasterizerState.DepthBiasClamp = 0.0;
        d
    };
    let desc = make_desc();
    let elem = D3D12_INPUT_ELEMENT_DESC {
        SemanticName: c"LOC".as_ptr().cast(),
        SemanticIndex: 0,
        Format: DXGI_FORMAT_R32G32_FLOAT,
        InputSlot: 0,
        AlignedByteOffset: 0,
        ..Default::default()
    };

    // SAFETY: `elem.SemanticName` points to static NUL-terminated `c"LOC"`.
    let base = unsafe { hash_graphics_pso(&rs_a, b"vs", Some(b"ps"), &desc, &[elem]) };
    // SAFETY: same as above.
    let same = unsafe { hash_graphics_pso(&rs_a, b"vs", Some(b"ps"), &desc, &[elem]) };
    assert_eq!(base, same);

    // `-0.0` normalizes to `+0.0`.
    let mut neg_zero = make_desc();
    neg_zero.RasterizerState.DepthBiasClamp = -0.0;
    // SAFETY: same as above.
    assert_eq!(base, unsafe {
        hash_graphics_pso(&rs_a, b"vs", Some(b"ps"), &neg_zero, &[elem])
    });

    // SAFETY: same as above.
    assert_ne!(base, unsafe {
        hash_graphics_pso(&rs_b, b"vs", Some(b"ps"), &desc, &[elem])
    });
    // SAFETY: same as above.
    assert_ne!(base, unsafe {
        hash_graphics_pso(&rs_a, b"vs2", Some(b"ps"), &desc, &[elem])
    });
    // SAFETY: same as above.
    assert_ne!(base, unsafe {
        hash_graphics_pso(&rs_a, b"vs", None, &desc, &[elem])
    });

    let mut diff_rtv = make_desc();
    diff_rtv.RTVFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
    // SAFETY: same as above.
    assert_ne!(base, unsafe {
        hash_graphics_pso(&rs_a, b"vs", Some(b"ps"), &diff_rtv, &[elem])
    });

    let mut diff_elem = elem;
    diff_elem.AlignedByteOffset = 8;
    // SAFETY: same as above.
    assert_ne!(base, unsafe {
        hash_graphics_pso(&rs_a, b"vs", Some(b"ps"), &desc, &[diff_elem])
    });

    let cdesc = D3D12_COMPUTE_PIPELINE_STATE_DESC::default();
    let cmp_a = hash_compute_pso(&rs_a, b"cs", &cdesc);
    let cmp_b = hash_compute_pso(&rs_a, b"cs2", &cdesc);
    let cmp_rs = hash_compute_pso(&rs_b, b"cs", &cdesc);
    assert_ne!(cmp_a, cmp_b);
    assert_ne!(cmp_a, cmp_rs);
    // Graphics vs compute domain separation even with identical bytes and no PS.
    // SAFETY: empty `input_elements` contains no pointers.
    let gfx_empty = unsafe {
        hash_graphics_pso(
            &rs_a,
            b"cs",
            None,
            &D3D12_GRAPHICS_PIPELINE_STATE_DESC::default(),
            &[],
        )
    };
    assert_ne!(cmp_a, gfx_empty);
}

#[test]
fn inert_cache_preserves_device_key_and_returns_none() {
    let dev_a = DeviceKey::next();
    let dev_b = DeviceKey::next();
    let cache = Dx12PipelineCache::inert(dev_a, sample_identity());
    assert_eq!(cache.device_key(), dev_a);
    assert_ne!(cache.device_key(), dev_b);
    assert!(!cache.is_valid());
    assert!(cache.get_data().is_none());
}

#[test]
fn aligned_blob_handles_empty_and_unaligned_slices() {
    let empty = AlignedBlob::from_slice(&[]);
    assert!(empty.as_slice().is_empty());
    assert_eq!((empty.as_slice().as_ptr() as usize) % core::mem::align_of::<u128>(), 0);

    let buf: Vec<u8> = (0..128u8).map(|b| b.wrapping_mul(17) ^ 0x3C).collect();
    for offset in 0..16 {
        for len in [0usize, 1, 7, 15, 16, 17, 31, 32, 33, 64] {
            let src = &buf[offset..offset + len];
            let aligned = AlignedBlob::from_slice(src);
            assert_eq!(aligned.as_slice(), src);
            assert_eq!((aligned.as_slice().as_ptr() as usize) % core::mem::align_of::<u128>(), 0);
        }
    }
}

#[test]
fn epoch_probe_and_label_parsing_and_registry_lifecycle() {
    for id in [0u64, 1, 42, u64::MAX] {
        let mut probe = [0u8; 16];
        probe[..8].copy_from_slice(b"RUNEDXE1");
        probe[8..16].copy_from_slice(&id.to_le_bytes());
        assert_eq!(parse_epoch_probe(&probe), Some(id));
    }
    assert_eq!(parse_epoch_probe(&[]), None);
    assert_eq!(parse_epoch_probe(&[0u8; 15]), None);
    assert_eq!(parse_epoch_probe(&[0u8; 17]), None);
    let mut bad = [0u8; 17];
    bad[..8].copy_from_slice(b"RUNEDXE1");
    bad[8] = 1;
    assert_eq!(parse_epoch_probe(&bad), None);
    bad[..8].copy_from_slice(b"RUNEMPE1");
    assert_eq!(parse_epoch_probe(&bad[..16]), None);
    bad[..8].copy_from_slice(b"RUNEDXC1");
    assert_eq!(parse_epoch_probe(&bad[..16]), None);

    assert_eq!(parse_epoch_label(None), (None, 0));
    assert_eq!(parse_epoch_label(Some("plain")), (Some("plain"), 0));
    assert_eq!(
        parse_epoch_label(Some("rune-dxu-pipeline-cache#rune-epoch=9")),
        (Some("rune-dxu-pipeline-cache"), 9)
    );
    assert_eq!(parse_epoch_label(Some("#rune-epoch=7")), (None, 7));
    assert_eq!(parse_epoch_label(Some("a#rune-epoch=0")), (Some("a#rune-epoch=0"), 0));
    assert_eq!(parse_epoch_label(Some("a#rune-epoch=xyz")), (Some("a#rune-epoch=xyz"), 0));
    assert_eq!(parse_epoch_label(Some("a#rune-epoch=1#rune-epoch=2")), (Some("a#rune-epoch=1"), 2));

    let dev_a = DeviceKey::next();
    let dev_b = DeviceKey::next();
    let zero_counter = Arc::new(AtomicU64::new(0));
    register_epoch(dev_a, 0, Arc::downgrade(&zero_counter));
    assert!(lookup_epoch_counter(dev_a, 0).is_none());

    static NEXT_TEST_ID: AtomicU64 = AtomicU64::new(1 << 60);
    let cache_id = NEXT_TEST_ID.fetch_add(1, Ordering::Relaxed);
    let counter_a = Arc::new(AtomicU64::new(1));
    let counter_b = Arc::new(AtomicU64::new(10));
    register_epoch(dev_a, cache_id, Arc::downgrade(&counter_a));
    assert!(lookup_epoch_counter(dev_b, cache_id).is_none());

    // Registering the same cache_id on a second device stays isolated and does not overwrite dev_a.
    register_epoch(dev_b, cache_id, Arc::downgrade(&counter_b));
    let probe_a = Dx12PipelineCache::without_library(
        dev_a,
        sample_identity(),
        lookup_epoch_counter(dev_a, cache_id),
    );
    let probe_b = Dx12PipelineCache::without_library(
        dev_b,
        sample_identity(),
        lookup_epoch_counter(dev_b, cache_id),
    );
    assert!(probe_a.is_valid() && probe_b.is_valid());
    assert_eq!(probe_a.get_data(), Some(1u64.to_le_bytes().to_vec()));
    assert_eq!(probe_b.get_data(), Some(10u64.to_le_bytes().to_vec()));
    counter_a.fetch_add(2, Ordering::AcqRel);
    counter_b.fetch_add(20, Ordering::AcqRel);
    assert_eq!(probe_a.get_data(), Some(3u64.to_le_bytes().to_vec()));
    assert_eq!(probe_b.get_data(), Some(30u64.to_le_bytes().to_vec()));

    // Dropping dev_a's tracked handle unregisters only dev_a; dev_b remains intact.
    let tracked_a = Dx12PipelineCache {
        device_key: dev_a,
        identity: sample_identity(),
        inner: None,
        registry: Some((cache_id, Arc::downgrade(&counter_a))),
        probe_epoch: None,
    };
    let tracked_b = Dx12PipelineCache {
        device_key: dev_b,
        identity: sample_identity(),
        inner: None,
        registry: Some((cache_id, Arc::downgrade(&counter_b))),
        probe_epoch: None,
    };
    drop(tracked_a);
    assert!(lookup_epoch_counter(dev_a, cache_id).is_none());
    assert!(lookup_epoch_counter(dev_b, cache_id).is_some());
    assert_eq!(probe_b.get_data(), Some(30u64.to_le_bytes().to_vec()));

    // Dropping an older owner for the same (device_key, cache_id) leaves the newer entry intact.
    let counter_b2 = Arc::new(AtomicU64::new(99));
    register_epoch(dev_b, cache_id, Arc::downgrade(&counter_b2));
    drop(tracked_b);
    let probe_b2 = Dx12PipelineCache::without_library(
        dev_b,
        sample_identity(),
        lookup_epoch_counter(dev_b, cache_id),
    );
    assert_eq!(probe_b2.get_data(), Some(99u64.to_le_bytes().to_vec()));

    // Dropping the owning counter invalidates its weak probe so it never returns a frozen epoch.
    drop(counter_a);
    assert!(!probe_a.is_valid());
    assert_eq!(probe_a.get_data(), None);

    drop(counter_b);
    assert!(!probe_b.is_valid());
    assert_eq!(probe_b.get_data(), None);
    unregister_epoch(dev_b, cache_id, &Arc::downgrade(&counter_b2));
    drop(counter_b2);
    assert!(lookup_epoch_counter(dev_b, cache_id).is_none());
    assert!(!probe_b2.is_valid());
    assert_eq!(probe_b2.get_data(), None);
    unregister_epoch(dev_a, 0, &Arc::downgrade(&zero_counter));
}
