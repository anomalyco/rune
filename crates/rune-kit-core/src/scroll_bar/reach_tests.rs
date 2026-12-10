use super::{Reach, ReachEffect, ReachEvent, step};

/// The bar's `near` and `over` cells as dev set them in `Bar::point` and `Bar::area_hover`,
/// returning whether `over` changed (one of the two changes that widen the thumb).
#[derive(Clone, Copy, Default)]
struct Dev {
    near: bool,
    over: bool,
}

impl Dev {
    fn point(&mut self, near: bool, on_thumb: bool) -> bool {
        let over = near && on_thumb;
        let over_changed = std::mem::replace(&mut self.over, over) != over;
        self.near = near;
        over_changed
    }
    fn area_hover(&mut self, inside: bool) -> bool {
        let over_changed = !inside && std::mem::replace(&mut self.over, false);
        if !inside {
            self.near = false;
        }
        over_changed
    }
}

#[derive(Clone, Copy, Debug)]
enum Ev {
    Point { near: bool, on_thumb: bool },
    Enter,
    Leave,
}

const ALPHABET: [Ev; 6] = [
    Ev::Point { near: false, on_thumb: false },
    Ev::Point { near: false, on_thumb: true },
    Ev::Point { near: true, on_thumb: false },
    Ev::Point { near: true, on_thumb: true },
    Ev::Enter,
    Ev::Leave,
];

fn walk(len: usize, mut each: impl FnMut(&[Ev])) {
    fn go(seq: &mut Vec<Ev>, len: usize, each: &mut dyn FnMut(&[Ev])) {
        each(seq);
        if seq.len() == len { return; }
        for ev in ALPHABET {
            seq.push(ev);
            go(seq, len, each);
            seq.pop();
        }
    }
    go(&mut Vec::new(), len, &mut each);
}

/// Every sequence of pointer moves, area enters and leaves, up to seven long: after each event the
/// reach reads near and on the thumb exactly when dev's two cells did, and asks to widen exactly
/// when dev's `over` changed.
#[test]
fn a_scroll_bar_s_reach_steps_as_dev_s_near_and_over_cells_did_on_every_sequence() {
    let mut cases = 0;
    walk(7, |seq| {
        cases += 1;
        let (mut reach, mut dev) = (Reach::default(), Dev::default());
        for (i, ev) in seq.iter().enumerate() {
            let (widen, dev_widen) = match *ev {
                Ev::Point { near, on_thumb } => (step(&mut reach, ReachEvent::Pointed { near, on_thumb }), dev.point(near, on_thumb)),
                Ev::Leave => (step(&mut reach, ReachEvent::Left), dev.area_hover(false)),
                // Entering the area leaves the reach to the pointer's next move.
                Ev::Enter => (rune::machine::Effects::none(), dev.area_hover(true)),
            };
            let widen: Vec<_> = widen.into_iter().collect();
            assert_eq!(widen.contains(&ReachEffect::Widen), dev_widen, "widen at {i} of {seq:?}");
            assert!(widen.len() <= 1, "one widen at most: {seq:?}");
            assert_eq!((reach.near(), reach.on_thumb()), (dev.near, dev.over), "after {:?}", &seq[..=i]);
        }
    });
    assert_eq!(cases, (0..=7u32).map(|n| 6usize.pow(n)).sum::<usize>(), "every sequence walked");
}

#[test]
fn the_thumb_away_from_the_edge_is_not_on_it() {
    let mut reach = Reach::Thumb;
    assert_eq!(step(&mut reach, ReachEvent::Pointed { near: false, on_thumb: true }).into_iter().collect::<Vec<_>>(), [ReachEffect::Widen]);
    assert_eq!(reach, Reach::Away);
    assert!(step(&mut reach, ReachEvent::Pointed { near: true, on_thumb: false }).is_empty(), "the edge alone doesn't widen");
    assert_eq!(reach, Reach::Edge);
}
