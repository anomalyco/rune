use super::{rgba_to_top_down_bgrx_on_white, rgba_to_top_down_bgrx_on_white_into};

#[test]
fn rgba_to_bgrx_bulk_white_and_transparent_parity() {
    let mut cases: Vec<Vec<u8>> = vec![
        vec![],
        vec![1, 2, 3],
        vec![0xFF; 4 * 64],
        vec![0x00; 4 * 64],
        vec![12, 34, 56, 0, 200, 100, 50, 0, 255, 255, 255, 255, 10, 20, 30, 255, 0, 0, 0, 0],
        vec![255, 255, 255, 255, 10, 20, 30, 128, 77, 66, 55],
    ];

    let mut sweep = Vec::with_capacity(256 * 6 * 4);
    for a in 0u8..=255 {
        for &(r, g, b) in &[
            (0, 0, 0),
            (1, 2, 3),
            (127, 128, 129),
            (254, 10, 200),
            (255, 255, 255),
            (a, 255 - a, a.wrapping_mul(37)),
        ] {
            sweep.extend_from_slice(&[r, g, b, a]);
        }
    }
    cases.push(sweep);

    for rgba in &cases {
        let expected = crate::pixels::to_bgrx_on_white(rgba);
        assert_eq!(rgba_to_top_down_bgrx_on_white(rgba), expected);
    }
}

#[test]
fn rgba_to_bgrx_scratch_reuses_capacity_without_bleed() {
    let mut scratch = Vec::new();

    let small = vec![10, 20, 30, 255, 0, 0, 0, 0];
    rgba_to_top_down_bgrx_on_white_into(&small, &mut scratch);
    assert_eq!(scratch, vec![30, 20, 10, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);

    let large: Vec<u8> = (0u32..(16 * 12))
        .flat_map(|i| {
            let v = i as u8;
            let a = match i % 4 {
                0 => 0,
                1 => 128,
                _ => 255,
            };
            [v, v.wrapping_mul(5), 255 - v, a]
        })
        .collect();
    rgba_to_top_down_bgrx_on_white_into(&large, &mut scratch);
    assert_eq!(scratch, crate::pixels::to_bgrx_on_white(&large));
    let peak_cap = scratch.capacity();
    assert!(peak_cap >= 16 * 12 * 4);

    // Equal-size page does not reallocate.
    let equal = vec![0xFF; 16 * 12 * 4];
    rgba_to_top_down_bgrx_on_white_into(&equal, &mut scratch);
    assert_eq!(scratch.capacity(), peak_cap);
    assert_eq!(scratch, vec![0xFF; 16 * 12 * 4]);

    // Smaller page keeps capacity and leaves no stale trailing bytes.
    let tiny = vec![12, 34, 56, 200];
    rgba_to_top_down_bgrx_on_white_into(&tiny, &mut scratch);
    assert_eq!(scratch.capacity(), peak_cap);
    assert_eq!(scratch, crate::pixels::to_bgrx_on_white(&tiny));

    // Empty page clears length while preserving capacity.
    rgba_to_top_down_bgrx_on_white_into(&[], &mut scratch);
    assert!(scratch.is_empty());
    assert_eq!(scratch.capacity(), peak_cap);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn windows_spool_dir_unique_create_and_stale_sweep() {
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use super::{
        SPOOL_MAX_AGE, ensure_spool_dir, sweep_stale_spool_files, write_unique_spool_file_in,
        write_unique_spool_file_with,
    };

    static NEXT: AtomicU64 = AtomicU64::new(0);
    let base = std::env::temp_dir().join(format!(
        "rune-print-win-spool-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&base).expect("create test base");

    // 1. Dedicated spool directory creation + unique unpredictable spool files.
    let spool_dir = ensure_spool_dir(&base).expect("ensure spool dir");
    assert_eq!(spool_dir, base.join("rune-print"));

    let p1 = write_unique_spool_file_in(&spool_dir, "invoice", "pdf", b"%PDF-1")
        .expect("write first spool file");
    let p2 = write_unique_spool_file_in(&spool_dir, "invoice", "pdf", b"%PDF-2")
        .expect("write second spool file");
    assert_ne!(p1, p2);
    assert_eq!(fs::read(&p1).expect("read p1"), b"%PDF-1");
    assert_eq!(fs::read(&p2).expect("read p2"), b"%PDF-2");

    // 2. Exclusive creation retries past collisions without overwriting existing files.
    let decoy_name = "rune-print-decoy.html";
    let decoy = spool_dir.join(decoy_name);
    fs::write(&decoy, b"keep-me").expect("write decoy");
    let mut attempt = 0u32;
    let p3 = write_unique_spool_file_with(&spool_dir, b"<html>new</html>", || {
        attempt += 1;
        if attempt == 1 {
            Ok(decoy_name.to_owned())
        } else {
            Ok(format!("rune-print-retry-{attempt}.html"))
        }
    })
    .expect("retry past collision");
    assert_eq!(attempt, 2);
    assert_ne!(p3, decoy);
    assert_eq!(fs::read(&decoy).expect("read decoy"), b"keep-me");
    assert_eq!(fs::read(&p3).expect("read p3"), b"<html>new</html>");

    // 3. Sweep removes only aged rune-print-*.pdf / .html files, leaving fresh or unrelated files.
    let unrelated = spool_dir.join("other.pdf");
    let wrong_ext = spool_dir.join("rune-print-keep.txt");
    let nested_dir = spool_dir.join("rune-print-sub.pdf");
    fs::write(&unrelated, b"unrelated").expect("write unrelated");
    fs::write(&wrong_ext, b"notes").expect("write wrong_ext");
    fs::create_dir(&nested_dir).expect("mkdir nested");

    // With `now` in the future by SPOOL_MAX_AGE + 60s, the existing spool files look aged.
    let now_fresh = rune_core::time::system_now();
    assert_eq!(
        sweep_stale_spool_files(&spool_dir, now_fresh, SPOOL_MAX_AGE),
        0,
        "fresh spool files must not be swept immediately"
    );
    assert!(p1.exists() && p2.exists() && p3.exists() && decoy.exists());

    let future = now_fresh + SPOOL_MAX_AGE + Duration::from_secs(60);
    let removed = sweep_stale_spool_files(&spool_dir, future, SPOOL_MAX_AGE);
    assert_eq!(removed, 4, "all four aged rune-print .pdf/.html files must be swept");
    assert!(!p1.exists() && !p2.exists() && !p3.exists() && !decoy.exists());
    assert!(unrelated.exists(), "unrelated file must not be touched");
    assert!(wrong_ext.exists(), "non-pdf/html file must not be touched");
    assert!(nested_dir.exists(), "directories must not be removed");

    // 4. Unsafe occupying file at `<base2>/rune-print` triggers randomized fallback dir.
    let base2 = base.join("occupied");
    fs::create_dir_all(&base2).expect("mkdir occupied base");
    let blocker = base2.join("rune-print");
    fs::write(&blocker, b"not-a-dir").expect("write blocker file");
    let fallback_dir = ensure_spool_dir(&base2).expect("fallback spool dir");
    assert_ne!(fallback_dir, blocker);
    assert!(fallback_dir.is_dir());
    assert_eq!(fs::read(&blocker).expect("blocker untouched"), b"not-a-dir");

    fs::remove_dir_all(&base).ok();
}
