//! Reading theme data authored for the web: computed CSS `box-shadow` lists.

use rune::{Color, Shadow};

/// Parses a computed `box-shadow` list (`#rrggbbaa 0px 1px 1.5px 0px [inset], ...`). Colours
/// go through `color` (so a theme can re-solve translucency); fully transparent layers drop.
pub fn box_shadows(src: &str, color: impl Fn(Color) -> Color) -> Vec<Shadow> {
    let layers = split_layers(src);
    let mut out = Vec::with_capacity(layers.len());
    for layer in layers {
        let mut c = None;
        // Only the first four lengths (x, y, blur, spread) are read, so a fixed array replaces a
        // per-layer `Vec`; missing lengths stay 0.
        let mut nums = [0.0_f32; 4];
        let mut len = 0;
        let mut inset = false;
        for tok in layer.split_whitespace() {
            if tok == "inset" {
                inset = true;
            } else if tok.starts_with('#') {
                c = rune::theme::hex(tok);
            } else if let Ok(v) = tok.trim_end_matches("px").parse::<f32>() {
                if let Some(slot) = nums.get_mut(len) {
                    *slot = v;
                }
                len += 1;
            }
        }
        let Some(c) = c else { continue };
        if c.a <= 0.0 {
            continue;
        }
        let [x, y, blur, spread] = nums;
        out.push(Shadow { x, y, blur, spread, color: color(c), inset });
    }
    out
}

fn split_layers(src: &str) -> Vec<&str> {
    let (mut depth, mut start, mut out) = (0, 0, Vec::new());
    for (i, ch) in src.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                out.push(src[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(src[start..].trim());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_layers_and_inset() {
        let s = box_shadows(
            "#0000001a 0px 1px 1.5px 0px, #ffffff29 0px 0px 0px 0.5px inset, #00000000 0px 0px 0px 0px",
            |c| c,
        );
        assert_eq!(s.len(), 2);
        assert_eq!((s[0].y, s[0].blur, s[0].inset), (1.0, 1.5, false));
        assert_eq!((s[1].spread, s[1].inset), (0.5, true));
    }
}
