//! Myers' O(ND) difference algorithm in linear space (divide and conquer on the middle snake),
//! over any sequence of comparable items.

use std::ops::Range;

/// One run of an edit script, in order: `Equal` advances both sides, `Delete` the old side
/// and `Insert` the new side.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Op {
    Equal { old: usize, new: usize, len: usize },
    Delete { old: usize, len: usize },
    Insert { new: usize, len: usize },
}

/// Past this many edits in one subproblem the search stops and splits it where it got
/// furthest: a file rewritten wholesale costs bounded time, and what it shows is no worse.
const MAX_D: usize = 1024;

/// The edit script turning `a` into `b`, with each run of equal items, deletions and
/// insertions coalesced.
pub(super) fn diff<T: Eq>(a: &[T], b: &[T]) -> Vec<Op> {
    let pre = prefix(a, b);
    let a_rest = &a[pre..];
    let b_rest = &b[pre..];
    let suf = suffix(a_rest, b_rest);
    let a_mid = &a_rest[..a_rest.len() - suf];
    let b_mid = &b_rest[..b_rest.len() - suf];
    if a_mid.is_empty() && b_mid.is_empty() {
        let len = pre + suf;
        return if len == 0 {
            Vec::new()
        } else {
            vec![Op::Equal {
                old: 0,
                new: 0,
                len,
            }]
        };
    }
    if a_mid.is_empty() || b_mid.is_empty() {
        let mut ops = Vec::with_capacity(usize::from(pre > 0) + 1 + usize::from(suf > 0));
        if pre > 0 {
            ops.push(Op::Equal {
                old: 0,
                new: 0,
                len: pre,
            });
        }
        if a_mid.is_empty() {
            ops.push(Op::Insert {
                new: pre,
                len: b_mid.len(),
            });
        } else {
            ops.push(Op::Delete {
                old: pre,
                len: a_mid.len(),
            });
        }
        if suf > 0 {
            ops.push(Op::Equal {
                old: a.len() - suf,
                new: b.len() - suf,
                len: suf,
            });
        }
        return ops;
    }
    let mut changed_a = vec![false; a_mid.len()];
    let mut changed_b = vec![false; b_mid.len()];
    let size = a_mid.len() + b_mid.len() + 3;
    let mut v = Vs {
        f: vec![0; size],
        b: vec![0; size],
        off: b_mid.len() as isize + 1,
    };
    conquer(
        a_mid,
        0..a_mid.len(),
        b_mid,
        0..b_mid.len(),
        &mut v,
        &mut changed_a,
        &mut changed_b,
    );
    script(pre, suf, &changed_a, &changed_b)
}

/// The furthest-reaching x per diagonal (`x - y`), forward and backward, indexed from `-off`.
struct Vs {
    f: Vec<isize>,
    b: Vec<isize>,
    off: isize,
}

impl Vs {
    fn i(&self, k: isize) -> usize {
        (k + self.off) as usize
    }
}

fn prefix<T: Eq>(a: &[T], b: &[T]) -> usize {
    a.iter().zip(b).take_while(|(x, y)| x == y).count()
}

fn suffix<T: Eq>(a: &[T], b: &[T]) -> usize {
    a.iter()
        .rev()
        .zip(b.iter().rev())
        .take_while(|(x, y)| x == y)
        .count()
}

fn conquer<T: Eq>(
    a: &[T],
    mut ra: Range<usize>,
    b: &[T],
    mut rb: Range<usize>,
    v: &mut Vs,
    ca: &mut [bool],
    cb: &mut [bool],
) {
    let p = prefix(&a[ra.clone()], &b[rb.clone()]);
    ra.start += p;
    rb.start += p;
    let s = suffix(&a[ra.clone()], &b[rb.clone()]);
    ra.end -= s;
    rb.end -= s;
    if ra.is_empty() {
        cb[rb].fill(true);
    } else if rb.is_empty() {
        ca[ra].fill(true);
    } else if let Some((x, y)) = middle_snake(a, ra.clone(), b, rb.clone(), v) {
        conquer(a, ra.start..x, b, rb.start..y, v, ca, cb);
        conquer(a, x..ra.end, b, y..rb.end, v, ca, cb);
    } else {
        ca[ra].fill(true);
        cb[rb].fill(true);
    }
}

