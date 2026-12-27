use super::*;

fn make_container(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let table_end = 32 + chunks.len() * 4;
    let body_len: usize = chunks.iter().map(|(_, payload)| 8 + payload.len()).sum();
    let total_len = table_end + body_len;
    let mut blob = Vec::with_capacity(total_len);
    blob.extend_from_slice(b"DXBC");
    blob.extend_from_slice(&[0u8; 16]); // digest
    blob.extend_from_slice(&1u32.to_le_bytes()); // version
    blob.extend_from_slice(&(total_len as u32).to_le_bytes());
    blob.extend_from_slice(&(chunks.len() as u32).to_le_bytes());
    let mut offset = table_end;
    for (_, payload) in chunks {
        blob.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += 8 + payload.len();
    }
    for (fourcc, payload) in chunks {
        blob.extend_from_slice(*fourcc);
        blob.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        blob.extend_from_slice(payload);
    }
    blob
}

#[test]
fn pso_lock_skipped_only_for_verified_dxil_on_allowed_adapters() {
    let dxil_vs = make_container(&[(b"ISG1", b"in"), (b"DXIL", b"vs-bitcode")]);
    let dxil_fs = make_container(&[(b"OSG1", b"out"), (b"DXIL", b"fs-bitcode")]);
    let dxbc_shex = make_container(&[(b"SHEX", b"sm5")]);
    let dxbc_shdr = make_container(&[(b"SHDR", b"sm4")]);
    let hybrid = make_container(&[(b"DXIL", b"bc"), (b"SHEX", b"sm5")]);

    // Supported hardware adapter: DXIL-only graphics, depth-only, and compute skip the lock.
    assert!(!should_lock_pso_creation(true, &[&dxil_vs, &dxil_fs]));
    assert!(!should_lock_pso_creation(true, &[&dxil_vs]));

    // DXBC, mixed DXIL+DXBC, hybrid, empty, and malformed stages stay serialized.
    assert!(should_lock_pso_creation(true, &[&dxbc_shex, &dxbc_shex]));
    assert!(should_lock_pso_creation(true, &[&dxbc_shdr]));
    assert!(should_lock_pso_creation(true, &[&dxil_vs, &dxbc_shex]));
    assert!(should_lock_pso_creation(true, &[&dxbc_shex, &dxil_fs]));
    assert!(should_lock_pso_creation(true, &[&hybrid]));
    assert!(should_lock_pso_creation(true, &[]));
    assert!(should_lock_pso_creation(true, &[b"DXBC"]));

    // Disallowed adapters (WARP / pre-31 Intel) stay serialized even for DXIL-only pipelines.
    assert!(should_lock_pso_creation(false, &[&dxil_vs, &dxil_fs]));
    assert!(should_lock_pso_creation(false, &[&dxil_vs]));

    // Guard helper does not touch `DX12_PSO_LOCK` when bypassing it.
    let held = DX12_PSO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    assert!(lock_pso_creation_if_needed(true, &[&dxil_vs, &dxil_fs]).is_none());
    drop(held);
    assert!(lock_pso_creation_if_needed(true, &[&dxbc_shex]).is_some());
}
