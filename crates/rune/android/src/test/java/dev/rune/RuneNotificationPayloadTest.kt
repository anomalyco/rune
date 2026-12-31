package dev.rune

import java.io.File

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

private fun assertThrowsIllegalArgument(label: String, block: () -> Unit) {
    try {
        block()
    } catch (_: IllegalArgumentException) {
        return
    }
    throw AssertionError("$label: expected IllegalArgumentException")
}

private fun toHexUtf8(s: String): String {
    val bytes = s.toByteArray(Charsets.UTF_8)
    val hex = CharArray(bytes.size * 2)
    val digits = "0123456789abcdef"
    for (i in bytes.indices) {
        val v = bytes[i].toInt() and 0xff
        hex[i * 2] = digits[v ushr 4]
        hex[i * 2 + 1] = digits[v and 0x0f]
    }
    return String(hex)
}

private fun goldenCases(): List<Triple<String, String, Map<String, String>>> {
    val maxEntries = LinkedHashMap<String, String>(RuneNotificationPayload.MAX_INFO_ENTRIES)
    for (i in 0 until RuneNotificationPayload.MAX_INFO_ENTRIES) {
        maxEntries["k$i"] = "v$i"
    }
    return listOf(
        Triple("empty", "", emptyMap()),
        Triple(
            "push_basic",
            "push-42",
            linkedMapOf("thread" to "thr_99", "sender" to "Alice"),
        ),
        Triple(
            "utf8_and_delimiters",
            "notif:id/\uD83D\uDE80\u0000-1",
            linkedMapOf(
                "session" to "ses_42:with:colons",
                "url" to "https://example.com/a?x=1&y=2#frag",
                "empty_val" to "",
                "" to "empty_key",
                "special" to "line1\nline2\r\nnull\u0000byte",
                "unicode" to "日本語 \uD83D\uDE80 \uD83D\uDC68\u200D\uD83D\uDC69\u200D\uD83D\uDC67\u200D\uD83D\uDC66",
            ),
        ),
        Triple("max_entries", "max-entries", maxEntries),
    )
}

private fun formatGoldenVectors(): String {
    val out = StringBuilder()
    val serviceFlags = RuneNotificationPayload.tapIntentFlags(fromActivity = false)
    val activityFlags = RuneNotificationPayload.tapIntentFlags(fromActivity = true)
    for ((name, id, entries) in goldenCases()) {
        val payload = RuneNotificationPayload.encode(id, entries)
        val reqCode = RuneNotificationPayload.requestCodeForId(id)
        out.append("PAYLOAD\t")
            .append(name)
            .append('\t')
            .append(reqCode)
            .append('\t')
            .append(serviceFlags)
            .append('\t')
            .append(activityFlags)
            .append('\t')
            .append(toHexUtf8(payload))
            .append('\n')
    }
    for (api in intArrayOf(22, 23, 28, 29, 35)) {
        out.append("PENDING_FLAGS\t")
            .append(api)
            .append('\t')
            .append(RuneNotificationPayload.pendingIntentFlags(api))
            .append('\n')
    }
    return out.toString()
}

private fun testEmptyAndBasicPayloads() {
    assertEq(RuneNotificationPayload.encode("", emptyMap()), "rn1:0:0:", "empty payload")
    val map = linkedMapOf("room" to "general", "msg" to "hi:there")
    assertEq(
        RuneNotificationPayload.encode("n-1", map),
        "rn1:3:n-12:4:room7:general3:msg8:hi:there",
        "basic map payload",
    )
}

