use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use super::{
    MAX_FONT_BYTES, RegisterMode, Registry, add_sfnt_arc_into, arrive_into, content_hash,
    decode_owned_face_to_blob,
};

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
        add_sfnt_arc_into(&registry, &count, Arc::clone(&arc_a), RegisterMode::Replace),
        (vec!["FamA".into()], true),
    );
    assert_eq!(
        add_sfnt_arc_into(&registry, &count, Arc::clone(&arc_a), RegisterMode::Replace),
        (vec!["FamA".into()], false),
    );
    assert_eq!(
        add_sfnt_arc_into(&registry, &count, Arc::from(a.clone()), RegisterMode::Replace),
        (vec!["FamA".into()], false),
    );
    assert_eq!(count.load(Ordering::Acquire), 1);
    assert!(registry.lock().unwrap().faces[0].hash.is_none());

    let batch = arrive_into(&registry, &count, vec![b.clone(), b.clone(), a.clone(), b"bad".to_vec()]);
    assert_eq!(batch, vec!["FamB".to_string(), "FamA".to_string()]);
    assert_eq!(count.load(Ordering::Acquire), 2);
    {
        let guard = registry.lock().unwrap();
        assert!(guard.faces[0].hash.is_none());
        assert!(guard.faces[1].hash.is_none());
    }

    assert_eq!(
        add_sfnt_arc_into(&registry, &count, Arc::from(c.as_slice()), RegisterMode::Replace),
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
        add_sfnt_arc_into(&registry, &count, Arc::from(a.clone()), RegisterMode::Replace),
        (vec!["FamA".into()], false),
    );
    assert_eq!(count.load(Ordering::Acquire), 3);

    let (decoded_hash, decoded_blob) =
        decode_owned_face_to_blob(a.clone(), MAX_FONT_BYTES).expect("decode_owned_face_to_blob");
    assert_eq!(decoded_hash, content_hash(&a));
    assert_eq!(decoded_blob.data(), a.as_slice());
}
