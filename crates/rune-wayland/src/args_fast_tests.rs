//! Unit tests for inline-backed [`RawArgs`] storage, spilling, iteration, and payload cleanup.

use core::mem::size_of;
use core::ops::Range;
use core::ptr;
use std::io::{ErrorKind, Read};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Weak};

use super::{
    ANONYMOUS_INTERFACE, Arg, ObjectId, RAW_ARGS_INLINE_CAP, RawArgs, RawArgsIntoIter, RawMessage,
};

fn fd_pair() -> (UnixStream, OwnedFd) {
    let (reader, writer) = UnixStream::pair().expect("unix stream pair");
    reader.set_nonblocking(true).expect("set nonblocking");
    (reader, OwnedFd::from(writer))
}

fn assert_fd_open(reader: &mut UnixStream) {
    let mut buf = [0u8; 1];
    let err = reader.read(&mut buf).expect_err("peer fd should remain open");
    assert_eq!(err.kind(), ErrorKind::WouldBlock);
}

fn assert_fd_closed(reader: &mut UnixStream) {
    let mut buf = [0u8; 1];
    assert_eq!(reader.read(&mut buf).expect("read after peer close"), 0);
}

fn tracked_object(id: u32) -> (ObjectId, Weak<AtomicBool>) {
    let alive = Arc::new(AtomicBool::new(true));
    let weak = Arc::downgrade(&alive);
    let obj = ObjectId {
        id,
        ptr: ptr::null_mut(),
        version: 1,
        alive: Some(alive),
        interface: &ANONYMOUS_INTERFACE,
    };
    (obj, weak)
}

fn assert_ints(slice: &[Arg], expected: Range<usize>) {
    assert_eq!(slice.len(), expected.len());
    for (arg, exp) in slice.iter().zip(expected) {
        assert!(
            matches!(arg, Arg::Int(v) if *v == exp as i32),
            "expected Int({exp}), got {arg:?}"
        );
    }
}

fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn empty_default_and_with_capacity_variants() {
    assert_eq!(RAW_ARGS_INLINE_CAP, 8);
    for args in [
        RawArgs::new(),
        RawArgs::default(),
        RawArgs::with_capacity(0),
        RawArgs::with_capacity(RAW_ARGS_INLINE_CAP),
    ] {
        assert!(args.is_empty());
        assert_eq!(args.len(), 0);
        assert!(args.as_slice().is_empty());
        assert!(args.get(0).is_none());
        assert!(matches!(args, RawArgs::Inline { len: 0, .. }));
        assert_eq!(format!("{args:?}"), "[]");
    }
    let heap = RawArgs::with_capacity(RAW_ARGS_INLINE_CAP + 1);
    assert!(heap.is_empty());
    assert_eq!(heap.len(), 0);
    assert!(heap.get(0).is_none());
    assert!(matches!(heap, RawArgs::Heap(_)));
    assert_eq!(format!("{heap:?}"), "[]");
}

#[test]
fn push_and_spill_across_zero_to_sixteen() {
    for n in 0usize..=16 {
        let mut args = RawArgs::new();
        for i in 0usize..n {
            args.push(Arg::Int(i as i32));
        }
        assert_eq!(args.len(), n);
        assert_eq!(args.is_empty(), n == 0);
        if n <= RAW_ARGS_INLINE_CAP {
            assert!(matches!(args, RawArgs::Inline { len, .. } if usize::from(len) == n));
        } else {
            assert!(matches!(args, RawArgs::Heap(ref v) if v.len() == n));
        }
        assert_ints(args.as_slice(), 0..n);
        let deref_slice: &[Arg] = &args;
        assert_ints(deref_slice, 0..n);
        for i in 0usize..n {
            assert!(matches!(args.get(i), Some(Arg::Int(v)) if *v == i as i32));
        }
        assert!(args.get(n).is_none());

        let mut it = args.into_iter();
        for i in 0usize..n {
            let rem = n - i;
            assert_eq!(it.len(), rem);
            assert_eq!(it.size_hint(), (rem, Some(rem)));
            assert!(matches!(it.next(), Some(Arg::Int(v)) if v == i as i32));
        }
        assert_eq!(it.len(), 0);
        assert_eq!(it.size_hint(), (0, Some(0)));
        assert!(it.next().is_none());
        assert!(it.next().is_none());
    }
}

