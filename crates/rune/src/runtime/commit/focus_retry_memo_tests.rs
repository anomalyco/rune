//! Regression tests verifying focus-triggered commit retries retain cold named and digest memos
//! for virtual-list rows restored before commit while still evicting genuinely removed rows.

use std::borrow::Cow;
use std::cell::Cell;

use super::parked_virtuals::RecentVirtuals;
use crate::el::virtual_list::{RowKey, VirtualList};
use crate::memo::retention::DroppedVirtualRows;
use crate::memo::retention::vrow::MAX_DROPPED_VIRTUAL_TAGS;
use crate::memo::{MemoCache, cached, digest, virtual_row_tag};
use crate::runtime::HashMap;
use crate::{Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, VirtualFill, col, el, memo, row};

const LIST_PATH: &str = "root/vp/rows";
const DT: f64 = 1.0 / 60.0;

struct ListState {
    rows: Vec<usize>,
    show_trigger: bool,
    restore_on_focus: Option<Vec<usize>>,
    panic_on_focus: bool,
    focus_fired: usize,
    k0_named_builds: Cell<usize>,
    k0_digest_builds: Cell<usize>,
}

fn render_list(s: &ListState, _: &mut Cx<ListState>) -> El {
    col()
        .key("root")
        .size(240.0, 168.0)
        .child(col().size(120.0, 24.0).children(s.show_trigger.then(|| {
            el().key("retry-btn")
                .role("button")
                .label("Retry")
                .size(96.0, 24.0)
                .focusable(true)
                .on_focus_change(|s: &mut ListState, focused, _| {
                    if focused {
                        s.focus_fired += 1;
                        if s.panic_on_focus {
                            panic!("intentional commit unwind");
                        }
                        if let Some(restored) = s.restore_on_focus.take() {
                            s.rows = restored;
                        }
                    }
                })
        })))
        .child(
            col()
                .key("vp")
                .size(240.0, 144.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .key("rows")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .virtual_fill(VirtualFill::Eager)
                        .virtual_rows(
                            s.rows.len(),
                            24.0,
                            |s: &ListState, i| Cow::Owned(format!("k{}", s.rows[i])),
                            |s: &ListState, i| {
                                let id = s.rows[i];
                                let named_el = memo(format!("row-named-{id}"), 0u32, || {
                                    if id == 0 {
                                        s.k0_named_builds.set(s.k0_named_builds.get() + 1);
                                    }
                                    el().size(12.0, 24.0)
                                });
                                let digest_el = cached(digest(&id), || {
                                    if id == 0 {
                                        s.k0_digest_builds.set(s.k0_digest_builds.get() + 1);
                                    }
                                    el().key("row-digest").size(12.0, 24.0)
                                });
                                row().w_full().h(24.0).child(named_el).child(digest_el)
                            },
                        ),
                ),
        )
}

fn boot_and_scroll_off(count: usize) -> Runtime<ListState> {
    let mut rt = Runtime::new(
        ListState {
            rows: (0..count).collect(),
            show_trigger: false,
            restore_on_focus: None,
            panic_on_focus: false,
            focus_fired: 0,
            k0_named_builds: Cell::new(0),
            k0_digest_builds: Cell::new(0),
        },
        render_list,
        (240.0, 168.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 576.0));
    rt.frame(DT);
    rt.update(|_, tx| tx.instant());
    rt.frame(DT);
    rt
}

fn cold_ids(rt: &Runtime<ListState>, key: &str) -> (Option<u64>, Option<u64>) {
    let cache = &rt.core().commit.memo;
    let tag = virtual_row_tag(LIST_PATH, key);
    let named = cache.entries.values().find(|e| e.virtual_row == tag).map(|e| {
        assert_ne!(e.cold.cold_since, 0, "{key} named entry must be cold");
        e.built.id
    });
    let dig = cache.digest_entries.values().find(|e| e.virtual_row == tag).map(|e| {
        assert_ne!(e.cold.cold_since, 0, "{key} digest entry must be cold");
        e.built.id
    });
    (named, dig)
}

