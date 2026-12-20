package dev.rune

import android.app.Activity
import android.content.Intent
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.ext.SdkExtensions
import android.provider.MediaStore
import java.util.ArrayList

/**
 * AndroidX-free coordinator for `Tx::pick_photos` backed by `MediaStore.ACTION_PICK_IMAGES`
 * (API 33+ and API 30–32 with R extension version 2+) with `Intent.ACTION_OPEN_DOCUMENT` fallback.
 *
 * Pure intent planning, URI validation, and session-lifecycle state live in
 * `RunePhotoPickerState.kt`. API 30+ / 33+ framework lookups are isolated in nested objects so ART
 * on API 26–29 never verifies unavailable SDK classes.
 */
internal object RunePhotoPicker {

    /** Isolated API 30+ helper so ART on API 26–29 never verifies `SdkExtensions`. */
    private object Api30SdkExtensions {
        fun rVersion(): Int = try {
            SdkExtensions.getExtensionVersion(Build.VERSION_CODES.R)
        } catch (_: Throwable) {
            0
        }
    }

    /** Isolated helper so ART on older devices never verifies `MediaStore.getPickImagesMaxLimit`. */
    private object ApiPhotoPickerMediaStore {
        fun maxLimit(): Int = try {
            MediaStore.getPickImagesMaxLimit()
        } catch (_: Throwable) {
            DEFAULT_SYSTEM_PICK_IMAGES_MAX
        }
    }

    private val lock = Any()
    private val mainHandler = Handler(Looper.getMainLooper())
    private val tracker = PhotoPickSessionTracker<RuneView>()

    fun planPrimarySpec(filter: Int, selectionLimit: Int): PhotoIntentSpec {
        val sdkInt = Build.VERSION.SDK_INT
        val rExt = if (sdkInt >= 30) Api30SdkExtensions.rVersion() else 0
        val systemMax = if (isSystemPhotoPickerAvailable(sdkInt, rExt)) {
            ApiPhotoPickerMediaStore.maxLimit()
        } else {
            DEFAULT_SYSTEM_PICK_IMAGES_MAX
        }
        return planPhotoPickIntent(
            filter = filter,
            selectionLimit = selectionLimit,
            sdkInt = sdkInt,
            rExtVersion = rExt,
            systemMaxLimit = systemMax,
            forceOpenDocumentFallback = false,
        )
    }

    fun planFallbackSpec(filter: Int, selectionLimit: Int): PhotoIntentSpec {
        return planPhotoPickIntent(
            filter = filter,
            selectionLimit = selectionLimit,
            sdkInt = Build.VERSION.SDK_INT,
            rExtVersion = 0,
            systemMaxLimit = DEFAULT_SYSTEM_PICK_IMAGES_MAX,
            forceOpenDocumentFallback = true,
        )
    }

