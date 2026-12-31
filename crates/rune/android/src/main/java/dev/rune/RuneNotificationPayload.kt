package dev.rune

import java.util.UUID

/**
 * Pure, Android-framework-free encoder and contract constants for Rune Android notification tap
 * intents.
 *
 * Kept strictly free of `android.*` imports so it compiles and executes directly on the JVM (via
 * `kotlinc` + `java`) without `android.jar` or Gradle, while also being compiled into `dev.rune`
 * by `scripts/android-run.sh` and `rune android build`.
 *
 * Wire format (`rn1:`):
 * `rn1:<id_utf8_bytes>:<id><entry_count>:<k0_utf8_bytes>:<k0><v0_utf8_bytes>:<v0>...`
 *
 * Mirrors `crates/rune-notify/src/android_format/payload.rs` and
 * `crates/rune-notify/src/android_format.rs` byte-for-byte.
 */
internal object RuneNotificationPayload {
    const val EXTRA_NOTIFICATION_ID: String = "dev.rune.notify.NOTIFICATION_ID"
    const val EXTRA_NOTIFICATION_PAYLOAD: String = "dev.rune.notify.NOTIFICATION_PAYLOAD"
    const val EXTRA_NOTIFICATION_ACTION: String = "dev.rune.notify.NOTIFICATION_ACTION"
    const val EXTRA_NOTIFICATION_NONCE: String = "dev.rune.notify.NOTIFICATION_NONCE"

    const val PAYLOAD_VERSION_PREFIX: String = "rn1:"
    const val MAX_INFO_ENTRIES: Int = 256
    const val MAX_PAYLOAD_BYTES: Int = 64 * 1024
    const val MAX_SHORT_EXTRA_UNITS: Int = 4096

    const val API_PENDING_INTENT_IMMUTABLE: Int = 23
    const val API_INTENT_IDENTIFIER: Int = 29

    const val INTENT_FLAG_ACTIVITY_CLEAR_TOP: Int = 0x04000000
    const val INTENT_FLAG_ACTIVITY_NEW_TASK: Int = 0x10000000
    const val INTENT_FLAG_ACTIVITY_SINGLE_TOP: Int = 0x20000000

    const val PENDING_INTENT_FLAG_IMMUTABLE: Int = 0x04000000
    const val PENDING_INTENT_FLAG_UPDATE_CURRENT: Int = 0x08000000

    private const val FNV_OFFSET_BASIS: Int = 0x811c9dc5.toInt()
    private const val FNV_PRIME: Int = 0x01000193
    private const val REPLACEMENT_CHAR: Char = '\uFFFD'

    /**
     * Exact UTF-8 byte length of [s], matching `Charsets.UTF_8` and Rust's
     * `String::from_utf16_lossy` (valid surrogate pairs count as 4 bytes; unpaired UTF-16
     * surrogates map to U+FFFD and count as 3 bytes).
     */
    fun utf8ByteLength(s: String): Int {
        var bytes = 0
        var i = 0
        val n = s.length
        while (i < n) {
            val c = s[i]
            val code = c.code
            if (code < 0x80) {
                bytes += 1
                i += 1
            } else if (code < 0x800) {
                bytes += 2
                i += 1
            } else if (Character.isHighSurrogate(c) && i + 1 < n && Character.isLowSurrogate(s[i + 1])) {
                bytes += 4
                i += 2
            } else {
                bytes += 3
                i += 1
            }
        }
        return bytes
    }

    /**
     * Encodes `(id, info)` into the `rn1:` length-prefixed payload format, or returns `null` if
     * [info] exceeds [MAX_INFO_ENTRIES] or the UTF-8 byte length would exceed [MAX_PAYLOAD_BYTES].
     */
    fun encodeOrNull(id: String, info: Map<String, String>): String? {
        if (info.size > MAX_INFO_ENTRIES) return null
        return encodeBoundedOrNull(id, info)
    }

    /**
     * Encodes `(id, info)` into the `rn1:` payload format, throwing [IllegalArgumentException] if
     * the Rust decoder would reject it.
     */
    fun encode(id: String, info: Map<String, String>): String {
        require(info.size <= MAX_INFO_ENTRIES) {
            "notification info has ${info.size} entries, exceeding limit of $MAX_INFO_ENTRIES"
        }
        return encodeBoundedOrNull(id, info)
            ?: throw IllegalArgumentException(
                "encoded notification payload exceeds limit of $MAX_PAYLOAD_BYTES UTF-8 bytes",
            )
    }

