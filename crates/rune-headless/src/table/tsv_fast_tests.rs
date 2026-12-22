//! Differential and boundary tests comparing the SWAR TSV scanner and clipped streaming paste
//! planner against literal character-by-character reference implementations.

use super::{
    CellCoord, format_tsv, format_tsv_range, parse_tsv, plan_tsv_paste, plan_tsv_paste_in_range,
    tsv,
};

fn push_tsv_cell_naive(out: &mut String, cell: &str) {
    if cell.chars().any(|ch| matches!(ch, '\t' | '\n' | '\r' | '"')) {
        out.push('"');
        for ch in cell.chars() {
            if ch == '"' {
                out.push_str("\"\"");
            } else {
                out.push(ch);
            }
        }
        out.push('"');
    } else {
        out.push_str(cell);
    }
}

fn format_tsv_naive(rows: &[&[&str]]) -> String {
    let mut out = String::new();
    for (r_idx, row) in rows.iter().enumerate() {
        if r_idx > 0 {
            out.push('\n');
        }
        for (c_idx, &s) in row.iter().enumerate() {
            if c_idx > 0 {
                out.push('\t');
            }
            if c_idx == 0 && s.is_empty() && row.len() == 1 {
                out.push_str("\"\"");
            } else {
                push_tsv_cell_naive(&mut out, s);
            }
        }
    }
    out
}

fn check_format(rows: &[&[&str]]) {
    assert_eq!(format_tsv(rows.iter().copied()), format_tsv_naive(rows));
}

fn format_tsv_range_naive(
    top_left: CellCoord,
    bottom_right: CellCoord,
    mut cell_text: impl FnMut(CellCoord) -> String,
) -> String {
    let r_lo = top_left.row.min(bottom_right.row);
    let r_hi = top_left.row.max(bottom_right.row);
    let c_lo = top_left.col.min(bottom_right.col);
    let c_hi = top_left.col.max(bottom_right.col);
    let single_col = c_lo == c_hi;
    let mut out = String::new();
    for r in r_lo..=r_hi {
        if r > r_lo {
            out.push('\n');
        }
        for c in c_lo..=c_hi {
            if c > c_lo {
                out.push('\t');
            }
            let text = cell_text(CellCoord::new(r, c));
            if single_col && text.is_empty() {
                out.push_str("\"\"");
            } else {
                push_tsv_cell_naive(&mut out, &text);
            }
        }
    }
    out
}

fn parse_tsv_naive(input: &str) -> Vec<Vec<String>> {
    if input.is_empty() {
        return Vec::new();
    }
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut cell = String::new();
    let mut in_quotes = false;
    let mut at_field_start = true;
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek().copied() == Some('"') {
                    chars.next();
                    cell.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                cell.push(ch);
            }
            continue;
        }
        if at_field_start && ch == '"' {
            in_quotes = true;
            at_field_start = false;
            continue;
        }
        match ch {
            '\t' => {
                row.push(std::mem::take(&mut cell));
                at_field_start = true;
            }
            '\r' => {
                if chars.peek().copied() == Some('\n') {
                    chars.next();
                }
                row.push(std::mem::take(&mut cell));
                rows.push(std::mem::take(&mut row));
                at_field_start = true;
                if chars.peek().is_none() {
                    return rows;
                }
            }
            '\n' => {
                row.push(std::mem::take(&mut cell));
                rows.push(std::mem::take(&mut row));
                at_field_start = true;
                if chars.peek().is_none() {
                    return rows;
                }
            }
            _ => {
                cell.push(ch);
                at_field_start = false;
            }
        }
    }
    row.push(cell);
    rows.push(row);
    rows
}

