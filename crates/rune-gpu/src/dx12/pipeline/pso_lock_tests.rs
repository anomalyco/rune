//! Pure-Rust unit and concurrency tests for DX12 DXIL/DXBC container detection and conditional
//! `DX12_PSO_LOCK` serialization (run on all platforms without requiring a GPU).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;

use super::{
    DXBC_HEADER_LEN, DXBC_MAGIC, DXIL_FOURCC, SHDR_FOURCC, SHEX_FOURCC,
    compute_pipeline_needs_pso_lock, graphics_pipeline_needs_pso_lock, is_dxil_container,
    with_pso_lock, with_pso_lock_on,
};

fn build_container(parts: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let table_end = DXBC_HEADER_LEN + parts.len() * 4;
    let body_len: usize = parts.iter().map(|(_, data)| 8 + data.len()).sum();
    let total_len = table_end + body_len;

    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(DXBC_MAGIC);
    out.extend_from_slice(&[0u8; 16]); // digest
    out.extend_from_slice(&1u32.to_le_bytes()); // version 1.0
    out.extend_from_slice(&(total_len as u32).to_le_bytes());
    out.extend_from_slice(&(parts.len() as u32).to_le_bytes());

    let mut offset = table_end as u32;
    for (_, data) in parts {
        out.extend_from_slice(&offset.to_le_bytes());
        offset += (8 + data.len()) as u32;
    }
    for (fourcc, data) in parts {
        out.extend_from_slice(*fourcc);
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(data);
    }
    out
}

fn make_dxil_part(bitcode_offset: u32, bitcode: &[u8]) -> Vec<u8> {
    let extra = (bitcode_offset as usize).saturating_sub(16);
    let total_bytes = 24 + extra + bitcode.len();
    let mut part = Vec::with_capacity(total_bytes);
    part.extend_from_slice(&((1u32 << 16) | (6 << 4)).to_le_bytes()); // vs_6_0
    part.extend_from_slice(&(total_bytes.div_ceil(4) as u32).to_le_bytes());
    part.extend_from_slice(DXIL_FOURCC);
    part.extend_from_slice(&0x0001_0000u32.to_le_bytes()); // DXIL 1.0
    part.extend_from_slice(&bitcode_offset.to_le_bytes());
    part.extend_from_slice(&(bitcode.len() as u32).to_le_bytes());
    part.resize(8 + bitcode_offset as usize, 0);
    part.extend_from_slice(bitcode);
    part
}

fn sample_dxil_container() -> Vec<u8> {
    let dxil = make_dxil_part(16, b"BC\xc0\xde\x01\x02\x03\x04");
    build_container(&[(b"SFI0", &[0u8; 8]), (DXIL_FOURCC, &dxil), (b"HASH", &[0u8; 20])])
}

fn sample_dxbc_shex_container() -> Vec<u8> {
    build_container(&[(b"RDEF", &[0u8; 28]), (SHEX_FOURCC, &[0u8; 32]), (b"STAT", &[0u8; 16])])
}

fn sample_dxbc_shdr_container() -> Vec<u8> {
    build_container(&[(SHDR_FOURCC, &[0u8; 32])])
}

