//! Shared controls bar (`image-preview-controls`) and flanking row for [`super::Preview`] and
//! [`super::PreviewFrame`].

use rune::{Color, El, Icon, el, row, text};

use crate::{Button, IconButton, IconButtonVariant, Kit};

/// The preview's close button, which takes focus when it opens.
pub const CLOSE_KEY: &str = "image-preview-close";
/// The preview, which takes focus back when a press lands outside its controls.
pub const KEY: &str = "image-preview";
/// Default accessible name for [`super::Preview`] and [`super::PreviewFrame`] modal dialogs.
pub(super) const DEFAULT_LABEL: &str = "Preview";

/// Builds the shared modal dialog root (`KEY`) for [`super::Preview`] and
/// [`super::PreviewFrame`] with `role("dialog")`, an accessible `label` (defaulting to
/// [`DEFAULT_LABEL`]), and optional `focus_return`.
pub(super) fn root_el(label: Option<String>, focus_return: Option<String>) -> El {
    let mut root = el()
        .key(KEY)
        .role("dialog")
        .label(label.unwrap_or_else(|| DEFAULT_LABEL.to_owned()))
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .focusable(true)
        .no_focus_ring();
    if let Some(key) = focus_return {
        root = root.focus_return(key);
    }
    root
}

/// Flex-flow variant of [`root_el`] for [`super::Preview::build_auto`]: fills its parent pane
/// (`w_full`, `h_full`, `grow(1.0)`) without absolute positioning so it embeds inside flex rows,
/// columns and split panes.
pub(super) fn root_el_auto(label: Option<String>, focus_return: Option<String>) -> El {
    let mut root = el()
        .key(KEY)
        .role("dialog")
        .label(label.unwrap_or_else(|| DEFAULT_LABEL.to_owned()))
        .w_full()
        .h_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .clip_soft(0.0)
        .focusable(true)
        .no_focus_ring();
    if let Some(key) = focus_return {
        root = root.focus_return(key);
    }
    root
}

/// Points between the window's top and bottom edges and the body the preview lays out in.
const BAND: f32 = 44.0;
/// [`BAND`] grown by as much as the controls bar's tallest control grows with the kit's text
/// scale (its small button or its icon buttons), so the bar stays clear of the body.
pub(crate) fn band(k: &Kit) -> f32 {
    BAND + (k.text_size(24.0) - 24.0).max(k.icon_slot(crate::ControlSize::Regular, 0.0))
}
/// The body's padding and the controls row's bottom inset.
pub(super) const PAD: f32 = 12.0;
/// Points between the centred controls pill and its `leading` / `trailing` flanking elements.
pub(super) const CONTROLS_GAP: f32 = 8.0;

/// The − and + glyphs unless the app sets its own.
pub(super) fn default_icons(k: &Kit) -> [&'static Icon; 2] {
    [k.glyph.dash, &crate::glyphs::PLUS]
}

/// Bindings for the controls bar buttons (non-generic so bar construction compiles once).
pub(super) trait ControlsBind {
    fn zoom_out(&self, b: IconButton) -> IconButton { b }
    fn zoom_in(&self, b: IconButton) -> IconButton { b }
    fn fit(&self, b: Button) -> Button { b }
    fn close(&self, b: IconButton) -> IconButton;
}

/// Shared configuration for the bottom controls pill and its optional flanking elements.
#[derive(Default)]
pub(super) struct ControlsConfig {
    pub icons: Option<[&'static Icon; 2]>,
    pub zoom_labels: Option<[String; 3]>,
    pub close_label: Option<String>,
    pub controls: Option<rune::Transition>,
    pub leading: Option<El>,
    pub trailing: Option<El>,
    pub bar_fill: Option<Color>,
}

impl ControlsConfig {
    pub fn set_labels(
        &mut self,
        zoom_out: impl Into<String>,
        fit: impl Into<String>,
        zoom_in: impl Into<String>,
        close: impl Into<String>,
    ) {
        self.zoom_labels = Some([zoom_out.into(), fit.into(), zoom_in.into()]);
        self.close_label = Some(close.into());
    }

    pub fn set_close_label(&mut self, close: impl Into<String>) {
        self.close_label = Some(close.into());
    }

