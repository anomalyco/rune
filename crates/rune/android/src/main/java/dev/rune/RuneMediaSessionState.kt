package dev.rune

/** Android 13+ `MediaSession` extra keeping the previous-track slot empty while disabled. */
internal const val EXTRA_RESERVE_PREVIOUS =
    "android.media.playback.ALWAYS_RESERVE_SPACE_FOR.ACTION_SKIP_TO_PREVIOUS"

/** Android 13+ `MediaSession` extra keeping the next-track slot empty while disabled. */
internal const val EXTRA_RESERVE_NEXT =
    "android.media.playback.ALWAYS_RESERVE_SPACE_FOR.ACTION_SKIP_TO_NEXT"

/** Resolved Android custom action descriptor without `android.*` dependencies. */
internal data class RuneCustomActionSpec(
    val actionKey: String,
    val label: String,
    val iconResId: Int,
)

/** Custom action ready to publish into `PlaybackState`, including its boolean extras. */
internal data class RunePublishedCustomAction(
    val actionKey: String,
    val label: String,
    val iconResId: Int,
    val extras: Map<String, Boolean>,
)

/**
 * Returns the slot-reservation extras map with both keys always populated.
 *
 * Android SystemUI's `MediaTimeoutListener.areCustomActionsEqual` compares only keys present in
 * the previous action's `Bundle`, so omitting `false` entries would hide `false -> true` changes.
 */
internal fun reservedSlotExtras(
    reservePrevious: Boolean,
    reserveNext: Boolean,
): Map<String, Boolean> = linkedMapOf(
    EXTRA_RESERVE_PREVIOUS to reservePrevious,
    EXTRA_RESERVE_NEXT to reserveNext,
)

/**
 * Attaches the current slot-reservation flags to every custom action so Android SystemUI treats a
 * standalone `set_reserved_actions` change as a `PlaybackState` action change and rebuilds the
 * media panel buttons using the updated `MediaSession` extras.
 */
internal fun attachReservedSlotExtras(
    actions: List<RuneCustomActionSpec>,
    reservePrevious: Boolean,
    reserveNext: Boolean,
): List<RunePublishedCustomAction> {
    if (actions.isEmpty()) return emptyList()
    val extras = reservedSlotExtras(reservePrevious, reserveNext)
    return actions.map { spec ->
        RunePublishedCustomAction(
            actionKey = spec.actionKey,
            label = spec.label,
            iconResId = spec.iconResId,
            extras = extras,
        )
    }
}
