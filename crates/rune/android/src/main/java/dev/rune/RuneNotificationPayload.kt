package dev.rune

import java.util.UUID

/**
 * Pure Kotlin/JVM encoding and intent-contract helpers for Rune Android notification taps.
 *
 * Kept free of `android.*` imports and native libraries so it can be compiled and verified with
 * `kotlinc` + `java` in CI (including cross-language decode checks against `rune-notify`), and so
 * [RuneNotifications] can run inside a freshly started push service before the Rust `.so` loads.
 *
 * Mirrors `crates/rune-notify/src/android_format.rs` and `android_format/payload.rs`.
 */
internal object RuneNotificationPayload {
    internal const val EXTRA_NOTIFICATION_ID: String = "dev.rune.notify.NOTIFICATION_ID"
    internal const val EXTRA_NOTIFICATION_PAYLOAD: String = "dev.rune.notify.NOTIFICATION_PAYLOAD"
    internal const val EXTRA_NOTIFICATION_ACTION: String = "dev.rune.notify.NOTIFICATION_ACTION"
    internal const val EXTRA_NOTIFICATION_NONCE: String = "dev.rune.notify.NOTIFICATION_NONCE"

    internal const val PAYLOAD_VERSION_PREFIX: String = "rn1:"
    internal const val MAX_PAYLOAD_BYTES: Int = 64 * 1024
    internal const val MAX_INFO_ENTRIES: Int = 256

    internal const val API_PENDING_INTENT_IMMUTABLE: Int = 23
    internal const val API_INTENT_IDENTIFIER: Int = 29

    internal const val PENDING_INTENT_FLAG_IMMUTABLE: Int = 0x04000000
    internal const val PENDING_INTENT_FLAG_UPDATE_CURRENT: Int = 0x08000000

    internal const val INTENT_FLAG_ACTIVITY_CLEAR_TOP: Int = 0x04000000
    internal const val INTENT_FLAG_ACTIVITY_NEW_TASK: Int = 0x10000000
    internal const val INTENT_FLAG_ACTIVITY_SINGLE_TOP: Int = 0x20000000

    /**
     * Encodes [id] and [info] into `rune-notify`'s versioned, lossless, UTF-8 byte-length-prefixed
     * wire format: `rn1:<id_len>:<id><entry_count>:<k0_len>:<k0><v0_len>:<v0>...`.
     *
     * @throws IllegalArgumentException if [info] has more than [MAX_INFO_ENTRIES] entries, if the
     *   encoded payload exceeds [MAX_PAYLOAD_BYTES] UTF-8 bytes, or if [id] or any key or value
     *   contains an unpaired UTF-16 surrogate.
     */
    internal fun encodePayload(id: String, info: Map<String, String>): String {
        val count = info.size
        require(count <= MAX_INFO_ENTRIES) {
            "Notification info has $count entries; maximum is $MAX_INFO_ENTRIES"
        }

        val out = StringBuilder(
            (PAYLOAD_VERSION_PREFIX.length + id.length.coerceAtMost(MAX_PAYLOAD_BYTES) + 32)
                .coerceAtMost(MAX_PAYLOAD_BYTES),
        )
        out.append(PAYLOAD_VERSION_PREFIX)
        var totalBytes = PAYLOAD_VERSION_PREFIX.length

        totalBytes = appendLenPrefixed(out, totalBytes, id, "Notification id")
        totalBytes = appendCount(out, totalBytes, count)
        for ((key, value) in info) {
            totalBytes = appendLenPrefixed(out, totalBytes, key, "Notification info key")
            totalBytes = appendLenPrefixed(out, totalBytes, value, "Notification info value")
        }
        return out.toString()
    }

    /**
     * Deterministic non-negative 32-bit FNV-1a request code over [id]'s UTF-8 bytes, matching
     * `rune-notify`'s `request_code_for_id` so Kotlin-posted and Rust-posted notifications with the
     * same `id` share one `PendingIntent` slot.
     */
    internal fun requestCodeForId(id: String): Int {
        var hash = 0x811c9dc5.toInt()
        val prime = 0x01000193
        for (b in id.toByteArray(Charsets.UTF_8)) {
            hash = hash xor (b.toInt() and 0xff)
            hash *= prime
        }
        return hash and 0x7fffffff
    }

    /**
     * Generates a unique per-post deduplication nonce that cannot collide across process restarts,
     * separate push-service processes, or `rune-notify`'s in-process decimal sequence counter.
     */
    internal fun nextNonce(): String = UUID.randomUUID().toString()

    /** Computes `PendingIntent.getActivity` flags, adding `FLAG_IMMUTABLE` on API 23+. */
    internal fun pendingIntentFlags(apiLevel: Int): Int =
        if (apiLevel >= API_PENDING_INTENT_IMMUTABLE) {
            PENDING_INTENT_FLAG_UPDATE_CURRENT or PENDING_INTENT_FLAG_IMMUTABLE
        } else {
            PENDING_INTENT_FLAG_UPDATE_CURRENT
        }

    /** Computes `Intent` launch flags for notification tap activation. */
    internal fun tapIntentFlags(fromActivity: Boolean): Int {
        val base = INTENT_FLAG_ACTIVITY_SINGLE_TOP or INTENT_FLAG_ACTIVITY_CLEAR_TOP
        return if (fromActivity) base else base or INTENT_FLAG_ACTIVITY_NEW_TASK
    }

    private fun appendCount(out: StringBuilder, usedBytes: Int, count: Int): Int {
        val add = decimalLen(count) + 1
        if (usedBytes > MAX_PAYLOAD_BYTES - add) {
            throw payloadTooLarge()
        }
        out.append(count).append(':')
        return usedBytes + add
    }

    private fun appendLenPrefixed(
        out: StringBuilder,
        usedBytes: Int,
        value: String,
        label: String,
    ): Int {
        val valueBytes = utf8ByteLength(value, label)
        val headerBytes = decimalLen(valueBytes) + 1
        if (usedBytes > MAX_PAYLOAD_BYTES - headerBytes ||
            usedBytes + headerBytes > MAX_PAYLOAD_BYTES - valueBytes
        ) {
            throw payloadTooLarge()
        }
        out.append(valueBytes).append(':').append(value)
        return usedBytes + headerBytes + valueBytes
    }

    private fun utf8ByteLength(value: String, label: String): Int {
        var bytes = 0
        var i = 0
        val len = value.length
        while (i < len) {
            val c = value[i].code
            val add = when {
                c < 0x80 -> 1
                c < 0x800 -> 2
                c in 0xD800..0xDBFF -> {
                    require(i + 1 < len && value[i + 1].code in 0xDC00..0xDFFF) {
                        "$label contains an unpaired UTF-16 surrogate at index $i"
                    }
                    i += 1
                    4
                }
                c in 0xDC00..0xDFFF -> {
                    throw IllegalArgumentException(
                        "$label contains an unpaired UTF-16 surrogate at index $i",
                    )
                }
                else -> 3
            }
            if (bytes > MAX_PAYLOAD_BYTES - add) {
                throw payloadTooLarge()
            }
            bytes += add
            i += 1
        }
        return bytes
    }

    private fun decimalLen(n: Int): Int {
        var digits = 1
        var v = n
        while (v >= 10) {
            v /= 10
            digits += 1
        }
        return digits
    }

    private fun payloadTooLarge(): IllegalArgumentException =
        IllegalArgumentException(
            "Encoded notification payload exceeds $MAX_PAYLOAD_BYTES UTF-8 bytes",
        )
}