private fun testUtf8ByteLengthsAndSpecialChars() {
    val id = "notif:id/\uD83D\uDE80\u0000-1"
    val entries = linkedMapOf(
        "session" to "ses_42:with:colons",
        "url" to "https://example.com/a?x=1&y=2#frag",
        "empty_val" to "",
        "" to "empty_key",
        "special" to "line1\nline2\r\nnull\u0000byte",
        "unicode" to "日本語 \uD83D\uDE80 \uD83D\uDC68\u200D\uD83D\uDC69\u200D\uD83D\uDC67\u200D\uD83D\uDC66",
    )
    val encoded = RuneNotificationPayload.encode(id, entries)
    val utf8Bytes = encoded.toByteArray(Charsets.UTF_8)
    assertTrue(encoded.startsWith("rn1:${id.toByteArray(Charsets.UTF_8).size}:$id")) {
        "encoded payload must prefix id with its UTF-8 byte length"
    }
    assertTrue(utf8Bytes.size <= RuneNotificationPayload.MAX_PAYLOAD_BYTES) {
        "encoded payload within cap"
    }

    // Lone surrogates are sanitized to U+FFFD (3 UTF-8 bytes) so length prefixes match UTF-8 bytes.
    val loneHigh = "a\uD800b"
    assertEq(RuneNotificationPayload.utf8ByteLength(loneHigh), 5, "lone high surrogate utf8 bytes")
    assertEq(
        RuneNotificationPayload.encode(loneHigh, emptyMap()),
        "rn1:5:a\uFFFDb0:",
        "lone high surrogate sanitized",
    )
    val loneLow = "\uDC00"
    assertEq(RuneNotificationPayload.utf8ByteLength(loneLow), 3, "lone low surrogate utf8 bytes")
    assertEq(
        RuneNotificationPayload.encode(loneLow, emptyMap()),
        "rn1:3:\uFFFD0:",
        "lone low surrogate sanitized",
    )
}

private fun testEntryCountAndPayloadByteBoundaries() {
    val exactEntries = LinkedHashMap<String, String>(RuneNotificationPayload.MAX_INFO_ENTRIES)
    for (i in 0 until RuneNotificationPayload.MAX_INFO_ENTRIES) {
        exactEntries["k$i"] = "v"
    }
    val encodedMaxEntries = RuneNotificationPayload.encode("ok", exactEntries)
    assertTrue(encodedMaxEntries.startsWith("rn1:2:ok256:")) { "256 entries accepted" }

    val tooManyEntries = LinkedHashMap(exactEntries)
    tooManyEntries["overflow"] = "v"
    assertEq(RuneNotificationPayload.encodeOrNull("ok", tooManyEntries), null, "257 entries rejected")
    assertThrowsIllegalArgument("257 entries throw") {
        RuneNotificationPayload.encode("ok", tooManyEntries)
    }

    // Exact 64 KiB boundary: "rn1:" (4) + "65524:" (6) + 65524 + "0:" (2) = 65536 bytes.
    val exactId = "x".repeat(RuneNotificationPayload.MAX_PAYLOAD_BYTES - 12)
    val exactEncoded = RuneNotificationPayload.encode(exactId, emptyMap())
    assertEq(
        exactEncoded.toByteArray(Charsets.UTF_8).size,
        RuneNotificationPayload.MAX_PAYLOAD_BYTES,
        "exact 64 KiB payload accepted",
    )

    val oneTooLongId = exactId + "x"
    assertEq(RuneNotificationPayload.encodeOrNull(oneTooLongId, emptyMap()), null, "64 KiB + 1 rejected")
    assertThrowsIllegalArgument("64 KiB + 1 throws") {
        RuneNotificationPayload.encode(oneTooLongId, emptyMap())
    }

    // Multi-byte UTF-8 overflow: 30,000 CJK chars is 30,000 UTF-16 units (< 65,536) but 90,000 UTF-8 bytes (> 65,536).
    val multiByteOverflow = "日".repeat(30_000)
    assertTrue(multiByteOverflow.length < RuneNotificationPayload.MAX_PAYLOAD_BYTES) {
        "UTF-16 length is below cap"
    }
    assertEq(
        RuneNotificationPayload.encodeOrNull("id", mapOf("k" to multiByteOverflow)),
        null,
        "multi-byte UTF-8 overflow rejected",
    )
    assertThrowsIllegalArgument("multi-byte UTF-8 overflow throws") {
        RuneNotificationPayload.encode("id", mapOf("k" to multiByteOverflow))
    }
}

