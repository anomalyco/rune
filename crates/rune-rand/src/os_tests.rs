use super::fill_with_getrandom;
use crate::error::EntropyError;

const EINTR: i32 = 4;
const EIO: i32 = 5;
const EAGAIN: i32 = 11;
const ENOSYS: i32 = 38;

#[test]
fn empty_buffer_never_invokes_getrandom() {
    let mut calls = 0usize;
    let mut empty = [];
    let res = fill_with_getrandom(
        &mut empty,
        EINTR,
        ENOSYS,
        |_| {
            calls += 1;
            -1
        },
        || ENOSYS,
    );
    assert_eq!(res, Ok(()));
    assert_eq!(calls, 0);
}

#[test]
fn short_fill_completes_in_single_call() {
    let mut calls = 0usize;
    let mut buf = [0u8; 32];
    let res = fill_with_getrandom(
        &mut buf,
        EINTR,
        ENOSYS,
        |dst| {
            calls += 1;
            assert_eq!(dst.len(), 32);
            for (i, byte) in dst.iter_mut().enumerate() {
                *byte = (i as u8).wrapping_add(1);
            }
            dst.len() as isize
        },
        || 0,
    );
    assert_eq!(res, Ok(()));
    assert_eq!(calls, 1);
    for (i, &byte) in buf.iter().enumerate() {
        assert_eq!(byte, (i as u8).wrapping_add(1));
    }
}

#[test]
fn multi_chunk_partial_reads_fill_entire_buffer_without_overwriting_prefix() {
    const CHUNKS: [usize; 5] = [256, 17, 256, 300, 195];
    let mut step = 0usize;
    let mut next_byte = 1u8;
    let mut buf = [0u8; 1024];

    let res = fill_with_getrandom(
        &mut buf,
        EINTR,
        ENOSYS,
        |dst| {
            let take = CHUNKS[step];
            step += 1;
            assert!(take <= dst.len());
            for byte in &mut dst[..take] {
                *byte = next_byte;
                next_byte = next_byte.wrapping_add(1);
            }
            take as isize
        },
        || 0,
    );

    assert_eq!(res, Ok(()));
    assert_eq!(step, CHUNKS.len());
    let mut expected = 1u8;
    for (idx, &actual) in buf.iter().enumerate() {
        assert_eq!(actual, expected, "byte mismatch at offset {idx}");
        expected = expected.wrapping_add(1);
    }
}

#[test]
fn retries_eintr_at_start_and_mid_fill() {
    let mut step = 0usize;
    let errno = core::cell::Cell::new(0i32);
    let mut buf = [0u8; 32];

    let res = fill_with_getrandom(
        &mut buf,
        EINTR,
        ENOSYS,
        |dst| {
            step += 1;
            match step {
                1 => {
                    assert_eq!(dst.len(), 32);
                    errno.set(EINTR);
                    -1
                }
                2 => {
                    assert_eq!(dst.len(), 32);
                    dst[..12].fill(0xAA);
                    12
                }
                3 => {
                    assert_eq!(dst.len(), 20);
                    errno.set(EINTR);
                    -1
                }
                4 => {
                    assert_eq!(dst.len(), 20);
                    dst.fill(0x55);
                    20
                }
                _ => panic!("unexpected extra getrandom call #{step}"),
            }
        },
        || errno.get(),
    );

    assert_eq!(res, Ok(()));
    assert_eq!(step, 4);
    assert_eq!(&buf[..12], &[0xAA; 12]);
    assert_eq!(&buf[12..], &[0x55; 20]);
}

#[test]
fn maps_enosys_to_unsupported_before_and_after_partial_fill() {
    let mut buf = [0u8; 16];
    let immediate = fill_with_getrandom(&mut buf, EINTR, ENOSYS, |_| -1, || ENOSYS);
    assert_eq!(immediate, Err(EntropyError::Unsupported));

    let mut calls = 0usize;
    let after_partial = fill_with_getrandom(
        &mut buf,
        EINTR,
        ENOSYS,
        |dst| {
            calls += 1;
            if calls == 1 {
                dst[..6].fill(0x11);
                6
            } else {
                -1
            }
        },
        || ENOSYS,
    );
    assert_eq!(after_partial, Err(EntropyError::Unsupported));
    assert_eq!(calls, 2);
}

#[test]
fn maps_os_errors_and_never_succeeds_after_partial_fill() {
    let mut buf = [0u8; 32];
    let immediate = fill_with_getrandom(&mut buf, EINTR, ENOSYS, |_| -1, || EAGAIN);
    assert_eq!(immediate, Err(EntropyError::Os(EAGAIN)));

    let mut calls = 0usize;
    let after_partial = fill_with_getrandom(
        &mut buf,
        EINTR,
        ENOSYS,
        |dst| {
            calls += 1;
            if calls == 1 {
                dst[..10].fill(0x22);
                10
            } else {
                -1
            }
        },
        || EIO,
    );
    assert_eq!(after_partial, Err(EntropyError::Os(EIO)));
    assert_eq!(calls, 2);
}

#[test]
fn rejects_zero_oversized_and_invalid_negative_returns() {
    let mut buf = [0u8; 16];

    // Zero bytes written immediately.
    assert_eq!(
        fill_with_getrandom(&mut buf, EINTR, ENOSYS, |_| 0, || 0),
        Err(EntropyError::Unavailable),
    );

    // Zero bytes written after a partial fill must fail, not return Ok.
    let mut calls = 0usize;
    assert_eq!(
        fill_with_getrandom(
            &mut buf,
            EINTR,
            ENOSYS,
            |dst| {
                calls += 1;
                if calls == 1 {
                    dst[..8].fill(0x33);
                    8
                } else {
                    0
                }
            },
            || 0,
        ),
        Err(EntropyError::Unavailable),
    );
    assert_eq!(calls, 2);

    // Reported byte count larger than remaining buffer.
    assert_eq!(
        fill_with_getrandom(
            &mut buf,
            EINTR,
            ENOSYS,
            |dst| (dst.len() + 1) as isize,
            || 0,
        ),
        Err(EntropyError::Unavailable),
    );

    // Negative return other than -1 must not read errno or retry on stale EINTR.
    let mut calls = 0usize;
    let mut errno_reads = 0usize;
    let res = fill_with_getrandom(
        &mut buf,
        EINTR,
        ENOSYS,
        |_| {
            calls += 1;
            if calls == 1 { -2 } else { 0 }
        },
        || {
            errno_reads += 1;
            EINTR
        },
    );
    assert_eq!(res, Err(EntropyError::Unavailable));
    assert_eq!(calls, 1);
    assert_eq!(errno_reads, 0);
}
