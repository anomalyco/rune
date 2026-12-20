package dev.rune

private const val PHOTO_BASE_CODE = 0x5260
private const val PHOTO_SLOT_COUNT = 8

private class FakePhotoView(val label: String)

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

private fun testAvailabilityAndOrderedSelection() {
    for (sdk in 26..29) {
        assertEq(isSystemPhotoPickerAvailable(sdk, 0), false, "sdk=$sdk rExt=0")
        assertEq(isSystemPhotoPickerAvailable(sdk, 12), false, "sdk=$sdk rExt=12")
        assertEq(supportsOrderedPhotoSelection(sdk, 12), false, "ordered sdk=$sdk rExt=12")
    }
    for (sdk in 30..32) {
        assertEq(isSystemPhotoPickerAvailable(sdk, 0), false, "sdk=$sdk rExt=0")
        assertEq(isSystemPhotoPickerAvailable(sdk, 1), false, "sdk=$sdk rExt=1")
        assertEq(isSystemPhotoPickerAvailable(sdk, 2), true, "sdk=$sdk rExt=2")
        assertEq(supportsOrderedPhotoSelection(sdk, 8), false, "ordered sdk=$sdk rExt=8")
        assertEq(supportsOrderedPhotoSelection(sdk, 9), true, "ordered sdk=$sdk rExt=9")
    }
    for (sdk in 33..34) {
        assertEq(isSystemPhotoPickerAvailable(sdk, 0), true, "sdk=$sdk rExt=0")
        assertEq(supportsOrderedPhotoSelection(sdk, 8), false, "ordered sdk=$sdk rExt=8")
        assertEq(supportsOrderedPhotoSelection(sdk, 9), true, "ordered sdk=$sdk rExt=9")
    }
    assertEq(isSystemPhotoPickerAvailable(35, 0), true, "sdk=35")
    assertEq(supportsOrderedPhotoSelection(35, 0), true, "ordered sdk=35")
}

private fun testSystemPhotoPickerIntentRules() {
    // Single-select images on API 35: omits EXTRA_PICK_IMAGES_MAX, EXTRA_PICK_IMAGES_IN_ORDER, EXTRA_ALLOW_MULTIPLE.
    val single = planPhotoPickIntent(PHOTO_FILTER_IMAGES, 1, 35, 0, 100)
    assertEq(single.action, ACTION_PICK_IMAGES, "single action")
    assertEq(single.addOpenableCategory, false, "single openable")
    assertEq(single.mimeType, "image/*", "single mime")
    assertEq(single.extraMimeTypes, emptyList<String>(), "single extra mimes")
    assertEq(single.allowMultiple, false, "single allowMultiple")
    assertEq(single.pickImagesMax, null, "single pickImagesMax")
    assertEq(single.pickImagesInOrder, false, "single inOrder")

    // Negative selectionLimit sanitizes to single-select.
    val negative = planPhotoPickIntent(PHOTO_FILTER_VIDEOS, -4, 34, 9, 100)
    assertEq(negative.mimeType, "video/*", "video mime")
    assertEq(negative.pickImagesMax, null, "negative sanitized to single")
    assertEq(negative.pickImagesInOrder, false, "negative inOrder")

    // Mixed images+videos leaves mimeType null (AOSP rejects */* and EXTRA_MIME_TYPES).
    val mixed = planPhotoPickIntent(PHOTO_FILTER_IMAGES_AND_VIDEOS, 5, 34, 9, 100)
    assertEq(mixed.mimeType, null, "mixed mime must be null")
    assertEq(mixed.extraMimeTypes, emptyList<String>(), "mixed extra mimes")
    assertEq(mixed.allowMultiple, false, "mixed allowMultiple")
    assertEq(mixed.pickImagesMax, 5, "mixed max")
    assertEq(mixed.pickImagesInOrder, true, "mixed inOrder on R-ext 9")

    // API 34 without R-ext 9 disables ordered selection.
    val unordered = planPhotoPickIntent(PHOTO_FILTER_IMAGES, 3, 34, 8, 100)
    assertEq(unordered.pickImagesInOrder, false, "unordered on R-ext 8")

    // Clamping against systemMaxLimit and unlimited (0).
    val clamped = planPhotoPickIntent(PHOTO_FILTER_IMAGES, 250, 33, 2, 50)
    assertEq(clamped.pickImagesMax, 50, "clamped to systemMaxLimit")
    val unlimited = planPhotoPickIntent(PHOTO_FILTER_IMAGES, 0, 33, 2, 80)
    assertEq(unlimited.pickImagesMax, 80, "unlimited uses systemMaxLimit")
    val badMax = planPhotoPickIntent(PHOTO_FILTER_IMAGES, 0, 33, 2, 1)
    assertEq(badMax.pickImagesMax, DEFAULT_SYSTEM_PICK_IMAGES_MAX, "systemMaxLimit <= 1 uses default")
}

