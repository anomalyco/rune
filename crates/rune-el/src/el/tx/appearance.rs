//! `Tx`'s asks of how the window draws and shapes text: blending, rewind recording, glyph
//! smoothing, font families and faces, and text prepared ahead of a view.

use crate::Tx;

impl Tx {
    /// Switch this window between linear and sRGB (gamma-space) blending from the next frame,
    /// as if it had launched with `App::srgb_blend(enabled)`: a canvas can follow the document
    /// it shows. The window reconfigures its surface and rebuilds its renderer's pipelines once,
    /// on the frame that switches; asking for the mode it already has costs nothing. A
    /// `Compositor` sees the new `Frame::format` and `Frame::srgb_blend` on that frame.
    /// Windows, overlays, the web canvas and headless runs all follow.
    pub fn set_srgb_blend(&mut self, enabled: bool) {
        self.cold_mut().srgb_blend = Some(enabled);
    }

    /// Switch this window's wide-color drawable depth between
    /// [`WideColorDepth::Float16`](crate::WideColorDepth::Float16) (8 bytes/px, full EDR/HDR) and
    /// [`WideColorDepth::Compact`](crate::WideColorDepth::Compact) (4 bytes/px `BGR10_XR*` on
    /// opaque native Metal `Apple3+` windows) from the next frame, reconfiguring the surface
    /// before acquiring the next drawable so no undefined frame is ever presented. No-op when the
    /// window is already in `depth`, is not wide-color, is transparent, or runs off native Metal.
    pub fn set_wide_color_depth(&mut self, depth: crate::WideColorDepth) {
        self.cold_mut().wide_color_depth = Some(depth);
    }

    /// Pause (`true`) or resume (`false`) every animated image (`GIF`, `WebP`, `APNG`) drawn in
    /// this window, without rebuilding the view or attaching per-image
    /// [`AnimationControl`](crate::AnimationControl) handles.
    ///
    /// Unpaused (`false`) by default. Pair with [`App::on_focus`](crate::App::on_focus) or
    /// [`App::on_visibility`](crate::App::on_visibility) to stop scheduling image animation frame
    /// wakes while the window is unfocused or occluded:
    ///
    /// ```
    /// # use rune::{App, AppSpec, el};
    /// # let spec = AppSpec::new("Demo", (320.0, 200.0), || (), |_, _| el());
    /// let _app = App::new(spec)
    ///     .on_focus(|_, focused, tx| tx.set_animated_images_paused(!focused));
    /// ```
    ///
    /// While paused, visible animated images (both uncontrolled [`Image::pixels`](crate::Image::pixels)
    /// views and playing [`Image::controlled`](crate::Image::controlled) views, including inline
    /// pill images) hold their currently displayed frame with zero frame-advance timer wakes or
    /// background stream prefetches, and newly inserted animated images start held on their first
    /// frame. Resuming continues smoothly from each held frame without fast-forwarding across the
    /// paused interval. Per-image [`AnimationControl::pause`](crate::AnimationControl::pause)
    /// state remains independent, so resuming the window never unpauses an individually paused
    /// image. Asking for the state already active is a no-op; if multiple handlers call this in
    /// one turn, the latest call wins.
    pub fn set_animated_images_paused(&mut self, paused: bool) {
        self.cold_mut().animated_images_paused = Some(paused);
    }

    /// Record this window's presented frames into `rewind` from the next frame, or stop with
    /// `None` (see [`crate::rewind`]). Nothing records until a handler asks.
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    pub fn record_rewind(&mut self, rewind: Option<&crate::rewind::Rewind>) {
        self.cold_mut().rewind = Some(rewind.cloned());
    }

    /// Rasterise and place this window's glyphs in `mode` from the next frame, as if it had
    /// launched with `App::font_smoothing(mode)`; glyphs are rasterised again for the new mode
    /// (each mode's stay cached). Blending is separate ([`Self::set_srgb_blend`]).
    pub fn set_font_smoothing(&mut self, mode: crate::text::FontSmoothing) {
        self.cold_mut().font_smoothing = Some(mode);
    }

    /// Overrides the numeric text raster tuning (dilation weight, coverage gamma, and DirectWrite
    /// contrast) layered on top of this window's [`FontSmoothing`](crate::text::FontSmoothing)
    /// mode from the next frame. Pass [`TextTuning::DEFAULT`](crate::text::TextTuning::DEFAULT)
    /// to restore the mode's built-in values.
    pub fn set_text_tuning(&mut self, tuning: crate::text::TextTuning) {
        self.cold_mut().text_tuning = Some(tuning);
    }