fn plan_tsv_paste_naive(
    origin: CellCoord,
    range: Option<(CellCoord, CellCoord)>,
    rows: usize,
    cols: usize,
    input: &str,
) -> Vec<(CellCoord, String)> {
    if rows == 0 || cols == 0 {
        return Vec::new();
    }
    let parsed = parse_tsv_naive(input);
    if parsed.is_empty() {
        return Vec::new();
    }
    if parsed.len() == 1
        && parsed[0].len() == 1
        && let Some((a, b)) = range
    {
        let r_lo = a.row.min(b.row);
        let r_hi = a.row.max(b.row).min(rows - 1);
        let c_lo = a.col.min(b.col);
        let c_hi = a.col.max(b.col).min(cols - 1);
        if r_lo <= r_hi && c_lo <= c_hi && (r_lo != r_hi || c_lo != c_hi) {
            let Some(count) = (r_hi - r_lo)
                .checked_add(1)
                .and_then(|nr| (c_hi - c_lo).checked_add(1).and_then(|nc| nr.checked_mul(nc)))
                .filter(|&n| n <= tsv::MAX_TSV_FILL_CELLS)
            else {
                return Vec::new();
            };
            let val = &parsed[0][0];
            if !count.checked_mul(val.len()).is_some_and(|b| b <= tsv::MAX_TSV_FILL_BYTES) {
                return Vec::new();
            }
            let mut out = Vec::with_capacity(count);
            for r in r_lo..=r_hi {
                for c in c_lo..=c_hi {
                    out.push((CellCoord::new(r, c), val.clone()));
                }
            }
            return out;
        }
    }
    let anchor = match range {
        Some((a, b)) => CellCoord::new(a.row.min(b.row), a.col.min(b.col)),
        None => origin,
    };
    let mut out = Vec::new();
    for (dr, row_vals) in parsed.into_iter().enumerate() {
        let Some(r) = anchor.row.checked_add(dr).filter(|&r| r < rows) else {
            break;
        };
        for (dc, val) in row_vals.into_iter().enumerate() {
            let Some(c) = anchor.col.checked_add(dc).filter(|&c| c < cols) else {
                break;
            };
            out.push((CellCoord::new(r, c), val));
        }
    }
    out
}

fn sample_cell(c: CellCoord) -> String {
    match (c.row + c.col) % 5 {
        0 => String::new(),
        1 => format!("plain_{}_{}", c.row, c.col),
        2 => format!("{}\t{}", "p".repeat(c.col * 7 + 1), c.row),
        3 => format!("{}\"q\"\"end\r\n", "q".repeat(c.row * 8 + 6)),
        _ => format!("日本語_{}_🚀", c.row * 10 + c.col),
    }
}

#[test]
fn parse_tsv_matches_naive_on_core_and_quoting_edge_cases() {
    let cases = [
        "", "\n", "\r\n", "\r", "\t", "\t\n", "\t\r\n", "\n\n", "\r\r", "\r\r\n", "\n\r",
        "a", "a\t", "\ta", "a\tb\r\nc\td\r\n", "a\"b", "a\"\"b", "\"a\"b", "\"a\"b\"c\"d",
        "\"a\"b\"\"c", "\"", "\"\"", "\"\"\"", "\"\"\"\"", "\"\"x", "\"\"\"a\"\"b\"\"\"",
        "\"abc", "\"a\r\nb\"\t\"c\rd\"\t\"e\nf\"", "\"a\tb\"tail\tnext", "\"a\"\r", "\"a\"\r\nb",
        "\"\"\t", "日本語\tcafé\t🚀🎉", "\"日本語\"\"🚀\"tail\t\"a\r\n中\"",
        "plain\t\"has\ttab\"\t\"line1\nline2\"\n\"he said \"\"hi\"\"\"\t\t\"mix\t\"\"q\"\"\nend\"",
    ];
    for sample in cases {
        assert_eq!(parse_tsv(sample), parse_tsv_naive(sample), "sample={sample:?}");
    }
    assert_eq!(parse_tsv(""), Vec::<Vec<String>>::new());
    assert_eq!(parse_tsv("\n"), vec![vec![""]]);
    assert_eq!(parse_tsv("\r\n"), vec![vec![""]]);
    assert_eq!(parse_tsv("\r"), vec![vec![""]]);
    assert_eq!(parse_tsv("\t"), vec![vec!["", ""]]);
    assert_eq!(parse_tsv("a\"b"), vec![vec!["a\"b"]]);
    assert_eq!(parse_tsv("\"a\"b"), vec![vec!["ab"]]);
    assert_eq!(parse_tsv("\"\"\"a\"\"b\"\"\""), vec![vec!["\"a\"b\""]]);
    assert_eq!(parse_tsv("\"abc"), vec![vec!["abc"]]);
    assert_eq!(parse_tsv("\"a\r\nb\""), vec![vec!["a\r\nb"]]);

    check_format(&[[""].as_slice()]);
    check_format(&[["a"].as_slice(), [""].as_slice()]);
}

