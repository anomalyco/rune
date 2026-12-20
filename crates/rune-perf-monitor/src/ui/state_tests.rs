use std::cell::Cell;
use std::rc::Rc;

use rune::{Cx, Env, Runtime, TxHandler, el};

use super::{ActionSink, PerfAction};

struct StateA {
    handler: TxHandler,
    hits: Vec<PerfAction>,
}

struct StateB {
    handler: TxHandler,
}

fn click_btn<S: 'static>(rt: &mut Runtime<S>) {
    let (x, y) = rt.find("btn").expect("btn");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

#[test]
fn action_sink_skips_callback_replaced_with_different_state_type() {
    let sink = ActionSink::default();
    sink.set(|a: &mut StateA, act, _| a.hits.push(act));
    let handler = sink.press_handler(PerfAction::CopySummary);

    let mut rt = Runtime::new(
        StateA {
            handler,
            hits: Vec::new(),
        },
        |s: &StateA, _: &mut Cx<StateA>| el().key("btn").size(40.0, 40.0).on_press(s.handler.clone()),
        (120.0, 80.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);

    click_btn(&mut rt);
    assert_eq!(rt.state.hits, vec![PerfAction::CopySummary]);

    let second_a = Rc::new(Cell::new(0usize));
    let second_a_cb = Rc::clone(&second_a);
    sink.set(move |_: &mut StateA, act, _| {
        assert_eq!(act, PerfAction::CopySummary);
        second_a_cb.set(second_a_cb.get() + 1);
    });
    click_btn(&mut rt);
    assert_eq!(second_a.get(), 1);
    assert_eq!(rt.state.hits.len(), 1);

    let b_hits = Rc::new(Cell::new(0usize));
    let b_hits_cb = Rc::clone(&b_hits);
    sink.set(move |_: &mut StateB, _, _| {
        b_hits_cb.set(b_hits_cb.get() + 1);
    });
    click_btn(&mut rt);
    assert_eq!(b_hits.get(), 0);
    assert_eq!(second_a.get(), 1);

    sink.clear();
    click_btn(&mut rt);
    assert_eq!(b_hits.get(), 0);
    assert_eq!(second_a.get(), 1);

    let third_a = Rc::new(Cell::new(0usize));
    let third_a_cb = Rc::clone(&third_a);
    sink.set(move |_: &mut StateA, _, _| {
        third_a_cb.set(third_a_cb.get() + 1);
    });
    click_btn(&mut rt);
    assert_eq!(third_a.get(), 1);
}

#[test]
#[should_panic(expected = "different state type")]
fn action_sink_panics_when_active_state_lacks_registered_type() {
    let sink = ActionSink::default();
    sink.set(|_: &mut StateA, _, _| {});
    let handler = sink.press_handler(PerfAction::Close);
    sink.set(|_: &mut StateB, _, _| {});

    let mut rt = Runtime::new(
        StateB { handler },
        |s: &StateB, _: &mut Cx<StateB>| el().key("btn").size(40.0, 40.0).on_press(s.handler.clone()),
        (120.0, 80.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    click_btn(&mut rt);
}

#[test]
fn action_sink_drops_old_callback_outside_slot_borrow() {
    struct DropGuard {
        sink: ActionSink,
        dropped: Rc<Cell<bool>>,
    }

    impl Drop for DropGuard {
        fn drop(&mut self) {
            assert!(
                self.sink.slot.try_borrow_mut().is_ok(),
                "callback dropped while ActionSink slot borrow was still held",
            );
            self.dropped.set(true);
        }
    }

    let sink = ActionSink::default();
    let dropped_first = Rc::new(Cell::new(false));
    let guard_first = DropGuard {
        sink: sink.clone(),
        dropped: Rc::clone(&dropped_first),
    };
    sink.set(move |_: &mut StateA, _, _| {
        let _ = &guard_first;
    });

    let dropped_second = Rc::new(Cell::new(false));
    let guard_second = DropGuard {
        sink: sink.clone(),
        dropped: Rc::clone(&dropped_second),
    };
    sink.set(move |_: &mut StateA, _, _| {
        let _ = &guard_second;
    });
    assert!(dropped_first.get());

    sink.clear();
    assert!(dropped_second.get());
}
