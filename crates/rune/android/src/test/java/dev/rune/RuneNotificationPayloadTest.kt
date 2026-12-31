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

private fun assertThrowsIae(label: String, block: () -> Unit) {
    try {
        block()
    } catch (_: IllegalArgumentException) {
        return
    }
    throw AssertionError("$label: expected IllegalArgumentException")
}

private data class VectorCase(
    val name: String,
    val id: String,
    val info: Map<String, String>,
)

private fun sharedVectors(): List<VectorCase> {
    val rich = linkedMapOf(
        "session" to "ses_42:with:colons",
        "url" to "https://example.com/a?x=1&y=2#frag",
        "empty_val" to "",
        "" to "empty_key",
        "special" to "line1\nline2\r\nnull\u0000byte",
        "latin" to "caf\u00e9",
        "unicode" to "\u65e5\u672c\u8a9e \uD83D\uDE80 \uD83D\uDC68\u200D\uD83D\uDC69\u200D\uD83D\uDC67\u200D\uD83D\uDC66",
    )
    val maxEntries = linkedMapOf<String, String>()
    for (i in 0 until RuneNotificationPayload.MAX_INFO_ENTRIES) {
        maxEntries["k$i"] = "v$i"
    }
    // "rn1:" (4) + "65524" (5) + ":" (1) + 65524 bytes + "0:" (2) == 65536 bytes.
    val exactAsciiId = "x".repeat(65524)
    val exactEmojiId = "\uD83D\uDE80".repeat(16381)
    return listOf(
        VectorCase("empty", "", emptyMap()),
        VectorCase("simple", "msg-1", linkedMapOf("room" to "general")),
        VectorCase("rich_utf8", "notif:id/\uD83D\uDE80\u0000-1", rich),
        VectorCase("max_entries", "max-entries", maxEntries),
        VectorCase("exact_max_ascii", exactAsciiId, emptyMap()),
        VectorCase("exact_max_emoji", exactEmojiId, emptyMap()),
    )
}

private fun toHex(bytes: ByteArray): String {
    val digits = "0123456789abcdef"
    val sb = StringBuilder(bytes.size * 2)
    for (b in bytes) {
        val v = b.toInt() and 0xff
        sb.append(digits[v ushr 4])
        sb.append(digits[v and 0x0f])
    }
    return sb.toString()
}

private fun testEncodingMatchesWireFormat() {
    assertEq(RuneNotificationPayload.encodePayload("", emptyMap()), "rn1:0:0:", "empty")
    assertEq(
        RuneNotificationPayload.encodePayload("msg-1", linkedMapOf("room" to "general")),
        "rn1:5:msg-11:4:room7:general",
        "simple",
    )
    // Length prefixes count UTF-8 bytes, not UTF-16 code units or Modified UTF-8.
    assertEq(
        RuneNotificationPayload.encodePayload("\uD83D\uDE80", linkedMapOf("\u0000" to "\u00e9\u65e5")),
        "rn1:4:\uD83D\uDE801:1:\u00005:\u00e9\u65e5",
        "utf8 byte lengths",
    )
}

private fun testEntryCountAndByteLimits() {
    val exactEntries = linkedMapOf<String, String>()
    for (i in 0 until RuneNotificationPayload.MAX_INFO_ENTRIES) {
        exactEntries["k$i"] = "v$i"
    }
    val encodedMaxEntries = RuneNotificationPayload.encodePayload("max-entries", exactEntries)
    assertTrue(encodedMaxEntries.startsWith("rn1:11:max-entries256:")) {
        "256 entries should encode with count 256"
    }

    val tooMany = LinkedHashMap(exactEntries)
    tooMany["k256"] = "v256"
    assertThrowsIae("257 entries") {
        RuneNotificationPayload.encodePayload("max-entries", tooMany)
    }

    val exactAscii = RuneNotificationPayload.encodePayload("x".repeat(65524), emptyMap())
    assertEq(exactAscii.toByteArray(Charsets.UTF_8).size, RuneNotificationPayload.MAX_PAYLOAD_BYTES, "exact ascii bytes")
    assertThrowsIae("ascii 1 byte over cap") {
        RuneNotificationPayload.encodePayload("x".repeat(65525), emptyMap())
    }

    // 16381 * 4 = 65524 UTF-8 bytes (32762 UTF-16 code units): cap is enforced in UTF-8 bytes.
    val exactEmoji = RuneNotificationPayload.encodePayload("\uD83D\uDE80".repeat(16381), emptyMap())
    assertEq(exactEmoji.toByteArray(Charsets.UTF_8).size, RuneNotificationPayload.MAX_PAYLOAD_BYTES, "exact emoji bytes")
    assertThrowsIae("emoji 1 byte over cap") {
        RuneNotificationPayload.encodePayload("\uD83D\uDE80".repeat(16381) + "a", emptyMap())
    }

    // Overflowing via an info value is also rejected.
    assertThrowsIae("info value over cap") {
        RuneNotificationPayload.encodePayload("id", mapOf("k" to "v".repeat(65530)))
    }
}

