//! Effect slots (`El::effect`): places in the painter stream a compositor paints into.
use crate::El;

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
}

impl PartialEq for EffectSlot {
    // Bitwise, so a NaN-packed payload still lets a memoized row be reused.
    fn eq(&self, o: &Self) -> bool {
        self.bleed == o.bleed
            && self.backdrop == o.backdrop
            && self.applies_opacity == o.applies_opacity
            && self.data.map(f32::to_bits) == o.data.map(f32::to_bits)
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
        if mark != 0 || !self.vis.cold.is_empty() {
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
    /// fade or `El::dim`) is isolated in its own `Rgba16Float` layer so Rune applies the opacity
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
}
