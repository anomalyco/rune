//! The motion checker's finding kinds, one row each with its threshold and what it means.

/// One finding kind, its threshold and what it means. The checker reads its numbers from here.
pub struct Rule {
    pub kind: &'static str,
    pub threshold: f32,
    pub means: &'static str,
}

pub const RULES: &[Rule] = &[
    Rule { kind: "pop-in", threshold: 0.5, means: "mounts at or above this opacity, at full size, with no fade, growth or scale (and no ancestor transitioning)" },
    Rule { kind: "pop-out", threshold: 0.5, means: "unmounts at or above this opacity: it vanished instead of leaving" },
    Rule { kind: "cut-exit", threshold: 0.05, means: "unmounts above this opacity, below pop-out's: a fade cut short" },
    Rule { kind: "bad-handover", threshold: 2.0, means: "a recorded matched handover whose target was not born on the same frame, within this many pt of the source's last drawn rect, or at its opacity" },
    Rule { kind: "jump", threshold: 2.0, means: "an edge moves at least this many pt in one frame between still frames, where it shows (its visible part, or what it holds that shows, moves with it, or it brings what it holds into view with no input)" },
    Rule { kind: "step-snap", threshold: 3.0, means: "a visible edge steps at least this many pt in one frame from rest with no user input, even when followed by settle frames" },
    Rule { kind: "excursion", threshold: 2.0, means: "a visible element's screen-space vertical center travels out and back by at least this many pt within 2 s with no user input (total variation minus net displacement)" },
    Rule { kind: "ink-overlap", threshold: 0.15, means: "two non-ancestor visible ink leaves not sharing a MotionIntent::COMPOSITE ancestor overlap by more than this share of the smaller leaf" },
    Rule { kind: "scroll-fight", threshold: 2.0, means: "a pinned scroll's offset moves against its content extent or reverses by at least this many pt within 0.5 s with no user scroll" },
    Rule { kind: "pinned-tail-jitter", threshold: 0.75, means: "a constant-height visible element under a pinned scroll or an anchored sticky header drifted or lurched out-and-back by at least this many device px while scrolling" },
    Rule { kind: "fold-header-overlap", threshold: 0.5, means: "lifted body content inside a collapsing fold peeked above its held sticky header or collided with it without opaque occlusion" },
    Rule { kind: "transient-dwell", threshold: 0.12, means: "a visible element or its words appear and vanish or change again in under this many seconds with no user input" },
    Rule { kind: "invariant", threshold: 0.0, means: "a declarative motion invariant supplied by the app failed on one or more frames" },
    Rule { kind: "offset-jump", threshold: 2.0, means: "a jump of a scroll's content: every row in it moved by the same delta in one frame" },
    Rule { kind: "appear-then-jump", threshold: 2.0, means: "mounts, then moves at least this many pt on its next frame" },
    Rule { kind: "jerk", threshold: 10.0, means: "a moving edge's per-frame step changes by more than this many pt from one frame to the next" },
    Rule { kind: "stop-start", threshold: 3.0, means: "a travelling edge rests (under 0.5 s) and sets off again the same way this many times in 2 s, with no input but data arriving: it moves in kicks, not one glide" },
    Rule { kind: "reversal", threshold: 1.0, means: "a travelling edge heads this many pt the wrong way and turns back, with no input mid-flight (one monotonic path)" },
    Rule { kind: "overshoot", threshold: 1.0, means: "passes where it comes to rest by this many pt (bounce 0)" },
    Rule { kind: "jiggle", threshold: 1.0, means: "an edge reverses twice or more within one motion, over at least this many pt" },
    Rule { kind: "pixel-jitter", threshold: 0.25, means: "a stationary element's painted box or glyph quads shifted while its unsnapped exact rect held still, or its exact rect jittered out and back by at least this many device px" },
    Rule { kind: "text-swap", threshold: 0.5, means: "a text element's words change in one frame at or above this opacity, with no roll or crossfade (streaming text excepted)" },
    Rule { kind: "fade-snap", threshold: 0.5, means: "a mounted element's opacity steps by at least this in one frame: it blinks on or off instead of fading" },
    Rule { kind: "flicker", threshold: 0.3, means: "opacity dips by at least this much and comes back within 0.3 s, or an element vanishes and comes back at its place" },
    Rule { kind: "faint", threshold: 0.25, means: "geometry checks skip frames fainter than this opacity: a row fading out can't be seen to lurch" },
    Rule { kind: "load-motion", threshold: 1.0, means: "a row that loaded with the view moves or fades by more than this after its first frame (no animation on load)" },
    Rule { kind: "never-settles", threshold: 0.05, means: "still changing by more than this in the last half second of the run, long after the last input (loops excepted)" },
    Rule { kind: "loop-jump", threshold: 0.03, means: "a loop's phase steps this many periods off its usual step in one frame: it restarted or skipped (a remount, or a new loop where one was running)" },
    Rule { kind: "wakes-after-end", threshold: 1.0, means: "still asking for frames this many seconds after the cell's motion ended (a run that finished)" },
    Rule { kind: "lands-unseen", threshold: 40.0, means: "travels at least this many pt in plain view, then its clip cuts it from view in one frame where it rests: it flew somewhere you can't see" },
    Rule { kind: "remount", threshold: 2.0, means: "words start leaving while the same words mount elsewhere within this many frames: one thing fades out at its old place as its copy fades in (its row lost its key)" },
    Rule { kind: "unpinned", threshold: 2.0, means: "a scroll pinned to its end has its content's bottom this many pt below the viewport with no input since: it stopped following" },
    Rule { kind: "scroll-commit", threshold: 0.25, means: "the app ran its view (its `poll`, a handler or a layout read) on 6 or more of a scroll's frames and at least this share of them: a scroll needs no commit, so each one is a frame's whole view rebuilt mid-gesture" },
    Rule { kind: "snap", threshold: 1.0, means: "a painted property steps by at least this in one frame between frames that hold still, with no input, `Tx::instant` commit or mark asking for it: a colour by OKLab ΔE 0.08 (weighted by the area that shows and its opacity), a corner by 3 pt, a blur by 2 pt, a border by 1 pt, a new image, or two surfaces trading places (z-order). `(pixels)`: a region of the composited window, where no element changed" },
    Rule { kind: "flash", threshold: 0.5, means: "a painted property (or a region of the window) steps out by at least this and comes at least halfway back within 0.4 s, or drifts out and snaps back: a surface that drops out for a frame, or blinks before what replaces it fades in" },
    Rule { kind: "changes-twice", threshold: 0.25, means: "a painted property (or region) changes, rests from 2 frames to this many seconds, then carries on the same way with no input between: one change landed as two" },
    Rule { kind: "twice", threshold: 0.0, means: "two siblings share one key (Rune's `#dup`), so one thing shows twice, as an optimistic copy beside the server's" },
];

pub fn rule(kind: &str) -> f32 {
    RULES.iter().find(|r| r.kind == kind).map_or(f32::INFINITY, |r| r.threshold)
}
