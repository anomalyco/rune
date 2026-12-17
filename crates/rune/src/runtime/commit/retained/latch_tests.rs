#![forbid(unsafe_code)]

//! Unit tests for the monotonic `USED_RETAINED_REGION` latch, lazy `RetainedRegistry` ingress
//! allocation, `Built::retained_siblings` planning, and empty `VirtualSpliceCheckpoint` no-ops.

use crate::el::virtual_list::VirtualList;
use crate::memo::retained::{RetainedNodeFlags, RetainedRegistry};
use crate::memo::{Built, el_has_retained};
use crate::{Cx, El, Env, RetainedRegion, Runtime, col, text};

use super::*;

#[test]
fn registry_ingress_is_allocated_lazily_on_first_mount() {
    struct State {
        region: Option<RetainedRegion>,
    }

    fn view(s: &State, _cx: &mut Cx<State>) -> El {
        let mut root = col().size(200.0, 60.0);
        if let Some(region) = s.region.as_ref() {
            root = root.child(
                region
                    .view("r", |_: &State, _: &mut Cx<State>| text("hi").size(200.0, 24.0))
                    .size(200.0, 24.0),
            );
        }
        root
    }

    let mut reg = RetainedRegistry::default();
    assert!(!reg.has_ingress_for_test());

    let mut rt = Runtime::new(State { region: None }, view, (200.0, 60.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(!rt.core().commit.retained.has_ingress_for_test());

    let stamp = rt.core().retained_env_stamp();
    reg.commit_staged(RetainedNodeFlags::default, rt.core().frame.live.waker(), stamp);
    assert!(!reg.has_ingress_for_test(), "empty staging pass must not allocate ingress queue");

    rt.rest();
    assert!(!rt.core().commit.retained.has_ingress_for_test());

    let region = RetainedRegion::new();
    rt.update(|s, tx| {
        s.region = Some(region);
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.core().commit.retained.has_ingress_for_test());
    assert!(rt.state.region.as_ref().expect("region").is_mounted());
}

#[test]
fn built_retained_siblings_plan_tracks_fixed_retained_child() {
    let plain = col().child(text("a")).child(text("b"));
    assert!(!el_has_retained(&plain));
    let (plain_built, _) = Built::new(plain, 1.0, false, None);
    assert!(!plain_built.has_retained);
    assert!(plain_built.retained_siblings.is_none());

    let region = RetainedRegion::new();
    let with_retained = col()
        .child(text("before"))
        .child(region.view("slot", |_: &(), _: &mut Cx<()>| text("inner")).size(120.0, 24.0))
        .child(text("after"));
    assert!(el_has_retained(&with_retained));
    let (ret_built, _) = Built::new(with_retained, 1.0, false, None);
    assert!(crate::el::used::retained_region_used());
    assert!(retained_region_active());
    assert!(ret_built.has_retained);
    assert!(ret_built.retained_siblings.is_some());
}

#[test]
fn empty_virtual_splice_checkpoint_methods_are_noops() {
    let mut cp = VirtualSpliceCheckpoint::empty();
    let v = VirtualList::default();
    cp.promote_full("/list", &v);
    cp.record_measured_row("/list", &v, 0);
    cp.record_no_anchor("/list", &v, 0, true);

    let mut virtuals = HashMap::default();
    let mut recent = parked_virtuals::RecentVirtuals::default();
    let mut items = virtual_items::VirtualItemsState::default();
    let mut scrolls = HashMap::default();
    let mut touch = None;
    let mut resize = measure::ResizeProportions::default();
    let mut inputs = HashMap::default();
    let mut culled = HashSet::default();
    cp.rollback(
        &mut virtuals,
        &mut recent,
        &mut items,
        &mut scrolls,
        &mut touch,
        &mut resize,
        &mut inputs,
        &mut culled,
    );
    assert!(virtuals.is_empty());
    assert!(scrolls.is_empty());
    assert!(culled.is_empty());

    drop(VirtualSpliceCheckpoint::empty());
}
