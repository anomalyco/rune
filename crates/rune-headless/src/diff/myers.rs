//! Pure-Rust deterministic line diff (Myers shortest edit script with bounded fallback) used by
//! [`super::FileDiff::between`].

/// Atomic line edit operation produced by [`diff_lines`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EditOp {
    /// Line `old_idx` and `new_idx` are equal.
    Equal(usize, usize),
    /// Line `old_idx` was removed.
    Delete(usize),
    /// Line `new_idx` was inserted.
    Insert(usize),
}

/// Hard cap on Myers edit distance before falling back to prefix/suffix replacement so hostile
/// multi-megabyte inputs stay bounded in memory and time.
const MAX_MYERS_D: usize = 2048;

/// Computes an edit script transforming `old` into `new`.
pub(super) fn diff_lines(old: &[&str], new: &[&str]) -> Vec<EditOp> {
    let mut prefix = 0usize;
    let min_len = old.len().min(new.len());
    while prefix < min_len && old[prefix] == new[prefix] {
        prefix += 1;
    }

    let mut suffix = 0usize;
    while suffix + prefix < min_len
        && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let mid_old = &old[prefix..old.len() - suffix];
    let mid_new = &new[prefix..new.len() - suffix];

    let mut out = Vec::with_capacity(old.len() + new.len());
    for i in 0..prefix {
        out.push(EditOp::Equal(i, i));
    }

    if mid_old.is_empty() {
        for j in 0..mid_new.len() {
            out.push(EditOp::Insert(prefix + j));
        }
    } else if mid_new.is_empty() {
        for i in 0..mid_old.len() {
            out.push(EditOp::Delete(prefix + i));
        }
    } else if let Some(mid_ops) = myers_ses(mid_old, mid_new) {
        for op in mid_ops {
            match op {
                EditOp::Equal(i, j) => out.push(EditOp::Equal(prefix + i, prefix + j)),
                EditOp::Delete(i) => out.push(EditOp::Delete(prefix + i)),
                EditOp::Insert(j) => out.push(EditOp::Insert(prefix + j)),
            }
        }
    } else {
        for i in 0..mid_old.len() {
            out.push(EditOp::Delete(prefix + i));
        }
        for j in 0..mid_new.len() {
            out.push(EditOp::Insert(prefix + j));
        }
    }

    let old_tail = old.len() - suffix;
    let new_tail = new.len() - suffix;
    for k in 0..suffix {
        out.push(EditOp::Equal(old_tail + k, new_tail + k));
    }
    out
}

fn myers_ses(old: &[&str], new: &[&str]) -> Option<Vec<EditOp>> {
    let n = old.len();
    let m = new.len();
    let max_d = (n + m).min(MAX_MYERS_D);
    let offset = max_d as isize;
    let width = 2 * max_d + 1;
    let mut v = vec![0usize; width];
    let mut trace: Vec<Vec<usize>> = Vec::new();

    for d in 0..=max_d {
        trace.push(v.clone());
        let d_i = d as isize;
        let mut k = -d_i;
        while k <= d_i {
            let idx = (k + offset) as usize;
            let mut x = if k == -d_i
                || (k != d_i && v[(k - 1 + offset) as usize] < v[(k + 1 + offset) as usize])
            {
                v[(k + 1 + offset) as usize]
            } else {
                v[(k - 1 + offset) as usize] + 1
            };
            let mut y = (x as isize - k) as usize;
            while x < n && y < m && old[x] == new[y] {
                x += 1;
                y += 1;
            }
            v[idx] = x;
            if x >= n && y >= m {
                return Some(backtrack(&trace, offset, n, m));
            }
            k += 2;
        }
    }
    None
}

fn backtrack(trace: &[Vec<usize>], offset: isize, mut x: usize, mut y: usize) -> Vec<EditOp> {
    let mut ops = Vec::with_capacity(x + y);
    for (d, prev_v) in trace.iter().enumerate().rev() {
        let k = x as isize - y as isize;
        let d_i = d as isize;
        let prev_k = if d == 0 {
            0
        } else if k == -d_i
            || (k != d_i && prev_v[(k - 1 + offset) as usize] < prev_v[(k + 1 + offset) as usize])
        {
            k + 1
        } else {
            k - 1
        };
        let prev_x = prev_v[(prev_k + offset) as usize];
        let prev_y = (prev_x as isize - prev_k) as usize;

        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
            ops.push(EditOp::Equal(x, y));
        }
        if d > 0 {
            if x == prev_x && y > prev_y {
                y -= 1;
                ops.push(EditOp::Insert(y));
            } else if y == prev_y && x > prev_x {
                x -= 1;
                ops.push(EditOp::Delete(x));
            }
        }
    }
    ops.reverse();
    ops
}