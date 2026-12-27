use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use super::{
    Blob, MAX_FONT_BYTES, RegisterMode, RegisteredFace, Registry, SeenReg, StagedFace,
    add_sfnt_arc_into, arrive_into, commit_staged_into, content_hash, decode_owned_face_to_blob,
};

struct TrackedBytes {
    bytes: Vec<u8>,
    reads: Arc<AtomicUsize>,
}

impl AsRef<[u8]> for TrackedBytes {
    fn as_ref(&self) -> &[u8] {
        self.reads.fetch_add(1, Ordering::Relaxed);
        &self.bytes
    }
}

fn tracked_blob(bytes: &[u8]) -> (Blob, Arc<AtomicUsize>) {
    let reads = Arc::new(AtomicUsize::new(0));
    let blob = Blob::new(Arc::new(TrackedBytes { bytes: bytes.to_vec(), reads: Arc::clone(&reads) }));
    (blob, reads)
}

fn seed_face(registry: &Mutex<Registry>, count: &AtomicUsize, blob: Blob, family: &str) -> u64 {
    let id = blob.id();
    let mut arrived = registry.lock().unwrap();
    arrived.push_new(None, blob, vec![family.to_string()], RegisterMode::Replace, None);
    count.store(arrived.faces.len(), Ordering::Release);
    id
}

/// Builds a minimal valid SFNT (`OS/2`, `cmap`, `name`, plus optional `pad ` table when `pad > 0`).
fn synthetic_sfnt(family: &str, pad: usize) -> Vec<u8> {
    let mut string_buf = Vec::new();
    for unit in family.encode_utf16() {
        string_buf.extend_from_slice(&unit.to_be_bytes());
    }
    let mut name_table = Vec::new();
    name_table.extend_from_slice(&0u16.to_be_bytes());
    name_table.extend_from_slice(&1u16.to_be_bytes());
    name_table.extend_from_slice(&18u16.to_be_bytes());
    name_table.extend_from_slice(&3u16.to_be_bytes());
    name_table.extend_from_slice(&1u16.to_be_bytes());
    name_table.extend_from_slice(&0x0409u16.to_be_bytes());
    name_table.extend_from_slice(&1u16.to_be_bytes());
    name_table.extend_from_slice(&(string_buf.len() as u16).to_be_bytes());
    name_table.extend_from_slice(&0u16.to_be_bytes());
    name_table.extend_from_slice(&string_buf);

    // Format 4 cmap mapping 'A' (0x41) -> gid 1.
    let delta = (1i32 - 0x41i32) as i16;
    let mut sub = Vec::with_capacity(32);
    for word in [4u16, 32, 0, 4, 2, 1, 0, 0x0041, 0xFFFF, 0, 0x0041, 0xFFFF] {
        sub.extend_from_slice(&word.to_be_bytes());
    }
    sub.extend_from_slice(&delta.to_be_bytes());
    for word in [1u16, 0, 0] {
        sub.extend_from_slice(&word.to_be_bytes());
    }

    let mut cmap = Vec::with_capacity(12 + sub.len());
    cmap.extend_from_slice(&0u16.to_be_bytes());
    cmap.extend_from_slice(&1u16.to_be_bytes());
    cmap.extend_from_slice(&3u16.to_be_bytes());
    cmap.extend_from_slice(&1u16.to_be_bytes());
    cmap.extend_from_slice(&12u32.to_be_bytes());
    cmap.extend_from_slice(&sub);

    let mut os2 = vec![0u8; 78];
    os2[4..6].copy_from_slice(&400u16.to_be_bytes());
    os2[6..8].copy_from_slice(&5u16.to_be_bytes());

    let mut tables = vec![(*b"OS/2", os2), (*b"cmap", cmap), (*b"name", name_table)];
    if pad > 0 {
        tables.push((*b"pad ", vec![0u8; pad]));
    }
    tables.sort_by_key(|(tag, _)| *tag);

    let num = tables.len() as u16;
    let mut sfnt = Vec::new();
    sfnt.extend_from_slice(&[0, 1, 0, 0]);
    sfnt.extend_from_slice(&num.to_be_bytes());
    sfnt.extend_from_slice(&[0u8; 6]);
    let mut offset = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        sfnt.extend_from_slice(tag);
        sfnt.extend_from_slice(&0u32.to_be_bytes());
        sfnt.extend_from_slice(&(offset as u32).to_be_bytes());
        sfnt.extend_from_slice(&(data.len() as u32).to_be_bytes());
        offset += (data.len() + 3) & !3;
    }
    for (_, data) in &tables {
        sfnt.extend_from_slice(data);
        while sfnt.len() % 4 != 0 {
            sfnt.push(0);
        }
    }
    sfnt
}