private fun testUnpairedSurrogatesRejected() {
    val bad = listOf("\uD800", "a\uDBFF", "\uDC00", "a\uDFFFb", "\uD83D\uD83D", "\uD83Da")
    for (s in bad) {
        assertThrowsIae("unpaired surrogate in id") {
            RuneNotificationPayload.encodePayload(s, emptyMap())
        }
        assertThrowsIae("unpaired surrogate in key") {
            RuneNotificationPayload.encodePayload("id", mapOf(s to "v"))
        }
        assertThrowsIae("unpaired surrogate in value") {
            RuneNotificationPayload.encodePayload("id", mapOf("k" to s))
        }
    }
}

private fun testRequestCodeNonceAndFlags() {
    assertEq(RuneNotificationPayload.requestCodeForId(""), 0x011c9dc5, "fnv1a empty")
    val c1 = RuneNotificationPayload.requestCodeForId("msg-1")
    val c2 = RuneNotificationPayload.requestCodeForId("msg-1")
    val c3 = RuneNotificationPayload.requestCodeForId("msg-2")
    assertEq(c1, c2, "deterministic request code")
    assertTrue(c1 >= 0 && c3 >= 0) { "request codes must be non-negative" }
    assertTrue(c1 != c3) { "distinct ids should produce distinct request codes" }

    val nonces = HashSet<String>()
    repeat(32) {
        val n = RuneNotificationPayload.nextNonce()
        assertTrue(n.isNotEmpty() && !n.contains('\u0000')) { "invalid nonce: $n" }
        assertTrue(n.any { ch -> ch !in '0'..'9' }) { "nonce must not mimic Rust decimal counter: $n" }
        assertTrue(nonces.add(n)) { "duplicate nonce: $n" }
    }

    assertEq(
        RuneNotificationPayload.pendingIntentFlags(22),
        RuneNotificationPayload.PENDING_INTENT_FLAG_UPDATE_CURRENT,
        "api 22 pending intent flags",
    )
    assertEq(
        RuneNotificationPayload.pendingIntentFlags(23),
        RuneNotificationPayload.PENDING_INTENT_FLAG_UPDATE_CURRENT or
            RuneNotificationPayload.PENDING_INTENT_FLAG_IMMUTABLE,
        "api 23 pending intent flags",
    )
    assertEq(
        RuneNotificationPayload.pendingIntentFlags(35),
        RuneNotificationPayload.PENDING_INTENT_FLAG_UPDATE_CURRENT or
            RuneNotificationPayload.PENDING_INTENT_FLAG_IMMUTABLE,
        "api 35 pending intent flags",
    )
    assertEq(
        RuneNotificationPayload.tapIntentFlags(fromActivity = false),
        RuneNotificationPayload.INTENT_FLAG_ACTIVITY_SINGLE_TOP or
            RuneNotificationPayload.INTENT_FLAG_ACTIVITY_CLEAR_TOP or
            RuneNotificationPayload.INTENT_FLAG_ACTIVITY_NEW_TASK,
        "service tap intent flags",
    )
    assertEq(
        RuneNotificationPayload.tapIntentFlags(fromActivity = true),
        RuneNotificationPayload.INTENT_FLAG_ACTIVITY_SINGLE_TOP or
            RuneNotificationPayload.INTENT_FLAG_ACTIVITY_CLEAR_TOP,
        "activity tap intent flags",
    )
}

private fun writeVectors(path: String) {
    val sb = StringBuilder()
    for (case in sharedVectors()) {
        val payload = RuneNotificationPayload.encodePayload(case.id, case.info)
        val reqCode = RuneNotificationPayload.requestCodeForId(case.id)
        val nonce = RuneNotificationPayload.nextNonce()
        val hex = toHex(payload.toByteArray(Charsets.UTF_8))
        sb.append(case.name).append('\t')
            .append(reqCode).append('\t')
            .append(nonce).append('\t')
            .append(hex).append('\n')
    }
    File(path).writeText(sb.toString(), Charsets.UTF_8)
}

fun main(args: Array<String>) {
    testEncodingMatchesWireFormat()
    testEntryCountAndByteLimits()
    testUnpairedSurrogatesRejected()
    testRequestCodeNonceAndFlags()
    if (args.isNotEmpty()) {
        require(args.size == 1) { "Usage: RuneNotificationPayloadTest [<vectors-out-path>]" }
        writeVectors(args[0])
    }
    println("RuneNotificationPayloadTest: all 4 tests passed")
}