#[test]
fn detects_valid_dxil_and_rejects_dxbc_hybrid_and_malformed_containers() {
    let dxil = sample_dxil_container();
    assert!(is_dxil_container(&dxil));

    // Non-default `BitcodeOffset` (>= 16) with padding before bitcode is valid.
    let padded_dxil = make_dxil_part(20, b"BC\xc0\xde");
    assert!(is_dxil_container(&build_container(&[(DXIL_FOURCC, &padded_dxil)])));

    // Legacy SM 5.x (`SHEX`) and SM 4.x (`SHDR`) containers require the DXBC lock.
    assert!(!is_dxil_container(&sample_dxbc_shex_container()));
    assert!(!is_dxil_container(&sample_dxbc_shdr_container()));

    // Real shipped precompiled Rune DXBC blobs must stay serialized.
    let flat_archive = crate::builtin_dxbc::flat_archive();
    assert!(!flat_archive.is_empty());
    assert!(!is_dxil_container(flat_archive));

    // Hybrid containers with both DXIL and DXBC bytecode stay conservatively locked regardless of order.
    let dxil_part = make_dxil_part(16, b"BC\xc0\xde");
    assert!(!is_dxil_container(&build_container(&[(DXIL_FOURCC, &dxil_part), (SHEX_FOURCC, &[0u8; 16])])));
    assert!(!is_dxil_container(&build_container(&[(SHEX_FOURCC, &[0u8; 16]), (DXIL_FOURCC, &dxil_part)])));
    assert!(!is_dxil_container(&build_container(&[(DXIL_FOURCC, &dxil_part), (SHDR_FOURCC, &[0u8; 16])])));

    // Debug-only `ILDB` without executable `DXIL` part is not accepted.
    assert!(!is_dxil_container(&build_container(&[(b"ILDB", &dxil_part)])));

    // Empty / truncated / bad-magic / out-of-bounds / overlapping containers return false.
    assert!(!is_dxil_container(&[]));
    assert!(!is_dxil_container(&dxil[..DXBC_HEADER_LEN - 1]));
    let mut bad_magic = dxil.clone();
    bad_magic[0] = b'X';
    assert!(!is_dxil_container(&bad_magic));
    assert!(!is_dxil_container(&build_container(&[])));
    assert!(!is_dxil_container(&dxil[..dxil.len() - 4]));

    // Chunk offset pointing back into the container header / offset table is rejected.
    let mut bad_offset = dxil.clone();
    bad_offset[DXBC_HEADER_LEN..DXBC_HEADER_LEN + 4].copy_from_slice(&4u32.to_le_bytes());
    assert!(!is_dxil_container(&bad_offset));

    // Huge chunk count overflowing the offset table is rejected.
    let mut bad_count = dxil.clone();
    bad_count[28..32].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(!is_dxil_container(&bad_count));

    // Malformed DXIL part payloads are rejected.
    assert!(!is_dxil_container(&build_container(&[(DXIL_FOURCC, &[])])));
    assert!(!is_dxil_container(&build_container(&[(DXIL_FOURCC, &[0u8; 23])])));
    let mut bad_dxil_magic = dxil_part.clone();
    bad_dxil_magic[8..12].copy_from_slice(b"NOPE");
    assert!(!is_dxil_container(&build_container(&[(DXIL_FOURCC, &bad_dxil_magic)])));
    let mut small_bc_off = dxil_part.clone();
    small_bc_off[16..20].copy_from_slice(&12u32.to_le_bytes());
    assert!(!is_dxil_container(&build_container(&[(DXIL_FOURCC, &small_bc_off)])));
    let mut zero_bc_size = dxil_part.clone();
    zero_bc_size[20..24].copy_from_slice(&0u32.to_le_bytes());
    assert!(!is_dxil_container(&build_container(&[(DXIL_FOURCC, &zero_bc_size)])));
    let mut oob_bc_size = dxil_part;
    oob_bc_size[20..24].copy_from_slice(&9999u32.to_le_bytes());
    assert!(!is_dxil_container(&build_container(&[(DXIL_FOURCC, &oob_bc_size)])));
}

