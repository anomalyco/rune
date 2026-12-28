use super::*;
use crate::curve::Curve;
use crate::props::{Prop, PropClass, prop};
use crate::value::Vec2;

const OFFSET_BUCKET_ALIAS: Prop<f32> = Prop::custom(prop::OFFSET.id.0 + 128, PropClass::Spatial);

#[test]
fn has_active_or_touched_prop_tracks_only_matching_prop() {
    let mut store = AnimationStore::new();
    let (n1, n2, n3) = (NodeId(1), NodeId(2), NodeId(3));
    assert!(!store.has_active_or_touched_prop(prop::OFFSET.id));

    // Pending direct `set` before `tick`, then drained into `touched` on `tick`, then idle.
    store.set(n1, prop::OFFSET, Vec2::new(4.0, 0.0));
    assert!(store.has_active_or_touched_prop(prop::OFFSET.id));
    store.tick();
    assert!(store.has_active_or_touched_prop(prop::OFFSET.id));
    store.set_time(0.016);
    store.tick();
    assert!(store.has_prop_bucket(prop::OFFSET.id));
    assert!(!store.has_active_or_touched_prop(prop::OFFSET.id));

    // Unrelated active/set property and a 128-bit bucket alias do not trigger `OFFSET`.
    store.set(n2, prop::OPACITY, 1.0);
    store.animate(n2, prop::OPACITY, 0.2, Curve::linear(1.0));
    store.set(n2, OFFSET_BUCKET_ALIAS, 0.0);
    store.animate(n2, OFFSET_BUCKET_ALIAS, 5.0, Curve::linear(1.0));
    assert!(!store.has_active_or_touched_prop(prop::OFFSET.id));
    assert!(store.has_active_or_touched_prop(prop::OPACITY.id));
    store.set_time(0.1);
    store.tick();
    assert!(!store.has_active_or_touched_prop(prop::OFFSET.id));
    assert!(store.has_active_or_touched_prop(prop::OPACITY.id));

    // A pending `set` removed before `tick` is ignored even while `n1` keeps the bucket alive.
    store.set(n3, prop::OFFSET, Vec2::new(2.0, 0.0));
    assert!(store.has_active_or_touched_prop(prop::OFFSET.id));
    store.remove(n3, prop::OFFSET);
    assert!(!store.has_active_or_touched_prop(prop::OFFSET.id));

    // Active `OFFSET` animation stays true through its settle tick, then clears on the next tick.
    store.animate(n1, prop::OFFSET, Vec2::new(12.0, 0.0), Curve::linear(0.2));
    assert!(store.has_active_or_touched_prop(prop::OFFSET.id));
    store.set_time(0.2);
    store.tick();
    assert!(store.has_active_or_touched_prop(prop::OFFSET.id));
    store.set_time(0.5);
    store.tick();
    assert!(!store.is_animating(n1, prop::OFFSET));
    assert!(store.has_active_or_touched_prop(prop::OFFSET.id));
    store.set_time(0.516);
    store.tick();
    assert!(!store.has_active_or_touched_prop(prop::OFFSET.id));
    assert!(store.has_active_or_touched_prop(prop::OPACITY.id));
}