    /// Put `sans` and `mono` (CSS family lists, as `App::families` takes them) behind the
    /// `Family::Sans` and `Family::Mono` slots of every window and overlay, from the next
    /// frame, and of those opened later: a font picker. Each window drops what it shaped and measured in the old families
    /// (memoized subtrees included), lays out again and draws one frame. A family that isn't
    /// registered or installed falls back as it would at launch. Asking for the families the
    /// slots already hold costs nothing. [`rune::text::measure`](crate::text::measure) follows
    /// too, and caches of measured sizes can key on [`rune::text::font_epoch`](crate::text::font_epoch). Tests that switch families
    /// on parallel threads isolate `measure` with [`rune::text::with_families`](crate::text::with_families).
    pub fn set_font_families(&mut self, sans: impl Into<String>, mono: impl Into<String>) {
        self.cold_mut().font_families = Some((sans.into(), mono.into()));
    }

    /// Sets or clears the opt-in preferred colour emoji font family (or comma-separated CSS family
    /// list) for every window and overlay on this thread, and for windows opened later, as
    /// [`App::emoji_family`](crate::App::emoji_family) does at launch.
    ///
    /// Precedence for emoji graphemes is: this explicit `emoji_family` first, then any colour
    /// emoji font explicitly named in the active family stack (`AppSpec::families`,
    /// [`Self::set_font_families`], or `Family::Named`), then the lazily loaded system emoji
    /// font, then the active text stack. Pass `None` or an empty / whitespace-only string to clear
    /// the override and restore default emoji fallback. Asking for the value already active costs
    /// nothing; changing it drops shaped layouts, rebuilds memoized subtrees, updates
    /// [`rune::text::measure`](crate::text::measure), and advances
    /// [`rune::text::font_epoch`](crate::text::font_epoch).
    ///
    /// ```
    /// # use rune::Tx;
    /// # let mut tx = Tx::default();
    /// tx.set_emoji_family(Some("Twemoji"));
    /// tx.set_emoji_family(None);
    /// ```
    pub fn set_emoji_family(&mut self, family: Option<&str>) {
        self.cold_mut().emoji_family = Some(crate::text::normalize_emoji_family(family));
    }

    /// Sets or clears a per-script fallback font family (or comma-separated CSS family list) for
    /// ISO 15924 `script` across every window and overlay on this thread, and updates
    /// [`rune::text::measure`](crate::text::measure) and
    /// [`rune::text::font_epoch`](crate::text::font_epoch).
    pub fn set_script_fallback(&mut self, script: impl Into<crate::ScriptTag>, family: Option<&str>) {
        let tag = script.into();
        let normalized = family.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        self.cold_mut().script_fallback_updates.push((tag, normalized));
    }

    /// Replaces the entire per-script fallback font map across every window and overlay on this
    /// thread (pass an empty iterator to clear all per-script fallbacks).
    pub fn set_script_fallbacks<S, F>(&mut self, entries: impl IntoIterator<Item = (S, F)>)
    where
        S: Into<crate::ScriptTag>,
        F: AsRef<str>,
    {
        let cold = self.cold_mut();
        cold.script_fallback_updates.clear();
        cold.script_fallbacks = Some(crate::text::build_script_map(entries));
    }

    /// Sets (or clears when `css` parses to no features) the default OpenType features for
    /// `family` across every window and overlay on this thread, invalidating shaped layouts and
    /// updating [`rune::text::measure`](crate::text::measure) and
    /// [`rune::text::font_epoch`](crate::text::font_epoch).
    ///
    /// Features apply **only** to runs shaped with a face of `family`, layered under explicit
    /// `TextStyle::features`, `El::font_features`, and `SpanStyle` features, so stylistic sets
    /// never leak onto fallback fonts or a user-selected system font.
    pub fn set_family_features(&mut self, family: impl AsRef<str>, css: impl AsRef<str>) {
        let feats = crate::text::parse_css_features(css.as_ref());
        self.set_family_feature_list(family, feats);
    }

    /// Sets (or clears when `features` is empty) the default OpenType `(tag, value)` features for
    /// `family` across every window and overlay on this thread.
    pub fn set_family_feature_list(
        &mut self,
        family: impl AsRef<str>,
        features: impl IntoIterator<Item = ([u8; 4], u16)>,
    ) {
        if let Some(key) = crate::text::normalize_family_feature_key(family.as_ref()) {
            let feats = crate::text::normalize_feature_list(features);
            self.cold_mut().family_feature_updates.push((key, feats));
        }
    }

