package dev.rune

private fun assertTrue(condition: Boolean, message: () -> String) {
    if (!condition) {
        throw AssertionError(message())
    }
}

private fun <T> assertEq(actual: T, expected: T, label: String) {
    if (actual != expected) {
        throw AssertionError("$label: expected <$expected>, got <$actual>")
    }
}

/**
 * Mirrors AOSP SystemUI's `MediaTimeoutListener.areCustomActionsEqual`, which only iterates the
 * first action's `extras` key set.
 */
private fun systemUiCustomActionsEqual(
    first: List<RunePublishedCustomAction>,
    second: List<RunePublishedCustomAction>,
): Boolean {
    if (first.size != second.size) return false
    for (i in first.indices) {
        val a = first[i]
        val b = second[i]
        if (a.actionKey != b.actionKey || a.label != b.label || a.iconResId != b.iconResId) {
            return false
        }
        for (key in a.extras.keys) {
            if (a.extras[key] != b.extras[key]) {
                return false
            }
        }
    }
    return true
}

private fun testReservedSlotExtrasAlwaysContainBothKeys() {
    val states = listOf(false to false, false to true, true to false, true to true)
    for ((prev, next) in states) {
        val extras = reservedSlotExtras(prev, next)
        assertEq(extras.size, 2, "extras size for ($prev, $next)")
        assertEq(extras[EXTRA_RESERVE_PREVIOUS], prev, "prev flag for ($prev, $next)")
        assertEq(extras[EXTRA_RESERVE_NEXT], next, "next flag for ($prev, $next)")
    }
}

private fun testEveryReservedSlotTransitionChangesPublishedCustomActions() {
    val specs = listOf(
        RuneCustomActionSpec("dev.rune.action.1", "Repeat", 101),
        RuneCustomActionSpec("dev.rune.action.2", "Like", 102),
    )
    val states = listOf(false to false, false to true, true to false, true to true)
    for (from in states) {
        val before = attachReservedSlotExtras(specs, from.first, from.second)
        for (to in states) {
            val after = attachReservedSlotExtras(specs, to.first, to.second)
            val equal = systemUiCustomActionsEqual(before, after)
            if (from == to) {
                assertTrue(equal) { "unchanged state $from should compare equal" }
            } else {
                assertTrue(!equal) { "transition $from -> $to must invalidate SystemUI action cache" }
            }
        }
    }
}

private fun testAttachPreservesOrderMetadataAndHandlesEmpty() {
    assertEq(attachReservedSlotExtras(emptyList(), true, true), emptyList(), "empty list")

    val specs = listOf(
        RuneCustomActionSpec("dev.rune.action.42", "Shuffle", 7),
        RuneCustomActionSpec("dev.rune.action.9", "Favorite", 11),
    )
    val published = attachReservedSlotExtras(specs, reservePrevious = false, reserveNext = true)
    assertEq(published.size, 2, "published count")
    assertEq(published[0].actionKey, "dev.rune.action.42", "first key")
    assertEq(published[0].label, "Shuffle", "first label")
    assertEq(published[0].iconResId, 7, "first icon")
    assertEq(published[1].actionKey, "dev.rune.action.9", "second key")
    assertEq(published[1].label, "Favorite", "second label")
    assertEq(published[1].iconResId, 11, "second icon")
    for (item in published) {
        assertEq(item.extras[EXTRA_RESERVE_PREVIOUS], false, "item prev")
        assertEq(item.extras[EXTRA_RESERVE_NEXT], true, "item next")
    }
}

fun main() {
    testReservedSlotExtrasAlwaysContainBothKeys()
    testEveryReservedSlotTransitionChangesPublishedCustomActions()
    testAttachPreservesOrderMetadataAndHandlesEmpty()
    println("RuneMediaSessionStateTest: all 3 tests passed")
}
