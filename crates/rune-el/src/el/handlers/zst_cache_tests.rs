//! Unit tests for the bounded thread-local ZST handler cache (`zst_cache`).

use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;

use rune_core::rest_hooks::run_thread_rest_hooks;

use super::zst_cache::{
    MAX_CACHE_LEN, MRU_LEN, PressStateOnly, PressTryTx, PressTx, cached_press, clear_caches,
    layout_tx_cache_stats, press_cache_stats, with_press_cache_borrowed,
};
use crate::el::{LayoutTxFn, PressFn};
use crate::states::{States, downcast};
use crate::{El, Tx, TxHandler, el};

#[derive(Default)]
struct App {
    hits: usize,
}

struct Other;

thread_local! {
    static ZST_DROPS: Cell<usize> = const { Cell::new(0) };
}

struct DropZst;

impl Drop for DropZst {
    fn drop(&mut self) {
        ZST_DROPS.with(|c| c.set(c.get() + 1));
    }
}

fn press_of(node: &El) -> &PressFn {
    node.handlers
        .get()
        .expect("handlers allocated")
        .on_press
        .as_ref()
        .expect("on_press set")
}

fn drawn_of(node: &El) -> &LayoutTxFn {
    node.handlers
        .get()
        .expect("handlers allocated")
        .on_drawn_layout
        .as_ref()
        .expect("on_drawn_layout set")
}

fn make_press_state_only() -> El {
    el().on_press(|s: &mut App| s.hits += 1)
}

fn make_press_state_tx() -> El {
    el().on_press(|s: &mut App, _tx: &mut Tx| s.hits += 2)
}

fn make_tx_new() -> TxHandler {
    TxHandler::new(|s: &mut App, _| s.hits += 3)
}

fn make_tx_try_new() -> TxHandler {
    TxHandler::try_new(|s: &mut App, _| s.hits += 5)
}

fn make_drawn_layout_tx() -> El {
    el().on_drawn_layout_tx(|s: &mut App, _, _| s.hits += 7)
}

fn make_capturing_press(delta: usize) -> El {
    el().on_press(move |s: &mut App| s.hits += delta)
}

fn make_capturing_tx(delta: usize) -> TxHandler {
    TxHandler::new(move |s: &mut App, _| s.hits += delta)
}

fn make_capturing_drawn(delta: usize) -> El {
    el().on_drawn_layout_tx(move |s: &mut App, _, _| s.hits += delta)
}

fn make_drop_zst_press() -> El {
    let guard = DropZst;
    el().on_press(move |s: &mut App| {
        let _ = &guard;
        s.hits += 11;
    })
}

fn fn_ptr_a(s: &mut App) {
    s.hits += 13;
}

fn fn_ptr_b(s: &mut App) {
    s.hits += 17;
}

fn shared_tx_item(s: &mut App, _tx: &mut Tx) {
    s.hits += 19;
}

fn shared_state_only_item(s: &mut App) {
    s.hits += 23;
}

