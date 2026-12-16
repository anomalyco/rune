//! Cross-platform POSIX-style path glob matcher supporting `*`, `?`, `[...]`, and `**`.

/// Normalizes a relative path to POSIX forward slashes without a leading `./`.
pub fn normalize_rel(path: &str) -> String {
    segments(path).join("/")
}

/// `path`'s segments as [`normalize_rel`] folds them, borrowed from `path`: exactly what
/// `normalize_rel(path).split('/')` yields (none when that is empty), without building and
/// re-splitting the joined `String`. No segment is empty or holds a separator.
fn segments(path: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    for seg in path.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|p| *p != "..") {
                    parts.pop();
                } else {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    parts
}

/// Returns `true` if `path` matches `pattern` with segment-aware globbing:
/// `*`, `?`, and `[...]` match within one path segment, and `**` matches zero or more segments.
pub fn matches(path: &str, pattern: &str) -> bool {
    match_segments(&segments(path), &segments(pattern))
}

/// Returns `true` if `path` matches any glob in `patterns`, splitting `path` once for all
/// of them.
pub fn matches_any(path: &str, patterns: &[String]) -> bool {
    let path_segs = segments(path);
    patterns
        .iter()
        .any(|pat| match_segments(&path_segs, &segments(pat)))
}

fn match_segments(path: &[&str], pat: &[&str]) -> bool {
    let (mut ti, mut pi) = (0, 0);
    let (mut star_p, mut star_t) = (None, 0);
    while ti < path.len() {
        if pi < pat.len() && pat[pi] == "**" {
            while pi < pat.len() && pat[pi] == "**" {
                pi += 1;
            }
            if pi == pat.len() {
                return true;
            }
            star_p = Some(pi);
            star_t = ti;
        } else if pi < pat.len() && match_segment(path[ti], pat[pi]) {
            ti += 1;
            pi += 1;
        } else if let Some(sp) = star_p {
            star_t += 1;
            ti = star_t;
            pi = sp;
        } else {
            return false;
        }
    }
    while pi < pat.len() && pat[pi] == "**" {
        pi += 1;
    }
    pi == pat.len()
}

fn match_segment(text: &str, pattern: &str) -> bool {
    if text.is_ascii() && pattern.is_ascii() {
        return match_units(text.as_bytes(), pattern.as_bytes());
    }
    let t: Vec<char> = text.chars().collect();
    let p: Vec<char> = pattern.chars().collect();
    match_units(&t, &p)
}

/// Matches one segment's units (ASCII bytes, or `char`s otherwise) against a pattern's using an
/// iterative two-pointer scan (`O(N * M)` worst-case time, `O(1)` stack space).
fn match_units<T: Copy + Ord + From<u8>>(t: &[T], p: &[T]) -> bool {
    let star = T::from(b'*');
    let (mut ti, mut pi) = (0, 0);
    let (mut star_p, mut star_t) = (None, 0);
    while ti < t.len() {
        if pi < p.len() && p[pi] == star {
            while pi < p.len() && p[pi] == star {
                pi += 1;
            }
            if pi == p.len() {
                return true;
            }
            star_p = Some(pi);
            star_t = ti;
        } else if pi < p.len()
            && let Some(step) = match_single_unit(t[ti], &p[pi..])
        {
            ti += 1;
            pi += step;
        } else if let Some(sp) = star_p {
            star_t += 1;
            ti = star_t;
            pi = sp;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == star {
        pi += 1;
    }
    pi == p.len()
}

fn match_single_unit<T: Copy + Ord + From<u8>>(ch: T, p: &[T]) -> Option<usize> {
    let first = p[0];
    if first == T::from(b'?') {
        return Some(1);
    }
    if first == T::from(b'[')
        && let Some((matched, rest_p)) = match_class(ch, p)
    {
        return matched.then_some(p.len() - rest_p.len());
    }
    // A literal unit; an unclosed '[' is treated as a literal character.
    (ch == first).then_some(1)
}

fn match_class<T: Copy + Ord + From<u8>>(c: T, p: &[T]) -> Option<(bool, &[T])> {
    if p.len() < 3 || p[0] != T::from(b'[') {
        return None;
    }
    let negated = p[1] == T::from(b'!') || p[1] == T::from(b'^');
    let start = 1 + usize::from(negated);
    let close = start + 1 + p[start + 1..].iter().position(|&b| b == T::from(b']'))?;
    let body = &p[start..close];
    let mut hit = false;
    let mut i = 0;
    while i < body.len() {
        if i + 2 < body.len() && body[i + 1] == T::from(b'-') {
            hit |= (body[i]..=body[i + 2]).contains(&c);
            i += 3;
        } else {
            hit |= c == body[i];
            i += 1;
        }
    }
    Some((hit != negated, &p[close + 1..]))
}
