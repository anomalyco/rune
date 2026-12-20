//! Unit tests for [`IntoPressHandler`] identity preservation, accepted handler forms, replacement
//! semantics, role handling, and `El::chain_on_press` composition.

use std::cell::RefCell;
use std::mem::size_of;
use std::rc::Rc;

use crate::states::States;
use crate::{
    El, IntoPressHandler, Key, KeyEvent, KeyHandler, MagicTapHandler, Mods, Tx, TxHandler, el,
};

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
    // Non-capturing `TxHandler::any` closures share a cached TLS `Rc` (drained on idle `rest()`),
    // so measure clones relative to the handle's initial strong count.
    let base = Rc::strong_count(&h.0);

    let converted = h.clone().into_tx_handler();
    assert!(h.ptr_eq(&converted));
    assert_eq!(Rc::strong_count(&h.0), base + 1);
    drop(converted);

    let node = el()
        .on_press(h.clone())
        .on_double_press(h.clone())
        .on_middle_press(h.clone());
    assert_eq!(Rc::strong_count(&h.0), base + 3);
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
    assert_eq!(size_of::<El>(), 160);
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

    // Non-capturing `TxHandler::new` closures share a cached TLS `Rc` (drained on idle `rest()`),
    // so measure replacement drops relative to each handle's initial strong count.
    let first_base = Rc::strong_count(&first.0);
    let second_base = Rc::strong_count(&second.0);

    let mut node = el().role("menuitem").on_press(first.clone());
    assert_eq!(Rc::strong_count(&first.0), first_base + 1);
    assert_eq!(node.role_name(), "menuitem");

    node.set_on_press(second.clone());
    assert_eq!(Rc::strong_count(&first.0), first_base);
    assert_eq!(Rc::strong_count(&second.0), second_base + 1);
    assert!(Rc::ptr_eq(
        node.handlers.get().unwrap().on_press.as_ref().unwrap(),
        &second.0,
    ));
    assert_eq!(node.role_name(), "menuitem");

    let node = node.on_press(|s: &mut Counter| s.log.push("third"));
    assert_eq!(Rc::strong_count(&second.0), second_base);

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

#[test]
fn chain_on_background_press_preserves_role_focusability_and_order() {
    let h = TxHandler::new(|s: &mut Counter, _| s.log.push("bg"));
    let bare = el().chain_on_background_press(h.clone());
    assert_eq!(bare.role_name(), "group");
    assert!(
        bare.cold.get().is_none(),
        "must not allocate ElCold when focusable is unset"
    );
    assert!(!bare.cold.focus.enabled && !bare.cold.focus.opt_out);
    assert!(Rc::ptr_eq(
        bare.handlers.get().unwrap().on_press.as_ref().unwrap(),
        &h.0
    ));

    let focusable = el().focusable(true).chain_on_background_press(h.clone());
    assert_eq!(focusable.role_name(), "group");
    assert!(focusable.cold.focus.enabled && !focusable.cold.focus.opt_out);

    let opted_out = el()
        .on_background_press(h)
        .chain_on_background_press(TxHandler::new(|s: &mut Secondary, tx| {
            s.hits += 1;
            tx.live_only();
        }));
    assert_eq!(opted_out.role_name(), "group");
    assert!(!opted_out.cold.focus.enabled && opted_out.cold.focus.opt_out);

    let mut primary = Counter::default();
    let mut secondary = Secondary::default();
    let mut tx = Tx::default();
    (opted_out.handlers.get().unwrap().on_press.as_ref().unwrap())(
        States::two(&mut primary, &mut secondary),
        &mut tx,
    );
    assert_eq!(primary.log, ["bg"]);
    assert_eq!(secondary.hits, 1);
    assert!(!tx.live_only);
}