    /// Clears any default OpenType features registered for `family` across every window and
    /// overlay on this thread.
    pub fn clear_family_features(&mut self, family: impl AsRef<str>) {
        self.set_family_feature_list(family, std::iter::empty());
    }

    /// Sets (or clears when `factor` is `1.0`, non-positive, or non-finite) a per-family size
    /// adjustment multiplier (CSS `@font-face { size-adjust }`) across every window and overlay on
    /// this thread. Glyphs from `family` (including the colour emoji font) draw and advance at
    /// `factor` × the run's font size while the line box keeps the run's own metrics.
    pub fn set_family_size_adjust(&mut self, family: impl AsRef<str>, factor: f32) {
        if let Some(key) = crate::text::normalize_family_feature_key(family.as_ref()) {
            let norm = crate::text::normalize_family_size_adjust(factor);
            self.cold_mut().family_size_adjust_updates.push((key, norm));
        }
    }

    /// Clears any per-family size adjustment registered for `family` across every window and
    /// overlay on this thread.
    pub fn clear_family_size_adjust(&mut self, family: impl AsRef<str>) {
        if let Some(key) = crate::text::normalize_family_feature_key(family.as_ref()) {
            self.cold_mut().family_size_adjust_updates.push((key, None));
        }
    }

    /// Registers font bytes (TTF, OTF, TTC, or variable font) into the process-wide font
    /// collection at runtime, returning the registered family names in registration order.
    ///
    /// Pass bytes loaded off the UI thread (or embedded bytes); never read font files on the UI
    /// thread. Select a returned family with [`Self::set_font_families`] or
    /// [`Family::Named`](crate::Family::Named). Every window, overlay, and
    /// [`rune::text::measure`](crate::text::measure) picks up the new faces, and caches keyed on
    /// [`rune::text::font_epoch`](crate::text::font_epoch) invalidate automatically.
    ///
    /// Empty slices, blobs larger than 64 MiB, and unrecognised font data are ignored and return
    /// an empty list. Registering bytes that are already registered returns their family names
    /// without duplicating data or triggering a relayout (requires initialized host hooks; no-op before `App`/`Runtime` or `rune::ensure_el_hooks`).
    ///
    /// ```
    /// # use rune::Tx;
    /// # let mut tx = Tx::default();
    /// # let bytes: Vec<u8> = Vec::new();
    /// let families = tx.add_font(bytes);
    /// if let Some(family) = families.first() {
    ///     tx.set_font_families(family, "ui-monospace");
    /// }
    /// ```
    pub fn add_font(&mut self, bytes: impl Into<std::sync::Arc<[u8]>>) -> Vec<String> {
        let (families, added) = crate::hooks::add_font_checked(bytes.into());
        if added { self.cold_mut().fonts_added = true; }
        families
    }

    /// Registers static embedded font bytes (`&'static [u8]`) into the process-wide font
    /// collection at runtime with zero heap copy for raw SFNT (TTF, OTF, TTC, or variable font)
    /// slices, returning the registered family names in registration order.
    ///
    /// Identical to [`Self::add_font`], but wraps raw SFNT `&'static [u8]` slices directly
    /// without copying bytes into a heap `Arc<[u8]>`. WOFF2 slices are still decoded on demand
    /// when WOFF2 support is enabled. Duplicate slices deduplicate without rehashing raw SFNT
    /// bytes, invalidating layouts, or advancing [`rune::text::font_epoch`](crate::text::font_epoch).
    pub fn add_static_font(&mut self, bytes: &'static [u8]) -> Vec<String> {
        let (families, added) = crate::hooks::add_static_font_checked(bytes);
        if added { self.cold_mut().fonts_added = true; }
        families
    }

    /// Like [`Self::add_font`], applying a [`FontFace`](crate::FontFace) descriptor such as CSS
    /// `@font-face { unicode-range }`. Faces with non-empty Unicode ranges register additively so
    /// multiple builds or subsets of one family split code points by range regardless of
    /// registration order.
    pub fn add_font_with(
        &mut self,
        bytes: impl Into<std::sync::Arc<[u8]>>,
        face: crate::text::FontFace,
    ) -> Vec<String> {
        let (families, added) = crate::hooks::add_font_with_checked(bytes.into(), face);
        if added { self.cold_mut().fonts_added = true; }
        families
    }

