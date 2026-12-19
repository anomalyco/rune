package dev.rune

private const val STATUS_CHOSEN = 0
private const val STATUS_DISMISSED = 1
private const val BASE_CODE = 0x5258
private const val SLOT_COUNT = 8

private class FakeView(val label: String)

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

private fun testRotationDuringSettleBuffersChosen() {
    val tracker = ShareSessionTracker<FakeView>()
    val v1 = FakeView("v1")
    val v2 = FakeView("v2")

    assertTrue(tracker.tryBegin(10L, v1)) { "tryBegin should succeed" }
    assertEq(
        tracker.onActivityResult(10L),
        ShareActivityResultAction.START_SETTLE,
        "first onActivityResult",
    )
    assertEq(
        tracker.onActivityResult(10L),
        ShareActivityResultAction.ALREADY_SETTLING,
        "duplicate onActivityResult while settling",
    )
    assertTrue(tracker.hasPending(10L)) { "session must remain pending during settle window" }

    assertEq(tracker.detach(v1), 10L, "detach returns retained requestId")
    assertTrue(tracker.hasPending(10L)) { "session must remain pending while detached" }

    val chosen = ShareOutcome(STATUS_CHOSEN, "com.google.android.gm/.ComposeActivity")
    assertEq(tracker.finish(10L, chosen), null, "finish while detached buffers instead of delivering")
    assertEq(
        tracker.finish(10L, ShareOutcome(STATUS_DISMISSED, null)),
        null,
        "duplicate finish while detached is ignored",
    )
    assertTrue(tracker.hasPending(10L)) { "buffered session remains pending until rebind" }

    val rebound = tracker.rebind(10L, v2)
    if (rebound !is ShareRebindResult.Flush) throw AssertionError("expected Flush, got $rebound")
    val flush = rebound
    assertTrue(flush.delivery.view === v2) { "delivery must target recreated view v2" }
    assertEq(flush.delivery.requestId, 10L, "delivery requestId")
    assertEq(flush.delivery.outcome, chosen, "delivery outcome preserves chosen over dismissed")
    assertTrue(!tracker.hasPending(10L)) { "hasPending cleared after flush" }
    assertTrue(tracker.rebind(10L, v2) is ShareRebindResult.Done) { "second rebind is Done" }
}

private fun testSettleExpiresWhileDetached() {
    val tracker = ShareSessionTracker<FakeView>()
    val v1 = FakeView("v1")
    val v2 = FakeView("v2")

    assertTrue(tracker.tryBegin(20L, v1)) { "tryBegin should succeed" }
    assertEq(tracker.onActivityResult(20L), ShareActivityResultAction.START_SETTLE, "arm settle")
    assertEq(tracker.detach(v1), 20L, "detach retains id")
    assertEq(tracker.finish(20L, ShareOutcome(STATUS_DISMISSED, null)), null, "dismiss buffered")
    assertEq(
        tracker.finish(20L, ShareOutcome(STATUS_CHOSEN, "com.ex/.Late")),
        null,
        "late chosen after dismiss is ignored",
    )

    val rebound = tracker.rebind(20L, v2)
    if (rebound !is ShareRebindResult.Flush) throw AssertionError("expected Flush, got $rebound")
    val flush = rebound
    assertEq(flush.delivery.outcome, ShareOutcome(STATUS_DISMISSED, null), "flushed dismissed")
    assertTrue(!tracker.hasPending(20L)) { "hasPending cleared after dismiss flush" }
}

private fun testRebindStillActiveThenFinishes() {
    val tracker = ShareSessionTracker<FakeView>()
    val v1 = FakeView("v1")
    val v2 = FakeView("v2")

    assertTrue(tracker.tryBegin(25L, v1)) { "tryBegin should succeed" }
    assertEq(tracker.onActivityResult(25L), ShareActivityResultAction.START_SETTLE, "arm settle")
    assertEq(tracker.detach(v1), 25L, "detach retains id")
    assertTrue(tracker.rebind(25L, v2) is ShareRebindResult.Active) { "rebind stays Active" }
    assertTrue(tracker.hasPending(25L)) { "still pending after active rebind" }
    val delivery = tracker.finish(25L, ShareOutcome(STATUS_DISMISSED, null))
    assertTrue(delivery != null && delivery.view === v2) { "delivered to rebound view v2" }
    assertTrue(!tracker.hasPending(25L)) { "cleared on finish" }
}

private fun testOverlappingLaunchRejected() {
    val tracker = ShareSessionTracker<FakeView>()
    val v1 = FakeView("v1")
    val v2 = FakeView("v2")

    assertTrue(tracker.tryBegin(30L, v1)) { "first begin succeeds" }
    assertTrue(!tracker.tryBegin(31L, v1)) { "overlapping begin on same view rejected" }
    assertTrue(!tracker.tryBegin(30L, v1)) { "duplicate requestId rejected" }
    assertTrue(tracker.isBusyFor(v1, 31L)) { "isBusyFor reports true for other request on same view" }
    assertTrue(tracker.tryBegin(32L, v2)) { "distinct view instance is not blocked" }
}

