use super::{Unit, extend, unit_at};

#[test]
fn units_cover_words_spaces_and_paragraphs() {
    let s = "opencode --port 4096\nnext line";
    assert_eq!(unit_at(s, 3, Unit::Word), (0, 8));
    assert_eq!(unit_at(s, 8, Unit::Word), (8, 9), "a space run is its own word");
    assert_eq!(unit_at(s, 12, Unit::Word), (11, 15));
    assert_eq!(unit_at(s, s.len(), Unit::Word), (26, 30), "past the end takes the last word");
    assert_eq!(unit_at(s, 5, Unit::Paragraph), (0, 21), "a paragraph takes its line break");
    assert_eq!(unit_at(s, 23, Unit::Paragraph), (21, s.len()));
    assert_eq!(unit_at("", 0, Unit::Word), (0, 0));
}

#[test]
fn words_break_as_chromium_breaks_them() {
    // A full stop or colon between letters ends a word; between digits, and an apostrophe, don't.
    let s = "foo.bar_baz qux";
    assert_eq!(unit_at(s, 1, Unit::Word), (0, 3));
    assert_eq!(unit_at(s, 3, Unit::Word), (3, 4));
    assert_eq!(unit_at(s, 6, Unit::Word), (4, 11));
    assert_eq!(unit_at("a:b c", 0, Unit::Word), (0, 1));
    assert_eq!(unit_at("1,000.50 x", 2, Unit::Word), (0, 8));
    assert_eq!(unit_at("can't stop", 1, Unit::Word), (0, 5));
    assert_eq!(unit_at("user@example.com", 7, Unit::Word), (5, 12));
}

#[test]
fn a_double_click_word_takes_its_trailing_spaces_on_windows() {
    let win = cfg!(target_os = "windows");
    assert_eq!(super::with_trailing_space("aaa bbb", (0, 3)), if win { (0, 4) } else { (0, 3) });
    assert_eq!(super::with_trailing_space("trail  ", (0, 5)), if win { (0, 7) } else { (0, 5) });
    assert_eq!(super::with_trailing_space("end\nnext", (0, 3)), (0, 3), "a line break stays out");
    assert_eq!(super::with_trailing_space("a  b", (1, 3)), (1, 3), "a run of spaces takes nothing more");
    let line = "var config = ParseConfig(path) ?? Default;";
    assert_eq!(super::units::with_trailing_space_if(line, (0, 3), true), (0, 4));
    assert_eq!(super::units::with_trailing_space_if(line, (0, 3), false), (0, 3));
    assert_eq!(super::units::with_trailing_space_if(line, (4, 10), true), (4, 11));
    assert_eq!(super::units::with_trailing_space_if(line, (4, 10), false), (4, 10));
    assert_eq!(super::units::with_trailing_space_if(line, (13, 24), true), (13, 24));
    assert_eq!(super::units::with_trailing_space_if("key\t\tval", (0, 3), true), (0, 5));
    assert_eq!(super::units::with_trailing_space_if("key\t\tval", (0, 3), false), (0, 3));
    assert_eq!(super::units::with_trailing_space_if("trail  ", (0, 5), false), (0, 5));
    assert_eq!(super::units::with_trailing_space_if("end\r\nnext", (0, 3), true), (0, 3));
    assert_eq!(super::units::with_trailing_space_if("a  b", (1, 3), true), (1, 3));
}

#[test]
fn line_ends_take_the_lines_last_word_and_paragraph() {
    let s = "first line\nsecond";
    assert_eq!(unit_at(s, 10, Unit::Word), (6, 10), "on the break: the line's last word");
    assert_eq!(unit_at("a\r\nb", 1, Unit::Word), (0, 1));
    assert_eq!(unit_at("first line\n", 11, Unit::Paragraph), (0, 11), "past the end: the last paragraph");
    assert_eq!(unit_at("first line\n", 11, Unit::Word), (6, 10));
    assert_eq!(unit_at("a\n\nb", 2, Unit::Word), (2, 3), "an empty line's break is its own word");
}