#[test]
fn parse_and_format_match_naive_across_swar_alignments_and_adjacent_bytes() {
    let specials = ["\t", "\n", "\r", "\r\n", "\"", "\"\"", "\"x\r\ny\"z"];
    for pad in 0..=64 {
        let prefix = "a".repeat(pad);
        let suffix = "b".repeat(pad % 17);
        for spec in specials {
            let line = format!("{prefix}{spec}{suffix}");
            assert_eq!(parse_tsv(&line), parse_tsv_naive(&line), "pad={pad} spec={spec:?}");
            let quoted = format!("\"{prefix}{spec}{suffix}\"");
            assert_eq!(parse_tsv(&quoted), parse_tsv_naive(&quoted), "q pad={pad} spec={spec:?}");
            check_format(&[[line.as_str(), suffix.as_str()].as_slice()]);
        }
    }

    // Exercise bytes adjacent to target needles and 0x00/0x01 pairs (Mycroft borrow boundary).
    let neighbors = [
        '\0', '\x01', '\x08', '\x0b', '\x0c', '\x0e', '!', '#', '\x7f', '\u{0080}', '\u{07ff}',
        '\u{4e00}', '\u{10000}', '\u{10ffff}',
    ];
    for pad in 0..=16 {
        let prefix = "x".repeat(pad);
        for left in neighbors {
            for right in ['\0', '\x01', '\t', '\n', '\r', '"'] {
                let mut s = prefix.clone();
                s.push(left);
                s.push(right);
                s.push_str("end");
                assert_eq!(parse_tsv(&s), parse_tsv_naive(&s));
                check_format(&[[s.as_str(), "ok"].as_slice()]);
            }
        }
    }

    let cc = CellCoord::new;
    let range_cases = [(cc(0, 0), cc(0, 0)), (cc(2, 3), cc(0, 1)), (cc(1, 0), cc(4, 0)), (cc(0, 0), cc(3, 5))];
    for (lo, hi) in range_cases {
        assert_eq!(
            format_tsv_range(lo, hi, sample_cell),
            format_tsv_range_naive(lo, hi, sample_cell),
        );
    }

    let parsed = parse_tsv("plain_16_bytes!!\t\"clean\"\t\"quoted\"\"esc\"\t\"a\"tail\n1\t2\t3\t4");
    assert_eq!(parsed[0], ["plain_16_bytes!!", "clean", "quoted\"esc", "atail"]);
    for cell in &parsed[0] {
        assert_eq!(cell.capacity(), cell.len());
    }
    assert!(parsed[1].capacity() >= parsed[0].len());
}

#[test]
fn plan_tsv_paste_fill_and_single_axis_boundaries_match_naive() {
    let cc = CellCoord::new;
    let inputs = [
        "", "v", "v\n", "v\r\n", "\"v\"", "\"a\nb\"", "\n", "a\tb", "a\t", "\t", "a\nb",
        "a\n\n", "a\rb", "a\tb\nc\td", "\"a\"\t\"b\nc\"\n\"d\"",
        "\"x\"\"y\"\t\"z\"\n\"p\tq\"\t\"r\"",
    ];
    let configs = [
        (cc(0, 0), None, 0, 0),
        (cc(0, 0), None, 4, 4),
        (cc(3, 3), None, 4, 4),
        (cc(5, 0), None, 4, 4),
        (cc(0, 0), Some((cc(0, 0), cc(0, 0))), 4, 4),
        (cc(0, 0), Some((cc(0, 0), cc(0, 3))), 1, 4),
        (cc(0, 0), Some((cc(0, 0), cc(3, 0))), 4, 1),
        (cc(0, 0), Some((cc(0, 0), cc(2, 2))), 3, 3),
        (cc(0, 0), Some((cc(2, 2), cc(0, 0))), 3, 3),
        (cc(0, 0), Some((cc(1, 2), cc(1, 5))), 2, 4),
        (cc(0, 0), Some((cc(2, 1), cc(5, 1))), 4, 2),
        (cc(0, 0), Some((cc(0, 0), cc(1, 1))), 1, 1),
        (cc(0, 0), Some((cc(5, 5), cc(6, 6))), 4, 4),
        (cc(0, 0), Some((cc(0, 0), cc(1_024, 1_024))), 2_000, 2_000),
    ];
    for (origin, range, rows, cols) in configs {
        for sample in inputs {
            let actual = plan_tsv_paste_in_range(origin, range, rows, cols, sample);
            let expected = plan_tsv_paste_naive(origin, range, rows, cols, sample);
            assert_eq!(actual, expected, "{origin:?} {range:?} {rows}x{cols} {sample:?}");
        }
    }
    // 2x1 into 1x4 and 1x2 into 4x1 must never trigger 1x1 fill-paste.
    assert_eq!(
        plan_tsv_paste_in_range(cc(0, 0), Some((cc(0, 0), cc(0, 3))), 1, 4, "a\nb"),
        vec![(cc(0, 0), "a".to_owned())]
    );
    assert_eq!(
        plan_tsv_paste_in_range(cc(0, 0), Some((cc(0, 0), cc(3, 0))), 4, 1, "a\tb"),
        vec![(cc(0, 0), "a".to_owned())]
    );
    let wide = Some((cc(0, 0), cc(0, usize::MAX - 1)));
    assert!(plan_tsv_paste_in_range(cc(0, 0), wide, 1, usize::MAX, "x").is_empty());
    assert_eq!(plan_tsv_paste_in_range(cc(0, 0), wide, 1, usize::MAX, "x\ty").len(), 2);
}

