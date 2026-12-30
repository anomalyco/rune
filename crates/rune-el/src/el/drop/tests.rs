use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use super::DropSpec;
use crate::states::{StatesRef, downcast_ref};

fn paths(names: &[&str]) -> Vec<PathBuf> {
    names.iter().map(PathBuf::from).collect()
}

fn drop_spec() -> DropSpec {
    DropSpec {
        on_drop: Some(Rc::new(|_, _, _| {})),
        ..DropSpec::default()
    }
}

#[test]
fn accepts_any_matches_split_across_guards() {
    let empty = paths(&[]);
    let pngs = paths(&["a.png", "b.png"]);
    let mixed = paths(&["a.txt", "b.png"]);
    let txts = paths(&["a.txt", "b.txt"]);
    let allow = true;
    let deny = false;

    for takes in [false, true] {
        for has_drag_guard in [false, true] {
            for has_file_filter in [false, true] {
                let mut spec = if takes { drop_spec() } else { DropSpec::default() };
                if has_drag_guard {
                    spec.accepts_drag = Some(Rc::new(|s, _| *downcast_ref::<bool>(s)));
                }
                if has_file_filter {
                    spec.accepts = Some(Rc::new(|p: &Path| {
                        p.extension().is_some_and(|e| e == "png")
                    }));
                }
                for states in [None, Some(StatesRef::one(&allow)), Some(StatesRef::one(&deny))] {
                    for sample in [&empty, &pngs, &mixed, &txts] {
                        let (accepted, _) = spec.split(states, sample);
                        assert_eq!(
                            spec.accepts_any(states, sample),
                            !accepted.is_empty(),
                            "takes={takes} drag={has_drag_guard} filter={has_file_filter} states={} sample={sample:?}",
                            states.is_some(),
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn accepts_any_borrows_paths_and_short_circuits() {
    let sample: Vec<PathBuf> = (0..100)
        .map(|i| PathBuf::from(if i == 1 { format!("file-{i}.png") } else { format!("file-{i}.txt") }))
        .collect();
    let expected_ptrs: Vec<*const u8> = sample
        .iter()
        .map(|p| p.as_os_str().as_encoded_bytes().as_ptr())
        .collect();

    let drag_calls = Rc::new(Cell::new(0usize));
    let file_calls = Rc::new(Cell::new(0usize));
    let borrowed_in_place = Rc::new(Cell::new(true));

    let make_spec = |takes: bool| {
        let dc = drag_calls.clone();
        let fc = file_calls.clone();
        let bip = borrowed_in_place.clone();
        let ptrs = expected_ptrs.clone();
        let mut spec = if takes { drop_spec() } else { DropSpec::default() };
        spec.accepts_drag = Some(Rc::new(move |s, _| {
            dc.set(dc.get() + 1);
            *downcast_ref::<bool>(s)
        }));
        spec.accepts = Some(Rc::new(move |p: &Path| {
            let idx = fc.get();
            fc.set(idx + 1);
            if p.as_os_str().as_encoded_bytes().as_ptr() != ptrs[idx] {
                bip.set(false);
            }
            p.extension().is_some_and(|e| e == "png")
        }));
        spec
    };

    let allow = true;
    let deny = false;

    // Empty slice skips both predicates.
    assert!(!make_spec(true).accepts_any(Some(StatesRef::one(&allow)), &[]));
    assert_eq!((drag_calls.get(), file_calls.get()), (0, 0));

    // Non-drop target skips both predicates.
    assert!(!make_spec(false).accepts_any(Some(StatesRef::one(&allow)), &sample));
    assert_eq!((drag_calls.get(), file_calls.get()), (0, 0));

    // Rejected accepts_drag skips per-file predicate completely.
    assert!(!make_spec(true).accepts_any(Some(StatesRef::one(&deny)), &sample));
    assert_eq!((drag_calls.get(), file_calls.get()), (1, 0));

    // Accepted drag short-circuits on index 1 and borrows the caller's PathBuf storage.
    drag_calls.set(0);
    assert!(make_spec(true).accepts_any(Some(StatesRef::one(&allow)), &sample));
    assert_eq!((drag_calls.get(), file_calls.get()), (1, 2));
    assert!(borrowed_in_place.get(), "accepts_any must borrow paths without cloning");
}
