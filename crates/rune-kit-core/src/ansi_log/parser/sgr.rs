use crate::ansi_log::palette::{AnsiColor, AnsiStyle, AnsiUnderline};

/// Applies ECMA-48 / ISO-8613-6 SGR parameters (`;` and `:` separated) to `style`.
pub(super) fn apply_sgr(style: &mut AnsiStyle, params: &[u8]) {
    if params.is_empty() {
        *style = AnsiStyle::default();
        return;
    }
    let mut iter = params.split(|&b| b == b';');
    while let Some(seg) = iter.next() {
        if seg.contains(&b':') {
            apply_colon_sgr(style, seg);
            continue;
        }
        let code = parse_u16_opt(seg).unwrap_or(0);
        match code {
            0 => *style = AnsiStyle::default(),
            1 => style.bold = true,
            2 => style.dim = true,
            3 => style.italic = true,
            4 => style.underline = AnsiUnderline::Single,
            7 => style.inverse = true,
            8 => style.hidden = true,
            9 => style.strikethrough = true,
            21 => style.underline = AnsiUnderline::Double,
            22 => {
                style.bold = false;
                style.dim = false;
            }
            23 => style.italic = false,
            24 => style.underline = AnsiUnderline::None,
            27 => style.inverse = false,
            28 => style.hidden = false,
            29 => style.strikethrough = false,
            30..=37 => style.fg = Some(AnsiColor::Indexed((code - 30) as u8)),
            38 => {
                if let Some(c) = parse_semicolon_color(&mut iter) {
                    style.fg = Some(c);
                }
            }
            39 => style.fg = None,
            40..=47 => style.bg = Some(AnsiColor::Indexed((code - 40) as u8)),
            48 => {
                if let Some(c) = parse_semicolon_color(&mut iter) {
                    style.bg = Some(c);
                }
            }
            49 => style.bg = None,
            53 => style.overline = true,
            55 => style.overline = false,
            58 => {
                if let Some(c) = parse_semicolon_color(&mut iter) {
                    style.underline_color = Some(c);
                }
            }
            59 => style.underline_color = None,
            90..=97 => style.fg = Some(AnsiColor::Indexed((code - 90 + 8) as u8)),
            100..=107 => style.bg = Some(AnsiColor::Indexed((code - 100 + 8) as u8)),
            _ => {}
        }
    }
}

fn apply_colon_sgr(style: &mut AnsiStyle, seg: &[u8]) {
    let mut parts = [None; 10];
    let mut count = 0;
    for sub in seg.split(|&b| b == b':') {
        if count >= parts.len() {
            break;
        }
        parts[count] = parse_u16_opt(sub);
        count += 1;
    }
    if count == 0 {
        return;
    }
    match parts[0].unwrap_or(0) {
        4 => match parts.get(1).copied().flatten().unwrap_or(1) {
            0 => style.underline = AnsiUnderline::None,
            2 => style.underline = AnsiUnderline::Double,
            1 | 3 | 4 | 5 => style.underline = AnsiUnderline::Single,
            _ => {}
        },
        38 => {
            if let Some(c) = parse_colon_color(&parts[1..count]) {
                style.fg = Some(c);
            }
        }
        48 => {
            if let Some(c) = parse_colon_color(&parts[1..count]) {
                style.bg = Some(c);
            }
        }
        58 => {
            if let Some(c) = parse_colon_color(&parts[1..count]) {
                style.underline_color = Some(c);
            }
        }
        _ => {}
    }
}

fn parse_semicolon_color<'a>(iter: &mut impl Iterator<Item = &'a [u8]>) -> Option<AnsiColor> {
    let mode = parse_u16_opt(iter.next()?)?;
    match mode {
        5 => {
            let idx = iter.next()?;
            Some(AnsiColor::Indexed(parse_u8_strict(idx)?))
        }
        2 => {
            // Consume all three channels before validating so out-of-range values never leak into
            // subsequent SGR codes.
            let r = iter.next()?;
            let g = iter.next()?;
            let b = iter.next()?;
            Some(AnsiColor::Rgb(parse_u8_strict(r)?, parse_u8_strict(g)?, parse_u8_strict(b)?))
        }
        _ => None,
    }
}

fn parse_colon_color(rest: &[Option<u16>]) -> Option<AnsiColor> {
    match rest.first().copied().flatten()? {
        5 => {
            let idx = rest.get(1).copied().flatten()?;
            u8::try_from(idx).ok().map(AnsiColor::Indexed)
        }
        2 => {
            // ISO-8613-6 allows `2:colorspace:r:g:b` (with optional empty colorspace `2::r:g:b`
            // and optional trailing tolerance fields) as well as the 4-part shorthand `2:r:g:b`;
            // all three RGB channel values are required.
            let (r, g, b) = if rest.len() >= 5 {
                (rest[2]?, rest[3]?, rest[4]?)
            } else if rest.len() == 4 {
                (rest[1]?, rest[2]?, rest[3]?)
            } else {
                return None;
            };
            Some(AnsiColor::Rgb(u8::try_from(r).ok()?, u8::try_from(g).ok()?, u8::try_from(b).ok()?))
        }
        _ => None,
    }
}

#[inline]
fn parse_u16_opt(bytes: &[u8]) -> Option<u16> {
    if bytes.is_empty() {
        return None;
    }
    let mut acc: u16 = 0;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        acc = acc.saturating_mul(10).saturating_add(u16::from(b - b'0'));
    }
    Some(acc)
}

#[inline]
fn parse_u8_strict(bytes: &[u8]) -> Option<u8> {
    u8::try_from(parse_u16_opt(bytes)?).ok()
}
