use crate::extensions::{dri3, randr, render, shape, shm, sync, xfixes, xinput, xkb};

use super::ext_cache::{
    EXT_ABSENT, EXT_PRESENT_TAG, EXT_UNQUERIED, ExtensionCache, KNOWN_EXT_COUNT, ext_slot_index,
    pack_ext, unpack_ext,
};
use super::{ExtensionInformation, ExtensionSet};

const KNOWN_NAMES: [&str; KNOWN_EXT_COUNT] = [
    randr::X11_EXTENSION_NAME,
    xinput::X11_EXTENSION_NAME,
    xfixes::X11_EXTENSION_NAME,
    sync::X11_EXTENSION_NAME,
    shape::X11_EXTENSION_NAME,
    shm::X11_EXTENSION_NAME,
    render::X11_EXTENSION_NAME,
    xkb::X11_EXTENSION_NAME,
    dri3::X11_EXTENSION_NAME,
];

fn assert_roundtrip(major_opcode: u8, first_event: u8, first_error: u8) {
    let info = ExtensionInformation { major_opcode, first_event, first_error };
    let packed = pack_ext(Some(info));
    assert_ne!(packed, EXT_UNQUERIED);
    assert_ne!(packed, EXT_ABSENT);
    assert_eq!(packed & 0xff, EXT_PRESENT_TAG);
    assert_eq!(unpack_ext(packed), Some(Some(info)));
}

#[test]
fn pack_unpack_sentinels_and_boundaries() {
    assert_eq!(EXT_UNQUERIED, 0);
    assert_eq!(EXT_ABSENT, 1);
    assert_eq!(EXT_PRESENT_TAG, 2);
    assert_eq!(unpack_ext(EXT_UNQUERIED), None);
    assert_eq!(pack_ext(None), EXT_ABSENT);
    assert_eq!(unpack_ext(EXT_ABSENT), Some(None));

    let boundaries: [(u8, u8, u8); 12] = [
        (0, 0, 0),
        (255, 255, 255),
        (1, 0, 0),
        (0, 255, 0),
        (0, 0, 255),
        (255, 0, 0),
        (0, 1, 0),
        (0, 0, 1),
        (128, 64, 32),
        (255, 255, 0),
        (0, 255, 255),
        (255, 0, 255),
    ];
    for (m, e, r) in boundaries {
        assert_roundtrip(m, e, r);
    }
}

#[test]
fn pack_unpack_all_byte_values_per_field() {
    for v in 0..=u8::MAX {
        assert_roundtrip(v, 0, 0);
        assert_roundtrip(v, 255, 255);
        assert_roundtrip(0, v, 0);
        assert_roundtrip(255, v, 255);
        assert_roundtrip(0, 0, v);
        assert_roundtrip(255, 255, v);
        assert_roundtrip(v, v.wrapping_mul(37), v.wrapping_mul(73) ^ 0xa5);
    }
}

#[test]
fn ext_slot_index_is_bijection_over_nine_known_extensions() {
    let mut seen = [false; KNOWN_EXT_COUNT];
    for (expected, name) in KNOWN_NAMES.iter().enumerate() {
        let idx = ext_slot_index(name).expect("known extension must have a slot");
        assert_eq!(idx, expected);
        assert!(!seen[idx], "duplicate slot index {idx} for {name}");
        seen[idx] = true;
    }
    assert!(seen.iter().all(|flag| *flag));

    let unknown = [
        "",
        "randr",
        "RANDR ",
        " RANDR",
        "BIG-REQUESTS",
        "GLX",
        "MIT-SCREEN-SAVER",
        "XC-MISC",
        "XVideo",
        "xinputextension",
    ];
    for name in unknown {
        assert_eq!(ext_slot_index(name), None, "unexpected slot for {name}");
    }
}