#[test]
fn unique_length_and_invalid_faces_skip_hashing() {
    let mut reg = Registry::default();
    let a = synthetic_sfnt("FamA", 0);
    let b = synthetic_sfnt("FamB", 16);
    assert_ne!(a.len(), b.len());

    assert_eq!(reg.add_with_limit(Arc::from(a.as_slice()), MAX_FONT_BYTES), (vec!["FamA".into()], true));
    assert_eq!(reg.add_with_limit(Arc::from(b.as_slice()), MAX_FONT_BYTES), (vec!["FamB".into()], true));
    assert_eq!(reg.faces.len(), 2);
    assert!(reg.faces[0].hash.is_none());
    assert!(reg.faces[1].hash.is_none());

    for invalid in [vec![], b"not-a-font".to_vec(), vec![0u8; a.len()]] {
        assert_eq!(reg.add_with_limit(Arc::from(invalid), MAX_FONT_BYTES), (Vec::new(), false));
    }
    assert_eq!(reg.faces.len(), 2);
    assert!(reg.faces[0].hash.is_none());
    assert!(reg.faces[1].hash.is_none());
}

#[test]
fn shared_arc_pointer_and_single_same_len_copy_dedup_without_hashing() {
    let mut reg = Registry::default();
    let arc: Arc<[u8]> = Arc::from(synthetic_sfnt("FamA", 0));

    assert_eq!(reg.add_with_limit(Arc::clone(&arc), MAX_FONT_BYTES), (vec!["FamA".into()], true));
    assert_eq!(reg.add_with_limit(Arc::clone(&arc), MAX_FONT_BYTES), (vec!["FamA".into()], false));
    assert_eq!(reg.add_with_limit(Arc::from(arc.to_vec()), MAX_FONT_BYTES), (vec!["FamA".into()], false));
    assert_eq!(reg.faces.len(), 1);
    assert!(reg.faces[0].hash.is_none());
}

#[test]
fn multiple_same_len_faces_populate_lazy_hashes_and_verify_bytes_on_collision() {
    let mut reg = Registry::default();
    let a = synthetic_sfnt("FamA", 0);
    let b = synthetic_sfnt("FamB", 0);
    let c = synthetic_sfnt("FamC", 0);
    let d = synthetic_sfnt("FamD", 0);
    assert_eq!(a.len(), b.len());
    assert_eq!(b.len(), c.len());
    assert_eq!(c.len(), d.len());

    assert_eq!(reg.add_with_limit(Arc::from(a.as_slice()), MAX_FONT_BYTES), (vec!["FamA".into()], true));
    assert_eq!(reg.add_with_limit(Arc::from(b.as_slice()), MAX_FONT_BYTES), (vec!["FamB".into()], true));
    assert!(reg.faces[0].hash.is_none());
    assert!(reg.faces[1].hash.is_none());

    assert_eq!(reg.add_with_limit(Arc::from(c.as_slice()), MAX_FONT_BYTES), (vec!["FamC".into()], true));
    assert_eq!(reg.faces[0].hash, Some(content_hash(&a)));
    assert_eq!(reg.faces[1].hash, Some(content_hash(&b)));
    assert_eq!(reg.faces[2].hash, Some(content_hash(&c)));

    for (bytes, fam) in [(&a, "FamA"), (&b, "FamB"), (&c, "FamC")] {
        assert_eq!(reg.add_with_limit(Arc::from(bytes.as_slice()), MAX_FONT_BYTES), (vec![fam.into()], false));
    }
    assert_eq!(reg.faces.len(), 3);

    // Invalid same-length bytes with 2+ registered faces are rejected without altering state.
    assert_eq!(reg.add_with_limit(Arc::from(vec![0u8; a.len()]), MAX_FONT_BYTES), (Vec::new(), false));

    // A synthetic digest collision must still be rejected by the exact byte comparison.
    reg.faces[0].hash = Some(content_hash(&d));
    assert_eq!(reg.add_with_limit(Arc::from(d.as_slice()), MAX_FONT_BYTES), (vec!["FamD".into()], true));
    assert_eq!(reg.faces.len(), 4);
}

