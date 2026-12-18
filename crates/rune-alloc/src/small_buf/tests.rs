use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::Cell;

use super::SmallBuf;

struct Tracked<'a>(usize, &'a Cell<usize>);
impl Drop for Tracked<'_> {
    fn drop(&mut self) { self.1.set(self.1.get() + 1); }
}

fn check_with_slice<const N: usize>() {
    for count in 0..=16usize {
        let drops = Cell::new(0usize);
        let mut buf: SmallBuf<Tracked<'_>, N> = SmallBuf::new();
        for i in 0..count { buf.push(Tracked(i, &drops)); }
        assert_eq!(buf.spilled(), count > N);
        let seen: Vec<usize> = buf.with_slice(|s| {
            assert_eq!(drops.get(), 0);
            s.iter().map(|t| t.0).collect()
        });
        assert!(seen.iter().copied().eq(0..count));
        assert_eq!(drops.get(), count);
    }
    let vec: Vec<String> = (0..3).map(|i| i.to_string()).collect();
    let ptr = vec.as_ptr();
    SmallBuf::<String, N>::from_vec(vec).with_slice(|s| {
        assert_eq!(s.as_ptr(), ptr);
        assert_eq!(s, ["0", "1", "2"]);
    });
}

#[test]
fn with_slice_inline_spilled_and_drops() {
    check_with_slice::<0>();
    check_with_slice::<4>();
    check_with_slice::<8>();
    check_with_slice::<12>();
    check_with_slice::<16>();
}
