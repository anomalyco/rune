use super::*;
use super::derived_tests::scope;
use crate::{Tracked, col, el, region};

fn source(mut el: El) -> Rc<crate::el::virtual_rows::RowSource> {
    el.expand_memo();
    el.cold.virtual_rows.as_ref().unwrap().clone()
}

#[test]
fn virtual_list_live_row_reads_are_bounded_and_drop_culled_layout_reads() {
    let inputs: Vec<_> = (0..2_000).map(|_| Tracked::new(1u32)).collect();
    let guard = scope(MemoCache::default());
    let rows = source(region("bounded", || col().virtual_rows(inputs.len(), 20.0,
        |_: &Vec<Tracked<u32>>, i| i.to_string().into(),
        |s: &Vec<Tracked<u32>>, i| {
            let _ = *s[i];
            super::layout(&format!("row-{i}"));
            el()
        })));
    let state = crate::states::StatesRef::one(&inputs);
    // Traverse upward as a bottom-pinned list does; only the live window remains.
    for end in (20..inputs.len()).rev() {
        let start = end - 20;
        rows.retain_rows(|i| (start..end).contains(&i));
        rows.build_row(state, start);
        assert!(rows.deps.as_ref().unwrap().len() <= 20);
    }
    let cache = guard.finish().0;
    Tracked::touch(&inputs[1_999]);
    assert!(cache.entries["bounded"].reads.hold(), "culled state cannot invalidate the region");
    let reads = &cache.entries["bounded"].reads;
    let mut replayed = Replayed::default();
    reads.replay_cx(&mut replayed);
    assert!(replayed.layout.iter().all(|r| r.key != "row-1998"), "culled Cx reads must disappear too");
    assert!(replayed.layout.len() <= 20);
    Tracked::touch(&inputs[0]);
    assert!(!reads.hold());
}

#[test]
fn virtual_list_plain_memo_and_cached_pause_raw_reads_but_keep_nested_regions_and_cx() {
    for cached in [false, true] {
        let raw = Tracked::new(1u32);
        let nested = Tracked::new(2u32);
        let guard = scope(MemoCache::default());
        let build = || col().virtual_rows(1, 20.0,
            |_: &(Tracked<u32>, Tracked<u32>), _| "row".into(),
            |s: &(Tracked<u32>, Tracked<u32>), _| {
                let _ = *s.0;
                super::layout("anchor");
                region("nested-row", || el().w(*s.1 as f32))
            });
        let rows = source(if cached { super::cached((1, 2), build) } else { memo("plain", 0, build) });
        let state = (raw, nested);
        rows.record(|| rows.build_row(crate::states::StatesRef::one(&state), 0));
        let cache = guard.finish().0;
        let entry = cache.entries.values().find(|e| e.virtual_row == 0 && !e.reads.deferred.is_empty()).unwrap();
        Tracked::touch(&state.0);
        assert!(entry.reads.hold(), "manual-version caches must ignore raw Tracked reads");
        let mut replayed = Replayed::default();
        entry.reads.replay_cx(&mut replayed);
        assert!(replayed.layout.iter().any(|r| r.key == "anchor"));
        Tracked::touch(&state.1);
        assert!(!entry.reads.hold(), "nested region reads remain reactive");
    }
}

#[cfg(debug_assertions)]
#[test]
fn region_verification_cannot_pollute_parent_paths_reads_or_late_handles() {
    let raw = Tracked::new(1u32);
    let mut cache = MemoCache::default();
    for version in 0..4 {
        let guard = scope(cache);
        region_with("outer", version, || {
            col().child(region("inner", || {
                let _ = *raw;
                super::layout("anchor");
                col().children([
                    memo("leaf", 0, el),
                    super::cached((11, 12), el),
                    col().virtual_rows(1, 20.0, |_: &(), _| "row".into(), |_: &(), _| el()),
                ])
            }))
        });
        cache = guard.finish().0;
        assert_eq!(cache.entries.len(), 4, "verification must not add sibling entries");
        assert!(cache.entries.contains_key("outer/inner/leaf"));
        assert!(!cache.entries.contains_key("outer/leaf"));
        assert_eq!(cache.entries["outer"].reads.deferred.len(), 1, "only the real row source is retained");
        assert_eq!(cache.entries["outer"].reads.cx.len(), 1);
    }
    assert!(!region_warnings().iter().any(|s| s.contains("outer") || s.contains("inner")));
}

#[cfg(debug_assertions)]
#[test]
fn region_verification_panic_restores_cache_and_tracked_recording() {
    let guard = scope(MemoCache::default());
    region("checked", el);
    let cache = guard.finish().0;
    let guard = scope(cache);
    let value = Tracked::new(3);
    let (_, reads) = crate::tracked_reads(|| {
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            region("checked", || panic!("verification failed"))
        })).is_err());
        assert!(!SCOPES.with_borrow(|s| s.last().unwrap().verifying));
        let _ = *value;
        region("after", || el().w(*value as f32));
    });
    Tracked::touch(&value);
    assert!(reads.changed());
    assert!(guard.finish().0.entries.contains_key("after"));
}