private fun testOpenDocumentFallbackRules() {
    val img = planPhotoPickIntent(PHOTO_FILTER_IMAGES, 1, 29, 0, 100)
    assertEq(img.action, ACTION_OPEN_DOCUMENT, "fallback action")
    assertEq(img.addOpenableCategory, true, "fallback openable")
    assertEq(img.mimeType, "image/*", "fallback image mime")
    assertEq(img.extraMimeTypes, emptyList<String>(), "fallback image extra")
    assertEq(img.allowMultiple, false, "fallback single")
    assertEq(img.pickImagesMax, null, "fallback max")
    assertEq(img.pickImagesInOrder, false, "fallback inOrder")

    val vid = planPhotoPickIntent(PHOTO_FILTER_VIDEOS, 4, 31, 1, 100)
    assertEq(vid.mimeType, "video/*", "fallback video mime")
    assertEq(vid.allowMultiple, true, "fallback multi")

    val mixed = planPhotoPickIntent(PHOTO_FILTER_IMAGES_AND_VIDEOS, 0, 34, 9, 100, forceOpenDocumentFallback = true)
    assertEq(mixed.action, ACTION_OPEN_DOCUMENT, "forced fallback action")
    assertEq(mixed.mimeType, "*/*", "fallback mixed mime")
    assertEq(mixed.extraMimeTypes, listOf("image/*", "video/*"), "fallback mixed extra")
    assertEq(mixed.allowMultiple, true, "fallback unlimited allowMultiple")
}

private fun testUriValidationAndNormalization() {
    assertTrue(isValidContentUri("content://media/picker/0/1")) { "standard content URI" }
    assertTrue(isValidContentUri("content://media/picker/1?foo=bar")) { "content URI with query" }
    assertTrue(isValidContentUri("CONTENT://com.example.provider/a")) { "uppercase scheme" }
    assertTrue(!isValidContentUri("")) { "empty" }
    assertTrue(!isValidContentUri("content://")) { "missing authority" }
    assertTrue(!isValidContentUri("content:///no-auth")) { "empty authority slash" }
    assertTrue(!isValidContentUri("content://?query")) { "empty authority query" }
    assertTrue(!isValidContentUri("content://#fragment")) { "empty authority fragment" }
    assertTrue(!isValidContentUri("file:///etc/passwd")) { "file scheme rejected" }
    assertTrue(!isValidContentUri("https://example.com/a.png")) { "https scheme rejected" }
    assertTrue(!isValidContentUri("content://media/a b")) { "whitespace rejected" }
    assertTrue(!isValidContentUri("content://media/a\nb")) { "control char rejected" }

    val raw = listOf(
        "file:///private/secret.jpg",
        "  content://media/3  ",
        "content:///missing-authority",
        "content://media/1",
        "content://media/3",
        "content://media/2",
    )
    assertEq(
        normalizePickedPhotoUris(raw, 2),
        listOf("content://media/3", "content://media/1"),
        "preserves order, filters invalid, deduplicates, clamps to 2",
    )
    assertEq(
        normalizePickedPhotoUris(raw, 0),
        listOf("content://media/3", "content://media/1", "content://media/2"),
        "unlimited keeps all valid distinct URIs",
    )
    assertEq(
        normalizePickedPhotoUris(raw, -2),
        listOf("content://media/3"),
        "negative selectionLimit clamps to 1",
    )
}