    /// Builds the bottom bar row pinned `PAD` points above the bottom edge. When `level` is
    /// `Some`, draws −, the level (which fits), +, a divider and close; when `None`, draws only
    /// the close button. `leading` and `trailing` flank the centred pill as separate elements at
    /// an 8-point gap and share `controls` transition while the pill stays centred in the window.
    pub fn build_row(self, level: Option<String>, k: &Kit, bind: &dyn ControlsBind) -> El {
        let izm = k.image_zoom_metrics();
        let fill = self.bar_fill.or(izm.preview_bar_fill).unwrap_or(k.c.layer_01);
        let mut bar = row()
            .key("image-preview-controls")
            .gap(2.0)
            .padding(2.0)
            .center_y()
            .radius(izm.bar_radius)
            .fill(fill)
            // Primary hit target without a press handler: stops clicks on the pill background,
            // gaps, and divider from dismissing the preview backdrop while keeping the bar a plain
            // non-focusable `group` (never an unnamed `button` with a spurious click action).
            .no_window_drag();
        if let Some(t) = self.controls {
            bar = bar.transition(t);
        }
        bar = crate::shadows(k, bar, &k.elevation.floating);

        let close_label = self.close_label.unwrap_or_else(|| rune::labels::label(rune::Label::Close));
        if let Some(level_text) = level {
            let [out, fit, into] = self.zoom_labels.unwrap_or_else(|| [
                rune::labels::label(rune::Label::ZoomOut),
                rune::labels::label(rune::Label::ZoomToFit),
                rune::labels::label(rune::Label::ZoomIn),
            ]);
            let glyphs = self.icons.unwrap_or_else(|| default_icons(k));
            let tnum = k.ty.ui.features("'tnum' 1");
            #[allow(deprecated)]
            let level_btn = bind
                .fit(
                    Button::new(fit.clone())
                        .variant(crate::ButtonVariant::GhostMuted)
                        .size(crate::ButtonSize::Small)
                        .help(fit)
                        .label_with(move |_, ink| text(level_text).font(tnum).color(ink)),
                )
                .build(k)
                .key("image-preview-zoom-level")
                // Three tabular digits + '%' and Small's 9 pt padding on each side.
                .min_w(k.text_size(68.0));
            bar = bar
                .child(
                    bind.zoom_out(IconButton::new(glyphs[0]).variant(IconButtonVariant::Ghost).label(out))
                        .build(k)
                        .key("image-preview-zoom-out"),
                )
                .child(level_btn)
                .child(
                    bind.zoom_in(IconButton::new(glyphs[1]).variant(IconButtonVariant::Ghost).label(into))
                        .build(k)
                        .key("image-preview-zoom-in"),
                )
                .child(el().key("image-preview-divider").size(1.0, k.text_size(16.0)).mx(2.0).fill(k.c.border_base));
        }

        bar = bar.child(
            bind.close(IconButton::new(k.glyph.close).variant(IconButtonVariant::Ghost).label(close_label))
                .build(k)
                .key(CLOSE_KEY)
                .autofocus(),
        );

        let flank = |slot: Option<El>| {
            slot.map(|mut e| {
                if let Some(t) = self.controls {
                    e = e.transition(t);
                }
                // Tight press-stopper wrapper: keeps presses on static badges (like a counter)
                // from falling through to the preview backdrop without overwriting any `on_press`
                // the caller attached to `e` and without exposing an unnamed wrapper `button` in
                // the accessibility tree.
                el().no_window_drag().child(e)
            })
        };
        let leading = flank(self.leading);
        let trailing = flank(self.trailing);
        if leading.is_none() && trailing.is_none() {
            return row().pin(Some(0.0), None, Some(0.0), Some(PAD)).justify_center().child(bar);
        }
        // Equal flex-basis-0 side slots keep the controls pill centred in the window regardless
        // of the widths (or presence) of `leading` and `trailing`, with each side sitting
        // `CONTROLS_GAP` (8 pt) from the pill.
        row()
            .pin(Some(0.0), None, Some(0.0), Some(PAD))
            .center_y()
            .gap(CONTROLS_GAP)
            .child(
                row()
                    .key("image-preview-leading")
                    .grow(1.0)
                    .min_w(0.0)
                    .justify_end()
                    .center_y()
                    .children(leading),
            )
            .child(bar)
            .child(
                row()
                    .key("image-preview-trailing")
                    .grow(1.0)
                    .min_w(0.0)
                    .justify_start()
                    .center_y()
                    .children(trailing),
            )
    }
}