private fun testActionValidationFlagsHashAndNonce() {
    assertEq(RuneNotificationPayload.validateAction(null), null, "null action")
    assertEq(RuneNotificationPayload.validateAction(""), null, "empty action")
    assertEq(RuneNotificationPayload.validateAction("reply"), "reply", "normal action")
    val maxAction = "a".repeat(RuneNotificationPayload.MAX_SHORT_EXTRA_UNITS)
    assertEq(RuneNotificationPayload.validateAction(maxAction), maxAction, "max-length action")
    assertThrowsIllegalArgument("oversize action throws") {
        RuneNotificationPayload.validateAction(maxAction + "a")
    }

    assertEq(RuneNotificationPayload.pendingIntentKey("m1", null), "m1", "key without action")
    assertEq(RuneNotificationPayload.pendingIntentKey("m1", ""), "m1", "key with empty action")
    assertEq(RuneNotificationPayload.pendingIntentKey("m1", "reply"), "m1\u0000reply", "key with action")

    val c1 = RuneNotificationPayload.requestCodeForId("session-1")
    val c2 = RuneNotificationPayload.requestCodeForId("session-2")
    assertTrue(c1 >= 0 && c2 >= 0) { "request codes must be non-negative" }
    assertEq(c1, RuneNotificationPayload.requestCodeForId("session-1"), "deterministic request code")
    assertTrue(c1 != c2) { "distinct IDs produce distinct request codes" }

    assertEq(
        RuneNotificationPayload.tapIntentFlags(fromActivity = true),
        RuneNotificationPayload.INTENT_FLAG_ACTIVITY_SINGLE_TOP or
            RuneNotificationPayload.INTENT_FLAG_ACTIVITY_CLEAR_TOP,
        "activity tap flags",
    )
    assertEq(
        RuneNotificationPayload.tapIntentFlags(fromActivity = false),
        RuneNotificationPayload.INTENT_FLAG_ACTIVITY_SINGLE_TOP or
            RuneNotificationPayload.INTENT_FLAG_ACTIVITY_CLEAR_TOP or
            RuneNotificationPayload.INTENT_FLAG_ACTIVITY_NEW_TASK,
        "service tap flags include NEW_TASK",
    )
    assertEq(
        RuneNotificationPayload.pendingIntentFlags(22),
        RuneNotificationPayload.PENDING_INTENT_FLAG_UPDATE_CURRENT,
        "API 22 PendingIntent flags omit IMMUTABLE",
    )
    assertEq(
        RuneNotificationPayload.pendingIntentFlags(23),
        RuneNotificationPayload.PENDING_INTENT_FLAG_UPDATE_CURRENT or
            RuneNotificationPayload.PENDING_INTENT_FLAG_IMMUTABLE,
        "API 23 PendingIntent flags include IMMUTABLE",
    )

    val n1 = RuneNotificationPayload.nextNonce()
    val n2 = RuneNotificationPayload.nextNonce()
    assertTrue(n1.isNotEmpty() && n2.isNotEmpty()) { "nonces non-empty" }
    assertTrue(n1 != n2) { "nonces unique" }
    assertTrue(n1.length <= RuneNotificationPayload.MAX_SHORT_EXTRA_UNITS) { "nonce fits short extra limit" }
}

private fun assertMatchesGoldenFile(file: File) {
    assertTrue(file.isFile) { "golden vectors file not found: ${file.path}" }
    val expected = file.readText(Charsets.UTF_8).replace("\r\n", "\n")
    val actual = formatGoldenVectors()
    assertEq(actual, expected, "Kotlin vectors must match checked-in ${file.name}")
}

fun main(args: Array<String>) {
    if (args.contains("--emit-vectors")) {
        print(formatGoldenVectors())
        return
    }
    testEmptyAndBasicPayloads()
    testUtf8ByteLengthsAndSpecialChars()
    testEntryCountAndPayloadByteBoundaries()
    testActionValidationFlagsHashAndNonce()
    val checkIdx = args.indexOf("--check-vectors")
    if (checkIdx >= 0) {
        val path = args.getOrNull(checkIdx + 1)
            ?: throw IllegalArgumentException("--check-vectors requires a file path")
        assertMatchesGoldenFile(File(path))
    } else {
        val defaultGolden = File("crates/rune/android/src/test/java/dev/rune/RuneNotificationPayload.vectors.txt")
        if (defaultGolden.isFile) {
            assertMatchesGoldenFile(defaultGolden)
        }
    }
    println("RuneNotificationPayloadTest: all tests passed")
}