/// A point on an optimal path through `a[ra]` × `b[rb]` that splits it into two smaller
/// halves; past [`MAX_D`] edits, the furthest point reached on a path from the start.
/// Both ranges are non-empty and differ at both ends.
/// Diagonals are `x - y` in absolute indices; each search widens by one diagonal a step until
/// it meets the box's edge, and a neighbour outside the band reads as never reached.
fn middle_snake<T: Eq>(
    a: &[T],
    ra: Range<usize>,
    b: &[T],
    rb: Range<usize>,
    v: &mut Vs,
) -> Option<(usize, usize)> {
    let (xoff, xlim, yoff, ylim) = (
        ra.start as isize,
        ra.end as isize,
        rb.start as isize,
        rb.end as isize,
    );
    let (dmin, dmax) = (xoff - ylim, xlim - yoff);
    let (fmid, bmid) = (xoff - yoff, xlim - ylim);
    let (mut fmin, mut fmax, mut bmin, mut bmax) = (fmid, fmid, bmid, bmid);
    let odd = (fmid - bmid) & 1 != 0;
    let at = |x: isize, y: isize| a[x as usize] == b[y as usize];
    let i = fmid + v.off;
    v.f[i as usize] = xoff;
    let i = bmid + v.off;
    v.b[i as usize] = xlim;
    for _ in 1..=MAX_D {
        if fmin > dmin {
            fmin -= 1;
            let i = v.i(fmin - 1);
            v.f[i] = -1;
        } else {
            fmin += 1;
        }
        if fmax < dmax {
            fmax += 1;
            let i = v.i(fmax + 1);
            v.f[i] = -1;
        } else {
            fmax -= 1;
        }
        let mut d = fmax;
        while d >= fmin {
            let (lo, hi) = (v.f[v.i(d - 1)], v.f[v.i(d + 1)]);
            let mut x = if lo >= hi { lo + 1 } else { hi };
            let mut y = x - d;
            while x < xlim && y < ylim && at(x, y) {
                x += 1;
                y += 1;
            }
            let i = v.i(d);
            v.f[i] = x;
            if odd && bmin <= d && d <= bmax && v.b[i] <= x {
                let (x, y) = (x.clamp(xoff, xlim), y.clamp(yoff, ylim));
                return ((x, y) != (xlim, ylim) && (x, y) != (xoff, yoff))
                    .then_some((x as usize, y as usize));
            }
            d -= 2;
        }
        if bmin > dmin {
            bmin -= 1;
            let i = v.i(bmin - 1);
            v.b[i] = isize::MAX;
        } else {
            bmin += 1;
        }
        if bmax < dmax {
            bmax += 1;
            let i = v.i(bmax + 1);
            v.b[i] = isize::MAX;
        } else {
            bmax -= 1;
        }
        let mut d = bmax;
        while d >= bmin {
            let (lo, hi) = (v.b[v.i(d - 1)], v.b[v.i(d + 1)]);
            let mut x = if lo < hi { lo } else { hi - 1 };
            let mut y = x - d;
            while xoff < x && yoff < y && at(x - 1, y - 1) {
                x -= 1;
                y -= 1;
            }
            let i = v.i(d);
            v.b[i] = x;
            if !odd && fmin <= d && d <= fmax && x <= v.f[i] {
                let (x, y) = (x.clamp(xoff, xlim), y.clamp(yoff, ylim));
                return ((x, y) != (xlim, ylim) && (x, y) != (xoff, yoff))
                    .then_some((x as usize, y as usize));
            }
            d -= 2;
        }
    }
    // Too costly to finish: split where the forward search got furthest, as xdiff does, so a
    // long file with many scattered edits still diffs line by line in bounded time.
    let (x, d) = (fmin..=fmax)
        .step_by(2)
        .map(|d| (v.f[v.i(d)], d))
        .max_by_key(|&(x, d)| 2 * x - d)?;
    let (x, y) = (x.clamp(xoff, xlim), (x - d).clamp(yoff, ylim));
    ((x, y) != (xlim, ylim) && (x, y) != (xoff, yoff)).then_some((x as usize, y as usize))
}

/// The runs of an edit script from each side's changed flags. Deletions come before the
/// insertions they pair with.
fn script(pre: usize, suf: usize, ca: &[bool], cb: &[bool]) -> Vec<Op> {
    let mut out = Vec::with_capacity(usize::from(pre > 0) + 2 + usize::from(suf > 0));
    if pre > 0 {
        out.push(Op::Equal {
            old: 0,
            new: 0,
            len: pre,
        });
    }
    let (mut i, mut j) = (0, 0);
    while i < ca.len() || j < cb.len() {
        let (si, sj) = (i, j);
        while i < ca.len() && j < cb.len() && !ca[i] && !cb[j] {
            i += 1;
            j += 1;
        }
        if i > si {
            out.push(Op::Equal {
                old: pre + si,
                new: pre + sj,
                len: i - si,
            });
        }
        let di = i;
        while i < ca.len() && ca[i] {
            i += 1;
        }
        if i > di {
            out.push(Op::Delete {
                old: pre + di,
                len: i - di,
            });
        }
        let dj = j;
        while j < cb.len() && cb[j] {
            j += 1;
        }
        if j > dj {
            out.push(Op::Insert {
                new: pre + dj,
                len: j - dj,
            });
        }
        if i == si && j == sj {
            // Unchanged items left on one side only can't happen in a valid script; stop safely.
            break;
        }
    }
    if suf > 0 {
        out.push(Op::Equal {
            old: pre + ca.len(),
            new: pre + cb.len(),
            len: suf,
        });
    }
    out
}

#[cfg(test)]
#[path = "myers_tests.rs"]
mod tests;