#[test]
fn outside_lock_paths_and_arrive_into_preserve_lazy_dedup_and_backfill() {
    let registry = Mutex::new(Registry::default());
    let count = AtomicUsize::new(0);
    let a = synthetic_sfnt("FamA", 0);
    let b = synthetic_sfnt("FamB", 0);
    let c = synthetic_sfnt("FamC", 0);
    let arc_a: Arc<[u8]> = Arc::from(a.as_slice());

    assert_eq!(
        add_sfnt_arc_into(&registry, &count, Arc::clone(&arc_a), RegisterMode::Replace, None),
        (vec!["FamA".into()], true),
    );
    assert_eq!(
        add_sfnt_arc_into(&registry, &count, Arc::clone(&arc_a), RegisterMode::Replace, None),
        (vec!["FamA".into()], false),
    );
    assert_eq!(
        add_sfnt_arc_into(&registry, &count, Arc::from(a.clone()), RegisterMode::Replace, None),
        (vec!["FamA".into()], false),
    );
    assert_eq!(count.load(Ordering::Acquire), 1);
    assert!(registry.lock().unwrap().faces[0].hash.is_none());

    // Single distinct same-length candidate across `registry + staged` stays unhashed.
    let batch = arrive_into(&registry, &count, vec![b.clone(), b"bad".to_vec()]);
    assert_eq!(batch, vec!["FamB".to_string()]);
    assert_eq!(count.load(Ordering::Acquire), 2);
    {
        let guard = registry.lock().unwrap();
        assert!(guard.faces[0].hash.is_none());
        assert!(guard.faces[1].hash.is_none());
    }

    assert_eq!(
        add_sfnt_arc_into(&registry, &count, Arc::from(c.as_slice()), RegisterMode::Replace, None),
        (vec!["FamC".into()], true),
    );
    assert_eq!(count.load(Ordering::Acquire), 3);
    {
        let guard = registry.lock().unwrap();
        assert_eq!(guard.faces[0].hash, Some(content_hash(&a)));
        assert_eq!(guard.faces[1].hash, Some(content_hash(&b)));
        assert_eq!(guard.faces[2].hash, Some(content_hash(&c)));
    }

    assert_eq!(
        add_sfnt_arc_into(&registry, &count, Arc::from(a.clone()), RegisterMode::Replace, None),
        (vec!["FamA".into()], false),
    );
    assert_eq!(count.load(Ordering::Acquire), 3);

    let (decoded_hash, decoded_blob) =
        decode_owned_face_to_blob(a.clone(), MAX_FONT_BYTES).expect("decode_owned_face_to_blob");
    assert_eq!(decoded_hash, content_hash(&a));
    assert_eq!(decoded_blob.data(), a.as_slice());
}

#[test]
fn single_same_len_distinct_insert_never_re_reads_existing_face_on_commit() {
    let registry = Mutex::new(Registry::default());
    let count = AtomicUsize::new(0);
    let a = synthetic_sfnt("FamA", 0);
    let b = synthetic_sfnt("FamB", 0);
    let (a_blob, a_reads) = tracked_blob(&a);
    let a_id = seed_face(&registry, &count, a_blob, "FamA");

    assert_eq!(
        add_sfnt_arc_into(&registry, &count, Arc::from(b.as_slice()), RegisterMode::Replace, None),
        (vec!["FamB".into()], true),
    );
    // 1 `as_ref` for `probe_same_len_from` (len/ptr) + 1 outside-lock byte comparison; 0 on commit.
    assert_eq!(a_reads.load(Ordering::Relaxed), 2);
    let guard = registry.lock().unwrap();
    assert_eq!(guard.faces[0].blob.id(), a_id);
    assert_ne!(guard.faces[1].blob.id(), a_id);
    assert!(guard.faces[0].hash.is_none());
    assert!(guard.faces[1].hash.is_none());
}

