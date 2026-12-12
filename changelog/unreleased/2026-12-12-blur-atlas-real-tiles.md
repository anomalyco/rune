---
type: perf
---

Batch real photo-grid tiles with non-plain children (rounded clips, group opacity, `drop_shadow`, cutouts, masks, and hoisted `Transition::scale`) onto `BlurAtlas`, keep `AtlasPage::texture` as an immutable sharp capture cache with inline Direct-V and Reduced composite shaders, validate `BlurAtlasPipelines` under `Feature::LayerBlur`'s breaker with own-target blur fallback, and pre-size Frame-1 presence-blur cohorts with a `1.25×` shrink bound.