private fun testSlotWraparoundExhaustionAndSnapshot() {
    val slots = ShareRequestSlots(BASE_CODE, SLOT_COUNT)
    val tracker = ShareSessionTracker<FakeView>()
    val view = FakeView("v1")

    val codes = IntArray(SLOT_COUNT)
    for (i in 0 until SLOT_COUNT) {
        val reqId = (i + 1).toLong()
        assertTrue(tracker.tryBegin(reqId, view)) { "begin req $reqId" }
        val code = slots.allocate(reqId)
        assertTrue(code != null && slots.contains(code)) { "allocate slot $i" }
        codes[i] = code!!
        // Finish via broadcast without releasing the Activity request code yet.
        val delivery = tracker.finish(reqId, ShareOutcome(STATUS_CHOSEN, "com.ex/.T$reqId"))
        assertTrue(delivery != null && delivery.requestId == reqId) { "deliver req $reqId" }
    }
    assertEq(codes.toSet().size, SLOT_COUNT, "all 8 allocated codes must be distinct")

    // Snapshot & restore across config change preserves every reserved slot and offset.
    val saved = slots.snapshot()
    val savedOffset = slots.offset()
    val restored = ShareRequestSlots(BASE_CODE, SLOT_COUNT)
    restored.restore(saved)
    restored.setOffset(savedOffset)
    assertEq(restored.allocate(9L), null, "exhausted slots must return null, never evict")

    // Delayed onActivityResult for codes[0] returns req 1 (ignored by tracker) and frees codes[0].
    val delayed1 = restored.release(codes[0])
    assertEq(delayed1, 1L, "delayed release of codes[0] yields req 1")
    assertEq(
        tracker.onActivityResult(delayed1!!),
        ShareActivityResultAction.IGNORE_DONE,
        "delayed result for already-finished req 1 is ignored",
    )

    // req 9 now claims codes[0].
    assertTrue(tracker.tryBegin(9L, view)) { "begin req 9" }
    val code9 = restored.allocate(9L)
    assertEq(code9, codes[0], "req 9 reuses newly freed codes[0]")

    // Late results for codes[1..7] do not affect req 9.
    for (i in 1 until SLOT_COUNT) {
        val delayed = restored.release(codes[i])
        assertEq(delayed, (i + 1).toLong(), "delayed release for slot $i")
        assertEq(
            tracker.onActivityResult(delayed!!),
            ShareActivityResultAction.IGNORE_DONE,
            "delayed result for req ${i + 1} ignored",
        )
    }
    assertTrue(tracker.hasPending(9L)) { "req 9 remains active after late releases" }
    assertEq(restored.release(code9!!), 9L, "final release of code9 returns req 9")
    assertTrue(restored.isEmpty()) { "all slots released" }

    // Catch-path release frees slot immediately when startActivityForResult throws.
    val throwCode = restored.allocate(10L)
    assertTrue(throwCode != null) { "allocate for throw test" }
    assertEq(restored.release(throwCode!!), 10L, "release on throw returns req 10")
    assertTrue(restored.isEmpty()) { "slot immediately freed on throw" }

    // Negative offset normalization and clear.
    restored.setOffset(-1)
    assertEq(restored.offset(), SLOT_COUNT - 1, "negative offset wraps")
    assertTrue(restored.allocate(11L) != null) { "allocate after offset wrap" }
    restored.clear()
    assertTrue(restored.isEmpty()) { "clear empties slots" }
}

private fun testCancelForViewOnDestroyAndRemoveDetached() {
    val tracker = ShareSessionTracker<FakeView>()
    val v1 = FakeView("v1")
    val v2 = FakeView("v2")

    assertTrue(tracker.tryBegin(40L, v1)) { "begin 40" }
    assertTrue(tracker.tryBegin(41L, v2)) { "begin 41" }
    val cancelled = tracker.cancelForView(v1, STATUS_DISMISSED)
    assertEq(cancelled.size, 1, "only v1 cancelled")
    assertEq(cancelled[0].requestId, 40L, "cancelled requestId")
    assertEq(cancelled[0].outcome, ShareOutcome(STATUS_DISMISSED, null), "cancelled outcome")
    assertTrue(!tracker.hasPending(40L)) { "40 removed after cancel" }
    assertEq(tracker.finish(40L, ShareOutcome(STATUS_CHOSEN, "com.ex/.Late")), null, "subsequent finish ignored")
    assertTrue(tracker.hasPending(41L)) { "v2 session untouched" }

    assertEq(tracker.detach(v2), 41L, "detach v2")
    assertEq(tracker.removeAllDetached(), listOf(41L), "removeAllDetached drops 41")
    assertTrue(!tracker.hasPending(41L)) { "41 removed after removeAllDetached" }
}

fun main() {
    testRotationDuringSettleBuffersChosen()
    testSettleExpiresWhileDetached()
    testRebindStillActiveThenFinishes()
    testOverlappingLaunchRejected()
    testSlotWraparoundExhaustionAndSnapshot()
    testCancelForViewOnDestroyAndRemoveDetached()
    println("RuneShareStateTest: all 6 tests passed")
}
