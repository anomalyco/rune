use std::collections::HashSet;

use super::{Affinity, encode_wide_nul, encode_wide_nul_into};

#[test]
fn affinity_default_layout_and_invert() {
    assert_eq!(Affinity::default(), Affinity::Downstream);
    assert_eq!(std::mem::size_of::<Affinity>(), 1);
    assert_eq!(Affinity::Downstream as u8, 0);
    assert_eq!(Affinity::Upstream as u8, 1);

    assert_eq!(Affinity::Downstream.invert(), Affinity::Upstream);
    assert_eq!(Affinity::Upstream.invert(), Affinity::Downstream);

    let mut set = HashSet::new();
    assert!(set.insert(Affinity::Downstream));
    assert!(set.insert(Affinity::Upstream));
    assert!(!set.insert(Affinity::Downstream));
    assert_eq!(set.len(), 2);
}

#[test]
fn encode_wide_nul_matches_utf16_with_terminator() {
    let empty = encode_wide_nul("");
    assert_eq!(empty, [0]);

    let sample = "rune-task: café 🚀";
    let wide = encode_wide_nul(sample);
    assert_eq!(wide.last().copied(), Some(0));
    assert_eq!(String::from_utf16(&wide[..wide.len() - 1]).unwrap(), sample);

    let mut reused = Vec::new();
    encode_wide_nul_into(&mut reused, &["rune-task: ", "idle"]);
    assert_eq!(reused.last().copied(), Some(0));
    assert_eq!(
        String::from_utf16(&reused[..reused.len() - 1]).unwrap(),
        "rune-task: idle"
    );
    let cap_after_first = reused.capacity();
    encode_wide_nul_into(&mut reused, &["ok"]);
    assert_eq!(reused, [b'o' as u16, b'k' as u16, 0]);
    assert_eq!(reused.capacity(), cap_after_first, "buffer capacity reused");
}