    /**
     * Normalizes an optional action button ID: `null` and empty strings map to `null`; strings
     * exceeding [MAX_SHORT_EXTRA_UNITS] UTF-16 code units throw [IllegalArgumentException] so they
     * are not silently dropped by `RuneView`'s JNI bridge.
     */
    fun validateAction(action: String?): String? {
        if (action.isNullOrEmpty()) return null
        require(action.length <= MAX_SHORT_EXTRA_UNITS) {
            "notification action length ${action.length} exceeds limit of $MAX_SHORT_EXTRA_UNITS UTF-16 code units"
        }
        return action
    }

    /**
     * Distinct key for `PendingIntent` matching (`requestCode` and API 29+ `Intent.setIdentifier`)
     * so action buttons on the same notification [id] do not overwrite the body tap intent.
     */
    fun pendingIntentKey(id: String, action: String?): String {
        return if (action.isNullOrEmpty()) id else "$id\u0000$action"
    }

    /**
     * Deterministic non-negative 32-bit FNV-1a request code matching
     * `crates/rune-notify/src/android_format.rs::request_code_for_id`.
     */
    fun requestCodeForId(id: String): Int {
        var hash = FNV_OFFSET_BASIS
        for (b in id.toByteArray(Charsets.UTF_8)) {
            hash = (hash xor (b.toInt() and 0xff)) * FNV_PRIME
        }
        return hash and 0x7fffffff
    }

    /** Computes `Intent` launch flags matching `android_format::tap_intent_flags`. */
    fun tapIntentFlags(fromActivity: Boolean): Int {
        val base = INTENT_FLAG_ACTIVITY_SINGLE_TOP or INTENT_FLAG_ACTIVITY_CLEAR_TOP
        return if (fromActivity) base else (base or INTENT_FLAG_ACTIVITY_NEW_TASK)
    }

    /** Computes `PendingIntent.getActivity` flags matching `android_format::pending_intent_flags`. */
    fun pendingIntentFlags(apiLevel: Int): Int {
        return if (apiLevel >= API_PENDING_INTENT_IMMUTABLE) {
            PENDING_INTENT_FLAG_UPDATE_CURRENT or PENDING_INTENT_FLAG_IMMUTABLE
        } else {
            PENDING_INTENT_FLAG_UPDATE_CURRENT
        }
    }

    /** Generates a unique per-post deduplication nonce (safe across process restarts). */
    fun nextNonce(): String = UUID.randomUUID().toString()

    private fun encodeBoundedOrNull(id: String, info: Map<String, String>): String? {
        if (id.length > MAX_PAYLOAD_BYTES) return null

        val initialCap = (PAYLOAD_VERSION_PREFIX.length + id.length + 32).coerceAtMost(MAX_PAYLOAD_BYTES)
        val out = StringBuilder(initialCap)
        out.append(PAYLOAD_VERSION_PREFIX)
        var byteLen = PAYLOAD_VERSION_PREFIX.length // ASCII

        byteLen = appendLenPrefixed(out, byteLen, id) ?: return null
        byteLen = appendCount(out, byteLen, info.size) ?: return null

        for ((key, value) in info) {
            byteLen = appendLenPrefixed(out, byteLen, key) ?: return null
            byteLen = appendLenPrefixed(out, byteLen, value) ?: return null
        }
        return out.toString()
    }

    private fun decimalLen(n: Int): Int {
        var v = n
        var digits = 1
        while (v >= 10) {
            v /= 10
            digits += 1
        }
        return digits
    }

    private fun appendCount(out: StringBuilder, currentBytes: Int, count: Int): Int? {
        val nextBytes = currentBytes + decimalLen(count) + 1
        if (nextBytes > MAX_PAYLOAD_BYTES) return null
        out.append(count)
        out.append(':')
        return nextBytes
    }

    private fun appendLenPrefixed(out: StringBuilder, currentBytes: Int, s: String): Int? {
        if (s.length > MAX_PAYLOAD_BYTES) return null
        val fieldBytes = utf8ByteLength(s)
        val nextBytes = currentBytes + decimalLen(fieldBytes) + 1 + fieldBytes
        if (nextBytes > MAX_PAYLOAD_BYTES) return null
        out.append(fieldBytes)
        out.append(':')
        appendSanitized(out, s)
        return nextBytes
    }

    private fun appendSanitized(out: StringBuilder, s: String) {
        var i = 0
        val n = s.length
        var cleanStart = 0
        while (i < n) {
            val c = s[i]
            if (Character.isSurrogate(c)) {
                if (Character.isHighSurrogate(c) && i + 1 < n && Character.isLowSurrogate(s[i + 1])) {
                    i += 2
                } else {
                    if (cleanStart < i) {
                        out.append(s, cleanStart, i)
                    }
                    out.append(REPLACEMENT_CHAR)
                    i += 1
                    cleanStart = i
                }
            } else {
                i += 1
            }
        }
        if (cleanStart == 0) {
            out.append(s)
        } else if (cleanStart < n) {
            out.append(s, cleanStart, n)
        }
    }
}