#[test]
fn pipeline_lock_policy_covers_graphics_depth_only_mixed_and_compute_stages() {
    let dxil = sample_dxil_container();
    let dxbc = sample_dxbc_shex_container();

    // Pure-DXIL graphics (VS+PS and VS-only) and compute skip `DX12_PSO_LOCK`.
    assert!(!graphics_pipeline_needs_pso_lock(&dxil, Some(&dxil)));
    assert!(!graphics_pipeline_needs_pso_lock(&dxil, None));
    assert!(!compute_pipeline_needs_pso_lock(&dxil));

    // Any DXBC or invalid stage forces `DX12_PSO_LOCK`.
    assert!(graphics_pipeline_needs_pso_lock(&dxbc, Some(&dxbc)));
    assert!(graphics_pipeline_needs_pso_lock(&dxil, Some(&dxbc)));
    assert!(graphics_pipeline_needs_pso_lock(&dxbc, Some(&dxil)));
    assert!(graphics_pipeline_needs_pso_lock(&dxbc, None));
    assert!(graphics_pipeline_needs_pso_lock(b"short", Some(&dxil)));
    assert!(graphics_pipeline_needs_pso_lock(&dxil, Some(b"short")));
    assert!(compute_pipeline_needs_pso_lock(&dxbc));
    assert!(compute_pipeline_needs_pso_lock(b"short"));
}

#[test]
fn dxil_pipelines_run_concurrently_while_dxbc_pipelines_stay_serialized() {
    let lock = Arc::new(Mutex::new(()));
    let dxil = sample_dxil_container();
    let dxbc = sample_dxbc_shex_container();

    // Four pure-DXIL pipelines enter `with_pso_lock_on` concurrently and rendezvous at a 4-thread
    // barrier inside the critical section (which would deadlock if the mutex were held).
    let barrier = Arc::new(Barrier::new(4));
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let dxil_needs_lock = graphics_pipeline_needs_pso_lock(&dxil, Some(&dxil));
    assert!(!dxil_needs_lock);
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let lock = Arc::clone(&lock);
            let barrier = Arc::clone(&barrier);
            let active = Arc::clone(&active);
            let peak = Arc::clone(&peak);
            thread::spawn(move || {
                with_pso_lock_on(&lock, dxil_needs_lock, || {
                    let cur = active.fetch_add(1, Ordering::AcqRel) + 1;
                    peak.fetch_max(cur, Ordering::AcqRel);
                    barrier.wait();
                    active.fetch_sub(1, Ordering::AcqRel);
                });
            })
        })
        .collect();
    for h in handles {
        h.join().expect("DXIL worker panicked");
    }
    assert_eq!(peak.load(Ordering::Acquire), 4);

    // Four DXBC pipelines must remain strictly serialized (peak active == 1).
    let dxbc_needs_lock = graphics_pipeline_needs_pso_lock(&dxbc, Some(&dxbc));
    assert!(dxbc_needs_lock);
    let active_dxbc = Arc::new(AtomicUsize::new(0));
    let peak_dxbc = Arc::new(AtomicUsize::new(0));
    let start = Arc::new(Barrier::new(4));
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let lock = Arc::clone(&lock);
            let start = Arc::clone(&start);
            let active = Arc::clone(&active_dxbc);
            let peak = Arc::clone(&peak_dxbc);
            thread::spawn(move || {
                start.wait();
                with_pso_lock_on(&lock, dxbc_needs_lock, || {
                    let cur = active.fetch_add(1, Ordering::AcqRel) + 1;
                    peak.fetch_max(cur, Ordering::AcqRel);
                    thread::yield_now();
                    active.fetch_sub(1, Ordering::AcqRel);
                });
            })
        })
        .collect();
    for h in handles {
        h.join().expect("DXBC worker panicked");
    }
    assert_eq!(peak_dxbc.load(Ordering::Acquire), 1);

    // Holding the DXBC lock does not block a pure-DXIL pipeline on another thread.
    let _held = lock.lock().unwrap();
    let ran = with_pso_lock_on(&lock, compute_pipeline_needs_pso_lock(&dxil), || true);
    assert!(ran);
    drop(_held);

    // Smoke-check process-wide `with_pso_lock` helper in both modes.
    assert_eq!(with_pso_lock(false, || 1usize), 1);
    assert_eq!(with_pso_lock(true, || 2usize), 2);
}