fn indexed_list(keys: impl IntoIterator<Item = &'static str>) -> VirtualList {
    let mut list = VirtualList::default();
    let owned: Vec<RowKey> = keys.into_iter().map(RowKey::new).collect();
    list.set_keys_deduping_notifying(owned, 1, None, false, |_| {});
    list
}

#[test]
fn bounded_splice_focus_retry_retains_restored_row_and_evicts_deleted_sibling() {
    let mut rt = boot_and_scroll_off(80);
    let orig_k0 = cold_ids(&rt, "k0");
    let orig_k1 = cold_ids(&rt, "k1");
    let orig_k2 = cold_ids(&rt, "k2");
    assert!(orig_k0.0.is_some() && orig_k0.1.is_some());
    assert!(orig_k1.0.is_some() && orig_k1.1.is_some());
    assert!(orig_k2.0.is_some() && orig_k2.1.is_some());

    let gen_before = rt.core().commit_generation();
    let views_before = rt.core().commit.view_commits();
    let restored: Vec<usize> = std::iter::once(0).chain(2..80).collect();

    rt.update(|s, tx| {
        s.rows.drain(..2);
        s.show_trigger = true;
        s.restore_on_focus = Some(restored);
        tx.instant();
        tx.focus("retry-btn", true);
    });
    rt.frame(DT);

    assert_eq!(rt.state.focus_fired, 1);
    assert_eq!(rt.core().commit_generation(), gen_before + 1);
    assert_eq!(rt.core().commit.view_commits(), views_before + 2);
    let list = &rt.core().commit.virtuals[LIST_PATH];
    assert_eq!(list.keys.len(), 79);
    assert_eq!(list.keys[0].as_str(), "k0");
    assert_eq!(list.keys[1].as_str(), "k2");
    assert!(!list.is_mounted(0) && !list.is_mounted(1));

    assert_eq!(cold_ids(&rt, "k0"), orig_k0);
    assert_eq!(cold_ids(&rt, "k2"), orig_k2);
    assert_eq!(cold_ids(&rt, "k1"), (None, None));
    assert_eq!(rt.core().commit.recent_virtuals.estimated_bytes(), 0);

    let named_before = rt.state.k0_named_builds.get();
    let digest_before = rt.state.k0_digest_builds.get();
    rt.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 0.0));
    rt.frame(DT);
    assert!(rt.core().commit.virtuals[LIST_PATH].is_mounted(0));
    assert_eq!(rt.state.k0_named_builds.get(), named_before);
    assert_eq!(rt.state.k0_digest_builds.get(), digest_before);
}

#[test]
fn overflow_focus_retry_retains_restored_offscreen_row_and_evicts_deleted_rows() {
    let total = MAX_DROPPED_VIRTUAL_TAGS + 128;
    let mut rt = boot_and_scroll_off(total);
    assert_eq!(rt.core().commit.virtuals[LIST_PATH].keys.len(), total);
    let orig_k0 = cold_ids(&rt, "k0");
    let orig_k1 = cold_ids(&rt, "k1");
    assert!(orig_k0.0.is_some() && orig_k0.1.is_some());
    assert!(orig_k1.0.is_some() && orig_k1.1.is_some());

    let gen_before = rt.core().commit_generation();
    let views_before = rt.core().commit.view_commits();
    let restored: Vec<usize> = std::iter::once(0).chain(2..60).collect();

    rt.update(|s, tx| {
        s.rows.clear();
        s.show_trigger = true;
        s.restore_on_focus = Some(restored);
        tx.instant();
        tx.focus("retry-btn", true);
    });
    rt.frame(DT);

    assert_eq!(rt.state.focus_fired, 1);
    assert_eq!(rt.core().commit_generation(), gen_before + 1);
    assert_eq!(rt.core().commit.view_commits(), views_before + 2);
    let list = &rt.core().commit.virtuals[LIST_PATH];
    assert_eq!(list.keys.len(), 59);
    assert_eq!(list.keys[0].as_str(), "k0");
    assert_eq!(list.keys[1].as_str(), "k2");
    assert!(!list.is_mounted(0));

    assert_eq!(cold_ids(&rt, "k0"), orig_k0);
    assert_eq!(cold_ids(&rt, "k1"), (None, None));
    assert_eq!(rt.core().commit.recent_virtuals.estimated_bytes(), 0);
}