#[test]
fn with_capacity_push_parity_zero_to_sixteen() {
    for n in 0usize..=16 {
        let mut args = RawArgs::with_capacity(n);
        assert_eq!(matches!(args, RawArgs::Inline { .. }), n <= RAW_ARGS_INLINE_CAP);
        for i in 0usize..n {
            args.push(Arg::Int(i as i32));
        }
        assert_eq!(matches!(args, RawArgs::Inline { .. }), n <= RAW_ARGS_INLINE_CAP);
        assert_ints(args.as_slice(), 0..n);
    }
}

#[test]
fn from_iter_from_vec_and_from_array_parity() {
    for n in 0usize..=16 {
        let from_it: RawArgs = (0usize..n).map(|i| Arg::Int(i as i32)).collect();
        let expected_vec: Vec<Arg> = (0usize..n).map(|i| Arg::Int(i as i32)).collect();
        assert_eq!(matches!(from_it, RawArgs::Inline { .. }), n <= RAW_ARGS_INLINE_CAP);
        assert_ints(from_it.as_slice(), 0..n);
        assert_eq!(format!("{from_it:?}"), format!("{expected_vec:?}"));

        let from_v = RawArgs::from(expected_vec);
        assert_eq!(matches!(from_v, RawArgs::Inline { .. }), n <= RAW_ARGS_INLINE_CAP);
        assert_ints(from_v.as_slice(), 0..n);
    }

    let empty_arr: [Arg; 0] = [];
    let empty = RawArgs::from(empty_arr);
    assert!(matches!(empty, RawArgs::Inline { len: 0, .. }));

    let one = RawArgs::from([Arg::Uint(9)]);
    assert!(matches!(one, RawArgs::Inline { len: 1, .. }));
    assert!(matches!(one.get(0), Some(Arg::Uint(9))));

    let eight = RawArgs::from([
        Arg::Int(-1),
        Arg::Uint(2),
        Arg::Fixed(256),
        Arg::Str(Some("hello".to_owned())),
        Arg::Str(None),
        Arg::Array(vec![10, 20]),
        Arg::Object(ObjectId::null(&ANONYMOUS_INTERFACE)),
        Arg::NewId(ObjectId::null(&ANONYMOUS_INTERFACE)),
    ]);
    let eight_arr = [
        Arg::Int(-1),
        Arg::Uint(2),
        Arg::Fixed(256),
        Arg::Str(Some("hello".to_owned())),
        Arg::Str(None),
        Arg::Array(vec![10, 20]),
        Arg::Object(ObjectId::null(&ANONYMOUS_INTERFACE)),
        Arg::NewId(ObjectId::null(&ANONYMOUS_INTERFACE)),
    ];
    assert!(matches!(eight, RawArgs::Inline { len: 8, .. }));
    assert_eq!(format!("{eight:?}"), format!("{eight_arr:?}"));

    let nine = RawArgs::from([
        Arg::Int(0),
        Arg::Int(1),
        Arg::Int(2),
        Arg::Int(3),
        Arg::Int(4),
        Arg::Int(5),
        Arg::Int(6),
        Arg::Int(7),
        Arg::Int(8),
    ]);
    assert!(matches!(nine, RawArgs::Heap(ref v) if v.len() == 9));
    assert_ints(nine.as_slice(), 0..9);
}

#[test]
fn extend_and_collect_with_unknown_size_hint() {
    let mut args = RawArgs::new();
    args.extend((0usize..3).map(|i| Arg::Int(i as i32)));
    assert!(matches!(args, RawArgs::Inline { len: 3, .. }));
    args.extend((3usize..8).map(|i| Arg::Int(i as i32)));
    assert!(matches!(args, RawArgs::Inline { len: 8, .. }));
    args.extend([Arg::Int(8)]);
    assert!(matches!(args, RawArgs::Heap(ref v) if v.len() == 9));
    args.extend((9usize..13).map(|i| Arg::Int(i as i32)));
    assert!(matches!(args, RawArgs::Heap(ref v) if v.len() == 13));
    assert_ints(args.as_slice(), 0..13);

    for count in [0usize, 5, 8, 9, 14] {
        let mut next = 0usize;
        let collected: RawArgs = core::iter::from_fn(|| {
            if next < count {
                let cur = next;
                next += 1;
                Some(Arg::Int(cur as i32))
            } else {
                None
            }
        })
        .collect();
        assert_eq!(matches!(collected, RawArgs::Inline { .. }), count <= RAW_ARGS_INLINE_CAP);
        assert_ints(collected.as_slice(), 0..count);
    }
}