#[test]
fn offsets_inside_a_character_stay_on_its_boundary() {
    let s = "a —";
    for i in 0..=s.len() + 2 {
        for unit in [Unit::Char, Unit::Word, Unit::Paragraph] {
            let (a, b) = unit_at(s, i, unit);
            assert!(s.is_char_boundary(a) && s.is_char_boundary(b), "{i} {unit:?}");
        }
    }
}

#[test]
fn a_drag_keeps_the_unit_it_began_on_whole() {
    assert_eq!(extend((8, 12), (20, 24)), (8, 24));
    assert_eq!(extend((8, 12), (0, 4)), (12, 0));
    assert_eq!(extend((8, 12), (9, 10)), (8, 12));
    assert_eq!(extend((5, 5), (2, 2)), (5, 2));
}

#[test]
fn group_bands_keep_rounding_hair_overlaps_separate() {
    // Exact #4595 drawn bounds at 3x: bottom 288.32294 vs next top 288.3229.
    let boxes = [
        (1, [0.0, 97.921875, 390.0, 288.32294]),
        (2, [0.0, 288.3229, 390.0, 355.5208]),
    ];
    let bands = super::group_bands(&boxes);
    assert_eq!(bands.len(), 2, "subpixel rounding overlap must not merge bands");
    assert_eq!(super::pick_band_text(&boxes, &bands, Some(2), 100.0, 298.3229), Some(2));
    assert_eq!(super::pick_band_text(&boxes, &bands, Some(1), 100.0, 150.0), Some(1));
    // Inside the 1-ULP overlap sliver [288.3229, 288.32294), both bands contain y; anchor wins.
    assert_eq!(super::pick_band_text(&boxes, &bands, Some(2), 100.0, 288.3229), Some(2));
    assert_eq!(super::pick_band_text(&boxes, &bands, Some(1), 100.0, 288.3229), Some(1));

    // Exact 1/64 pt grid overlap stays split, keeping right-margin hits on the narrower lower line.
    let grid = [
        (1, [0.0, 100.0, 390.0, 200.0 + 1.0 / 64.0]),
        (2, [0.0, 200.0, 150.0, 240.0]),
    ];
    let grid_bands = super::group_bands(&grid);
    assert_eq!(grid_bands.len(), 2);
    assert_eq!(super::pick_band_text(&grid, &grid_bands, Some(2), 250.0, 220.0), Some(2));

    // Real overlap past the grid merges into one band, and in-band ranking still prefers
    // containment, then x distance, then y distance, then the anchor node.
    let stacked = [
        (1, [0.0, 100.0, 390.0, 200.0]),
        (2, [0.0, 196.0, 390.0, 260.0]),
    ];
    let stacked_bands = super::group_bands(&stacked);
    assert_eq!(stacked_bands.len(), 1);
    assert_eq!(super::pick_band_text(&stacked, &stacked_bands, Some(2), 100.0, 220.0), Some(2));
    assert_eq!(super::pick_band_text(&stacked, &stacked_bands, Some(2), 420.0, 220.0), Some(2));
    assert_eq!(super::pick_band_text(&stacked, &stacked_bands, Some(2), 100.0, 198.0), Some(2));
    assert_eq!(super::pick_band_text(&stacked, &stacked_bands, Some(1), 100.0, 198.0), Some(1));

    // Table rows keep pointing below a short cell beside a tall cell in the short cell.
    let row = [
        (1, [16.0, 38.0, 104.0, 58.0]),
        (2, [116.0, 38.0, 204.0, 98.0]),
    ];
    let row_bands = super::group_bands(&row);
    assert_eq!(row_bands.len(), 1);
    assert_eq!(super::pick_band_text(&row, &row_bands, Some(1), 103.0, 94.0), Some(1));
    assert_eq!(super::pick_band_text(&row, &row_bands, Some(1), 150.0, 94.0), Some(2));

    // Touching side-by-side cells follow half-open containment on their shared edge.
    let touching = [
        (1, [0.0, 100.0, 120.0, 120.0]),
        (2, [120.0, 100.0, 240.0, 120.0]),
    ];
    let touching_bands = super::group_bands(&touching);
    assert_eq!(touching_bands.len(), 1);
    assert_eq!(super::pick_band_text(&touching, &touching_bands, Some(2), 120.0, 110.0), Some(2));
}