#[test]
fn non_capturing_handlers_share_rc_identity_and_capturing_do_not() {
    clear_caches();

    let p1 = make_press_state_only();
    let p2 = make_press_state_only();
    assert!(Rc::ptr_eq(press_of(&p1), press_of(&p2)));

    let pt1 = make_press_state_tx();
    let pt2 = make_press_state_tx();
    assert!(Rc::ptr_eq(press_of(&pt1), press_of(&pt2)));
    assert!(!Rc::ptr_eq(press_of(&p1), press_of(&pt1)));

    let t1 = make_tx_new();
    let t2 = make_tx_new();
    assert!(t1.ptr_eq(&t2));

    let tt1 = make_tx_try_new();
    let tt2 = make_tx_try_new();
    assert!(tt1.ptr_eq(&tt2));

    // Within MRU_LEN entries the overflow map remains completely unallocated.
    assert_eq!(press_cache_stats(), (MRU_LEN, 0));

    let d1 = make_drawn_layout_tx();
    let d2 = make_drawn_layout_tx();
    assert!(Rc::ptr_eq(drawn_of(&d1), drawn_of(&d2)));
    assert_eq!(layout_tx_cache_stats(), (1, 0));

    // Function items are zero-sized with distinct types and cache cleanly.
    let fi1 = el().on_press(shared_state_only_item);
    let fi2 = el().on_press(shared_state_only_item);
    assert!(Rc::ptr_eq(press_of(&fi1), press_of(&fi2)));

    // Capturing closures bypass the cache and receive distinct `Rc`s.
    let cp1 = make_capturing_press(1);
    let cp2 = make_capturing_press(1);
    assert!(!Rc::ptr_eq(press_of(&cp1), press_of(&cp2)));

    let ct1 = make_capturing_tx(1);
    let ct2 = make_capturing_tx(1);
    assert!(!ct1.ptr_eq(&ct2));

    let cd1 = make_capturing_drawn(1);
    let cd2 = make_capturing_drawn(1);
    assert!(!Rc::ptr_eq(drawn_of(&cd1), drawn_of(&cd2)));

    // Function pointers are pointer-sized and must never alias each other.
    let fpa: fn(&mut App) = fn_ptr_a;
    let fpb: fn(&mut App) = fn_ptr_b;
    let fp_el_a = el().on_press(fpa);
    let fp_el_b = el().on_press(fpb);
    assert!(!Rc::ptr_eq(press_of(&fp_el_a), press_of(&fp_el_b)));

    // Zero-sized closures with `Drop` bypass the cache so their drop runs promptly.
    assert_eq!(std::mem::size_of::<DropZst>(), 0);
    assert!(std::mem::needs_drop::<DropZst>());
    ZST_DROPS.with(|c| c.set(0));
    {
        let dz1 = make_drop_zst_press();
        let dz2 = make_drop_zst_press();
        assert!(!Rc::ptr_eq(press_of(&dz1), press_of(&dz2)));
    }
    assert_eq!(ZST_DROPS.with(Cell::get), 2);

    // Invoking every cached and uncached handler runs the expected logic.
    let mut app = App::default();
    let mut tx = Tx::default();
    (press_of(&p1))(States::one(&mut app), &mut tx);
    (press_of(&pt1))(States::one(&mut app), &mut tx);
    (t1.0)(States::one(&mut app), &mut tx);
    (tt1.0)(States::one(&mut app), &mut tx);
    (drawn_of(&d1))(States::one(&mut app), [0.0; 4], &mut tx);
    (press_of(&fp_el_a))(States::one(&mut app), &mut tx);
    (press_of(&fp_el_b))(States::one(&mut app), &mut tx);
    assert_eq!(app.hits, 1 + 2 + 3 + 5 + 7 + 13 + 17);

    // `rest()` hook drains both caches and drops overflow map capacity to 0.
    drop((p2, pt1, pt2, t1, t2, tt1, tt2, d2, fi1, fi2));
    run_thread_rest_hooks();
    assert_eq!(press_cache_stats(), (0, 0));
    assert_eq!(layout_tx_cache_stats(), (0, 0));

    let p3 = make_press_state_only();
    let p4 = make_press_state_only();
    assert!(!Rc::ptr_eq(press_of(&p1), press_of(&p3)));
    assert!(Rc::ptr_eq(press_of(&p3), press_of(&p4)));

    let d3 = make_drawn_layout_tx();
    assert!(!Rc::ptr_eq(drawn_of(&d1), drawn_of(&d3)));

    clear_caches();
}