private fun testSessionTrackerRotationAndSlots() {
    val tracker = PhotoPickSessionTracker<FakePhotoView>()
    val v1 = FakePhotoView("v1")
    val v2 = FakePhotoView("v2")

    assertTrue(tracker.tryBegin(1L, v1, 3)) { "begin 1" }
    assertTrue(!tracker.tryBegin(2L, v1, 1)) { "overlapping launch on same view rejected" }
    assertEq(tracker.selectionLimit(1L), 3, "limit stored")

    // Detach for rotation and finish while detached -> buffered until rebind.
    assertEq(tracker.detach(v1), 1L, "detach returns id")
    assertEq(tracker.selectionLimit(1L), 3, "limit preserved while detached")
    val picked = PhotoPickOutcome.Picked(listOf("content://media/9"))
    assertEq(tracker.finish(1L, picked), null, "buffered while detached")
    assertEq(tracker.finish(1L, PhotoPickOutcome.Cancelled), null, "duplicate finish ignored")

    val rebound = tracker.rebind(1L, v2)
    if (rebound !is PhotoPickRebindResult.Flush) throw AssertionError("expected Flush, got $rebound")
    assertTrue(rebound.delivery.view === v2) { "flushed to replacement view" }
    assertEq(rebound.delivery.outcome, picked, "flushed outcome")
    assertTrue(!tracker.hasPending(1L)) { "removed after flush" }
    assertTrue(tracker.rebind(1L, v2) is PhotoPickRebindResult.Done) { "second rebind Done" }

    // Still-active rebind, cancelForView, removeAllDetached.
    assertTrue(tracker.tryBegin(2L, v1, 0)) { "begin 2" }
    assertEq(tracker.detach(v1), 2L, "detach 2")
    assertTrue(tracker.rebind(2L, v2) is PhotoPickRebindResult.Active) { "rebind active" }
    val cancelled = tracker.cancelForView(v2)
    assertEq(cancelled.size, 1, "cancelForView count")
    assertEq(cancelled[0].outcome, PhotoPickOutcome.Cancelled, "cancelForView outcome")

    assertTrue(tracker.tryBegin(3L, v1, 1)) { "begin 3" }
    assertEq(tracker.detach(v1), 3L, "detach 3")
    assertEq(tracker.removeAllDetached(), listOf(3L), "removeAllDetached")
    assertTrue(!tracker.hasPending(3L)) { "3 removed" }

    // Shared ShareRequestSlots pool over 0x5260..=0x5267.
    val slots = ShareRequestSlots(PHOTO_BASE_CODE, PHOTO_SLOT_COUNT)
    val allocated = (0 until PHOTO_SLOT_COUNT).map { i -> slots.allocate(100L + i)!! }
    assertEq(allocated.first(), PHOTO_BASE_CODE, "first slot")
    assertEq(allocated.last(), PHOTO_BASE_CODE + PHOTO_SLOT_COUNT - 1, "last slot")
    assertEq(slots.allocate(999L), null, "exhausted pool returns null")
    val snap = slots.snapshot()
    val restored = ShareRequestSlots(PHOTO_BASE_CODE, PHOTO_SLOT_COUNT)
    restored.restore(snap)
    assertEq(restored.release(PHOTO_BASE_CODE + 2), 102L, "restored slot release")
    assertEq(restored.allocate(200L), PHOTO_BASE_CODE + 2, "released slot reused")
}

fun main() {
    testAvailabilityAndOrderedSelection()
    testSystemPhotoPickerIntentRules()
    testOpenDocumentFallbackRules()
    testUriValidationAndNormalization()
    testSessionTrackerRotationAndSlots()
    println("RunePhotoPickerStateTest: all 5 tests passed")
}
