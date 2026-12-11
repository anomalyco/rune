use std::cell::Cell;
use std::rc::Rc;

use super::*;

#[repr(align(64))]
struct OverAligned(u8);

struct ZeroSized;

struct DropCounter(Rc<Cell<usize>>);

impl Drop for DropCounter {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

fn empty_view<S: 'static>(_: &S, _: &mut Cx<S>) -> El {
    crate::el()
}

fn verify_layout<S: 'static>(state: S, bump: impl FnOnce(&mut S), check: impl FnOnce(&S)) {
    assert_prefix_layout::<S>();
    assert_eq!(std::mem::size_of::<CoreEnd>(), 0);
    assert_eq!(std::mem::offset_of!(Runtime<S>, tree), std::mem::offset_of!(RuntimeCore, tree));
    assert_eq!(std::mem::offset_of!(Runtime<S>, hit), std::mem::offset_of!(RuntimeCore, hit));
    assert_eq!(std::mem::offset_of!(Runtime<S>, motion), std::mem::offset_of!(RuntimeCore, motion));
    assert_eq!(std::mem::offset_of!(Runtime<S>, scroll), std::mem::offset_of!(RuntimeCore, scroll));
    assert_eq!(std::mem::offset_of!(Runtime<S>, paint), std::mem::offset_of!(RuntimeCore, paint));
    assert_eq!(std::mem::offset_of!(Runtime<S>, pointer), std::mem::offset_of!(RuntimeCore, pointer));
    assert_eq!(std::mem::offset_of!(Runtime<S>, kbd), std::mem::offset_of!(RuntimeCore, kbd));
    assert_eq!(std::mem::offset_of!(Runtime<S>, commit), std::mem::offset_of!(RuntimeCore, commit));
    assert_eq!(std::mem::offset_of!(Runtime<S>, edit), std::mem::offset_of!(RuntimeCore, edit));
    assert_eq!(std::mem::offset_of!(Runtime<S>, frame), std::mem::offset_of!(RuntimeCore, frame));
    assert_eq!(std::mem::offset_of!(Runtime<S>, host), std::mem::offset_of!(RuntimeCore, host));
    assert!(std::mem::offset_of!(Runtime<S>, state) >= std::mem::size_of::<RuntimeCore>());
    assert!(std::mem::offset_of!(Runtime<S>, poll) >= std::mem::size_of::<RuntimeCore>());
    assert!(std::mem::offset_of!(Runtime<S>, on_key) >= std::mem::size_of::<RuntimeCore>());
    assert!(std::mem::offset_of!(Runtime<S>, hooks) >= std::mem::size_of::<RuntimeCore>());
    assert!(std::mem::align_of::<Runtime<S>>() >= std::mem::align_of::<RuntimeCore>());

    let mut rt = Runtime::new(state, empty_view::<S>, (320.0, 240.0), Env::new(true, 2.0));
    assert_eq!(rt.core().viewport, (320.0, 240.0));
    assert_eq!(rt.core().env.scale, 2.0);
    assert_eq!(rt.core().tree.next_id, 1);
    assert!(rt.core().commit.dirty);

    rt.core_mut().viewport = (400.0, 300.0);
    assert_eq!(rt.viewport, (400.0, 300.0));
    assert_eq!(rt.core().viewport, (400.0, 300.0));

    {
        let (core, app) = rt.split_mut();
        core.viewport = (640.0, 480.0);
        core.t = 1.5;
        bump(app.state);
    }
    assert_eq!(rt.viewport, (640.0, 480.0));
    assert_eq!(rt.t, 1.5);

    {
        let (core, app) = rt.split();
        assert_eq!(core.viewport, (640.0, 480.0));
        assert_eq!(core.t, 1.5);
        check(app.state);
    }

    // Reading through `split()` while an interior `RefCell` field of the core is mutably
    // borrowed must preserve `UnsafeCell` aliasing semantics.
    {
        let mut scratch = rt.motion.motion_scratch.borrow_mut();
        scratch.push((7, 3, true));
        let (core, app) = rt.split();
        assert_eq!(core.viewport, (640.0, 480.0));
        assert!(core.motion.motion_scratch.try_borrow().is_err());
        let _ptr = std::ptr::from_ref(app.state);
    }
    assert_eq!(rt.core().motion.motion_scratch.borrow().as_slice(), &[(7, 3, true)]);
}

#[test]
fn shared_prefix_layout_holds_across_state_alignments() {
    verify_layout((), |_| {}, |_| {});

    let mut seen_u8 = 0u8;
    verify_layout(
        1u8,
        |s| { *s = 7; seen_u8 = *s; },
        |s| assert_eq!(*s, 7),
    );
    assert_eq!(seen_u8, 7);

    let mut seen_u128 = 0u128;
    verify_layout(
        1u128,
        |s| { *s = 0x1234_5678_9abc_def0; seen_u128 = *s; },
        |s| assert_eq!(*s, 0x1234_5678_9abc_def0),
    );
    assert_eq!(seen_u128, 0x1234_5678_9abc_def0);

    let mut seen_over = 0u8;
    verify_layout(
        OverAligned(3),
        |s| { s.0 = 42; seen_over = s.0; },
        |s| assert_eq!(s.0, 42),
    );
    assert_eq!(seen_over, 42);

    verify_layout(ZeroSized, |_| {}, |_| {});

    let drops = Rc::new(Cell::new(0));
    verify_layout(
        DropCounter(drops.clone()),
        |s| assert_eq!(s.0.get(), 0),
        |s| assert_eq!(s.0.get(), 0),
    );
    assert_eq!(drops.get(), 1, "state with Drop must drop exactly once");
}
