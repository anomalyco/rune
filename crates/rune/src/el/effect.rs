//! Effect slots (`El::effect`): places in the painter stream a compositor paints into.
use crate::{Color, El};

/// Fallback fill and border painted in an effect slot's place when no GPU compositor can run
/// (`El::effect_fallback`, `El::effect_fallback_border`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct EffectFallback {
    /// Straight linear fallback fill colour (`Color::TRANSPARENT` draws no fill).
    pub fill: Color,
    /// Fallback border width in points (`0.0` draws no border).
    pub border_width: f32,
    /// Straight linear fallback border colour (`Color::TRANSPARENT` draws no border).
    pub border_color: Color,
}

/// An effect slot's settings (`El::effect` and its builders).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct EffectSlot {
    /// Points past the rect the compositor may paint (`El::effect_bleed`).
    pub bleed: f32,
    /// Asks for a backdrop copy (`El::effect_backdrop`).
    pub backdrop: bool,
    /// The compositor applies `EffectSite::opacity` itself (`El::effect_applies_opacity`).
    pub applies_opacity: bool,
    /// The app's payload (`El::effect_data`).
    pub data: [f32; 4],
    /// Optional fallback paint for CPU painters that cannot run `Compositor::render`.
    pub fallback: Option<EffectFallback>,
}

impl PartialEq for EffectSlot {
    // Bitwise, so a NaN-packed payload still lets a memoized row be reused.
    fn eq(&self, o: &Self) -> bool {
        self.bleed == o.bleed
            && self.backdrop == o.backdrop
            && self.applies_opacity == o.applies_opacity
            && self.data.map(f32::to_bits) == o.data.map(f32::to_bits)
            && self.fallback == o.fallback
    }
}