#[test]
fn plan_tsv_paste_clips_large_grid_into_4x4() {
    let mut big = String::new();
    for r in 0..1_000usize {
        if r > 0 {
            big.push('\n');
        }
        for c in 0..100usize {
            if c > 0 {
                big.push('\t');
            }
            if r == 1 && c == 2 {
                big.push_str("\"q\"\"1\"");
            } else if r == 0 && c == 10 {
                big.push_str("\"off\ngrid\"");
            } else if r < 6 && c < 6 {
                big.push_str(&format!("r{r}c{c}"));
            } else {
                big.push_str("payload!");
            }
        }
    }
    let mut expected = Vec::with_capacity(16);
    for r in 0..4usize {
        for c in 0..4usize {
            let val = if r == 1 && c == 2 { "q\"1".to_owned() } else { format!("r{r}c{c}") };
            expected.push((CellCoord::new(r, c), val));
        }
    }
    assert_eq!(plan_tsv_paste(CellCoord::new(0, 0), 4, 4, &big), expected);
    let shifted = plan_tsv_paste_in_range(
        CellCoord::new(6, 6),
        Some((CellCoord::new(6, 6), CellCoord::new(9, 9))),
        10,
        10,
        &big,
    );
    let expected_shifted: Vec<(CellCoord, String)> =
        expected.into_iter().map(|(c, v)| (CellCoord::new(c.row + 6, c.col + 6), v)).collect();
    assert_eq!(shifted, expected_shifted);
}

#[test]
fn deterministic_prng_tsv_matches_naive() {
    let alphabet = ['a', 'b', 'c', '\t', '\n', '\r', '"', '\0', '\x01', 'é', '中'];
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut next_u64 = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for _ in 0..256 {
        let len = (next_u64() as usize) % 65;
        let mut s = String::with_capacity(len * 3);
        for _ in 0..len {
            s.push(alphabet[(next_u64() as usize) % alphabet.len()]);
        }
        assert_eq!(parse_tsv(&s), parse_tsv_naive(&s), "fuzz={s:?}");
        check_format(&[[s.as_str()].as_slice()]);
        let rows = (next_u64() as usize) % 5;
        let cols = (next_u64() as usize) % 5;
        let origin = CellCoord::new((next_u64() as usize) % 6, (next_u64() as usize) % 6);
        let range = if next_u64() & 1 == 0 {
            Some((
                CellCoord::new((next_u64() as usize) % 6, (next_u64() as usize) % 6),
                CellCoord::new((next_u64() as usize) % 6, (next_u64() as usize) % 6),
            ))
        } else {
            None
        };
        assert_eq!(
            plan_tsv_paste_in_range(origin, range, rows, cols, &s),
            plan_tsv_paste_naive(origin, range, rows, cols, &s),
            "paste fuzz={s:?} {origin:?} {range:?} {rows}x{cols}"
        );
    }
}
