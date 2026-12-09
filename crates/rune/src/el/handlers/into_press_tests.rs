//! Unit tests for [`IntoPressHandler`] identity preservation, accepted handler forms, replacement
//! semantics, role handling, and `El::chain_on_press` composition.

use std::cell::RefCell;
use std::mem::size_of;
use std::rc::Rc;

use crate::states::States;
use crate::{El, IntoPressHandler, Tx, TxHandler, el};

#[derive(Default)]
struct Counter {
    log: Vec<&'static str>,
}

#[derive(Default)]
struct Secondary {
    hits: usize,
}

fn free_state_only(s: &mut Counter) {
    s.log.push("fn-state");
}

fn free_state_tx(s: &mut Counter, tx: &mut Tx) {
    s.log.push("fn-state-tx");
    tx.live_only();
}

#[test]
fn prebuilt_tx_handler_preserves_rc_identity_with_zero_extra_allocation() {
    let h = TxHandler::any(|tx| tx.live_only());
    assert_eq!(Rc::strong_count(&h.0), 1);

    let converted = h.clone().into_tx_handler();
    assert!(h.ptr_eq(&converted));
    assert_eq!(Rc::strong_count(&h.0), 2);
    drop(converted);

    let node = el()
        .on_press(h.clone())
        .on_double_press(h.clone())
        .on_middle_press(h.clone());
    assert_eq!(Rc::strong_count(&h.0), 4);
    let slots = node.handlers.get().expect("handlers allocated");
    assert!(Rc::ptr_eq(slots.on_press.as_ref().unwrap(), &h.0));
    assert!(Rc::ptr_eq(slots.on_double_press.as_ref().unwrap(), &h.0));
    assert!(Rc::ptr_eq(slots.on_middle_press.as_ref().unwrap(), &h.0));

    let mut in_place = el();
    in_place.set_on_press(h.clone());
    assert!(Rc::ptr_eq(
        in_place.handlers.get().unwrap().on_press.as_ref().unwrap(),
        &h.0,
    ));

    let chained_empty = el().chain_on_press(h.clone());
    assert!(Rc::ptr_eq(
        chained_empty
            .handlers
            .get()
            .unwrap()
            .on_press
            .as_ref()
            .unwrap(),
        &h.0,
    ));

    let bg = el().on_background_press(h.clone());
    assert!(Rc::ptr_eq(
        bg.handlers.get().unwrap().on_press.as_ref().unwrap(),
        &h.0,
    ));
    assert_eq!(bg.role_name(), "group");
    assert!(!bg.cold.focus.enabled);
    assert_eq!(size_of::<El>(), 192);
}

#[test]
fn accepts_closures_fn_items_fn_pointers_boxed_fns_and_erased_handles() {
    let fp1: fn(&mut Counter) = free_state_only;
    let fp2: fn(&mut Counter, &mut Tx) = free_state_tx;
    let boxed1: Box<dyn Fn(&mut Counter)> = Box::new(|s: &mut Counter| s.log.push("box-state"));
    let boxed2: Box<dyn Fn(&mut Counter, &mut Tx)> = Box::new(|s: &mut Counter, tx: &mut Tx| {
        s.log.push("box-state-tx");
        tx.local_only();
    });
    let any_hits = Rc::new(RefCell::new(0usize));
    let any_hits_cb = Rc::clone(&any_hits);

    let nodes = [
        el().on_press(|s: &mut Counter| s.log.push("closure-state")),
        el().on_press(|s: &mut Counter, tx: &mut Tx| {
            s.log.push("closure-state-tx");
            tx.live_only();
        }),
        el().on_press(free_state_only),
        el().on_press(free_state_tx),
        el().on_press(fp1),
        el().on_press(fp2),
        el().on_press(boxed1),
        el().on_press(boxed2),
        el().on_press(TxHandler::any(move |tx| {
            *any_hits_cb.borrow_mut() += 1;
            tx.live_only();
        })),
        el().on_press(TxHandler::from_erased(|sa, _| {
            sa.downcast::<Counter>().log.push("from-erased");
        })),
        el().on_press(TxHandler::try_new(|s: &mut Secondary, _| {
            s.hits += 99;
        })),
    ];

    let mut state = Counter::default();
    for node in &nodes {
        assert_eq!(node.role_name(), "button");
        let mut tx = Tx::default();
        (node.handlers.get().unwrap().on_press.as_ref().unwrap())(States::one(&mut state), &mut tx);
    }

    assert_eq!(
        state.log,
        [
            "closure-state",
            "closure-state-tx",
            "fn-state",
            "fn-state-tx",
            "fn-state",
            "fn-state-tx",
            "box-state",
            "box-state-tx",
            "from-erased",
        ]
    );
    assert_eq!(*any_hits.borrow(), 1);
}

