//! Stack-formatted element keys and cold `auto_fit_x` layout-probe helpers for [`super::Frame`]
//! and [`super::BarChart`].

#![forbid(unsafe_code)]

use std::rc::Rc;

use rune::{Color, El, TextStyle, row, text};

use super::{
    LabelAlign, PlacedLabel, X_LABEL_MIN_GAP, measure_x_labels, plan_x_labels, plot_widths_slot,
    update_plot_width,
};

/// Joins `a`, `b`, and `c` into `buf` without allocating when the combined UTF-8 length fits.
///
/// Returns `None` on length overflow, when `a.len() + b.len() + c.len() > buf.len()`, or if the
/// copied bytes are not valid UTF-8.
#[inline(never)]
fn stack_join<'a>(buf: &'a mut [u8; 128], a: &str, b: &str, c: &str) -> Option<&'a str> {
    let ab = a.len().checked_add(b.len())?;
    let len = ab.checked_add(c.len())?;
    if len > buf.len() {
        return None;
    }
    buf[..a.len()].copy_from_slice(a.as_bytes());
    buf[a.len()..ab].copy_from_slice(b.as_bytes());
    buf[ab..len].copy_from_slice(c.as_bytes());
    std::str::from_utf8(&buf[..len]).ok()
}

/// Formats `n` in unsigned base-10 ASCII into the tail of `buf` (`0` formats as `"0"`).
fn fmt_usize(buf: &mut [u8; 40], mut n: usize) -> Option<&str> {
    let mut pos = buf.len();
    loop {
        pos = pos.checked_sub(1)?;
        buf[pos] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    std::str::from_utf8(&buf[pos..]).ok()
}

#[cold]
#[inline(never)]
fn with_key_joined_heap(e: El, a: &str, b: &str, c: &str) -> El {
    e.key(format!("{a}{b}{c}").as_str())
}

/// Attaches key `{a}{b}{c}` to `e` via a 128-byte stack buffer, avoiding a temporary heap
/// `String` when it fits, with a cold `format!` fallback for longer keys.
#[inline(never)]
pub(super) fn with_key_joined(e: El, a: &str, b: &str, c: &str) -> El {
    let mut buf = [0u8; 128];
    match stack_join(&mut buf, a, b, c) {
        Some(key) => e.key(key),
        None => with_key_joined_heap(e, a, b, c),
    }
}

#[cold]
#[inline(never)]
fn with_key_index_heap(e: El, a: &str, b: &str, i: usize) -> El {
    e.key(format!("{a}{b}{i}").as_str())
}

/// Attaches key `{a}{b}{i}` to `e` via stack buffers, avoiding a temporary heap `String` when it
/// fits, with a cold `format!` fallback for longer keys.
#[inline(never)]
pub(super) fn with_key_index(e: El, a: &str, b: &str, i: usize) -> El {
    let mut digits = [0u8; 40];
    let mut buf = [0u8; 128];
    if let Some(num) = fmt_usize(&mut digits, i)
        && let Some(key) = stack_join(&mut buf, a, b, num)
    {
        return e.key(key);
    }
    with_key_index_heap(e, a, b, i)
}

/// Inputs required to wire `auto_fit_x` layout-width probing and build the fitted x-axis strip.
pub(super) struct AutoFitX<'a> {
    pub key: &'a str,
    pub labels: &'a [String],
    pub bands: usize,
    pub max_x_labels: Option<usize>,
    pub font: TextStyle,
    pub text_weak: Color,
}

#[cold]
#[inline(never)]
fn build_auto_fit_x_axis(cfg: &AutoFitX<'_>, placed: &[PlacedLabel]) -> El {
    let n = cfg.bands.max(1);
    let mut xs = row().key("x-axis").w_full().pt(4.0).a11y_hidden();
    if !placed.is_empty() {
        xs = xs.min_h(cfg.font.line_height);
    }
    let mut cursor = 0usize;
    for i in 0..cfg.bands {
        let mut slot = row().w_frac(1.0 / n as f32).min_w(0.0);
        if let Some(p) = placed.get(cursor).filter(|p| p.index == i) {
            cursor += 1;
            slot = match p.align {
                LabelAlign::Start => slot.justify_start(),
                LabelAlign::Center => slot.justify_center(),
                LabelAlign::End => slot.justify_end(),
            };
            if let Some(words) = cfg.labels.get(i) {
                let label = with_key_index(text(words.clone()), cfg.key, "-x-", i).font(cfg.font);
                slot = slot.child(label.color(cfg.text_weak).single_line().shrink_by(0.0));
            }
        }
        xs = xs.child(slot);
    }
    xs
}

/// Wires `auto_fit_x` plot-width probing and appends `plot` (plus the visible x-axis strip) to
/// `body`.
#[cold]
#[inline(never)]
pub(super) fn build_auto_fit_x(mut body: El, mut plot: El, cfg: AutoFitX<'_>) -> El {
    let hide_strip = cfg.max_x_labels == Some(0);
    let widths = if hide_strip { Rc::from([]) } else { measure_x_labels(cfg.labels, cfg.bands, cfg.font) };
    let width_claim = (cfg.bands > 1 && !hide_strip && widths.iter().any(Option::is_some)).then(|| {
        let pass = Rc::new(());
        let cell = plot_widths_slot().borrow_mut().claim_cell(cfg.key, &pass);
        (cell, pass)
    });
    let plot_width = width_claim.as_ref().and_then(|(c, _)| c.get());
    let placed = plan_x_labels(cfg.bands, &widths, plot_width, cfg.max_x_labels, X_LABEL_MIN_GAP);
    if let Some((width_cell, pass)) = width_claim {
        let rendered = placed.clone();
        let (bands, max_x) = (cfg.bands, cfg.max_x_labels);
        plot = plot.on_layout_any(move |rect, tx| {
            let _keep_alive = &pass;
            // Only a width change that moves the labels needs a rebuild.
            if !update_plot_width(&width_cell, rect[2])
                || plan_x_labels(bands, &widths, Some(rect[2]), max_x, X_LABEL_MIN_GAP) == rendered
            {
                tx.live_only();
            }
        });
    }
    body = body.child(plot);
    if !hide_strip {
        body = body.child(build_auto_fit_x_axis(&cfg, &placed));
    }
    body
}

#[cfg(test)]
mod tests {
    use super::{fmt_usize, stack_join};

    #[test]
    fn stack_join_and_fmt_usize_boundaries() {
        let mut buf = [0u8; 128];
        let mut digits = [0u8; 40];
        assert_eq!(fmt_usize(&mut digits, 0), Some("0"));
        assert_eq!(fmt_usize(&mut digits, usize::MAX), Some(usize::MAX.to_string().as_str()));
        assert_eq!(stack_join(&mut buf, "", "y-", "0"), Some("y-0"));

        let exact = "a".repeat(123);
        let joined = stack_join(&mut buf, &exact, "-plot", "");
        assert_eq!(joined, Some(format!("{exact}-plot").as_str()));
        assert_eq!(joined.map(str::len), Some(128));

        let over = "a".repeat(124);
        assert_eq!(stack_join(&mut buf, &over, "-plot", ""), None);
        assert_eq!(stack_join(&mut buf, "é", "-band-", "42"), Some("é-band-42"));
    }
}
