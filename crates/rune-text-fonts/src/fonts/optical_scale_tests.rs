//! Optical-scale blob memo cache rest tests.

use crate::fonts::blob::FontBlob;

use super::{BLOB_SCALES, has_any, record_family_scale, rest, scale_for_family, scale_for_font};

/// Minimal SFNT carrying a single Windows English UTF-16BE Family Name (name ID 1) record.
fn name_only_sfnt(family: &str) -> Vec<u8> {
    let utf16: Vec<u8> = family.encode_utf16().flat_map(u16::to_be_bytes).collect();
    let string_offset = 6u16 + 12;
    let mut name = Vec::with_capacity(usize::from(string_offset) + utf16.len());
    for v in [0u16, 1, string_offset, 3, 1, 0x0409, 1, utf16.len() as u16, 0] {
        name.extend_from_slice(&v.to_be_bytes());
    }
    name.extend_from_slice(&utf16);

    let mut out = Vec::with_capacity(28 + name.len() + 3);
    out.extend_from_slice(&[0, 1, 0, 0]);
    for v in [1u16, 16, 0, 0] {
        out.extend_from_slice(&v.to_be_bytes());
    }
    out.extend_from_slice(b"name");
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&28u32.to_be_bytes());
    out.extend_from_slice(&(name.len() as u32).to_be_bytes());
    out.extend_from_slice(&name);
    while out.len() % 4 != 0 {
        out.push(0);
    }
    out
}

fn blob_cache_stats() -> (usize, usize) {
    BLOB_SCALES.get().map_or((0, 0), |cache| {
        let guard = cache.read().unwrap_or_else(|e| e.into_inner());
        (guard.len(), guard.capacity())
    })
}

#[test]
fn rest_clears_blob_cache_and_preserves_family_scales() {
    let _rest_lock = crate::fonts::system_fonts::lock_rest_tests();
    let was_initialized = BLOB_SCALES.get().is_some();
    rest();
    if !was_initialized {
        assert!(BLOB_SCALES.get().is_none(), "rest() must not eagerly initialize BLOB_SCALES");
    }

    let family = "RuneOpticalScaleRestFixture";
    let scaled = FontBlob::from_vec(name_only_sfnt(family));
    let unscaled = FontBlob::from_vec(vec![0u8; 4]);
    record_family_scale(family, 1.5);
    assert_eq!(scale_for_font(&scaled, 0), Some(1.5));
    assert_eq!(scale_for_font(&unscaled, 0), None);
    let (len, cap) = blob_cache_stats();
    assert!(len >= 2 && cap >= 2);

    #[cfg(not(target_arch = "wasm32"))]
    {
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            let _guard = BLOB_SCALES
                .get()
                .expect("BLOB_SCALES initialized")
                .read()
                .unwrap_or_else(|e| e.into_inner());
            locked_tx.send(()).unwrap();
            release_rx.recv().unwrap();
        });
        locked_rx.recv().unwrap();
        rest();
        release_tx.send(()).unwrap();
        handle.join().unwrap();
        assert!(blob_cache_stats().0 >= 2, "contended rest() must skip while read-locked");
    }

    crate::fonts::system_fonts::rest_platform();
    assert_eq!(blob_cache_stats(), (0, 0));
    assert!(has_any());
    assert_eq!(scale_for_family(family), Some(1.5));

    // Re-querying repopulates the memo cache cleanly from the preserved family scale.
    assert_eq!(scale_for_font(&scaled, 0), Some(1.5));
    assert!(blob_cache_stats().0 >= 1);

    // Updating the family scale calls `.clear()` leaving capacity allocated; rest() frees it.
    record_family_scale(family, 1.75);
    assert_eq!(blob_cache_stats().0, 0);
    assert!(blob_cache_stats().1 > 0);
    rest();
    assert_eq!(blob_cache_stats(), (0, 0));
    assert_eq!(scale_for_font(&scaled, 0), Some(1.75));
    rest();
    assert_eq!(blob_cache_stats(), (0, 0));
}
