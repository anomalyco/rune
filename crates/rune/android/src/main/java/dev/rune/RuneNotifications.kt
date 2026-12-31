package dev.rune

import android.app.Activity
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.os.Build

/**
 * AndroidX-free helper for building notification tap intents that [RuneActivity] and
 * [RuneView.handleNotificationIntent] deliver to `rune_notify::on_click`.
 *
 * Safe to call from an app-owned background [android.app.Service] (such as a
 * `FirebaseMessagingService`) in a cold-started process with no [RuneView] and before the Rust
 * shared library is loaded.
 */
object RuneNotifications {
    /** Maximum `info` entries accepted by `rune-notify` (matches `MAX_INFO_ENTRIES`). */
    const val MAX_INFO_ENTRIES: Int = RuneNotificationPayload.MAX_INFO_ENTRIES

    /** Maximum UTF-8 byte length of the encoded tap payload (matches `MAX_PAYLOAD_BYTES`). */
    const val MAX_PAYLOAD_BYTES: Int = RuneNotificationPayload.MAX_PAYLOAD_BYTES

    /**
     * Builds an explicit tap [Intent] targeting [activity] carrying Rune's notification extras
     * ([id], length-prefixed [info] payload, per-post deduplication nonce, and optional [action]).
     *
     * Needs no [RuneView] and does not load the Rust shared library.
     *
     * @throws IllegalArgumentException if [info] has more than [MAX_INFO_ENTRIES] entries, the
     * encoded UTF-8 payload exceeds [MAX_PAYLOAD_BYTES] bytes, or [action] exceeds the host's
     * short-extra limit.
     */
    @JvmStatic
    @JvmOverloads
    fun buildTapIntent(
        context: Context,
        activity: Class<out Activity>,
        id: String,
        info: Map<String, String> = emptyMap(),
        action: String? = null,
    ): Intent {
        val payload = RuneNotificationPayload.encode(id, info)
        val normalizedAction = RuneNotificationPayload.validateAction(action)
        val intent = Intent(context, activity)
        intent.addFlags(RuneNotificationPayload.tapIntentFlags(context is Activity))
        if (Build.VERSION.SDK_INT >= RuneNotificationPayload.API_INTENT_IDENTIFIER) {
            intent.setIdentifier(RuneNotificationPayload.pendingIntentKey(id, normalizedAction))
        }
        intent.putExtra(RuneNotificationPayload.EXTRA_NOTIFICATION_ID, id)
        intent.putExtra(RuneNotificationPayload.EXTRA_NOTIFICATION_PAYLOAD, payload)
        intent.putExtra(
            RuneNotificationPayload.EXTRA_NOTIFICATION_NONCE,
            RuneNotificationPayload.nextNonce(),
        )
        if (normalizedAction != null) {
            intent.putExtra(RuneNotificationPayload.EXTRA_NOTIFICATION_ACTION, normalizedAction)
        }
        return intent
    }

    /** Convenience overload of [buildTapIntent] targeting [RuneActivity]. */
    @JvmStatic
    @JvmOverloads
    fun buildTapIntent(
        context: Context,
        id: String,
        info: Map<String, String> = emptyMap(),
        action: String? = null,
    ): Intent = buildTapIntent(context, RuneActivity::class.java, id, info, action)

    /**
     * Builds a [PendingIntent] suitable for `Notification.Builder.setContentIntent` (or a
     * notification action button when [action] is non-empty) that opens [activity] and delivers
     * [id] and [info] to `rune_notify::on_click` on both cold and warm starts.
     *
     * Needs no [RuneView] and does not load the Rust shared library.
     *
     * @throws IllegalArgumentException if [info] has more than [MAX_INFO_ENTRIES] entries, the
     * encoded UTF-8 payload exceeds [MAX_PAYLOAD_BYTES] bytes, or [action] exceeds the host's
     * short-extra limit.
     */
    @JvmStatic
    @JvmOverloads
    fun tapIntent(
        context: Context,
        activity: Class<out Activity>,
        id: String,
        info: Map<String, String> = emptyMap(),
        action: String? = null,
    ): PendingIntent {
        val normalizedAction = RuneNotificationPayload.validateAction(action)
        val intent = buildTapIntent(context, activity, id, info, normalizedAction)
        val key = RuneNotificationPayload.pendingIntentKey(id, normalizedAction)
        val requestCode = RuneNotificationPayload.requestCodeForId(key)
        val flags = RuneNotificationPayload.pendingIntentFlags(Build.VERSION.SDK_INT)
        return PendingIntent.getActivity(context, requestCode, intent, flags)
    }

    /** Convenience overload of [tapIntent] targeting [RuneActivity]. */
    @JvmStatic
    @JvmOverloads
    fun tapIntent(
        context: Context,
        id: String,
        info: Map<String, String> = emptyMap(),
        action: String? = null,
    ): PendingIntent = tapIntent(context, RuneActivity::class.java, id, info, action)
}