#[test]
fn extension_cache_known_and_overflow_entries_and_snapshot() {
    let cache = ExtensionCache::default();
    assert_eq!(cache.snapshot(), ExtensionSet::default());
    for name in KNOWN_NAMES {
        assert_eq!(cache.get(name), None);
    }
    assert_eq!(cache.get("BIG-REQUESTS"), None);

    // Zero payload stays distinct from both unqueried (`None`) and absent (`Some(None)`).
    let zero_info = ExtensionInformation { major_opcode: 0, first_event: 0, first_error: 0 };
    cache.insert(randr::X11_EXTENSION_NAME, Some(zero_info));
    assert_eq!(cache.get(randr::X11_EXTENSION_NAME), Some(Some(zero_info)));
    assert_eq!(cache.snapshot().randr, Some(zero_info));

    cache.insert(dri3::X11_EXTENSION_NAME, None);
    assert_eq!(cache.get(dri3::X11_EXTENSION_NAME), Some(None));
    assert_eq!(cache.snapshot().dri3, None);

    let xinput_info = ExtensionInformation { major_opcode: 131, first_event: 0, first_error: 129 };
    let xfixes_info = ExtensionInformation { major_opcode: 138, first_event: 87, first_error: 140 };
    let sync_info = ExtensionInformation { major_opcode: 134, first_event: 83, first_error: 134 };
    let shape_info = ExtensionInformation { major_opcode: 129, first_event: 64, first_error: 0 };
    let shm_info = ExtensionInformation { major_opcode: 130, first_event: 65, first_error: 128 };
    let render_info = ExtensionInformation { major_opcode: 139, first_event: 0, first_error: 142 };
    let xkb_info = ExtensionInformation { major_opcode: 135, first_event: 85, first_error: 137 };
    let dri3_info = ExtensionInformation { major_opcode: 149, first_event: 0, first_error: 0 };

    cache.insert(xinput::X11_EXTENSION_NAME, Some(xinput_info));
    cache.insert(xfixes::X11_EXTENSION_NAME, Some(xfixes_info));
    cache.insert(sync::X11_EXTENSION_NAME, Some(sync_info));
    cache.insert(shape::X11_EXTENSION_NAME, Some(shape_info));
    cache.insert(shm::X11_EXTENSION_NAME, Some(shm_info));
    cache.insert(render::X11_EXTENSION_NAME, Some(render_info));
    cache.insert(xkb::X11_EXTENSION_NAME, Some(xkb_info));
    cache.insert(dri3::X11_EXTENSION_NAME, Some(dri3_info));

    let expected_snap = ExtensionSet {
        randr: Some(zero_info),
        xinput: Some(xinput_info),
        xfixes: Some(xfixes_info),
        sync: Some(sync_info),
        shape: Some(shape_info),
        shm: Some(shm_info),
        render: Some(render_info),
        xkb: Some(xkb_info),
        dri3: Some(dri3_info),
    };
    assert_eq!(cache.snapshot(), expected_snap);

    // Overflow entries outside the nine known slots preserve insert, overwrite, and absence.
    let glx_info = ExtensionInformation { major_opcode: 152, first_event: 96, first_error: 160 };
    cache.insert("GLX", Some(glx_info));
    assert_eq!(cache.get("GLX"), Some(Some(glx_info)));
    cache.insert("GLX", None);
    assert_eq!(cache.get("GLX"), Some(None));
    assert_eq!(cache.snapshot(), expected_snap);

    // Empty and mixed `insert_batch` calls update known and overflow entries together.
    let batch_cache = ExtensionCache::default();
    batch_cache.insert_batch(&[]);
    assert_eq!(batch_cache.snapshot(), ExtensionSet::default());
    batch_cache.insert_batch(&[
        (randr::X11_EXTENSION_NAME, Some(zero_info)),
        (dri3::X11_EXTENSION_NAME, None),
        ("GLX", Some(glx_info)),
    ]);
    assert_eq!(batch_cache.get(randr::X11_EXTENSION_NAME), Some(Some(zero_info)));
    assert_eq!(batch_cache.get(dri3::X11_EXTENSION_NAME), Some(None));
    assert_eq!(batch_cache.get("GLX"), Some(Some(glx_info)));
    assert_eq!(batch_cache.snapshot().randr, Some(zero_info));
    assert_eq!(batch_cache.snapshot().dri3, None);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn extension_cache_concurrent_reads_and_writes_never_tear() {
    use std::sync::{Arc, Barrier};
    use std::thread;

    let cache = Arc::new(ExtensionCache::default());
    let expected: [Option<ExtensionInformation>; KNOWN_EXT_COUNT] = [
        Some(ExtensionInformation { major_opcode: 140, first_event: 89, first_error: 147 }),
        Some(ExtensionInformation { major_opcode: 131, first_event: 0, first_error: 129 }),
        None,
        Some(ExtensionInformation { major_opcode: 134, first_event: 83, first_error: 134 }),
        Some(ExtensionInformation { major_opcode: 0, first_event: 255, first_error: 0 }),
        None,
        Some(ExtensionInformation { major_opcode: 255, first_event: 128, first_error: 64 }),
        Some(ExtensionInformation { major_opcode: 135, first_event: 85, first_error: 137 }),
        Some(ExtensionInformation { major_opcode: 149, first_event: 1, first_error: 254 }),
    ];
    let overflow_info =
        Some(ExtensionInformation { major_opcode: 133, first_event: 0, first_error: 0 });

    let threads = 8usize;
    let barrier = Arc::new(Barrier::new(threads));
    let mut handles = Vec::with_capacity(threads);
    for tid in 0..threads {
        let cache = Arc::clone(&cache);
        let barrier = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            barrier.wait();
            for round in 0..256usize {
                let idx = (tid + round) % KNOWN_EXT_COUNT;
                if tid % 2 == 0 {
                    cache.insert(KNOWN_NAMES[idx], expected[idx]);
                    if idx == 0 {
                        cache.insert("BIG-REQUESTS", overflow_info);
                    }
                    if idx == 1 {
                        cache.insert("NO-SUCH-EXT", None);
                    }
                } else {
                    if let Some(observed) = cache.get(KNOWN_NAMES[idx]) {
                        assert_eq!(observed, expected[idx]);
                    }
                    if let Some(observed) = cache.get("BIG-REQUESTS") {
                        assert_eq!(observed, overflow_info);
                    }
                    if let Some(observed) = cache.get("NO-SUCH-EXT") {
                        assert_eq!(observed, None);
                    }
                }
            }
        }));
    }
    for handle in handles {
        handle.join().expect("worker thread panicked");
    }

    for (idx, name) in KNOWN_NAMES.iter().enumerate() {
        assert_eq!(cache.get(name), Some(expected[idx]));
    }
    assert_eq!(cache.get("BIG-REQUESTS"), Some(overflow_info));
    assert_eq!(cache.get("NO-SUCH-EXT"), Some(None));
    let snap = cache.snapshot();
    assert_eq!(snap.randr, expected[0]);
    assert_eq!(snap.xinput, expected[1]);
    assert_eq!(snap.xfixes, expected[2]);
    assert_eq!(snap.sync, expected[3]);
    assert_eq!(snap.shape, expected[4]);
    assert_eq!(snap.shm, expected[5]);
    assert_eq!(snap.render, expected[6]);
    assert_eq!(snap.xkb, expected[7]);
    assert_eq!(snap.dri3, expected[8]);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn extension_cache_snapshot_never_observes_partial_batch() {
    use core::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Barrier};
    use std::thread;

    let make_batch = |base: u8| -> ([(&'static str, Option<ExtensionInformation>); 5], ExtensionSet) {
        let info = |off: u8| ExtensionInformation {
            major_opcode: base.wrapping_add(off),
            first_event: base.wrapping_add(off.wrapping_mul(3)),
            first_error: base.wrapping_add(off.wrapping_mul(7)),
        };
        let r = Some(info(1));
        let xi = Some(info(2));
        let xf = Some(info(3));
        let sy = Some(info(4));
        let sh = Some(info(5));
        (
            [
                (randr::X11_EXTENSION_NAME, r),
                (xinput::X11_EXTENSION_NAME, xi),
                (xfixes::X11_EXTENSION_NAME, xf),
                (sync::X11_EXTENSION_NAME, sy),
                (shape::X11_EXTENSION_NAME, sh),
            ],
            ExtensionSet {
                randr: r,
                xinput: xi,
                xfixes: xf,
                sync: sy,
                shape: sh,
                ..ExtensionSet::default()
            },
        )
    };

    let cache = Arc::new(ExtensionCache::default());
    let done = Arc::new(AtomicBool::new(false));
    let barrier = Arc::new(Barrier::new(3));
    let mut readers = Vec::with_capacity(2);
    for _ in 0..2 {
        let cache = Arc::clone(&cache);
        let done = Arc::clone(&done);
        let barrier = Arc::clone(&barrier);
        readers.push(thread::spawn(move || {
            barrier.wait();
            let mut spins = 0usize;
            while !done.load(Ordering::Acquire) || spins < 256 {
                let snap = cache.snapshot();
                if snap != ExtensionSet::default() {
                    let seed = snap.randr.expect("randr must be populated with the batch");
                    let base = seed.major_opcode.wrapping_sub(1);
                    let expected = make_batch(base).1;
                    assert_eq!(snap, expected, "observed partial or mixed batch snapshot");
                }
                spins = spins.saturating_add(1);
            }
        }));
    }

    barrier.wait();
    for round in 1..=2000u32 {
        let (batch, _) = make_batch(round as u8);
        cache.insert_batch(&batch);
    }
    done.store(true, Ordering::Release);

    for reader in readers {
        reader.join().expect("reader thread panicked");
    }
    assert_eq!(cache.snapshot(), make_batch(2000u32 as u8).1);
}