#[test]
fn mixed_registered_and_batch_same_len_faces_dedup_and_populate_hashes() {
    let a = synthetic_sfnt("FamA", 0);
    let b = synthetic_sfnt("FamB", 0);
    let c = synthetic_sfnt("FamC", 0);

    // Distinct A (registered) + batch [B, C]: all 3 registered with distinct IDs and hashes.
    let registry = Mutex::new(Registry::default());
    let count = AtomicUsize::new(0);
    let (a_blob, a_reads) = tracked_blob(&a);
    let a_id = seed_face(&registry, &count, a_blob, "FamA");

    let names = arrive_into(&registry, &count, vec![b.clone(), c.clone()]);
    assert_eq!(names, vec!["FamB".to_string(), "FamC".to_string()]);
    assert_eq!(count.load(Ordering::Acquire), 3);
    // B: probe (1) + outside-lock eq (2); C: probe (3) + outside-lock hash (4); commit: 0.
    assert_eq!(a_reads.load(Ordering::Relaxed), 4);
    {
        let guard = registry.lock().unwrap();
        assert_eq!(guard.faces[0].blob.id(), a_id);
        assert_ne!(guard.faces[0].blob.id(), guard.faces[1].blob.id());
        assert_ne!(guard.faces[0].blob.id(), guard.faces[2].blob.id());
        assert_ne!(guard.faces[1].blob.id(), guard.faces[2].blob.id());
        assert_eq!(guard.faces[0].hash, Some(content_hash(&a)));
        assert_eq!(guard.faces[1].hash, Some(content_hash(&b)));
        assert_eq!(guard.faces[2].hash, Some(content_hash(&c)));
    }

    // Batch [B, C] where C == A preserves A's blob ID and avoids duplicating A.
    let reg_dup_a = Mutex::new(Registry::default());
    let cnt_dup_a = AtomicUsize::new(0);
    let (a_blob, _) = tracked_blob(&a);
    let a_id = seed_face(&reg_dup_a, &cnt_dup_a, a_blob, "FamA");
    assert_eq!(
        arrive_into(&reg_dup_a, &cnt_dup_a, vec![b.clone(), a.clone()]),
        vec!["FamB".to_string(), "FamA".to_string()],
    );
    assert_eq!(cnt_dup_a.load(Ordering::Acquire), 2);
    assert_eq!(reg_dup_a.lock().unwrap().faces[0].blob.id(), a_id);

    // Batch [B, C] where C == B deduplicates inside the batch against A + B.
    let reg_dup_b = Mutex::new(Registry::default());
    let cnt_dup_b = AtomicUsize::new(0);
    let (a_blob, _) = tracked_blob(&a);
    let a_id = seed_face(&reg_dup_b, &cnt_dup_b, a_blob, "FamA");
    assert_eq!(
        arrive_into(&reg_dup_b, &cnt_dup_b, vec![b.clone(), b.clone()]),
        vec!["FamB".to_string()],
    );
    assert_eq!(cnt_dup_b.load(Ordering::Acquire), 2);
    let guard = reg_dup_b.lock().unwrap();
    assert_eq!(guard.faces[0].blob.id(), a_id);
    assert_ne!(guard.faces[1].blob.id(), a_id);
}

