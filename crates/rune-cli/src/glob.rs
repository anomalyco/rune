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
    if pat.is_empty() {
        return path.is_empty();
    }
    if pat[0] == "**" {
        return pat.len() == 1
            || (0..=path.len()).any(|skip| match_segments(&path[skip..], &pat[1..]));
    }
    !path.is_empty() && match_segment(path[0], pat[0]) && match_segments(&path[1..], &pat[1..])
}

fn match_segment(text: &str, pattern: &str) -> bool {
    if text.is_ascii() && pattern.is_ascii() {
        return match_units(text.as_bytes(), pattern.as_bytes());
    }
    let t: Vec<char> = text.chars().collect();
    let p: Vec<char> = pattern.chars().collect();
    match_units(&t, &p)
}

/// Matches one segment's units (ASCII bytes, or `char`s otherwise) against a pattern's.
fn match_units<T: Copy + Ord + From<u8>>(t: &[T], p: &[T]) -> bool {
    let Some(&first) = p.first() else {
        return t.is_empty();
    };
    if first == T::from(b'*') {
        let next_p = p.iter().take_while(|&&c| c == first).count();
        return (0..=t.len()).any(|i| match_units(&t[i..], &p[next_p..]));
    }
    if first == T::from(b'?') {
        return !t.is_empty() && match_units(&t[1..], &p[1..]);
    }
    if first == T::from(b'[')
        && let Some((matched, rest_p)) = match_class(t.first().copied(), p)
    {
        return matched && match_units(&t[1..], rest_p);
    }
    // A literal unit; an unclosed '[' is treated as a literal character.
    t.first() == Some(&first) && match_units(&t[1..], &p[1..])
}

fn match_class<T: Copy + Ord + From<u8>>(ch: Option<T>, p: &[T]) -> Option<(bool, &[T])> {
    if p.len() < 3 || p[0] != T::from(b'[') {
        return None;
    }
    let negated = p[1] == T::from(b'!') || p[1] == T::from(b'^');
    let start = 1 + usize::from(negated);
    let close = start + 1 + p[start + 1..].iter().position(|&c| c == T::from(b']'))?;
    let Some(c) = ch else {
        return Some((false, &p[close + 1..]));
    };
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
