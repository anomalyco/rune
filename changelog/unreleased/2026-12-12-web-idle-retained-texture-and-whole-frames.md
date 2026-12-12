- **Web visible-idle VRAM reclamation and per-surface `whole_frames` opt-out.** Visible web
  canvases and islands now drive Rune's 10 s idle-rest and 30 s sustained active-trim lifecycle,
  releasing the partial-redraw `"last frame"` texture (and explicitly calling `GPUTexture.destroy()`
  on `wasm32` so browser GPU-process VRAM returns immediately instead of waiting for JS GC) with
  zero spurious `requestAnimationFrame` redraws. Added `App::whole_frames(bool)`,
  `WindowSpec::whole_frames(bool)`, `SharedWindowSpec::whole_frames(bool)`,
  `WebIsland::whole_frames(bool)`, and the `globalThis.RUNE_WHOLE_FRAMES` runtime override for
  surfaces that prefer drawing whole frames directly without retaining a `"last frame"` texture.
