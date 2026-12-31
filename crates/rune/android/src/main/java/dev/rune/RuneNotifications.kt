package dev.rune

import android.app.Activity
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.os.Build

/**
 * Helpers for building Android notifications from app-owned Kotlin or Java code (such as a
 * `FirebaseMessagingService`) that route taps into `rune_notify::on_click`.
 *
 * Does not load the app's Rust native library and requires no [RuneView] or AndroidX dependency,
 * so it is safe to call from a process freshly started to handle a background push message.
 */
object RuneNotifications {
    /** Isolated API 29+ helper so ART on API 26–28 never verifies `Intent.setIdentifier`. */
    private object Api29 {
        fun setIdentifier(intent: Intent, id: String) {
            intent.setIdentifier(id)
        }
    }

    /**
     * Builds an immutable, explicit [PendingIntent] that opens [activity] inside [context]'s own
     * package and delivers [id] and [info] to `rune_notify::on_click` on both cold and warm starts.
     *
     * Pass [RuneActivity] (or a custom `Activity` subclass that calls
     * [RuneView.handleNotificationIntent] from `onCreate` when `savedInstanceState == null` and
     * from `onNewIntent`).
     *
     * @throws IllegalArgumentException if [info] contains more than 256 entries, if the encoded
     *   payload exceeds 65,536 UTF-8 bytes, or if [id] or any key or value contains an unpaired
     *   UTF-16 surrogate.
     */
    @JvmStatic
    @JvmOverloads
    fun tapIntent(
        context: Context,
        activity: Class<out Activity>,
        id: String,
        info: Map<String, String> = emptyMap(),
    ): PendingIntent {
        val payload = RuneNotificationPayload.encodePayload(id, info)
        val appContext = context.applicationContext ?: context
        val api = Build.VERSION.SDK_INT
        val intent = Intent(appContext, activity).apply {
            addFlags(RuneNotificationPayload.tapIntentFlags(fromActivity = false))
            if (api >= RuneNotificationPayload.API_INTENT_IDENTIFIER) {
                Api29.setIdentifier(this, id)
            }
            putExtra(RuneNotificationPayload.EXTRA_NOTIFICATION_ID, id)
            putExtra(RuneNotificationPayload.EXTRA_NOTIFICATION_PAYLOAD, payload)
            putExtra(RuneNotificationPayload.EXTRA_NOTIFICATION_NONCE, RuneNotificationPayload.nextNonce())
        }
        val requestCode = RuneNotificationPayload.requestCodeForId(id)
        val flags = RuneNotificationPayload.pendingIntentFlags(api)
        return PendingIntent.getActivity(appContext, requestCode, intent, flags)
    }
}