#[test]
fn clear_releases_owned_fds_and_objects_immediately() {
    let (mut r0, w0) = fd_pair();
    let (mut r1, w1) = fd_pair();
    let (obj, weak) = tracked_object(11);
    let mut args = RawArgs::new();
    args.push(Arg::Fd(w0));
    args.push(Arg::Str(Some("payload".to_owned())));
    args.push(Arg::Array(vec![1, 2, 3, 4]));
    args.push(Arg::Object(obj));
    args.push(Arg::Fd(w1));
    assert!(matches!(args, RawArgs::Inline { len: 5, .. }));
    assert_fd_open(&mut r0);
    assert_fd_open(&mut r1);
    assert!(weak.upgrade().is_some());

    args.clear();
    assert!(args.is_empty());
    assert!(matches!(args, RawArgs::Inline { len: 0, .. }));
    assert_fd_closed(&mut r0);
    assert_fd_closed(&mut r1);
    assert!(weak.upgrade().is_none());

    // Clearing an empty inline buffer is a no-op and subsequent pushes/spills work cleanly.
    args.clear();
    let (mut rh0, wh0) = fd_pair();
    let (mut rh1, wh1) = fd_pair();
    args.push(Arg::Fd(wh0));
    for i in 1usize..8 {
        args.push(Arg::Int(i as i32));
    }
    args.push(Arg::Fd(wh1));
    assert!(matches!(args, RawArgs::Heap(ref v) if v.len() == 9));
    assert_fd_open(&mut rh0);
    assert_fd_open(&mut rh1);

    args.clear();
    assert!(args.is_empty());
    assert_fd_closed(&mut rh0);
    assert_fd_closed(&mut rh1);
    for i in 0usize..10 {
        args.push(Arg::Int(i as i32));
    }
    assert_ints(args.as_slice(), 0..10);
}

#[test]
fn spill_preserves_objects_and_drop_releases_all() {
    let mut args = RawArgs::new();
    let mut weaks = Vec::new();
    for id in 1u32..=8 {
        let (obj, weak) = tracked_object(id);
        weaks.push(weak);
        args.push(Arg::Object(obj));
    }
    assert!(matches!(args, RawArgs::Inline { len: 8, .. }));
    let (obj9, weak9) = tracked_object(9);
    weaks.push(weak9);
    args.push(Arg::Object(obj9));
    assert!(matches!(args, RawArgs::Heap(ref v) if v.len() == 9));
    for weak in &weaks {
        assert_eq!(weak.strong_count(), 1);
    }
    drop(args);
    for weak in &weaks {
        assert!(weak.upgrade().is_none());
    }
}

#[test]
fn partial_into_iter_drop_releases_unconsumed_payloads() {
    for total in [4usize, 10] {
        let (mut r_first, w_first) = fd_pair();
        let (mut r_last, w_last) = fd_pair();
        let (obj, weak) = tracked_object(77);
        let mut args = RawArgs::new();
        args.push(Arg::Fd(w_first));
        args.push(Arg::Str(Some("owned".to_owned())));
        args.push(Arg::Object(obj));
        for _ in 3usize..(total - 1) {
            args.push(Arg::Array(vec![9; 16]));
        }
        args.push(Arg::Fd(w_last));
        assert_eq!(matches!(args, RawArgs::Inline { .. }), total <= RAW_ARGS_INLINE_CAP);

        let mut it = args.into_iter();
        let consumed = it.next().expect("first fd arg");
        assert_eq!(it.len(), total - 1);
        assert_fd_open(&mut r_first);
        assert_fd_open(&mut r_last);
        assert!(weak.upgrade().is_some());

        drop(it);
        assert_fd_closed(&mut r_last);
        assert!(weak.upgrade().is_none());
        assert_fd_open(&mut r_first);

        drop(consumed);
        assert_fd_closed(&mut r_first);
    }
}

#[test]
fn raw_args_is_send_and_sync_and_size_sanity() {
    assert_send_sync::<RawArgs>();
    assert_send_sync::<RawArgsIntoIter>();
    assert_send_sync::<RawMessage>();
    assert!(size_of::<RawArgs>() >= RAW_ARGS_INLINE_CAP * size_of::<Arg>());
    assert!(size_of::<RawArgs>() >= size_of::<Vec<Arg>>());
}