#[test]
fn magic_tap_focus_lost_and_menu_bar_key_handlers_chain_in_order() {
    assert_eq!(size_of::<MagicTapHandler>(), size_of::<Rc<dyn Fn()>>());
    let empty_mt = MagicTapHandler::any(|_| false);
    assert!(format!("{empty_mt:?}").contains("MagicTapHandler"));

    // Empty slot moves MagicTapHandler's Rc directly without altering role or allocating ElCold.
    let single_mt = el().chain_on_magic_tap_handler(empty_mt.clone());
    assert_eq!(single_mt.role_name(), "group");
    assert!(single_mt.cold.get().is_none());
    assert!(Rc::ptr_eq(
        single_mt
            .handlers
            .get()
            .unwrap()
            .rare
            .get()
            .unwrap()
            .on_magic_tap
            .as_ref()
            .unwrap(),
        &empty_mt.0,
    ));

    // Short-circuits when prev returns true.
    let consumed = el()
        .on_magic_tap_handler(MagicTapHandler::new(|s: &mut Counter, tx| {
            s.log.push("mt-1");
            tx.live_only();
            true
        }))
        .chain_on_magic_tap_handler(MagicTapHandler::new(|s: &mut Counter, _| {
            s.log.push("mt-2");
            true
        }));
    let mut st = Counter::default();
    let mut tx = Tx::default();
    let mt_fn = consumed
        .handlers
        .get()
        .unwrap()
        .rare
        .get()
        .unwrap()
        .on_magic_tap
        .clone()
        .unwrap();
    assert!(mt_fn(States::one(&mut st), &mut tx));
    assert_eq!(st.log, ["mt-1"]);
    assert!(tx.live_only);

    // Declined prev retracts live_only; accepted next sets it; declined next retracts it too.
    let declined_then_ok = el()
        .on_magic_tap_handler(MagicTapHandler::from_erased(|s, tx| {
            s.downcast::<Counter>().log.push("d1");
            tx.live_only();
            false
        }))
        .chain_on_magic_tap_handler(MagicTapHandler::new(|s: &mut Counter, _| {
            s.log.push("ok2");
            true
        }));
    st.log.clear();
    let mut tx = Tx::default();
    assert!((declined_then_ok
        .handlers
        .get()
        .unwrap()
        .rare
        .get()
        .unwrap()
        .on_magic_tap
        .as_ref()
        .unwrap())(States::one(&mut st), &mut tx,));
    assert_eq!(st.log, ["d1", "ok2"]);
    assert!(!tx.live_only);

    let both_declined = el()
        .on_magic_tap_handler(MagicTapHandler::any(|tx| {
            tx.live_only();
            false
        }))
        .chain_on_magic_tap_handler(MagicTapHandler::any(|tx| {
            tx.local_only();
            false
        }));
    let mut tx = Tx::default();
    assert!(!(both_declined
        .handlers
        .get()
        .unwrap()
        .rare
        .get()
        .unwrap()
        .on_magic_tap
        .as_ref()
        .unwrap())(States::one(&mut st), &mut tx,));
    assert!(!tx.live_only && !tx.local_only);

    // chain_on_focus_lost_handler: zero-alloc move when empty, then prev -> next with flag meet.
    let fl_h = TxHandler::new(|s: &mut Counter, tx| {
        s.log.push("fl-1");
        tx.live_only();
    });
    let fl_single = el().chain_on_focus_lost_handler(fl_h.clone());
    assert_eq!(fl_single.role_name(), "group");
    assert!(Rc::ptr_eq(
        fl_single
            .cold
            .get()
            .unwrap()
            .focus
            .focus_lost
            .as_ref()
            .unwrap(),
        &fl_h.0
    ));
    let fl_pair = fl_single.chain_on_focus_lost_handler(TxHandler::new(|s: &mut Secondary, tx| {
        s.hits += 1;
        tx.live_only();
    }));
    st.log.clear();
    let mut sec = Secondary::default();
    let mut tx = Tx::default();
    (fl_pair
        .cold
        .get()
        .unwrap()
        .focus
        .focus_lost
        .as_ref()
        .unwrap())(States::two(&mut st, &mut sec), &mut tx);
    assert_eq!(st.log, ["fl-1"]);
    assert_eq!(sec.hits, 1);
    assert!(tx.live_only);

    // chain_on_menu_bar_key_handler: zero-alloc move when empty, short-circuit & flag retraction.
    let mb_h = KeyHandler::new(|s: &mut Counter, _, tx| {
        s.log.push("mb-1");
        tx.live_only();
        false
    });
    let mb_single = el().chain_on_menu_bar_key_handler(mb_h.clone());
    assert_eq!(mb_single.role_name(), "group");
    assert!(mb_single.cold.get().is_none());
    assert!(Rc::ptr_eq(
        mb_single
            .handlers
            .get()
            .unwrap()
            .rare
            .get()
            .unwrap()
            .menu_bar_key
            .as_ref()
            .unwrap(),
        &mb_h.0,
    ));
    let mb_pair = mb_single
        .chain_on_menu_bar_key_handler(KeyHandler::new(|s: &mut Counter, _, _| {
            s.log.push("mb-2");
            true
        }))
        .chain_on_menu_bar_key_handler(KeyHandler::new(|s: &mut Counter, _, _| {
            s.log.push("mb-3");
            true
        }));
    st.log.clear();
    let mut tx = Tx::default();
    let ev = KeyEvent {
        key: Key::Function(10),
        mods: Mods::default(),
    };
    assert!((mb_pair
        .handlers
        .get()
        .unwrap()
        .rare
        .get()
        .unwrap()
        .menu_bar_key
        .as_ref()
        .unwrap())(States::one(&mut st), &ev, &mut tx,));
    assert_eq!(st.log, ["mb-1", "mb-2"]);
    assert!(!tx.live_only);
}