#[test]
fn staged_drops_handle_unapplied_unmount_parked_applied_rollback_and_empty_overflow() {
    let mut recent = RecentVirtuals::default();
    assert_eq!(recent.estimated_bytes(), 0);
    recent.note_dropped_row("a", "r0");
    assert!(recent.estimated_bytes() > 0);
    recent.park("a".to_owned(), indexed_list(["r1"]));
    let mut memo = MemoCache::default();
    let live: HashMap<String, VirtualList> = HashMap::default();
    recent.flush_dropped_rows(&live, &mut memo);
    assert!(matches!(memo.dropped_virtual_rows, DroppedVirtualRows::Tags(ref s) if s.is_empty()));

    let mut live_a: HashMap<String, VirtualList> = HashMap::default();
    live_a.insert("a".to_owned(), indexed_list(["r1"]));
    recent.note_dropped_row("a", "r0");
    recent.note_dropped_row("a", "r1");
    recent.confirm_applied_drops(&live_a);
    assert!(recent.snapshot_if_any_under(|p| p == "a").is_some());
    recent.park("a".to_owned(), live_a.remove("a").unwrap());
    recent.flush_dropped_rows(&live_a, &mut memo);
    let tag_r0 = virtual_row_tag("a", "r0");
    let tag_r1 = virtual_row_tag("a", "r1");
    assert!(matches!(
        memo.dropped_virtual_rows,
        DroppedVirtualRows::Tags(ref s) if s.contains(&tag_r0) && !s.contains(&tag_r1)
    ));

    recent.clear();
    assert_eq!(recent.estimated_bytes(), 0);
    recent.note_dropped_row("only", "k");
    recent.rollback_dropped_under(|p| p == "only");
    assert_eq!(recent.estimated_bytes(), 0);
    recent.note_dropped_row("a", "x");
    recent.note_dropped_row("b", "y");
    recent.rollback_dropped_under(|p| p == "a");
    let mut live_both: HashMap<String, VirtualList> = HashMap::default();
    live_both.insert("a".to_owned(), indexed_list(["z"]));
    live_both.insert("b".to_owned(), indexed_list(["z"]));
    recent.confirm_applied_drops(&live_both);
    let mut memo2 = MemoCache::default();
    recent.flush_dropped_rows(&live_both, &mut memo2);
    assert!(matches!(
        memo2.dropped_virtual_rows,
        DroppedVirtualRows::Tags(ref s) if !s.contains(&virtual_row_tag("a", "x")) && s.contains(&virtual_row_tag("b", "y"))
    ));

    let mut live_empty: HashMap<String, VirtualList> = HashMap::default();
    live_empty.insert("a".to_owned(), indexed_list([]));
    recent.note_dropped_rows_overflow("a");
    recent.confirm_applied_drops(&live_empty);
    let mut memo3 = MemoCache::default();
    recent.flush_dropped_rows(&live_empty, &mut memo3);
    assert!(matches!(memo3.dropped_virtual_rows, DroppedVirtualRows::All));
    assert_eq!(recent.estimated_bytes(), 0);
}