#[test]
fn replacement_drops_previous_handler_and_preserves_explicit_role() {
    let first = TxHandler::new(|s: &mut Counter, _| s.log.push("first"));
    let second = TxHandler::new(|s: &mut Counter, _| s.log.push("second"));

    let mut node = el().role("menuitem").on_press(first.clone());
    assert_eq!(Rc::strong_count(&first.0), 2);
    assert_eq!(node.role_name(), "menuitem");

    node.set_on_press(second.clone());
    assert_eq!(Rc::strong_count(&first.0), 1);
    assert_eq!(Rc::strong_count(&second.0), 2);
    assert!(Rc::ptr_eq(
        node.handlers.get().unwrap().on_press.as_ref().unwrap(),
        &second.0,
    ));
    assert_eq!(node.role_name(), "menuitem");

    let node = node.on_press(|s: &mut Counter| s.log.push("third"));
    assert_eq!(Rc::strong_count(&second.0), 1);

    let mut state = Counter::default();
    let mut tx = Tx::default();
    (node.handlers.get().unwrap().on_press.as_ref().unwrap())(States::one(&mut state), &mut tx);
    assert_eq!(state.log, ["third"]);
}

#[test]
fn chain_on_press_preserves_order_stacked_states_flags_and_roles() {
    let bg_chained = el()
        .on_background_press(|s: &mut Counter| s.log.push("bg"))
        .chain_on_press(|s: &mut Counter, tx: &mut Tx| {
            s.log.push("after-bg");
            tx.live_only();
        });
    assert_eq!(bg_chained.role_name(), "group");

    let node = el()
        .on_press(|s: &mut Counter, tx: &mut Tx| {
            s.log.push("first");
            tx.live_only();
        })
        .chain_on_press(TxHandler::new(|s: &mut Secondary, tx| {
            s.hits += 1;
            tx.local_only();
        }))
        .chain_on_press(|s: &mut Counter| s.log.push("third"));
    assert_eq!(node.role_name(), "button");

    let mut primary = Counter::default();
    let mut secondary = Secondary::default();
    let mut tx = Tx::default();
    (node.handlers.get().unwrap().on_press.as_ref().unwrap())(
        States::two(&mut primary, &mut secondary),
        &mut tx,
    );
    assert_eq!(primary.log, ["first", "third"]);
    assert_eq!(secondary.hits, 1);
    // Third layer did not opt into `live_only` or `local_only`, so neither survives the meet.
    assert!(!tx.live_only);
    assert!(!tx.local_only);

    // Empty-slot typed `chain_on_press` promotes role; two `live_only` typed layers preserve it.
    let empty_state = el().chain_on_press(|s: &mut Counter| s.log.push("empty-state"));
    assert_eq!(empty_state.role_name(), "button");
    let both_live = el()
        .chain_on_press(|s: &mut Counter, tx: &mut Tx| {
            s.log.push("live-1");
            tx.live_only();
        })
        .chain_on_press(|s: &mut Counter, tx: &mut Tx| {
            s.log.push("live-2");
            tx.live_only();
        });
    assert_eq!(both_live.role_name(), "button");
    let mut state = Counter::default();
    let mut tx = Tx::default();
    (empty_state
        .handlers
        .get()
        .unwrap()
        .on_press
        .as_ref()
        .unwrap())(States::one(&mut state), &mut tx);
    (both_live.handlers.get().unwrap().on_press.as_ref().unwrap())(
        States::one(&mut state),
        &mut tx,
    );
    assert_eq!(state.log, ["empty-state", "live-1", "live-2"]);
    assert!(tx.live_only);
}