    /// Zero-copy static-slice counterpart of [`Self::add_font_with`].
    pub fn add_static_font_with(
        &mut self,
        bytes: &'static [u8],
        face: crate::text::FontFace,
    ) -> Vec<String> {
        let (families, added) = crate::hooks::add_static_font_with_checked(bytes, face);
        if added { self.cold_mut().fonts_added = true; }
        families
    }

    /// Shapes and breaks the text of `view` into the window's layout cache in its next idle turn,
    /// laid out as the window would lay it out (at its own size, or at `size` in points), without
    /// mounting it: nothing draws, hits, animates or is announced, and no handler runs. A view shown
    /// later with the same texts at the same widths finds them laid out. For the most it from the
    /// window's own root, as the next frame will lay it out (the session under a resting pointer
    /// shown where the open one is). Prepared layouts no view holds are kept to about 1 MiB by the
    /// cache's own count, oldest out first, and all go at the window's next rest. One request is
    /// held, the latest, for the window whose state `view` reads; it never runs on a turn with
    /// input waiting, and an idle window wakes for it no more once it ran.
    pub fn prepare_text<S: 'static>(&mut self, view: fn(&S, &mut crate::Cx<S>) -> crate::El, size: Option<(f32, f32)>) {
        PREPARE.with_borrow_mut(|a| *a = Some((PreparedSlot::Typed(Box::new(view)), size)));
    }

    /// [`Self::prepare_text`] delivering the active window's state via
    /// [`StateRef`](crate::StateRef) and an erased [`Cx<()>`](crate::Cx) so non-generic handlers
    /// can warm text layouts without naming `S`.
    ///
    /// Shares the single latest-wins thread-local slot with [`Self::prepare_text`]. Call
    /// [`StateRef::cast`](crate::StateRef::cast) inside `view` (returning an empty
    /// [`el()`](crate::el) on `None`) if multiple windows with different state types share the
    /// thread or a playground stage may have been dropped.
    pub fn prepare_text_erased(
        &mut self,
        view: impl Fn(crate::states::StateRef<'_>, &mut crate::Cx<()>) -> crate::El + 'static,
        size: Option<(f32, f32)>,
    ) {
        PREPARE.with_borrow_mut(|a| *a = Some((PreparedSlot::Erased(Box::new(view)), size)));
    }

    /// Takes `prepare_text`'s or `prepare_text_erased`'s request if it applies to state `S`.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn take_prepared<S: 'static>() -> Option<(PreparedRequest<S>, Option<(f32, f32)>)> {
        if !Self::prepare_owed::<S>() { return None; }
        let (slot, size) = PREPARE.with_borrow_mut(Option::take)?;
        let req = match slot {
            PreparedSlot::Typed(view) => {
                PreparedRequest::Typed(*view.downcast::<fn(&S, &mut crate::Cx<S>) -> crate::El>().ok()?)
            }
            PreparedSlot::Erased(view) => PreparedRequest::Erased(view),
        };
        Some((req, size))
    }

    /// Whether `prepare_text` or `prepare_text_erased` holds a request for a window of state `S`.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn prepare_owed<S: 'static>() -> bool {
        PREPARE.with_borrow(|a| {
            a.as_ref().is_some_and(|(slot, _)| match slot {
                PreparedSlot::Typed(view) => view.is::<fn(&S, &mut crate::Cx<S>) -> crate::El>(),
                PreparedSlot::Erased(_) => true,
            })
        })
    }
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub type ErasedPrepareFn =
    Box<dyn Fn(crate::states::StateRef<'_>, &mut crate::Cx<()>) -> crate::El>;

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub enum PreparedRequest<S: 'static> {
    Typed(fn(&S, &mut crate::Cx<S>) -> crate::El),
    Erased(ErasedPrepareFn),
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
enum PreparedSlot {
    Typed(Box<dyn std::any::Any>),
    Erased(ErasedPrepareFn),
}

rune_core::tls::thread_local! {
    /// `Tx::prepare_text` / `Tx::prepare_text_erased`'s latest request on this thread and its size
    /// in points if not the window's.
    #[allow(clippy::type_complexity)]
    static PREPARE: std::cell::RefCell<Option<(PreparedSlot, Option<(f32, f32)>)>> = const { std::cell::RefCell::new(None) };
}