#[test]
fn confirmed_drops_evict_when_park_rejects_empty_or_non_virtual_reuses_path() {
    let mut rt = boot_and_scroll_off(80);
    assert!(cold_ids(&rt, "k0").0.is_some() && cold_ids(&rt, "k0").1.is_some());
    assert!(cold_ids(&rt, "k1").0.is_some() && cold_ids(&rt, "k1").1.is_some());
    {
        let commit = &mut rt.core_mut().commit;
        let mut live: HashMap<String, VirtualList> = HashMap::default();
        live.insert(LIST_PATH.to_owned(), indexed_list([]));
        commit.recent_virtuals.note_dropped_row(LIST_PATH, "k0");
        commit.recent_virtuals.note_dropped_row(LIST_PATH, "k1");
        commit.recent_virtuals.confirm_applied_drops(&live);
        commit.recent_virtuals.park(LIST_PATH.to_owned(), live.remove(LIST_PATH).unwrap());
        assert!(commit.recent_virtuals.peek(LIST_PATH).is_none());
        let since = commit.memo.pass;
        commit.recent_virtuals.flush_dropped_rows(&live, &mut commit.memo);
        commit.memo.keep_since(since, 10.0);
    }
    assert_eq!(cold_ids(&rt, "k0"), (None, None));
    assert_eq!(cold_ids(&rt, "k1"), (None, None));
    assert_eq!(rt.core().commit.recent_virtuals.estimated_bytes(), 0);

    let mut rt_ov = boot_and_scroll_off(80);
    assert!(cold_ids(&rt_ov, "k0").0.is_some() && cold_ids(&rt_ov, "k0").1.is_some());
    {
        let commit = &mut rt_ov.core_mut().commit;
        let mut live: HashMap<String, VirtualList> = HashMap::default();
        live.insert(LIST_PATH.to_owned(), indexed_list([]));
        commit.recent_virtuals.note_dropped_rows_overflow(LIST_PATH);
        commit.recent_virtuals.confirm_applied_drops(&live);
        commit.recent_virtuals.park(LIST_PATH.to_owned(), live.remove(LIST_PATH).unwrap());
        assert!(commit.recent_virtuals.peek(LIST_PATH).is_none());
        let since = commit.memo.pass;
        commit.recent_virtuals.flush_dropped_rows(&live, &mut commit.memo);
        assert!(matches!(commit.memo.dropped_virtual_rows, DroppedVirtualRows::All));
        commit.memo.keep_since(since, 10.0);
    }
    assert_eq!(cold_ids(&rt_ov, "k0"), (None, None));
    assert_eq!(rt_ov.core().commit.recent_virtuals.estimated_bytes(), 0);

    // Path reused by a non-virtual node drops both live and parked entries; confirmed drops still
    // flush, while a key restored in an intermediate apply is pruned before the unmount.
    let mut recent = RecentVirtuals::default();
    let mut live: HashMap<String, VirtualList> = HashMap::default();
    live.insert("a".to_owned(), indexed_list(["r2"]));
    recent.note_dropped_row("a", "r0");
    recent.note_dropped_row("a", "r1");
    recent.confirm_applied_drops(&live);
    live.insert("a".to_owned(), indexed_list(["r1", "r2"]));
    recent.confirm_applied_drops(&live);
    live.remove("a");
    recent.drop_matching(|p| p == "a");
    let mut memo = MemoCache::default();
    recent.flush_dropped_rows(&live, &mut memo);
    let tag_r0 = virtual_row_tag("a", "r0");
    let tag_r1 = virtual_row_tag("a", "r1");
    assert!(matches!(
        memo.dropped_virtual_rows,
        DroppedVirtualRows::Tags(ref s) if s.contains(&tag_r0) && !s.contains(&tag_r1)
    ));
    assert_eq!(recent.estimated_bytes(), 0);
}

