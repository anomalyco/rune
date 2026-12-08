//! Pure-Rust unified diff (`git diff` / `diff -u`) parser returning [`Vec<FileDiff>`].

use super::{DiffFileStatus, DiffHunk, DiffLine, DiffLineKind, FileDiff};

/// Parses a unified diff (`git diff` or `diff -u` output) into structured [`FileDiff`] entries.
///
/// Tolerates CRLF line endings, renamed/new/deleted/binary file headers, missing hunk counts
/// (defaulting to `1` per POSIX unified diff rules), and `\ No newline at end of file` markers.
pub fn parse(input: &str) -> Vec<FileDiff> {
    let mut files: Vec<FileDiff> = Vec::new();
    let mut cur: Option<FileDiff> = None;
    let mut cur_hunk: Option<DiffHunk> = None;
    let mut old_ln: u32 = 0;
    let mut new_ln: u32 = 0;

    let flush_hunk = |file: &mut Option<FileDiff>, hunk: &mut Option<DiffHunk>| {
        if let Some(h) = hunk.take()
            && let Some(f) = file.as_mut()
        {
            f.hunks.push(h);
        }
    };
    let flush_file = |files: &mut Vec<FileDiff>,
                      file: &mut Option<FileDiff>,
                      hunk: &mut Option<DiffHunk>| {
        flush_hunk(file, hunk);
        if let Some(f) = file.take() {
            files.push(f);
        }
    };

    for raw in input.lines() {
        let line = raw.strip_suffix('\r').unwrap_or(raw);

        if let Some(rest) = line.strip_prefix("diff --git ") {
            flush_file(&mut files, &mut cur, &mut cur_hunk);
            let (old_p, new_p) = parse_git_header_paths(rest);
            cur = Some(FileDiff {
                old_path: old_p,
                new_path: new_p,
                status: DiffFileStatus::Modified,
                hunks: Vec::new(),
                old_lines: Vec::new(),
                new_lines: Vec::new(),
            });
            continue;
        }

        if let Some(h) = parse_hunk_header(line) {
            if cur.is_none() {
                cur = Some(FileDiff {
                    old_path: None,
                    new_path: None,
                    status: DiffFileStatus::Modified,
                    hunks: Vec::new(),
                    old_lines: Vec::new(),
                    new_lines: Vec::new(),
                });
            }
            flush_hunk(&mut cur, &mut cur_hunk);
            old_ln = h.old_start;
            new_ln = h.new_start;
            cur_hunk = Some(h);
            continue;
        }

        if let Some(h) = cur_hunk.as_mut() {
            if line.starts_with("\\ No newline at end of file") {
                if let Some(last) = h.lines.last_mut() {
                    last.no_newline = true;
                }
                continue;
            }
            if let Some(body) = line.strip_prefix('+') {
                // Guard against a standalone `diff -u` starting a new file after a hunk ended.
                if line.starts_with("+++ ") && hunk_complete(h) {
                    // Fall through to file header handling below.
                } else {
                    h.lines.push(DiffLine {
                        kind: DiffLineKind::Added,
                        old: None,
                        new: Some(new_ln),
                        text: body.to_owned(),
                        no_newline: false,
                    });
                    new_ln = new_ln.saturating_add(1);
                    continue;
                }
            } else if let Some(body) = line.strip_prefix('-') {
                if line.starts_with("--- ") && hunk_complete(h) {
                    flush_file(&mut files, &mut cur, &mut cur_hunk);
                } else {
                    h.lines.push(DiffLine {
                        kind: DiffLineKind::Removed,
                        old: Some(old_ln),
                        new: None,
                        text: body.to_owned(),
                        no_newline: false,
                    });
                    old_ln = old_ln.saturating_add(1);
                    continue;
                }
            } else if let Some(body) = line.strip_prefix(' ') {
                h.lines.push(DiffLine {
                    kind: DiffLineKind::Context,
                    old: Some(old_ln),
                    new: Some(new_ln),
                    text: body.to_owned(),
                    no_newline: false,
                });
                old_ln = old_ln.saturating_add(1);
                new_ln = new_ln.saturating_add(1);
                continue;
            } else if line.is_empty() && !hunk_complete(h) {
                // Some patch generators strip the trailing space on empty context lines.
                h.lines.push(DiffLine {
                    kind: DiffLineKind::Context,
                    old: Some(old_ln),
                    new: Some(new_ln),
                    text: String::new(),
                    no_newline: false,
                });
                old_ln = old_ln.saturating_add(1);
                new_ln = new_ln.saturating_add(1);
                continue;
            } else {
                flush_hunk(&mut cur, &mut cur_hunk);
            }
        }

        if let Some(rest) = line.strip_prefix("--- ") {
            let p = normalize_diff_path(rest);
            let f = cur.get_or_insert_with(FileDiff::empty_modified);
            if p.is_none() {
                f.status = DiffFileStatus::Added;
            }
            f.old_path = p;
        } else if let Some(rest) = line.strip_prefix("+++ ") {
            let p = normalize_diff_path(rest);
            let f = cur.get_or_insert_with(FileDiff::empty_modified);
            if p.is_none() {
                f.status = DiffFileStatus::Removed;
            }
            f.new_path = p;
        } else if line.starts_with("new file mode ") && let Some(f) = cur.as_mut() {
            f.status = DiffFileStatus::Added;
        } else if line.starts_with("deleted file mode ") && let Some(f) = cur.as_mut() {
            f.status = DiffFileStatus::Removed;
        } else if let Some(rest) = line.strip_prefix("rename from ") && let Some(f) = cur.as_mut() {
            f.old_path = Some(rest.to_owned());
            f.status = DiffFileStatus::Renamed;
        } else if let Some(rest) = line.strip_prefix("rename to ") && let Some(f) = cur.as_mut() {
            f.new_path = Some(rest.to_owned());
            f.status = DiffFileStatus::Renamed;
        } else if (line.starts_with("Binary files ") || line == "GIT binary patch")
            && let Some(f) = cur.as_mut()
        {
            f.status = DiffFileStatus::Binary;
        }
    }

    flush_file(&mut files, &mut cur, &mut cur_hunk);
    files
}

