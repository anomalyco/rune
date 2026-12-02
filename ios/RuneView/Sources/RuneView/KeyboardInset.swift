import CoreGraphics

/// Pure geometry helpers for translating UIKit keyboard frames into Rune's bottom keyboard inset.
public enum RuneKeyboardInset {
    /// Computes how many points of the bottom of `viewFrameInScreen` are covered by
    /// `keyboardEndFrame` (both in screen coordinates). Returns `0` when non-overlapping or
    /// non-finite.
    public static func overlapPoints(
        viewFrameInScreen: CGRect,
        keyboardEndFrame: CGRect
    ) -> CGFloat {
        guard
            viewFrameInScreen.width.isFinite,
            viewFrameInScreen.height.isFinite,
            viewFrameInScreen.height > 0,
            keyboardEndFrame.width.isFinite,
            keyboardEndFrame.height.isFinite,
            keyboardEndFrame.height > 0
        else {
            return 0
        }

        let intersection = viewFrameInScreen.intersection(keyboardEndFrame)
        guard !intersection.isNull, !intersection.isEmpty else {
            return 0
        }

        let overlap = viewFrameInScreen.maxY - intersection.minY
        guard overlap.isFinite, overlap > 0 else {
            return 0
        }
        return min(overlap, viewFrameInScreen.height)
    }
}