#[test]
fn unconfirmed_later_pass_drops_do_not_inherit_earlier_confirmation() {
    let mut recent = RecentVirtuals::default();
    let mut live: HashMap<String, VirtualList> = HashMap::default();
    live.insert("a".to_owned(), indexed_list(["r1", "r2"]));
    recent.note_dropped_row("a", "r0");
    recent.confirm_applied_drops(&live);
    assert!(recent.snapshot_if_any_under(|p| p == "a").is_none());

    recent.note_dropped_row("a", "r1");
    assert!(recent.snapshot_if_any_under(|p| p == "a").is_some());
    live.clear();
    recent.confirm_applied_drops(&live);
    let mut memo = MemoCache::default();
    recent.flush_dropped_rows(&live, &mut memo);
    let tag_r0 = virtual_row_tag("a", "r0");
    let tag_r1 = virtual_row_tag("a", "r1");
    assert!(matches!(
        memo.dropped_virtual_rows,
        DroppedVirtualRows::Tags(ref s) if s.contains(&tag_r0) && !s.contains(&tag_r1)
    ));

    let mut ov = RecentVirtuals::default();
    let mut live_ov: HashMap<String, VirtualList> = HashMap::default();
    live_ov.insert("a".to_owned(), indexed_list(["r1"]));
    ov.note_dropped_row("a", "r0");
    ov.confirm_applied_drops(&live_ov);
    ov.note_dropped_rows_overflow("a");
    live_ov.clear();
    ov.confirm_applied_drops(&live_ov);
    let mut memo_ov = MemoCache::default();
    ov.flush_dropped_rows(&live_ov, &mut memo_ov);
    assert!(matches!(
        memo_ov.dropped_virtual_rows,
        DroppedVirtualRows::Tags(ref s) if s.len() == 1 && s.contains(&tag_r0)
    ));

    let mut rb = RecentVirtuals::default();
    let mut live_rb: HashMap<String, VirtualList> = HashMap::default();
    live_rb.insert("a".to_owned(), indexed_list(["r2"]));
    rb.note_dropped_row("a", "r0");
    rb.confirm_applied_drops(&live_rb);
    rb.note_dropped_row("a", "r1");
    rb.rollback_dropped_under(|p| p == "a");
    let mut memo_rb = MemoCache::default();
    rb.flush_dropped_rows(&live_rb, &mut memo_rb);
    assert!(matches!(
        memo_rb.dropped_virtual_rows,
        DroppedVirtualRows::Tags(ref s) if s.contains(&tag_r0) && !s.contains(&tag_r1)
    ));

    // Shared budget across confirmed and pending: unconfirmed overflow on "b" is discarded while
    // confirmed exact tags on "a" remain intact.
    let mut cap = RecentVirtuals::default();
    let mut live_cap: HashMap<String, VirtualList> = HashMap::default();
    live_cap.insert("a".to_owned(), indexed_list([]));
    for i in 0..MAX_DROPPED_VIRTUAL_TAGS {
        cap.note_dropped_row("a", &format!("k{i}"));
    }
    cap.confirm_applied_drops(&live_cap);
    cap.note_dropped_row("b", "extra");
    cap.confirm_applied_drops(&live_cap);
    let mut memo_cap = MemoCache::default();
    cap.flush_dropped_rows(&live_cap, &mut memo_cap);
    assert!(matches!(
        memo_cap.dropped_virtual_rows,
        DroppedVirtualRows::Tags(ref s) if s.len() == MAX_DROPPED_VIRTUAL_TAGS
    ));
}

#[test]
fn commit_clears_staged_drops_on_entry_and_unwind() {
    let mut recent = RecentVirtuals::default();
    recent.park("p".to_owned(), indexed_list(["r0"]));
    let parked_only = recent.estimated_bytes();
    let mut live: HashMap<String, VirtualList> = HashMap::default();
    live.insert("a".to_owned(), indexed_list([]));
    recent.note_dropped_row("a", "r0");
    recent.confirm_applied_drops(&live);
    recent.note_dropped_row("b", "r1");
    assert!(recent.estimated_bytes() > parked_only);
    recent.clear_staged_drops();
    assert_eq!(recent.estimated_bytes(), parked_only);
    assert!(recent.peek("p").is_some());

    let mut rt_entry = boot_and_scroll_off(80);
    let orig_k0 = cold_ids(&rt_entry, "k0");
    {
        let rv = &mut rt_entry.core_mut().commit.recent_virtuals;
        let mut stale_live: HashMap<String, VirtualList> = HashMap::default();
        stale_live.insert(LIST_PATH.to_owned(), indexed_list(["k2"]));
        rv.note_dropped_row(LIST_PATH, "k0");
        rv.confirm_applied_drops(&stale_live);
        assert!(rv.estimated_bytes() > 0);
    }
    rt_entry.update(|_, tx| tx.instant());
    rt_entry.frame(DT);
    assert_eq!(cold_ids(&rt_entry, "k0"), orig_k0);
    assert_eq!(rt_entry.core().commit.recent_virtuals.estimated_bytes(), 0);

    let mut rt_unwind = boot_and_scroll_off(80);
    rt_unwind.update(|s, tx| {
        s.rows.drain(..2);
        s.show_trigger = true;
        s.panic_on_focus = true;
        tx.instant();
        tx.focus("retry-btn", true);
    });
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        rt_unwind.frame(DT);
    }));
    assert!(res.is_err());
    assert_eq!(rt_unwind.core().commit.recent_virtuals.estimated_bytes(), 0);
}
