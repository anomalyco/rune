use super::{Lexer, Path, SWAR_HI, SvgPathSink, WS_LUT, eq_byte_mask, non_ws_mask, parse_svg_path, skip_ws_len};

fn is_svg2_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c')
}

fn scalar_non_ws_mask(lanes: [u8; 8]) -> u64 {
    let mut mask = 0u64;
    for (lane, b) in lanes.into_iter().enumerate() {
        if !is_svg2_ws(b) {
            mask |= 0x80u64 << (lane * 8);
        }
    }
    mask
}

#[derive(Default)]
struct CountSink {
    moves: usize,
    lines: usize,
}

impl SvgPathSink for CountSink {
    fn is_empty(&self) -> bool {
        self.moves == 0 && self.lines == 0
    }
    fn move_to(&mut self, _: [f32; 2]) {
        self.moves += 1;
    }
    fn line_to(&mut self, _: [f32; 2]) {
        self.lines += 1;
    }
    fn quad_to(&mut self, _: [f32; 2], _: [f32; 2]) {}
    fn curve_to(&mut self, _: [f32; 2], _: [f32; 2], _: [f32; 2]) {}
    fn arc_to(&mut self, _: [f32; 2], _: f32, _: f32, _: f32, _: bool, _: bool, _: [f32; 2]) {}
    fn close(&mut self) {}
}

#[test]
fn ws_lut_matches_exact_five_svg2_bytes() {
    let mut count = 0usize;
    for b in 0u8..=255 {
        let expected = is_svg2_ws(b);
        assert_eq!(WS_LUT[b as usize], expected, "mismatch for byte 0x{b:02x}");
        if expected {
            count += 1;
        }
    }
    assert_eq!(count, 5);
    assert!(!WS_LUT[0x0b]);
    assert!(!WS_LUT[0x00]);
    assert!(!WS_LUT[b',' as usize]);
    assert!(!WS_LUT[0x1f]);
    assert!(!WS_LUT[0x7f]);
    assert!(!WS_LUT[0x80]);
    assert!(!WS_LUT[0xa0]);
    assert!(!WS_LUT[0xff]);
}

#[test]
fn eq_byte_and_non_ws_masks_are_carry_free_across_all_lanes() {
    let fills = [0x00u8, 0x01, 0x0b, b' ', b'\t', b'\n', b'\r', b'\x0c', 0x7f, 0x80, 0xfe, 0xff];
    let needles = [b' ', b'\t', b'\n', b'\r', b'\x0c', 0x00, 0x7f, 0x80, 0xff];

    for lane in 0..8 {
        for &fill in &fills {
            for b in 0u8..=255 {
                let mut lanes = [fill; 8];
                lanes[lane] = b;
                let word = u64::from_le_bytes(lanes);
                assert_eq!(non_ws_mask(word), scalar_non_ws_mask(lanes));
                for &needle in &needles {
                    let expected = if fill == needle && b == needle {
                        SWAR_HI
                    } else if fill == needle {
                        SWAR_HI ^ (0x80u64 << (lane * 8))
                    } else if b == needle {
                        0x80u64 << (lane * 8)
                    } else {
                        0
                    };
                    assert_eq!(eq_byte_mask(word, needle), expected);
                }
            }
        }
    }
}

#[test]
fn skip_ws_len_covers_lengths_0_to_64_mixed_ws_and_all_alignments() {
    assert_eq!(skip_ws_len(b""), 0);
    let ws = *b" \t\n\r\x0c";
    let stoppers = [b'M', b',', b'\x0b', 0x00, 0x7f, 0x80, 0xa0, 0xff];
    let mut backing = [0u8; 96];

    for offset in 0..8 {
        for len in 0..=64 {
            let slice = &mut backing[offset..offset + len];
            slice.fill(b' ');
            assert_eq!(skip_ws_len(slice), len);

            for (i, slot) in slice.iter_mut().enumerate() {
                *slot = ws[(i + offset) % ws.len()];
            }
            assert_eq!(skip_ws_len(slice), len);

            if len > 0 {
                for &stop in &stoppers {
                    for pos in [0, 1, 2, 7.min(len - 1), 8.min(len - 1), len - 1] {
                        let prev = slice[pos];
                        slice[pos] = stop;
                        assert_eq!(skip_ws_len(slice), pos);
                        slice[pos] = prev;
                    }
                }
            }
        }
    }

    // Trailing non-whitespace after a 16-byte whitespace run with high-bit bytes right after.
    let mut buf = vec![b' '; 16];
    buf.extend_from_slice(&[0xc2, 0xa0, b' ', b' ', b'M']);
    assert_eq!(skip_ws_len(&buf), 16);
}

#[test]
fn skip_comma_ws_consumes_at_most_one_comma() {
    let cases = [
        ("", 0usize),
        (",", 1),
        (" , ", 3),
        (",,", 1),
        (" , , 1", 3),
        ("1,2", 0),
        ("\t\n\x0c\r , \r\x0c\n\t 42", 12),
    ];
    for &(input, expected) in &cases {
        let mut lex = Lexer { s: input.as_bytes(), i: 0 };
        lex.skip_comma_ws();
        assert_eq!(lex.i, expected, "input={input:?}");
    }

    let wide = format!("{},{},9", " ".repeat(24), " ".repeat(24));
    let mut lex = Lexer { s: wide.as_bytes(), i: 0 };
    lex.skip_comma_ws();
    assert_eq!(lex.i, 49);
    assert_eq!(lex.peek(), Some(b','));

    let wide_double = format!("{},,", " \t\n\r\x0c".repeat(5));
    let mut lex2 = Lexer { s: wide_double.as_bytes(), i: 0 };
    lex2.skip_comma_ws();
    assert_eq!(lex2.i, 26);
    assert_eq!(lex2.peek(), Some(b','));
}

#[test]
fn parse_svg_path_preserves_exact_bits_and_error_stops_across_long_ws() {
    let compact = "M 1.5 11.7778 L 20.25,3.5 H 40 V 18 C 42 20 44 22 46 20 S 50 18 52 20 Q 54 22 56 20 T 60 20 A 10 8 15 0 1 72 24 Z";
    let pad = "        \t\n\r\x0c        ";
    let spaced = format!(
        "{pad}M{pad}1.5{pad}11.7778{pad}L{pad}20.25{pad},{pad}3.5{pad}H{pad}40{pad}V{pad}18\
         {pad}C{pad}42{pad}20{pad}44{pad}22{pad}46{pad}20{pad}S{pad}50{pad}18{pad}52{pad}20\
         {pad}Q{pad}54{pad}22{pad}56{pad}20{pad}T{pad}60{pad}20\
         {pad}A{pad}10{pad}8{pad}15{pad}0{pad}1{pad}72{pad}24{pad}Z{pad}"
    );
    let a = Path::from_svg(compact);
    let b = Path::from_svg(&spaced);
    assert!(a.eq_bits(&b));
    assert_eq!(a.hash_bits(), b.hash_bits());

    let mut sink = CountSink::default();
    let double_comma = format!("{pad}M{pad}0{pad}0{pad}L{pad}10{pad},{pad},{pad}20");
    assert!(parse_svg_path(&double_comma, &mut sink).is_none());
    assert_eq!((sink.moves, sink.lines), (1, 0));

    let mut nbsp_sink = CountSink::default();
    let nbsp = format!("{pad}\u{00a0}M0 0");
    assert!(parse_svg_path(&nbsp, &mut nbsp_sink).is_none());
    assert_eq!((nbsp_sink.moves, nbsp_sink.lines), (0, 0));
}
