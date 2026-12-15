use std::collections::HashSet;

use super::Affinity;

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