#[test]
fn commit_staged_snapshot_retry_handles_concurrent_same_len_insert_and_dup() {
    let a = synthetic_sfnt("FamA", 0);
    let b = synthetic_sfnt("FamB", 0);
    let c = synthetic_sfnt("FamC", 0);
    let mk_staged = |bytes: &[u8], fam: &str| StagedFace {
        face: RegisteredFace {
            hash: None,
            blob: Blob::from_vec(bytes.to_vec()),
            families: vec![fam.to_string()],
            mode: RegisterMode::Replace,
            unicode_ranges: None,
        },
        seen: SeenReg::default(),
    };

    // Simulate A arriving after B and C were staged at `checked_len = 0`.
    let registry = Mutex::new(Registry::default());
    let count = AtomicUsize::new(0);
    let (a_blob, a_reads) = tracked_blob(&a);
    let a_id = seed_face(&registry, &count, a_blob, "FamA");
    let mut names = vec!["FamB".to_string(), "FamC".to_string()];
    let mut backfill = Vec::new();
    assert!(commit_staged_into(&registry, &count, vec![mk_staged(&b, "FamB"), mk_staged(&c, "FamC")], &mut names, &mut backfill));
    assert!(backfill.is_empty());
    assert_eq!(count.load(Ordering::Acquire), 3);
    // B probe (1) + C probe (2) + single outside-lock hash of A reused via backfill (3).
    assert_eq!(a_reads.load(Ordering::Relaxed), 3);
    {
        let guard = registry.lock().unwrap();
        assert_eq!(guard.faces[0].blob.id(), a_id);
        assert_eq!(guard.faces[0].hash, Some(content_hash(&a)));
        assert_eq!(guard.faces[1].hash, Some(content_hash(&b)));
        assert_eq!(guard.faces[2].hash, Some(content_hash(&c)));
    }

    // Simulate A arriving concurrently when the staged batch contains a duplicate of A plus B.
    let reg_dup = Mutex::new(Registry::default());
    let cnt_dup = AtomicUsize::new(0);
    let (a_blob, _) = tracked_blob(&a);
    let a_id = seed_face(&reg_dup, &cnt_dup, a_blob, "FamA");
    let mut names_dup = vec!["FamA".to_string(), "FamB".to_string()];
    let mut backfill_dup = Vec::new();
    assert!(commit_staged_into(&reg_dup, &cnt_dup, vec![mk_staged(&a, "FamA"), mk_staged(&b, "FamB")], &mut names_dup, &mut backfill_dup));
    assert!(backfill_dup.is_empty());
    assert_eq!(cnt_dup.load(Ordering::Acquire), 2);
    let guard = reg_dup.lock().unwrap();
    assert_eq!(guard.faces.len(), 2);
    assert_eq!(guard.faces[0].blob.id(), a_id);
    assert_eq!(guard.faces[1].families, vec!["FamB".to_string()]);
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn concurrent_identical_registrations_insert_once_with_same_blob_id() {
    use std::sync::Barrier;

    let a = synthetic_sfnt("FamA", 0);
    let b = synthetic_sfnt("FamB", 0);
    let c = synthetic_sfnt("FamC", 0);

    for _ in 0..16 {
        let registry = Mutex::new(Registry::default());
        let count = AtomicUsize::new(0);
        let barrier = Barrier::new(2);
        let (r1, r2) = std::thread::scope(|s| {
            let t1 = s.spawn(|| {
                let copy: Arc<[u8]> = Arc::from(a.clone());
                barrier.wait();
                let res = add_sfnt_arc_into(&registry, &count, copy, RegisterMode::Replace, None);
                let id = registry.lock().unwrap().faces[0].blob.id();
                (res, id)
            });
            let t2 = s.spawn(|| {
                let copy: Arc<[u8]> = Arc::from(a.clone());
                barrier.wait();
                let res = add_sfnt_arc_into(&registry, &count, copy, RegisterMode::Replace, None);
                let id = registry.lock().unwrap().faces[0].blob.id();
                (res, id)
            });
            (t1.join().unwrap(), t2.join().unwrap())
        });
        assert_eq!(r1.0.0, vec!["FamA".to_string()]);
        assert_eq!(r2.0.0, vec!["FamA".to_string()]);
        assert_ne!(r1.0.1, r2.0.1, "exactly one thread must report a new insertion");
        assert_eq!(r1.1, r2.1, "both threads must observe the exact same Blob::id()");
        assert_eq!(count.load(Ordering::Acquire), 1);
        let guard = registry.lock().unwrap();
        assert_eq!(guard.faces.len(), 1);
        assert_eq!(guard.faces[0].blob.id(), r1.1);
        assert!(guard.faces[0].hash.is_none());
    }

    // Concurrent distinct same-length inserts B and C alongside pre-seeded A populate all 3 hashes.
    let registry = Mutex::new(Registry::default());
    let count = AtomicUsize::new(0);
    seed_face(&registry, &count, Blob::from_vec(a.clone()), "FamA");
    let barrier = Barrier::new(2);
    std::thread::scope(|s| {
        let t1 = s.spawn(|| {
            barrier.wait();
            add_sfnt_arc_into(&registry, &count, Arc::from(b.clone()), RegisterMode::Replace, None)
        });
        let t2 = s.spawn(|| {
            barrier.wait();
            add_sfnt_arc_into(&registry, &count, Arc::from(c.clone()), RegisterMode::Replace, None)
        });
        assert_eq!(t1.join().unwrap(), (vec!["FamB".into()], true));
        assert_eq!(t2.join().unwrap(), (vec!["FamC".into()], true));
    });
    assert_eq!(count.load(Ordering::Acquire), 3);
    let guard = registry.lock().unwrap();
    assert_eq!(guard.faces.len(), 3);
    assert!(guard.faces.iter().all(|f| f.hash == Some(content_hash(f.blob.data()))));
    let mut ids: Vec<u64> = guard.faces.iter().map(|f| f.blob.id()).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 3);

    // Concurrent overlapping `arrive_into` batches insert each face once with shared IDs.
    let reg_batch = Mutex::new(Registry::default());
    let cnt_batch = AtomicUsize::new(0);
    let batch_barrier = Barrier::new(2);
    std::thread::scope(|s| {
        let t1 = s.spawn(|| {
            batch_barrier.wait();
            arrive_into(&reg_batch, &cnt_batch, vec![a.clone(), b.clone()])
        });
        let t2 = s.spawn(|| {
            batch_barrier.wait();
            arrive_into(&reg_batch, &cnt_batch, vec![b.clone(), a.clone()])
        });
        assert_eq!(t1.join().unwrap().len(), 2);
        assert_eq!(t2.join().unwrap().len(), 2);
    });
    assert_eq!(cnt_batch.load(Ordering::Acquire), 2);
    let guard = reg_batch.lock().unwrap();
    assert_eq!(guard.faces.len(), 2);
    assert_ne!(guard.faces[0].blob.id(), guard.faces[1].blob.id());
}