fn hunk_complete(h: &DiffHunk) -> bool {
    let old_seen = h.lines.iter().filter(|l| l.old.is_some()).count() as u32;
    let new_seen = h.lines.iter().filter(|l| l.new.is_some()).count() as u32;
    old_seen >= h.old_count && new_seen >= h.new_count
}

fn parse_git_header_paths(rest: &str) -> (Option<String>, Option<String>) {
    if let Some((a, b)) = rest.split_once(" b/") {
        let old_p = a.strip_prefix("a/").unwrap_or(a).trim_matches('"').to_owned();
        let new_p = b.trim_matches('"').to_owned();
        return (Some(old_p), Some(new_p));
    }
    (None, None)
}

fn normalize_diff_path(raw: &str) -> Option<String> {
    let trimmed = raw.split('\t').next().unwrap_or(raw).trim().trim_matches('"');
    if trimmed == "/dev/null" || trimmed.is_empty() {
        return None;
    }
    let stripped = trimmed
        .strip_prefix("a/")
        .or_else(|| trimmed.strip_prefix("b/"))
        .unwrap_or(trimmed);
    Some(stripped.to_owned())
}

fn parse_hunk_header(line: &str) -> Option<DiffHunk> {
    let rest = line.strip_prefix("@@ ")?;
    let (ranges, tail) = rest.split_once(" @@")?;
    let mut parts = ranges.split_whitespace();
    let old_part = parts.next()?.strip_prefix('-')?;
    let new_part = parts.next()?.strip_prefix('+')?;
    let (old_start, old_count) = parse_range(old_part)?;
    let (new_start, new_count) = parse_range(new_part)?;
    Some(DiffHunk {
        old_start,
        old_count,
        new_start,
        new_count,
        header: tail.trim_start().to_owned(),
        lines: Vec::new(),
    })
}

fn parse_range(s: &str) -> Option<(u32, u32)> {
    if let Some((start, count)) = s.split_once(',') {
        Some((start.parse().ok()?, count.parse().ok()?))
    } else {
        Some((s.parse().ok()?, 1))
    }
}