impl El {
    /// Makes this element an effect slot for a compositor, tagged `mark`. It draws nothing
    /// itself but keeps its place in the painter stream with its rect, clip, rounded clip and
    /// enclosing isolated layer (opacity, blur, dissolve), so a compositor can paint its own
    /// pass there. See `Renderer::draw_with` and the pattern on `compose::Compositor`.
    ///
    /// The hook gets the slot as an `EffectSite`: `mark` says which slot it is and `data`
    /// carries [`Self::effect_data`]. Give each slot that can be on screen at once its own mark,
    /// such as one per page, so an outgoing slot and its replacement keep separate resources:
    ///
    /// ```
    /// # use rune::{Transition, effect};
    /// # const HUD_BASE: u32 = 100;
    /// # struct Page { id: u32, wave_id: u32, phase: f32 }
    /// # let page = Page { id: 1, wave_id: 2, phase: 0.5 };
    /// # let _ =
    /// effect(HUD_BASE + page.id).effect_data([page.wave_id as f32, page.phase, 0.0, 0.0])
    ///     .key(page.id.to_string()).transition(Transition::opacity())
    /// # ;
    /// ```
    ///
    /// The slot is where the element is presented: `El::scale`, `El::offset`, `live_scale`,
    /// and a transition's scale and offset while it enters or leaves move and scale its rect,
    /// and set `EffectSite::scale` (device pixels per point). A partial opacity, including an
    /// enter or exit fade, puts the slot in its own isolated layer that applies it. Rotation is
    /// not in the slot's record: under `El::rotate` the slot draws upright inside a turned
    /// isolated layer (`EffectSite::in_layer`), and Rune turns what the hook painted.
    pub fn effect(mut self, mark: u32) -> Self {
        rune_render::layers::register_layer_effects();
        if mark != 0 || self.vis.cold.mark != 0 {
            self.vis.cold_mut().mark = mark;
        }
        self.vis.cold_mut().effect.get_or_insert_with(EffectSlot::default);
        self
    }
    /// Points past the rect an effect slot may paint (a glow's reach). Grows the bounds of an
    /// enclosing isolated layer; the clip still applies.
    pub fn effect_bleed(mut self, pt: f32) -> Self {
        self.vis.cold_mut().effect.get_or_insert_with(EffectSlot::default).bleed = pt.max(0.0);
        self
    }
    /// Request a backdrop copy up to this effect slot (`EffectSite::backdrop`) when drawn with
    /// `Renderer::draw_with`, `Renderer::draw_with_backdrop`, or `Renderer::encode_layers_with`.
    /// Ordinary slots (`false`, the default) stay inside the open render pass with no copy.
    /// A target without `COPY_SRC` usage can't be copied: the slot draws in the open pass with `backdrop == None`.
    ///
    /// Inside an isolated layer — including a fading ancestor (`opacity < 1`, such as an ancestor
    /// playing the default enter/exit fade), `El::group_opacity`, `El::blur`, `El::rotate`, or
    /// `El::cutout_circle` — the backdrop is what that layer has drawn so far, not the window
    /// behind it (matching CSS's Backdrop Root and [`El::backdrop_blur`](Self::backdrop_blur)).
    /// A self-fading slot also isolates into its own layer by default unless
    /// [`El::effect_applies_opacity(true)`](Self::effect_applies_opacity) is set.
    pub fn effect_backdrop(mut self, on: bool) -> Self {
        self.vis.cold_mut().effect.get_or_insert_with(EffectSlot::default).backdrop = on;
        self
    }
    /// Tell Rune that this effect slot's compositor applies `EffectSite::opacity` (and
    /// `compose::EffectSlot::opacity`) itself, instead of relying on Rune to wrap a self-fading
    /// slot in an isolated layer.
    ///
    /// Default is `false`: a slot whose own opacity is below `1.0` (including an enter or exit
    /// fade or `El::dim`) is isolated in its own offscreen layer (`Renderer::layer_format`) so Rune applies the opacity
    /// automatically (`EffectSite::opacity` stays `1.0`). When `true`, the slot's own opacity
    /// fade skips that isolation and passes the opacity on `EffectSite::opacity` and
    /// `compose::EffectSlot::opacity`. Combined with [`El::effect_backdrop(true)`](Self::effect_backdrop),
    /// the slot is emitted ahead of the element's own opacity-only layer (and ahead of its own
    /// fill, border and shadows, punching an outer-shadow hole like [`El::backdrop_blur`](Self::backdrop_blur)),
    /// so glass surfaces keep sampling the real backdrop throughout enter and exit fades while
    /// fading ancestors still form Backdrop Roots.
    /// Makes the element an effect slot if it isn't one yet (tag 0 unless `El::effect` sets one).
    pub fn effect_applies_opacity(mut self, on: bool) -> Self {
        self.vis.cold_mut().effect.get_or_insert_with(EffectSlot::default).applies_opacity = on;
        self
    }
    /// Four floats this effect slot hands its compositor as `EffectSite::data`, such as which
    /// snapshot of data to draw, a seed or a phase. They travel bit for bit in the slot's
    /// record, so `f32::from_bits` round-trips a 32-bit id. A removed element keeps the payload
    /// it was last built with through its exit transition, with no bookkeeping in the app.
    /// Makes the element an effect slot if it isn't one yet (tag 0 unless `El::effect` sets one).
    pub fn effect_data(mut self, data: [f32; 4]) -> Self {
        self.vis.cold_mut().effect.get_or_insert_with(EffectSlot::default).data = data;
        self
    }
    /// Sets the fallback fill painted in this effect slot's place whenever a renderer cannot run
    /// a GPU compositor — including the web CPU 2D canvas (browsers without WebGPU or hardware
    /// WebGL2), degraded CPU-first frames while the GPU starts up, CPU overlays, and
    /// `Tx::capture_subtree`. The fallback honours the slot's rect, corner radii (including
    /// `El::continuous_corners`), horizontal `El::slant`, clip, rounded clip, soft edge fade,
    /// and opacity (including `El::effect_applies_opacity`).
    ///
    /// Ignored on the GPU path (`Renderer::draw` / `Renderer::draw_with`), so transparent areas
    /// of a compositor's shader output never show the fallback underneath. When a compositor is
    /// registered under CPU-first startup, the slot still reports `NeedsGpu::Effect` so hardware
    /// GPU hand-over proceeds and replaces the fallback once ready.
    ///
    /// Combine with [`Self::effect_fallback_border`] to also stroke a fallback border.
    /// Makes the element an effect slot if it isn't one yet (tag 0 unless `El::effect` sets one).
    ///
    /// ```
    /// use rune::{Color, effect, oklch};
    /// const BUTTON_FX: u32 = 1;
    /// let slot = effect(BUTTON_FX)
    ///     .radius(12.0)
    ///     .effect_fallback(oklch(0.55, 0.2, 260.0))
    ///     .effect_fallback_border(1.0, Color::WHITE.alpha(0.25));
    /// # let _ = slot;
    /// ```
    pub fn effect_fallback(mut self, fill: Color) -> Self {
        let slot = self.vis.cold_mut().effect.get_or_insert_with(EffectSlot::default);
        slot.fallback.get_or_insert_with(EffectFallback::default).fill = fill;
        self
    }
    /// Sets the fallback border (`width` in points, snapped to device pixels like [`Self::border`])
    /// painted in this effect slot's place whenever a renderer cannot run a GPU compositor. May be
    /// used alone (transparent fill) or chained with [`Self::effect_fallback`] in either order.
    /// Ignored on the GPU path. Non-finite or negative widths clamp to `0.0`.
    /// Makes the element an effect slot if it isn't one yet (tag 0 unless `El::effect` sets one).
    pub fn effect_fallback_border(mut self, width: f32, color: Color) -> Self {
        let slot = self.vis.cold_mut().effect.get_or_insert_with(EffectSlot::default);
        let fb = slot.fallback.get_or_insert_with(EffectFallback::default);
        fb.border_width = if width.is_finite() { width.max(0.0) } else { 0.0 };
        fb.border_color = color;
        self
    }
    /// Applies a non-generic effect decorator (`fn(El) -> El`) to this element without generic
    /// monomorphization, so lazily loaded GPU effect modules can configure `El::effect` slots,
    /// data payloads, shaders, or fallbacks through a plain function pointer.
    #[inline]
    pub fn fx_dyn(self, f: fn(El) -> El) -> El {
        f(self)
    }
}