    fun buildIntent(spec: PhotoIntentSpec): Intent {
        val intent = Intent(spec.action)
        if (spec.addOpenableCategory) {
            intent.addCategory(CATEGORY_OPENABLE)
        }
        if (spec.mimeType != null) {
            intent.type = spec.mimeType
        }
        if (spec.extraMimeTypes.isNotEmpty()) {
            intent.putExtra(Intent.EXTRA_MIME_TYPES, spec.extraMimeTypes.toTypedArray())
        }
        if (spec.allowMultiple) {
            intent.putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true)
        }
        spec.pickImagesMax?.let { max ->
            intent.putExtra(EXTRA_PICK_IMAGES_MAX, max)
        }
        if (spec.pickImagesInOrder) {
            intent.putExtra(EXTRA_PICK_IMAGES_IN_ORDER, true)
        }
        return intent
    }

    fun extractUris(resultCode: Int, data: Intent?, selectionLimit: Int): List<String> {
        if (resultCode != Activity.RESULT_OK || data == null) {
            return emptyList()
        }
        val raw = ArrayList<String>()
        val clip = data.clipData
        if (clip != null && clip.itemCount > 0) {
            for (i in 0 until clip.itemCount) {
                clip.getItemAt(i)?.uri?.toString()?.let { raw.add(it) }
            }
        }
        if (raw.isEmpty()) {
            data.data?.toString()?.let { raw.add(it) }
        }
        return normalizePickedPhotoUris(raw, selectionLimit)
    }

    fun start(
        view: RuneView,
        requestId: Long,
        filter: Int,
        selectionLimit: Int,
        launcher: (requestId: Long, filter: Int, selectionLimit: Int) -> Unit,
    ) {
        val limit = sanitizePhotoSelectionLimit(selectionLimit)
        val began = synchronized(lock) { tracker.tryBegin(requestId, view, limit) }
        if (!began) {
            runOnMain {
                view.dispatchPhotoPickResult(
                    requestId,
                    PhotoPickOutcome.Error("a file or photo picker is already open"),
                )
            }
            return
        }
        try {
            launcher(requestId, filter, limit)
        } catch (t: Throwable) {
            finishAndDeliver(requestId, PhotoPickOutcome.Error(t.message ?: t.javaClass.simpleName))
        }
    }

    /**
     * Completes a pending session from `Activity.onActivityResult`. Returns `true` when [requestId]
     * matched an active session, or `false` if already finished or unknown.
     */
    fun onActivityResult(requestId: Long, resultCode: Int, data: Intent?): Boolean {
        val limit = synchronized(lock) { tracker.selectionLimit(requestId) } ?: return false
        val uris = extractUris(resultCode, data, limit)
        val outcome = if (uris.isEmpty()) {
            PhotoPickOutcome.Cancelled
        } else {
            PhotoPickOutcome.Picked(uris)
        }
        finishAndDeliver(requestId, outcome)
        return true
    }

    /**
     * Completes [requestId] from a host launcher or direct embedder delivery helper.
     *
     * Runs session completion and dispatch together on the main looper so a configuration-change
     * detach cannot interleave between removing the tracked entry and delivering to [RuneView].
     */
    fun complete(view: RuneView, requestId: Long, outcome: PhotoPickOutcome) {
        runOnMain {
            val delivery = synchronized(lock) {
                val limit = tracker.selectionLimit(requestId)
                val normalized = normalizeOutcome(outcome, limit ?: 0)
                if (tracker.hasPending(requestId)) {
                    tracker.finish(requestId, normalized)
                } else {
                    PhotoPickDelivery(requestId, view, normalized)
                }
            }
            delivery?.let { d -> d.view.dispatchPhotoPickResult(d.requestId, d.outcome) }
        }
    }

    /** Detaches [view] for configuration-change recreation without cancelling active sessions. */
    fun detachForView(view: RuneView) {
        synchronized(lock) {
            tracker.detach(view)
        }
    }

    /**
     * Rebinds a surviving session after configuration-change recreation and flushes any buffered
     * outcome immediately. Returns `true` if a session existed for [requestId], `false` otherwise.
     */
    fun rebind(requestId: Long, view: RuneView): Boolean {
        return when (val result = synchronized(lock) { tracker.rebind(requestId, view) }) {
            is PhotoPickRebindResult.Done -> false
            is PhotoPickRebindResult.Active -> true
            is PhotoPickRebindResult.Flush -> {
                val d = result.delivery
                runOnMain { d.view.dispatchPhotoPickResult(d.requestId, d.outcome) }
                true
            }
        }
    }

    /** Cancels and delivers [PhotoPickOutcome.Cancelled] for every session bound to [view]. */
    fun cancelForView(view: RuneView) {
        runOnMain {
            val deliveries = synchronized(lock) { tracker.cancelForView(view) }
            for (d in deliveries) {
                d.view.dispatchPhotoPickResult(d.requestId, d.outcome)
            }
        }
    }

    /** Drops detached sessions when a parked host is abandoned. */
    fun cancelAllDetached() {
        synchronized(lock) {
            tracker.removeAllDetached()
        }
    }

    private fun normalizeOutcome(outcome: PhotoPickOutcome, limit: Int): PhotoPickOutcome {
        return when (outcome) {
            is PhotoPickOutcome.Picked -> {
                val uris = normalizePickedPhotoUris(outcome.uris, limit)
                if (uris.isEmpty()) PhotoPickOutcome.Cancelled else PhotoPickOutcome.Picked(uris)
            }
            else -> outcome
        }
    }

    private fun finishAndDeliver(requestId: Long, outcome: PhotoPickOutcome) {
        runOnMain {
            val delivery = synchronized(lock) {
                if (!tracker.hasPending(requestId)) null else tracker.finish(requestId, outcome)
            }
            delivery?.let { d -> d.view.dispatchPhotoPickResult(d.requestId, d.outcome) }
        }
    }

    private fun runOnMain(block: () -> Unit) {
        if (Looper.myLooper() === Looper.getMainLooper()) {
            block()
        } else {
            mainHandler.post { block() }
        }
    }
}