#[test]
fn wrapper_markers_prevent_collisions_for_same_state_and_fn() {
    clear_caches();

    let strict = TxHandler::new(shared_tx_item);
    let checked = TxHandler::try_new(shared_tx_item);
    assert!(!strict.ptr_eq(&checked));

    // `on_press` for `Fn(&mut S, &mut Tx)` delegates to `TxHandler::new` and shares its entry.
    let via_el = el().on_press(shared_tx_item);
    assert!(Rc::ptr_eq(press_of(&via_el), &strict.0));

    // Distinct marker tags passed directly to `cached_press` stay disjoint for the same `(S, F)`.
    fn wrap<F: Fn(&mut App, &mut Tx) + 'static>(f: F) -> PressFn {
        Rc::new(move |s, tx| f(downcast::<App>(s), tx))
    }
    let m_state = cached_press::<PressStateOnly, App, _>(shared_tx_item, wrap);
    let m_tx = cached_press::<PressTx, App, _>(shared_tx_item, wrap);
    let m_try = cached_press::<PressTryTx, App, _>(shared_tx_item, wrap);
    assert!(Rc::ptr_eq(&m_tx, &strict.0));
    assert!(Rc::ptr_eq(&m_try, &checked.0));
    assert!(!Rc::ptr_eq(&m_state, &m_tx));
    assert!(!Rc::ptr_eq(&m_state, &m_try));

    // Calling `checked` on an unrelated state skips silently (not `strict`'s panicking downcast).
    let mut other = Other;
    let mut tx = Tx::default();
    (checked.0)(States::one(&mut other), &mut tx);

    let mut app = App::default();
    (strict.0)(States::one(&mut app), &mut tx);
    (checked.0)(States::one(&mut app), &mut tx);
    assert_eq!(app.hits, 38);

    clear_caches();
}

#[test]
fn cache_enforces_cap_and_promotes_overflow_entries() {
    struct A;
    struct B;
    struct C;
    struct D;
    struct Extra;

    fn probe<Tag: 'static>() -> PressFn {
        cached_press::<Tag, App, _>(shared_tx_item, |f| -> PressFn {
            Rc::new(move |s, tx| f(downcast::<App>(s), tx))
        })
    }

    fn visit_4<P: 'static>(out: &mut Vec<PressFn>) {
        out.push(probe::<(P, A)>());
        out.push(probe::<(P, B)>());
        out.push(probe::<(P, C)>());
        out.push(probe::<(P, D)>());
    }

    fn visit_16<P: 'static>(out: &mut Vec<PressFn>) {
        visit_4::<(P, A)>(out);
        visit_4::<(P, B)>(out);
        visit_4::<(P, C)>(out);
        visit_4::<(P, D)>(out);
    }

    fn visit_64<P: 'static>(out: &mut Vec<PressFn>) {
        visit_16::<(P, A)>(out);
        visit_16::<(P, B)>(out);
        visit_16::<(P, C)>(out);
        visit_16::<(P, D)>(out);
    }

    fn visit_256(out: &mut Vec<PressFn>) {
        visit_64::<A>(out);
        visit_64::<B>(out);
        visit_64::<C>(out);
        visit_64::<D>(out);
    }

    clear_caches();
    let mut first = Vec::with_capacity(MAX_CACHE_LEN);
    visit_256(&mut first);
    assert_eq!(first.len(), MAX_CACHE_LEN);
    assert_eq!(press_cache_stats().0, MAX_CACHE_LEN);

    let addrs: HashSet<usize> = first
        .iter()
        .map(|rc| Rc::as_ptr(rc).cast::<()>().addr())
        .collect();
    assert_eq!(addrs.len(), MAX_CACHE_LEN);

    // Once full, additional distinct keys fall back to fresh allocations without evicting.
    let e1 = probe::<Extra>();
    let e2 = probe::<Extra>();
    assert!(!Rc::ptr_eq(&e1, &e2));
    assert_eq!(press_cache_stats().0, MAX_CACHE_LEN);

    // Re-probing all 256 keys (including overflow-to-MRU promotions) still hits every entry.
    let mut second = Vec::with_capacity(MAX_CACHE_LEN);
    visit_256(&mut second);
    for (a, b) in first.iter().zip(&second) {
        assert!(Rc::ptr_eq(a, b));
    }
    assert_eq!(press_cache_stats().0, MAX_CACHE_LEN);

    run_thread_rest_hooks();
    assert_eq!(press_cache_stats(), (0, 0));
}

#[test]
fn reentrant_borrow_falls_back_without_panicking() {
    clear_caches();
    let (a, b) = with_press_cache_borrowed(|| (make_press_state_only(), make_press_state_only()));
    assert!(!Rc::ptr_eq(press_of(&a), press_of(&b)));
    assert_eq!(press_cache_stats(), (0, 0));
    clear_caches();
}
